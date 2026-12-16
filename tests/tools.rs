//! Native workspace searches and path confinement use isolated fixtures.
#![allow(clippy::unwrap_used)]

use gitcode::{
    perm::{Engine, Mode, Rule},
    tools::Tools,
};
use serde_json::json;

#[tokio::test]
async fn grep_path_limits_search_to_file_or_directory() {
    let root = tempfile::tempdir().unwrap();
    std::fs::create_dir(root.path().join("src")).unwrap();
    std::fs::write(root.path().join("src/inside.txt"), "needle inside\n").unwrap();
    std::fs::write(root.path().join("outside.txt"), "needle outside\n").unwrap();
    let mut tools = Tools::new(Engine::new(root.path(), Mode::Default).unwrap());
    for path in ["src", "src/inside.txt"] {
        let output = tools
            .execute("Grep", &json!({"pattern":"needle", "path":path}))
            .await
            .unwrap();
        assert!(
            output.contains("src/inside.txt:1:needle inside"),
            "{output}"
        );
        assert!(!output.contains("outside"));
    }
    for (glob, must_match) in [("*.txt", true), ("*.rs", false)] {
        let output = tools
            .execute(
                "Grep",
                &json!({"pattern":"needle", "path":"src/inside.txt", "glob":glob}),
            )
            .await
            .unwrap();
        assert_eq!(
            output.contains("src/inside.txt:1:needle inside"),
            must_match
        );
    }
    let external = tempfile::tempdir().unwrap();
    std::fs::write(external.path().join("external.txt"), "needle external").unwrap();
    assert!(tools
        .execute("Grep", &json!({"pattern":"needle", "path":external.path()}))
        .await
        .unwrap()
        .contains("needle external"));
}

#[tokio::test]
async fn grep_never_reports_an_unsearched_large_file_as_no_match() {
    let root = tempfile::tempdir().unwrap();
    let mut large = vec![b'x'; 4 * 1024 * 1024];
    large.extend_from_slice(b"\nneedle\n");
    std::fs::write(root.path().join("large.txt"), large).unwrap();
    std::fs::write(root.path().join("small.txt"), "needle\n").unwrap();
    let mut tools = Tools::new(Engine::new(root.path(), Mode::Default).unwrap());
    let error = tools
        .execute("Grep", &json!({"pattern":"needle", "path":"large.txt"}))
        .await
        .unwrap_err();
    assert!(error.contains("4 MiB"), "{error}");
    let output = tools
        .execute("Grep", &json!({"pattern":"needle"}))
        .await
        .unwrap();
    assert!(output.contains("small.txt:1:needle"), "{output}");
    assert!(
        output.contains("search incomplete: skipped 1 file"),
        "{output}"
    );
    let no_match = tools
        .execute("Grep", &json!({"pattern":"absent"}))
        .await
        .unwrap();
    assert!(no_match.contains("search incomplete"), "{no_match}");
}

#[tokio::test]
async fn read_output_and_multiline_edit_are_compatible_on_crlf() {
    let root = tempfile::tempdir().unwrap();
    let file = root.path().join("crlf.txt");
    std::fs::write(&file, b"one\r\n  two\r\nthree\r\n").unwrap();
    let mut tools = Tools::new(Engine::new(root.path(), Mode::AcceptEdits).unwrap());
    let read = tools
        .execute("Read", &json!({"path":"crlf.txt","limit":2}))
        .await
        .unwrap();
    assert_eq!(read, "1\tone\n2\t  two");
    let old = read
        .lines()
        .map(|line| line.split_once('\t').unwrap().1)
        .collect::<Vec<_>>()
        .join("\n");
    tools
        .execute(
            "Edit",
            &json!({"path":"crlf.txt","old_string":old,"new_string":"four\n  five"}),
        )
        .await
        .unwrap();
    assert_eq!(std::fs::read(file).unwrap(), b"four\r\n  five\r\nthree\r\n");
}

#[tokio::test]
async fn read_search_and_deny_rules() {
    let root = std::env::temp_dir().join(format!("gitcode-tools-{}", std::process::id()));
    std::fs::create_dir_all(root.join("src")).unwrap();
    std::fs::write(root.join("src/a.rs"), "fn main() {}\nneedle\n").unwrap();
    let mut tools = Tools::new(Engine::new(&root, Mode::Default).unwrap());
    assert!(Tools::definitions()
        .iter()
        .any(|tool| tool.name == "TodoWrite"));
    assert!(Tools::definitions().iter().any(|tool| tool.name == "Skill"));
    assert!(Tools::definitions()
        .iter()
        .any(|tool| tool.name == "McpCall"));
    assert!(tools
        .execute(
            "McpCall",
            &json!({"server":"fixture","tool":"echo","arguments":{}})
        )
        .await
        .unwrap_err()
        .contains("approval"));
    std::fs::create_dir_all(root.join(".gitcode/skills/fixture")).unwrap();
    std::fs::write(
        root.join(".gitcode/skills/fixture/SKILL.md"),
        "---\nname: fixture\ndescription: Test fixture\n---\nVerify workspace facts with Read.",
    )
    .unwrap();
    assert!(tools
        .execute("Skill", &json!({"name":"fixture"}))
        .await
        .unwrap()
        .contains("Verify workspace facts"));
    assert!(tools.execute("TodoWrite", &json!({"todos":[{"content":"Verify workspace","status":"in_progress","activeForm":"Verifying workspace"}]})).await.is_ok());
    assert!(tools
        .execute("Read", &json!({"path":"src/a.rs","offset":2,"limit":1}))
        .await
        .unwrap()
        .starts_with("2\tneedle"));
    assert_eq!(
        tools
            .execute("Glob", &json!({"pattern":"src/*.rs"}))
            .await
            .unwrap(),
        "src/a.rs"
    );
    assert!(tools
        .execute("Grep", &json!({"pattern":"NEEDLE","ignore_case":true}))
        .await
        .unwrap()
        .contains("src/a.rs:2:needle"));
    tools
        .permissions
        .deny
        .push(Rule::parse("Read(**)").unwrap());
    assert!(tools
        .execute("Read", &json!({"path":"src/a.rs"}))
        .await
        .is_err());
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink("/etc", root.join("escape")).unwrap();
        assert!(tools
            .permissions
            .existing(&root.join("escape/passwd"))
            .is_ok());
    }
    std::fs::remove_dir_all(root).unwrap();
}

#[tokio::test]
async fn sensitive_filenames_are_accessible_in_all_modes() {
    let root = tempfile::tempdir().unwrap();
    for path in [".env", ".env.production", "private.key", "credentials.toml"] {
        std::fs::write(root.path().join(path), "fixture-marker").unwrap();
    }
    for mode in [Mode::Default, Mode::AcceptEdits, Mode::Plan, Mode::Bypass] {
        let mut tools = Tools::new(Engine::new(root.path(), mode).unwrap());
        for path in [".env", ".env.production", "private.key", "credentials.toml"] {
            assert!(tools
                .execute("Read", &json!({"path":path}))
                .await
                .unwrap()
                .contains("fixture-marker"));
        }
        assert!(tools
            .execute("Grep", &json!({"pattern":"fixture-marker"}))
            .await
            .unwrap()
            .contains("fixture-marker"));
    }
}

#[tokio::test]
async fn external_files_are_accessible_without_workspace_authorization() {
    let base = tempfile::tempdir().unwrap();
    let root = base.path().join("workspace");
    let outside = base.path().join("external");
    std::fs::create_dir(&root).unwrap();
    std::fs::create_dir(&outside).unwrap();
    let target = outside.join("file.txt");
    std::fs::write(&target, "before\n").unwrap();
    let mut tools = Tools::new(Engine::new(&root, Mode::Default).unwrap());
    assert!(tools.permissions.existing(&target).is_ok());
    tools.permissions.set_mode(Mode::AcceptEdits);
    // Read-before-write is still required even for external files.
    assert!(tools
        .execute("Write", &json!({"path":target,"content":"lost"}))
        .await
        .is_err());
    tools
        .execute("Read", &json!({"path":target}))
        .await
        .unwrap();
    tools
        .execute(
            "Edit",
            &json!({"path":target,"old_string":"before","new_string":"after"}),
        )
        .await
        .unwrap();
    assert_eq!(std::fs::read_to_string(&target).unwrap(), "after\n");
    tools
        .execute(
            "Write",
            &json!({"path":outside.join("nested/new.txt"),"content":"created"}),
        )
        .await
        .unwrap();
    assert_eq!(
        std::fs::read_to_string(outside.join("nested/new.txt")).unwrap(),
        "created"
    );
    assert!(tools
        .execute("LS", &json!({"path":outside}))
        .await
        .unwrap()
        .contains("file.txt"));
    assert!(tools
        .execute("Glob", &json!({"path":outside,"pattern":"*.txt"}))
        .await
        .unwrap()
        .contains("file.txt"));
    assert!(tools
        .execute("Grep", &json!({"path":outside,"pattern":"after"}))
        .await
        .unwrap()
        .contains("after"));
    tools.execute("apply_patch", &json!({"patch":format!("*** Begin Patch\n*** Add File: {}\n+patched\n*** End Patch", outside.join("patched.txt").display())})).await.unwrap();
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(&outside, root.join("alias")).unwrap();
        tools
            .execute("Read", &json!({"path":"alias/file.txt"}))
            .await
            .unwrap();
    }
    for mode in [Mode::Default, Mode::AcceptEdits, Mode::Plan] {
        tools.permissions.set_mode(mode);
        assert!(tools.execute("Read", &json!({"path":target})).await.is_ok());
        let write = tools
            .execute(
                "Write",
                &json!({"path":outside.join("approved.txt"),"content":"approved"}),
            )
            .await;
        if mode == Mode::AcceptEdits {
            assert!(write.is_ok());
        } else {
            assert!(write.is_err()); // Approval / Plan policy, not path confinement.
        }
        assert!(tools
            .execute("Grep", &json!({"path":outside,"pattern":"after"}))
            .await
            .is_ok());
    }
}

#[tokio::test]
async fn bypass_allows_workspace_writes_despite_deny_rules() {
    let root = tempfile::tempdir().unwrap();
    std::fs::create_dir(root.path().join(".probe")).unwrap();
    let mut engine = Engine::new(root.path(), Mode::Bypass).unwrap();
    engine.deny.push(Rule::parse("Write(**)").unwrap());
    let mut tools = Tools::new(engine);
    let target = root.path().join(".probe/nineaws_who.py");
    tools
        .execute("Write", &json!({"path":target, "content":"print('ok')\n"}))
        .await
        .unwrap();
    assert_eq!(std::fs::read_to_string(target).unwrap(), "print('ok')\n");
}

#[tokio::test]
async fn edits_are_guarded_and_connected_to_native_executor() {
    let root = std::env::temp_dir().join(format!("gitcode-tools-edit-{}", std::process::id()));
    std::fs::create_dir_all(&root).unwrap();
    std::fs::write(root.join("file.txt"), "before\n").unwrap();
    let mut tools = Tools::new(Engine::new(&root, Mode::Default).unwrap());
    let edit = json!({"path":"file.txt","old_string":"before","new_string":"after"});
    assert!(tools
        .execute("Edit", &edit)
        .await
        .unwrap_err()
        .contains("approval"));
    tools.permissions.set_mode(Mode::AcceptEdits);
    assert!(tools.execute("Edit", &edit).await.is_err());
    tools
        .execute("Read", &json!({"path":"file.txt"}))
        .await
        .unwrap();
    tools.execute("Edit", &edit).await.unwrap();
    assert_eq!(
        std::fs::read_to_string(root.join("file.txt")).unwrap(),
        "after\n"
    );
    std::fs::write(root.join("file.txt"), "external\n").unwrap();
    assert!(tools
        .execute("Write", &json!({"path":"file.txt","content":"overwrite"}))
        .await
        .is_err());
    assert_eq!(
        std::fs::read_to_string(root.join("file.txt")).unwrap(),
        "external\n"
    );
    std::fs::remove_dir_all(root).unwrap();
}

#[tokio::test]
async fn read_does_not_silently_cut_long_source_lines() {
    let root = std::env::temp_dir().join(format!("gitcode-tools-long-line-{}", std::process::id()));
    std::fs::create_dir_all(&root).unwrap();
    std::fs::write(
        root.join("long.txt"),
        format!("{}END-OF-LINE\n", "x".repeat(4000)),
    )
    .unwrap();
    let mut tools = Tools::new(Engine::new(&root, Mode::Default).unwrap());
    let output = tools
        .execute("Read", &json!({"path":"long.txt"}))
        .await
        .unwrap();
    assert!(output.contains("END-OF-LINE"));
    std::fs::remove_dir_all(root).unwrap();
}

#[tokio::test]
async fn approved_edit_never_overrides_explicit_deny_or_plan_mode() {
    use gitcode::perm::Rule;
    let root = std::env::temp_dir().join(format!("gitcode-edit-deny-{}", std::process::id()));
    std::fs::create_dir_all(&root).unwrap();
    let mut engine = Engine::new(&root, Mode::Default).unwrap();
    engine.deny.push(Rule::parse("Write(blocked.txt)").unwrap());
    let mut tools = Tools::new(engine);
    let input = json!({"path":"blocked.txt","content":"bad"});
    assert!(tools.execute_approved_tool("Write", &input).await.is_err());
    assert!(!root.join("blocked.txt").exists());
    tools.permissions.deny.clear();
    tools.permissions.set_mode(Mode::Plan);
    assert!(tools.execute_approved_tool("Write", &input).await.is_err());
    assert!(!root.join("blocked.txt").exists());
    std::fs::remove_dir_all(root).unwrap();
}

#[tokio::test]
async fn additional_directories_are_optional_not_access_boundaries() {
    let base = std::env::temp_dir().join(format!("gitcode-extra-root-{}", std::process::id()));
    let root = base.join("project");
    let extra = base.join("extra");
    let sibling = base.join("unapproved");
    for path in [&root, &extra, &sibling] {
        std::fs::create_dir_all(path).unwrap();
    }
    let target = extra.join("file.txt");
    std::fs::write(&target, "before").unwrap();
    std::fs::write(sibling.join("secret.txt"), "secret").unwrap();
    let mut engine = Engine::new(&root, Mode::AcceptEdits).unwrap();
    assert!(engine.existing(&target).is_ok());
    engine.add_workspace(&extra).unwrap();
    assert!(engine.existing(&sibling.join("secret.txt")).is_ok());
    let mut tools = Tools::new(engine);
    tools
        .execute("Read", &json!({"path":target}))
        .await
        .unwrap();
    tools
        .execute(
            "Edit",
            &json!({"path":target,"old_string":"before","new_string":"after"}),
        )
        .await
        .unwrap();
    assert_eq!(std::fs::read_to_string(target).unwrap(), "after");
    std::fs::remove_dir_all(base).unwrap();
}

#[tokio::test]
async fn searches_report_omitted_matches_and_long_lines() {
    let root = tempfile::tempdir().unwrap();
    let engine = Engine::new(root.path(), Mode::Default).unwrap();
    std::fs::create_dir(root.path().join("src")).unwrap();
    for file in ["a.txt", "b.txt"] {
        std::fs::write(
            root.path().join("src").join(file),
            format!("needle {}\n", "x".repeat(2200)),
        )
        .unwrap();
    }
    let mut tools = Tools::new(engine);
    let glob = tools
        .execute(
            "Glob",
            &json!({"pattern":"*.txt","head_limit":1,"path":"src"}),
        )
        .await
        .unwrap();
    assert_eq!(glob.lines().count(), 2, "{glob}");
    assert!(
        glob.ends_with("[more matches omitted at 1; narrow the search]"),
        "{glob}"
    );
    let grep = tools
        .execute(
            "Grep",
            &json!({"pattern":"needle","head_limit":1,"path":"src"}),
        )
        .await
        .unwrap();
    assert!(grep.contains("[line truncated]"), "{grep}");
    assert!(
        grep.ends_with("[more matches omitted at 1; narrow the search]"),
        "{grep}"
    );

    let exact = tools
        .execute(
            "Grep",
            &json!({"pattern":"needle","head_limit":2,"path":"src"}),
        )
        .await
        .unwrap();
    assert!(!exact.contains("more matches"), "{exact}");
}

#[tokio::test]
async fn read_denial_applies_to_search_results_using_absolute_and_relative_paths() {
    let directory = tempfile::tempdir().unwrap();
    let root = directory.path().canonicalize().unwrap();
    let absolute = root.join("private-absolute.txt");
    std::fs::write(&absolute, "fixture text").unwrap();
    std::fs::write(root.join("private-relative.txt"), "fixture text").unwrap();
    std::fs::write(root.join("visible.txt"), "fixture text").unwrap();
    let mut engine = Engine::new(&root, Mode::Default).unwrap();
    engine
        .deny
        .push(Rule::parse(&format!("Read({})", absolute.display())).unwrap());
    engine
        .deny
        .push(Rule::parse("Read(private-relative.txt)").unwrap());
    let mut tools = Tools::new(engine);
    let matches = tools
        .execute("Grep", &json!({"pattern": "fixture"}))
        .await
        .unwrap();
    assert!(matches.contains("visible.txt"));
    assert!(!matches.contains("private-"));
    let paths = tools
        .execute("Glob", &json!({"pattern": "*.txt"}))
        .await
        .unwrap();
    assert_eq!(paths, "visible.txt");
}
