//! Durable single-turn runner for the command-line entry point.

use gitcode::{
    agent::{Agent, TurnCheckpoint},
    config::Config,
    headless::{HeadlessEvent, OutputFormat},
    logging::Logger,
    provider::canonical::{Event, Message, Role},
    session::store::{Session, SessionStore},
    tools::Tools,
};
use std::io::{self, Write};

struct Journal {
    store: SessionStore,
    id: String,
    persisted: usize,
}

impl Journal {
    async fn persist(&mut self, messages: &[Message]) -> Result<(), String> {
        let tail = messages
            .get(self.persisted..)
            .ok_or("headless checkpoint lost its stable prefix")?;
        self.append(tail.to_vec()).await
    }

    async fn persist_checkpoint(&mut self, checkpoint: &TurnCheckpoint) -> Result<(), String> {
        let tail = checkpoint
            .stable_tail(self.persisted)
            .ok_or("headless checkpoint lost its stable prefix")?;
        self.append(tail).await
    }

    async fn append(&mut self, tail: Vec<Message>) -> Result<(), String> {
        if tail.is_empty() {
            return Ok(());
        }
        let len = tail.len();
        let expected = self.persisted;
        let (store, id) = (self.store.clone(), self.id.clone());
        tokio::task::spawn_blocking(move || store.append_checked(&id, expected, &tail))
            .await
            .map_err(|error| error.to_string())?
            .map_err(|error| error.to_string())?;
        self.persisted += len;
        Ok(())
    }
}

struct Output {
    format: OutputFormat,
    partial: String,
    error: Option<String>,
}

impl Output {
    fn write(&mut self, event: HeadlessEvent) {
        if self.error.is_none() {
            let result = event.to_jsonl().and_then(|line| self.write_line(&line));
            self.error = result.err();
        }
    }

    fn write_line(&self, line: &str) -> Result<(), String> {
        let mut stdout = io::stdout().lock();
        writeln!(stdout, "{line}")
            .and_then(|()| stdout.flush())
            .map_err(|error| format!("could not write headless output: {error}"))
    }

    fn observe(&mut self, event: Event, emit: bool) {
        let event = match event {
            Event::TextDelta { text } => {
                self.partial.push_str(&text);
                HeadlessEvent::MessageDelta { text }
            }
            Event::ThinkingDelta { text } => HeadlessEvent::ThinkingDelta { text },
            Event::RetryNotice {
                attempt,
                max_attempts,
                delay_ms,
            } => {
                self.partial.clear();
                HeadlessEvent::RetryNotice {
                    attempt,
                    max_attempts,
                    delay_ms,
                }
            }
            Event::ResponseCommitted { text, tool_calls } => {
                self.partial.clear();
                HeadlessEvent::ResponseCommitted { text, tool_calls }
            }
            Event::ToolStarted { id, name, input } => HeadlessEvent::ToolUse { id, name, input },
            Event::ToolFinished {
                id,
                output,
                is_error,
                ..
            } => HeadlessEvent::ToolResult {
                tool_use_id: id,
                content: output,
                is_error,
            },
            _ => return,
        };
        if emit && self.format == OutputFormat::StreamJson {
            self.write(event);
        }
    }
}

#[cfg(unix)]
struct Signals {
    interrupt: tokio::signal::unix::Signal,
    terminate: tokio::signal::unix::Signal,
    hangup: tokio::signal::unix::Signal,
}

#[cfg(unix)]
impl Signals {
    fn new() -> io::Result<Self> {
        use tokio::signal::unix::{signal, SignalKind};
        Ok(Self {
            interrupt: signal(SignalKind::interrupt())?,
            terminate: signal(SignalKind::terminate())?,
            hangup: signal(SignalKind::hangup())?,
        })
    }

    async fn wait(&mut self) -> i32 {
        tokio::select! {
            _ = self.terminate.recv() => libc::SIGTERM,
            _ = self.hangup.recv() => libc::SIGHUP,
            _ = self.interrupt.recv() => libc::SIGINT,
        }
    }
}

#[cfg(not(unix))]
struct Signals;

#[cfg(not(unix))]
impl Signals {
    fn new() -> io::Result<Self> {
        Ok(Self)
    }

    async fn wait(&mut self) -> i32 {
        if tokio::signal::ctrl_c().await.is_ok() {
            libc::SIGINT
        } else {
            std::future::pending().await
        }
    }
}

async fn observe(
    event: Event,
    checkpoint: &TurnCheckpoint,
    journal: &mut Journal,
    output: &mut Output,
    emit: bool,
) -> Result<(), String> {
    // Persist the safe prefix before publishing its progress. Results within
    // an unfinished batch stay in the stop snapshot until the batch settles.
    if matches!(
        event,
        Event::ResponseCommitted { .. } | Event::ToolFinished { .. } | Event::ToolBatchCommitted
    ) {
        journal.persist_checkpoint(checkpoint).await?;
    }
    output.observe(event, emit);
    Ok(())
}

pub(super) async fn run(
    agent: &mut Agent,
    store: SessionStore,
    session: Session,
    prompt: String,
    format: OutputFormat,
    config: &Config,
    logger: &Logger,
) -> Result<(), String> {
    let mut signals = Signals::new().map_err(|error| error.to_string())?;
    let mut journal = Journal {
        store,
        id: session.id.clone(),
        persisted: session.messages.len(),
    };
    let mut history = session.messages;
    history.push(Message::text(Role::User, prompt));
    journal.persist(&history).await?;

    let mut output = Output {
        format,
        partial: String::new(),
        error: None,
    };
    if format == OutputFormat::StreamJson {
        output.write(HeadlessEvent::Init {
            session_id: session.id.clone(),
            model: config.model.clone(),
            provider: config.provider.name.clone(),
            tools: Tools::definitions().into_iter().map(|d| d.name).collect(),
        });
    }
    let checkpoint = TurnCheckpoint::new(history.clone());
    let started = std::time::Instant::now();
    let mut signal_received = None;
    let mut output_interrupted = false;
    let (sender, mut progress) = tokio::sync::mpsc::channel(256);
    let result = {
        let turn = agent.run_with_checkpoint(history, Some(&sender), Some(&checkpoint));
        tokio::pin!(turn);
        loop {
            if let Some(error) = &output.error {
                output_interrupted = true;
                break Err(error.clone());
            }
            tokio::select! {
                biased;
                signal = signals.wait() => {
                    signal_received = Some(signal);
                    break Err(if signal == libc::SIGINT {
                        "turn interrupted by operator".into()
                    } else {
                        "turn interrupted by process shutdown".into()
                    });
                }
                event = progress.recv() => {
                    if let Some(event) = event {
                        if let Err(error) =
                            observe(event, &checkpoint, &mut journal, &mut output, true).await
                        {
                            break Err(error);
                        }
                    }
                }
                result = &mut turn => break result,
            }
        }
    };
    drop(sender);
    // Some final events can be enqueued in the same poll that finishes the
    // runner. Drain without ever starting another operation after a stop.
    let mut result = result;
    while let Ok(event) = progress.try_recv() {
        let emit = result.is_ok() || (signal_received.is_none() && !output_interrupted);
        if let Err(error) = observe(event, &checkpoint, &mut journal, &mut output, emit).await {
            if result.is_ok() {
                result = Err(error);
            }
        }
    }
    let recovered;
    let messages = match &result {
        Ok(outcome) => &outcome.messages,
        Err(_) => {
            recovered = match signal_received {
                Some(libc::SIGINT) => checkpoint.interrupted(&output.partial),
                Some(_) => checkpoint.terminated(&output.partial),
                None => checkpoint.failed(&output.partial),
            };
            &recovered
        }
    };
    let saved = journal.persist(messages).await;
    // Always stop tracked foreground and background work, even if the caller
    // stopped reading stdout or the journal could not be written.
    let cleanup = agent.tools.shutdown().await;
    let meta_saved = if saved.is_ok() {
        if let Ok(Some(compacted)) = agent.compaction.snapshot(messages) {
            let store = journal.store.clone();
            let id = journal.id.clone();
            tokio::task::spawn_blocking(move || {
                let _ = store.save_compaction(&id, &compacted);
            })
            .await
            .map_err(|error| error.to_string())
        } else {
            Ok(())
        }
    } else {
        Ok(())
    };
    let duration_ms = started.elapsed().as_millis().min(u128::from(u64::MAX)) as u64;
    if let Some(signal) = signal_received {
        if let Err(error) = &saved {
            eprintln!("GitCode could not save the interrupted chat: {error}");
        }
        if let Err(error) = &cleanup {
            eprintln!("GitCode could not confirm that all owned tools stopped: {error}");
        }
        if format != OutputFormat::Text {
            if let Err(error) = &result {
                output.write(HeadlessEvent::Error {
                    error: logger.redact(error),
                    duration_ms,
                });
            }
        }
        // Match the interactive entry point: preserve the Unix signal status
        // only after the journal and owned workers are settled.
        #[cfg(unix)]
        signal_hook::low_level::emulate_default_handler(signal)
            .map_err(|error| error.to_string())?;
        #[cfg(not(unix))]
        let _ = signal;
    }
    saved?;
    cleanup?;
    meta_saved?;
    match result {
        Ok(outcome) => {
            if let Some(home) = gitcode::platform::home_dir() {
                let id = journal.id;
                let project = session.project;
                let provider = config.provider.name.clone();
                let requests = outcome.request_usage;
                let saved_usage = tokio::task::spawn_blocking(move || {
                    gitcode::usage::record_requests(&home, &id, &project, &provider, &requests)
                })
                .await;
                if !matches!(saved_usage, Ok(Ok(()))) {
                    eprintln!("Could not save usage statistics.");
                }
            }
            if output.error.is_none() {
                match format {
                    OutputFormat::Text => output.write_line(&outcome.text)?,
                    OutputFormat::Json | OutputFormat::StreamJson => {
                        output.write(HeadlessEvent::Result {
                            text: outcome.text,
                            usage: outcome.usage,
                            requests: outcome.requests as usize,
                            duration_ms,
                            is_error: false,
                        });
                    }
                }
            }
            output.error.map_or(Ok(()), Err)
        }
        Err(error) => {
            if format != OutputFormat::Text && signal_received.is_none() {
                output.write(HeadlessEvent::Error {
                    error: logger.redact(&error),
                    duration_ms,
                });
            }
            Err(error)
        }
    }
}
