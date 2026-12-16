//! M8 storage and confined memory coverage, using only disposable explicit homes.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use gitcode::credentials;
mod provider {
    pub use gitcode::provider::canonical;
}
#[path = "../src/session/memory.rs"]
mod memory;
#[path = "../src/session/title.rs"]
#[allow(dead_code)] // Integration tests exercise persisted titles, not the provider refinements.
pub(crate) mod title;
mod session {
    pub(crate) use crate::title;
}
#[path = "../src/session/store.rs"]
#[allow(dead_code)] // This isolated path-level suite exercises only part of the store API.
mod store;

use gitcode::provider::canonical::{Content, Message, Role};
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use store::{SessionStore, MAX_SESSION_BYTES};

static NEXT: AtomicU64 = AtomicU64::new(0);
struct Fixture {
    base: PathBuf,
    home: PathBuf,
    project: PathBuf,
}
impl Fixture {
    fn new() -> Self {
        let base = std::env::temp_dir().join(format!(
            "gitcode-m8-{}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir_all(&base).unwrap();
        let base = fs::canonicalize(base).unwrap();
        let home = base.join("home");
        let project = base.join("Project name.with spaces");
        fs::create_dir_all(&home).unwrap();
        fs::create_dir_all(&project).unwrap();
        Self {
            base,
            home,
            project,
        }
    }
    fn store(&self) -> SessionStore {
        SessionStore::open(&self.home, &self.project).unwrap()
    }
    fn path(&self, store: &SessionStore, id: &str) -> PathBuf {
        store.directory().join(format!("{id}.jsonl"))
    }
}
impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.base);
    }
}

#[test]
fn resume_list_skips_empty_sessions_without_deleting_them() {
    let f = Fixture::new();
    let store = f.store();
    let empty = store.create("gitcode session", None).unwrap();
    let conversation = store.create("chat", None).unwrap();
    store
        .append(&conversation.id, &Message::text(Role::User, "hello"))
        .unwrap();
    assert_eq!(store.list().unwrap().len(), 2);
    let visible = store.list_nonempty().unwrap();
    assert_eq!(visible.len(), 1);
    assert_eq!(visible[0].id, conversation.id);
    assert!(store.resume(&empty.id).unwrap().messages.is_empty());
}

#[test]
fn broken_committed_record_does_not_hide_healthy_chats_or_mutate_the_journal() {
    let f = Fixture::new();
    let store = f.store();
    let old = store.create("Older", None).unwrap();
    let latest = store.create("Latest", None).unwrap();
    for chat in [&old, &latest] {
        store
            .append(&chat.id, &Message::text(Role::User, "saved"))
            .unwrap();
    }
    let healthy = store.list_nonempty().unwrap();
    let broken = store.create("Broken", None).unwrap();
    store
        .append(&broken.id, &Message::text(Role::User, "not a fallback"))
        .unwrap();
    let damaged_path = f.path(&store, &broken.id);
    OpenOptions::new()
        .append(true)
        .open(&damaged_path)
        .unwrap()
        .write_all(b"broken record\n")
        .unwrap();
    let before = fs::read(&damaged_path).unwrap();
    let _empty = store.create("Empty", None).unwrap();
    assert_eq!(store.list().unwrap().len(), 3);
    let candidates = store.list_nonempty().unwrap();
    assert_eq!(candidates.len(), 2);
    assert_eq!(candidates[0].id, healthy[0].id);
    assert_eq!(candidates[1].id, healthy[1].id);
    assert_eq!(store.resumable().unwrap().skipped_invalid, 1);
    let error = store.resume(&broken.id).unwrap_err().to_string();
    assert!(
        error.contains(&broken.id) && error.contains("line 3"),
        "{error}"
    );
    assert!(store
        .append(&broken.id, &Message::text(Role::User, "no repair"))
        .is_err());
    assert_eq!(fs::read(&damaged_path).unwrap(), before);
}

#[test]
fn canonical_storage_paths_are_checked_after_the_root_is_complete() {
    let f = Fixture::new();
    let home = fs::canonicalize(&f.home).unwrap();
    let project = fs::canonicalize(&f.project).unwrap();
    #[cfg(windows)]
    assert!(matches!(
        home.components().next(),
        Some(std::path::Component::Prefix(prefix))
            if matches!(prefix.kind(), std::path::Prefix::VerbatimDisk(_))
    ));
    store::reject_symlinks(&home).unwrap();
    store::reject_symlinks(&project).unwrap();
    // PathBuf::join normalizes parent components on Windows verbatim paths.
    // Preserve the actual untrusted spelling to exercise traversal rejection.
    let mut traversal = home.as_os_str().to_os_string();
    #[cfg(windows)]
    traversal.push(r"\..\outside");
    #[cfg(not(windows))]
    traversal.push("/../outside");
    assert!(store::reject_symlinks(Path::new(&traversal)).is_err());
    let mut mixed_traversal = home.as_os_str().to_os_string();
    mixed_traversal.push("/../outside");
    assert!(store::reject_symlinks(Path::new(&mixed_traversal)).is_err());
    let store = SessionStore::open(&home, &project).unwrap();
    let session = store.create("Canonical storage", None).unwrap();
    store
        .append(&session.id, &Message::text(Role::User, "saved"))
        .unwrap();
    assert_eq!(store.resume(&session.id).unwrap().messages.len(), 1);
}

#[test]
fn canonical_roundtrip_metadata_list_and_stable_project_slug() {
    let f = Fixture::new();
    let store = f.store();
    assert_eq!(store.directory(), f.store().directory());
    assert!(store
        .directory()
        .file_name()
        .unwrap()
        .to_str()
        .unwrap()
        .bytes()
        .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-'));
    let session = store
        .create("Original", Some("feature/test".into()))
        .unwrap();
    let message = Message {
        role: Role::Assistant,
        content: vec![
            Content::Text {
                text: "line 1\nline 2".into(),
            },
            Content::Thinking {
                thinking: "reason".into(),
                signature: Some("opaque".into()),
                encrypted_content: Some("encrypted".into()),
            },
            Content::ToolUse {
                id: "call-1".into(),
                name: "read".into(),
                input: serde_json::json!({"path":"file"}),
            },
            Content::ToolResult {
                tool_use_id: "call-1".into(),
                content: "result".into(),
                is_error: false,
            },
            Content::Image {
                media_type: "image/png".into(),
                data: "AA==".into(),
            },
            Content::Document {
                media_type: "application/pdf".into(),
                data: "AA==".into(),
            },
        ],
    };
    store.append(&session.id, &message).unwrap();
    let before = fs::read(f.path(&store, &session.id)).unwrap();
    store.update_metadata(&session.id, "Renamed", None).unwrap();
    assert!(fs::read(f.path(&store, &session.id))
        .unwrap()
        .starts_with(&before));
    let loaded = f.store().resume(&session.id).unwrap();
    assert_eq!(loaded.project, f.project);
    assert_eq!(loaded.messages, vec![message]);
    assert_eq!(loaded.metadata.title, "Renamed");
    assert_eq!(
        loaded.metadata.created_at_ms,
        session.metadata.created_at_ms
    );
    assert!(loaded.metadata.updated_at_ms >= session.metadata.created_at_ms);
    assert_eq!(loaded.metadata.branch, None);
    let list = store.list().unwrap();
    assert_eq!(list.len(), 1);
    assert_eq!(list[0].id, session.id);
    assert_eq!(list[0].metadata, loaded.metadata);
    assert_eq!(list[0].message_count, 1);
    assert_eq!(list[0].interrupted_bytes, 0);
}

#[test]
fn fork_copies_only_committed_prefix_and_preserves_source() {
    let f = Fixture::new();
    let store = f.store();
    let source = store.create("Source", Some("main".into())).unwrap();
    for text in ["first", "second"] {
        store
            .append(&source.id, &Message::text(Role::User, text))
            .unwrap();
    }
    let before = fs::read(f.path(&store, &source.id)).unwrap();
    let fork = store.fork(&source.id, 1, "Fork").unwrap();
    assert_ne!(fork.id, source.id);
    assert_eq!(fork.messages, vec![Message::text(Role::User, "first")]);
    assert_eq!(
        fork.metadata.forked_from.as_deref(),
        Some(source.id.as_str())
    );
    assert_eq!(fork.metadata.branch.as_deref(), Some("main"));
    assert_eq!(store.resume(&fork.id).unwrap().messages, fork.messages);
    assert!(store.fork(&source.id, 3, "Invalid").is_err());
    assert_eq!(fs::read(f.path(&store, &source.id)).unwrap(), before);
    assert!(store
        .fork(&source.id, 0, "Empty")
        .unwrap()
        .messages
        .is_empty());
}

#[test]
fn interrupted_tail_is_ignored_then_removed_without_inventing_a_message() {
    let f = Fixture::new();
    let store = f.store();
    let s = store.create("Recovery", None).unwrap();
    store
        .append(&s.id, &Message::text(Role::User, "saved"))
        .unwrap();
    let path = f.path(&store, &s.id);
    let committed = fs::read(&path).unwrap();
    let tail = b"{\"schema_version\":1,\"type\":\"message\",\"message\":";
    OpenOptions::new()
        .append(true)
        .open(&path)
        .unwrap()
        .write_all(tail)
        .unwrap();
    let resumed = store.resume(&s.id).unwrap();
    assert_eq!(resumed.interrupted_bytes, tail.len() as u64);
    assert_eq!(resumed.messages.len(), 1);
    assert_eq!(
        store.list().unwrap()[0].interrupted_bytes,
        tail.len() as u64
    );
    assert_eq!(fs::read(&path).unwrap().len(), committed.len() + tail.len());
    store
        .append(&s.id, &Message::text(Role::Assistant, "next"))
        .unwrap();
    let bytes = fs::read(&path).unwrap();
    assert!(bytes.starts_with(&committed));
    assert_eq!(store.resume(&s.id).unwrap().interrupted_bytes, 0);
    assert_eq!(store.resume(&s.id).unwrap().messages.len(), 2);
    // Even syntactically valid JSON without a newline is not a committed record.
    let last = bytes[committed.len()..bytes.len() - 1].to_vec();
    OpenOptions::new()
        .append(true)
        .open(path)
        .unwrap()
        .write_all(&last)
        .unwrap();
    assert_eq!(store.resume(&s.id).unwrap().messages.len(), 2);
}

#[test]
fn corrupt_complete_records_missing_header_and_future_schema_fail_closed() {
    let f = Fixture::new();
    let store = f.store();
    for data in [b"".as_slice(), b"{\"partial\":", b"{}\n", b"not json\n"] {
        let s = store.create("Invalid", None).unwrap();
        fs::write(f.path(&store, &s.id), data).unwrap();
        assert!(store.resume(&s.id).is_err());
        assert!(store
            .append(&s.id, &Message::text(Role::User, "no repair"))
            .is_err());
        assert_eq!(fs::read(f.path(&store, &s.id)).unwrap(), data);
    }
    let s = store.create("Future", None).unwrap();
    let path = f.path(&store, &s.id);
    let bytes = fs::read_to_string(&path)
        .unwrap()
        .replace("\"schema_version\":1", "\"schema_version\":999");
    fs::write(&path, bytes).unwrap();
    assert!(store.resume(&s.id).is_err());
    assert!(store.list().is_err());
    // An empty chat is created when the TUI starts. It must not turn a failure
    // into an empty or misleadingly successful --continue.
    store.create_auto(None).unwrap();
    let error = store.list_nonempty().unwrap_err().to_string();
    assert!(
        error.contains("No recoverable chats") && error.contains("logs: 5"),
        "{error}"
    );
}

#[test]
fn wrong_project_header_invalid_ids_and_oversize_are_rejected() {
    let f = Fixture::new();
    let store = f.store();
    for id in ["", "../outside", "/tmp/session", "a/b", "a.jsonl", "A", "."] {
        assert!(store.resume(id).is_err());
    }
    let s = store.create("Bound", None).unwrap();
    let path = f.path(&store, &s.id);
    let original = fs::read(&path).unwrap();
    let large = Message::text(Role::User, "x".repeat(MAX_SESSION_BYTES as usize));
    assert!(store.append(&s.id, &large).is_err());
    assert_eq!(fs::read(&path).unwrap(), original);
    OpenOptions::new()
        .write(true)
        .open(&path)
        .unwrap()
        .set_len(MAX_SESSION_BYTES + 1)
        .unwrap();
    assert!(store.resume(&s.id).is_err());
    fs::write(&path, &original).unwrap();
    let mut record: serde_json::Value = serde_json::from_slice(&original).unwrap();
    record["project"] = serde_json::json!(f.home);
    fs::write(&path, format!("{}\n", record)).unwrap();
    assert!(store.resume(&s.id).is_err());
}

#[cfg(unix)]
#[test]
fn private_modes_symlinks_hardlinks_and_unsafe_existing_modes() {
    use std::os::unix::fs::{symlink, PermissionsExt};
    let f = Fixture::new();
    let store = f.store();
    let s = store.create("Private", None).unwrap();
    let path = f.path(&store, &s.id);
    assert_eq!(
        fs::metadata(&path).unwrap().permissions().mode() & 0o777,
        0o600
    );
    for path in [
        f.home.join(".gitcode"),
        f.home.join(".gitcode/sessions"),
        store.directory().to_path_buf(),
    ] {
        assert_eq!(
            fs::metadata(path).unwrap().permissions().mode() & 0o777,
            0o700
        );
    }
    let alias = store.directory().join("alias.jsonl");
    symlink(&path, &alias).unwrap();
    assert!(store.resume("alias").is_err());
    assert!(store.list().is_err());
    assert!(store.list_nonempty().is_err());
    fs::remove_file(alias).unwrap();
    let hardlink = f.base.join("hardlink");
    fs::hard_link(&path, &hardlink).unwrap();
    assert!(store.resume(&s.id).is_err());
    fs::remove_file(hardlink).unwrap();
    fs::set_permissions(&path, fs::Permissions::from_mode(0o644)).unwrap();
    assert!(store.resume(&s.id).is_err());
    let other = Fixture::new();
    symlink(&f.home, other.home.join(".gitcode")).unwrap();
    assert!(SessionStore::open(&other.home, &other.project).is_err());
    let project_alias = f.base.join("project-alias");
    symlink(&f.project, &project_alias).unwrap();
    assert!(SessionStore::open(&f.home, project_alias).is_err());
}

#[tokio::test]
async fn blocking_api_can_be_used_from_spawn_blocking_and_parallel_appends_are_serialized() {
    let f = Fixture::new();
    let store = f.store();
    let s = store.create("Parallel", None).unwrap();
    let mut tasks = Vec::new();
    for i in 0..12 {
        let store = store.clone();
        let id = s.id.clone();
        tasks.push(tokio::task::spawn_blocking(move || {
            store.append(&id, &Message::text(Role::User, format!("message-{i}")))
        }));
    }
    for task in tasks {
        task.await.unwrap().unwrap();
    }
    let resumed = tokio::task::spawn_blocking(move || store.resume(&s.id))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(resumed.messages.len(), 12);
}

#[test]
fn whole_session_batch_is_recovered_or_ignored_and_retries_deduplicate() {
    let f = Fixture::new();
    let store = f.store();
    let s = store.create("Batch integrity", None).unwrap();
    let prompt = Message::text(Role::User, "existing prompt");
    store.append(&s.id, &prompt).unwrap();
    let step = Message::text(Role::Assistant, "saved result");
    let end = Message::text(Role::User, "next question");
    let messages = [step.clone(), end.clone()];
    store.append_checked(&s.id, 1, &messages).unwrap();
    store.append_checked(&s.id, 1, &messages).unwrap();
    assert!(store
        .append_checked(
            &s.id,
            1,
            &[Message::text(Role::Assistant, "stale other result")]
        )
        .is_err());
    assert_eq!(
        store.resume(&s.id).unwrap().messages,
        [prompt.clone(), step, end]
    );
    let path = f.path(&store, &s.id);
    let metadata = fs::metadata(&path).unwrap();
    OpenOptions::new()
        .write(true)
        .open(path)
        .unwrap()
        .set_len(metadata.len() - 2)
        .unwrap();
    let recovered = store.resume(&s.id).unwrap();
    assert!(recovered.interrupted_bytes > 0);
    assert_eq!(recovered.messages, [prompt]);
    store.append_checked(&s.id, 1, &messages).unwrap();
    assert_eq!(store.resume(&s.id).unwrap().messages.len(), 3);
}

#[test]
fn a_chat_has_only_one_live_writer_and_can_reopen_after_release() {
    let f = Fixture::new();
    let first = f.store();
    let second = f.store();
    let chat = first.create("Shared", None).unwrap();
    let lease = first.claim_writer(&chat.id).unwrap();
    assert!(second.claim_writer(&chat.id).is_err());
    assert_eq!(second.resume(&chat.id).unwrap().id, chat.id);
    drop(lease);
    assert!(second.claim_writer(&chat.id).is_ok());
}

#[test]
fn cold_edges_show_recent_legacy_and_grouped_records_but_do_not_validate_middle() {
    let f = Fixture::new();
    let writer = f.store();
    let chat = writer.create("Large named chat", None).unwrap();
    let path = f.path(&writer, &chat.id);
    // Complete ordinary records in a journal wider than both preview windows.
    let rows = (0..220)
        .map(|id| Message::text(Role::User, format!("{id:03} {}", "x".repeat(2_100))))
        .collect::<Vec<_>>();
    writer.append_many(&chat.id, &rows[..110]).unwrap();
    writer.append_many(&chat.id, &rows[110..]).unwrap();
    let exact = Message::text(Role::Assistant, "last complete legacy record");
    writer.append(&chat.id, &exact).unwrap();
    let mut dirty = OpenOptions::new().append(true).open(&path).unwrap();
    dirty.write_all(b"{\"type\": ").unwrap();
    drop(dirty);
    let before = fs::read(&path).unwrap();
    let cold = f.store();
    let listed = cold.preview_listing().unwrap();
    assert_eq!(listed.sessions.len(), 1);
    assert_eq!(listed.sessions[0].metadata.title, "Large named chat");
    assert_eq!(
        listed.sessions[0].message_count,
        store::UNCOUNTED_SESSION_MESSAGES
    );
    let recent = cold.preview_recent(&chat.id, 96).unwrap();
    assert_eq!(recent.len(), 96);
    assert_eq!(recent.first(), Some(&rows[125]));
    assert_eq!(recent.last(), Some(&exact));
    assert_eq!(fs::read(&path).unwrap(), before);
    let mut broken = before;
    let line = broken.iter().position(|&b| b == b'\n').unwrap() + 1;
    broken[line] = b'!';
    fs::write(&path, broken).unwrap();
    // The full canonical reader must still reject the invalid committed row.
    assert!(cold
        .resume_cancelable(&chat.id, &std::sync::atomic::AtomicBool::new(false))
        .is_err());
}

#[test]
fn memory_hierarchy_fallback_imports_and_override_order() {
    let f = Fixture::new();
    let cwd = f.project.join("src/nested");
    fs::create_dir_all(&cwd).unwrap();
    fs::write(f.home.join("AGENTS.md"), "global\n").unwrap();
    fs::write(f.project.join("GITCODE.md"), "root\n@rules.md\nafter\n").unwrap();
    fs::write(f.project.join("CLAUDE.md"), "ignored\n").unwrap();
    fs::write(f.project.join("rules.md"), "imported\n").unwrap();
    fs::write(f.project.join("src/CLAUDE.md"), "source\n").unwrap();
    fs::write(cwd.join("AGENTS.md"), "leaf\n@../../rules.md\n").unwrap();
    let loaded = memory::load(&f.home, &f.project, cwd).unwrap();
    assert_eq!(
        loaded.text,
        "global\nroot\nimported\nafter\nsource\nleaf\nimported\n"
    );
    assert_eq!(loaded.sources.len(), 6);
}

#[test]
fn memory_loads_canonical_unicode_paths_and_confined_imports() {
    let f = Fixture::new();
    let home = f.home.canonicalize().unwrap();
    let project = f.project.canonicalize().unwrap();
    let cwd = project.join("nested space-данные");
    fs::create_dir_all(&cwd).unwrap();
    let cwd = cwd.canonicalize().unwrap();
    #[cfg(windows)]
    assert!(matches!(
        cwd.components().next(),
        Some(std::path::Component::Prefix(prefix)) if prefix.kind().is_verbatim()
    ));
    fs::write(home.join("GITCODE.md"), "home\n").unwrap();
    fs::write(project.join("GITCODE.md"), "project\n").unwrap();
    fs::write(cwd.join("GITCODE.md"), "nested\n@../rules.md\n").unwrap();
    fs::write(project.join("rules.md"), "confined import\n").unwrap();
    let loaded = memory::load(&home, &project, &cwd).unwrap();
    assert_eq!(loaded.text, "home\nproject\nnested\nconfined import\n");
    assert_eq!(loaded.sources.len(), 4);
    fs::write(cwd.join("GITCODE.md"), "@../../outside.md\n").unwrap();
    assert!(memory::load(&home, &project, &cwd).is_err());
}

#[test]
fn memory_rejects_escapes_cycles_missing_imports_invalid_utf8_and_size_limits() {
    let f = Fixture::new();
    let entry = f.project.join("GITCODE.md");
    assert!(memory::load(&f.home, &f.project, &f.home).is_err());
    assert!(memory::load(&f.home, &f.project, &f.project)
        .unwrap()
        .text
        .is_empty());
    for text in [
        "@../outside.md\n",
        "@/etc/passwd\n",
        "@GITCODE.md\n",
        "@missing.md\n",
        "@bad path.md\n",
    ] {
        fs::write(&entry, text).unwrap();
        assert!(
            memory::load(&f.home, &f.project, &f.project).is_err(),
            "{text}"
        );
    }
    fs::write(&entry, [0xff]).unwrap();
    assert!(memory::load(&f.home, &f.project, &f.project).is_err());
    fs::write(&entry, "x".repeat(memory::MAX_MEMORY_BYTES as usize + 1)).unwrap();
    assert!(memory::load(&f.home, &f.project, &f.project).is_err());
    fs::write(&entry, "@a.md\n").unwrap();
    fs::write(f.project.join("a.md"), "@b.md\n").unwrap();
    fs::write(f.project.join("b.md"), "@a.md\n").unwrap();
    assert!(memory::load(&f.home, &f.project, &f.project).is_err());
}

#[cfg(unix)]
#[test]
fn memory_rejects_entry_and_import_symlinks_without_reading_target() {
    use std::os::unix::fs::symlink;
    let f = Fixture::new();
    let target = f.base.join("private-fixture");
    fs::write(&target, "never import").unwrap();
    let entry = f.project.join("GITCODE.md");
    symlink(&target, &entry).unwrap();
    assert!(memory::load(&f.home, &f.project, &f.project).is_err());
    fs::remove_file(&entry).unwrap();
    fs::write(&entry, "@linked.md\n").unwrap();
    symlink(&target, f.project.join("linked.md")).unwrap();
    assert!(memory::load(&f.home, &f.project, &f.project).is_err());
}

#[test]
fn memory_depth_and_file_count_limits_and_home_equals_project() {
    let f = Fixture::new();
    for i in 0..=memory::MAX_IMPORT_DEPTH {
        fs::write(
            f.project.join(format!("chain-{i}.md")),
            format!("@chain-{}.md\n", i + 1),
        )
        .unwrap();
    }
    fs::write(f.project.join("GITCODE.md"), "@chain-0.md\n").unwrap();
    assert!(memory::load(&f.home, &f.project, &f.project).is_err());
    fs::write(f.project.join("small.md"), "ok\n").unwrap();
    fs::write(
        f.project.join("GITCODE.md"),
        "@small.md\n".repeat(memory::MAX_MEMORY_FILES),
    )
    .unwrap();
    assert!(memory::load(&f.home, &f.project, &f.project).is_err());
    fs::write(f.home.join("GITCODE.md"), "once\n").unwrap();
    assert_eq!(
        memory::load(&f.home, &f.home, &f.home).unwrap().text,
        "once\n"
    );
}

#[test]
fn old_generic_titles_are_never_backfilled_for_the_picker() {
    let f = Fixture::new();
    let store = f.store();
    let session = store
        .create("gitcode session", Some("main".into()))
        .unwrap();
    store
        .append(
            &session.id,
            &Message::text(Role::User, "  Найди ошибку\nв проекте  "),
        )
        .unwrap();
    let list = store.list().unwrap();
    assert_eq!(list[0].metadata.title, "gitcode session");
    assert_eq!(list[0].metadata.branch.as_deref(), Some("main"));
    assert_eq!(
        store.resume(&session.id).unwrap().metadata.title,
        "gitcode session"
    );
}

#[test]
fn append_does_not_invent_or_persist_a_chat_title() {
    let f = Fixture::new();
    let store = f.store();
    let session = store.create_auto(Some("main".into())).unwrap();
    let first = "привет как твои дела что делаешь?";
    let second = "Исправь чтение CSV: импорт ломается на заголовках в кавычках.";
    store
        .append_many(
            &session.id,
            &[
                Message::text(Role::User, first),
                Message::text(Role::Assistant, "reply"),
                Message::text(Role::User, second),
            ],
        )
        .unwrap();
    let journal = fs::read_to_string(f.path(&store, &session.id)).unwrap();
    assert!(!journal.contains("\"auto_title\":"));
    assert_eq!(
        store.resume(&session.id).unwrap().metadata.title,
        "New chat"
    );
    assert_eq!(
        store.preview_listing().unwrap().sessions[0].metadata.title,
        first
    );
    store.select_latest_preview(&session.id).unwrap();
    assert_eq!(
        f.store().preview_listing().unwrap().sessions[0]
            .metadata
            .title,
        second
    );
    assert_eq!(
        fs::read_to_string(f.path(&store, &session.id)).unwrap(),
        journal
    );
}

#[test]
fn a_manual_edit_wins_over_a_late_result_even_if_the_name_is_unchanged() {
    let f = Fixture::new();
    let store = f.store();
    let session = store.create_auto(None).unwrap();
    store
        .append(&session.id, &Message::text(Role::User, "Hi"))
        .unwrap();
    store.rename(&session.id, "New chat").unwrap();
    store
        .save_model_title(&session.id, "A late reply".into())
        .unwrap();
    assert_eq!(
        store.resume(&session.id).unwrap().metadata.title,
        "New chat"
    );
    assert_eq!(
        store.preview_listing().unwrap().sessions[0].metadata.title,
        "New chat"
    );
    assert_eq!(
        store.rename(&session.id, "  Build\u{202e}notes ").unwrap(),
        "Build notes"
    );
}

#[test]
fn one_naming_attempt_at_a_time_and_none_on_resume() {
    let f = Fixture::new();
    let store = f.store();
    let session = store.create_auto(None).unwrap();
    let mut budget = session.begin_title().unwrap();
    assert_eq!(*budget, 3);
    assert!(session.begin_title().is_none());
    *budget -= 2;
    drop(budget);
    let mut retry = session.begin_title().unwrap();
    assert_eq!(*retry, 1);
    *retry = 0;
    drop(retry);
    assert!(session.begin_title().is_none());
    assert!(store.resume(&session.id).unwrap().begin_title().is_none());
    assert!(store
        .create("Existing chat", None)
        .unwrap()
        .begin_title()
        .is_none());
}

#[test]
fn cold_picker_finds_names_between_oversized_messages() {
    let f = Fixture::new();
    let store = f.store();
    let session = store.create_auto(None).unwrap();
    let big = Message::text(Role::Assistant, "z".repeat(24000));
    store
        .append(
            &session.id,
            &Message::text(Role::User, "привет как твои дела что делаешь?"),
        )
        .unwrap();
    store.append(&session.id, &big).unwrap();
    store
        .save_model_title(&session.id, "Разговор о планах на сегодня".into())
        .unwrap();
    store.append(&session.id, &big).unwrap();
    store
        .save_model_title(&session.id, "other name".into())
        .unwrap();
    assert_eq!(
        f.store().preview_listing().unwrap().sessions[0]
            .metadata
            .title,
        "Разговор о планах на сегодня"
    );
    store.rename(&session.id, "Manual title").unwrap();
    store.append(&session.id, &big).unwrap();
    assert_eq!(
        f.store().preview_listing().unwrap().sessions[0]
            .metadata
            .title,
        "Manual title"
    );
    assert_eq!(
        f.store().resume(&session.id).unwrap().metadata.title,
        "Manual title"
    );
    let hint = f.path(&store, &session.id).with_extension("title-index");
    assert!(!fs::read_to_string(&hint).unwrap().contains("Manual title"));
    fs::write(hint, b"untrusted preview data").unwrap();
    assert_eq!(f.store().preview_listing().unwrap().sessions.len(), 1);
    assert_eq!(
        f.store().resume(&session.id).unwrap().metadata.title,
        "Manual title"
    );
}

#[test]
fn legacy_inline_titles_are_not_regenerated() {
    let f = Fixture::new();
    let store = f.store();
    let session = store.create_auto(None).unwrap();
    let path = f.path(&store, &session.id);
    let mut file = OpenOptions::new().append(true).open(path).unwrap();
    for title in ["Приветствие", "Импорт CSV"] {
        let row = serde_json::json!({"schema_version":1,"type":"message","message":Message::text(Role::User,"Hello"),"updated_at_ms":session.metadata.created_at_ms,"auto_title":title});
        writeln!(file, "{row}").unwrap();
    }
    drop(file);
    store
        .save_model_title(&session.id, "New title".into())
        .unwrap();
    let old = store.resume(&session.id).unwrap();
    assert_eq!(old.metadata.title, "Импорт CSV");
    assert!(old.begin_title().is_none());
}

#[test]
fn pending_preview_does_not_expose_tool_or_sensitive_text() {
    let f = Fixture::new();
    let store = f.store();
    let session = store.create_auto(None).unwrap();
    store
        .append_many(
            &session.id,
            &[
                Message::text(Role::User, "Authorization: Bearer synthetic-only"),
                Message::text(Role::Assistant, "Assistant output"),
                Message::text(Role::User, "[Hook context] confidential"),
                Message {
                    role: Role::User,
                    content: vec![Content::ToolResult {
                        tool_use_id: "demo".into(),
                        content: "Tool output".into(),
                        is_error: false,
                    }],
                },
            ],
        )
        .unwrap();
    assert_eq!(
        store.preview_listing().unwrap().sessions[0].metadata.title,
        "New chat"
    );
}
