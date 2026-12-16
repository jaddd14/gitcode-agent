//! Operator-approved notes, separate from workspace instructions and chat history.

use crate::credentials::{redact, Secret};
use crate::session::store::{
    check_file, check_private, no_follow, private_directory, reject_symlinks,
};
use sha2::{Digest, Sha256};
use std::fs::{self, OpenOptions};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};

const MAX_BYTES: usize = 8192;

/// Recognize explicit English and Russian memory requests, not quoted mentions.
pub fn remember_request(text: &str) -> Option<&str> {
    let text = text.trim();
    for prefix in ["remember that", "запомни, что"] {
        let Some(head) = text.get(..prefix.len()) else {
            continue;
        };
        let rest = &text[prefix.len()..];
        if head.to_lowercase() == prefix
            && rest.starts_with(char::is_whitespace)
            && !rest.trim().is_empty()
        {
            return Some(rest.trim());
        }
    }
    None
}

/// Scope of a saved note.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Scope {
    /// Any project under this home.
    Account,
    /// Only this canonical workspace.
    Project,
}

/// Private text notes for an explicit home and project.
#[derive(Clone)]
pub struct Memory {
    root: PathBuf,
    project: String,
    secrets: Vec<Secret>,
}

impl Memory {
    /// Resolve scope; does not create files or import anything.
    pub fn open(home: &Path, project: &Path) -> io::Result<Self> {
        reject_symlinks(home)?;
        let home = fs::canonicalize(home)?;
        let project = fs::canonicalize(project)?;
        if !home.is_dir() || !project.is_dir() {
            return Err(io::Error::other(
                "memory needs an existing home and project",
            ));
        }
        let project = format!(
            "{:x}",
            Sha256::digest(project.as_os_str().as_encoded_bytes())
        );
        let root = home.join(".gitcode").join("memory");
        reject_symlinks(&root)?;
        let secrets = std::env::vars()
            .filter(|(key, value)| {
                let key = key.to_ascii_uppercase();
                value.len() >= 8
                    && ["KEY", "TOKEN", "SECRET", "PASSWORD"]
                        .iter()
                        .any(|needle| key.contains(needle))
            })
            .map(|(_, value)| Secret::new(value))
            .collect();
        Ok(Self {
            root,
            project,
            secrets,
        })
    }

    /// Register a known credential without writing it.
    pub fn add_secret(&mut self, secret: Secret) {
        if !self.secrets.contains(&secret) {
            self.secrets.push(secret);
        }
    }

    fn file(&self, scope: Scope) -> PathBuf {
        match scope {
            Scope::Account => self.root.join("account.txt"),
            Scope::Project => self.root.join(format!("project-{}.txt", self.project)),
        }
    }

    fn parent(&self) -> io::Result<&Path> {
        self.root
            .parent()
            .ok_or_else(|| io::Error::other("invalid memory path"))
    }

    fn load(&self, path: &Path) -> io::Result<String> {
        reject_symlinks(path)?;
        for (entry, directory) in [(self.parent()?, true), (&self.root, true), (path, false)] {
            match check_private(entry, directory) {
                Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(String::new()),
                other => other?,
            }
        }
        let mut options = OpenOptions::new();
        no_follow(&mut options);
        let file = options.read(true).open(path)?;
        check_file(&file)?;
        let mut text = String::new();
        file.take(MAX_BYTES as u64 + 1).read_to_string(&mut text)?;
        validate(&text)?;
        Ok(text)
    }

    fn write(&self, path: &Path, text: &str) -> io::Result<()> {
        reject_symlinks(path)?;
        private_directory(self.parent()?)?;
        private_directory(&self.root)?;
        let mut temp = tempfile::NamedTempFile::new_in(&self.root)?;
        temp.write_all(text.as_bytes())?;
        temp.as_file().sync_all()?;
        reject_symlinks(path)?;
        temp.persist(path)?;
        Ok(())
    }

    /// Whether notes are supplied to new model turns.
    pub fn enabled(&self) -> io::Result<bool> {
        match self.load(&self.root.join("disabled"))?.as_str() {
            "" => Ok(true),
            "disabled" => Ok(false),
            _ => Err(io::Error::other("invalid memory setting")),
        }
    }

    /// Inspect a note locally, even while model context is disabled.
    pub fn read(&self, scope: Scope) -> io::Result<String> {
        Ok(redact(&self.load(&self.file(scope))?, &self.secrets))
    }

    /// Replace the note with explicitly supplied, redacted plain text.
    pub fn save(&self, scope: Scope, text: &str) -> io::Result<()> {
        validate(text)?;
        let text = redact(text, &self.secrets);
        validate(&text)?;
        self.write(&self.file(scope), &text)
    }

    /// Append without replacing earlier explicitly saved text.
    pub fn append(&self, scope: Scope, text: &str) -> io::Result<()> {
        let text = text.trim();
        validate(text)?;
        if text.is_empty() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "a memory note cannot be empty",
            ));
        }
        let text = redact(text, &self.secrets);
        let mut current = self.read(scope)?;
        if current == text || current.lines().any(|line| line.trim() == text) {
            return Ok(());
        }
        if !current.is_empty() && !current.ends_with('\n') {
            current.push('\n');
        }
        current.push_str(&text);
        self.save(scope, &current)
    }

    /// Remove one scope, without reading its contents.
    pub fn forget(&self, scope: Scope) -> io::Result<()> {
        self.remove(&self.file(scope))
    }

    fn remove(&self, path: &Path) -> io::Result<()> {
        reject_symlinks(path)?;
        match fs::remove_file(path) {
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
            other => other,
        }
    }

    /// Disable context injection account-wide without deleting either scope.
    pub fn set_enabled(&self, enabled: bool) -> io::Result<()> {
        let path = self.root.join("disabled");
        if enabled {
            self.remove(&path)
        } else {
            self.write(&path, "disabled")
        }
    }

    pub(crate) fn context(&self) -> io::Result<Option<String>> {
        if !self.enabled()? {
            return Ok(None);
        }
        let account = self.read(Scope::Account)?;
        let project = self.read(Scope::Project)?;
        if account.trim().is_empty() && project.trim().is_empty() {
            return Ok(None);
        }
        Ok(Some(
            serde_json::json!({ "account": account, "project": project }).to_string(),
        ))
    }
}

fn validate(text: &str) -> io::Result<()> {
    if text.len() > MAX_BYTES
        || text
            .chars()
            .any(|c| c.is_control() && !matches!(c, '\n' | '\r' | '\t'))
    {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "memory must be plain text, at most 8 KiB per scope",
        ));
    }
    Ok(())
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;
    #[test]
    fn previous_storage_format_preserves_scopes_disable_and_redaction() {
        let home = tempfile::tempdir().unwrap();
        let a = tempfile::tempdir().unwrap();
        let b = tempfile::tempdir().unwrap();
        // On macOS TMPDIR can start at /var, an alias of /private/var.
        // Resolve only the test-owned home; Memory::open still rejects symlinks.
        let home_path = home.path().canonicalize().unwrap();
        let mut memory = Memory::open(&home_path, a.path()).unwrap();
        memory.add_secret(Secret::new("fixture-secret-value".into()));
        memory
            .save(Scope::Account, "Metric fixture-secret-value")
            .unwrap();
        memory.append(Scope::Project, "Cobalt").unwrap();
        memory.append(Scope::Project, "Cobalt").unwrap();
        let same = Memory::open(&home_path, a.path()).unwrap();
        let other = Memory::open(&home_path, b.path()).unwrap();
        assert_eq!(same.read(Scope::Project).unwrap(), "Cobalt");
        assert!(other.read(Scope::Project).unwrap().is_empty());
        assert_eq!(same.read(Scope::Account).unwrap(), "Metric [REDACTED]");
        memory.set_enabled(false).unwrap();
        assert!(same.context().unwrap().is_none());
        memory.set_enabled(true).unwrap();
        assert!(same.context().unwrap().unwrap().contains("Cobalt"));
        memory.forget(Scope::Project).unwrap();
        assert!(same.read(Scope::Project).unwrap().is_empty());
        assert_eq!(remember_request("ЗАПОМНИ, ЧТО метры"), Some("метры"));
        assert_eq!(remember_request("Example: remember that value"), None);
    }

    #[test]
    fn memory_tracks_changed_fallbacks_even_with_the_same_primary() {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path().canonicalize().unwrap();
        let mut memory = Memory::open(&home, &home).unwrap();
        memory.add_secret(Secret::new("common-primary".into()));
        memory.add_secret(Secret::from_file(
            "common-primary\nolder-alternative".into(),
        ));
        memory.add_secret(Secret::from_file(
            "common-primary\nnewer-alternative".into(),
        ));
        memory
            .save(Scope::Account, "older-alternative newer-alternative")
            .unwrap();
        let saved = fs::read_to_string(memory.file(Scope::Account)).unwrap();
        assert_eq!(saved, "[REDACTED] [REDACTED]");
    }

    #[cfg(unix)]
    #[test]
    fn memory_rejects_symlinked_note_files() {
        let home = tempfile::tempdir().unwrap();
        let home = home.path().canonicalize().unwrap();
        let memory = Memory::open(&home, &home).unwrap();
        memory.save(Scope::Account, "saved").unwrap();
        let path = memory.file(Scope::Account);
        let target = home.join("unrelated.txt");
        fs::rename(&path, &target).unwrap();
        std::os::unix::fs::symlink(&target, &path).unwrap();

        assert_eq!(
            memory.read(Scope::Account).unwrap_err().kind(),
            io::ErrorKind::InvalidData
        );
        assert_eq!(
            memory
                .save(Scope::Account, "replacement")
                .unwrap_err()
                .kind(),
            io::ErrorKind::InvalidData
        );
        assert_eq!(fs::read_to_string(target).unwrap(), "saved");
    }
}
