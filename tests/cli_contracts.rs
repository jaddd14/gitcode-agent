//! Exercise usage and headless JSON contracts through the isolated executable.
#![allow(clippy::unwrap_used)]

use gitcode::usage::{UsageEntry, UsageLedger};
use serde_json::{json, Value};
use std::{
    io::{Read, Write},
    net::{SocketAddr, TcpListener},
    path::Path,
    process::{Command, Stdio},
    thread,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

fn fixture_directory() -> tempfile::TempDir {
    let root = std::env::temp_dir();
    // Darwin may expose /private/var through /var. Use the actual directory
    // both for the fixture HOME and for the workspace recorded in the ledger.
    #[cfg(unix)]
    let root = root.canonicalize().unwrap();
    tempfile::tempdir_in(root).unwrap()
}

fn command(home: &Path) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_gitcode"));
    command
        .env_clear()
        .env("HOME", home)
        .env("USERPROFILE", home)
        .env("PATH", std::env::var_os("PATH").unwrap_or_default());
    for name in ["SystemRoot", "COMSPEC"] {
        if let Some(value) = std::env::var_os(name) {
            command.env(name, value);
        }
    }
    command
}

#[test]
fn usage_command_filters_utc_periods_and_real_sessions() {
    const DAY: u64 = 86_400_000;
    let home = fixture_directory();
    let project = fixture_directory();
    let ledger = UsageLedger::open(home.path()).unwrap();
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_millis() as u64;
    let today = now / DAY * DAY;
    for (timestamp_ms, session_id, project_path, input_tokens) in [
        (today, "latest", project.path(), 3),
        (today - 1, "other", project.path(), 5),
        (today - 8 * DAY, "latest", project.path(), 7),
        (today - 35 * DAY, "other", project.path(), 11),
        (today, "elsewhere", home.path(), 13),
        (u64::MAX, "future", project.path(), 17),
    ] {
        ledger
            .record(&UsageEntry {
                timestamp_ms,
                session_id: session_id.into(),
                project: project_path.display().to_string(),
                provider: "fixture".into(),
                model: "fixture".into(),
                agent: "main".into(),
                input_tokens,
                output_tokens: 1,
                cache_read_tokens: 0,
                cache_write_tokens: 0,
                reasoning_tokens: 0,
                estimated: false,
                cost_usd: None,
                latency_ms: 100,
                tokens_per_sec: 10.0,
            })
            .unwrap();
    }
    let run = |args: &[&str]| {
        let output = command(home.path())
            .current_dir(project.path())
            .arg("usage")
            .args(args)
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8(output.stdout).unwrap()
    };
    let text = run(&[]);
    assert!(
        text.contains("Latest matching session in this workspace: latest"),
        "{text}"
    );
    assert!(text.contains("Current session: 2 reqs · 10 in"), "{text}");
    assert!(text.contains("Today (UTC):     2 reqs · 16 in"), "{text}");
    assert!(text.contains("Last 7 days:     3 reqs · 21 in"), "{text}");
    assert!(text.contains("Last 30 days:    4 reqs · 28 in"), "{text}");
    let totals: Value = serde_json::from_str(&run(&["--json"])).unwrap();
    assert_eq!(totals["input_tokens"], 39);
    let filtered: Value =
        serde_json::from_str(&run(&["--json", "--period", "7d", "--session", "latest"])).unwrap();
    assert_eq!(filtered["input_tokens"], 3);
    assert_eq!(filtered["requests"], 1);
    let since = today.to_string();
    let missing: Value = serde_json::from_str(&run(&[
        "--json",
        "--period",
        "30d",
        "--session",
        "other",
        "--since",
        &since,
    ]))
    .unwrap();
    assert_eq!(missing["requests"], 0);
}

fn mock_provider(
    responses: Vec<(&'static str, &'static str)>,
) -> (SocketAddr, thread::JoinHandle<Vec<Value>>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let address = listener.local_addr().unwrap();
    let server = thread::spawn(move || {
        responses.into_iter().map(|(status, response)| {
            let deadline = Instant::now() + Duration::from_secs(8);
            let mut socket = loop {
                match listener.accept() {
                    Ok((socket, _)) => break socket,
                    Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                        assert!(Instant::now() < deadline, "no local fixture request");
                        thread::sleep(Duration::from_millis(10));
                    }
                    Err(error) => panic!("fixture socket: {error}"),
                }
            };
            socket.set_nonblocking(false).unwrap();
            socket.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
            let mut request = Vec::new();
            let mut buffer = [0; 8192];
            let body = loop {
                let read = socket.read(&mut buffer).unwrap();
                assert_ne!(read, 0);
                request.extend_from_slice(&buffer[..read]);
                if let Some(end) = request.windows(4).position(|bytes| bytes == b"\r\n\r\n") {
                    let length = String::from_utf8_lossy(&request[..end])
                        .lines()
                        .find_map(|line| {
                            let (name, value) = line.split_once(':')?;
                            name.eq_ignore_ascii_case("content-length")
                                .then(|| value.trim().parse::<usize>().unwrap())
                        })
                        .unwrap();
                    if request.len() >= end + 4 + length {
                        break serde_json::from_slice::<Value>(
                            &request[end + 4..end + 4 + length],
                        )
                        .unwrap();
                    }
                }
            };
            write!(socket, "HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{response}", response.len()).unwrap();
            body
        }).collect()
    });
    (address, server)
}

#[test]
fn stream_json_cli_accepts_all_input_aliases_and_follows_tool_lifecycle() {
    let home = fixture_directory();
    let project = fixture_directory();
    std::fs::write(project.path().join("example.txt"), "verified fixture\n").unwrap();
    let tool = concat!(
        "data: {\"type\":\"message_start\",\"message\":{}}\n\n",
        "data: {\"type\":\"content_block_start\",\"index\":0,\"content_block\":{\"type\":\"tool_use\",\"id\":\"fixture-read\",\"name\":\"Read\",\"input\":{\"path\":\"example.txt\"}}}\n\n",
        "data: {\"type\":\"content_block_stop\",\"index\":0}\n\n",
        "data: {\"type\":\"message_delta\",\"delta\":{\"stop_reason\":\"tool_use\"}}\n\n",
        "data: {\"type\":\"message_stop\"}\n\n",
    );
    let response = concat!(
        "data: {\"type\":\"message_start\",\"message\":{}}\n\n",
        "data: {\"type\":\"content_block_start\",\"index\":0,\"content_block\":{\"type\":\"text\",\"text\":\"\"}}\n\n",
        "data: {\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"text_delta\",\"text\":\"verified\"}}\n\n",
        "data: {\"type\":\"content_block_stop\",\"index\":0}\n\n",
        "data: {\"type\":\"message_delta\",\"delta\":{\"stop_reason\":\"end_turn\"}}\n\n",
        "data: {\"type\":\"message_stop\"}\n\n",
    );
    let (address, server) = mock_provider(vec![("200 OK", tool), ("200 OK", response)]);
    let mut child = command(home.path())
        .current_dir(project.path())
        .args([
            "--base-url",
            &format!("http://{address}"),
            "--model",
            "fixture",
            "--protocol",
            "anthropic",
            "--input-format",
            "stream-json",
            "--output-format",
            "stream-json",
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    {
        let mut stdin = child.stdin.take().unwrap();
        for line in [
            json!({"text":"first"}),
            json!({"content":"second"}),
            json!({"prompt":"third"}),
            json!({"message":{"content":"fourth"}}),
        ] {
            writeln!(stdin, "{line}").unwrap();
        }
    }
    let output = child.wait_with_output().unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let requests = server.join().unwrap();
    assert_eq!(
        requests[0]["messages"][0]["content"][0]["text"],
        "first\nsecond\nthird\nfourth"
    );
    let stdout = String::from_utf8(output.stdout).unwrap();
    let events = stdout
        .lines()
        .map(|line| serde_json::from_str::<Value>(line).unwrap())
        .collect::<Vec<_>>();
    let kinds = events
        .iter()
        .map(|event| event["type"].as_str().unwrap())
        .collect::<Vec<_>>();
    assert_eq!(
        kinds,
        ["init", "tool_use", "tool_result", "message_delta", "result"]
    );
    assert_eq!(events[1]["id"], "fixture-read");
    assert_eq!(events[2]["tool_use_id"], "fixture-read");
    assert_eq!(events[2]["is_error"], false);
    assert!(events[2]["content"]
        .as_str()
        .unwrap()
        .contains("verified fixture"));
    assert_eq!(events[4]["text"], "verified");
}

#[test]
fn begun_headless_turn_failure_emits_terminal_json_and_nonzero_status() {
    let home = fixture_directory();
    let project = fixture_directory();
    for format in ["json", "stream-json"] {
        let (address, server) = mock_provider(vec![("400 Bad Request", "")]);
        let output = command(home.path())
            .current_dir(project.path())
            .args([
                "--base-url",
                &format!("http://{address}"),
                "--model",
                "fixture",
                "--protocol",
                "anthropic",
                "--output-format",
                format,
                "-p",
                "fixture request",
            ])
            .output()
            .unwrap();
        assert_eq!(
            output.status.code(),
            Some(1),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        let stdout = String::from_utf8(output.stdout).unwrap();
        let events = stdout
            .lines()
            .map(|line| serde_json::from_str::<Value>(line).unwrap())
            .collect::<Vec<_>>();
        let kinds = events
            .iter()
            .map(|event| event["type"].as_str().unwrap())
            .collect::<Vec<_>>();
        if format == "json" {
            assert_eq!(kinds, ["error"]);
        } else {
            assert_eq!(kinds, ["init", "error"]);
        }
        let terminal = events.last().unwrap();
        assert!(
            terminal["error"].as_str().unwrap().contains("400"),
            "{terminal}"
        );
        assert!(terminal["duration_ms"].is_u64(), "{terminal}");
        assert_eq!(server.join().unwrap().len(), 1);
    }
}
