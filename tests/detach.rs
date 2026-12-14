//! A disconnected terminal must not cancel the live agent turn.
#![cfg(unix)]
#![allow(clippy::unwrap_used)]

use std::process::Command;

#[test]
fn terminal_disconnect_keeps_turn_running_and_resume_reattaches() {
    for (program, flag) in [("tmux", "-V"), ("python3", "--version")] {
        let available = Command::new(program)
            .arg(flag)
            .output()
            .is_ok_and(|result| result.status.success());
        if !available {
            assert_ne!(
                std::env::var_os("GITCODE_REQUIRE_TMUX").as_deref(),
                Some(std::ffi::OsStr::new("1")),
                "{program} is required in the terminal-disconnect CI job"
            );
            eprintln!("skipping disconnect test: {program} is unavailable");
            return;
        }
    }
    for script in ["verify-detach.py", "verify-existing-tmux.py"] {
        let status = Command::new("python3")
            .arg(
                std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
                    .join("scripts")
                    .join(script),
            )
            .env("GITCODE_TEST_BINARY", env!("CARGO_BIN_EXE_gitcode"))
            .status()
            .unwrap();
        assert!(status.success(), "{script} failed");
    }
}

#[test]
fn sigterm_stops_the_foreground_worker_and_keeps_partial_batch_on_resume() {
    if Command::new("python3").arg("--version").output().is_err() {
        eprintln!("skipping SIGTERM test: python3 is required");
        return;
    }
    let status = Command::new("python3")
        .arg(
            std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("scripts")
                .join("verify-sigterm.py"),
        )
        .env("GITCODE_TEST_BINARY", env!("CARGO_BIN_EXE_gitcode"))
        .status()
        .unwrap();
    assert!(status.success(), "verify-sigterm.py failed");
}
