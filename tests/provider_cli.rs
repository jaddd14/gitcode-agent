//! CLI provider presets must configure both protocol and credential.
#![allow(clippy::unwrap_used)]
use std::{
    io::{Read, Write},
    net::TcpListener,
    process::Command,
};

#[test]
fn provider_preset_selects_protocol_and_credential() {
    let temp = tempfile::tempdir().unwrap();
    let temp_path = temp.path().canonicalize().unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let address = listener.local_addr().unwrap();
    let server = std::thread::spawn(move || {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(15);
        let (mut socket, _) = loop {
            match listener.accept() {
                Ok(connection) => break connection,
                Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                    assert!(
                        std::time::Instant::now() < deadline,
                        "provider was not contacted"
                    );
                    std::thread::sleep(std::time::Duration::from_millis(10));
                }
                Err(error) => panic!("provider listener failed: {error}"),
            }
        };
        // Windows inherits nonblocking mode from the listener.
        socket.set_nonblocking(false).unwrap();
        socket
            .set_read_timeout(Some(std::time::Duration::from_secs(10)))
            .unwrap();
        let mut bytes = Vec::new();
        let mut buffer = [0; 8192];
        loop {
            let count = socket.read(&mut buffer).unwrap();
            assert_ne!(count, 0);
            bytes.extend_from_slice(&buffer[..count]);
            if let Some(end) = bytes.windows(4).position(|v| v == b"\r\n\r\n") {
                let headers = String::from_utf8_lossy(&bytes[..end]).to_ascii_lowercase();
                let size: usize = headers
                    .lines()
                    .find_map(|line| {
                        line.strip_prefix("content-length:")
                            .and_then(|v| v.trim().parse().ok())
                    })
                    .unwrap();
                if bytes.len() >= end + 4 + size {
                    assert!(headers.starts_with("post /v1/responses "));
                    assert!(headers.contains("authorization: bearer fixture-openai-key"));
                    let payload: serde_json::Value =
                        serde_json::from_slice(&bytes[end + 4..end + 4 + size]).unwrap();
                    assert_eq!(payload["model"], "fixture");
                    assert!(payload["instructions"]
                        .as_str()
                        .unwrap()
                        .contains("requested model ID = \"fixture\""));
                    break;
                }
            }
        }
        let body = concat!("data: {\"type\":\"response.output_text.delta\",\"delta\":\"ok\"}\n\n", "data: {\"type\":\"response.completed\",\"response\":{\"usage\":{\"input_tokens\":1,\"output_tokens\":1}}}\n\n");
        write!(
            socket,
            "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        )
        .unwrap();
    });
    let mut command = Command::new(env!("CARGO_BIN_EXE_gitcode"));
    command
        .args([
            "--provider",
            "openai",
            "--base-url",
            &format!("http://{address}/v1"),
            "--model",
            "fixture",
            "-p",
            "hi",
        ])
        .env_clear()
        .env("HOME", &temp_path)
        .env("USERPROFILE", &temp_path)
        .env("PATH", std::env::var_os("PATH").unwrap_or_default())
        .env("OPENAI_API_KEY", "fixture-openai-key")
        .current_dir(&temp_path);
    for key in ["SystemRoot", "COMSPEC"] {
        if let Some(value) = std::env::var_os(key) {
            command.env(key, value);
        }
    }
    let output = command.output().unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    server.join().unwrap();
    assert!(String::from_utf8_lossy(&output.stdout).contains("ok"));
}

#[test]
fn headless_legacy_resume_requires_destination_consent_before_sending() {
    use gitcode::provider::canonical::{Message, Role};
    use gitcode::session::store::{ProviderScope, SessionStore};

    let home = tempfile::tempdir().unwrap();
    let project = tempfile::tempdir().unwrap();
    let home_path = home.path().canonicalize().unwrap();
    let project_path = project.path().canonicalize().unwrap();
    let store = SessionStore::open(&home_path, &project_path).unwrap();
    let session = store.create_auto(None).unwrap();
    store
        .append(
            &session.id,
            &Message::text(Role::User, "benign fixture prompt"),
        )
        .unwrap();
    let socket = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    socket.set_nonblocking(true).unwrap();
    let config = format!(
        "model = 'fixture'\n[provider]\nbase_url = 'http://{}'\napi_key_env = ''\ntimeout_seconds = 1\n",
        socket.local_addr().unwrap()
    );
    std::fs::write(home_path.join(".gitcode/config.toml"), config).unwrap();
    let mut command = Command::new(env!("CARGO_BIN_EXE_gitcode"));
    command
        .env_clear()
        .env("HOME", &home_path)
        .env("USERPROFILE", &home_path)
        .env("PATH", std::env::var_os("PATH").unwrap_or_default())
        .current_dir(&project_path)
        .args(["--resume", &session.id, "-p", "continue fixture"]);
    for key in ["SystemRoot", "COMSPEC"] {
        if let Some(value) = std::env::var_os(key) {
            command.env(key, value);
        }
    }
    let output = command.output().unwrap();
    assert!(!output.status.success());
    assert!(String::from_utf8_lossy(&output.stderr).contains("--share-session-history"));
    assert_eq!(
        socket.accept().unwrap_err().kind(),
        std::io::ErrorKind::WouldBlock
    );
    assert_eq!(store.resume(&session.id).unwrap().messages.len(), 1);
    assert!(store.load_provider_scope(&session.id).unwrap().is_none());

    let destination = "a".repeat(64);
    let authorized = ProviderScope::approve(None, destination.clone(), 1);
    store.save_provider_scope(&session.id, &authorized).unwrap();
    let loaded = store.load_provider_scope(&session.id).unwrap();
    assert_eq!(loaded.as_ref(), Some(&authorized));
    assert!(!ProviderScope::needs_confirmation(
        loaded.as_ref(),
        &destination,
        1
    ));
    assert!(ProviderScope::needs_confirmation(
        loaded.as_ref(),
        &"b".repeat(64),
        1
    ));
}

#[test]
fn switched_provider_receives_portable_history_but_not_previous_reasoning() {
    use gitcode::provider::canonical::{Content, Message, Role};
    use gitcode::session::store::ProviderScope;

    let old_destination = "a".repeat(64);
    let new_destination = "b".repeat(64);
    let before = ProviderScope::approve(None, old_destination, 0);
    let after = ProviderScope::approve(Some(&before), new_destination.clone(), 1);
    let fixture_thinking = Content::Thinking {
        thinking: "fixture".into(),
        signature: None,
        encrypted_content: Some("opaque-fixture-state".into()),
    };
    let mut history = [
        Message {
            role: Role::Assistant,
            content: vec![
                fixture_thinking.clone(),
                Content::Text {
                    text: "portable".into(),
                },
            ],
        },
        Message {
            role: Role::Assistant,
            content: vec![fixture_thinking.clone()],
        },
    ];
    assert!(after.filter_history(&mut history));
    assert_eq!(
        history[0].content,
        vec![Content::Text {
            text: "portable".into()
        }]
    );
    assert_eq!(history[1].content, vec![fixture_thinking]);
    assert_eq!(
        ProviderScope::approve(Some(&after), new_destination, 2),
        after
    );
}
