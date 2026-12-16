//! Exercise real parent/child model loops with a local scripted provider.
#![allow(clippy::unwrap_used, clippy::expect_used)]
use gitcode::{
    agent::{Agent, BASE_PROMPT},
    perm::{Engine, Mode},
    provider::{
        canonical::{Content, Event, Message, Role},
        transport::Client,
    },
    tools::Tools,
};
use std::{sync::Arc, time::Duration};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::TcpListener,
    sync::Barrier,
};

fn tool_reply(calls: &[(&str, &str, serde_json::Value)]) -> String {
    let mut s = "data: {\"type\":\"message_start\",\"message\":{}}\n\n".to_string();
    for (index, (id, name, input)) in calls.iter().enumerate() {
        s.push_str(&format!("data: {}\n\n", serde_json::json!({"type":"content_block_start","index":index,"content_block":{"type":"tool_use","id":id,"name":name,"input":input}})));
        s.push_str(&format!(
            "data: {}\n\n",
            serde_json::json!({"type":"content_block_stop","index":index})
        ));
    }
    s.push_str("data: {\"type\":\"message_delta\",\"delta\":{\"stop_reason\":\"tool_use\"}}\n\ndata: {\"type\":\"message_stop\"}\n\n");
    s
}
fn text_reply(text: &str) -> String {
    format!("data: {{\"type\":\"message_start\",\"message\":{{}}}}\n\ndata: {{\"type\":\"content_block_start\",\"index\":0,\"content_block\":{{\"type\":\"text\",\"text\":\"\"}}}}\n\ndata: {}\n\ndata: {{\"type\":\"content_block_stop\",\"index\":0}}\n\ndata: {{\"type\":\"message_delta\",\"delta\":{{\"stop_reason\":\"end_turn\"}}}}\n\ndata: {{\"type\":\"message_stop\"}}\n\n", serde_json::json!({"type":"content_block_delta","index":0,"delta":{"type":"text_delta","text":text}}))
}

#[tokio::test]
async fn parent_cutoff_waits_for_an_already_started_child_without_another_request() {
    use gitcode::agent::{InputQueue, TurnCheckpoint};
    use tokio::sync::Notify;

    let root = tempfile::tempdir().unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let release_child = Arc::new(Notify::new());
    let release = release_child.clone();
    let server = tokio::spawn(async move {
        let mut workers = Vec::new();
        for _ in 0..3 {
            let (mut socket, _) = listener.accept().await.unwrap();
            let release = release.clone();
            workers.push(tokio::spawn(async move {
                let mut bytes = Vec::new();
                let mut buf = [0; 8192];
                let body: serde_json::Value = loop {
                    let n = socket.read(&mut buf).await.unwrap();
                    assert!(n > 0);
                    bytes.extend_from_slice(&buf[..n]);
                    if let Some(end) = bytes.windows(4).position(|s| s == b"\r\n\r\n") {
                        let headers = String::from_utf8_lossy(&bytes[..end]);
                        let len = headers.lines().find_map(|line| {
                            let (name, value) = line.split_once(':')?;
                            name.eq_ignore_ascii_case("content-length")
                                .then(|| value.trim().parse::<usize>().unwrap())
                        }).unwrap();
                        if bytes.len() >= end + 4 + len {
                            break serde_json::from_slice(&bytes[end + 4..end + 4 + len]).unwrap();
                        }
                    }
                };
                let messages = body["messages"].as_array().unwrap();
                let first = messages[0]["content"].to_string();
                let reply = if first.contains("CHECK_FIXTURE") {
                    release.notified().await;
                    text_reply("child report after parent cutoff")
                } else if messages.len() == 1 {
                    tool_reply(&[(
                        "child", "Agent",
                        serde_json::json!({"subagent_type":"explore","description":"check","prompt":"CHECK_FIXTURE"}),
                    )])
                } else {
                    assert!(body["messages"].to_string().contains("started in the background"));
                    text_reply("partial parent text").replace("end_turn", "max_tokens")
                };
                socket.write_all(format!(
                    "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{reply}",
                    reply.len()
                ).as_bytes()).await.unwrap();
            }));
        }
        for worker in workers {
            worker.await.unwrap();
        }
    });
    let mut agent = Agent {
        client: Client::new(
            &format!("http://{address}"),
            None,
            false,
            Duration::from_secs(5),
        )
        .unwrap(),
        tools: Tools::new(Engine::new(root.path(), Mode::Default).unwrap()),
        model: "fixture".into(),
        system: BASE_PROMPT.into(),
        max_turns: 2,
        max_tokens: 128,
        compaction: gitcode::agent::context::Compaction::new(200_000, 0.9),
    };
    let messages = vec![Message::text(Role::User, "Observe the fixture")];
    let checkpoint = TurnCheckpoint::new(messages.clone());
    let queue = InputQueue::default();
    let (progress, mut events) = tokio::sync::mpsc::channel(64);
    let turn = agent.run_with_steering(messages, Some(&progress), Some(&checkpoint), Some(&queue));
    tokio::pin!(turn);
    let outcome = tokio::time::timeout(Duration::from_secs(8), async {
        loop {
            tokio::select! {
                result = &mut turn => break result.unwrap(),
                Some(event) = events.recv() => {
                    if matches!(event, Event::ResponseCommitted { ref text, .. } if text == "partial parent text") {
                        release_child.notify_one();
                    }
                }
            }
        }
    }).await.unwrap();
    assert!(outcome.text.contains("partial parent text"));
    assert!(outcome.text.contains("child report after parent cutoff"));
    assert_eq!(outcome.requests, 3);
    assert!(serde_json::to_string(&checkpoint.stable())
        .unwrap()
        .contains("child report after parent cutoff"));
    server.await.unwrap();
}

#[tokio::test]
async fn children_run_in_parallel_with_isolated_context_and_enforced_read_only_tools() {
    let root = std::env::temp_dir().join(format!("gitcode-subagents-{}", std::process::id()));
    let profiles = root.join(".gitcode/agents");
    std::fs::create_dir_all(&profiles).unwrap();
    std::fs::write(
        profiles.join("identity-fixture.md"),
        "---\nname: identity-fixture\ndescription: Read-only model fixture\ntools: [Read]\nmodel: fixture/child-route\n---\nReview the fixture.\n",
    )
    .unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let barrier = Arc::new(Barrier::new(2));
    let server = tokio::spawn(async move {
        let mut jobs = Vec::new();
        for _ in 0..5 {
            let (mut socket, _) = listener.accept().await.unwrap();
            let barrier = barrier.clone();
            jobs.push(tokio::spawn(async move {
                let mut bytes = Vec::new();
                let mut buf = [0; 8192];
                let body = loop {
                    let n = socket.read(&mut buf).await.unwrap();
                    assert!(n > 0);
                    bytes.extend_from_slice(&buf[..n]);
                    if let Some(end) = bytes.windows(4).position(|s| s == b"\r\n\r\n") {
                        let len = String::from_utf8_lossy(&bytes[..end]).lines().find_map(|line| line.to_ascii_lowercase().strip_prefix("content-length: ").and_then(|v| v.parse::<usize>().ok())).unwrap();
                        if bytes.len() >= end + 4 + len { break serde_json::from_slice::<serde_json::Value>(&bytes[end+4..end+4+len]).unwrap(); }
                    }
                };
                let messages = body["messages"].as_array().unwrap();
                let first = messages[0]["content"].to_string();
                let expected_model = if first.contains("TASK_BETA") {
                    "fixture/child-route"
                } else {
                    "mock"
                };
                assert_eq!(body["model"], expected_model);
                let system = body["system"]
                    .as_str()
                    .or_else(|| body["system"][0]["text"].as_str())
                    .unwrap();
                assert!(system.contains(&format!("requested model ID = \"{expected_model}\"")));
                assert_eq!(system.matches("requested model ID").count(), 1);
                let response = if first.contains("PARENT_REQUEST") {
                    if messages.len() == 1 {
                        assert!(body["tools"].as_array().unwrap().iter().any(|v| v["name"] == "Agent"));
                        tool_reply(&[
                            ("a1", "Agent", serde_json::json!({"subagent_type":"explore","description":"alpha","prompt":"TASK_ALPHA"})),
                            ("a2", "Agent", serde_json::json!({"subagent_type":"identity-fixture","description":"beta","prompt":"TASK_BETA"})),
                        ])
                    } else {
                        let all = body["messages"].to_string();
                        assert!(all.contains("alpha report") && all.contains("beta report"));
                        assert!(!all.contains("private child detail"));
                        text_reply("parent final")
                    }
                } else {
                    let definitions = body["tools"].as_array().unwrap();
                    assert!(!definitions.iter().any(|v| v["name"] == "Agent" || v["name"] == "Write"));
                    if messages.len() == 1 {
                        tokio::time::timeout(Duration::from_secs(5), barrier.wait()).await.expect("children must run concurrently");
                        if first.contains("TASK_ALPHA") {
                            tool_reply(&[("evil", "Write", serde_json::json!({"path":"blocked.txt","content":"forbidden"})), ("nested", "Agent", serde_json::json!({"subagent_type":"explore","description":"nested","prompt":"nested"})), ("read", "Read", serde_json::json!({"path":"blocked.txt"}))])
                        } else {
                            assert!(first.contains("TASK_BETA"));
                            text_reply("beta report")
                        }
                    } else {
                        assert!(first.contains("TASK_ALPHA"));
                        assert!(body["messages"].to_string().contains("Tool Write is not permitted"));
                        assert!(body["messages"].to_string().contains("Tool Agent is not permitted"));
                        #[cfg(unix)]
                        assert!(body["messages"].to_string().contains("child hook blocked read"));
                        text_reply("alpha report")
                    }
                };
                socket.write_all(format!("HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{response}", response.len()).as_bytes()).await.unwrap();
            }));
        }
        for job in jobs {
            job.await.unwrap();
        }
    });
    let client = Client::new(
        &format!("http://{address}"),
        None,
        false,
        Duration::from_secs(10),
    )
    .unwrap();
    let tools = Tools::new(Engine::new(&root, Mode::Bypass).unwrap());
    #[cfg(unix)]
    let tools = {
        let mut tools = tools;
        tools.set_hooks(vec![gitcode::extensibility::HookRule {
            event: gitcode::extensibility::HookEvent::PreToolUse,
            matcher: Some("Read".into()),
            command: "echo 'child hook blocked read' >&2; exit 2".into(),
            timeout_ms: 5000,
        }]);
        tools
    };
    let mut agent = Agent {
        client,
        tools,
        model: "mock".into(),
        system: BASE_PROMPT.into(),
        max_turns: 0,
        max_tokens: 128,
        compaction: gitcode::agent::context::Compaction::new(200_000, 0.9),
    };
    let (sender, mut receiver) = tokio::sync::mpsc::channel(64);
    let outcome = tokio::time::timeout(
        Duration::from_secs(12),
        agent.run(
            vec![Message::text(Role::User, "PARENT_REQUEST")],
            Some(&sender),
        ),
    )
    .await
    .unwrap()
    .unwrap();
    drop(sender);
    let mut started = Vec::new();
    let mut finished = Vec::new();
    while let Some(event) = receiver.recv().await {
        match event {
            Event::SubagentStarted { id, .. } => started.push(id),
            Event::SubagentFinished { id, success, .. } => {
                assert!(success);
                finished.push(id);
            }
            _ => {}
        }
    }
    started.sort();
    finished.sort();
    assert_eq!(started, ["a1", "a2"]);
    assert_eq!(finished, ["a1", "a2"]);
    assert_eq!(outcome.text, "parent final");
    assert!(!root.join("blocked.txt").exists());
    let results = &outcome.messages[2].content;
    assert!(
        matches!(&results[0], Content::ToolResult { tool_use_id, content, .. } if tool_use_id == "a1" && content == "alpha report")
    );
    assert!(
        matches!(&results[1], Content::ToolResult { tool_use_id, content, .. } if tool_use_id == "a2" && content == "beta report")
    );
    server.await.unwrap();
    std::fs::remove_dir_all(root).unwrap();
}

#[tokio::test]
async fn interrupt_keeps_completed_child_and_marks_only_the_unfinished_child() {
    use gitcode::agent::TurnCheckpoint;
    let root = std::env::temp_dir().join(format!("gitcode-child-cancel-{}", std::process::id()));
    std::fs::create_dir_all(&root).unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let barrier = Arc::new(Barrier::new(2));
    let server = tokio::spawn(async move {
        for _ in 0..3 {
            let (mut socket, _) = listener.accept().await.unwrap();
            let barrier = barrier.clone();
            tokio::spawn(async move {
                let mut bytes = Vec::new();
                let mut buf = [0; 8192];
                let body = loop {
                    let n = socket.read(&mut buf).await.unwrap();
                    if n == 0 {
                        return;
                    }
                    bytes.extend_from_slice(&buf[..n]);
                    if let Some(end) = bytes.windows(4).position(|s| s == b"\r\n\r\n") {
                        let len = String::from_utf8_lossy(&bytes[..end])
                            .lines()
                            .find_map(|line| {
                                line.to_ascii_lowercase()
                                    .strip_prefix("content-length: ")
                                    .and_then(|v| v.parse::<usize>().ok())
                            })
                            .unwrap();
                        if bytes.len() >= end + 4 + len {
                            break serde_json::from_slice::<serde_json::Value>(
                                &bytes[end + 4..end + 4 + len],
                            )
                            .unwrap();
                        }
                    }
                };
                let text = body["messages"][0]["content"].to_string();
                if !text.contains("PARENT_CANCEL") {
                    barrier.wait().await;
                }
                let response = if text.contains("PARENT_CANCEL") {
                    tool_reply(&[
                        (
                            "fast",
                            "Agent",
                            serde_json::json!({"subagent_type":"explore","description":"fast","prompt":"TASK_FAST"}),
                        ),
                        (
                            "slow",
                            "Agent",
                            serde_json::json!({"subagent_type":"explore","description":"slow","prompt":"TASK_SLOW"}),
                        ),
                    ])
                } else if text.contains("TASK_FAST") {
                    text_reply("finished child")
                } else {
                    std::future::pending::<()>().await;
                    return;
                };
                socket.write_all(format!("HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{response}", response.len()).as_bytes()).await.unwrap();
            });
        }
    });
    let client = Client::new(
        &format!("http://{address}"),
        None,
        false,
        Duration::from_secs(20),
    )
    .unwrap();
    let mut agent = Agent {
        client,
        tools: Tools::new(Engine::new(&root, Mode::Bypass).unwrap()),
        model: "mock".into(),
        system: BASE_PROMPT.into(),
        max_turns: 4,
        max_tokens: 128,
        compaction: gitcode::agent::context::Compaction::new(200_000, 0.9),
    };
    let initial = vec![Message::text(Role::User, "PARENT_CANCEL")];
    let checkpoint = TurnCheckpoint::new(initial.clone());
    let (sender, mut receiver) = tokio::sync::mpsc::channel(64);
    let mut run = Box::pin(agent.run_with_checkpoint(initial, Some(&sender), Some(&checkpoint)));
    loop {
        tokio::select! {
            result = &mut run => panic!("finished unexpectedly: {result:?}"),
            event = receiver.recv() => if matches!(event, Some(Event::ToolFinished { ref id, .. }) if id == "fast") { break; },
            _ = tokio::time::sleep(Duration::from_secs(10)) => panic!("timeout"),
        }
    }
    drop(run);
    let recovered = checkpoint.interrupted("");
    let results = &recovered[2].content;
    assert!(
        matches!(&results[0], Content::ToolResult { tool_use_id, content, is_error: false } if tool_use_id == "fast" && content == "finished child")
    );
    assert!(
        matches!(&results[1], Content::ToolResult { tool_use_id, is_error: true, .. } if tool_use_id == "slow")
    );
    server.await.unwrap();
    std::fs::remove_dir_all(root).unwrap();
}

#[tokio::test]
async fn steering_reaches_parent_while_subagent_is_running() {
    use gitcode::agent::InputQueue;
    use tokio::sync::{mpsc, Notify};
    let root = tempfile::tempdir().unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let release_child = Arc::new(Notify::new());
    let (child_started_tx, mut child_started_rx) = mpsc::channel::<()>(1);
    let (steering_seen_tx, mut steering_seen_rx) = mpsc::channel::<()>(1);
    let (parent_wait_tx, mut parent_wait_rx) = mpsc::channel::<()>(1);
    let release = release_child.clone();
    let server = tokio::spawn(async move {
        let mut workers = Vec::new();
        for _ in 0..5 {
            let (mut socket, _) = listener.accept().await.unwrap();
            let release = release.clone();
            let child_started_tx = child_started_tx.clone();
            let steering_seen_tx = steering_seen_tx.clone();
            let parent_wait_tx = parent_wait_tx.clone();
            workers.push(tokio::spawn(async move {
                let mut bytes = Vec::new();
                let mut buf = [0; 8192];
                let body: serde_json::Value = loop {
                    let n = socket.read(&mut buf).await.unwrap();
                    assert!(n > 0);
                    bytes.extend_from_slice(&buf[..n]);
                    if let Some(end) = bytes.windows(4).position(|s| s == b"\r\n\r\n") {
                        let len = String::from_utf8_lossy(&bytes[..end]).lines().find_map(|line| line.to_ascii_lowercase().strip_prefix("content-length: ").and_then(|v| v.parse::<usize>().ok())).unwrap();
                        if bytes.len() >= end + 4 + len { break serde_json::from_slice(&bytes[end+4..end+4+len]).unwrap(); }
                    }
                };
                let messages = body["messages"].to_string();
                let response = if messages.contains("CHILD_TASK") && !messages.contains("PARENT_TASK") {
                    child_started_tx.send(()).await.unwrap();
                    release.notified().await;
                    text_reply("child completed report")
                } else if messages.contains("child completed report") {
                    text_reply("final with child report")
                } else if messages.contains("USER_STEERING") {
                    steering_seen_tx.send(()).await.unwrap();
                    text_reply("steering received while child runs")
                } else if messages.contains("started in the background") {
                    parent_wait_tx.send(()).await.unwrap();
                    text_reply("waiting for child")
                } else {
                    tool_reply(&[("child-1", "Agent", serde_json::json!({"subagent_type":"explore","description":"inspect","prompt":"CHILD_TASK"}))])
                };
                socket.write_all(format!("HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{response}", response.len()).as_bytes()).await.unwrap();
            }));
        }
        for worker in workers {
            worker.await.unwrap();
        }
    });
    let client = Client::new(
        &format!("http://{address}"),
        None,
        false,
        Duration::from_secs(10),
    )
    .unwrap();
    let mut agent = Agent {
        client,
        tools: Tools::new(Engine::new(root.path(), Mode::Bypass).unwrap()),
        model: "mock".into(),
        system: BASE_PROMPT.into(),
        max_turns: 8,
        max_tokens: 128,
        compaction: gitcode::agent::context::Compaction::new(200_000, 0.9),
    };
    let queue = InputQueue::default();
    let (progress_tx, mut progress_rx) = mpsc::channel(128);
    let receiver_queue = queue.clone();
    let receiver = tokio::spawn(async move {
        while let Some(event) = progress_rx.recv().await {
            if matches!(event, Event::SteeringApplied { .. }) {
                receiver_queue.acknowledge();
            }
        }
    });
    let run_queue = queue.clone();
    let run = tokio::spawn(async move {
        agent
            .run_with_steering(
                vec![Message::text(Role::User, "PARENT_TASK")],
                Some(&progress_tx),
                None,
                Some(&run_queue),
            )
            .await
    });
    tokio::time::timeout(Duration::from_secs(5), child_started_rx.recv())
        .await
        .unwrap()
        .unwrap();
    tokio::time::timeout(Duration::from_secs(5), parent_wait_rx.recv())
        .await
        .unwrap()
        .unwrap();
    queue.push_back("USER_STEERING".into());
    tokio::time::timeout(Duration::from_secs(5), steering_seen_rx.recv())
        .await
        .expect("parent must receive steering before child is released")
        .unwrap();
    release_child.notify_one();
    let outcome = tokio::time::timeout(Duration::from_secs(10), run)
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    assert_eq!(outcome.text, "final with child report");
    assert!(outcome
        .messages
        .iter()
        .any(|m| m.content.iter().any(
            |c| matches!(c, Content::Text { text } if text.contains("child completed report"))
        )));
    server.await.unwrap();
    receiver.await.unwrap();
}

#[tokio::test]
async fn parallel_reads_preserve_result_order_and_edit_guards() {
    let root = tempfile::tempdir().unwrap();
    std::fs::write(root.path().join("a.txt"), "alpha").unwrap();
    std::fs::write(root.path().join("b.txt"), "beta").unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let server = tokio::spawn(async move {
        for turn in 0..2 {
            let (mut socket, _) = listener.accept().await.unwrap();
            let mut bytes = Vec::new();
            let mut buf = [0; 8192];
            loop {
                let n = socket.read(&mut buf).await.unwrap();
                assert!(n > 0);
                bytes.extend_from_slice(&buf[..n]);
                if let Some(end) = bytes.windows(4).position(|s| s == b"\r\n\r\n") {
                    let len = String::from_utf8_lossy(&bytes[..end])
                        .lines()
                        .find_map(|line| {
                            line.to_ascii_lowercase()
                                .strip_prefix("content-length: ")
                                .and_then(|v| v.parse::<usize>().ok())
                        })
                        .unwrap();
                    if bytes.len() >= end + 4 + len {
                        break;
                    }
                }
            }
            let response = if turn == 0 {
                tool_reply(&[
                    ("r1", "Read", serde_json::json!({"path":"a.txt"})),
                    ("r2", "Read", serde_json::json!({"path":"b.txt"})),
                    (
                        "e1",
                        "Edit",
                        serde_json::json!({"path":"a.txt","old_string":"alpha","new_string":"changed"}),
                    ),
                    (
                        "e2",
                        "Edit",
                        serde_json::json!({"path":"b.txt","old_string":"beta","new_string":"changed too"}),
                    ),
                ])
            } else {
                text_reply("done")
            };
            socket.write_all(format!("HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{response}", response.len()).as_bytes()).await.unwrap();
        }
    });
    let client = Client::new(
        &format!("http://{address}"),
        None,
        false,
        Duration::from_secs(5),
    )
    .unwrap();
    let mut agent = Agent {
        client,
        tools: Tools::new(Engine::new(root.path(), Mode::Bypass).unwrap()),
        model: "mock".into(),
        system: BASE_PROMPT.into(),
        max_turns: 4,
        max_tokens: 128,
        compaction: gitcode::agent::context::Compaction::new(200_000, 0.9),
    };
    let outcome = agent
        .run(vec![Message::text(Role::User, "read and edit")], None)
        .await
        .unwrap();
    let results = &outcome.messages[2].content;
    assert_eq!(results.len(), 4);
    for (result, expected) in results.iter().zip(["r1", "r2", "e1", "e2"]) {
        assert!(
            matches!(result, Content::ToolResult { tool_use_id, is_error: false, .. } if tool_use_id == expected)
        );
    }
    assert_eq!(
        std::fs::read_to_string(root.path().join("a.txt")).unwrap(),
        "changed"
    );
    assert_eq!(
        std::fs::read_to_string(root.path().join("b.txt")).unwrap(),
        "changed too"
    );
    server.await.unwrap();
}

#[cfg(unix)]
#[tokio::test]
async fn delegated_shell_waits_for_actual_command_result() {
    let root = tempfile::tempdir().unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let server = tokio::spawn(async move {
        for step in 0..4 {
            let (mut socket, _) = listener.accept().await.unwrap();
            let mut request = Vec::new();
            let mut chunk = [0; 8192];
            let body = loop {
                let read = socket.read(&mut chunk).await.unwrap();
                assert_ne!(read, 0);
                request.extend_from_slice(&chunk[..read]);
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
                        break serde_json::from_slice::<serde_json::Value>(
                            &request[end + 4..end + 4 + length],
                        )
                        .unwrap();
                    }
                }
            };
            let response = match step {
                0 => tool_reply(&[(
                    "delegate",
                    "Agent",
                    serde_json::json!({"subagent_type":"general-purpose","description":"Run a check","prompt":"Perform the local command fixture"}),
                )]),
                1 => {
                    let schema = body["tools"]
                        .as_array()
                        .unwrap()
                        .iter()
                        .find(|tool| tool["name"] == "Bash")
                        .unwrap();
                    assert!(schema["input_schema"]["properties"]["run_in_background"].is_null());
                    // Emulate stale producer arguments to ensure the runtime itself
                    // waits, rather than relying on the schema to suppress yielding.
                    tool_reply(&[(
                        "child-command",
                        "Bash",
                        serde_json::json!({
                            "command":"sleep 0.6; printf delegated-result",
                            "yield_time_ms": 250,
                            "run_in_background": true,
                        }),
                    )])
                }
                2 => {
                    let result = &body["messages"][2]["content"][0];
                    assert_eq!(result["tool_use_id"], "child-command");
                    assert_eq!(result["content"], "delegated-result");
                    assert_ne!(result["is_error"], true);
                    text_reply("child verified the command")
                }
                _ => text_reply("parent received verified result"),
            };
            socket
                .write_all(
                    format!(
                        "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{response}",
                        response.len()
                    )
                    .as_bytes(),
                )
                .await
                .unwrap();
        }
    });
    let client = Client::new(
        &format!("http://{address}"),
        None,
        false,
        Duration::from_secs(8),
    )
    .unwrap();
    let mut agent = Agent {
        client,
        tools: Tools::new(Engine::new(root.path(), Mode::Bypass).unwrap()),
        model: "fixture".into(),
        system: BASE_PROMPT.into(),
        max_turns: 4,
        max_tokens: 128,
        compaction: gitcode::agent::context::Compaction::new(200_000, 0.9),
    };
    let outcome = tokio::time::timeout(
        Duration::from_secs(10),
        agent.run(
            vec![Message::text(Role::User, "Check the local fixture")],
            None,
        ),
    )
    .await
    .unwrap()
    .unwrap();
    assert!(outcome
        .messages
        .iter()
        .flat_map(|m| &m.content)
        .any(|block| {
            matches!(block, Content::ToolResult { tool_use_id, content, is_error: false }
            if tool_use_id == "delegate" && content == "child verified the command")
        }));
    assert_eq!(outcome.text, "parent received verified result");
    server.await.unwrap();
}
