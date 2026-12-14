//! Exercise the real /diff handler against a disposable Git worktree.
#![allow(clippy::unwrap_used)]

use gitcode::{
    agent::Agent,
    perm::{Engine, Mode},
    provider::transport::Client,
    tools::Tools,
    tui::{commands::execute_command, statusbar::Status},
};
use std::{path::Path, process::Command, time::Duration};

fn git(root: &Path, args: &[&str]) {
    let output = Command::new("git")
        .current_dir(root)
        .args(args)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
}

#[tokio::test]
async fn diff_reports_staged_and_unstaged_and_marks_its_preview_boundary() {
    let root = tempfile::tempdir().unwrap();
    git(root.path(), &["init", "-b", "main"]);
    std::fs::write(root.path().join("file.txt"), "staged record\n").unwrap();
    git(root.path(), &["add", "--", "file.txt"]);
    let mut agent = Agent {
        client: Client::new(
            "http://127.0.0.1:9",
            None,
            false,
            Duration::from_millis(100),
        )
        .unwrap(),
        tools: Tools::new(Engine::new(root.path(), Mode::Default).unwrap()),
        model: "fixture".into(),
        system: String::new(),
        max_turns: 4,
        max_tokens: 128,
        compaction: gitcode::agent::context::Compaction::new(64_000, 0.9),
    };
    let mut messages = vec![];
    let mut status = Status::default();
    let staged = execute_command("/diff", &mut agent, &mut messages, &mut status, 160)
        .await
        .unwrap()
        .unwrap()
        .join("\n");
    assert!(staged.contains("Staged changes"), "{staged}");
    assert!(staged.contains("+staged record"), "{staged}");
    assert!(staged.contains("Unstaged changes"), "{staged}");
    assert!(staged.contains("No changes."), "{staged}");
    assert!(!staged.contains("Diff truncated"), "{staged}");

    let mut updated = "unstaged marker\n".to_owned();
    for index in 0..30 {
        updated.push_str(&format!("extra line {index}\n"));
    }
    std::fs::write(root.path().join("file.txt"), updated).unwrap();
    let mixed = execute_command("/diff", &mut agent, &mut messages, &mut status, 160)
        .await
        .unwrap()
        .unwrap()
        .join("\n");
    assert!(mixed.contains("+staged record"), "{mixed}");
    assert!(mixed.contains("+unstaged marker"), "{mixed}");
    assert!(
        mixed.contains("Diff truncated. Full output: git diff."),
        "{mixed}"
    );
    assert!(!mixed.contains("extra line 29"), "{mixed}");
}
