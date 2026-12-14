//! Private credential storage with deliberately redacted formatting.

use crate::error::{io, Result};
use std::{
    collections::BTreeMap,
    fmt,
    fs::OpenOptions,
    io::{Read, Write},
    path::Path,
};

/// Where the active credential came from (or why none is available).
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Source {
    /// This profile intentionally sends no credential.
    Keyless,
    /// The configured environment variable is set.
    Environment,
    /// The configured key was read from the private store.
    Saved,
    /// No environment or saved key was found.
    Missing,
    /// A configured key could not safely be read.
    Unreadable,
}

impl Source {
    /// The configuration locally has what it needs to authenticate.
    pub fn ready(self) -> bool {
        matches!(self, Self::Keyless | Self::Environment | Self::Saved)
    }

    /// Safe, value-free explanation for diagnostics.
    pub fn description(self) -> &'static str {
        match self {
            Self::Keyless => "provider is configured without authentication",
            Self::Environment => "credential available from the configured environment variable",
            Self::Saved => "credential available from the private store",
            Self::Missing => {
                "no credential in the configured environment variable or private store"
            }
            Self::Unreadable => "cannot safely read the configured credential",
        }
    }
}

fn valid_header(value: &str) -> bool {
    !value.trim().is_empty()
        && value == value.trim()
        && reqwest::header::HeaderValue::from_str(value).is_ok()
}

fn malformed_key(home: &Path) -> crate::error::Error {
    io(
        "validate credential",
        home.join(".gitcode/credentials"),
        std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "credential is not a valid single header value",
        ),
    )
}

/// Resolve the configured environment credential first, then its private file.
/// Missing files mean no credential; unsafe or unreadable files fail closed.
pub fn resolve_with_source(
    home: &Path,
    key_env: &str,
    env: &BTreeMap<String, String>,
) -> Result<(Option<Secret>, Source)> {
    if key_env.is_empty() {
        return Ok((None, Source::Keyless));
    }
    validate_identifier(home, key_env)?;
    if let Some(value) = env.get(key_env).filter(|value| !value.is_empty()) {
        if !valid_header(value) {
            return Err(malformed_key(home));
        }
        return Ok((Some(Secret::new(value.clone())), Source::Environment));
    }
    match saved_path(home, key_env, false)? {
        Some(path) => match std::fs::symlink_metadata(&path) {
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                Ok((None, Source::Missing))
            }
            Err(error) => Err(io("inspect credential", path, error)),
            Ok(_) => {
                let secret = read(&path)?;
                if secret.expose().is_empty() {
                    Ok((None, Source::Missing))
                } else if valid_header(secret.expose()) {
                    Ok((Some(secret), Source::Saved))
                } else {
                    Err(malformed_key(home))
                }
            }
        },
        None => Ok((None, Source::Missing)),
    }
}

/// Resolve just the secret, without its origin.
pub fn resolve(
    home: &Path,
    key_env: &str,
    env: &BTreeMap<String, String>,
) -> Result<Option<Secret>> {
    resolve_with_source(home, key_env, env).map(|(secret, _)| secret)
}

fn validate_identifier(home: &Path, key_env: &str) -> Result<()> {
    if !key_env.is_empty()
        && key_env.len() <= 255
        && key_env
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_')
    {
        Ok(())
    } else {
        Err(io(
            "resolve credential",
            home.join(".gitcode/credentials"),
            std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                "invalid credential identifier",
            ),
        ))
    }
}

fn saved_path(
    home: &Path,
    key_env: &str,
    create_directories: bool,
) -> Result<Option<std::path::PathBuf>> {
    validate_identifier(home, key_env)?;
    let parent = home.join(".gitcode");
    let store = parent.join("credentials");
    for directory in [&parent, &store] {
        let created = if create_directories {
            let builder = std::fs::DirBuilder::new();
            #[cfg(unix)]
            let builder = {
                use std::os::unix::fs::DirBuilderExt;
                let mut builder = builder;
                builder.mode(0o700);
                builder
            };
            match builder.create(directory) {
                Ok(()) => true,
                Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => false,
                Err(error) => return Err(io("create credential store", directory, error)),
            }
        } else {
            false
        };
        let metadata = match std::fs::symlink_metadata(directory) {
            Ok(metadata) => metadata,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound && !create_directories => {
                return Ok(None)
            }
            Err(error) => return Err(io("inspect credential store", directory, error)),
        };
        if !metadata.is_dir() || metadata.file_type().is_symlink() {
            return Err(io(
                "inspect credential store",
                directory,
                std::io::Error::new(
                    std::io::ErrorKind::PermissionDenied,
                    "requires a regular directory",
                ),
            ));
        }
        #[cfg(unix)]
        if create_directories {
            use std::os::unix::fs::PermissionsExt;
            if metadata.permissions().mode() & 0o077 != 0 {
                return Err(io(
                    "inspect credential store",
                    directory,
                    std::io::Error::new(
                        std::io::ErrorKind::PermissionDenied,
                        "credential directory must be private",
                    ),
                ));
            }
        }
        #[cfg(windows)]
        if created && !crate::platform::restrict_credentials(directory) {
            let _ = std::fs::remove_dir(directory);
            return Err(io(
                "restrict credential store ACL",
                directory,
                std::io::Error::new(
                    std::io::ErrorKind::PermissionDenied,
                    "cannot restrict credential directory ACL",
                ),
            ));
        }
        #[cfg(not(windows))]
        let _ = created;
    }
    Ok(Some(store.join(key_env)))
}

/// Store a new named credential, initializing private directories on first use.
pub fn store(home: &Path, key_env: &str, secret: &Secret) -> Result<()> {
    let path = saved_path(home, key_env, true)?.ok_or_else(|| {
        io(
            "create credential store",
            home,
            std::io::ErrorKind::NotFound.into(),
        )
    })?;
    if !valid_header(secret.expose()) {
        return Err(malformed_key(home));
    }
    create(&path, secret)
}

/// Delete only the named stored credential. Environment entries are untouched.
pub fn remove_saved(home: &Path, key_env: &str) -> Result<bool> {
    let Some(path) = saved_path(home, key_env, false)? else {
        return Ok(false);
    };
    match std::fs::symlink_metadata(&path) {
        Ok(_) => {
            // Validate that this is a regular private credential before removal.
            read(&path)?;
            std::fs::remove_file(&path)
                .map_err(|error| io("remove stored credential", path, error))?;
            Ok(true)
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(io("inspect stored credential", path, error)),
    }
}

/// Sensitive bytes that never appear through Debug or Display.
#[derive(Clone)]
pub struct Secret(String);

impl Secret {
    /// Wrap a credential obtained from a trusted source.
    pub fn new(value: String) -> Self {
        Self(value)
    }

    /// Expose only at the authentication boundary.
    pub fn expose(&self) -> &str {
        &self.0
    }
}

impl fmt::Debug for Secret {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("[REDACTED]")
    }
}

impl fmt::Display for Secret {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("[REDACTED]")
    }
}

/// Persist a new credential without overwriting an existing path or symlink.
pub fn create(path: &Path, secret: &Secret) -> Result<()> {
    let mut options = OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut file = options
        .open(path)
        .map_err(|e| io("create credential", path, e))?;
    #[cfg(windows)]
    {
        // Best effort only: a failed ACL operation is not reported as secure storage.
        if !crate::platform::restrict_credentials(path) {
            drop(file);
            let _ = std::fs::remove_file(path);
            return Err(io(
                "restrict credential ACL",
                path,
                std::io::Error::new(
                    std::io::ErrorKind::PermissionDenied,
                    "cannot restrict credential ACL",
                ),
            ));
        }
    }
    let saved = file
        .write_all(secret.expose().as_bytes())
        .and_then(|()| file.sync_all());
    if let Err(error) = saved {
        drop(file);
        let _ = std::fs::remove_file(path);
        return Err(io("save credential", path, error));
    }
    Ok(())
}

/// Read a private, regular credential file, rejecting permissive Unix modes.
pub fn read(path: &Path) -> Result<Secret> {
    let mut options = OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    }
    #[cfg(not(unix))]
    if std::fs::symlink_metadata(path)
        .map_err(|e| io("inspect credential", path, e))?
        .file_type()
        .is_symlink()
    {
        return Err(io(
            "inspect credential",
            path,
            std::io::Error::new(
                std::io::ErrorKind::PermissionDenied,
                "credential must not be a symlink",
            ),
        ));
    }
    let mut file = options
        .open(path)
        .map_err(|e| io("open credential", path, e))?;
    let metadata = file
        .metadata()
        .map_err(|e| io("inspect credential", path, e))?;
    let allowed = metadata.is_file();
    #[cfg(unix)]
    let allowed = {
        use std::os::unix::fs::{MetadataExt, PermissionsExt};
        allowed && metadata.permissions().mode() & 0o077 == 0 && metadata.nlink() == 1
    };
    if !allowed {
        return Err(io(
            "read private credential",
            path,
            std::io::Error::new(
                std::io::ErrorKind::PermissionDenied,
                "requires a private regular file",
            ),
        ));
    }
    let mut text = String::new();
    file.read_to_string(&mut text)
        .map_err(|e| io("read credential", path, e))?;
    Ok(Secret::new(text.trim_end().to_owned()))
}

/// Remove known credentials from output before it reaches persistent storage.
pub fn redact(text: &str, secrets: &[Secret]) -> String {
    let mut output = text.to_owned();
    let mut values: Vec<_> = secrets
        .iter()
        .map(Secret::expose)
        .filter(|s| !s.is_empty())
        .collect();
    values.sort_by_key(|s| std::cmp::Reverse(s.len()));
    for value in values {
        output = output.replace(value, "[REDACTED]");
    }
    // These common forms supplement, but cannot replace, registering exact
    // provider credentials: arbitrary secrets do not have a universal syntax.
    static FIELDS: std::sync::LazyLock<Option<regex::Regex>> = std::sync::LazyLock::new(|| {
        regex::Regex::new(r#"(?i)(\b(?:authorization|x-api-key|api[_-]?key)\b["']?\s*[:=]\s*["']?)(?:bearer\s+)?[^\s,"'}]+"#).ok()
    });
    static BEARER: std::sync::LazyLock<Option<regex::Regex>> = std::sync::LazyLock::new(|| {
        regex::Regex::new(r"(?i)\b(bearer\s+)[A-Za-z0-9._~+/-]+=*").ok()
    });
    static API_KEY: std::sync::LazyLock<Option<regex::Regex>> =
        std::sync::LazyLock::new(|| regex::Regex::new(r"\bsk-[A-Za-z0-9_-]{8,}").ok());
    if let Some(pattern) = FIELDS.as_ref() {
        output = pattern.replace_all(&output, "${1}[REDACTED]").into_owned();
    }
    if let Some(pattern) = BEARER.as_ref() {
        output = pattern.replace_all(&output, "${1}[REDACTED]").into_owned();
    }
    if let Some(pattern) = API_KEY.as_ref() {
        output = pattern.replace_all(&output, "[REDACTED]").into_owned();
    }
    output
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    #[allow(clippy::unwrap_used)]
    fn fresh_credential_store_creates_private_paths_and_removes_only_the_selected_key() {
        let home = tempfile::tempdir().unwrap();
        let other = "OTHER_PROVIDER_KEY";
        let key = "FIXTURE_API_KEY";
        let secret = Secret::new("not-a-real-credential".into());
        store(home.path(), key, &secret).unwrap();
        store(home.path(), other, &secret).unwrap();
        assert!(store(home.path(), key, &secret).is_err());
        let access = resolve_with_source(home.path(), key, &BTreeMap::new()).unwrap();
        assert_eq!(access.1, Source::Saved);
        assert_eq!(access.0.unwrap().expose(), secret.expose());
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            for dir in [".gitcode", ".gitcode/credentials"] {
                let mode = std::fs::metadata(home.path().join(dir))
                    .unwrap()
                    .permissions()
                    .mode();
                assert_eq!(mode & 0o777, 0o700);
            }
            let mode = std::fs::metadata(home.path().join(".gitcode/credentials").join(key))
                .unwrap()
                .permissions()
                .mode();
            assert_eq!(mode & 0o777, 0o600);
        }
        assert!(remove_saved(home.path(), key).unwrap());
        assert!(!remove_saved(home.path(), key).unwrap());
        assert_eq!(
            resolve_with_source(home.path(), key, &BTreeMap::new())
                .unwrap()
                .1,
            Source::Missing
        );
        assert_eq!(
            resolve_with_source(home.path(), other, &BTreeMap::new())
                .unwrap()
                .1,
            Source::Saved
        );
        let env = BTreeMap::from([(key.to_owned(), "not-a-real-env-token".to_owned())]);
        assert_eq!(
            resolve_with_source(home.path(), key, &env).unwrap().1,
            Source::Environment
        );
        assert_eq!(
            resolve_with_source(home.path(), "", &env).unwrap().1,
            Source::Keyless
        );
    }

    #[test]
    fn formatting_and_redaction() {
        let secret = Secret::new("example-sensitive-value".into());
        assert_eq!(format!("{secret:?} {secret}"), "[REDACTED] [REDACTED]");
        assert_eq!(
            redact("key=example-sensitive-value", &[secret]),
            "key=[REDACTED]"
        );
    }

    #[test]
    fn redacts_common_unregistered_credential_forms() {
        let input = r#"Bearer opaque.token-value api_key=example-key {"authorization":"Bearer another-token","x-api-key":"third-token"} sk-1234567890abcdef"#;
        let result = redact(input, &[]);
        for secret in [
            "opaque.token-value",
            "example-key",
            "another-token",
            "third-token",
            "sk-1234567890abcdef",
        ] {
            assert!(!result.contains(secret), "credential was not redacted");
        }
    }
}
