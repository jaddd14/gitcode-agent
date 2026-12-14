//! A real local provider must only see operator turns and matching tool results.
#![cfg(unix)]
#![allow(clippy::unwrap_used)]

use gitcode::{
    agent::{context::Compaction, Agent},
    perm::{Engine, Mode},
    provider::{
        canonical::{Message, Role},
        transport::Client,
    },
    tools::Tools,
};
use serde_json::{json, Value};
use std::path::Path;
use std::time::Duration;
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{TcpListener, TcpStream},
};

const LIMIT: Duration = Duration::from_secs(8);
const EARLY_OUTPUT: &str = "EARLY_JOB_LOCAL_ONLY";
const LATE_OUTPUT: &str = "IDLE_JOB_LOCAL_ONLY";

fn pipe(path: &Path) {
    assert!(std::process::Command::new("mkfifo")
        .args(["-m", "600"])
        .arg(path)
        .status()
        .unwrap()
        .success());
}

async fn read_request(socket: &mut TcpStream) -> Value {
    let mut bytes = Vec::new();
    loop {
        assert_ne!(socket.read_buf(&mut bytes).await.unwrap(), 0);
        if let Some(end) = bytes.windows(4).position(|s| s == b"\r\n\r\n") {
            let headers = String::from_utf8_lossy(&bytes[..end]).to_ascii_lowercase();
            let size: usize = headers
                .lines()
                .find_map(|line| line.strip_prefix("content-length: "))
                .unwrap()
                .parse()
                .unwrap();
            if bytes.len() >= end + 4 + size {
                return serde_json::from_slice(&bytes[end + 4..end + 4 + size]).unwrap();
            }
        }
    }
}

async fn reply(socket: &mut TcpStream, blocks: &[Value], text: Option<&str>) {
    let mut events = vec![json!({"type": "message_start", "message": {}})];
    for (index, block) in blocks.iter().enumerate() {
        events.push(json!({"type": "content_block_start", "index": index, "content_block": block}));
        if let Some(text) = text {
            events.push(json!({"type": "content_block_delta", "index": index, "delta": {"type": "text_delta", "text": text}}));
        }
        events.push(json!({"type": "content_block_stop", "index": index}));
    }
    let reason = if text.is_some() {
        "end_turn"
    } else {
        "tool_use"
    };
    events.push(json!({"type": "message_delta", "delta": {"stop_reason": reason}}));
    events.push(json!({"type": "message_stop"}));
    let body = events
        .into_iter()
        .map(|event| format!("data: {event}\n\n"))
        .collect::<String>();
    socket
        .write_all(
            format!(
                "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            )
            .as_bytes(),
        )
        .await
        .unwrap();
}

#[tokio::test]
async fn explicit_job_finishes_never_submit_turns_or_rewrite_the_next_request() {
    let root = tempfile::tempdir().unwrap();
    let early = root.path().join("in-turn.pipe");
    let late = root.path().join("idle.pipe");
    pipe(&early);
    pipe(&late);
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let tools = Tools::new(Engine::new(root.path(), Mode::Bypass).unwrap());
    let completion = tools.completion_notify();
    let early_completion = completion.clone();

    let server = tokio::spawn(async move {
        let mut requests = Vec::new();
        for index in 0..3 {
            let (mut socket, _) = listener.accept().await.unwrap();
            requests.push(read_request(&mut socket).await);
            if index == 0 {
                let commands = [
                    ("foreground", "printf verified-foreground", false),
                    ("in-turn", "cat in-turn.pipe", true),
                    ("idle", "cat idle.pipe", true),
                ];
                let blocks = commands
                    .into_iter()
                    .map(|(id, command, run_in_background)| {
                        json!({"type": "tool_use", "name": "Bash", "id": id, "input": {"command": command, "run_in_background": run_in_background}})
                    })
                    .collect::<Vec<_>>();
                reply(&mut socket, &blocks, None).await;
            } else {
                if index == 1 {
                    // Finish the first job *during the final model request*. The
                    // second stays blocked until that complete turn has returned.
                    tokio::fs::write(&early, EARLY_OUTPUT).await.unwrap();
                    early_completion.notified().await;
                }
                let text = if index == 1 {
                    "First final."
                } else {
                    "Next final."
                };
                reply(
                    &mut socket,
                    &[json!({"type": "text", "text": ""})],
                    Some(text),
                )
                .await;
            }
        }
        assert!(
            tokio::time::timeout(Duration::from_millis(100), listener.accept())
                .await
                .is_err()
        );
        requests
    });
    let mut agent = Agent {
        client: Client::new(&format!("http://{address}"), None, false, LIMIT).unwrap(),
        tools,
        model: "fixture".into(),
        system: "fixture".into(),
        max_turns: 6,
        max_tokens: 256,
        compaction: Compaction::new(200_000, 0.9),
    };

    let first = tokio::time::timeout(
        LIMIT,
        agent.run(
            vec![Message::text(Role::User, "First operator entry")],
            None,
        ),
    )
    .await
    .unwrap()
    .unwrap();
    assert_eq!(first.requests, 2);
    assert_eq!(first.text, "First final.");

    tokio::time::timeout(LIMIT, tokio::fs::write(&late, LATE_OUTPUT))
        .await
        .unwrap()
        .unwrap();
    tokio::time::timeout(LIMIT, completion.notified())
        .await
        .unwrap();
    let mut history = first.messages;
    history.push(Message::text(Role::User, "Next operator entry"));
    let next = tokio::time::timeout(LIMIT, agent.run(history, None))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(next.requests, 1);
    assert_eq!(next.text, "Next final.");
    assert_eq!(
        next.messages
            .iter()
            .filter(|message| {
                message.role == Role::User
                    && message.content.iter().any(|block| {
                        matches!(block, gitcode::provider::canonical::Content::Text { .. })
                    })
            })
            .count(),
        2
    );

    let requests = server.await.unwrap();
    assert_eq!(requests.len(), 3);
    let tool_batch = requests[1]["messages"]
        .as_array()
        .unwrap()
        .iter()
        .flat_map(|message| message["content"].as_array().into_iter().flatten())
        .filter(|block| block["type"] == "tool_result")
        .collect::<Vec<_>>();
    assert_eq!(tool_batch.len(), 3);
    assert!(tool_batch
        .iter()
        .any(|block| block["tool_use_id"] == "foreground"
            && block["content"].to_string().contains("verified-foreground")));
    assert!(requests[2]["messages"]
        .to_string()
        .contains("Next operator entry"));
    let encoded = serde_json::to_string(&requests).unwrap();
    for forbidden in [EARLY_OUTPUT, LATE_OUTPUT, "[Background task"] {
        assert!(
            !encoded.contains(forbidden),
            "unsolicited append: {forbidden}"
        );
    }

    agent.tools.shutdown().await.unwrap();
}
