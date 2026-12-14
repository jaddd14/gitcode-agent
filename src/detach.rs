//! Keep an interactive session alive across terminal disconnects using tmux.
#[cfg(unix)]
mod unix {
    use std::{
        ffi::OsString,
        fs::{self, OpenOptions},
        io::{Read, Write},
        os::unix::{
            ffi::{OsStrExt, OsStringExt},
            fs::{MetadataExt, OpenOptionsExt, PermissionsExt},
        },
        path::{Path, PathBuf},
        process::{Command, Stdio},
    };

    const MARKER: &str = "GITCODE_TMUX_MANAGED";
    const ENV_FILE: &str = "GITCODE_LAUNCH_ENV";
    const SOURCE_TERM: &str = "GITCODE_TMUX_SOURCE_TERM";

    fn directory(home: &Path) -> Result<PathBuf, String> {
        let path = home.join(".gitcode");
        let mut dir = fs::DirBuilder::new();
        use std::os::unix::fs::DirBuilderExt;
        dir.mode(0o700);
        match dir.create(&path) {
            Ok(()) => {}
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
            Err(_) => return Err("Could not create the GitCode directory".into()),
        }
        let metadata =
            fs::symlink_metadata(&path).map_err(|_| "Could not inspect the GitCode directory")?;
        if !metadata.is_dir()
            || metadata.file_type().is_symlink()
            || metadata.permissions().mode() & 0o077 != 0
        {
            return Err("The GitCode directory must be private".into());
        }
        Ok(path)
    }

    // Restore the launcher's complete environment before starting any runtime threads.
    pub fn restore_environment() -> Result<(), String> {
        if std::env::var_os(MARKER).is_none() {
            return Ok(());
        }
        let Some(file) = std::env::var_os(ENV_FILE) else {
            return Ok(());
        };
        std::env::remove_var(ENV_FILE);
        let path = PathBuf::from(file);
        let home = std::env::var_os("HOME")
            .map(PathBuf::from)
            .ok_or("HOME is not set")?;
        let dir = directory(&home)?;
        if path.parent() != Some(dir.as_path())
            || !path
                .file_name()
                .and_then(|s| s.to_str())
                .is_some_and(|s| s.starts_with("launch-env-") && s.ends_with(".json"))
        {
            return Err("Invalid path to the GitCode environment file".into());
        }
        let mut options = OpenOptions::new();
        options
            .read(true)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
        let file = options
            .open(&path)
            .map_err(|_| "Could not open the GitCode environment file")?;
        let meta = file
            .metadata()
            .map_err(|_| "Could not inspect the GitCode environment file")?;
        if !meta.is_file()
            || meta.permissions().mode() & 0o077 != 0
            || meta.nlink() != 1
            || meta.len() > 4 * 1024 * 1024
        {
            return Err("Unsafe GitCode environment file".into());
        }
        let mut bytes = Vec::new();
        file.take(4 * 1024 * 1024 + 1)
            .read_to_end(&mut bytes)
            .map_err(|_| "Could not read the GitCode environment file")?;
        fs::remove_file(&path)
            .map_err(|_| "Could not remove the temporary GitCode environment file")?;
        let vars: Vec<(Vec<u8>, Vec<u8>)> =
            serde_json::from_slice(&bytes).map_err(|_| "Invalid GitCode environment data")?;
        let original_term = vars
            .iter()
            .find(|(key, value)| key == b"TERM" && !value.contains(&0))
            .map(|(_, value)| OsString::from_vec(value.clone()));
        for (key, _) in std::env::vars_os() {
            let bytes = key.as_os_str().as_bytes();
            if bytes != b"TERM"
                && bytes != b"TMUX"
                && bytes != b"TMUX_PANE"
                && bytes != MARKER.as_bytes()
            {
                std::env::remove_var(key);
            }
        }
        for (key, value) in vars {
            if key == b"TERM"
                || key == b"TMUX"
                || key == b"TMUX_PANE"
                || key == MARKER.as_bytes()
                || key == ENV_FILE.as_bytes()
                || key == SOURCE_TERM.as_bytes()
                || key.contains(&0)
                || key.contains(&b'=')
                || value.contains(&0)
                || key.is_empty()
            {
                continue;
            }
            std::env::set_var(OsString::from_vec(key), OsString::from_vec(value));
        }
        if let Some(term) = original_term {
            std::env::set_var(SOURCE_TERM, term);
        }
        if let Some(pane) = std::env::var_os("TMUX_PANE") {
            hide_managed_status(&pane.to_string_lossy())?;
        }
        Ok(())
    }

    fn env_file(home: &Path) -> Result<PathBuf, String> {
        let dir = directory(home)?;
        let vars: Vec<(Vec<u8>, Vec<u8>)> = std::env::vars_os()
            .map(|(k, v)| {
                (
                    k.as_os_str().as_bytes().to_vec(),
                    v.as_os_str().as_bytes().to_vec(),
                )
            })
            .collect();
        let data =
            serde_json::to_vec(&vars).map_err(|_| "Could not save the GitCode environment")?;
        if data.len() > 4 * 1024 * 1024 {
            return Err("The GitCode environment is too large".into());
        }
        for attempt in 0..100 {
            let path = dir.join(format!("launch-env-{}-{attempt}.json", std::process::id()));
            let mut options = OpenOptions::new();
            options.write(true).create_new(true).mode(0o600);
            match options.open(&path) {
                Ok(mut file) => {
                    if file.write_all(&data).is_err() {
                        let _ = fs::remove_file(&path);
                        return Err("Could not save the GitCode environment".into());
                    }
                    return Ok(path);
                }
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
                Err(_) => return Err("Could not save the GitCode environment".into()),
            }
        }
        Err("Could not create the GitCode environment file".into())
    }

    fn attach(target: &str, pane: Option<&str>, inside_tmux: bool) -> Result<bool, String> {
        if let Some(pane) = pane {
            let status = Command::new("tmux")
                .args(["select-window", "-t", pane])
                .status()
                .map_err(|_| "Could not select the GitCode window")?;
            if !status.success() {
                return Err("Could not select the GitCode window".into());
            }
            let _ = Command::new("tmux")
                .args(["select-pane", "-t", pane])
                .status();
        }
        let mut command = Command::new("tmux");
        // -T applies to this client only, leaving the user's server settings intact.
        if !inside_tmux
            && matches!(
                std::env::var("COLORTERM").as_deref(),
                Ok("truecolor" | "24bit")
            )
            && Command::new("tmux")
                .args(["-T", "RGB", "-V"])
                .output()
                .is_ok_and(|output| output.status.success())
        {
            command.args(["-T", "RGB"]);
        }
        let status = command
            .args([
                if inside_tmux {
                    "switch-client"
                } else {
                    "attach-session"
                },
                "-t",
                target,
            ])
            .status()
            .map_err(|_| "Could not attach to the GitCode session")?;
        if status.success() {
            Ok(true)
        } else {
            Err("Could not attach to the GitCode session".into())
        }
    }

    fn hide_managed_status(target: &str) -> Result<(), String> {
        let status = Command::new("tmux")
            .args(["set-option", "-t", target, "status", "off"])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .map_err(|_| "Could not configure the GitCode session")?;
        if status.success() {
            // tmux < 3.3 permits DCS passthrough unconditionally; newer versions
            // gate it per window. Never enable application clipboard access globally.
            let _ = Command::new("tmux")
                .args(["set-option", "-w", "-t", target, "allow-passthrough", "on"])
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status();
            Ok(())
        } else {
            Err("Could not hide the tmux status bar in the GitCode session".into())
        }
    }

    pub fn launch(continue_session: bool) -> Result<bool, String> {
        use std::hash::{Hash, Hasher};
        if std::env::var_os(MARKER).is_some() {
            return Ok(false);
        }
        let inside_tmux = std::env::var_os("TMUX").is_some();
        if inside_tmux && !continue_session {
            return Ok(false);
        }
        let root = std::env::current_dir()
            .and_then(fs::canonicalize)
            .map_err(|_| "Could not determine the working directory")?;
        let mut hash = std::collections::hash_map::DefaultHasher::new();
        root.hash(&mut hash);
        let prefix = format!("gitcode-{:016x}-", hash.finish());
        let list = Command::new("tmux")
            .args([
                "list-sessions",
                "-F",
                "#{session_name}\t#{session_attached}",
            ])
            .output();
        let list = match list {
            Ok(output) => output,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                eprintln!("Install tmux to resume a session after disconnecting.");
                return Ok(false);
            }
            Err(_) => return Err("Could not start tmux".into()),
        };
        if continue_session && list.status.success() {
            let sessions = String::from_utf8_lossy(&list.stdout);
            if let Some(name) = sessions
                .lines()
                .filter_map(|line| line.split_once('\t'))
                .filter(|(name, _)| name.starts_with(&prefix))
                .map(|(name, _)| name)
                .next_back()
            {
                hide_managed_status(name)?;
                return attach(name, None, inside_tmux);
            }
            // GitCode launched inside an existing tmux session has no managed
            // session prefix. Locate its live pane before starting a new process.
            let panes = Command::new("tmux")
                .args([
                    "list-panes",
                    "-a",
                    "-F",
                    "#{pane_id}\t#{pane_current_path}\t#{pane_current_command}\t#{session_name}",
                ])
                .output()
                .map_err(|_| "Could not find the GitCode session")?;
            let executable = std::env::current_exe()
                .ok()
                .and_then(|p| p.file_name().map(|s| s.to_os_string()));
            let panes = String::from_utf8_lossy(&panes.stdout);
            if let Some((pane, session)) = panes
                .lines()
                .filter_map(|line| {
                    let mut fields = line.split('\t');
                    let (pane, path, command, session) = (
                        fields.next()?,
                        fields.next()?,
                        fields.next()?,
                        fields.next()?,
                    );
                    let same_project = fs::canonicalize(path).is_ok_and(|path| path == root);
                    (same_project && executable.as_deref() == Some(std::ffi::OsStr::new(command)))
                        .then_some((pane, session))
                })
                .next_back()
            {
                return attach(session, Some(pane), inside_tmux);
            }
        }
        if inside_tmux {
            return Ok(false);
        }
        let home = std::env::var_os("HOME")
            .map(PathBuf::from)
            .ok_or("HOME is not set")?;
        let path = env_file(&home)?;
        let name = format!("{prefix}{}", std::process::id());
        let executable =
            std::env::current_exe().map_err(|_| "Could not find the GitCode executable")?;
        let mut home_var = OsString::from("HOME=");
        home_var.push(&home);
        let mut launch_var = OsString::from(format!("{ENV_FILE}="));
        launch_var.push(&path);
        let mut command = Command::new("tmux");
        command
            .arg("new-session")
            .arg("-d")
            .arg("-s")
            .arg(&name)
            .arg("-c")
            .arg(&root)
            .arg("-e")
            .arg(home_var)
            .arg("-e")
            .arg(format!("{MARKER}=1"))
            .arg("-e")
            .arg(launch_var);
        // The startup header is written to scrollback once, so the detached
        // pane must start at the actual terminal size, before a client attaches.
        if let Ok((width, height)) = crossterm::terminal::size() {
            if width > 0 && height > 0 {
                command.args(["-x", &width.to_string(), "-y", &height.to_string()]);
            }
        }
        let result = command
            .arg(executable)
            .args(std::env::args_os().skip(1))
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
        if !result.is_ok_and(|status| status.success()) {
            let _ = fs::remove_file(path);
            return Err("Could not start a background GitCode session in tmux".into());
        }
        if let Err(error) = hide_managed_status(&name) {
            let _ = fs::remove_file(&path);
            let _ = Command::new("tmux")
                .args(["kill-session", "-t", &name])
                .status();
            return Err(error);
        }
        // Do not leave a credential-bearing launch file behind if the child fails
        // before reading it. The worker removes it immediately during startup.
        for _ in 0..500 {
            if !path.exists() {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        if path.exists() {
            let _ = fs::remove_file(&path);
            let _ = Command::new("tmux")
                .args(["kill-session", "-t", &name])
                .status();
            return Err("Could not pass the environment to the background GitCode session".into());
        }
        attach(&name, None, false)
    }
}

#[cfg(unix)]
pub use unix::{launch, restore_environment};
#[cfg(not(unix))]
pub fn restore_environment() -> Result<(), String> {
    Ok(())
}
#[cfg(windows)]
#[path = "detach_windows.rs"]
mod windows;
#[cfg(windows)]
pub use windows::{launch, prepare_psmux_worker};
#[cfg(not(windows))]
pub fn prepare_psmux_worker() -> Result<(), String> {
    Ok(())
}
#[cfg(not(any(unix, windows)))]
pub fn launch(_: bool) -> Result<bool, String> {
    Ok(false)
}
