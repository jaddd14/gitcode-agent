//! Exercise private-file credentials over loopback HTTP. All values are synthetic.
#![allow(clippy::unwrap_used)]

use gitcode::{
    config::Protocol,
    credentials,
    provider::{
        canonical::{Message, Request, Role},
        transport::Client,
    },
};
use std::{io::Write, time::Duration};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{TcpListener, TcpStream},
    sync::mpsc,
    task::JoinHandle,
};

const OK: (u16, &str) = (200, "data: {\"choices\":[{\"delta\":{\"content\":\"ok\"},\"finish_reason\":\"stop\"}]}\n\ndata: [DONE]\n\n");
const DENIED: (u16, &str) = (401, "invalid_api_key");

fn request() -> Request {
    Request {
        model: "mock".into(),
        system: "test".into(),
        messages: vec![Message::text(Role::User, "hello")],
        tools: vec![],
        max_tokens: 32,
    }
}

// Read the complete request before closing the socket, including any POST body.
async fn read_call(socket: &mut TcpStream) -> String {
    let mut bytes = Vec::new();
    let mut buf = [0; 4096];
    loop {
        let n = socket.read(&mut buf).await.unwrap();
        assert_ne!(n, 0);
        bytes.extend_from_slice(&buf[..n]);
        if let Some(end) = bytes.windows(4).position(|s| s == b"\r\n\r\n") {
            let headers = String::from_utf8_lossy(&bytes[..end]).to_ascii_lowercase();
            let size: usize = headers
                .lines()
                .find_map(|s| s.strip_prefix("content-length: "))
                .unwrap_or("0")
                .parse()
                .unwrap();
            if bytes.len() >= end + 4 + size {
                let key = headers
                    .lines()
                    .find_map(|s| s.strip_prefix("authorization: bearer "))
                    .unwrap();
                let path = headers.split_ascii_whitespace().nth(1).unwrap();
                return format!("{key} {path}");
            }
        }
    }
}

struct Fixture {
    client: Client,
    calls: mpsc::UnboundedReceiver<String>,
    task: JoinHandle<()>,
}

impl Fixture {
    async fn new(keys: &str, responses: &[(u16, &'static str)]) -> Self {
        let mut file = tempfile::NamedTempFile::new().unwrap();
        file.write_all(keys.as_bytes()).unwrap();
        let credential = credentials::read(&file.into_temp_path()).unwrap();
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let client = Client::with_protocol(
            &format!("http://{address}/v1"),
            Some(credential),
            true,
            Duration::from_secs(8),
            Protocol::OpenaiChat,
        )
        .unwrap();
        let (tx, calls) = mpsc::unbounded_channel();
        let replies = responses.to_vec();
        let task = tokio::spawn(async move {
            let mut replies = replies.into_iter();
            loop {
                let (mut socket, _) = listener.accept().await.unwrap();
                tx.send(read_call(&mut socket).await).unwrap();
                let (code, body) = replies.next().unwrap_or((400, "unexpected call"));
                let delay = if code == 503 {
                    "Retry-After: 0\r\n"
                } else {
                    ""
                };
                let response = format!(
                    "HTTP/1.1 {code} Test\r\n{delay}Content-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                socket.write_all(response.as_bytes()).await.unwrap();
            }
        });
        Self {
            client,
            calls,
            task,
        }
    }

    fn trace(&mut self) -> Vec<String> {
        std::iter::from_fn(|| self.calls.try_recv().ok()).collect()
    }

    fn assert_chat_keys(&mut self, keys: &[&str]) {
        let expected: Vec<_> = keys
            .iter()
            .map(|k| format!("{k} /v1/chat/completions"))
            .collect();
        assert_eq!(self.trace(), expected);
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        self.task.abort();
    }
}

#[tokio::test]
async fn one_key_and_duplicate_lines_preserve_exact_failure() {
    for keys in ["alpha", "alpha\r\n\r\nalpha\r\n"] {
        let mut fixture = Fixture::new(keys, &[DENIED, OK]).await;
        assert_eq!(
            fixture.client.run(&request(), None).await.unwrap_err(),
            "provider HTTP status 401"
        );
        fixture.assert_chat_keys(&["alpha"]);
    }
}

#[tokio::test]
async fn retries_finish_before_switch_and_clones_keep_the_winner() {
    let mut replies = vec![(503, ""); 4];
    replies.extend([OK, OK]);
    let mut fixture = Fixture::new("alpha\nalpha\nbeta\ngamma", &replies).await;
    let sibling = fixture.client.clone();
    fixture.client.run(&request(), None).await.unwrap();
    sibling.run(&request(), None).await.unwrap();
    fixture.assert_chat_keys(&["alpha", "alpha", "alpha", "alpha", "beta", "beta"]);
}

#[tokio::test]
async fn five_replacements_then_stop_until_next_request() {
    let mut replies = vec![DENIED; 6];
    replies.push(OK);
    let mut fixture = Fixture::new("a\nb\nc\nd\ne\nf\ng\nh\ni\nj", &replies).await;
    assert_eq!(
        fixture.client.run(&request(), None).await.unwrap_err(),
        "provider HTTP status 401"
    );
    fixture.assert_chat_keys(&["a", "b", "c", "d", "e", "f"]);
    fixture.client.run(&request(), None).await.unwrap();
    fixture.assert_chat_keys(&["g"]);
}

#[tokio::test]
async fn partial_stream_does_not_replay_with_another_key() {
    let partial = (
        200,
        "data: {\"choices\":[{\"delta\":{\"content\":\"draft\"}}]}\n\n",
    );
    let mut fixture = Fixture::new("alpha\nbeta", &[partial, OK]).await;
    assert_eq!(
        fixture.client.run(&request(), None).await.unwrap_err(),
        "Chat stream ended before DONE"
    );
    fixture.assert_chat_keys(&["alpha"]);
}

#[tokio::test]
async fn catalog_switches_before_page_one_but_never_forwards_a_cursor_to_another_key() {
    let page = (200, r#"{"data":[{"id":"one"}],"has_more":true}"#);
    let mut fixture = Fixture::new("alpha\nbeta\ngamma", &[DENIED, page, DENIED]).await;
    assert_eq!(
        fixture.client.list_models().await.unwrap_err(),
        "Provider returned HTTP 401"
    );
    assert_eq!(
        fixture.trace(),
        [
            "alpha /v1/models",
            "beta /v1/models",
            "beta /v1/models?after_id=one"
        ]
    );
}
