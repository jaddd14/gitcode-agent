//! Private credential storage with deliberately redacted formatting.

use crate::error::{io, Result};
use std::{
    collections::{BTreeMap, HashSet},
    fmt,
    fs::OpenOptions,
    io::{Read, Write},
    path::Path,
    sync::Arc,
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
                } else if secret.values().all(valid_header) {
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
    if !secret.values().all(valid_header) {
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

/// A provider's credential(s), shared by clones and never printed in diagnostics.
#[derive(Clone, Eq, PartialEq)]
pub struct Secret(Arc<[String]>);

impl Secret {
    /// Wrap one literal credential. Environment values and masked input are
    /// never split; only a private credential file can opt in to failover.
    pub fn new(value: String) -> Self {
        Self(Arc::new([value]))
    }

    pub(crate) fn from_file(mut text: String) -> Self {
        // Preserve the single-key reader's handling of trailing whitespace.
        text.truncate(text.trim_end().len());
        if !text.contains('\n') {
            return Self::new(text);
        }
        let mut seen = HashSet::new();
        let keys = text
            .lines()
            .filter(|line| !line.trim().is_empty() && seen.insert(*line))
            .map(str::to_owned)
            .collect();
        Self(keys)
    }

    /// The primary credential, for single-key authentication.
    pub fn expose(&self) -> &str {
        self.0.first().map_or("", String::as_str)
    }

    /// Primary first, then distinct alternatives from the same file.
    pub(crate) fn values(&self) -> impl ExactSizeIterator<Item = &str> {
        self.0.iter().map(String::as_str)
    }

    /// Mask every candidate in a preview, not just the current key.
    pub(crate) fn redact(&self, text: &str, replacement: &str) -> String {
        if let [value] = &*self.0 {
            if !value.is_empty() {
                return text.replace(value, replacement);
            }
            return text.to_owned();
        }
        redact_values(text, self.values(), replacement)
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
    let saved = (|| {
        for (index, value) in secret.values().enumerate() {
            if index != 0 {
                file.write_all(b"\n")?;
            }
            file.write_all(value.as_bytes())?;
        }
        file.sync_all()
    })();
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
    Ok(Secret::from_file(text))
}

fn redact_values<'a>(
    text: &str,
    values: impl Iterator<Item = &'a str>,
    replacement: &str,
) -> String {
    let mut values: Vec<_> = values.filter(|value| !value.is_empty()).collect();
    values.sort_by_key(|s| std::cmp::Reverse(s.len()));
    let mut output = text.to_owned();
    for value in values {
        if output.contains(value) {
            output = output.replace(value, replacement);
        }
    }
    output
}

/// Remove known credentials from output before it reaches persistent storage.
pub fn redact(text: &str, secrets: &[Secret]) -> String {
    let mut output = redact_values(text, secrets.iter().flat_map(Secret::values), "[REDACTED]");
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
    #[allow(clippy::unwrap_used)]
    fn provider_files_keep_distinct_keys_in_order_and_round_trip() {
        let home = tempfile::tempdir().unwrap();
        let name = "FIXTURE_MULTI";
        let path = home.path().join(".gitcode/credentials").join(name);
        let tokens: Vec<_> = (0..10).map(|i| format!("test-pool-item-{i}")).collect();
        let joined = tokens.join("\r\n");
        let text = format!("\r\n{}\n\n{joined}\r\n \r\n", tokens[0]);
        store(home.path(), name, &Secret::new("temporary".into())).unwrap();
        std::fs::write(&path, &text).unwrap();
        let empty = BTreeMap::new();
        let (secret, source) = resolve_with_source(home.path(), name, &empty).unwrap();
        let secret = secret.unwrap();
        assert_eq!(source, Source::Saved);
        assert!(secret.values().eq(tokens.iter().map(String::as_str)));
        assert_eq!(secret.expose(), tokens[0]);
        assert_eq!(format!("{secret:?} {secret}"), "[REDACTED] [REDACTED]");
        assert_eq!(std::fs::read_to_string(&path).unwrap(), text);
        assert!(resolve(home.path(), "OTHER", &empty).unwrap().is_none());
        assert_eq!(
            resolve_with_source(home.path(), "", &empty).unwrap().1,
            Source::Keyless
        );

        let env = BTreeMap::from([(name.to_owned(), "env-only".to_owned())]);
        let (active, source) = resolve_with_source(home.path(), name, &env).unwrap();
        assert_eq!(source, Source::Environment);
        assert!(active.unwrap().values().eq(["env-only"]));

        store(home.path(), "CLONE", &secret).unwrap();
        assert_eq!(resolve(home.path(), "CLONE", &empty).unwrap(), Some(secret));
        assert!(remove_saved(home.path(), name).unwrap());
        assert!(!path.exists());
        assert!(resolve(home.path(), "CLONE", &empty).unwrap().is_some());
    }

    #[test]
    #[allow(clippy::unwrap_used)]
    fn invalid_fallback_fails_closed_and_environment_is_always_a_scalar() {
        let home = tempfile::tempdir().unwrap();
        let name = "BAD_FIXTURE";
        let path = home.path().join(".gitcode/credentials").join(name);
        let empty = BTreeMap::new();
        store(home.path(), name, &Secret::new("temporary".into())).unwrap();
        for bad in ["primary\ninvalid\0fallback", "primary\ninvalid\rfallback"] {
            std::fs::write(&path, bad).unwrap();
            let err = resolve(home.path(), name, &empty).unwrap_err();
            for value in ["primary", "fallback"] {
                assert!(!format!("{err:?} {err}").contains(value));
            }
        }
        std::fs::write(&path, " \n\t\r\n").unwrap();
        assert_eq!(
            resolve_with_source(home.path(), name, &empty).unwrap().1,
            Source::Missing
        );
        let env = BTreeMap::from([(name.to_owned(), "one\ntwo".to_owned())]);
        assert!(resolve(home.path(), name, &env).is_err());
        assert!(store(home.path(), "UNSPLIT", &Secret::new("one\ntwo".into())).is_err());
    }

    #[test]
    fn all_keys_are_redacted_even_when_one_is_a_prefix_of_another() {
        let secret = Secret::from_file("primary\nprimary-tail\nbackup".into());
        let input = "backup primary-tail primary";
        assert_eq!(
            secret.redact(input, "<hidden>"),
            "<hidden> <hidden> <hidden>"
        );
        assert_eq!(redact(input, &[secret]), "[REDACTED] [REDACTED] [REDACTED]");
    }

    #[test]
    #[allow(clippy::unwrap_used)]
    fn saving_or_switching_profiles_does_not_replace_a_key_file() {
        use crate::config::{save_provider, save_provider_with_credential, Provider};
        let home = tempfile::tempdir().unwrap();
        let mut profile = Provider {
            name: "multi".into(),
            api_key_env: "PICKER_FIXTURE".into(),
            ..Provider::default()
        };
        let pool = Secret::from_file("first-candidate\nsecond-candidate".into());
        save_provider_with_credential(home.path(), profile.clone(), Some(&pool)).unwrap();
        save_provider(home.path(), Provider::default()).unwrap();
        profile.model = Some("selected".into());
        save_provider(home.path(), profile.clone()).unwrap();
        let config = std::fs::read_to_string(home.path().join(".gitcode/config.toml")).unwrap();
        assert!(pool.values().all(|value| !config.contains(value)));
        let saved = resolve(home.path(), &profile.api_key_env, &BTreeMap::new()).unwrap();
        assert_eq!(saved, Some(pool));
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
