//! Minimal interactive orchestration with native scrollback and cancellable turns.

use super::{
    capabilities::{Capabilities, TerminalFeedback},
    commands,
    header::Header,
    input::{Action, Editor},
    intro,
    render::{Frame, Renderer},
    statusbar::{Status, TurnActivity},
    term::TerminalGuard,
    tool_timeline::{self, Flow, Receipt},
    transcript::Transcript,
    widgets,
};
use crate::{
    agent::{Agent, InputQueue},
    config::{self, Provider},
    credentials::{self, Secret, Source},
    provider::canonical::{Content, Event as Progress, Message, Role, Usage},
    session::store::{Session, SessionStore},
    theme::{self, ColorMode, Theme},
    tools::BackgroundCompletion,
};
use crossterm::event::{Event, EventStream};
use futures_util::StreamExt;
use std::{
    collections::VecDeque,
    io,
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc,
    },
    time::{Duration, Instant},
};
use tokio::sync::mpsc;

fn save_selected_model(provider: &crate::config::Provider, model: &str, status: &mut Status) {
    let result = crate::platform::home_dir()
        .ok_or_else(|| io::Error::other("home directory is unavailable"))
        .and_then(|home| crate::model_preferences::set(&home, provider, model));
    if let Err(error) = result {
        status.toast = Some(format!("Couldn't save the selected model: {error}"));
    }
}

fn apply_model_effort(agent: &mut Agent, status: &mut Status) {
    let _ = agent.client.set_effort(None);
    if let Some(home) = crate::platform::home_dir() {
        if let Err(error) = crate::effort_preferences::apply(&mut agent.client, &home, &agent.model)
        {
            status.toast = Some(format!("Couldn't load reasoning effort: {error}"));
        }
    }
    status.effort = agent.client.effort().map(str::to_owned);
}

async fn provider_access(
    home: &std::path::Path,
    profile: &Provider,
) -> Result<(Option<Secret>, Source), String> {
    let home = home.to_owned();
    let key = profile.api_key_env.clone();
    tokio::task::spawn_blocking(move || {
        let env = std::env::vars().collect();
        credentials::resolve_with_source(&home, &key, &env)
    })
    .await
    .map_err(|_| "Couldn't read the access token".to_owned())?
    .map_err(|_| "Couldn't securely read the provider's access token".to_owned())
}

async fn store_token(
    home: &std::path::Path,
    profile: &Provider,
    secret: Secret,
) -> Result<(), String> {
    let home = home.to_owned();
    let key = profile.api_key_env.clone();
    tokio::task::spawn_blocking(move || credentials::store(&home, &key, &secret))
        .await
        .map_err(|_| "Couldn't save the access token".to_owned())?
        .map_err(|_| "Couldn't save the access token. Check permissions on ~/.gitcode/credentials and any existing token.".to_owned())
}

fn credential_status(source: Source) -> &'static str {
    match source {
        Source::Environment => "Using an access token from the environment.",
        Source::Saved => "Using an access token from the private credential store.",
        Source::Keyless => "This provider profile is configured without an access token.",
        Source::Missing => "No access token found. Run /login to enter one securely.",
        Source::Unreadable => {
            "Couldn't read the configured token. Check credential store permissions."
        }
    }
}

/// Apply transport, model, limits and effort together, leaving no stale runtime options.
fn prepare_provider(
    profile: &Provider,
    model: &str,
    secret: Option<Secret>,
    home: &std::path::Path,
) -> Result<crate::provider::transport::Client, String> {
    let mut client = profile.client(secret)?;
    crate::effort_preferences::apply(&mut client, home, model)
        .map_err(|_| "Couldn't load reasoning effort for this model".to_owned())?;
    Ok(client)
}

#[cfg(test)]
fn activate_provider(
    agent: &mut Agent,
    profile: &Provider,
    model: String,
    secret: Option<Secret>,
    home: &std::path::Path,
    status: &mut Status,
) -> Result<(), String> {
    let client = prepare_provider(profile, &model, secret.clone(), home)?;
    apply_provider(agent, profile, model, secret, client, status);
    Ok(())
}

fn apply_provider(
    agent: &mut Agent,
    profile: &Provider,
    model: String,
    secret: Option<Secret>,
    client: crate::provider::transport::Client,
    status: &mut Status,
) {
    if agent.model != model || status.provider != profile.name {
        agent.compaction.clear();
    }
    if let Some(secret) = secret {
        agent.tools.add_memory_secret(secret);
    }
    agent.client = client;
    agent.max_tokens = profile.max_tokens;
    agent.model = model;
    status.provider.clone_from(&profile.name);
    status.model.clone_from(&agent.model);
    status.effort = agent.client.effort().map(str::to_owned);
}

fn refresh_provider_auth(
    agent: &mut Agent,
    profile: &Provider,
    secret: Option<Secret>,
) -> Result<(), String> {
    let mut client = profile.client(secret.clone())?;
    client
        .set_effort(agent.client.effort())
        .map_err(str::to_owned)?;
    if let Some(secret) = secret {
        agent.tools.add_memory_secret(secret);
    }
    agent.client = client;
    Ok(())
}

fn remember_profile(profiles: &mut Vec<Provider>, profile: &Provider) {
    if let Some(entry) = profiles.iter_mut().find(|entry| entry.name == profile.name) {
        entry.clone_from(profile);
    } else {
        profiles.push(profile.clone());
    }
}

async fn credential_command(
    prompt: &str,
    profile: &Provider,
    agent: &mut Agent,
    renderer: &mut Renderer<io::Stdout>,
    events: &mut EventStream,
) -> io::Result<()> {
    let home = crate::platform::home_dir()
        .ok_or_else(|| io::Error::other("home directory is required"))?;
    let (command, args) = prompt
        .trim()
        .split_once(char::is_whitespace)
        .unwrap_or((prompt.trim(), ""));
    let access = provider_access(&home, profile).await;
    let source = access
        .as_ref()
        .map_or(Source::Unreadable, |(_, source)| *source);
    let mut lines = vec![format!("Provider: {}", profile.name)];
    if !profile.api_key_env.is_empty() {
        lines.push(format!("Environment variable: {}", profile.api_key_env));
    }
    lines.push(credential_status(source).into());
    match command {
        "/doctor" => {
            let root = agent.tools.permissions.root.clone();
            let report = tokio::task::spawn_blocking(move || {
                crate::headless::run_doctor_with_source(&root, true, source)
            })
            .await
            .map_err(io::Error::other)?;
            for check in report.checks {
                let mark = if check.ok { "✓" } else { "✗" };
                lines.push(format!("{mark} {}: {}", check.name, check.detail));
            }
            lines.push("Local checks only. No API request was sent.".into());
        }
        "/login" if !args.trim().is_empty() => {
            lines.push("Don't include a token in the command. Run /login on its own.".into());
        }
        "/login" if source == Source::Missing => {
            let Some(secret) = super::provider_picker::read_secret(
                renderer,
                events,
                "Access token",
                &profile.api_key_env,
            )
            .await?
            else {
                return Ok(());
            };
            let result = store_token(&home, profile, secret.clone()).await;
            match result.and_then(|()| refresh_provider_auth(agent, profile, Some(secret))) {
                Ok(()) => lines = vec!["Access token saved and active in this session.".into()],
                Err(error) => lines.push(error),
            }
        }
        "/login" if source == Source::Saved => {
            lines.push("To replace the saved token, run /logout confirm first.".into());
        }
        "/logout" if profile.api_key_env.is_empty() => {}
        "/logout" if args.trim() != "confirm" => {
            lines.push("Run /logout confirm to remove the saved token for this variable.".into());
            lines.push("Environment tokens and tokens for other variables are unchanged.".into());
        }
        "/logout" => {
            let home_dir = home.clone();
            let key = profile.api_key_env.clone();
            match tokio::task::spawn_blocking(move || credentials::remove_saved(&home_dir, &key))
                .await
                .map_err(io::Error::other)?
            {
                Ok(removed) => {
                    match provider_access(&home, profile).await {
                        Ok((secret, source)) => {
                            match refresh_provider_auth(agent, profile, secret) {
                                Ok(()) => {
                                    lines.truncate(2);
                                    lines.push(if removed {
                                        "Saved access token removed.".into()
                                    } else {
                                        "There was no saved access token.".into()
                                    });
                                    lines.push(credential_status(source).into());
                                }
                                Err(error) => lines.push(error),
                            }
                        }
                        Err(error) => {
                            // Never keep a deleted credential active if rereading the store fails.
                            let _ = refresh_provider_auth(agent, profile, None);
                            lines.push(error);
                        }
                    }
                }
                Err(_) => lines.push("Couldn't securely remove the saved access token.".into()),
            }
        }
        _ => {}
    }
    let width = renderer.size().0.saturating_sub(1);
    renderer.finalize_card(&widgets::card(command, &lines, "/provider  /doctor", width))
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod provider_activation_tests {
    use super::*;
    use crate::{
        agent::context::Compaction,
        perm::{Engine, Mode},
        tools::Tools,
    };

    #[test]
    fn one_switch_updates_model_token_limit_and_accounting_label() {
        let home = tempfile::tempdir().unwrap();
        let initial = Provider::default();
        let mut agent = Agent {
            client: initial.client(None).unwrap(),
            tools: Tools::new(Engine::new(home.path(), Mode::Default).unwrap()),
            model: "initial-model".into(),
            system: "operator".into(),
            max_turns: 1,
            max_tokens: initial.max_tokens,
            compaction: Compaction::new(200_000, 0.9),
        };
        let mut status = Status {
            provider: initial.name,
            model: agent.model.clone(),
            ..Status::default()
        };
        let new = Provider {
            name: "local".into(),
            base_url: "http://localhost:9000/v1".into(),
            protocol: config::Protocol::OpenaiChat,
            api_key_env: String::new(),
            max_tokens: 4444,
            ..Provider::default()
        };
        crate::effort_preferences::set(home.path(), "other-model", "low").unwrap();
        activate_provider(
            &mut agent,
            &new,
            "other-model".into(),
            None,
            home.path(),
            &mut status,
        )
        .unwrap();
        assert_eq!(agent.max_tokens, 4444);
        assert_eq!(agent.model, "other-model");
        assert_eq!(agent.client.effort(), Some("low"));
        assert_eq!(status.model, "other-model");
        assert_eq!(status.provider, "local");
    }
}

fn save_effort(agent: &Agent, status: &mut Status) {
    let result = crate::platform::home_dir()
        .ok_or_else(|| io::Error::other("home directory is unavailable"))
        .and_then(|home| {
            crate::effort_preferences::set(
                &home,
                &agent.model,
                agent.client.effort().unwrap_or("default"),
            )
        });
    if let Err(error) = result {
        status.toast = Some(format!("Couldn't save reasoning effort: {error}"));
    }
}

// Keep deadlines independent of event arrival; dropped select futures must not
// restart the frame delay. Skip missed frames rather than burst-rendering them.
fn frame_clock() -> tokio::time::Interval {
    let mut clock = tokio::time::interval(Duration::from_nanos(1_000_000_000 / 60));
    clock.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    clock
}

/// Whether a submitted prompt names a slash command rather than chat text.
///
/// Custom commands live on disk, so their names are checked separately; builtins
/// are resolved in memory and never touch the filesystem on a keystroke.
fn is_slash_command(prompt: &str, custom: &[crate::extensibility::CustomCommand]) -> bool {
    let Some(rest) = prompt.trim().strip_prefix('/') else {
        return false;
    };
    let name = rest
        .split_once(char::is_whitespace)
        .map_or(rest, |(name, _)| name);
    !name.is_empty()
        && (name == "new"
            || crate::extensibility::BUILTIN_COMMANDS
                .iter()
                .any(|command| command.name == name)
            || custom.iter().any(|command| command.name == name))
}

#[derive(Default)]
struct LiveUsage {
    completed: Usage,
    current: Usage,
    characters: u64,
}

impl LiveUsage {
    fn snapshot(&mut self, usage: Usage) {
        self.current = usage;
    }

    // Done is the explicit validated request boundary, not the end of the turn.
    fn finish_request(&mut self) {
        self.completed = self.total();
        self.current = Usage::default();
        self.characters = 0;
    }

    fn add_text(&mut self, text: &str) {
        self.characters = self.characters.saturating_add(text.chars().count() as u64);
    }

    fn total(&self) -> Usage {
        Usage {
            input_tokens: self
                .completed
                .input_tokens
                .saturating_add(self.current.input_tokens),
            output_tokens: self
                .completed
                .output_tokens
                .saturating_add(self.current.output_tokens),
            cache_read_tokens: self
                .completed
                .cache_read_tokens
                .saturating_add(self.current.cache_read_tokens),
            cache_write_tokens: self
                .completed
                .cache_write_tokens
                .saturating_add(self.current.cache_write_tokens),
            reasoning_tokens: self
                .completed
                .reasoning_tokens
                .saturating_add(self.current.reasoning_tokens),
            estimated: self.completed.estimated || self.current.estimated,
        }
    }

    fn apply(&self, status: &mut Status, base: &Status, elapsed: Duration) {
        let total = self.total();
        let estimate = self.characters.div_ceil(4);
        let current = self.current.output_tokens.max(estimate);
        let turn_output = self.completed.output_tokens.saturating_add(current);
        status.input = base.input.saturating_add(total.input_tokens);
        status.turn_output = turn_output;
        status.output = base.output.saturating_add(turn_output);
        status.turn_output_estimated = self.completed.estimated
            || self.current.estimated
            || estimate > self.current.output_tokens;
        status.output_estimated = base.output_estimated || status.turn_output_estimated;
        status.cache_read = base.cache_read.saturating_add(total.cache_read_tokens);
        status.cache_write = base.cache_write.saturating_add(total.cache_write_tokens);
        status.tokens_per_second = Some(turn_output as f64 / elapsed.as_secs_f64().max(0.001));
    }
}

/// Estimate the current request plus streamed content until the next projection.
#[derive(Default)]
struct LiveContext {
    base_tokens: Option<u64>,
    window_tokens: u64,
    added_bytes: u64,
}

impl LiveContext {
    fn reset(&mut self, used_tokens: u64, window_tokens: u64, status: &mut Status) {
        self.base_tokens = Some(used_tokens);
        self.window_tokens = window_tokens.max(1);
        self.added_bytes = 0;
        self.apply(status);
    }

    fn add_bytes(&mut self, bytes: usize, status: &mut Status) {
        self.added_bytes = self.added_bytes.saturating_add(bytes as u64);
        self.apply(status);
    }

    fn apply(&self, status: &mut Status) {
        if let Some(base) = self.base_tokens {
            let used = base.saturating_add(self.added_bytes.div_ceil(3));
            status.context_percent =
                Some((used as f64 / self.window_tokens.max(1) as f64).clamp(0.0, 1.0) * 100.0);
        }
    }
}

fn completion_line(elapsed: Duration, width: usize, mode: ColorMode) -> Option<String> {
    if width == 0 {
        return None;
    }
    let text = format!(
        "  Completed · {}",
        super::render::elapsed_duration(elapsed.as_secs())
    );
    let clipped = super::clip(&text, width);
    let muted = Theme::default().transcript_chrome().muted;
    Some(format!(
        "{}{clipped}{}",
        theme::foreground(muted, mode),
        theme::reset(mode)
    ))
}

#[cfg(test)]
#[path = "../../tests/tui_progress/regression.rs"]
#[allow(clippy::unwrap_used)]
mod regression;

/// A saved conversation to preview and validate after opening the terminal.
pub enum ResumeTarget {
    /// A known session identifier.
    Id(String),
    /// The newest recoverable conversation in the workspace.
    Latest,
}

/// Cached startup metadata; construction must not block on git or network work.
pub struct Options<'a> {
    /// Model display name.
    pub model: &'a str,
    /// Provider display name.
    pub provider: &'a str,
    /// The actual effective provider configuration, including CLI overrides.
    pub model_provider: &'a Provider,
    /// The saved connection when startup used run-only CLI overrides.
    pub provider_without_cli_overrides: Option<&'a Provider>,
    /// Available saved profiles from the resolved configuration.
    pub provider_profiles: &'a [Provider],
    /// Working directory display path.
    pub cwd: &'a str,
    /// Cached branch name, or an unknown marker.
    pub branch: &'a str,
    /// Current effective permission mode label.
    pub permission: &'a str,
    /// Disable the skippable startup animation.
    pub no_intro: bool,
    /// Conversation rows moved per mouse-wheel notch.
    pub mouse_scroll_speed: u32,
    /// Animate mouse wheel scrolling.
    pub scroll_animation: bool,
    /// Open a saved session without synchronously parsing its full journal.
    pub resume: Option<(SessionStore, ResumeTarget)>,
    /// Persistent project session already available at startup (e.g. a new chat).
    pub session: Option<(
        crate::session::store::SessionStore,
        crate::session::store::Session,
    )>,
}

fn update_copy_notice(
    renderer: &mut Renderer<io::Stdout>,
    status: &mut Status,
    deadline: &mut Option<Instant>,
) -> io::Result<bool> {
    if let Some(characters) = renderer.copy_selection_if_due()? {
        status.copied_chars = Some(characters);
        *deadline = Some(Instant::now() + Duration::from_secs(2));
        return Ok(true);
    }
    if deadline.is_some_and(|until| Instant::now() >= until) {
        status.copied_chars = None;
        *deadline = None;
        return Ok(true);
    }
    Ok(false)
}

/// Offer an available release before the first frame is drawn.
///
/// The cached lookup is read once, so an unreachable network never delays
/// startup; a stale cache only triggers a background refresh for the next run.
async fn update_prompt(
    renderer: &mut Renderer<io::Stdout>,
    events: &mut EventStream,
    mode: ColorMode,
) -> io::Result<Option<(super::update_picker::Choice, String)>> {
    let Some(home) = crate::platform::home_dir() else {
        return Ok(None);
    };
    let installed = env!("CARGO_PKG_VERSION");
    let Some(latest) = crate::update_check::banner(&home, installed) else {
        return Ok(None);
    };
    let mut choice = super::update_picker::Choice::UpdateNow;
    loop {
        let (width, height) = renderer.size();
        renderer
            .paint_styled(&super::update_picker::frame(
                choice,
                installed,
                &latest,
                width.saturating_sub(1),
                super::picker::height(height),
                mode,
            ))
            .map_err(io::Error::other)?;
        match events.next().await {
            Some(Ok(Event::Key(key))) => {
                let event = Event::Key(key);
                if let Some(decision) = super::update_picker::answer(&event, &mut choice) {
                    return Ok(Some((decision, latest)));
                }
            }
            Some(Ok(Event::Resize(width, height))) => renderer.resize(width.into(), height.into()),
            Some(Ok(_)) => {}
            Some(Err(error)) => return Err(error),
            None => return Ok(None),
        }
    }
}

type Persistence = Option<(
    crate::session::store::SessionStore,
    crate::session::store::Session,
)>;

// One modal operation owns the renderer and does not outlive the session.
#[allow(clippy::too_many_arguments)]
async fn ensure_history_destination(
    persistence: &Persistence,
    profile: &Provider,
    approved: Option<&(String, String)>,
    committed: usize,
    renderer: &mut Renderer<io::Stdout>,
    events: &mut EventStream,
    messages: &mut [Message],
    agent: &mut Agent,
    status: &mut Status,
) -> io::Result<bool> {
    use crate::session::store::ProviderScope;
    let Some((store, session)) = persistence else {
        return Ok(true);
    };
    let destination = profile.history_destination().map_err(io::Error::other)?;
    let id = session.id.clone();
    let previous = tokio::task::spawn_blocking({
        let store = store.clone();
        let id = id.clone();
        move || {
            store.verify_message_count(&id, committed)?;
            store.load_provider_scope(&id)
        }
    })
    .await
    .map_err(io::Error::other)?;
    let previous = match previous {
        Ok(previous) => previous,
        Err(error) => {
            status.toast = Some(format!(
                "Couldn't verify chat sharing authorization: {error}"
            ));
            return Ok(false);
        }
    };
    if ProviderScope::needs_confirmation(previous.as_ref(), &destination, messages.len())
        && !approved.is_some_and(|(approved_id, approved_destination)| {
            approved_id == &id && approved_destination == &destination
        })
    {
        let url = crate::provider::transport::parse_base_url(&profile.base_url)
            .map_err(io::Error::other)?;
        let target = format!("{} · {}", profile.name, url.as_str());
        if !super::provider_picker::confirm_resume_history(renderer, events, &target).await? {
            status.toast =
                Some("Nothing was sent. Use the original provider or start a new chat.".into());
            return Ok(false);
        }
    }
    let scope = ProviderScope::approve(previous.as_ref(), destination, messages.len());
    if previous.as_ref() != Some(&scope) {
        let saved = tokio::task::spawn_blocking({
            let store = store.clone();
            let scope = scope.clone();
            move || store.save_provider_scope(&id, &scope)
        })
        .await
        .map_err(io::Error::other)?;
        if let Err(error) = saved {
            status.toast = Some(format!("Couldn't save chat sharing authorization: {error}"));
            return Ok(false);
        }
    }
    if scope.filter_history(messages) {
        agent.compaction.clear();
    }
    Ok(true)
}

struct OpenedChat {
    session: Session,
    compaction: crate::agent::context::Compaction,
    context_percent: Option<f64>,
    skipped: usize,
}

struct OpeningChat {
    store: SessionStore,
    ids: Vec<String>,
    preview: Vec<Message>,
    allow_fallback: bool,
    skipped: usize,
    cancel: Arc<AtomicBool>,
    load: Option<tokio::task::JoinHandle<io::Result<OpenedChat>>>,
    queued: VecDeque<(String, Option<Content>)>,
}

impl OpeningChat {
    async fn preview(store: SessionStore, target: ResumeTarget) -> io::Result<Self> {
        tokio::task::spawn_blocking(move || {
            let (ids, allow_fallback, skipped) = match target {
                ResumeTarget::Id(id) => (vec![id], false, 0),
                ResumeTarget::Latest => {
                    let listing = store.preview_listing()?;
                    (
                        listing
                            .sessions
                            .into_iter()
                            .map(|session| session.id)
                            .collect(),
                        true,
                        listing.skipped_invalid,
                    )
                }
            };
            let id = ids.first().ok_or_else(|| {
                io::Error::other(if skipped == 0 {
                    "No saved chat to continue."
                } else {
                    "No recoverable chats. Invalid logs were left unchanged."
                })
            })?;
            let preview = store
                .preview_recent(id, REPLAY_PAGE_MESSAGES)
                .unwrap_or_default();
            Ok(Self {
                store,
                ids,
                preview,
                allow_fallback,
                skipped,
                cancel: Arc::default(),
                load: None,
                queued: VecDeque::new(),
            })
        })
        .await
        .map_err(io::Error::other)?
    }

    fn start_after_first_paint(&mut self, agent: &Agent) {
        if self.load.is_some() {
            return;
        }
        let store = self.store.clone();
        let ids = self.ids.clone();
        let cancel = Arc::clone(&self.cancel);
        let allow_fallback = self.allow_fallback;
        let mut skipped = self.skipped;
        let system = crate::provider::canonical::render_system_prompt(&agent.system, &agent.model)
            .into_owned();
        let mut compaction = crate::agent::context::Compaction::new(
            agent.compaction.window,
            agent.compaction.threshold,
        );
        compaction.set_automatic(agent.compaction.automatic);
        self.load = Some(tokio::task::spawn_blocking(move || {
            for id in ids {
                let session = match store.resume_cancelable(&id, &cancel) {
                    Ok(session) if !allow_fallback || !session.messages.is_empty() => session,
                    Ok(_) => continue,
                    Err(error) if allow_fallback && error.kind() == io::ErrorKind::InvalidData => {
                        skipped += 1;
                        continue;
                    }
                    Err(error) => return Err(error),
                };
                if cancel.load(Ordering::Relaxed) {
                    return Err(io::Error::new(
                        io::ErrorKind::Interrupted,
                        "chat opening was superseded",
                    ));
                }
                if let Ok(Some(data)) = store.load_compaction(&session.id) {
                    compaction.restore(&data, &session.messages);
                }
                let context_percent = super::statusbar::ContextEstimate::calculate(
                    &compaction,
                    &system,
                    &session.messages,
                )
                .ok()
                .map(|estimate| estimate.ratio() * 100.0);
                return Ok(OpenedChat {
                    session,
                    compaction,
                    context_percent,
                    skipped,
                });
            }
            Err(io::Error::other(
                "No recoverable chats. Files were left unchanged.",
            ))
        }));
    }

    fn ready(&self) -> bool {
        self.load
            .as_ref()
            .is_some_and(tokio::task::JoinHandle::is_finished)
    }
}

impl Drop for OpeningChat {
    fn drop(&mut self) {
        self.cancel.store(true, Ordering::Relaxed);
    }
}

fn show_opening_chat(
    renderer: &mut Renderer<io::Stdout>,
    header: &Header<'_>,
    status: &mut Status,
    opening: &OpeningChat,
    mode: ColorMode,
) -> io::Result<()> {
    renderer.clear_terminal()?;
    status.context_percent = None;
    status.toast =
        Some("Opening saved chat. Your input will wait until the history is verified.".into());
    draw_header(renderer, header, status, mode)?;
    renderer.start_replay();
    renderer.finalize_styled(&replay_rows(
        &opening.preview,
        renderer.size().0,
        &Theme::default(),
        mode,
    ))
}

async fn new_session(persistence: &Persistence, branch: &str) -> io::Result<Persistence> {
    let Some((store, _)) = persistence else {
        return Ok(None);
    };
    let writer = store.clone();
    let branch = branch.to_owned();
    let session = tokio::task::spawn_blocking(move || writer.create_auto(Some(branch)))
        .await
        .map_err(io::Error::other)??;
    Ok(Some((store.clone(), session)))
}

fn reset_chat(
    agent: &mut Agent,
    status: &mut Status,
    persistence: &Persistence,
    messages: &mut Vec<Message>,
    queue: &InputQueue,
) {
    agent.tools.clear_shell_approvals();
    agent
        .tools
        .set_background_owner(persistence.as_ref().map(|(_, session)| session.id.as_str()));
    agent.compaction.clear();
    messages.clear();
    queue.clear();
    *status = Status {
        model: agent.model.clone(),
        provider: status.provider.clone(),
        effort: agent.client.effort().map(str::to_owned),
        permission: status.permission.clone(),
        branch: status.branch.clone(),
        dirty: status.dirty,
        ..Status::default()
    };
    super::statusbar::update_context(status, agent, messages);
}

async fn persist_tail(
    persistence: &Persistence,
    messages: &[Message],
    persisted: &mut usize,
) -> io::Result<()> {
    let Some((store, session)) = persistence else {
        return Ok(());
    };
    if *persisted == messages.len() {
        return Ok(());
    }
    let pending = messages
        .get(*persisted..)
        .ok_or_else(|| io::Error::other("session history moved behind its journal"))?
        .to_vec();
    let store = store.clone();
    let id = session.id.clone();
    let expected = *persisted;
    tokio::task::spawn_blocking(move || store.append_checked(&id, expected, &pending))
        .await
        .map_err(io::Error::other)??;
    *persisted = messages.len();
    Ok(())
}

async fn claim_active_writer(
    persistence: &Persistence,
    active: &mut Option<(String, crate::session::store::SessionWriter)>,
) -> io::Result<()> {
    let Some((store, session)) = persistence else {
        return Ok(());
    };
    if active.as_ref().is_some_and(|(id, _)| id == &session.id) {
        return Ok(());
    }
    let id = session.id.clone();
    let writer = store.clone();
    *active = Some(
        tokio::task::spawn_blocking(move || {
            let lease = writer.claim_writer(&id)?;
            Ok::<_, io::Error>((id, lease))
        })
        .await
        .map_err(io::Error::other)??,
    );
    Ok(())
}

async fn save_compaction_checkpoint(
    agent: &Agent,
    persistence: &Persistence,
    messages: &[Message],
) -> io::Result<()> {
    let Some((store, session)) = persistence else {
        return Ok(());
    };
    let Some(data) = agent
        .compaction
        .snapshot(messages)
        .map_err(io::Error::other)?
    else {
        return Ok(());
    };
    let store = store.clone();
    let id = session.id.clone();
    tokio::task::spawn_blocking(move || store.save_compaction(&id, &data))
        .await
        .map_err(io::Error::other)?
}

fn complete_tool_boundary(messages: &[Message]) -> bool {
    let mut pending = std::collections::HashSet::new();
    for message in messages {
        for block in &message.content {
            match block {
                Content::ToolUse { id, .. } => {
                    pending.insert(id);
                }
                Content::ToolResult { tool_use_id, .. } => {
                    pending.remove(tool_use_id);
                }
                _ => {}
            }
        }
    }
    pending.is_empty()
}

fn reset_response<W: io::Write>(
    renderer: &mut Renderer<W>,
    stream: &mut super::markdown::Markdown,
    started: &mut bool,
    provisional: &mut String,
) {
    renderer.discard_response_rows();
    *stream = super::markdown::Markdown::new();
    *started = false;
    provisional.clear();
}

// Publish the provider-validated reply, or the exact visible partial reply on
// interruption. Neither path mutates rows belonging to earlier messages.
fn publish_response<W: io::Write>(
    renderer: &mut Renderer<W>,
    stream: &mut super::markdown::Markdown,
    started: &mut bool,
    provisional: &mut String,
    accepted: Option<&str>,
    mode: ColorMode,
) -> io::Result<()> {
    if let Some(text) = accepted.filter(|text| *text != provisional.as_str()) {
        reset_response(renderer, stream, started, provisional);
        stream.push(text);
    }
    renderer.commit_response_rows();
    let rows = format_assistant_turn(stream, *started, renderer.size().0, &Theme::default(), mode);
    if !rows.is_empty() {
        renderer.finalize_styled(&rows)?;
    }
    *stream = super::markdown::Markdown::new();
    *started = false;
    provisional.clear();
    Ok(())
}

fn retry_label(deadline: Instant, attempt: u32, max_attempts: u32) -> String {
    let remaining = deadline
        .saturating_duration_since(Instant::now())
        .as_millis()
        .div_ceil(1000);
    if remaining == 0 {
        format!("Reconnecting… · {attempt}/{max_attempts}")
    } else {
        format!("Reconnecting… · {attempt}/{max_attempts} · {remaining}s")
    }
}

#[cfg(test)]
#[test]
fn retry_caption_uses_english_with_and_without_a_countdown() {
    let now = Instant::now();
    assert_eq!(retry_label(now, 2, 4), "Reconnecting… · 2/4");
    let caption = retry_label(now + Duration::from_secs(8), 2, 4);
    assert!(caption.starts_with("Reconnecting… · 2/4 · "));
    assert!(caption.ends_with('s'));
}

enum ParsedTitle {
    Candidate(String),
    Malformed,
    Reject,
}

fn parse_title_events(
    events: Vec<Progress>,
) -> (ParsedTitle, Option<crate::provider::canonical::Usage>) {
    #[derive(serde::Deserialize)]
    struct Answer {
        title: String,
    }
    let mut text = String::new();
    let mut complete = false;
    let mut usage = None;
    let mut rejected = false;
    for event in events {
        match event {
            Progress::TextDelta { text: part } => {
                if text.len().saturating_add(part.len()) > 4096 {
                    rejected = true;
                } else {
                    text.push_str(&part);
                }
            }
            Progress::Usage { usage: observed } => usage = Some(observed),
            Progress::Done { reason } => {
                complete = matches!(reason.as_str(), "end_turn" | "stop" | "completed")
            }
            Progress::ToolCall { .. } => rejected = true,
            _ => {}
        }
    }
    let answer = if rejected || !complete {
        ParsedTitle::Reject
    } else {
        let text = text.trim();
        let data = text
            .strip_prefix("```json")
            .or_else(|| text.strip_prefix("```"))
            .and_then(|s| s.strip_suffix("```"))
            .map(str::trim)
            .unwrap_or(text);
        match serde_json::from_str::<Answer>(data) {
            Ok(answer) => ParsedTitle::Candidate(answer.title.trim().to_owned()),
            Err(_) => ParsedTitle::Malformed,
        }
    };
    (answer, usage)
}

async fn remember_picker_preview(
    persistence: &Persistence,
    active_writer: &Option<(String, crate::session::store::SessionWriter)>,
) {
    if let Some((store, session)) = persistence.as_ref().filter(|(_, session)| {
        active_writer
            .as_ref()
            .is_some_and(|(id, _)| id == &session.id)
    }) {
        let store = store.clone();
        let id = session.id.clone();
        let _ = tokio::task::spawn_blocking(move || store.select_latest_preview(&id)).await;
    }
}

fn opening_user_title_text(messages: &[Message]) -> Option<&str> {
    let first = messages.iter().find(|message| {
        message.role == Role::User
            && message
                .content
                .iter()
                .any(|content| matches!(content, Content::Text { .. } | Content::Image { .. }))
    })?;
    match first.content.as_slice() {
        [Content::Text { text }] => Some(text.as_str()),
        _ => None,
    }
}

fn generate_session_title(
    store: SessionStore,
    id: String,
    mut attempts: tokio::sync::OwnedMutexGuard<u8>,
    client: crate::provider::transport::Client,
    request: crate::provider::canonical::Request,
    ledger: (std::path::PathBuf, String),
) {
    tokio::spawn(async move {
        let mut observed = Vec::new();
        // One independent retry with the same schema; after two unsuccessful
        // attempts, the next operator message can supply context for a third.
        let title = tokio::time::timeout(Duration::from_secs(60), async {
            for _ in 0..(*attempts).min(2) {
                *attempts -= 1;
                let started = Instant::now();
                let events = match client.run(&request, None).await {
                    Ok(events) => events,
                    Err(error)
                        if matches!(
                            error.as_str(),
                            "provider HTTP status 400" | "provider HTTP status 422"
                        ) =>
                    {
                        continue
                    }
                    Err(_) => return None,
                };
                let (answer, usage) = parse_title_events(events);
                if let Some(usage) = usage {
                    let elapsed = started.elapsed().as_millis().min(u128::from(u64::MAX)) as u64;
                    observed.push((usage, elapsed));
                }
                match answer {
                    ParsedTitle::Candidate(title) if client.accept_title_answer(&title) => {
                        return Some(title)
                    }
                    ParsedTitle::Malformed | ParsedTitle::Candidate(_) => continue,
                    ParsedTitle::Reject => return None,
                }
            }
            None
        })
        .await
        .ok()
        .flatten();
        if let Some(title) = title {
            let chat = id.clone();
            if matches!(
                tokio::task::spawn_blocking(move || store.save_model_title(&chat, title)).await,
                Ok(Ok(()))
            ) {
                *attempts = 0;
            }
        }
        drop(attempts);
        if !observed.is_empty() {
            if let Some(home) = crate::platform::home_dir() {
                let ledger_id = id.clone();
                let (project, provider) = ledger;
                let _ = tokio::task::spawn_blocking(move || {
                    crate::usage::record_turn(
                        &home,
                        &ledger_id,
                        &project,
                        &provider,
                        &request.model,
                        &observed,
                    )
                })
                .await;
            }
        }
    });
}

fn remove_queued_prompt(status: &mut Status, prompt: &str) {
    if let Some(index) = status
        .queued_prompts
        .iter()
        .position(|entry| entry == prompt)
    {
        status.queued_prompts.remove(index);
    }
}

#[allow(clippy::too_many_arguments)]
fn paint(
    renderer: &mut Renderer<io::Stdout>,
    editor: &Editor,
    status: &Status,
    stream: &mut super::markdown::Markdown,
    stream_started: &mut bool,
    live: Option<&super::tool_card::Preview>,
    approval: Option<&super::approval_picker::Pending>,
    mode: ColorMode,
) -> io::Result<()> {
    let (width, height) = renderer.size();
    renderer.set_activity_elapsed(status.elapsed_millis);
    let caption_status = status.can_background.then(|| {
        let mut caption = status.clone();
        caption.can_background = false;
        caption
    });
    let mut frame = Frame::input_with_scroll(
        editor,
        caption_status.as_ref().unwrap_or(status),
        width.saturating_sub(1),
        height,
        renderer.scrolled_back(),
    );
    let theme = Theme::default();
    let mut queued_rows: Vec<_> = status
        .queued_prompts
        .iter()
        .flat_map(|prompt| format_user_turn_with_tone(prompt, width, &theme, mode, true))
        .collect();
    // Keep the composer visible even for very long queued prompts.
    let queue_room = height.saturating_sub(frame.lines.len() + 2);
    if queued_rows.len() > queue_room {
        queued_rows.drain(..queued_rows.len() - queue_room);
    }
    let room = height
        .saturating_sub(frame.lines.len() + queued_rows.len())
        .saturating_sub(2)
        .max(1);
    let text_width = width.saturating_sub(3).max(1);
    let finalized = stream.drain_stable(text_width, &Theme::default(), mode, room);
    let finalized = if !finalized.is_empty() {
        let rows = decorate_assistant_rows(finalized, *stream_started, &Theme::default(), mode);
        if !rows.is_empty() {
            *stream_started = true;
        }
        rows
    } else {
        Vec::new()
    };
    // These are finished display rows, not a validated provider response yet.
    renderer.stage_response_rows(&finalized);
    if let Some(approval) = approval {
        return renderer.paint_styled(&approval.frame(
            width.saturating_sub(1),
            height.saturating_sub(1).max(1),
            mode,
        ));
    }
    if status.bypass_confirmation {
        return renderer.paint_styled(&super::bypass_picker::frame(
            status.bypass_selected_yes,
            width.saturating_sub(1),
            super::picker::height(height),
            mode,
        ));
    }
    let mut rendered = assistant_rows(
        stream,
        width.saturating_sub(1),
        &Theme::default(),
        mode,
        *stream_started,
    );
    if rendered.len() > room {
        rendered.drain(..rendered.len() - room);
    }
    let pulse = (!renderer.scrolled_back()
        && !matches!(
            std::env::var("GITCODE_REDUCE_MOTION").as_deref(),
            Ok("1" | "true" | "yes")
        ))
    .then_some(status.elapsed_millis);
    let live_row = live
        .filter(|_| rendered.len() < room)
        .map_or_else(Vec::new, |preview| {
            preview.rows(
                status.can_background,
                (width.saturating_sub(1), room.saturating_sub(rendered.len())),
                &theme,
                mode,
                pulse,
            )
        });
    let count = rendered.len();
    let gap = status.busy
        && (count > 0 || *stream_started || !live_row.is_empty())
        && (count > 0 || !live_row.is_empty() || !renderer.tool_block_has_gap());
    let mut prefix = rendered;
    prefix.extend(live_row);
    if gap {
        prefix.push(String::new());
    }
    prefix.extend(queued_rows);
    let styled_rows = prefix.len();
    frame.lines.splice(0..0, prefix);
    if let Some((row, _)) = &mut frame.cursor {
        *row += styled_rows;
    }
    renderer.paint_flow_with_styled_prefix(&frame, styled_rows)
}

fn draw_header(
    renderer: &mut Renderer<io::Stdout>,
    header: &Header<'_>,
    status: &Status,
    mode: ColorMode,
) -> io::Result<()> {
    let (width, height) = renderer.size();
    let width = width.saturating_sub(1);
    let rows = header.styled_lines_for_size(width, status, height, &Theme::default(), mode);
    renderer.set_heading(&rows)
}

fn replace_idle_mark(
    renderer: &mut Renderer<io::Stdout>,
    header: &Header<'_>,
    status: &Status,
    mode: ColorMode,
    pose: usize,
) {
    let (width, height) = renderer.size();
    let rows = header.startup_lines(
        (width.saturating_sub(1), height),
        status,
        &Theme::default(),
        mode,
        pose,
    );
    renderer.replace_heading_mark(&rows);
}

// Ctrl+B is the tmux prefix and an editor movement binding. Ctrl+G
// works in a managed pane and is otherwise left alone by the composer.
fn background_shortcut(event: &Event) -> bool {
    use crossterm::event::{KeyCode, KeyEventKind, KeyModifiers};
    matches!(event, Event::Key(key) if key.kind == KeyEventKind::Press
        && key.code == KeyCode::Char('g') && key.modifiers == KeyModifiers::CONTROL)
}

#[cfg(test)]
#[test]
fn detach_shortcut_only_accepts_a_fresh_ctrl_g() {
    use crossterm::event::{KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
    let event = |code, modifiers, kind| {
        Event::Key(KeyEvent::new_with_kind(
            KeyCode::Char(code),
            modifiers,
            kind,
        ))
    };
    assert!(background_shortcut(&event(
        'g',
        KeyModifiers::CONTROL,
        KeyEventKind::Press
    )));
    assert!(!background_shortcut(&event(
        'g',
        KeyModifiers::CONTROL,
        KeyEventKind::Repeat
    )));
    assert!(!background_shortcut(&event(
        'g',
        KeyModifiers::NONE,
        KeyEventKind::Press
    )));
    assert!(!background_shortcut(&event(
        'b',
        KeyModifiers::CONTROL,
        KeyEventKind::Press
    )));
}

fn action(
    event: Event,
    editor: &mut Editor,
    renderer: &mut Renderer<io::Stdout>,
    prompt_history: &mpsc::UnboundedSender<String>,
) -> Action {
    if let Event::Mouse(mouse) = event {
        renderer.mouse(mouse);
        return Action::Refresh;
    }
    if let Event::Resize(w, h) = event {
        renderer.resize(w.into(), h.into());
    }
    if let Event::FocusGained = event {
        let (w, h) = renderer.size();
        renderer.resize(w, h);
        return Action::Refresh;
    }
    if matches!(event, Event::Key(key) if key.kind == crossterm::event::KeyEventKind::Press) {
        renderer.clear_selection();
    }
    if matches!(event, Event::Key(key) if key.code == crossterm::event::KeyCode::Char('l')
        && key.modifiers.contains(crossterm::event::KeyModifiers::CONTROL))
    {
        renderer.invalidate();
    }
    let result = editor.handle(event);
    if let Action::Submit(text) = &result {
        if super::input::is_inline_login(text) || super::input::is_private_memory_input(text) {
            return result;
        }
        let _ = prompt_history.send(text.clone());
    }
    result
}

fn finalize_service_notice(renderer: &mut Renderer<io::Stdout>, notice: &str) -> io::Result<()> {
    let line = super::clip(&format!(" ! {notice}"), renderer.size().0.saturating_sub(1));
    let row = super::render::style_composer_row(&line, &Theme::default(), renderer.color_mode(), 0);
    renderer.finalize_styled(&[row])
}

fn finalize_memory_notice(renderer: &mut Renderer<io::Stdout>, receipt: &str) -> io::Result<()> {
    let mode = renderer.color_mode();
    let ink = crate::theme::foreground(Theme::default().tool_chrome().muted, mode);
    let row = super::clip(receipt, renderer.size().0.saturating_sub(1));
    renderer.finalize_styled(&[format!("{ink}{row}{}", crate::theme::reset(mode))])
}

fn format_user_turn(prompt: &str, width: usize, theme: &Theme, mode: ColorMode) -> Vec<String> {
    format_user_turn_with_tone(prompt, width, theme, mode, false)
}

fn format_user_turn_with_tone(
    prompt: &str,
    width: usize,
    theme: &Theme,
    mode: ColorMode,
    queued: bool,
) -> Vec<String> {
    let width = width.saturating_sub(1);
    if width == 0 {
        return Vec::new();
    }
    let glyphs = widgets::Glyphs::detect();
    let chrome = theme.transcript_chrome();
    let prefix_width = if width > 4 { 4 } else { 0 };
    let body_rgb = if queued { chrome.muted } else { chrome.text };
    let mut rows = Vec::new();
    for (idx, line) in super::markdown::wrap_words(prompt, width - prefix_width)
        .into_iter()
        .enumerate()
    {
        let marker = if prefix_width == 0 {
            ""
        } else if idx > 0 {
            "    "
        } else if queued {
            if glyphs.ascii {
                "  . "
            } else {
                "  · "
            }
        } else if glyphs.ascii {
            "  > "
        } else {
            "  › "
        };
        let marker_rgb = if queued {
            chrome.structure
        } else {
            chrome.accent
        };
        rows.push(format!(
            "{}{marker}{}{}{}",
            theme::foreground(marker_rgb, mode),
            theme::foreground(body_rgb, mode),
            line.trim_end(),
            theme::reset(mode),
        ));
    }
    rows.push(String::new());
    rows
}

#[cfg(test)]
#[test]
fn user_turn_wraps_long_and_multiline_messages() {
    let rows = format_user_turn(
        "abcdefghijklmnop\nвторая строка",
        12,
        &Theme::default(),
        ColorMode::None,
    );
    assert_eq!(
        rows.iter().map(|row| row.trim_end()).collect::<Vec<_>>(),
        [
            "  › abcdefg",
            "    hijklmn",
            "    op",
            "    вторая ",
            "    строка",
            ""
        ]
        .iter()
        .map(|row| row.trim_end())
        .collect::<Vec<_>>()
    );
}

#[cfg(test)]
#[test]
fn upper_user_and_staged_text_keep_terminal_background() {
    let choice = crate::theme::ThemeChoice::default();
    let theme = Theme::from_choice(choice);
    let chrome = theme.transcript_chrome();
    for queued in [false, true] {
        let rows = format_user_turn_with_tone("Draft", 78, &theme, ColorMode::TrueColor, queued);
        let row = &rows[0];
        let plain = widgets::unstyled(row);
        assert!(plain.starts_with("  "));
        assert!(plain.ends_with(" Draft"));
        assert_eq!(plain.chars().count(), 9);
        assert!(!row.contains("\x1b[48;"));
        let rgb = if queued {
            chrome.structure
        } else {
            chrome.accent
        };
        assert!(row.starts_with(&crate::theme::foreground(rgb, ColorMode::TrueColor)));
    }
}

#[cfg(test)]
#[test]
fn assistant_uses_terminal_width_beyond_one_hundred_columns() {
    let mut stream = super::markdown::Markdown::new();
    stream.push(&"я".repeat(120));
    let rows = format_assistant_turn(&mut stream, false, 150, &Theme::default(), ColorMode::None);
    assert_eq!(rows[0].chars().filter(|c| *c == 'я').count(), 120);
    assert_eq!(rows.len(), 2);
}

fn format_assistant_turn(
    stream: &mut super::markdown::Markdown,
    started: bool,
    width: usize,
    theme: &Theme,
    mode: ColorMode,
) -> Vec<String> {
    stream.finish();
    let mut rows = assistant_rows(stream, width.saturating_sub(1), theme, mode, started);
    // A message that carried only blank lines is a separator the model already
    // emits around tool calls; committing it again stretches the transcript.
    if rows.iter().all(|row| row.trim().is_empty()) {
        return Vec::new();
    }
    rows.push(String::new());
    rows
}

fn assistant_rows(
    markdown: &super::markdown::Markdown,
    width: usize,
    theme: &Theme,
    mode: ColorMode,
    started: bool,
) -> Vec<String> {
    if width == 0 {
        return Vec::new();
    }
    let rows = markdown.render(width.saturating_sub(2).max(1), theme, mode);
    decorate_assistant_rows(rows, started, theme, mode)
}

fn decorate_assistant_rows(
    rows: Vec<String>,
    started: bool,
    theme: &Theme,
    mode: ColorMode,
) -> Vec<String> {
    let glyphs = widgets::Glyphs::detect();
    let mark = if glyphs.ascii { "*" } else { "✿" };
    rows.into_iter()
        .skip_while(|row| !started && widgets::unstyled(row).trim().is_empty())
        .enumerate()
        .map(|(index, row)| {
            if index == 0 && !started {
                if mode == ColorMode::None {
                    format!("{mark} {row}")
                } else {
                    format!(
                        "{}{mark}{} {row}",
                        theme::foreground(theme.transcript_chrome().accent, mode),
                        theme::reset(mode),
                    )
                }
            } else if row.is_empty() {
                row
            } else {
                format!("  {row}")
            }
        })
        .collect()
}

fn start_turn_status(status: &mut Status) {
    status.busy = true;
    status.can_background = false;
    status.compacting = false;
    status.subagents.clear();
    status.elapsed_secs = 0;
    status.elapsed_millis = 0;
    status.begin_activity(TurnActivity::Thinking);
    status.turn_output = 0;
    status.turn_output_estimated = false;
    status.tokens_per_second = None;
    status.retry_notice = None;
}

fn finish_turn_status(status: &mut Status, succeeded: bool) {
    status.busy = false;
    status.can_background = false;
    status.compacting = false;
    status.retry_notice = None;
    if succeeded {
        status.subagents.clear();
    }
}

fn interruption_rows(theme: &Theme, mode: ColorMode) -> Vec<String> {
    let marker = if widgets::Glyphs::detect().ascii {
        "*"
    } else {
        "●"
    };
    let chrome = theme.transcript_chrome();
    vec![
        format!(
            "{}{marker}{} Interrupted. Completed actions were not undone.{}",
            theme::foreground(chrome.accent, mode),
            theme::foreground(chrome.muted, mode),
            theme::reset(mode),
        ),
        String::new(),
    ]
}

fn receipt_rows(receipt: &Receipt, width: usize, theme: &Theme, mode: ColorMode) -> Vec<String> {
    super::tool_card::compact_receipt(receipt, width.saturating_sub(1), theme, mode)
}

fn show_tool_receipt(
    renderer: &mut Renderer<io::Stdout>,
    receipt: &Receipt,
    mode: ColorMode,
) -> io::Result<()> {
    let rows = receipt_rows(receipt, renderer.size().0, &Theme::default(), mode);
    if rows.is_empty() {
        return Ok(());
    }
    renderer.finalize_tool_group(&rows)
}

#[derive(Default)]
struct LocalShellResults(VecDeque<BackgroundCompletion>);

impl LocalShellResults {
    fn publish(
        &mut self,
        renderer: &mut Renderer<io::Stdout>,
        new: Vec<BackgroundCompletion>,
        mode: ColorMode,
    ) -> io::Result<bool> {
        if new.is_empty() {
            return Ok(false);
        }
        let chroma = Theme::default();
        let rows: Vec<_> = new
            .iter()
            .map(|job| {
                let outcome = if job.timed_out {
                    "timed out".into()
                } else if let Some(code) = job.exit_code {
                    format!("finished (exit {code})")
                } else {
                    "failed".into()
                };
                let label = super::plain(&format!("  · {}: {outcome}", job.label));
                let color = if job.is_error {
                    chroma.error
                } else {
                    chroma.transcript_chrome().muted
                };
                format!(
                    "{}{}{}",
                    theme::foreground(color, mode),
                    widgets::ellipsis(
                        &label,
                        renderer.size().0.saturating_sub(1),
                        widgets::Glyphs::detect().ascii
                    ),
                    theme::reset(mode)
                )
            })
            .collect();
        renderer.finalize_tool_group(&rows)?;
        self.0.extend(new);
        let excess = self.0.len().saturating_sub(64);
        self.0.drain(..excess);
        Ok(true)
    }

    fn add_to(&self, view: &mut Transcript, persistence: &Persistence) {
        let owner = persistence.as_ref().map(|(_, session)| session.id.as_str());
        view.set_local_results(self.0.iter().filter(|job| job.owner.as_deref() == owner));
    }
}

fn show_settled_tools(
    renderer: &mut Renderer<io::Stdout>,
    receipt: &Receipt,
    aside: Option<&str>,
    mode: ColorMode,
) -> io::Result<()> {
    show_tool_receipt(renderer, receipt, mode)?;
    if let Some(text) = aside {
        let mut markdown = super::markdown::Markdown::new();
        markdown.push(text);
        renderer.finalize_styled(&format_assistant_turn(
            &mut markdown,
            false,
            renderer.size().0,
            &Theme::default(),
            mode,
        ))?;
    }
    Ok(())
}

// Continuations are provider inputs synthesized by the runner, not chat
// messages the operator typed. Hide them from both compact and expanded views.
fn transcript_source(messages: &[Message]) -> std::borrow::Cow<'_, [Message]> {
    fn is_continue(message: &Message) -> bool {
        message.role == Role::User
            && matches!(message.content.as_slice(), [Content::Text { text }]
                if text == crate::agent::CONTINUE_PROMPT)
    }
    if messages.iter().any(is_continue) {
        std::borrow::Cow::Owned(
            messages
                .iter()
                .filter(|message| !is_continue(message))
                .cloned()
                .collect(),
        )
    } else {
        std::borrow::Cow::Borrowed(messages)
    }
}

fn replay_rows(messages: &[Message], width: usize, theme: &Theme, mode: ColorMode) -> Vec<String> {
    let mut rows = Vec::new();
    let mut tool_block = false;
    for item in tool_timeline::items(&transcript_source(messages)) {
        match item {
            tool_timeline::Item::Text {
                role: Role::User,
                text,
            } => {
                tool_block = false;
                for row in format_user_turn(&text, width, theme, mode) {
                    if !row.is_empty() || !rows.last().is_some_and(String::is_empty) {
                        rows.push(row);
                    }
                }
            }
            tool_timeline::Item::Text {
                role: Role::Assistant,
                text,
            } => {
                tool_block = false;
                let mut markdown = super::markdown::Markdown::new();
                markdown.push(&text);
                rows.extend(format_assistant_turn(
                    &mut markdown,
                    false,
                    width,
                    theme,
                    mode,
                ));
            }
            tool_timeline::Item::Text { .. } => {}
            tool_timeline::Item::Tools(receipt) => {
                let group_rows = receipt_rows(&receipt, width, theme, mode);
                super::tool_card::append_compact_group(&mut rows, &group_rows, tool_block);
                tool_block = true;
            }
        }
    }
    rows
}

// Render a small suffix immediately. The full canonical history still stays in
// `messages` for requests, rewind and export; only presentation is paged.
const REPLAY_PAGE_MESSAGES: usize = 96;

fn replay_page_start(messages: &[Message], end: usize) -> usize {
    let mut start = end.saturating_sub(REPLAY_PAGE_MESSAGES);
    // Never start right at the result of a normal tool batch, or in a run of
    // separate imported tool-result rows: include the assistant call instead.
    while start > 0
        && messages.get(start).is_some_and(|message| {
            message
                .content
                .iter()
                .any(|block| matches!(block, Content::ToolResult { .. }))
        })
    {
        start -= 1;
    }
    start
}

fn render_recent_history<W: io::Write>(
    renderer: &mut Renderer<W>,
    messages: &[Message],
    mode: ColorMode,
) -> io::Result<usize> {
    let start = replay_page_start(messages, messages.len());
    renderer.start_replay();
    renderer.finalize_styled(&replay_rows(
        &messages[start..],
        renderer.size().0,
        &Theme::default(),
        mode,
    ))?;
    Ok(start)
}

fn backfill_history<W: io::Write>(
    renderer: &mut Renderer<W>,
    messages: &[Message],
    start: &mut usize,
    mode: ColorMode,
) {
    if *start == 0 || !renderer.near_replay_start() {
        return;
    }
    let older = replay_page_start(messages, *start);
    renderer.prepend_replay(replay_rows(
        &messages[older..*start],
        renderer.size().0,
        &Theme::default(),
        mode,
    ));
    *start = older;
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod replay_tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn large_history_replays_recent_messages_without_dropping_older_context() {
        let messages: Vec<_> = (0..16_000)
            .map(|index| {
                Message::text(
                    if index % 2 == 0 {
                        Role::User
                    } else {
                        Role::Assistant
                    },
                    format!("fixture-message-{index:05}"),
                )
            })
            .collect();
        let mut renderer = Renderer::new(Vec::new(), 100, 25, ColorMode::None, false);
        let start = render_recent_history(&mut renderer, &messages, ColorMode::None).unwrap();
        assert_eq!(start, 16_000 - REPLAY_PAGE_MESSAGES);
        let output = String::from_utf8(renderer.into_inner()).unwrap();
        assert!(!output.contains("fixture-message-00000"));
        assert!(output.contains("fixture-message-15999"));
        assert_eq!(messages.len(), 16_000);
    }

    #[test]
    fn a_replay_page_boundary_includes_the_tool_call_before_its_results() {
        let mut messages: Vec<_> = (0..100)
            .map(|_| Message::text(Role::User, "filler"))
            .collect();
        messages[3] = Message {
            role: Role::Assistant,
            content: vec![call("paired", "Read", json!({"path":"README.md"}))],
        };
        messages[4] = Message {
            role: Role::User,
            content: vec![result("paired", "read", false)],
        };
        assert_eq!(replay_page_start(&messages, messages.len()), 3);
    }

    #[test]
    #[ignore = "manual deterministic replay benchmark"]
    fn benchmark_first_frame_for_16k_text_messages() {
        let messages: Vec<_> = (0..16_000).map(|index| {
            Message::text(if index % 2 == 0 { Role::User } else { Role::Assistant }, format!("Message {index}: Here is a regular-sized turn with **Markdown** and `a literal`.\n\n- item one\n- item two"))
        }).collect();
        let theme = Theme::default();
        // Both timings use the same render path/compiler; allocation cost of
        // preparing the synthetic journal is excluded from both measurements.
        let render = |start| {
            let clock = std::time::Instant::now();
            let rows = replay_rows(&messages[start..], 100, &theme, ColorMode::None);
            let elapsed = clock.elapsed();
            (rows.len(), elapsed)
        };
        let full = render(0);
        let recent = render(replay_page_start(&messages, messages.len()));
        eprintln!(
            "16,000 messages, full replay {} rows {:?}, first page {} rows {:?}",
            full.0, full.1, recent.0, recent.1
        );
        assert!(recent.0 < full.0);
    }

    fn call(id: &str, name: &str, input: serde_json::Value) -> Content {
        Content::ToolUse {
            id: id.into(),
            name: name.into(),
            input,
        }
    }

    fn result(id: &str, output: &str, is_error: bool) -> Content {
        Content::ToolResult {
            tool_use_id: id.into(),
            content: output.into(),
            is_error,
        }
    }

    #[test]
    fn replay_matches_live_tool_cards_without_protocol_metadata() {
        let theme = Theme::default();
        for mode in [ColorMode::None, ColorMode::TrueColor] {
            let input = json!({"command": "printf hello", "private_argument": "not displayed"});
            let messages = vec![
                Message {
                    role: Role::Assistant,
                    content: vec![
                        Content::Thinking {
                            thinking: "hidden reasoning".into(),
                            signature: Some("opaque signature".into()),
                            encrypted_content: Some("opaque state".into()),
                        },
                        call("private-call-id", "Bash", input.clone()),
                    ],
                },
                Message {
                    role: Role::User,
                    content: vec![result("private-call-id", "hello\n[exit code: 0]", false)],
                },
            ];
            let mut flow = Flow::default();
            flow.started("private-call-id".into(), "Bash".into(), input);
            assert!(!flow.finished(
                "private-call-id",
                "Bash",
                "hello\n[exit code: 0]".into(),
                false,
                0
            ));
            let mut expected = Vec::new();
            let compact = receipt_rows(&flow.take_receipt(), 80, &theme, mode);
            super::super::tool_card::append_compact_group(&mut expected, &compact, false);
            let rows = replay_rows(&messages, 80, &theme, mode);
            assert_eq!(rows, expected);
            let text = rows.join("\n");
            assert!(text.contains("Ran 1 command"));
            for hidden in [
                "hidden reasoning",
                "printf hello",
                "opaque",
                "private",
                "tool_use",
                "tool_result",
                "[exit code:",
            ] {
                assert!(!text.contains(hidden), "unexpected {hidden}: {text}");
            }
        }
    }

    #[test]
    fn replay_groups_are_indented_between_prose_without_raw_arguments() {
        let messages = vec![
            Message::text(Role::Assistant, "intro paragraph"),
            Message {
                role: Role::Assistant,
                content: vec![
                    call("ls", "LS", json!({"path": "/sensitive/path"})),
                    call("bash", "Bash", json!({"command": "private command text"})),
                ],
            },
            Message {
                role: Role::User,
                content: vec![
                    result("ls", "private directory output", false),
                    result("bash", "private command text\n[exit code: 7]", false),
                ],
            },
            Message::text(Role::Assistant, "end paragraph"),
        ];
        let rows = replay_rows(&messages, 80, &Theme::default(), ColorMode::None);
        assert!(rows[0].contains("intro paragraph"));
        assert_eq!(rows[1], "");
        let mark = if widgets::Glyphs::detect().ascii {
            "."
        } else {
            "·"
        };
        let separator = if widgets::Glyphs::detect().ascii {
            " / "
        } else {
            " · "
        };
        assert_eq!(
            rows[2],
            format!("  {mark} Listed directory{separator}1 failed")
        );
        assert_eq!(rows[3], "");
        assert!(rows[4].contains("end paragraph"));
        let screen = rows.join("\n");
        assert!(!screen.contains("private"));
        assert!(!screen.contains("/sensitive/path"));
        assert!(!screen.contains(['▸', '▾']));
    }

    #[test]
    fn background_completion_is_a_tool_event_not_a_raw_prompt() {
        let note = "[Background task demo-1 finished: exit 7]\n$ synthetic-long-command\noutput";
        let messages = vec![Message::text(Role::User, note)];
        let rows = replay_rows(&messages, 80, &Theme::default(), ColorMode::None).join("\n");
        assert!(rows.contains("1 failed"));
        assert!(!rows.contains("Exit code 7"));
        assert!(!rows.contains("synthetic-long-command"));
        let mut history = tool_timeline::items(&messages);
        let Some(tool_timeline::Item::Tools(group)) = history.pop() else {
            panic!("expected a background completion");
        };
        assert!(group
            .steps()
            .next()
            .unwrap()
            .output
            .contains("synthetic-long-command\noutput"));
        assert!(group
            .steps()
            .next()
            .unwrap()
            .output
            .contains("[exit code: 7]"));
    }

    #[test]
    fn replay_pairs_parallel_searches_with_their_results() {
        let messages = vec![
            Message {
                role: Role::Assistant,
                content: vec![
                    call("a", "Grep", json!({"pattern":"first"})),
                    call("b", "Grep", json!({"pattern":"second"})),
                ],
            },
            Message {
                role: Role::User,
                content: vec![
                    result("a", "first result", false),
                    result("b", "second result", false),
                ],
            },
        ];
        let rows = replay_rows(&messages, 80, &Theme::default(), ColorMode::None).join("\n");
        assert!(rows.contains("2 searches"), "{rows}");
        assert!(!rows.contains("second result"), "{rows}");
        let mut items = tool_timeline::items(&messages);
        let Some(tool_timeline::Item::Tools(group)) = items.pop() else {
            panic!("expected one grouped tool item");
        };
        assert!(items.is_empty());
        let steps: Vec<_> = group.steps().collect();
        assert_eq!(steps[0].invocation(), "Grep(first)");
        assert_eq!(steps[0].output, "first result");
        assert_eq!(steps[1].invocation(), "Grep(second)");
        assert_eq!(steps[1].output, "second result");
    }

    #[test]
    fn replay_normalizes_codex_command_calls_for_display_only() {
        for (name, input, command) in [
            (
                "exec_command",
                json!({"cmd": "printf hello"}),
                "printf hello",
            ),
            (
                "functions.exec_command",
                json!({"cmd": "printf hello"}),
                "printf hello",
            ),
            (
                "shell_command",
                json!({"command": "printf hello"}),
                "printf hello",
            ),
            (
                "shell",
                json!({"command": ["bash", "-lc", "pwd"]}),
                "bash -lc pwd",
            ),
            (
                "local_shell_call",
                json!({"action": {"command": ["bash", "-lc", "pwd"]}}),
                "bash -lc pwd",
            ),
            (
                "local_shell",
                json!({"command": ["bash", "-lc", "pwd"]}),
                "bash -lc pwd",
            ),
            (
                "shell_command",
                json!({"command": ["printf", "hello"]}),
                "printf hello",
            ),
        ] {
            let messages = vec![
                Message {
                    role: Role::Assistant,
                    content: vec![call("codex-call", name, input.clone())],
                },
                Message {
                    role: Role::User,
                    content: vec![result("codex-call", "hello\n[exit code: 0]", false)],
                },
            ];
            let original = serde_json::to_value(&messages).unwrap();
            for mode in [ColorMode::None, ColorMode::TrueColor] {
                let theme = Theme::default();
                let rows = replay_rows(&messages, 80, &theme, mode);
                assert!(rows.join("\n").contains("Ran 1 command"));
                assert!(!rows.join("\n").contains(command));
                let items = tool_timeline::items(&messages);
                let Some(tool_timeline::Item::Tools(group)) = items.first() else {
                    panic!("expected display group");
                };
                assert_eq!(
                    group.steps().next().unwrap().invocation(),
                    format!("Bash({command})")
                );
                assert_eq!(serde_json::to_value(&messages).unwrap(), original);
            }
        }
    }

    #[test]
    fn replay_resolves_multiple_calls_by_id_in_result_order() {
        let messages = vec![
            Message::text(Role::System, "system instruction"),
            Message::text(Role::User, "user prompt"),
            Message {
                role: Role::Assistant,
                content: vec![
                    Content::Text {
                        text: "before tools".into(),
                    },
                    call("read", "Read", json!({"path": "file.rs"})),
                    call("bash", "Bash", json!({"command": "false"})),
                ],
            },
            Message {
                role: Role::User,
                content: vec![
                    result("bash", "denied", true),
                    result("read", "one\ntwo\nthree\nfour", false),
                ],
            },
            Message::text(Role::Assistant, "after tools"),
        ];
        let text = replay_rows(&messages, 80, &Theme::default(), ColorMode::None).join("\n");
        let positions: Vec<_> = [
            "user prompt",
            "Read 1 file",
            "1 failed",
            "before tools",
            "after tools",
        ]
        .iter()
        .map(|part| text.find(part).unwrap())
        .collect();
        assert!(positions.windows(2).all(|pair| pair[0] < pair[1]));
        assert!(!text.contains("system instruction"));
    }

    #[test]
    fn silent_rounds_accumulate_before_their_first_meaningful_aside() {
        let messages = vec![
            Message {
                role: Role::Assistant,
                content: vec![call("read", "Read", json!({"path":"fixture"}))],
            },
            Message {
                role: Role::User,
                content: vec![result("read", "read result", false)],
            },
            Message {
                role: Role::Assistant,
                content: vec![
                    Content::Text {
                        text: "The accepted note.".into(),
                    },
                    call("front", "Bash", json!({"command":"printf ready"})),
                    call("back", "Bash", json!({"command":"printf background"})),
                    call("bad", "Read", json!({"path":"deliberately-missing"})),
                ],
            },
            Message {
                role: Role::User,
                content: vec![
                    result("front", "ready", false),
                    result(
                        "back",
                        "Background task example moved to background (running).",
                        false,
                    ),
                    result("bad", "detail: not found", true),
                ],
            },
            Message::text(Role::Assistant, "The main answer."),
        ];
        let rows = replay_rows(&messages, 96, &Theme::default(), ColorMode::None);
        let receipt = rows
            .iter()
            .filter(|row| row.contains("Read 1 file"))
            .collect::<Vec<_>>();
        assert_eq!(receipt.len(), 1);
        for label in ["Ran 1 command", "1 in background", "1 failed"] {
            assert!(receipt[0].contains(label), "{rows:?}");
        }
        let text = rows.join("\n");
        assert!(text.find("1 failed") < text.find("The accepted note."));
        assert!(text.find("The accepted note.") < text.find("The main answer."));
        assert!(!text.contains("printf background"));
    }

    #[test]
    fn replay_handles_orphan_results_and_unfinished_calls() {
        let messages = vec![
            Message {
                role: Role::User,
                content: vec![result("missing", "orphan output\u{1b}[31m", false)],
            },
            Message {
                role: Role::Assistant,
                content: vec![call("pending", "Bash", json!({"command": "sleep 1"}))],
            },
        ];
        let text = replay_rows(&messages, 80, &Theme::default(), ColorMode::None).join("\n");
        assert!(text.contains("1 tool action"));
        assert!(!text.contains("orphan output"));
        assert!(text.contains("1 unfinished"));
        assert!(!text.contains("sleep 1"));
        let items = tool_timeline::items(&messages);
        assert!(matches!(&items[0], tool_timeline::Item::Tools(group)
            if group.steps().next().unwrap().output.starts_with("orphan output")));
        assert!(!text.contains("missing"));
        assert!(!text.contains('\u{1b}'));
    }

    #[test]
    fn replay_keeps_subagent_output_in_details_only() {
        let messages = vec![
            Message {
                role: Role::Assistant,
                content: vec![call(
                    "agent",
                    "Agent",
                    json!({"description": "check", "subagent_type": "general-purpose"}),
                )],
            },
            Message {
                role: Role::User,
                content: vec![result("agent", "**Result:** `ok`", false)],
            },
        ];
        let text = replay_rows(&messages, 80, &Theme::default(), ColorMode::TrueColor).join("\n");
        assert!(text.contains("1 tool action"));
        assert!(!text.contains("general-purpose · check"));
        assert!(!text.contains("Result:"));
        let items = tool_timeline::items(&messages);
        assert!(matches!(&items[0], tool_timeline::Item::Tools(group)
            if group.steps().next().unwrap().output.starts_with("**Result:**")));
    }
}

async fn stage_clipboard_image(editor: &mut Editor, status: &mut Status) {
    use crate::i18n::{text, Key, Language};
    status.toast = match super::clipboard::paste_image().await {
        Ok(Some(image)) => {
            editor.set_image(image);
            None // The editor already displays the attachment.
        }
        Ok(None) => Some(text(Language::default(), Key::ClipboardNoImage).into()),
        Err(error) => Some(format!(
            "{}: {error}",
            text(Language::default(), Key::ImageNotAttached)
        )),
    };
}

async fn handle_aux_action(
    act: &Action,
    renderer: &mut Renderer<io::Stdout>,
    editor: &mut Editor,
    agent: &mut Agent,
    messages: &mut Vec<Message>,
    status: &mut Status,
) -> io::Result<()> {
    let width = renderer.size().0.saturating_sub(1).max(20);
    match act {
        Action::CyclePermission => {
            if commands::next_permission_mode(agent.tools.permissions.mode())
                == crate::perm::Mode::Bypass
            {
                status.bypass_confirmation = true;
                status.bypass_selected_yes = false;
            } else {
                commands::cycle_permission(agent, status);
            }
        }
        Action::Rewind => {
            if let Some(card) =
                commands::execute_command("/rewind", agent, messages, status, width).await?
            {
                renderer.finalize_card(&card)?;
            }
        }
        Action::Todos => {
            let card = commands::todos_card(messages, width);
            renderer.finalize_card(&card)?;
        }
        Action::SearchHistory => {
            let card = commands::history_card(editor.history(), editor.text(), width);
            renderer.finalize_card(&card)?;
        }
        Action::Complete if editor.text().starts_with('/') => {
            let choices = commands::candidates(editor.text());
            if let Some(first) = choices.first() {
                editor.set_text(&format!("/{} ", first.name));
            }
        }
        _ => {}
    }
    Ok(())
}

#[derive(Default)]
struct Shutdown {
    active: AtomicBool,
    requested: AtomicBool,
    wake: tokio::sync::Notify,
}

struct ActiveTurn<'a>(&'a AtomicBool);

impl Drop for ActiveTurn<'_> {
    fn drop(&mut self) {
        self.0.store(false, Ordering::Relaxed);
    }
}

impl Shutdown {
    fn begin_turn(&self) -> ActiveTurn<'_> {
        self.active.store(true, Ordering::Relaxed);
        ActiveTurn(&self.active)
    }

    fn requested(&self) -> bool {
        self.requested.load(Ordering::Relaxed)
    }

    fn request(&self) {
        self.requested.store(true, Ordering::Relaxed);
        self.wake.notify_one();
    }
}

/// Run the event-driven terminal UI, draining safe turn state on termination.
///
/// Completed and interrupted turns are persisted when a session is supplied.
pub async fn run(agent: &mut Agent, options: Options<'_>) -> io::Result<()> {
    let capabilities = Capabilities::detect(true);
    let (guard, mut termination) = TerminalGuard::enter_for_app(capabilities)?;
    let shutdown = Shutdown::default();
    let (result, signal) = {
        let mut ui = std::pin::pin!(run_ui(agent, options, capabilities, &guard, &shutdown));
        tokio::select! {
            // Take the signal before polling work that could launch another tool.
            biased;
            signal = termination.wait() => {
                shutdown.request();
                let result = if shutdown.active.load(Ordering::Relaxed) {
                    // The turn owns recovery. Dropping it here would lose completed
                    // results from a partially finished batch.
                    ui.await
                } else {
                    // Idle and picker futures need not finish before we clean up.
                    Ok(())
                };
                (result, Some(signal))
            }
            result = &mut ui => (result, None),
        }
    };
    let cleanup = agent.tools.shutdown().await.map_err(io::Error::other);
    drop(guard);
    if let Some(_signal) = signal {
        if result.is_err() {
            eprintln!("GitCode could not save the interrupted chat.");
        }
        if cleanup.is_err() {
            eprintln!("GitCode could not confirm that all owned tools stopped.");
        }
        // Preserve Unix exit status, but only after journal, workers, and TTY
        // have finished. The Windows console guard retains its existing policy.
        #[cfg(unix)]
        signal_hook::low_level::emulate_default_handler(_signal)?;
    }
    result.and(cleanup)
}

async fn run_ui(
    agent: &mut Agent,
    options: Options<'_>,
    capabilities: Capabilities,
    guard: &TerminalGuard,
    shutdown: &Shutdown,
) -> io::Result<()> {
    let (width, height) = crossterm::terminal::size()?;
    let render_term = if std::env::var_os("GITCODE_TMUX_MANAGED").is_some() {
        std::env::var("GITCODE_TMUX_SOURCE_TERM").ok()
    } else {
        std::env::var("TERM").ok()
    };
    let mode = theme::detect(
        true,
        std::env::var_os("NO_COLOR").is_some(),
        std::env::var("COLORTERM").ok().as_deref(),
        render_term.as_deref(),
    );
    #[cfg(windows)]
    let mode = match std::env::var("GITCODE_PSMUX_COLOR_MODE")
        .ok()
        .filter(|_| std::env::var_os("PSMUX_SESSION").is_some())
        .as_deref()
    {
        Some("truecolor") => ColorMode::TrueColor,
        Some("256") => ColorMode::Indexed256,
        Some("ansi16") => ColorMode::Ansi16,
        Some("none") => ColorMode::None,
        _ => mode,
    };
    let mut renderer = Renderer::with_capabilities(
        io::stdout(),
        width.into(),
        height.into(),
        mode,
        true,
        capabilities,
    );
    let feedback = TerminalFeedback::detect(true);
    let _ = feedback.set_title(&mut io::stdout());
    let mut events = EventStream::new();
    let mut editor = Editor::default();
    // Importing the old global prompt history can scan multiple unrelated
    // journals. Never put that work in front of the first conversation frame.
    let (prompt_history, mut history_writes) = mpsc::unbounded_channel::<String>();
    let home = crate::platform::home_dir();
    let mut saved_prompt_history = home
        .clone()
        .map(|home| tokio::task::spawn_blocking(move || crate::session::history::load(&home)));
    if let Some(home) = home {
        tokio::task::spawn_blocking(move || {
            while let Some(text) = history_writes.blocking_recv() {
                let _ = crate::session::history::append(&home, &text);
            }
        });
    }
    if let Some((choice, latest)) = update_prompt(&mut renderer, &mut events, mode).await? {
        match choice {
            super::update_picker::Choice::UpdateNow => {
                // Leave the alternate screen before the installer writes output.
                guard.restore();
                let outcome = crate::update::run().await;
                match outcome {
                    Ok(()) => println!("Restart GitCode to finish updating."),
                    Err(reason) => println!("Update failed: {reason}"),
                }
                return Ok(());
            }
            super::update_picker::Choice::SkipVersion => {
                if let Some(home) = crate::platform::home_dir() {
                    crate::update_check::dismiss(&home, &latest);
                }
            }
            super::update_picker::Choice::Later => {}
        }
    }
    let header = Header {
        version: env!("CARGO_PKG_VERSION"),
        model: options.model,
        provider: options.provider,
        cwd: options.cwd,
        branch: options.branch,
    };
    let mut active_provider = options.model_provider.clone();
    active_provider.model = Some(agent.model.clone());
    let mut provider_profiles = options.provider_profiles.to_vec();
    let mut temporary_provider = options.provider_without_cli_overrides.is_some();
    let mut approved_history_destination = None;
    remember_profile(
        &mut provider_profiles,
        options
            .provider_without_cli_overrides
            .unwrap_or(&active_provider),
    );
    let mut status = Status {
        model: options.model.into(),
        provider: options.provider.into(),
        effort: agent.client.effort().map(str::to_owned),
        permission: options.permission.into(),
        branch: options.branch.into(),
        ..Status::default()
    };
    renderer.enable_viewport()?;
    renderer.set_scroll_step(options.mouse_scroll_speed as usize);
    renderer.set_scroll_animation(options.scroll_animation);
    let mut persistence = options.session;
    let mut messages = persistence
        .as_mut()
        .map(|(_, session)| std::mem::take(&mut session.messages))
        .unwrap_or_default();
    let project_store = options
        .resume
        .as_ref()
        .map(|(store, _)| store.clone())
        .or_else(|| persistence.as_ref().map(|(store, _)| store.clone()));
    let mut opening = None;
    if let Some((store, target)) = options.resume {
        match OpeningChat::preview(store, target).await {
            Ok(pending) => opening = Some(pending),
            Err(error) => status.toast = Some(format!("Couldn't open saved chat: {error}")),
        }
    }
    let (width, height) = renderer.size();
    let heading_motion = !options.no_intro && intro::enabled(mode);
    let mut header_turn = (heading_motion
        && opening.is_none()
        && persistence.is_some()
        && messages.is_empty()
        && Header::shows_mark(width.saturating_sub(1), height))
    .then(intro::Turn::default);
    let mut idle = intro::Idle::default();
    let mut idle_turn: Option<intro::Turn> = None;
    let mut focused = true;
    let mut replay_start = 0;
    if let Some(pending) = &opening {
        show_opening_chat(&mut renderer, &header, &mut status, pending, mode)?;
    } else {
        if header_turn.is_none() {
            draw_header(&mut renderer, &header, &status, mode)?;
        }
        replay_start = render_recent_history(&mut renderer, &messages, mode)?;
        super::statusbar::update_context(&mut status, agent, &messages);
    }
    let mut persisted = messages.len();
    let mut active_writer = None;
    agent
        .tools
        .set_background_owner(persistence.as_ref().map(|(_, session)| session.id.as_str()));
    let queue = InputQueue::default();
    let foreground = agent.tools.foreground_shell_control();
    let background = agent.tools.background_results();
    let mut local_shell_results = LocalShellResults::default();
    let mut exit_armed = false;
    let mut copy_deadline = None;
    // Slash commands typed while a turn is streaming are commands, not chat:
    // they run as soon as the turn ends instead of being sent to the model.
    let mut deferred_commands: Vec<String> = Vec::new();
    let mut transcript: Option<Transcript> = None;
    // Inputs submitted while the journal opens are released one at a time.
    // In particular, never put queued slash/memory controls into agent steering.
    let mut opened_inputs = VecDeque::new();
    loop {
        if saved_prompt_history
            .as_ref()
            .is_some_and(tokio::task::JoinHandle::is_finished)
        {
            if let Some(load) = saved_prompt_history.take() {
                if let Ok(Ok(mut history)) = load.await {
                    let typed = editor.history();
                    let overlap = (0..=typed.len().min(history.len()))
                        .rev()
                        .find(|count| history.ends_with(&typed[..*count]))
                        .unwrap_or(0);
                    history.extend_from_slice(&typed[overlap..]);
                    editor.set_history(history);
                }
            }
        }
        if opening.as_ref().is_some_and(OpeningChat::ready) {
            if let Some(mut pending) = opening.take() {
                let result = if let Some(load) = pending.load.take() {
                    load.await
                        .map_err(io::Error::other)
                        .and_then(|result| result)
                } else {
                    Err(io::Error::other("missing chat open task"))
                };
                match result {
                    Ok(OpenedChat {
                        mut session,
                        compaction,
                        context_percent,
                        skipped,
                    }) => {
                        let same_chat = pending.ids.first() == Some(&session.id);
                        let same_preview = same_chat
                            && !pending.preview.is_empty()
                            && session.messages.ends_with(&pending.preview);
                        let can_release_input =
                            same_chat && (pending.preview.is_empty() || same_preview);
                        let held_input = (!can_release_input)
                            .then_some(pending.queued.len())
                            .filter(|count| *count > 0);
                        approved_history_destination = None;
                        agent.tools.clear_shell_approvals();
                        agent.tools.set_background_owner(Some(&session.id));
                        agent.compaction = compaction;
                        messages = std::mem::take(&mut session.messages);
                        persisted = messages.len();
                        let interrupted = session.interrupted_bytes > 0;
                        let id = session.id.clone();
                        persistence = Some((pending.store.clone(), session));
                        queue.clear();
                        status.queued_prompts.clear();
                        if can_release_input {
                            opened_inputs.append(&mut pending.queued);
                        } else if editor.text().is_empty() && opened_inputs.is_empty() {
                            // Show the first unsent item as a draft, never as an
                            // automatic submission to an unexpected conversation.
                            if let Some((prompt, image)) = pending.queued.pop_front() {
                                editor.set_text(&prompt);
                                if let Some(image) = image {
                                    editor.set_image(image);
                                }
                            }
                        }
                        status.context_percent = context_percent;
                        status.toast = if let Some(count) = held_input {
                            Some(format!("Opened a different or changed chat. {count} queued input(s) were not sent."))
                        } else if skipped > 0 {
                            Some(format!(
                                "Resumed {id}. Skipped {skipped} invalid chat log(s)."
                            ))
                        } else if interrupted {
                            Some(
                                "Skipped an incomplete entry at the end of the session log.".into(),
                            )
                        } else {
                            Some(format!("Resumed chat · {persisted} messages"))
                        };
                        if same_preview {
                            replay_start = messages.len() - pending.preview.len();
                        } else {
                            renderer.clear_terminal()?;
                            draw_header(&mut renderer, &header, &status, mode)?;
                            replay_start = render_recent_history(&mut renderer, &messages, mode)?;
                        }
                    }
                    Err(error) => {
                        renderer.clear_terminal()?;
                        draw_header(&mut renderer, &header, &status, mode)?;
                        replay_start = render_recent_history(&mut renderer, &messages, mode)?;
                        super::statusbar::update_context(&mut status, agent, &messages);
                        // Never send input intended for the failed chat to the previous one.
                        let queued = pending.queued.len();
                        if queued > 0 && editor.text().is_empty() {
                            if let Some((prompt, image)) = pending.queued.pop_front() {
                                editor.set_text(&prompt);
                                if let Some(image) = image {
                                    editor.set_image(image);
                                }
                            }
                        }
                        status.toast = Some(format!(
                            "Couldn't open chat: {error}. {queued} queued input(s) were not sent."
                        ));
                    }
                }
            }
        }
        if active_writer.as_ref().is_some_and(|(id, _)| {
            !persistence
                .as_ref()
                .is_some_and(|(_, session)| &session.id == id)
        }) {
            active_writer = None;
        }
        if opening.is_none() {
            if messages.len() < replay_start {
                replay_start = 0;
            }
            backfill_history(&mut renderer, &messages, &mut replay_start, mode);
        }
        if opening.is_none()
            && local_shell_results.publish(&mut renderer, background.take(), mode)?
        {
            if let Some(view) = &mut transcript {
                local_shell_results.add_to(view, &persistence);
            }
        }
        status.background_jobs = foreground.running_background_count();
        status.queued = queue.len();
        if let Some(view) = &mut transcript {
            let (width, height) = renderer.size();
            renderer.paint_styled(&view.frame(width.saturating_sub(1), height, mode))?;
        } else if let Some(turn) = &mut header_turn {
            let (width, height) = renderer.size();
            let width = width.saturating_sub(1);
            let rows = header.startup_lines(
                (width, height),
                &status,
                &Theme::default(),
                mode,
                turn.pose(),
            );
            let prefix = rows.len();
            let mut frame = Frame::input(&editor, &status, width, height);
            frame.lines.splice(0..0, rows);
            if let Some((row, _)) = &mut frame.cursor {
                *row += prefix;
            }
            renderer.paint_flow_with_styled_prefix(&frame, prefix)?;
            turn.painted();
        } else {
            paint(
                &mut renderer,
                &editor,
                &status,
                &mut super::markdown::Markdown::new(),
                &mut false,
                None,
                None,
                mode,
            )?;
        }
        if let Some(pending) = opening.as_mut() {
            pending.start_after_first_paint(agent);
        }
        let heading_eligible = heading_motion
            && focused
            && header_turn.is_none()
            && transcript.is_none()
            && deferred_commands.is_empty()
            && opening.is_none()
            && opened_inputs.is_empty()
            && queue.is_empty()
            && !status.bypass_confirmation
            && editor.text().is_empty()
            && status.background_jobs == 0
            && renderer.heading_visible();
        if !heading_eligible && idle_turn.take().is_some() {
            replace_idle_mark(&mut renderer, &header, &status, mode, 2);
            continue;
        }
        let idle_wait = idle.update(
            heading_eligible && idle_turn.is_none(),
            tokio::time::Instant::now(),
        );
        let mut submitted_image = None;
        let pending = if opening.is_none()
            && transcript.is_none()
            && !status.bypass_confirmation
            && !opened_inputs.is_empty()
        {
            let Some((prompt, image)) = opened_inputs.pop_front() else {
                continue;
            };
            submitted_image = image;
            Action::Submit(prompt)
        } else if opening.is_none() && transcript.is_none() && !deferred_commands.is_empty() {
            // Slash commands typed during the previous turn run first, in order.
            let command = deferred_commands.remove(0);
            if deferred_commands.is_empty() {
                status.toast = None;
            }
            Action::Submit(command)
        } else if opening.is_none()
            && transcript.is_none()
            && !status.bypass_confirmation
            && !queue.is_empty()
        {
            let Some((prompt, image)) = queue.pop_front_with_image() else {
                continue;
            };
            submitted_image = image;
            remove_queued_prompt(&mut status, &prompt);
            status.queued = queue.len();
            Action::Submit(prompt)
        } else {
            let event = loop {
                let deadline = header_turn
                    .as_ref()
                    .or(idle_turn.as_ref())
                    .and_then(intro::Turn::deadline)
                    .or(idle_wait);
                tokio::select! {
                    biased;
                    event = events.next() => match event { Some(event) => break Some(event?), None => return Ok(()) },
                    () = background.changed() => break None,
                    () = async {
                        if let Some(deadline) = deadline {
                            tokio::time::sleep_until(deadline).await;
                        } else {
                            std::future::pending::<()>().await;
                        }
                    } => {
                        if let Some(turn) = &mut header_turn {
                            if !turn.advance() {
                                header_turn = None;
                                draw_header(&mut renderer, &header, &status, mode)?;
                            }
                        } else if let Some(turn) = &mut idle_turn {
                            let moving = turn.advance();
                            replace_idle_mark(&mut renderer, &header, &status, mode,
                                if moving { turn.pose() } else { 2 });
                            if !moving { idle_turn = None; }
                        } else {
                            idle.reset();
                            let mut turn = intro::Turn::default();
                            turn.painted();
                            idle_turn = Some(turn);
                        }
                        break None;
                    }
                    _ = tokio::time::sleep(Duration::from_millis(35)) => {
                        if opening.as_ref().is_some_and(OpeningChat::ready) { break None; }
                        if saved_prompt_history.as_ref().is_some_and(tokio::task::JoinHandle::is_finished) { break None; }
                        if renderer.scroll_pending() { break None; }
                        let count = foreground.running_background_count();
                        if count != status.background_jobs { status.background_jobs = count; break None; }
                        if update_copy_notice(&mut renderer, &mut status, &mut copy_deadline)? { break None; }
                    }
                }
            };
            if let Some(event) = event {
                idle.reset();
                if idle_turn.take().is_some() {
                    replace_idle_mark(&mut renderer, &header, &status, mode, 2);
                }
                match event {
                    Event::FocusLost => focused = false,
                    Event::FocusGained => focused = true,
                    _ => {}
                }
                if !matches!(event, Event::FocusGained) && header_turn.take().is_some() {
                    if let Event::Resize(w, h) = event {
                        renderer.resize(w.into(), h.into());
                    }
                    draw_header(&mut renderer, &header, &status, mode)?;
                }
                if let Some(view) = &mut transcript {
                    if let Event::Resize(w, h) = event {
                        renderer.resize(w.into(), h.into());
                    }
                    let (width, height) = renderer.size();
                    if view.key(&event, width.saturating_sub(1), height) {
                        transcript = None;
                    }
                    continue;
                }
                if status.bypass_confirmation {
                    if let Some(confirmed) =
                        super::bypass_picker::answer(&event, &mut status.bypass_selected_yes)
                    {
                        status.bypass_confirmation = false;
                        if confirmed {
                            agent.tools.permissions.set_mode(crate::perm::Mode::Bypass);
                            status.permission =
                                commands::permission_label(crate::perm::Mode::Bypass).into();
                            status.toast = None;
                        }
                    }
                    if matches!(event, Event::Key(_)) {
                        continue;
                    }
                }
                let next = action(event, &mut editor, &mut renderer, &prompt_history);
                if matches!(next, Action::Submit(_)) {
                    submitted_image = editor.take_image();
                }
                next
            } else {
                Action::Refresh
            }
        };
        match pending {
            Action::ScrollLines(rows) => {
                renderer.scroll_lines(rows);
            }
            Action::ScrollPage(pages) => {
                renderer.scroll_page(pages);
            }
            Action::ScrollBottom => {
                renderer.scroll_to_bottom();
            }
            Action::PasteImage => {
                stage_clipboard_image(&mut editor, &mut status).await;
                exit_armed = false;
            }
            Action::Transcript => {
                if opening.is_some() {
                    status.toast =
                        Some("Open the expanded transcript after history verification.".into());
                    continue;
                }
                let mut view = Transcript::new(&transcript_source(&messages));
                local_shell_results.add_to(&mut view, &persistence);
                transcript = Some(view);
                exit_armed = false;
            }
            Action::Exit => {
                remember_picker_preview(&persistence, &active_writer).await;
                return Ok(());
            }
            Action::Interrupt => {
                if exit_armed {
                    remember_picker_preview(&persistence, &active_writer).await;
                    return Ok(());
                }
                exit_armed = true;
                finalize_service_notice(&mut renderer, "Press Ctrl+C again or Ctrl+D to exit.")?;
            }
            Action::Submit(mut prompt) => {
                exit_armed = false;
                status.toast = None;
                if let Some(pending) = opening.as_mut().filter(|_| {
                    !matches!(
                        prompt.split_whitespace().next(),
                        Some("/resume" | "/new" | "/clear" | "/exit")
                    )
                }) {
                    if pending.queued.len() < 32 {
                        pending.queued.push_back((prompt, submitted_image));
                        status.toast = Some(format!(
                            "{} queued · verifying full chat history",
                            pending.queued.len()
                        ));
                    } else {
                        editor.set_text(&prompt);
                        if let Some(image) = submitted_image {
                            editor.set_image(image);
                        }
                        status.toast = Some(
                            "Waiting for the chat to open. Your prompt is still in the composer."
                                .into(),
                        );
                    }
                    continue;
                }
                if let Some(note) = crate::memory::remember_request(&prompt) {
                    let receipt = if submitted_image.is_some() {
                        "Images cannot be saved to memory."
                    } else if let Some(memory) = agent.tools.memory() {
                        match memory.append(crate::memory::Scope::Project, note) {
                            Ok(()) => "Saved to project memory. See /memory; do not save secrets.",
                            Err(_) => "Couldn't save to project memory.",
                        }
                    } else {
                        "Memory is unavailable."
                    };
                    finalize_memory_notice(&mut renderer, &format!("  {receipt}"))?;
                    continue;
                }
                if prompt.starts_with('/') && submitted_image.is_some() {
                    status.toast = Some(
                        crate::i18n::text(
                            crate::i18n::Language::default(),
                            crate::i18n::Key::CommandImageRejected,
                        )
                        .into(),
                    );
                    continue;
                }
                if let Some(command) = prompt.strip_prefix('/') {
                    let (name, args) = command
                        .split_once(char::is_whitespace)
                        .unwrap_or((command, ""));
                    let is_builtin = crate::extensibility::BUILTIN_COMMANDS
                        .iter()
                        .any(|c| c.name == name)
                        || name == "new";
                    if !is_builtin {
                        let home = crate::platform::home_dir()
                            .ok_or_else(|| io::Error::other("home directory is required"))?;
                        let root = agent.tools.permissions.root.clone();
                        let name = name.to_owned();
                        let args = args.to_owned();
                        let expanded = tokio::task::spawn_blocking(move || {
                            let commands =
                                crate::extensibility::load_custom_commands(&home, &root)?;
                            commands
                                .iter()
                                .find(|command| command.name == name)
                                .map(|command| {
                                    if !command.allowed_tools.is_empty() || command.model.is_some()
                                    {
                                        return Err(io::Error::other(
                                            "custom command tool/model overrides are not supported",
                                        ));
                                    }
                                    command.render(&args, &root)
                                })
                                .transpose()
                        })
                        .await
                        .map_err(io::Error::other)??;
                        if let Some(expanded) = expanded {
                            prompt = expanded;
                        }
                    }
                }
                if prompt.trim() == "/exit" {
                    remember_picker_preview(&persistence, &active_writer).await;
                    renderer.clear_terminal()?;
                    return Ok(());
                }
                if matches!(prompt.trim(), "/new" | "/clear") {
                    let next = if persistence.is_some() {
                        new_session(&persistence, &status.branch).await
                    } else if let Some(store) = &project_store {
                        let store = store.clone();
                        let branch = status.branch.clone();
                        tokio::task::spawn_blocking(move || {
                            let session = store.create_auto(Some(branch))?;
                            Ok(Some((store, session)))
                        })
                        .await
                        .map_err(io::Error::other)?
                    } else {
                        Ok(None)
                    };
                    match next {
                        Ok(next) => persistence = next,
                        Err(error) => {
                            status.toast = Some(format!("Couldn't start a new chat: {error}"));
                            continue;
                        }
                    }
                    opening = None;
                    opened_inputs.clear();
                    approved_history_destination = None;
                    persisted = 0;
                    reset_chat(agent, &mut status, &persistence, &mut messages, &queue);
                    replay_start = 0;
                    renderer.clear_terminal()?;
                    draw_header(&mut renderer, &header, &status, mode)?;
                    continue;
                }
                if prompt.trim() == "/theme" {
                    if let Some(choice) =
                        super::theme_picker::select(&mut renderer, &mut events).await?
                    {
                        let home = crate::platform::home_dir()
                            .ok_or_else(|| io::Error::other("home directory is required"))?;
                        let saved = tokio::task::spawn_blocking(move || {
                            crate::config::save_theme(&home, choice)
                        })
                        .await
                        .map_err(io::Error::other)?;
                        match saved {
                            Ok(()) => {
                                theme::set_active(choice);
                                renderer.set_theme(Theme::default());
                            }
                            Err(error) => {
                                renderer.set_theme(Theme::default());
                                status.toast = Some(format!("Couldn't save the theme: {error}"))
                            }
                        }
                    }
                    continue;
                }
                if prompt.trim() == "/provider" {
                    let home = crate::platform::home_dir()
                        .ok_or_else(|| io::Error::other("home directory is required"))?;
                    active_provider.model = Some(agent.model.clone());
                    if !temporary_provider {
                        remember_profile(&mut provider_profiles, &active_provider);
                    }
                    let choice = super::provider_picker::select(
                        &mut renderer,
                        &mut events,
                        &provider_profiles,
                        &active_provider.name,
                    )
                    .await?;
                    let Some(choice) = choice else { continue };
                    let (mut profile, fresh_secret) = match choice {
                        super::provider_picker::Choice::Existing(profile) => (profile, None),
                        super::provider_picker::Choice::Created(created) => {
                            (created.profile, Some(created.token))
                        }
                    };
                    if fresh_secret.is_none() && profile.same_connection(&active_provider) {
                        continue;
                    }
                    let lookup_home = home.clone();
                    let lookup_profile = profile.clone();
                    let saved_model = tokio::task::spawn_blocking(move || {
                        crate::model_preferences::get(&lookup_home, &lookup_profile)
                    })
                    .await
                    .map_err(io::Error::other)?;
                    let saved_model = match saved_model {
                        Ok(model) => model,
                        Err(_) => {
                            status.toast =
                                Some("Couldn't load the previously selected model.".into());
                            continue;
                        }
                    };
                    let model = match saved_model.or_else(|| profile.model.clone()) {
                        Some(model) => model,
                        None => {
                            let Some(model) =
                                super::provider_picker::read_model(&mut renderer, &mut events)
                                    .await?
                            else {
                                continue;
                            };
                            model
                        }
                    };
                    profile.model = Some(model.clone());
                    use super::provider_picker::ChatScope;
                    let mut start_new_chat = false;
                    let mut approved_share = false;
                    if !messages.is_empty() || !queue.is_empty() {
                        match super::provider_picker::choose_chat_scope(
                            &mut renderer,
                            &mut events,
                            &format!("{} · {}", profile.name, profile.base_url),
                            !queue.is_empty(),
                        )
                        .await?
                        {
                            ChatScope::KeepChat => approved_share = true,
                            ChatScope::Cancel => continue,
                            ChatScope::NewChat => {
                                if let Err(error) =
                                    persist_tail(&persistence, &messages, &mut persisted).await
                                {
                                    status.toast =
                                        Some(format!("Couldn't save the current chat: {error}"));
                                    continue;
                                }
                                start_new_chat = true;
                            }
                        }
                    }
                    let secret = if let Some(secret) = fresh_secret.as_ref() {
                        Some(secret.clone())
                    } else {
                        match provider_access(&home, &profile).await {
                            Ok((secret, _)) => secret,
                            Err(error) => {
                                status.toast = Some(error);
                                continue;
                            }
                        }
                    };
                    let prepared = prepare_provider(&profile, &model, secret.clone(), &home);
                    match prepared {
                        Ok(client) => {
                            let saved = tokio::task::spawn_blocking({
                                let home = home.clone();
                                let profile = profile.clone();
                                move || {
                                    config::save_provider_with_credential(
                                        &home,
                                        profile,
                                        fresh_secret.as_ref(),
                                    )
                                }
                            })
                            .await
                            .map_err(io::Error::other)?;
                            if let Err(error) = saved {
                                status.toast = Some(format!("Couldn't save the provider; current provider unchanged: {error}"));
                                continue;
                            }
                            if start_new_chat {
                                match new_session(&persistence, &status.branch).await {
                                    Ok(session) => persistence = session,
                                    Err(error) => {
                                        remember_profile(&mut provider_profiles, &profile);
                                        status.toast = Some(format!("Provider saved but not activated; couldn't start a new chat: {error}"));
                                        continue;
                                    }
                                }
                            }
                            apply_provider(agent, &profile, model, secret, client, &mut status);
                            if start_new_chat {
                                persisted = 0;
                                reset_chat(agent, &mut status, &persistence, &mut messages, &queue);
                                replay_start = 0;
                                renderer.clear_terminal()?;
                            }
                            approved_history_destination = if approved_share {
                                persistence.as_ref().and_then(|(_, session)| {
                                    profile
                                        .history_destination()
                                        .ok()
                                        .map(|destination| (session.id.clone(), destination))
                                })
                            } else {
                                None
                            };
                            active_provider = profile;
                            temporary_provider = false;
                            remember_profile(&mut provider_profiles, &active_provider);
                            super::statusbar::update_context(&mut status, agent, &messages);
                            draw_header(&mut renderer, &header, &status, mode)?;
                        }
                        Err(error) => {
                            status.toast = Some(format!("Couldn't activate the provider: {error}"))
                        }
                    }
                    continue;
                }
                if matches!(
                    prompt.split_whitespace().next(),
                    Some("/doctor" | "/login" | "/logout")
                ) {
                    if temporary_provider && !prompt.starts_with("/doctor") {
                        status.toast = Some("Select a saved provider before changing credentials for a temporary endpoint.".into());
                        continue;
                    }
                    credential_command(
                        &prompt,
                        &active_provider,
                        agent,
                        &mut renderer,
                        &mut events,
                    )
                    .await?;
                    continue;
                }
                if prompt.trim() == "/model" {
                    if let Some(model) = super::model_picker::select(
                        &mut renderer,
                        &mut events,
                        &agent.model,
                        &agent.client,
                    )
                    .await?
                    {
                        agent.model = model.clone();
                        status.model = model;
                        apply_model_effort(agent, &mut status);
                        save_selected_model(&active_provider, &agent.model, &mut status);
                        draw_header(&mut renderer, &header, &status, mode)?;
                    }
                    continue;
                }
                if prompt.trim() == "/effort" {
                    if let Some(level) = super::effort_picker::select(
                        &mut renderer,
                        &mut events,
                        &agent.model,
                        agent.client.effort(),
                    )
                    .await?
                    {
                        let value = if level == "default" {
                            None
                        } else {
                            Some(level.as_str())
                        };
                        if agent.client.set_effort(value).is_ok() {
                            status.effort = agent.client.effort().map(str::to_owned);
                            save_effort(agent, &mut status);
                        }
                    }
                    continue;
                }
                if let Some(args) = prompt
                    .trim()
                    .strip_prefix("/import")
                    .filter(|rest| rest.is_empty() || rest.starts_with(char::is_whitespace))
                {
                    let Some((store, _)) = &persistence else {
                        status.toast = Some("Session storage is unavailable.".into());
                        continue;
                    };
                    let store = store.clone();
                    let choice = if args.trim().is_empty() {
                        super::import_picker::select(&mut renderer, &mut events).await?
                    } else {
                        Some(super::import_picker::Choice::Path(
                            super::import_picker::expand_path(args.trim()),
                        ))
                    };
                    let path = match choice {
                        Some(super::import_picker::Choice::Path(path)) => Some(path),
                        Some(super::import_picker::Choice::Automatic(source)) => {
                            let home = crate::platform::home_dir()
                                .ok_or_else(|| io::Error::other("home directory is required"))?;
                            let batch_store = store.clone();
                            renderer.finalize_card(&super::widgets::card(
                                "/import",
                                &[
                                    "Finding and importing sessions. This may take a moment…"
                                        .into(),
                                ],
                                "",
                                renderer.size().0.saturating_sub(1),
                            ))?;
                            let result = tokio::task::spawn_blocking(move || {
                                crate::session::import::import_all(&home, &batch_store, source)
                            })
                            .await
                            .map_err(io::Error::other)?;
                            let mut body = Vec::new();
                            match result {
                                Ok(report) => {
                                    body.push(format!(
                                        "Imported: {} · Already present: {} · Titles updated: {} · Errors: {}",
                                        report.imported, report.skipped, report.renamed, report.failed
                                    ));
                                    for error in report.errors {
                                        body.push(format!("Failed: {}", super::plain(&error)));
                                    }
                                    body.push("Open imported chats with /resume.".into());
                                }
                                Err(error) => body.push(format!(
                                    "Import failed: {}",
                                    super::plain(&error.to_string())
                                )),
                            }
                            renderer.finalize_card(&super::widgets::card(
                                "/import",
                                &body,
                                "",
                                renderer.size().0.saturating_sub(1),
                            ))?;
                            None
                        }
                        None => None,
                    };
                    if let Some(path) = path {
                        let result = tokio::task::spawn_blocking(move || {
                            let conversation = crate::session::import::read_named(&path)?;
                            crate::session::import::save(&store, &conversation)
                        })
                        .await
                        .map_err(io::Error::other)?;
                        match result {
                            Ok(session) => {
                                let body = vec![
                                    format!(
                                        "Session imported · Messages: {}",
                                        session.messages.len()
                                    ),
                                    format!("ID: {}", session.id),
                                    "Open the chat with /resume. The original transcript was saved alongside the session.".into(),
                                ];
                                renderer.finalize_card(&super::widgets::card(
                                    "/import",
                                    &body,
                                    "",
                                    renderer.size().0.saturating_sub(1),
                                ))?;
                            }
                            Err(error) => {
                                let body = vec![format!(
                                    "Import failed: {}",
                                    super::plain(&error.to_string())
                                )];
                                renderer.finalize_card(&super::widgets::card(
                                    "/import",
                                    &body,
                                    "",
                                    renderer.size().0.saturating_sub(1),
                                ))?;
                            }
                        }
                    }
                    continue;
                }
                if let Some(name) = prompt
                    .trim()
                    .strip_prefix("/rename")
                    .filter(|rest| rest.is_empty() || rest.starts_with(char::is_whitespace))
                {
                    let Some((store, session)) = &mut persistence else {
                        status.toast = Some("Session storage is unavailable.".into());
                        continue;
                    };
                    let store = store.clone();
                    let id = session.id.clone();
                    let name = name.trim().to_owned();
                    if name.is_empty() {
                        status.toast = Some("Usage: /rename <chat name>".into());
                        continue;
                    }
                    let renamed =
                        tokio::task::spawn_blocking(move || store.rename(&id, &name)).await;
                    match renamed {
                        Ok(Ok(title)) => {
                            status.toast = Some(format!("Chat renamed: {title}"));
                            session.mark_manually_named(title);
                        }
                        _ => status.toast = Some("Couldn't rename this chat.".into()),
                    }
                    continue;
                }
                if let Some(args) = prompt
                    .trim()
                    .strip_prefix("/resume")
                    .filter(|rest| rest.is_empty() || rest.starts_with(char::is_whitespace))
                {
                    let Some(store) = project_store.clone() else {
                        status.toast = Some("Session storage is unavailable.".into());
                        continue;
                    };
                    let id = if args.trim().is_empty() {
                        let list_store = store.clone();
                        match tokio::task::spawn_blocking(move || list_store.preview_listing())
                            .await
                            .map_err(io::Error::other)?
                        {
                            Ok(list) if !list.sessions.is_empty() => {
                                let mut heading = "Resume chat".to_owned();
                                if let Some(warning) = list.warning() {
                                    heading.push_str(&format!(" · {warning}"));
                                }
                                super::session_picker::select_with_heading(
                                    &mut renderer,
                                    &mut events,
                                    &list.sessions,
                                    &heading,
                                )
                                .await?
                            }
                            Ok(_) => {
                                status.toast = Some("No saved chats yet.".into());
                                None
                            }
                            Err(error) => {
                                status.toast = Some(format!(
                                    "Couldn't load saved chats: {}",
                                    super::plain(&error.to_string())
                                ));
                                None
                            }
                        }
                    } else {
                        Some(args.trim().to_owned())
                    };
                    if let Some(id) = id {
                        match OpeningChat::preview(store, ResumeTarget::Id(id)).await {
                            Ok(pending) => {
                                show_opening_chat(
                                    &mut renderer,
                                    &header,
                                    &mut status,
                                    &pending,
                                    mode,
                                )?;
                                // A new explicit selection supersedes pending inputs for the previous one.
                                opening = Some(pending);
                                opened_inputs.clear();
                                deferred_commands.clear();
                                transcript = None;
                            }
                            Err(error) => {
                                status.toast = Some(format!("Couldn't open chat: {error}"))
                            }
                        }
                    }
                    continue;
                }
                if prompt.trim() == "/usage" {
                    let home = crate::platform::home_dir()
                        .ok_or_else(|| io::Error::other("home directory is required"))?;
                    let entries = tokio::task::spawn_blocking(move || {
                        crate::usage::UsageLedger::open(&home)?.entries(None)
                    })
                    .await
                    .map_err(io::Error::other)?;
                    let entries = match entries {
                        Ok(entries) => entries,
                        Err(_) => {
                            status.toast = Some("Couldn't read the usage log.".into());
                            continue;
                        }
                    };
                    let session_id = persistence
                        .as_ref()
                        .map(|(_, s)| s.id.as_str())
                        .unwrap_or("");
                    let now = std::time::SystemTime::now()
                        .duration_since(std::time::UNIX_EPOCH)
                        .unwrap_or_default()
                        .as_millis() as u64;
                    let mut period = 0;
                    let mut cost_chart = false;
                    let mut scroll = 0usize;
                    loop {
                        let rows = super::usage_panel::render(
                            &entries,
                            session_id,
                            now,
                            period,
                            cost_chart,
                            renderer.size().0.saturating_sub(1),
                        );
                        let lines = super::usage_panel::viewport(
                            &rows,
                            renderer.size().1.saturating_sub(1),
                            &mut scroll,
                        );
                        let theme = crate::theme::Theme::default();
                        let mode = renderer.color_mode();
                        let width = renderer.size().0.saturating_sub(1);
                        let last = lines.len().saturating_sub(1);
                        let lines = lines
                            .iter()
                            .enumerate()
                            .map(|(index, line)| {
                                if index == 0 {
                                    super::picker::heading(line, width, &theme, mode)
                                } else {
                                    let color = if index == last {
                                        theme.placeholder
                                    } else {
                                        theme.panel_text
                                    };
                                    super::picker::text(line, width, color, mode)
                                }
                            })
                            .collect();
                        renderer.paint_styled(&Frame {
                            lines,
                            cursor: None,
                        })?;
                        let Some(event) = events.next().await else {
                            return Ok(());
                        };
                        match event? {
                            Event::Key(key) => match key.code {
                                crossterm::event::KeyCode::Esc => break,
                                crossterm::event::KeyCode::Tab
                                | crossterm::event::KeyCode::Right => period = (period + 1) % 5,
                                crossterm::event::KeyCode::Left => period = (period + 4) % 5,
                                crossterm::event::KeyCode::Up => scroll = scroll.saturating_sub(1),
                                crossterm::event::KeyCode::Down => {
                                    scroll = scroll.saturating_add(1)
                                }
                                crossterm::event::KeyCode::PageUp => {
                                    scroll = scroll.saturating_sub(8)
                                }
                                crossterm::event::KeyCode::PageDown => {
                                    scroll = scroll.saturating_add(8)
                                }
                                crossterm::event::KeyCode::Char('t') => cost_chart = !cost_chart,
                                crossterm::event::KeyCode::Char('c')
                                    if key
                                        .modifiers
                                        .contains(crossterm::event::KeyModifiers::CONTROL) =>
                                {
                                    break
                                }
                                _ => {}
                            },
                            Event::Resize(w, h) => renderer.resize(w.into(), h.into()),
                            _ => {}
                        }
                    }
                    continue;
                }
                let card_width = renderer.size().0.saturating_sub(1);
                if let Some(index) = prompt
                    .trim()
                    .strip_prefix("/rewind")
                    .filter(|value| value.starts_with(char::is_whitespace))
                    .and_then(|value| value.trim().parse::<usize>().ok())
                    .filter(|index| *index < messages.len() && persistence.is_some())
                {
                    if !complete_tool_boundary(&messages[..index]) {
                        status.toast =
                            Some("Choose an earlier message before the tool calls".into());
                        continue;
                    }
                    if let Err(error) = persist_tail(&persistence, &messages, &mut persisted).await
                    {
                        status.toast = Some(format!("Couldn't save the original chat: {error}"));
                        continue;
                    }
                    let Some((store, session)) = &persistence else {
                        unreachable!()
                    };
                    let store = store.clone();
                    let previous = session.id.clone();
                    let title = format!("{} (rewound)", session.metadata.title);
                    let writer = store.clone();
                    match tokio::task::spawn_blocking(move || writer.fork(&previous, index, title))
                        .await
                    {
                        Ok(Ok(mut session)) => {
                            opened_inputs.clear();
                            approved_history_destination = None;
                            agent.tools.clear_shell_approvals();
                            agent.tools.set_background_owner(Some(&session.id));
                            agent.compaction.clear();
                            messages = std::mem::take(&mut session.messages);
                            persisted = messages.len();
                            persistence = Some((store, session));
                            queue.clear();
                            status.queued_prompts.clear();
                            super::statusbar::update_context(&mut status, agent, &messages);
                            renderer.clear_terminal()?;
                            draw_header(&mut renderer, &header, &status, mode)?;
                            replay_start = render_recent_history(&mut renderer, &messages, mode)?;
                            status.toast = Some(
                                "Rewound into a new chat. Original chat and files unchanged."
                                    .into(),
                            );
                        }
                        Ok(Err(error)) => {
                            status.toast = Some(format!("Couldn't rewind chat: {error}"))
                        }
                        Err(error) => status.toast = Some(format!("Couldn't rewind chat: {error}")),
                    }
                    continue;
                }
                if prompt
                    .trim()
                    .strip_prefix("/compact")
                    .is_some_and(|rest| rest.is_empty() || rest.starts_with(char::is_whitespace))
                {
                    if let Err(error) = claim_active_writer(&persistence, &mut active_writer).await
                    {
                        status.toast = Some(format!("Not sent: {error}"));
                        continue;
                    }
                    if !messages.is_empty()
                        && !ensure_history_destination(
                            &persistence,
                            &active_provider,
                            approved_history_destination.take().as_ref(),
                            persisted,
                            &mut renderer,
                            &mut events,
                            &mut messages,
                            agent,
                            &mut status,
                        )
                        .await?
                    {
                        continue;
                    }
                    finalize_service_notice(
                        &mut renderer,
                        "Compacting context… Press Esc to cancel.",
                    )?;
                    let card = {
                        let mut compact = Box::pin(commands::execute_command(
                            &prompt,
                            agent,
                            &mut messages,
                            &mut status,
                            card_width,
                        ));
                        loop {
                            tokio::select! {
                                result = &mut compact => break result?,
                                event = events.next() => match event {
                                    Some(Ok(Event::Key(key))) if matches!(key.code, crossterm::event::KeyCode::Esc)
                                        || (matches!(key.code, crossterm::event::KeyCode::Char('c')) && key.modifiers.contains(crossterm::event::KeyModifiers::CONTROL)) => break None,
                                    Some(Ok(Event::Resize(w, h))) => renderer.resize(w.into(), h.into()),
                                    Some(Ok(_)) => {},
                                    Some(Err(error)) => return Err(error),
                                    None => return Ok(()),
                                }
                            }
                        }
                    };
                    if let Some(card) = card {
                        renderer.finalize_card(&card)?;
                    } else {
                        finalize_service_notice(
                            &mut renderer,
                            "Compaction cancelled. Full history is intact.",
                        )?;
                    }
                    let requests = agent.compaction.take_manual_usage();
                    if !requests.is_empty() {
                        if let Some((_, session)) = &persistence {
                            let id = session.id.clone();
                            let project = session.project.clone();
                            let provider = active_provider.name.clone();
                            let model = agent.model.clone();
                            let home = crate::platform::home_dir()
                                .ok_or_else(|| io::Error::other("home directory is required"))?;
                            if tokio::task::spawn_blocking(move || {
                                crate::usage::record_turn(
                                    &home, &id, &project, &provider, &model, &requests,
                                )
                            })
                            .await
                            .map_err(io::Error::other)?
                            .is_err()
                            {
                                status.toast = Some("Couldn't record compaction usage.".into());
                            }
                        }
                    }
                    if save_compaction_checkpoint(agent, &persistence, &messages)
                        .await
                        .is_err()
                    {
                        status.toast =
                            Some("Couldn't save compacted context. Full history is intact.".into());
                    }
                    super::statusbar::update_context(&mut status, agent, &messages);
                    continue;
                }
                if super::input::is_memory_command(&prompt) {
                    if let Some(card) = commands::execute_command(
                        &prompt,
                        agent,
                        &mut messages,
                        &mut status,
                        card_width,
                    )
                    .await?
                    {
                        if card.len() == 1 {
                            finalize_memory_notice(&mut renderer, &card[0])?;
                        } else {
                            renderer.finalize_card(&card)?;
                        }
                    }
                    continue;
                }
                let previous_model = agent.model.clone();
                if let Some(card) = commands::execute_command(
                    &prompt,
                    agent,
                    &mut messages,
                    &mut status,
                    card_width,
                )
                .await?
                {
                    if agent.model != previous_model {
                        apply_model_effort(agent, &mut status);
                        save_selected_model(&active_provider, &agent.model, &mut status);
                        draw_header(&mut renderer, &header, &status, mode)?;
                    } else {
                        let parts: Vec<_> = prompt.split_whitespace().collect();
                        if matches!(
                            parts.as_slice(),
                            ["/model", _, ..] | ["/config", "model", _, ..]
                        ) {
                            save_selected_model(&active_provider, &agent.model, &mut status);
                        }
                    }
                    let parts: Vec<_> = prompt.split_whitespace().collect();
                    let valid_effort = matches!(parts.as_slice(), ["/effort", level]
                        if matches!(level.to_ascii_lowercase().as_str(),
                            "default" | "low" | "medium" | "high" | "xhigh" | "max"));
                    if valid_effort {
                        save_effort(agent, &mut status);
                    }
                    // These controls are already reflected in the footer.
                    if !valid_effort && !matches!(parts.as_slice(), ["/model", _, ..]) {
                        renderer.finalize_card(&card)?;
                    }
                    super::statusbar::update_context(&mut status, agent, &messages);
                    continue;
                }
                if persistence.is_none() && project_store.is_some() {
                    editor.set_text(&prompt);
                    if let Some(image) = submitted_image {
                        editor.set_image(image);
                    }
                    status.toast = Some(
                        "No validated chat is open. Use /resume or /new before sending.".into(),
                    );
                    continue;
                }
                if let Err(error) = claim_active_writer(&persistence, &mut active_writer).await {
                    editor.set_text(&prompt);
                    if let Some(image) = submitted_image {
                        editor.set_image(image);
                    }
                    status.toast = Some(format!("Not sent: {error}"));
                    continue;
                }
                if !ensure_history_destination(
                    &persistence,
                    &active_provider,
                    approved_history_destination.take().as_ref(),
                    persisted,
                    &mut renderer,
                    &mut events,
                    &mut messages,
                    agent,
                    &mut status,
                )
                .await?
                {
                    editor.set_text(&prompt);
                    if let Some(image) = submitted_image {
                        editor.set_image(image);
                    }
                    continue;
                }
                let _turn = shutdown.begin_turn();
                let mut request = messages.clone();
                let mut user_message = Message::text(Role::User, prompt.clone());
                if let Some(image) = submitted_image {
                    user_message.content.push(image);
                }
                request.push(user_message);
                // Persist the operator prompt before the model runs: a reopened session must
                // show the request even if the process dies mid-turn.
                if let Err(error) = persist_tail(&persistence, &request, &mut persisted).await {
                    editor.set_text(&prompt);
                    if let Some(image) = request.pop().and_then(|message| {
                        message
                            .content
                            .into_iter()
                            .find(|block| matches!(block, Content::Image { .. }))
                    }) {
                        editor.set_image(image);
                    }
                    status.toast = Some(format!(
                        "Not sent: couldn't save the session ({error}). Use /new for a fresh chat."
                    ));
                    continue;
                }
                // Only a freshly created session can start naming. The prompt
                // is persisted and the destination has already been approved.
                if let Some((store, session)) = &persistence {
                    if let Some(attempts) = session.begin_title() {
                        if request.last().is_some_and(|msg| {
                            matches!(msg.content.as_slice(), [Content::Text { .. }])
                        }) {
                            if let Some((client, title_request)) =
                                agent.client.prepare_title_request(
                                    &agent.model,
                                    &prompt,
                                    opening_user_title_text(&messages),
                                )
                            {
                                generate_session_title(
                                    store.clone(),
                                    session.id.clone(),
                                    attempts,
                                    client,
                                    title_request,
                                    (session.project.clone(), active_provider.name.clone()),
                                );
                            }
                        }
                    }
                }
                renderer.finalize_styled(&format_user_turn(
                    &prompt,
                    renderer.size().0,
                    &Theme::default(),
                    mode,
                ))?;
                super::statusbar::update_context(&mut status, agent, &request);
                let (sender, mut progress) = mpsc::channel(256);
                let (approval_sender, mut approvals) = mpsc::channel(1);
                let mut approval: Option<super::approval_picker::Pending> = None;
                let (question_sender, mut questions) = mpsc::channel(1);
                let mut question: Option<super::question_picker::Pending> = None;
                let started = Instant::now();
                let mut stream = super::markdown::Markdown::new();
                let mut stream_started = false;
                let mut running_tools = 0usize;
                let mut tool_flow = Flow::default();
                let preview_client = agent.client.clone();
                let mut attached_since: Option<Instant> = None;
                let mut response_chunk = String::new();
                let mut dirty = true;
                let base = status.clone();
                start_turn_status(&mut status);
                let mut live_usage = LiveUsage::default();
                let mut live_context = LiveContext::default();
                let mut retry_deadline: Option<(Instant, u32, u32)> = None;
                // A live handle lets the operator change the mode while the agent owns Tools.
                let permission_handle = agent.tools.permissions.mode_handle();

                let mut frames = frame_clock();
                let checkpoint = crate::agent::TurnCheckpoint::new(request.clone());
                let mut recovery = None;
                let mut partial = String::new();
                let mut completed = None;
                let mut cancellation = None;
                let mut save_failure: Option<String> = None;
                let mut exit_after_turn = false;
                let mut run = Box::pin(agent.run_with_questions(
                    request,
                    Some(&sender),
                    Some(&checkpoint),
                    Some(&queue),
                    Some(&approval_sender),
                    Some(&question_sender),
                ));
                loop {
                    let draining = completed.is_some() || cancellation.is_some();
                    let drained = progress.is_empty();
                    tokio::select! {
                        result = async {
                            tokio::select! {
                                // Once termination has been observed, do not poll
                                // the runner into dispatching another tool/request.
                                biased;
                                () = shutdown.wake.notified() => None,
                                result = &mut run => Some(result),
                            }
                        }, if !draining => {
                            if let Some(result) = result {
                                // Drain ordered progress already emitted by the run.
                                completed = Some(result);
                            } else {
                                cancellation = Some(true);
                            }
                        }
                        () = std::future::ready(()), if completed.is_some() && drained => {
                            let Some(result) = completed.take() else { unreachable!() };
                            let (receipt, aside) = tool_flow.settle();
                            show_settled_tools(&mut renderer, &receipt, aside.as_deref(), mode)?;
                            status.tool_activity = None;
                            finish_turn_status(&mut status, result.is_ok());
                            match result {
                                Ok(outcome) => {
                                    let elapsed = started.elapsed();
                                    status.input = base.input + outcome.usage.input_tokens;
                                    status.output = base.output + outcome.usage.output_tokens;
                                    status.turn_output = outcome.usage.output_tokens;
                                    status.turn_output_estimated = outcome.usage.estimated;
                                    status.output_estimated = base.output_estimated || outcome.usage.estimated;
                                    status.cache_read = base.cache_read + outcome.usage.cache_read_tokens;
                                    status.cache_write = base.cache_write + outcome.usage.cache_write_tokens;
                                    status.tokens_per_second = Some(outcome.usage.output_tokens as f64 / started.elapsed().as_secs_f64().max(0.001));
                                    let saved = persist_tail(
                                        &persistence, &outcome.messages, &mut persisted,
                                    ).await;
                                    if let Err(error) = &saved {
                                        status.toast = Some(format!("Couldn't save the session: {error}"));
                                    }
                                    if let Some((_, session)) = &persistence {
                                        let id = session.id.clone();
                                        let requests = outcome.request_usage.clone();
                                        let project = session.project.clone();
                                        let provider = active_provider.name.clone();
                                        let ledger = tokio::task::spawn_blocking(move || {
                                            let home = crate::platform::home_dir()
                                                .ok_or_else(|| io::Error::other("home directory is required"))?;
                                            crate::usage::record_requests(&home, &id, &project, &provider, &requests)
                                        }).await;
                                        if saved.is_ok() && !matches!(ledger, Ok(Ok(()))) {
                                            status.toast = Some("Couldn't record usage.".into());
                                        }
                                    }
                                    messages = outcome.messages;
                                    if let Some(view) = &mut transcript {
                                        view.refresh(&transcript_source(&messages));
                                    }
                                    if saved.is_ok() {
                                        if let Some(line) = completion_line(elapsed, renderer.size().0.saturating_sub(1), mode) {
                                            renderer.finalize_styled(&[line, String::new()])?;
                                        }
                                        let _ = feedback.notify_completed_turn(&mut io::stdout());
                                        tokio::spawn(async move { let _ = feedback.notify_completed_turn_native().await; });
                                    } else if let Err(error) = saved {
                                        finalize_service_notice(&mut renderer, &format!("Result not saved: {error}. Use /export to keep a copy before exiting."))?;
                                    }
                                }
                                Err(error) => {
                                    recovery = Some(false);
                                    partial.clone_from(&response_chunk);
                                    publish_response(&mut renderer, &mut stream, &mut stream_started, &mut response_chunk, None, mode)?;
                                    let turn_limit_reached = error.starts_with("agent reached the configured turn limit");
                                    let mut details = vec![format!("Reason: {error}")];
                                    if turn_limit_reached {
                                        details.push("Tip: run /config max_turns 0, then type “continue”.".into());
                                    } else if matches!(error.as_str(), "provider HTTP status 401" | "provider HTTP status 403") {
                                        details.push("Run /doctor to see how this provider reads its token.".into());
                                        details.push("To replace a saved token: /logout confirm, then /login.".into());
                                        if error.ends_with("403") {
                                            details.push("Also check that the token has access to this model.".into());
                                        }
                                    } else {
                                        details.push("Tip: check your connection or run /doctor.".into());
                                    }
                                    let err_card = widgets::card(
                                        "Error",
                                        &details,
                                        if turn_limit_reached { "/config settings" } else { "/doctor diagnostics" },
                                        renderer.size().0.saturating_sub(1),
                                    );
                                    renderer.finalize_card(&err_card)?;
                                }
                            }
                            break;
                        }
                        () = std::future::ready(()), if cancellation.is_some() && drained => {
                            exit_after_turn = cancellation.take().unwrap_or_default();
                            finish_turn_status(&mut status, false);
                            partial.clone_from(&response_chunk);
                            status.tool_activity = None;
                            if !exit_after_turn {
                                let (receipt, aside) = tool_flow.settle();
                                show_settled_tools(&mut renderer, &receipt, aside.as_deref(), mode)?;
                                publish_response(&mut renderer, &mut stream, &mut stream_started, &mut response_chunk, None, mode)?;
                                if running_tools > 0 { renderer.finalize("")?; }
                                for run in &mut status.subagents {
                                    if run.state == crate::agent::agency::SubagentRunState::Running {
                                        run.state = crate::agent::agency::SubagentRunState::Failed;
                                        run.current_tool = None;
                                    }
                                }
                                if save_failure.is_none() {
                                    renderer.finalize_styled(&interruption_rows(&Theme::default(), mode))?;
                                }
                            }
                            recovery = Some(save_failure.is_none());
                            break;
                        }
                        event = progress.recv() => {
                            status.elapsed_secs = started.elapsed().as_secs();
                            status.elapsed_millis = started.elapsed().as_millis().min(u128::from(u64::MAX)) as u64;
                            match event {
                                Some(Progress::ContextUsage { used_tokens, window_tokens }) => {
                                    live_context.reset(used_tokens, window_tokens, &mut status);
                                    status.tool_activity = None;
                                    status.begin_activity(TurnActivity::Thinking);
                                }
                                Some(event @ (Progress::MemoryLoaded | Progress::MemoryUnavailable)) => {
                                    let label = if matches!(event, Progress::MemoryLoaded) {
                                        "Memory loaded"
                                    } else {
                                        "Memory unavailable; continued without it"
                                    };
                                    let theme = Theme::default();
                                    renderer.finalize_styled(&[format!(
                                        "  {}· {label}{}",
                                        theme::foreground(theme.transcript_chrome().muted, mode),
                                        theme::reset(mode),
                                    )])?;
                                }
                                Some(Progress::CompactionStarted) => status.compacting = true,
                                Some(Progress::CompactionFinished) => status.compacting = false,
                                Some(Progress::TextDelta { text }) => {
                                    if status.activity != TurnActivity::Responding {
                                        status.begin_activity(TurnActivity::Responding);
                                    }
                                    if !text.trim().is_empty() {
                                        status.tool_activity = None;
                                    }
                                    // This is a draft, not transcript history. A later
                                    // tool call or retry can still replace it without
                                    // committing the prose ahead of its tool receipt.
                                    response_chunk.push_str(&text);
                                    stream.push(&text);

                                    live_context.add_bytes(text.len(), &mut status);
                                    live_usage.add_text(&text);
                                    live_usage.apply(&mut status, &base, started.elapsed());
                                }
                                Some(Progress::ThinkingDelta { text }) => {
                                    live_context.add_bytes(text.len(), &mut status);
                                    live_usage.add_text(&text);
                                    live_usage.apply(&mut status, &base, started.elapsed());
                                }
                                Some(Progress::RetryNotice { attempt, max_attempts, delay_ms }) => {
                                    reset_response(&mut renderer, &mut stream, &mut stream_started, &mut response_chunk);
                                    // Retain already confirmed counters; the old attempt's
                                    // draft estimates are replaced by the retry's usage.
                                    live_usage.current = Usage::default();
                                    live_usage.characters = 0;
                                    status.turn_output = live_usage.completed.output_tokens;
                                    status.turn_output_estimated = live_usage.completed.estimated;
                                    live_context.added_bytes = 0;
                                    let deadline = Instant::now() + Duration::from_millis(delay_ms);
                                    retry_deadline = Some((deadline, attempt, max_attempts));
                                    status.retry_notice = Some(retry_label(deadline, attempt, max_attempts));
                                }
                                Some(Progress::ConnectionRestored) => {
                                    retry_deadline = None;
                                    status.retry_notice = None;
                                    status.tool_activity = None;
                                    status.begin_activity(TurnActivity::Thinking);
                                }
                                Some(Progress::ResponseCommitted { text, tool_calls }) => {
                                    if tool_calls == 0 {
                                        if !text.trim().is_empty() {
                                            show_tool_receipt(&mut renderer, &tool_flow.take_receipt(), mode)?;
                                            status.tool_activity = None;
                                        }
                                        publish_response(&mut renderer, &mut stream, &mut stream_started, &mut response_chunk, Some(&text), mode)?;
                                        status.begin_activity(TurnActivity::Responding);
                                    } else {
                                        reset_response(&mut renderer, &mut stream, &mut stream_started, &mut response_chunk);
                                        tool_flow.defer_aside(text);
                                        status.begin_activity(TurnActivity::Tools);
                                    }
                                    if let Err(error) = persist_tail(&persistence, &checkpoint.stable(), &mut persisted).await {
                                        save_failure = Some(error.to_string());
                                        cancellation = Some(false);
                                    }
                                }
                                Some(Progress::ToolBatchCommitted) => {
                                    if let Some((receipt, aside)) = tool_flow.complete_batch() {
                                        show_settled_tools(&mut renderer, &receipt, Some(&aside), mode)?;
                                        status.tool_activity = None;
                                    }
                                    let snapshot = checkpoint.stable();
                                    if let Some(view) = &mut transcript {
                                        view.refresh(&transcript_source(&snapshot));
                                    }
                                    if let Err(error) = persist_tail(&persistence, &snapshot, &mut persisted).await {
                                        save_failure = Some(error.to_string());
                                        cancellation = Some(false);
                                    }
                                }
                                Some(Progress::ToolStarted { id, name, input }) => {
                                    let bytes = serde_json::to_vec(&input).map_or(0, |data| data.len()).saturating_add(name.len());
                                    live_context.add_bytes(bytes, &mut status);
                                    running_tools = running_tools.saturating_add(1);
                                    status.tools_used = status.tools_used.saturating_add(1);
                                    retry_deadline = None;
                                    status.retry_notice = None;
                                    status.toast = None;
                                    if name == "Bash" { attached_since = None; }
                                    tool_flow.started(id, name, input);
                                    status.tool_activity = tool_flow.activity();
                                }
                                Some(Progress::ToolFinished { id, name, output, is_error, duration_ms }) => {
                                    live_context.add_bytes(output.len(), &mut status);
                                    running_tools = running_tools.saturating_sub(1);
                                    let failed = tool_flow.finished(&id, &name, output, is_error, duration_ms);
                                    status.tool_activity = if failed {
                                        Some("Tool failed".into())
                                    } else {
                                        tool_flow.activity()
                                    };
                                    status.toast = None;
                                }
                                Some(Progress::SubagentStarted { id, name, task }) => {
                                    status.subagents.push(crate::agent::agency::SubagentRun {
                                        id, name, task, current_tool: None, tokens: 0, elapsed_ms: 0,
                                        state: crate::agent::agency::SubagentRunState::Running,
                                    });
                                }
                                Some(Progress::SubagentUpdated { id, tool, tokens }) => {
                                    if let Some(run) = status.subagents.iter_mut().find(|run| run.id == id) {
                                        run.current_tool = tool;
                                        run.tokens = tokens;
                                    }
                                }
                                Some(Progress::SubagentFinished { id, success, tokens }) => {
                                    if let Some(run) = status.subagents.iter_mut().find(|run| run.id == id) {
                                        run.state = if success { crate::agent::agency::SubagentRunState::Completed } else { crate::agent::agency::SubagentRunState::Failed };
                                        run.current_tool = None;
                                        run.tokens = tokens;
                                    }
                                }
                                Some(Progress::SteeringApplied { messages: entries }) => {
                                    show_tool_receipt(&mut renderer, &tool_flow.take_receipt(), mode)?;
                                    status.tool_activity = None;
                                    for entry in &entries {
                                        remove_queued_prompt(&mut status, entry);
                                        renderer.finalize_styled(&format_user_turn(entry, renderer.size().0, &Theme::default(), mode))?;
                                    }
                                    status.queued = queue.len();
                                    queue.acknowledge();
                                    if let Err(error) = persist_tail(&persistence, &checkpoint.stable(), &mut persisted).await {
                                        save_failure = Some(error.to_string());
                                        cancellation = Some(false);
                                    }
                                }
                                Some(Progress::Usage { usage }) => {
                                    live_usage.snapshot(usage);
                                    live_usage.apply(&mut status, &base, started.elapsed());
                                }
                                Some(Progress::Done { .. }) => {
                                    live_usage.finish_request();
                                    live_usage.apply(&mut status, &base, started.elapsed());
                                }
                                _ => {},
                            }
                            dirty = true;
                        }
                        request = questions.recv() => {
                            if let Some(request) = request { question = Some(super::question_picker::Pending::new(request)); dirty = true; }
                        }
                        request = approvals.recv() => {
                            if let Some(request) = request {
                                // Confirmation has its own picker; it does not split a group.
                                approval = Some(super::approval_picker::Pending::new(request));
                                dirty = true;
                            }
                        }
                        event = events.next(), if !draining => {
                            let Some(event) = event else {
                                cancellation = Some(true);
                                continue;
                            };
                            let event = event?;
                            if let Some(pending) = &mut question {
                                if pending.in_chat() {
                                    match action(event, &mut editor, &mut renderer, &prompt_history) {
                                        Action::Submit(text) => {
                                            renderer.finalize_styled(&format_user_turn(&text, renderer.size().0, &Theme::default(), mode))?;
                                            if let Some(pending) = question.take() { pending.finish_chat(text); }
                                            status.toast = None;
                                        }
                                        Action::Interrupt | Action::Exit => { if let Some(pending) = question.take() { pending.finish(false); } }
                                        _ => {}
                                    }
                                } else if let Event::Resize(w, h) = event { renderer.resize(w.into(), h.into()); }
                                else if let Some(submit) = pending.answer(&event) { if let Some(pending) = question.take() { pending.finish(submit); } }
                                dirty = true;
                                continue;
                            }
                            if let Some(pending) = &mut approval {
                                if let Event::Resize(w, h) = event {
                                    renderer.resize(w.into(), h.into());
                                    pending.resized();
                                } else {
                                    let (width, height) = renderer.size();
                                    if let Some(decision) = pending.answer(&event, width.saturating_sub(1), height.saturating_sub(1).max(1)) {
                                        if let Some(pending) = approval.take() { pending.finish(decision); }
                                    }
                                }
                                dirty = true;
                                continue;
                            }
                            if status.bypass_confirmation {
                                if let Some(confirmed) = super::bypass_picker::answer(&event, &mut status.bypass_selected_yes) {
                                    status.bypass_confirmation = false;
                                    if confirmed {
                                        // Apply at once: tools that have not run yet must
                                        // skip their prompts instead of waiting for turn end.
                                        permission_handle.set_mode(crate::perm::Mode::Bypass);
                                        status.permission = commands::permission_label(crate::perm::Mode::Bypass).into();
                                        status.toast = None;
                                    }
                                }
                                if matches!(event, Event::Key(_)) { dirty = true; continue; }
                            }
                            if let Some(view) = &mut transcript {
                                if let Event::Resize(w, h) = event { renderer.resize(w.into(), h.into()); }
                                let (width, height) = renderer.size();
                                if view.key(&event, width.saturating_sub(1), height) {
                                    transcript = None;
                                }
                                dirty = true;
                                continue;
                            }
                            // Only the already approved running process can be
                            // moved. Do not send text/steering or alter the editor.
                            if background_shortcut(&event) && foreground.send_to_background() {
                                status.can_background = false;
                                dirty = true;
                                continue;
                            }
                            match action(event, &mut editor, &mut renderer, &prompt_history) {
                                Action::ScrollLines(rows) => renderer.scroll_lines(rows),
                                Action::ScrollPage(pages) => renderer.scroll_page(pages),
                                Action::ScrollBottom => renderer.scroll_to_bottom(),
                                Action::Exit => {
                                    cancellation = Some(true);
                                }
                                Action::Interrupt => {
                                    cancellation = Some(false);
                                }
                                Action::Submit(prompt) => {
                                    if is_slash_command(&prompt, &[]) || crate::memory::remember_request(&prompt).is_some() {
                                        // A command typed mid-turn must never reach the
                                        // model as steering text; it waits for the turn
                                        // to finish and runs on its own.
                                        deferred_commands.push(prompt);
                                    } else {
                                        status.queued_prompts.push(prompt.clone());
                                        queue.push_with_image(prompt, editor.take_image());
                                        status.queued = queue.len();
                                    }
                                }
                                Action::PasteImage => {
                                    stage_clipboard_image(&mut editor, &mut status).await;
                                }
                                Action::Transcript => {
                                    let mut view = Transcript::new(&transcript_source(&checkpoint.stable()));
                                    local_shell_results.add_to(&mut view, &persistence);
                                    transcript = Some(view);
                                }
                                Action::Todos => {
                                    let w = renderer.size().0.saturating_sub(1).max(20);
                                    renderer.finalize_card(&commands::todos_card(&messages, w))?;
                                }
                                Action::SearchHistory => {
                                    let w = renderer.size().0.saturating_sub(1).max(20);
                                    renderer.finalize_card(&commands::history_card(editor.history(), editor.text(), w))?;
                                }
                                Action::CyclePermission => {
                                    let next = commands::next_permission_mode(permission_handle.mode());
                                    if next == crate::perm::Mode::Bypass {
                                        status.bypass_confirmation = true;
                                        status.bypass_selected_yes = false;
                                    } else {
                                        permission_handle.set_mode(next);
                                        status.permission = commands::permission_label(next).into();
                                        status.toast = None;
                                    }
                                }
                                Action::Rewind | Action::Complete => {
                                    status.toast = Some("Wait for the current turn to finish or cancel it first.".into());
                                }
                                _ => {},
                            }
                            dirty = true;
                        }
                        () = background.changed(), if !draining => {
                            if local_shell_results.publish(&mut renderer, background.take(), mode)? {
                                if let Some(view) = &mut transcript {
                                    local_shell_results.add_to(view, &persistence);
                                }
                                dirty = true;
                            }
                        }
                        _ = frames.tick(), if dirty || status.busy => {
                            if shutdown.requested() { continue; }
                            update_copy_notice(&mut renderer, &mut status, &mut copy_deadline)?;
                            status.background_jobs = foreground.running_background_count();
                            let attached = approval.is_none()
                                && question.is_none()
                                && transcript.is_none()
                                && !status.bypass_confirmation
                                && foreground.is_running();
                            if attached {
                                let since = attached_since.get_or_insert_with(Instant::now);
                                status.can_background = since.elapsed() >= Duration::from_secs(2);
                            } else {
                                attached_since = None;
                                status.can_background = false;
                            }
                            // tmux does not always deliver a resize when a client
                            // reattaches, so a resumed session would keep painting
                            // into stale geometry and the live turn stayed invisible.
                            if let Ok((width, height)) = crossterm::terminal::size() {
                                let (width, height) = (usize::from(width.max(1)), usize::from(height.max(1)));
                                if (width, height) != renderer.size() {
                                    renderer.resize(width, height);
                                }
                            }
                            status.elapsed_secs = started.elapsed().as_secs();
                            status.elapsed_millis = started.elapsed().as_millis().min(u128::from(u64::MAX)) as u64;
                            if let Some((deadline, attempt, max_attempts)) = retry_deadline {
                                status.retry_notice = Some(retry_label(deadline, attempt, max_attempts));
                            }
                            if let Some(pending) = question.as_ref().filter(|pending| !pending.in_chat()) {
                                let (width, height) = renderer.size();
                                renderer.paint_styled(&pending.frame(width.saturating_sub(1), height.saturating_sub(1).max(1), mode))?;
                            } else if let Some(view) = transcript.as_mut().filter(|_| question.is_none() && approval.is_none() && !status.bypass_confirmation) {
                                let (width, height) = renderer.size();
                                renderer.paint_styled(&view.frame(width.saturating_sub(1), height, mode))?;
                            } else {
                                backfill_history(&mut renderer, &messages, &mut replay_start, mode);
                                let is_draft = !response_chunk.trim().is_empty();
                                let draft_receipt = is_draft.then(|| super::tool_card::compact_summary(
                                    tool_flow.preview_summary(), renderer.size().0.saturating_sub(1), &Theme::default(), mode,
                                )).flatten();
                                renderer.set_draft_receipt(draft_receipt);
                                let preview = (!is_draft).then(|| tool_flow.preview(attached, status.elapsed_millis, |text| preview_client.redact_preview(text)));
                                paint(&mut renderer, &editor, &status, &mut stream, &mut stream_started, preview, approval.as_ref(), mode)?;
                            }
                            dirty = false;
                        }
                    }
                }
                drop(run);
                if let Some(interrupted) = recovery {
                    let recovered = if interrupted && shutdown.requested() {
                        checkpoint.terminated(&partial)
                    } else if interrupted {
                        checkpoint.interrupted(&partial)
                    } else {
                        checkpoint.failed(&partial)
                    };
                    if let Err(error) = persist_tail(&persistence, &recovered, &mut persisted).await
                    {
                        if shutdown.requested() {
                            return Err(error);
                        }
                        // A keyboard interruption still leaves the chat open.
                        status.toast = Some(format!("Couldn't save the session: {error}"));
                    }
                    messages = recovered;
                    if let Some(view) = &mut transcript {
                        view.refresh(&transcript_source(&messages));
                    }
                }
                super::statusbar::update_context(&mut status, agent, &messages);
                if save_compaction_checkpoint(
                    agent,
                    &persistence,
                    &messages[..persisted.min(messages.len())],
                )
                .await
                .is_err()
                {
                    status.toast =
                        Some("Couldn't save compacted context. Full history is intact.".into());
                }
                if let Some(error) = save_failure {
                    let notice = if persisted < messages.len() {
                        format!("Turn stopped: couldn't save the session ({error}). Use /export to keep a copy before exiting.")
                    } else {
                        format!("Turn stopped after a session write error ({error}). The interrupted turn was saved.")
                    };
                    finalize_service_notice(&mut renderer, &notice)?;
                    status.toast = Some(notice);
                }
                if exit_after_turn || shutdown.requested() {
                    return Ok(());
                }
            }
            other @ (Action::Rewind
            | Action::Todos
            | Action::CyclePermission
            | Action::Complete
            | Action::SearchHistory) => {
                exit_armed = false;
                handle_aux_action(
                    &other,
                    &mut renderer,
                    &mut editor,
                    agent,
                    &mut messages,
                    &mut status,
                )
                .await?;
                super::statusbar::update_context(&mut status, agent, &messages);
            }
            Action::None => {}
            _ => exit_armed = false,
        }
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod completion_tests {
    use super::*;
    #[test]
    fn completed_turns_get_a_compact_receipt_even_at_zero_seconds() {
        assert_eq!(
            completion_line(Duration::ZERO, 80, ColorMode::None).as_deref(),
            Some("  Completed · 0s")
        );
        assert_eq!(
            completion_line(Duration::from_secs(2), 80, ColorMode::None).as_deref(),
            Some("  Completed · 2s")
        );
        let note = completion_line(Duration::from_secs(3725), 80, ColorMode::TrueColor).unwrap();
        assert_eq!(widgets::unstyled(&note), "  Completed · 1h 2m 5s");
        assert!(!note.contains("UTC"));
        assert!(!note.contains('↓'));
        assert!(completion_line(Duration::ZERO, 0, ColorMode::None).is_none());
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod display_regressions {
    use super::*;
    #[test]
    fn leading_blank_stream_chunks_do_not_detach_the_assistant_marker() {
        for mode in [ColorMode::None, ColorMode::TrueColor] {
            let mut stream = super::super::markdown::Markdown::new();
            stream.push("\n\n\n\n");
            let stable = stream.drain_stable(80, &Theme::default(), mode, 1);
            assert!(decorate_assistant_rows(stable, false, &Theme::default(), mode).is_empty());
            assert!(assistant_rows(&stream, 80, &Theme::default(), mode, false).is_empty());
            stream.push("Starting researchers.");
            let rows = assistant_rows(&stream, 80, &Theme::default(), mode, false);
            let visible: Vec<_> = rows.iter().map(|row| widgets::unstyled(row)).collect();
            assert!(visible[0].starts_with("✿ Starting") || visible[0].starts_with("* Starting"));
            let final_rows = format_assistant_turn(&mut stream, false, 80, &Theme::default(), mode);
            let first = widgets::unstyled(&final_rows[0]);
            assert!(first.starts_with("✿ Starting") || first.starts_with("* Starting"));
        }
    }

    #[test]
    fn new_turn_resets_its_live_tokens_immediately_but_keeps_session_total() {
        let mut status = Status {
            input: 100,
            output: 13337,
            turn_output: 13291,
            turn_output_estimated: true,
            elapsed_secs: 42,
            elapsed_millis: 42000,
            tokens_per_second: Some(12.0),
            output_estimated: true,
            ..Status::default()
        };
        start_turn_status(&mut status);
        assert!(status.busy);
        assert_eq!(status.turn_output, 0);
        assert!(!status.turn_output_estimated);
        assert!(status.output_estimated);
        assert_eq!(status.elapsed_secs, 0);
        assert_eq!(status.elapsed_millis, 0);
        assert_eq!(status.tokens_per_second, None);
        assert_eq!((status.input, status.output), (100, 13337));
        assert_eq!(status.activity_label().as_deref(), Some("Thinking…"));
        status.elapsed_millis = 11_000;
        assert_eq!(status.activity_label().as_deref(), Some("Still thinking…"));
        status.compacting = true;
        assert_eq!(
            status.activity_label().as_deref(),
            Some("Compacting context…")
        );
        status.retry_notice = Some("Reconnecting… · 1/3 · 4s".into());
        assert_eq!(
            status.activity_label().as_deref(),
            Some("Reconnecting… · 1/3 · 4s")
        );
        assert_eq!((status.input, status.output), (100, 13337));
        status.compacting = false;
        status.retry_notice = None;
        status.begin_activity(TurnActivity::Thinking);
        assert_eq!(status.activity_label().as_deref(), Some("Thinking…"));
        status.begin_activity(TurnActivity::Responding);
        assert_eq!(status.activity_label().as_deref(), Some("Responding…"));
    }

    #[test]
    fn live_output_estimate_is_independent_of_previous_turns() {
        let base = Status {
            output: 100,
            output_estimated: true,
            ..Status::default()
        };
        let mut status = base.clone();
        let mut live = LiveUsage::default();
        live.add_text("Draft");
        live.apply(&mut status, &base, Duration::from_secs(2));
        assert_eq!(status.turn_output, 2);
        assert!(status.turn_output_estimated);
        assert!(status.output_estimated);

        live.snapshot(Usage {
            output_tokens: 7,
            ..Usage::default()
        });
        live.apply(&mut status, &base, Duration::from_secs(2));
        assert_eq!((status.turn_output, status.output), (7, 107));
        assert!(!status.turn_output_estimated);
        assert!(status.output_estimated);
    }

    #[test]
    fn interruption_uses_warm_transcript_tone_without_a_backplate() {
        let theme = Theme::default();
        let mode = ColorMode::TrueColor;
        let rows = interruption_rows(&theme, mode);
        let chrome = theme.transcript_chrome();
        assert!(rows[0].starts_with(&theme::foreground(chrome.accent, mode)));
        assert!(rows[0].contains(&theme::foreground(chrome.muted, mode)));
        assert!(widgets::unstyled(&rows[0]).contains("Completed actions were not undone"));
        assert!(!rows[0].contains("\x1b[48;"));
    }

    #[test]
    fn copied_notice_expires_without_changing_other_toasts() {
        let mut renderer = Renderer::new(io::stdout(), 80, 24, ColorMode::None, false);
        let mut status = Status {
            copied_chars: Some(12),
            toast: Some("Another notification".into()),
            ..Status::default()
        };
        let mut deadline = Some(Instant::now() - Duration::from_millis(1));
        assert!(update_copy_notice(&mut renderer, &mut status, &mut deadline).unwrap());
        assert_eq!(status.copied_chars, None);
        assert_eq!(status.toast.as_deref(), Some("Another notification"));
        assert!(!update_copy_notice(&mut renderer, &mut status, &mut deadline).unwrap());
    }
}
