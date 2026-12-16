//! Provider switching, styled like `/effort`: existing profiles first, then a
//! guided "add new" flow (base URL, protocol, auth method, model, token).
use super::{
    picker,
    render::{Frame, Renderer},
};
use crate::{
    config::{Protocol, Provider, ProviderAuth},
    credentials::Secret,
    theme::{ColorMode, Theme},
};
use crossterm::event::{Event, EventStream, KeyCode, KeyEventKind, KeyModifiers};
use futures_util::StreamExt;
use std::io;

/// Masked placeholder shown instead of a stored credential.
const HIDDEN: &str = "••••••••";

/// One row of the provider menu.
#[derive(Debug, Clone, PartialEq)]
pub enum Row {
    /// Start the guided flow for a brand-new endpoint.
    AddNew,
    /// Switch to a saved profile.
    Existing(Provider),
}

/// How the token is sent on the wire.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Auth {
    /// `x-api-key`, used by Anthropic-style endpoints.
    ApiKey,
    /// `Authorization: Bearer`, used by OpenAI-compatible endpoints.
    Bearer,
}

impl Auth {
    /// Label for the picker.
    pub fn label(self) -> &'static str {
        match self {
            Self::ApiKey => "API key (x-api-key)",
            Self::Bearer => "Bearer token (Authorization)",
        }
    }
    fn configuration(self) -> ProviderAuth {
        match self {
            Self::ApiKey => ProviderAuth::ApiKey,
            Self::Bearer => ProviderAuth::Bearer,
        }
    }
    /// Environment variable that will hold the secret.
    pub fn key_env(self, name: &str) -> String {
        let slug: String = name
            .chars()
            .map(|c| {
                if c.is_ascii_alphanumeric() {
                    c.to_ascii_uppercase()
                } else {
                    '_'
                }
            })
            .collect();
        format!("{}_API_KEY", slug.trim_matches('_'))
    }
}

/// Result of the guided flow.
#[derive(Debug, Clone)]
pub struct Created {
    /// Profile ready to activate and save.
    pub profile: Provider,
    /// Secret to store in the private credential file.
    pub token: Secret,
}

fn protocol_label(protocol: Protocol) -> &'static str {
    match protocol {
        Protocol::Anthropic => "Messages",
        Protocol::OpenaiChat => "Chat",
        Protocol::OpenaiResponses => "Responses",
    }
}

fn auth_label(profile: &Provider) -> &'static str {
    if profile.api_key_env.is_empty() {
        return "no key";
    }
    match profile.auth {
        Some(ProviderAuth::ApiKey) => "x-api-key",
        Some(ProviderAuth::Bearer) => "Bearer",
        None if profile.protocol == Protocol::Anthropic => "x-api-key",
        None => "Bearer",
    }
}

/// Menu rows: adding a profile is always the first option.
pub fn rows(
    profiles: &[Provider],
    active: &str,
    selected: usize,
    width: usize,
    height: usize,
    mode: ColorMode,
) -> Vec<String> {
    let theme = Theme::default();
    let mut out = Vec::new();
    if height >= 3 {
        out.push(picker::sheet_title(
            "Providers",
            &format!("Profiles: {}", profiles.len()),
            width,
            &theme,
            mode,
        ));
    }
    let spacing = height >= 8;
    if spacing {
        out.push(String::new());
    }
    let entries = profiles.len() + 1;
    let selected = selected.min(entries - 1);
    let show_detail = height >= 6;
    let capacity = height
        .saturating_sub(
            out.len() + usize::from(height >= 2) + usize::from(show_detail) + usize::from(spacing),
        )
        .max(1);
    let start = picker::centered_start(selected, entries, capacity);
    for index in start..(start + capacity).min(entries) {
        let profile = index.checked_sub(1).and_then(|i| profiles.get(i));
        let label = profile.map_or_else(
            || "Add provider".to_owned(),
            |p| super::plain(&p.name).replace('\n', " "),
        );
        let badge = match profile {
            Some(p) if p.name == active => "active",
            Some(p) => protocol_label(p.protocol),
            None => "new",
        };
        out.push(picker::entry(
            index == selected,
            &label,
            badge,
            width,
            &theme,
            mode,
        ));
    }
    if show_detail {
        let detail = selected
            .checked_sub(1)
            .and_then(|i| profiles.get(i))
            .map_or_else(
                || "API endpoint, model, and private token entry".to_owned(),
                |profile| {
                    let identity = format!(
                        "{} · {}",
                        protocol_label(profile.protocol),
                        auth_label(profile)
                    );
                    let room = width.saturating_sub(identity.chars().count() + 6);
                    if room < 12 {
                        identity
                    } else {
                        format!(
                            "{identity} · {}",
                            picker::middle_clip(&super::plain(&profile.base_url), room)
                        )
                    }
                },
            );
        out.push(picker::text(
            &format!("   {detail}"),
            width,
            picker::note_color(&theme),
            mode,
        ));
    }
    if spacing {
        out.push(String::new());
    }
    if height >= 2 {
        out.push(picker::keys(
            "↑↓ Choose   Enter Apply   Esc Close",
            "↑↓ · Enter · Esc",
            width,
            &theme,
            mode,
        ));
    }
    out
}

#[derive(Clone, Copy)]
struct Field<'a> {
    title: &'a str,
    hint: &'a str,
    placeholder: &'a str,
    step: &'a str,
}

fn field_frame(
    field: Field<'_>,
    value: &str,
    error: Option<&str>,
    width: usize,
    height: usize,
    mode: ColorMode,
) -> Frame {
    let theme = Theme::default();
    let mut lines = Vec::new();
    if height >= 3 {
        lines.push(picker::sheet_title(
            field.title,
            field.step,
            width,
            &theme,
            mode,
        ));
    }
    if height >= 6 {
        lines.push(String::new());
    }
    let field_row = lines.len();
    let (value, caret) = picker::field_value(value, field.placeholder, width, &theme, mode);
    lines.push(value);
    if height >= 4 {
        let (detail, color) = error.map_or((field.hint, picker::note_color(&theme)), |error| {
            (error, theme.error)
        });
        lines.push(picker::text(&format!("   {detail}"), width, color, mode));
    }
    if height >= 6 {
        lines.push(String::new());
    }
    if height >= 2 {
        lines.push(picker::keys(
            "Enter Next   Esc Cancel",
            "Enter · Esc",
            width,
            &theme,
            mode,
        ));
    }
    Frame {
        lines,
        cursor: Some((field_row, caret)),
    }
}

// Bracketed paste must stay a single line and respect the same byte limits as typing.
fn paste_field(value: &mut String, text: &str, limit: usize) {
    let text = text
        .trim()
        .chars()
        .filter(|c| !c.is_control())
        .collect::<String>();
    for c in text.chars() {
        if value.len() + c.len_utf8() > limit {
            break;
        }
        value.push(c);
    }
}

/// Read one line of text with a caret, returning `None` when cancelled.
async fn read_value(
    renderer: &mut Renderer<io::Stdout>,
    events: &mut EventStream,
    field: Field<'_>,
    validate: impl Fn(&str) -> Result<(), String>,
) -> io::Result<Option<String>> {
    let mut value = String::new();
    let mut error: Option<String> = None;
    loop {
        let (width, height) = renderer.size();
        renderer.paint_styled(&field_frame(
            field,
            &value,
            error.as_deref(),
            width.saturating_sub(1),
            height,
            renderer.color_mode(),
        ))?;
        match events.next().await {
            Some(Ok(Event::Key(key))) if key.kind != KeyEventKind::Release => match key.code {
                KeyCode::Esc => return Ok(None),
                KeyCode::Enter => match validate(value.trim()) {
                    Ok(()) => return Ok(Some(value.trim().to_owned())),
                    Err(reason) => error = Some(reason),
                },
                KeyCode::Backspace => {
                    value.pop();
                    error = None;
                }
                KeyCode::Char('u') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                    value.clear();
                    error = None;
                }
                KeyCode::Char('c') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                    return Ok(None)
                }
                KeyCode::Char(c)
                    if !key.modifiers.contains(KeyModifiers::CONTROL)
                        && !key.modifiers.contains(KeyModifiers::ALT) =>
                {
                    if value.len() + c.len_utf8() <= 512 {
                        value.push(c);
                    }
                    error = None;
                }
                _ => {}
            },
            Some(Ok(Event::Paste(text))) => {
                paste_field(&mut value, &text, 512);
                error = None;
            }
            Some(Ok(Event::Resize(w, h))) => renderer.resize(w.into(), h.into()),
            Some(Err(error)) => return Err(error),
            None => return Ok(None),
            _ => {}
        }
    }
}

/// Read a secret without echoing it beyond a fixed mask.
pub(super) async fn read_secret(
    renderer: &mut Renderer<io::Stdout>,
    events: &mut EventStream,
    title: &str,
    key_env: &str,
) -> io::Result<Option<Secret>> {
    read_secret_at(renderer, events, title, key_env, "").await
}

async fn read_secret_at(
    renderer: &mut Renderer<io::Stdout>,
    events: &mut EventStream,
    title: &str,
    key_env: &str,
    step: &str,
) -> io::Result<Option<Secret>> {
    let hint = format!("Private storage · {key_env}");
    let field = Field {
        title,
        hint: &hint,
        placeholder: "Paste token",
        step,
    };
    let mut secret = String::new();
    loop {
        // Empty means empty; once typed, the mask reveals no length.
        let masked = if secret.is_empty() { "" } else { HIDDEN };
        let (width, height) = renderer.size();
        renderer.paint_styled(&field_frame(
            field,
            masked,
            None,
            width.saturating_sub(1),
            height,
            renderer.color_mode(),
        ))?;
        match events.next().await {
            Some(Ok(Event::Key(key))) if key.kind != KeyEventKind::Release => match key.code {
                KeyCode::Esc => return Ok(None),
                KeyCode::Enter if !secret.trim().is_empty() => {
                    return Ok(Some(Secret::new(secret.trim().to_owned())))
                }
                KeyCode::Enter => {}
                KeyCode::Backspace => {
                    secret.pop();
                }
                KeyCode::Char('c') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                    return Ok(None)
                }
                KeyCode::Char(c)
                    if !key.modifiers.contains(KeyModifiers::CONTROL)
                        && !key.modifiers.contains(KeyModifiers::ALT)
                        && secret.len() + c.len_utf8() <= 8192 =>
                {
                    secret.push(c);
                }
                _ => {}
            },
            Some(Ok(Event::Paste(text))) => paste_field(&mut secret, &text, 8192),
            Some(Ok(Event::Resize(w, h))) => renderer.resize(w.into(), h.into()),
            Some(Err(error)) => return Err(error),
            None => return Ok(None),
            _ => {}
        }
    }
}

/// Pick an existing provider or walk through adding a new one.
pub async fn select(
    renderer: &mut Renderer<io::Stdout>,
    events: &mut EventStream,
    profiles: &[Provider],
    active: &str,
) -> io::Result<Option<Choice>> {
    let mut selected = 0usize;
    let entries = profiles.len() + 1;
    loop {
        let (width, height) = renderer.size();
        renderer.paint_styled(&Frame {
            lines: rows(
                profiles,
                active,
                selected,
                width.saturating_sub(1),
                picker::settings_height(height),
                renderer.color_mode(),
            ),
            cursor: None,
        })?;
        match events.next().await {
            Some(Ok(Event::Key(key))) if key.kind != KeyEventKind::Release => match key.code {
                KeyCode::Esc => return Ok(None),
                KeyCode::Char('c') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                    return Ok(None)
                }
                KeyCode::Up => selected = (selected + entries - 1) % entries,
                KeyCode::Down => selected = (selected + 1) % entries,
                KeyCode::Enter => {
                    if selected == 0 {
                        return match add_new(renderer, events, profiles).await? {
                            Some(created) => Ok(Some(Choice::Created(created))),
                            // Cancelling the wizard returns to the list, not out.
                            None => continue,
                        };
                    }
                    return Ok(Some(Choice::Existing(profiles[selected - 1].clone())));
                }
                _ => {}
            },
            Some(Ok(Event::Resize(w, h))) => renderer.resize(w.into(), h.into()),
            Some(Err(error)) => return Err(error),
            None => return Ok(None),
            _ => {}
        }
    }
}

/// Outcome of the provider picker.
#[derive(Debug, Clone)]
pub enum Choice {
    /// Activate an already saved profile.
    Existing(Provider),
    /// Save and activate a freshly created profile.
    Created(Created),
}

/// Switching can either send this conversation to another provider, or start
/// with no previous messages. Never move history on the default action.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum ChatScope {
    NewChat,
    KeepChat,
    Cancel,
}

const CHAT_SCOPES: [(ChatScope, &str); 3] = [
    (ChatScope::NewChat, "Start new chat"),
    (ChatScope::KeepChat, "Continue and share this chat"),
    (ChatScope::Cancel, "Cancel switch"),
];
const DEFAULT_CHAT_SCOPE: usize = 2;

/// Reopening a chat is local; confirm only before sending it to a new destination.
pub(super) async fn confirm_resume_history(
    renderer: &mut Renderer<io::Stdout>,
    events: &mut EventStream,
    target: &str,
) -> io::Result<bool> {
    let target = super::plain(target).replace('\n', " ");
    let answer = pick_option(
        renderer,
        events,
        OptionSheet {
            title: "Share saved chat with this provider?",
            detail: &target,
            note: Some("The original recipient is different or unknown. Continuing sends previous messages and tool results."),
        },
        &[(true, "Continue and share this chat"), (false, "Go back without sending")],
        1,
    )
    .await?;
    Ok(answer.unwrap_or(false))
}

pub(super) async fn choose_chat_scope(
    renderer: &mut Renderer<io::Stdout>,
    events: &mut EventStream,
    target: &str,
    queued: bool,
) -> io::Result<ChatScope> {
    let note = if queued {
        "Continuing sends previous messages, tool results and queued prompts."
    } else {
        "Continuing sends previous messages and tool results to the new provider."
    };
    let target = super::plain(target).replace('\n', " ");
    let result = pick_option(
        renderer,
        events,
        OptionSheet {
            title: "Share this chat with a new provider?",
            detail: &target,
            note: Some(note),
        },
        &CHAT_SCOPES,
        DEFAULT_CHAT_SCOPE,
    )
    .await?;
    Ok(result.unwrap_or(ChatScope::Cancel))
}

/// Enter an exact endpoint model ID without a speculative default.
pub(super) async fn read_model(
    renderer: &mut Renderer<io::Stdout>,
    events: &mut EventStream,
) -> io::Result<Option<String>> {
    read_model_at(renderer, events, "").await
}

async fn read_model_at(
    renderer: &mut Renderer<io::Stdout>,
    events: &mut EventStream,
    step: &str,
) -> io::Result<Option<String>> {
    read_value(
        renderer,
        events,
        Field {
            title: "Model ID",
            hint: "Exact ID from your provider",
            placeholder: "Enter model ID",
            step,
        },
        |value| {
            if value.is_empty() || value.chars().any(char::is_control) {
                Err("Enter a model ID".into())
            } else {
                Ok(())
            }
        },
    )
    .await
}

/// Guided flow: enter the endpoint and model, choose the wire protocol and auth.
pub async fn add_new(
    renderer: &mut Renderer<io::Stdout>,
    events: &mut EventStream,
    profiles: &[Provider],
) -> io::Result<Option<Created>> {
    let Some(base_url) = read_value(
        renderer,
        events,
        Field {
            title: "Provider base URL",
            hint: "Example: https://api.openai.com/v1",
            placeholder: "Enter API endpoint",
            step: "Step 1 / 5",
        },
        |input| {
            crate::provider::transport::parse_base_url(input)
                .map(|_| ())
                .map_err(|_| "Enter an HTTP(S) URL without credentials or query parameters".into())
        },
    )
    .await?
    else {
        return Ok(None);
    };
    let base_url = base_url.trim_end_matches('/').to_owned();
    let Some(protocol) = pick_option(
        renderer,
        events,
        OptionSheet {
            title: "API protocol",
            detail: "Step 2 / 5",
            note: None,
        },
        &[
            (Protocol::Anthropic, "Anthropic Messages"),
            (Protocol::OpenaiChat, "OpenAI Chat Completions"),
            (Protocol::OpenaiResponses, "OpenAI Responses"),
        ],
        usize::from(!base_url.contains("api.anthropic.com")),
    )
    .await?
    else {
        return Ok(None);
    };
    let Some(auth) = pick_option(
        renderer,
        events,
        OptionSheet {
            title: "Authentication",
            detail: "Step 3 / 5",
            note: None,
        },
        &[
            (Auth::ApiKey, Auth::ApiKey.label()),
            (Auth::Bearer, Auth::Bearer.label()),
        ],
        usize::from(protocol != Protocol::Anthropic),
    )
    .await?
    else {
        return Ok(None);
    };
    let Some(model) = read_model_at(renderer, events, "Step 4 / 5").await? else {
        return Ok(None);
    };
    let home = crate::platform::home_dir()
        .ok_or_else(|| io::Error::other("home directory is required"))?;
    let name = unique_provider_name(&base_url, profiles, |key_env| {
        std::env::var_os(key_env).is_some()
            || home
                .join(".gitcode/credentials")
                .join(key_env)
                .symlink_metadata()
                .is_ok()
    });
    let key_env = auth.key_env(&name);
    let Some(token) =
        read_secret_at(renderer, events, "Access token", &key_env, "Step 5 / 5").await?
    else {
        return Ok(None);
    };
    Ok(Some(Created {
        profile: Provider {
            name,
            base_url,
            protocol,
            auth: Some(auth.configuration()),
            model: Some(model),
            api_key_env: key_env,
            prompt_cache: protocol == Protocol::Anthropic || protocol == Protocol::OpenaiResponses,
            ..Provider::default()
        },
        token,
    }))
}

struct OptionSheet<'a> {
    title: &'a str,
    detail: &'a str,
    note: Option<&'a str>,
}

async fn pick_option<T: Copy>(
    renderer: &mut Renderer<io::Stdout>,
    events: &mut EventStream,
    sheet: OptionSheet<'_>,
    options: &[(T, &str)],
    mut selected: usize,
) -> io::Result<Option<T>> {
    loop {
        let theme = Theme::default();
        let (width, height) = renderer.size();
        let height = picker::settings_height(height);
        let width = width.saturating_sub(1).max(1);
        let mode = renderer.color_mode();
        let mut lines = Vec::new();
        if height >= 3 {
            lines.push(picker::sheet_title(
                sheet.title,
                sheet.detail,
                width,
                &theme,
                mode,
            ));
        }
        if height >= 5 {
            if let Some(note) = sheet.note {
                lines.push(picker::text(
                    &format!("   {note}"),
                    width,
                    picker::note_color(&theme),
                    mode,
                ));
            }
        }
        let spacing = height >= 6 + usize::from(sheet.note.is_some());
        if spacing {
            lines.push(String::new());
        }
        let count = height
            .saturating_sub(lines.len() + usize::from(height >= 2) + usize::from(spacing))
            .max(1);
        let start = picker::centered_start(selected, options.len(), count);
        for (index, (_, label)) in options.iter().enumerate().skip(start).take(count) {
            lines.push(picker::entry(
                index == selected,
                label,
                "",
                width,
                &theme,
                mode,
            ));
        }
        if spacing {
            lines.push(String::new());
        }
        if height >= 2 {
            lines.push(picker::keys(
                "↑↓ Choose   Enter Next   Esc Cancel",
                "↑↓ · Enter · Esc",
                width,
                &theme,
                mode,
            ));
        }
        renderer.paint_styled(&Frame {
            lines,
            cursor: None,
        })?;
        match events.next().await {
            Some(Ok(Event::Key(key))) if key.kind != KeyEventKind::Release => match key.code {
                KeyCode::Esc => return Ok(None),
                KeyCode::Char('c') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                    return Ok(None)
                }
                KeyCode::Up => selected = (selected + options.len() - 1) % options.len(),
                KeyCode::Down => selected = (selected + 1) % options.len(),
                KeyCode::Enter => return Ok(Some(options[selected].0)),
                _ => {}
            },
            Some(Ok(Event::Resize(w, h))) => renderer.resize(w.into(), h.into()),
            Some(Err(error)) => return Err(error),
            None => return Ok(None),
            _ => {}
        }
    }
}

fn unique_provider_name(
    url: &str,
    profiles: &[Provider],
    credential_reserved: impl Fn(&str) -> bool,
) -> String {
    let base = host_name(url).chars().take(55).collect::<String>();
    let mut offset = 1;
    loop {
        let candidate = if offset == 1 {
            base.clone()
        } else {
            format!("{base}-{offset}")
        };
        let key_env = Auth::ApiKey.key_env(&candidate);
        if !credential_reserved(&key_env)
            && profiles
                .iter()
                .all(|profile| profile.name != candidate && profile.api_key_env != key_env)
        {
            return candidate;
        }
        offset += 1;
    }
}

/// Turn a URL into a short, stable profile name.
pub fn host_name(base_url: &str) -> String {
    crate::provider::transport::parse_base_url(base_url)
        .ok()
        .and_then(|url| {
            url.host_str()
                .map(|host| host.trim_start_matches("www.").chars().take(64).collect())
        })
        .unwrap_or_else(|| "custom".into())
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;
    use unicode_width::UnicodeWidthStr;

    fn profile(name: &str, url: &str) -> Provider {
        Provider {
            name: name.into(),
            base_url: url.into(),
            ..Provider::default()
        }
    }

    #[test]
    fn scope_selection_defaults_to_canceling_not_sharing_or_discarding() {
        assert_eq!(CHAT_SCOPES[DEFAULT_CHAT_SCOPE].0, ChatScope::Cancel);
    }

    #[test]
    fn paste_url_and_secret_are_single_line_and_bounded() {
        let mut url = String::new();
        paste_field(&mut url, "https://example.com/v1\n", 512);
        assert_eq!(url, "https://example.com/v1");
        let mut secret = String::new();
        paste_field(&mut secret, "token\n\x1b[31m", 8192);
        assert_eq!(secret, "token[31m");
        let mut limited = String::new();
        paste_field(&mut limited, "яяя", 5);
        assert_eq!(limited, "яя");
    }

    #[test]
    fn add_new_is_always_the_first_row() {
        let profiles = vec![profile("openai", "https://api.openai.com/v1")];
        let lines = rows(&profiles, "openai", 0, 80, 18, ColorMode::None);
        let text = lines.join("\n");
        assert!(text.contains("Add provider"));
        let add = lines.iter().position(|l| l.contains("Add")).unwrap();
        let existing = lines.iter().position(|l| l.contains("openai")).unwrap();
        assert!(add < existing);
        assert!(text.contains("active"));
        assert!(lines.iter().all(|line| line.width() <= 80));
    }

    #[test]
    fn menu_fits_and_keeps_selection_visible() {
        let profiles: Vec<_> = (0..12)
            .map(|i| profile(&format!("p{i}"), "https://example.com/v1"))
            .collect();
        for height in [8, 12, 20] {
            for selected in 0..profiles.len() + 1 {
                let lines = rows(&profiles, "p0", selected, 70, height, ColorMode::None);
                assert!(lines.len() <= height);
                assert!(lines.iter().any(|line| line.contains("Enter Apply")));
            }
        }
    }

    #[test]
    fn short_menu_keeps_selected_profile_and_shows_actual_auth() {
        let mut profile = profile(
            "очень-длинный-профиль-with-port-9000",
            "https://example.com/v1",
        );
        profile.auth = Some(ProviderAuth::Bearer);
        let out = rows(
            std::slice::from_ref(&profile),
            &profile.name,
            1,
            28,
            7,
            ColorMode::None,
        );
        assert!(out
            .iter()
            .any(|line| line.contains("9000") && line.contains("active")));
        assert!(out.iter().any(|line| line.contains("Messages · Bearer")));
        assert!(out
            .iter()
            .any(|line| line.contains("Enter") && line.contains("Esc")));
        assert!(out.iter().all(|line| line.width() <= 28));
        assert!(
            rows(&[profile.clone()], &profile.name, 1, 28, 2, ColorMode::None)[0].contains("9000")
        );
    }

    #[test]
    fn provider_form_separates_hint_value_error_and_caret() {
        let field = Field {
            title: "Provider base URL",
            hint: "Example: https://example.com/v1",
            placeholder: "Enter API endpoint",
            step: "Step 1 / 5",
        };
        let empty = field_frame(field, "", None, 78, 20, ColorMode::None);
        assert!(empty.lines[0].contains("Step 1 / 5"));
        assert!(empty.lines[2].contains("Enter API endpoint"));
        assert!(!empty.lines[2].contains("example.com"));
        assert_eq!(empty.cursor, Some((2, 3)));
        let bad = field_frame(
            field,
            "плохой-адрес",
            Some("Enter a URL"),
            28,
            4,
            ColorMode::None,
        );
        assert_eq!(bad.lines.len(), 4);
        assert!(bad.lines[2].contains("Enter a URL"));
        assert!(bad.lines[3].contains("Esc"));
        assert!(!bad.lines.join("\n").contains('▸'));
        let mask = field_frame(field, HIDDEN, None, 28, 5, ColorMode::None);
        assert_eq!(
            mask.lines.iter().filter(|row| row.contains(HIDDEN)).count(),
            1
        );
    }

    #[test]
    fn auth_keeps_separate_header_and_environment_name() {
        assert_eq!(Auth::ApiKey.configuration(), ProviderAuth::ApiKey);
        assert_eq!(Auth::Bearer.configuration(), ProviderAuth::Bearer);
        assert_eq!(
            Auth::Bearer.key_env("api.openai.com"),
            "API_OPENAI_COM_API_KEY"
        );
        assert_eq!(Auth::ApiKey.key_env("anthropic"), "ANTHROPIC_API_KEY");
    }

    #[test]
    fn multiple_endpoints_on_one_host_get_distinct_local_profiles() {
        let existing = [profile("localhost", "http://localhost:11434/v1")];
        let name = unique_provider_name("http://localhost:1234/v1", &existing, |_| false);
        assert_ne!(name, existing[0].name);
        assert_ne!(
            Auth::ApiKey.key_env(&name),
            Auth::ApiKey.key_env(&existing[0].name)
        );
    }

    #[test]
    fn host_name_strips_scheme_port_and_path() {
        assert_eq!(host_name("https://api.openai.com/v1"), "api.openai.com");
        assert_eq!(host_name("http://localhost:11434/v1"), "localhost");
        assert_eq!(host_name("https://www.example.com"), "example.com");
        assert_eq!(host_name("https://"), "custom");
    }
}
