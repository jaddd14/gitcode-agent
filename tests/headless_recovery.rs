//! A failed provider request must not erase already executed tools from the session.
#![allow(clippy::unwrap_used)]
use gitcode::{provider::canonical::Content, session::store::SessionStore};
use std::{
    io::{Read, Write},
    net::TcpListener,
    process::Command,
    time::Duration,
};

#[test]
fn failed_headless_turn_preserves_completed_tool_result() {
    let base =
        std::env::temp_dir().join(format!("gitcode-headless-recovery-{}", std::process::id()));
    std::fs::create_dir_all(base.join("home")).unwrap();
    std::fs::create_dir_all(base.join("project")).unwrap();
    let home = std::fs::canonicalize(base.join("home")).unwrap();
    let project = std::fs::canonicalize(base.join("project")).unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let address = listener.local_addr().unwrap();
    let server = std::thread::spawn(move || {
        for index in 0..2 {
            let deadline = std::time::Instant::now() + Duration::from_secs(20);
            let (mut socket, _) = loop {
                match listener.accept() {
                    Ok(connection) => break connection,
                    Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                        assert!(
                            std::time::Instant::now() < deadline,
                            "provider request {index} was not received"
                        );
                        std::thread::sleep(Duration::from_millis(10));
                    }
                    Err(error) => panic!("provider listener failed: {error}"),
                }
            };
            // Windows inherits nonblocking mode from the listener.
            socket.set_nonblocking(false).unwrap();
            socket
                .set_read_timeout(Some(Duration::from_secs(10)))
                .unwrap();
            let mut bytes = Vec::new();
            let mut buffer = [0; 8192];
            loop {
                let count = socket.read(&mut buffer).unwrap();
                assert_ne!(count, 0);
                bytes.extend_from_slice(&buffer[..count]);
                if let Some(end) = bytes.windows(4).position(|part| part == b"\r\n\r\n") {
                    let headers = String::from_utf8_lossy(&bytes[..end]);
                    let length: usize = headers
                        .lines()
                        .find_map(|line| {
                            let (name, value) = line.split_once(':')?;
                            name.eq_ignore_ascii_case("content-length")
                                .then(|| value.trim().parse().ok())
                                .flatten()
                        })
                        .unwrap();
                    if bytes.len() >= end + 4 + length {
                        break;
                    }
                }
            }
            if index == 0 {
                let body = concat!(
                    "data: {\"type\":\"message_start\",\"message\":{}}\n\n",
                    "data: {\"type\":\"content_block_start\",\"index\":0,\"content_block\":{\"type\":\"tool_use\",\"id\":\"call_1\",\"name\":\"Bash\",\"input\":{\"command\":\"touch side-effect\"}}}\n\n",
                    "data: {\"type\":\"content_block_stop\",\"index\":0}\n\n",
                    "data: {\"type\":\"message_delta\",\"delta\":{\"stop_reason\":\"tool_use\"}}\n\n",
                    "data: {\"type\":\"message_stop\"}\n\n");
                write!(
                    socket,
                    "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                )
                .unwrap();
            } else {
                socket.write_all(b"HTTP/1.1 400 Bad Request\r\nContent-Length: 0\r\nConnection: close\r\n\r\n").unwrap();
            }
        }
    });
    let mut command = Command::new(env!("CARGO_BIN_EXE_gitcode"));
    command
        .args([
            "--base-url",
            &format!("http://{address}"),
            "--model",
            "fixture",
            "--dangerously-skip-permissions",
            "-p",
            "fixture",
        ])
        .env_clear()
        .env("HOME", &home)
        .env("USERPROFILE", &home)
        .env("PATH", std::env::var_os("PATH").unwrap_or_default())
        .current_dir(&project);
    for key in ["SystemRoot", "COMSPEC"] {
        if let Some(value) = std::env::var_os(key) {
            command.env(key, value);
        }
    }
    let output = command.output().unwrap();
    server.join().unwrap();
    assert!(!output.status.success());
    assert!(project.join("side-effect").exists());
    let store = SessionStore::open(&home, &project).unwrap();
    let id = store.list().unwrap().remove(0).id;
    let session = store.resume(&id).unwrap();
    assert!(session.messages.iter().flat_map(|m| &m.content).any(|c| matches!(c, Content::ToolResult { tool_use_id, is_error: false, .. } if tool_use_id == "call_1")));
    assert!(session
        .messages
        .iter()
        .flat_map(|m| &m.content)
        .any(|c| matches!(c, Content::Text { text } if text == "fixture")));
    std::fs::remove_dir_all(base).unwrap();
}

#[cfg(unix)]
#[test]
fn ctrl_c_preserves_the_submitted_prompt_and_the_visible_partial_reply() {
    use std::{
        io::{BufRead, BufReader},
        process::Stdio,
    };

    let base = tempfile::tempdir().unwrap();
    let home = base.path().join("home");
    let project = base.path().join("project");
    std::fs::create_dir(&home).unwrap();
    std::fs::create_dir(&project).unwrap();
    let home = home.canonicalize().unwrap();
    let project = project.canonicalize().unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();
    listener.set_nonblocking(true).unwrap();
    let server = std::thread::spawn(move || {
        let deadline = std::time::Instant::now() + Duration::from_secs(8);
        let mut client = loop {
            match listener.accept() {
                Ok((client, _)) => break client,
                Err(error)
                    if error.kind() == std::io::ErrorKind::WouldBlock
                        && std::time::Instant::now() < deadline =>
                {
                    std::thread::sleep(Duration::from_millis(10));
                }
                Err(error) => panic!("missing local provider connection: {error}"),
            }
        };
        client.set_nonblocking(false).unwrap();
        client
            .set_read_timeout(Some(Duration::from_secs(8)))
            .unwrap();
        let mut buf = [0; 8_192];
        let count = client.read(&mut buf).unwrap();
        assert_ne!(count, 0);
        let draft = concat!(
            "data: {\"type\":\"message_start\",\"message\":{}}\n\n",
            "data: {\"type\":\"content_block_start\",\"index\":0,\"content_block\":{\"type\":\"text\",\"text\":\"\"}}\n\n",
            "data: {\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"text_delta\",\"text\":\"visible draft\"}}\n\n"
        );
        write!(
            client,
            "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nTransfer-Encoding: chunked\r\n\r\n{:X}\r\n{draft}\r\n",
            draft.len()
        ).unwrap();
        // Keep the response incomplete until the CLI cancels it.
        while client.read(&mut buf).is_ok_and(|count| count > 0) {}
    });
    let mut child = Command::new(env!("CARGO_BIN_EXE_gitcode"))
        .args([
            "--base-url",
            &format!("http://{address}"),
            "--model",
            "fixture",
            "--output-format",
            "stream-json",
            "-p",
            "keep this prompt",
        ])
        .env_clear()
        .env("HOME", &home)
        .env("PATH", std::env::var_os("PATH").unwrap_or_default())
        .current_dir(&project)
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let stdout = child.stdout.take().unwrap();
    let (observed, reply) = std::sync::mpsc::channel();
    let reader = std::thread::spawn(move || {
        for line in BufReader::new(stdout).lines().map_while(Result::ok) {
            if line.contains("visible draft") {
                observed.send(()).unwrap();
                break;
            }
        }
    });
    let saw_draft = reply.recv_timeout(Duration::from_secs(8));
    let interrupted = Command::new("kill")
        .args(["-s", "INT", &child.id().to_string()])
        .status()
        .unwrap();
    let deadline = std::time::Instant::now() + Duration::from_secs(8);
    let status = loop {
        if let Some(status) = child.try_wait().unwrap() {
            break status;
        }
        if std::time::Instant::now() >= deadline {
            let _ = child.kill();
            let _ = child.wait();
            panic!("headless turn did not exit after interruption");
        }
        std::thread::sleep(Duration::from_millis(10));
    };
    reader.join().unwrap();
    server.join().unwrap();
    assert!(saw_draft.is_ok() && interrupted.success() && !status.success());
    let store = SessionStore::open(&home, &project).unwrap();
    let id = store.list_nonempty().unwrap().remove(0).id;
    let journal = store.resume(&id).unwrap();
    assert!(journal
        .messages
        .iter()
        .flat_map(|m| m.content.iter())
        .any(|block| matches!(block, Content::Text { text } if text == "keep this prompt")));
    assert!(journal.messages.iter().flat_map(|m| m.content.iter()).any(
        |block| matches!(block, Content::Text { text } if text.contains("visible draft") && text.contains("interrupted"))
    ));
}
