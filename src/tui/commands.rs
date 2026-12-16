//! Local command presentation, honest capability descriptions, and structured command cards.

use super::{
    statusbar::{compact, Status},
    usage_panel,
    widgets::{self, Glyphs, Table},
};
use crate::{
    agent::{agency::load_agents, context, Agent},
    extensibility::{complete_slash, discover_skills, SlashCommandInfo, BUILTIN_COMMANDS},
    mcp::list_mcp_servers,
    perm::{Mode, Rule},
    provider::canonical::{Content, Message, Role},
    session::store::SessionStore,
    usage::UsageLedger,
};
use std::{
    io,
    path::{Path, PathBuf},
    time::{SystemTime, UNIX_EPOCH},
};

/// Command descriptions shared by help, completion, and command cards.
pub fn description(name: &str) -> &'static str {
    match name {
        "help" => "Show commands and keyboard shortcuts",
        "clear" | "new" => "Start with an empty conversation",
        "compact" => "Compact conversation context",
        "config" => "View or change configuration",
        "model" => "Select a model",
        "effort" => "Set reasoning effort",
        "provider" => "Switch or configure providers",
        "usage" => "View token usage by period",
        "cost" => "View session cost",
        "status" => "View session and project status",
        "context" => "Inspect context usage",
        "resume" => "Resume a saved session",
        "rename" => "Name the current chat",
        "import" => "Import a Claude Code or Codex session",
        "rewind" => "Open checkpoints",
        "plan" => "Enter read-only plan mode",
        "permissions" => "Inspect or change permissions",
        "agents" => "View agent profiles",
        "mcp" => "View MCP servers",
        "init" => "Set up project instructions",
        "review" => "Summarize Git status (no code review)",
        "diff" => "Preview Git changes",
        "commit" => "Preview commit readiness (no writes)",
        "memory" => "Manage account and project memory",
        "doctor" => "Run diagnostics",
        "theme" => "Choose a theme",
        "vim" => "View editing shortcuts",
        "export" => "Export the conversation",
        "copy" => "Copy the last answer",
        "hooks" => "View lifecycle hooks",
        "skills" => "List available skills",
        "add-dir" => "Add a workspace directory",
        "login" => "Configure credentials",
        "logout" => "Manage the saved key",
        "terminal-setup" => "View terminal shortcuts",
        "exit" => "Exit GitCode",
        _ => "Custom command",
    }
}

/// Semantic category used as a redundant textual chip.
pub fn category(name: &str) -> &'static str {
    match name {
        "model" | "provider" | "effort" => "model",
        "context" | "compact" | "memory" | "add-dir" => "context",
        "diff" | "commit" | "review" => "git",
        "agents" | "mcp" | "skills" | "hooks" => "tools",
        "help" | "config" | "doctor" | "theme" | "vim" | "login" | "logout" | "terminal-setup" => {
            "settings"
        }
        _ => "session",
    }
}

fn help_sheet(width: usize) -> Vec<String> {
    let width = width.max(1);
    let mut rows = vec![widgets::ellipsis(
        "  Help · /help",
        width,
        Glyphs::detect().ascii,
    )];
    for line in widgets::wrap_text(
        "Type / to find commands and see what they do.",
        width.saturating_sub(2).max(1),
    ) {
        rows.push(
            widgets::fit(&format!("  {line}"), width)
                .trim_end()
                .to_owned(),
        );
    }
    rows.push(String::new());
    for (id, label) in [
        ("session", "Session"),
        ("model", "Model"),
        ("context", "Context"),
        ("tools", "Tools"),
        ("git", "Git"),
        ("settings", "Settings"),
    ] {
        let names = BUILTIN_COMMANDS
            .iter()
            .filter(|command| category(command.name) == id)
            .map(|command| format!("/{}", command.name))
            .collect::<Vec<_>>()
            .join("  ");
        if width < 46 {
            rows.push(widgets::ellipsis(
                &format!("  {label}"),
                width,
                Glyphs::detect().ascii,
            ));
            for line in widgets::wrap_text(&names, width.saturating_sub(4).max(1)) {
                rows.push(widgets::ellipsis(
                    &format!("    {line}"),
                    width,
                    Glyphs::detect().ascii,
                ));
            }
        } else {
            const COLUMN: usize = 15;
            for (index, line) in widgets::wrap_text(&names, width.saturating_sub(COLUMN))
                .into_iter()
                .enumerate()
            {
                let left = if index == 0 {
                    format!("  {label}")
                } else {
                    String::new()
                };
                rows.push(format!("{}{line}", widgets::fit(&left, COLUMN)));
            }
        }
    }
    rows.push(String::new());
    rows.push(widgets::ellipsis(
        "  Keyboard shortcuts",
        width,
        Glyphs::detect().ascii,
    ));
    for label in [
        "Shift+Enter  New line",
        "Shift+Tab  Permission mode",
        "Ctrl+O  Tool transcript",
        "PgUp / PgDn  Scroll",
        "Ctrl+C  Interrupt   Ctrl+D  Exit",
    ] {
        rows.push(widgets::ellipsis(
            &format!("    {label}"),
            width,
            Glyphs::detect().ascii,
        ));
    }
    rows.push(String::new());
    rows
}

/// Synchronous in-memory candidates; never performs IO on a keystroke.
pub fn candidates(text: &str) -> Vec<SlashCommandInfo> {
    complete_slash(text.split_whitespace().next().unwrap_or("/"))
        .into_iter()
        .map(|mut command| {
            command.description = description(&command.name).into();
            command
        })
        .collect()
}

/// Bounded command overlay immediately above the input.
pub fn popup(text: &str, selected: usize, width: usize, capacity: usize) -> Vec<String> {
    let choices = candidates(text);
    let theme = crate::theme::Theme::default();
    let mode = crate::theme::ColorMode::None;
    let mut rows = vec![super::picker::sheet_title(
        "Commands", "", width, &theme, mode,
    )];
    if capacity >= 5 {
        rows.push(String::new());
    }
    let reserved = if capacity >= 5 { 4 } else { 2 };
    let available = capacity.saturating_sub(reserved).max(1);
    let start = (selected + 1).saturating_sub(available);
    for (index, command) in choices.iter().enumerate().skip(start).take(available) {
        let primary = format!("/{} ", command.name);
        let description = format!("  {}", command.description);
        rows.push(super::picker::choice(
            index == selected,
            &primary,
            &description,
            width,
            &theme,
            mode,
        ));
    }
    if capacity >= 5 {
        rows.push(String::new());
    }
    rows.push(super::picker::keys(
        "↑↓  Select   Tab  Insert   Enter  Run   Esc  Close",
        "↑↓ · Tab · Enter · Esc",
        width,
        &theme,
        mode,
    ));
    super::picker::constrain(rows, capacity)
}

fn home_dir(fallback: &Path) -> PathBuf {
    crate::platform::home_dir().unwrap_or_else(|| fallback.to_path_buf())
}

/// Return the short permission label displayed on the prompt border.
pub fn permission_label(mode: Mode) -> &'static str {
    match mode {
        Mode::Default => "DEFAULT",
        Mode::AcceptEdits => "ACCEPT EDITS",
        Mode::Plan => "PLAN",
        Mode::Bypass => "BYPASS",
    }
}

/// Return the next permission mode in the prompt-line cycle.
pub fn next_permission_mode(mode: Mode) -> Mode {
    match mode {
        Mode::Default => Mode::AcceptEdits,
        Mode::AcceptEdits => Mode::Plan,
        Mode::Plan => Mode::Bypass,
        Mode::Bypass => Mode::Default,
    }
}

/// Cycle the active permission mode without adding transcript output.
pub fn cycle_permission(agent: &mut Agent, status: &mut Status) {
    let next = next_permission_mode(agent.tools.permissions.mode());
    agent.tools.permissions.set_mode(next);
    status.permission = permission_label(next).into();
    status.toast = None;
}

/// Render a checklist card (`Ctrl+T`) inspecting any recorded `TodoWrite` calls in the conversation.
pub fn todos_card(messages: &[Message], width: usize) -> Vec<String> {
    let mut list = crate::agent::agency::TodoList::new();
    for msg in messages {
        for part in &msg.content {
            if let Content::ToolUse { name, input, .. } = part {
                if name == "TodoWrite" {
                    let _ = list.update_from_value(input);
                }
            }
        }
    }
    let mut body = Vec::new();
    if list.items.is_empty() {
        body.push("No tasks yet.".into());
        body.push("GitCode adds tasks automatically for multi-step work.".into());
    } else {
        for item in &list.items {
            let mark = match item.status {
                crate::agent::agency::TodoStatus::Pending => "[ ]",
                crate::agent::agency::TodoStatus::InProgress => "[*]",
                crate::agent::agency::TodoStatus::Completed => "[✓]",
            };
            body.push(format!(" {mark} {} (#{})", item.content, item.id));
        }
    }
    widgets::card("Session tasks", &body, "Ctrl+T Close", width)
}

/// Render a history search card (`Ctrl+R`) for the editor's session history.
pub fn history_card(history: &[String], current: &str, width: usize) -> Vec<String> {
    let query = current.trim().to_lowercase();
    let mut body = Vec::new();
    let matches: Vec<&String> = history
        .iter()
        .rev()
        .filter(|entry| query.is_empty() || entry.to_lowercase().contains(&query))
        .take(8)
        .collect();
    if matches.is_empty() {
        body.push("No matching prompts.".into());
        body.push("Use ↑ or ↓ to browse previous prompts.".into());
    } else {
        body.push(format!("Matches: {}", matches.len()));
        for (idx, item) in matches.iter().enumerate() {
            let line = item.lines().next().unwrap_or("");
            body.push(format!(" {:>2}. {line}", idx + 1));
        }
    }
    widgets::card("Prompt history", &body, "↑↓ Browse · Esc Close", width)
}

// Keep the preview bounded even if a single changed line in a generated
// file is huge. Drain the pipe to check Git's exit status without retaining
// the rest of the patch.
async fn git_diff_preview(root: &Path, staged: bool) -> io::Result<(Vec<String>, bool)> {
    use tokio::io::AsyncReadExt;
    const MAX_ROWS: usize = 18;
    const MAX_LINE_BYTES: usize = 512;
    let mut command = tokio::process::Command::new("git");
    command
        .args(["--no-pager", "diff", "--no-ext-diff", "--no-color"])
        .current_dir(root)
        .stdin(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .kill_on_drop(true);
    if staged {
        command.arg("--staged");
    }
    let mut child = command.spawn()?;
    let mut stdout = child
        .stdout
        .take()
        .ok_or_else(|| io::Error::other("git diff stdout was not captured"))?;
    let mut rows = Vec::new();
    let mut line = Vec::new();
    let mut clipped = false;
    let mut truncated = false;
    let mut buffer = [0; 8192];
    let finish_line =
        |line: &mut Vec<u8>, clipped: &mut bool, rows: &mut Vec<String>, truncated: &mut bool| {
            let mut rendered =
                String::from_utf8_lossy(line.strip_suffix(b"\r").unwrap_or(line)).into_owned();
            if *clipped {
                rendered.push('…');
                *truncated = true;
            }
            rows.push(rendered);
            line.clear();
            *clipped = false;
        };
    loop {
        let count = stdout.read(&mut buffer).await?;
        if count == 0 {
            break;
        }
        for &byte in &buffer[..count] {
            if rows.len() == MAX_ROWS {
                // Even if all subsequent reads return chunks, the tail need
                // not be parsed or stored once we have the full preview.
                truncated = true;
                break;
            }
            if byte == b'\n' {
                finish_line(&mut line, &mut clipped, &mut rows, &mut truncated);
            } else if line.len() < MAX_LINE_BYTES {
                line.push(byte);
            } else {
                clipped = true;
            }
        }
    }
    if !line.is_empty() && rows.len() < MAX_ROWS {
        finish_line(&mut line, &mut clipped, &mut rows, &mut truncated);
    }
    if !child.wait().await?.success() {
        return Err(io::Error::other("git diff failed"));
    }
    Ok((rows, truncated))
}

/// Execute any built-in slash command and return its rendered `Card` rows (or `None` when `prompt`
/// is not a slash command). Built-in commands (`BUILTIN_COMMANDS` + `/new`)
/// produces a structured card with real workspace/session data.
pub async fn execute_command(
    prompt: &str,
    agent: &mut Agent,
    messages: &mut Vec<Message>,
    status: &mut Status,
    width: usize,
) -> io::Result<Option<Vec<String>>> {
    let Some(command) = prompt.trim().strip_prefix('/') else {
        return Ok(None);
    };
    let (name, args) = command
        .split_once(char::is_whitespace)
        .unwrap_or((command, ""));
    let args = args.trim();
    if name == "help" && args.is_empty() {
        return Ok(Some(help_sheet(width)));
    }
    let width = width.max(20);
    let inner = width.saturating_sub(4).max(10);
    let glyphs = Glyphs::detect();
    let root = agent.tools.permissions.root.clone();
    let home = home_dir(&root);

    if name == "usage" {
        if !args.is_empty() {
            return Ok(Some(widgets::card(
                "/usage",
                &["/usage does not accept arguments.".into()],
                "/usage Show usage",
                width,
            )));
        }
        let home_clone = home.clone();
        let entries = tokio::task::spawn_blocking(move || {
            UsageLedger::open(&home_clone).and_then(|l| l.entries(None))
        })
        .await
        .map_err(io::Error::other)?;
        let entries = match entries {
            Ok(entries) => entries,
            Err(_) => {
                return Ok(Some(widgets::card(
                    "/usage",
                    &["Could not read the usage log. Usage is unknown.".into()],
                    "/doctor Check access",
                    width,
                )))
            }
        };
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_millis() as u64;
        return Ok(Some(usage_panel::render(
            &entries, "", now, 0, false, width,
        )));
    }

    let mut body = Vec::new();
    if !args.is_empty()
        && !matches!(
            name,
            "compact"
                | "config"
                | "model"
                | "effort"
                | "resume"
                | "import"
                | "rewind"
                | "plan"
                | "permissions"
                | "commit"
                | "export"
                | "add-dir"
                | "memory"
        )
    {
        return Ok(Some(widgets::card_with_glyphs(
            &format!("/{name}"),
            &[format!(
                "/{name} does not accept arguments. Nothing changed."
            )],
            "/help Command reference",
            width,
            glyphs,
        )));
    }
    let footer: &str = match name {
        "clear" | "new" => {
            let removed = messages.len();
            messages.clear();
            body.extend([
                "Cleared the active conversation context.".into(),
                format!("Messages removed from memory: {removed}"),
                "Saved sessions are unchanged and still available in /resume.".into(),
            ]);
            "/resume Browse saved sessions"
        }
        "compact" => {
            let before = agent
                .compaction
                .estimate_projection(messages)
                .map_err(io::Error::other)?;
            if let Some(context) = crate::extensibility::run_matching_hooks_in(
                agent.tools.hooks(),
                crate::extensibility::HookEvent::PreCompact,
                None,
                &serde_json::json!({"event":"PreCompact", "estimated_tokens": before, "window": agent.compaction.window, "cwd": agent.tools.permissions.root}),
                Some(&agent.tools.permissions.root),
            )
            .await
            .additional_context
            {
                body.push(format!("Hook context: {context}"));
            }
            let request = crate::provider::canonical::Request {
                model: agent.model.clone(),
                system: agent.system.clone(),
                messages: messages.clone(),
                tools: crate::tools::Tools::definitions(),
                max_tokens: agent.max_tokens,
            };
            match agent
                .compaction
                .compact(
                    &agent.client,
                    &request,
                    None,
                    (!args.is_empty()).then_some(args),
                )
                .await
            {
                Ok((projection, usage)) if !usage.is_empty() => {
                    let after = context::estimate(&projection).map_err(io::Error::other)?;
                    body.push(format!(
                        "Context reduced from ~{} to ~{} tokens.",
                        compact(before),
                        compact(after)
                    ));
                    body.push(format!(
                        "Compaction requests: {}. Full history preserved.",
                        usage.len()
                    ));
                }
                Ok(_) => {
                    body.push("No earlier messages to compact. Full history preserved.".into())
                }
                Err(error) => body.push(format!("Compaction failed: {error}")),
            }
            "/context View context breakdown"
        }
        "config" => {
            if let Some((k, v)) = args.split_once(char::is_whitespace) {
                let k = k.trim();
                let v = v.trim();
                match k {
                    "model" if !v.is_empty() => {
                        agent.model = v.into();
                        status.model = v.into();
                    }
                    "max_turns" => match v.parse::<u32>() {
                        Ok(turns) => agent.max_turns = turns,
                        _ => body.push(
                            "max_turns must be a non-negative integer. Value unchanged.".into(),
                        ),
                    },
                    _ => body.push("Only model and max_turns can be changed here.".into()),
                }
            } else if !args.is_empty() {
                body.push("Use /config model <name> or /config max_turns <count>.".into());
            }
            body.push("Changes made here apply only to this process.".into());
            let rows = vec![
                vec!["model".into(), agent.model.clone()],
                vec!["permission_mode".into(), status.permission.clone()],
                vec!["max_turns".into(), agent.max_turns.to_string()],
                vec!["max_tokens".into(), agent.max_tokens.to_string()],
                vec!["interface_language".into(), "English".into()],
                vec!["workspace".into(), root.display().to_string()],
            ];
            body.push("Active environment and session settings:".into());
            body.extend(
                Table {
                    headers: &["Setting", "Value"],
                    rows: &rows,
                    numeric: &[],
                }
                .render(inner),
            );
            "/config <key> <value>"
        }
        "model" => {
            if !args.is_empty() {
                agent.model = args.into();
                status.model = agent.model.clone();
                status.toast = None;
            }
            let presets = [
                ("claude-sonnet-4-20250514", "Anthropic · coding and agents"),
                ("gpt-4.1", "OpenAI · general purpose"),
                ("deepseek-chat", "OpenAI-compatible · fast"),
            ];
            body.push(format!(
                "Active model: [{}] {}",
                widgets::chip("active"),
                agent.model
            ));
            body.push("Example model IDs (provider availability is not verified):".into());
            for (id, note) in presets {
                let mark = if id == agent.model { ">" } else { " " };
                body.push(format!(" {mark} {id:<26} {note}"));
            }
            "/model <model-id> Switch model"
        }
        "import" => {
            body.push("Import a Claude Code or Codex conversation into this project.".into());
            body.push("Browse for a session in the terminal or enter a JSONL file path.".into());
            "/import [path] · then /resume"
        }
        "effort" => {
            if !args.is_empty() {
                let requested = args.to_ascii_lowercase();
                let value = if requested == "default" {
                    None
                } else {
                    Some(requested.as_str())
                };
                match agent.client.set_effort(value) {
                    Ok(()) => {
                        status.effort = agent.client.effort().map(str::to_owned);
                    }
                    Err(_) => body.push(
                        "Unknown reasoning effort. Choose default, low, medium, high, xhigh, or max."
                            .into(),
                    ),
                }
            }
            body.push(format!(
                "Current reasoning effort: {}",
                agent.client.effort().unwrap_or("default")
            ));
            body.push("Options: default, low, medium, high, xhigh, max. Support varies by model and provider.".into());
            "/effort <level>"
        }
        "provider" => {
            body.extend([
                format!("Active model: {}", agent.model),
                "Protocols: Anthropic Messages · OpenAI Chat · OpenAI Responses".into(),
                "Authentication: x-api-key header or bearer token".into(),
                "Override with --base-url or --protocol on the command line.".into(),
            ]);
            "/login Set credentials · /doctor Check setup"
        }
        "cost" => {
            let cost_str = status
                .cost_usd
                .filter(|n| n.is_finite() && *n >= 0.0)
                .map_or_else(
                    || "Model pricing not configured".into(),
                    |n| format!("${n:.4}"),
                );
            let rows = vec![
                vec!["Model".into(), status.model.clone()],
                vec!["Input tokens".into(), compact(status.input)],
                vec!["Output tokens".into(), compact(status.output)],
                vec![
                    "Cache reads / writes".into(),
                    format!(
                        "{} / {}",
                        compact(status.cache_read),
                        compact(status.cache_write)
                    ),
                ],
                vec!["Estimated cost".into(), cost_str],
            ];
            body.extend(
                Table {
                    headers: &["Metric", "Value"],
                    rows: &rows,
                    numeric: &[1],
                }
                .render(inner),
            );
            "/usage Show usage by period"
        }
        "status" => {
            let branch = if status.branch.is_empty() {
                "unavailable"
            } else {
                &status.branch
            };
            let rows = vec![
                vec!["Model".into(), agent.model.clone()],
                vec!["Permission mode".into(), status.permission.clone()],
                vec!["Workspace".into(), root.display().to_string()],
                vec![
                    "Git branch".into(),
                    format!("{branch}{}", if status.dirty { " *" } else { "" }),
                ],
                vec!["Messages".into(), messages.len().to_string()],
                vec![
                    "Tokens in / out".into(),
                    format!("{} / {}", compact(status.input), compact(status.output)),
                ],
            ];
            body.extend(
                Table {
                    headers: &["Field", "Status"],
                    rows: &rows,
                    numeric: &[],
                }
                .render(inner),
            );
            "/doctor Run diagnostics"
        }
        "context" => {
            let estimate = super::statusbar::ContextEstimate::calculate(
                &agent.compaction,
                &agent.system,
                messages,
            )
            .map_err(io::Error::other)?;
            let sys_tokens = estimate.system;
            let tools_tokens = estimate.tools;
            let msg_tokens = estimate.messages;
            let used = estimate.used();
            let window = estimate.window;
            let free = window.saturating_sub(used);
            let ratio = estimate.ratio();
            body.push(
                "Estimated from input size. Actual usage and available tools vary by model.".into(),
            );
            body.push(format!(
                "Context used: ~{} of {} tokens ({:.1}%)",
                compact(used),
                compact(window),
                ratio * 100.0
            ));
            body.push(widgets::progress(ratio, inner.min(48), glyphs));
            let segments = [
                ("System instructions", sys_tokens),
                ("Tools", tools_tokens),
                ("Messages", msg_tokens),
                ("Available", free),
            ];
            let rows = segments
                .into_iter()
                .map(|(label, tok)| {
                    let pct = (tok as f64 / window as f64) * 100.0;
                    vec![
                        label.into(),
                        format!("~{}", compact(tok)),
                        format!("{pct:.1}%"),
                    ]
                })
                .collect::<Vec<_>>();
            body.extend(
                Table {
                    headers: &["Segment", "Tokens", "Share"],
                    rows: &rows,
                    numeric: &[1, 2],
                }
                .render(inner),
            );
            "/compact Reduce context"
        }
        "rename" => {
            body.push("Use /rename <chat name> in the active terminal session.".into());
            "/resume Browse chats"
        }
        "resume" => {
            let home_clone = home.clone();
            let root_clone = root.clone();
            if !args.is_empty() {
                let id = args.to_owned();
                let restored = tokio::task::spawn_blocking(move || {
                    SessionStore::open(&home_clone, &root_clone)?.resume(&id)
                })
                .await
                .map_err(io::Error::other)?;
                match restored {
                    Ok(session) => {
                        let count = session.messages.len();
                        *messages = session.messages;
                        body.push(format!("Loaded context from session {}.", session.id));
                        body.push(format!(
                            "Title: {} · Messages: {count}",
                            session.metadata.title
                        ));
                        body.push("Only context was restored. The active session log, counters, and project files are unchanged.".into());
                        if session.interrupted_bytes > 0 {
                            body.push(
                                "Skipped an incomplete entry at the end of the session log.".into(),
                            );
                        }
                    }
                    Err(_) => {
                        body.push(
                            "Could not load the session. Check the ID and project session log."
                                .into(),
                        );
                        body.push("Current context unchanged.".into());
                    }
                }
                return Ok(Some(widgets::card_with_glyphs(
                    "/resume",
                    &body,
                    "/resume Browse sessions",
                    width,
                    glyphs,
                )));
            }
            let sessions = tokio::task::spawn_blocking(move || {
                SessionStore::open(&home_clone, &root_clone).and_then(|s| s.resumable())
            })
            .await
            .map_err(io::Error::other)?;
            match sessions {
                Ok(list) if !list.sessions.is_empty() => {
                    if let Some(warning) = list.warning() {
                        body.push(warning);
                    }
                    let rows = list
                        .sessions
                        .iter()
                        .take(8)
                        .map(|s| {
                            vec![
                                s.id.clone(),
                                s.metadata.title.clone(),
                                s.message_count.to_string(),
                                s.metadata.branch.clone().unwrap_or_else(|| "—".into()),
                            ]
                        })
                        .collect::<Vec<_>>();
                    body.extend(
                        Table {
                            headers: &["ID", "Title", "Messages", "Branch"],
                            rows: &rows,
                            numeric: &[2],
                        }
                        .render(inner),
                    );
                }
                Ok(_) => {
                    body.push("No saved sessions for this project yet.".into());
                    body.push("Sessions are saved when a turn completes.".into());
                }
                Err(_) => body.push(
                    "Could not read the session logs. Check file access and integrity.".into(),
                ),
            }
            "/resume <id> Load context"
        }
        "rewind" => {
            body.push("Only the conversation changes. Project files and saved session logs are not rolled back.".into());
            if let Ok(idx) = args.parse::<usize>() {
                if idx < messages.len() {
                    messages.truncate(idx);
                    body.push(format!("Rewound the conversation to message #{idx}."));
                } else {
                    body.push(format!(
                        "Message index {idx} is out of range ({} messages).",
                        messages.len()
                    ));
                }
            } else {
                body.push(format!(
                    "Available checkpoints in this session: {}",
                    messages.len()
                ));
                for (i, msg) in messages.iter().enumerate().rev().take(5) {
                    let role = match msg.role {
                        Role::User => "user",
                        Role::Assistant => "assistant",
                        Role::System => "system",
                    };
                    body.push(format!(" [#{i}] message ({role})"));
                }
                if messages.is_empty() {
                    body.push("No messages yet. Send a prompt to begin.".into());
                }
            }
            "/rewind <message-index> Remove context from this index"
        }
        "plan" => {
            agent.tools.permissions.set_mode(Mode::Plan);
            status.permission = "PLAN".into();
            body.extend([
                "Plan mode is active [PLAN].".into(),
                "Only read-only tools are available (Read, LS, Glob, Grep).".into(),
                "File edits and shell commands are disabled in plan mode.".into(),
            ]);
            if !args.is_empty() {
                body.push(format!("Task to plan: {args}"));
            }
            "Shift+Tab Change mode"
        }
        "permissions" => {
            if !args.is_empty() {
                let (kind, text) = args.split_once(char::is_whitespace).unwrap_or((args, ""));
                if matches!(kind, "allow" | "ask" | "deny") {
                    match Rule::parse(text.trim()) {
                        Ok(rule) => {
                            match kind {
                                "allow" => agent.tools.permissions.allow.push(rule),
                                "ask" => agent.tools.permissions.ask.push(rule),
                                _ => agent.tools.permissions.deny.push(rule),
                            }
                            body.push(
                                "Rule added for this process only. It was not saved to disk."
                                    .into(),
                            );
                        }
                        Err(_) => body.push("Rule not added. Use Tool(pattern).".into()),
                    }
                } else {
                    body.push("Use /permissions allow|ask|deny Tool(pattern). Removing rules here is not supported.".into());
                }
            }
            body.push(format!("Active mode: [{}]", status.permission));
            let rows = vec![
                vec![
                    "Deny".into(),
                    agent.tools.permissions.deny.len().to_string(),
                ],
                vec!["Ask".into(), agent.tools.permissions.ask.len().to_string()],
                vec![
                    "Allow".into(),
                    agent.tools.permissions.allow.len().to_string(),
                ],
            ];
            body.extend(
                Table {
                    headers: &["Rule type", "Count"],
                    rows: &rows,
                    numeric: &[1],
                }
                .render(inner),
            );
            for (label, rules) in [
                ("deny", &agent.tools.permissions.deny),
                ("ask", &agent.tools.permissions.ask),
                ("allow", &agent.tools.permissions.allow),
            ] {
                for r in rules.iter().take(4) {
                    body.push(format!(" [{label}] {}({})", r.tool, r.pattern));
                }
            }
            "Shift+Tab Change mode · /permissions allow <rule>"
        }
        "agents" => {
            let home_clone = home.clone();
            let root_clone = root.clone();
            let profiles =
                tokio::task::spawn_blocking(move || load_agents(&home_clone, &root_clone))
                    .await
                    .map_err(io::Error::other)?
                    .unwrap_or_else(|_| crate::agent::agency::SubagentProfile::builtins());
            let rows = profiles
                .iter()
                .map(|p| {
                    vec![
                        p.name.clone(),
                        if p.read_only {
                            "read-only".into()
                        } else {
                            "read and write".into()
                        },
                        p.description.clone(),
                    ]
                })
                .collect::<Vec<_>>();
            body.extend(
                Table {
                    headers: &["Agent", "Access", "Description"],
                    rows: &rows,
                    numeric: &[],
                }
                .render(inner),
            );
            ".gitcode/agents/*.md Custom agents"
        }
        "mcp" => {
            let mcp_path = root.join(".mcp.json");
            match list_mcp_servers(&mcp_path) {
                Ok(servers) if !servers.is_empty() => {
                    let rows = servers
                        .into_iter()
                        .map(|(srv_name, cfg)| {
                            vec![
                                srv_name.escape_default().to_string(),
                                cfg.transport().into(),
                            ]
                        })
                        .collect::<Vec<_>>();
                    body.extend(
                        Table {
                            headers: &["Server", "Transport"],
                            rows: &rows,
                            numeric: &[],
                        }
                        .render(inner),
                    );
                }
                _ => {
                    body.push("No MCP servers configured in .mcp.json.".into());
                    body.push("Add a server in .mcp.json or with gitcode mcp.".into());
                }
            }
            ".mcp.json Server settings"
        }
        "init" => {
            let guide_path = root.join("GITCODE.md");
            if guide_path.exists() {
                body.push(format!(
                    "Instructions already exist: {}",
                    guide_path.display()
                ));
                body.push("Use /memory to read them.".into());
            } else {
                let template = "# GitCode project instructions\n\n- Build and verify: `cargo test`\n- Follow idiomatic code style and avoid unnecessary dependencies.\n";
                match agent
                    .tools
                    .execute(
                        "Write",
                        &serde_json::json!({
                            "path": "GITCODE.md", "content": template
                        }),
                    )
                    .await
                {
                    Ok(_) => {
                        body.push(format!(
                            "Created an instructions template: {}",
                            guide_path.display()
                        ));
                        body.push("Edit GITCODE.md to add project rules.".into());
                    }
                    Err(_) => {
                        body.push("GITCODE.md was not created. Writing is denied, needs approval, or the path is unavailable.".into());
                        body.push("Check /permissions. Plan mode does not allow writes.".into());
                    }
                }
            }
            "/memory Manage saved memory"
        }
        "review" => {
            let output = tokio::process::Command::new("git")
                .args(["status", "--short", "--branch"])
                .current_dir(&root)
                .output()
                .await;
            match output {
                Ok(out) if out.status.success() => {
                    let text = String::from_utf8_lossy(&out.stdout);
                    body.push("Working tree (git status):".into());
                    let mut lines = text.lines();
                    for line in lines.by_ref().take(12) {
                        body.push(format!(" {line}"));
                    }
                    if lines.next().is_some() {
                        body.push(
                            " … First 12 lines shown. Full list: git status --short --branch."
                                .into(),
                        );
                    } else if body.len() <= 2 {
                        body.push(" No uncommitted changes.".into());
                    }
                }
                _ => {
                    body.push(
                        "Git is unavailable or the workspace is not a Git repository.".into(),
                    );
                }
            }
            "/diff View line changes"
        }
        "diff" => {
            let staged = git_diff_preview(&root, true);
            let unstaged = git_diff_preview(&root, false);
            let (staged, unstaged) = tokio::join!(staged, unstaged);
            for (label, full_command, preview) in [
                ("Staged changes", "git diff --staged", staged),
                ("Unstaged changes", "git diff", unstaged),
            ] {
                body.push(format!("{label}:"));
                match preview {
                    Ok((rows, truncated)) => {
                        if rows.is_empty() {
                            body.push("No changes.".into());
                        } else {
                            body.extend(rows);
                        }
                        if truncated {
                            body.push(format!("… Diff truncated. Full output: {full_command}."));
                        }
                    }
                    Err(_) => body.push(format!("Could not run: {full_command}.")),
                }
            }
            "/review Show status, including untracked files"
        }
        "commit" => {
            body.push(
                "No commit created. This command only previews status and a draft message.".into(),
            );
            let output = tokio::process::Command::new("git")
                .args(["status", "--porcelain"])
                .current_dir(&root)
                .output()
                .await;
            match output {
                Ok(out) if out.status.success() => {
                    let changes: Vec<String> = String::from_utf8_lossy(&out.stdout)
                        .lines()
                        .map(str::to_owned)
                        .collect();
                    if changes.is_empty() {
                        body.push("No changed files to commit.".into());
                    } else {
                        body.push(format!("Changed paths (git status): {}", changes.len()));
                        for line in changes.iter().take(8) {
                            body.push(format!(" {line}"));
                        }
                        if !args.is_empty() {
                            body.push(format!("Draft message: {args}"));
                        } else {
                            body.push("Use `/commit <message>` to preview a message, or ask GitCode to create the commit.".into());
                        }
                    }
                }
                _ => {
                    body.push("Could not read Git status in this workspace.".into());
                }
            }
            "/diff Check changes before committing"
        }
        "memory" => {
            use crate::memory::Scope;

            let Some(memory) = agent.tools.memory() else {
                return Ok(Some(widgets::card_with_glyphs(
                    "/memory",
                    &["Memory is unavailable.".into()],
                    "/help Browse commands",
                    width,
                    glyphs,
                )));
            };
            let (action, rest) = args.split_once(char::is_whitespace).unwrap_or((args, ""));
            let rest = rest.trim();
            let (scope_name, value) = rest.split_once(char::is_whitespace).unwrap_or((rest, ""));
            let value = value.trim();
            let scope = match scope_name {
                "account" => Some(Scope::Account),
                "project" => Some(Scope::Project),
                _ => None,
            };
            let result = match (action, scope) {
                ("", _) => {
                    body.push(
                        match memory.enabled() {
                            Ok(true) => "Memory context: on",
                            Ok(false) => "Memory context: off",
                            Err(_) => "Memory context: unavailable",
                        }
                        .into(),
                    );
                    body.extend([
                        "Account · this machine, across workspaces".into(),
                        "Project · this workspace only".into(),
                        "When on, notes are sent to the active provider, even after switching."
                            .into(),
                        "Do not save secrets.".into(),
                        String::new(),
                        "/memory show account|project".into(),
                        "/memory save account|project <text>  (replaces notes)".into(),
                        "/memory forget account|project".into(),
                        "/memory on|off  (keeps saved notes)".into(),
                    ]);
                    Ok(())
                }
                ("show", Some(scope)) if value.is_empty() => memory.read(scope).map(|notes| {
                    body.push(format!("Read {scope_name} memory."));
                    if notes.trim().is_empty() {
                        body.push("No notes saved.".into());
                    } else {
                        body.extend(notes.lines().take(24).map(super::plain));
                        if notes.lines().nth(24).is_some() {
                            body.push("More notes omitted.".into());
                        }
                    }
                }),
                ("save", Some(scope)) if !value.is_empty() => memory.save(scope, value).map(|()| {
                    body.push(format!(
                        "Saved {scope_name} memory. Do not save secrets; see /memory."
                    ));
                }),
                ("forget", Some(scope)) if value.is_empty() => memory.forget(scope).map(|()| {
                    body.push(format!("Forgot {scope_name} memory."));
                }),
                ("on" | "off", _) if rest.is_empty() => {
                    memory.set_enabled(action == "on").map(|()| {
                        body.push(format!("Memory context is {action}."));
                    })
                }
                _ => {
                    body.push("Use /memory to see available actions and scopes.".into());
                    Ok(())
                }
            };
            if result.is_err() {
                body.push("Couldn't complete the memory action.".into());
            }
            if matches!(action, "save" | "forget" | "on" | "off") {
                return Ok(Some(
                    body.into_iter()
                        .map(|line| super::clip(&format!("  {line}"), width))
                        .collect(),
                ));
            }
            "/memory Memory settings"
        }
        "doctor" => {
            body.push(
                "Check the active profile with interactive /doctor or gitcode doctor.".into(),
            );
            "gitcode doctor --json"
        }
        "theme" => {
            body.extend([
                "Use the interactive theme picker to change the palette.".into(),
                "Themes change the interface, not model behavior.".into(),
                "Terminal compatibility: NO_COLOR=1 (no color) · GITCODE_ASCII=1 (ASCII borders)"
                    .into(),
            ]);
            "NO_COLOR=1 Disable color"
        }
        "vim" => {
            body.push(
                "Vim mode is not available. These shortcuts work in the prompt editor.".into(),
            );
            body.extend([
                "The prompt editor supports multiline input and Readline-style shortcuts.".into(),
                "Ctrl+A / Ctrl+E: start / end of line. Ctrl+W: delete a word.".into(),
                "New line: Shift+Enter, or type a backslash and press Enter.".into(),
            ]);
            "/terminal-setup View keyboard shortcuts"
        }
        "export" => {
            if args.is_empty() {
                body.push(
                    "Choose a path inside the project, for example /export conversation.json."
                        .into(),
                );
                body.push(format!("Messages to export: {}", messages.len()));
            } else {
                let data = serde_json::to_string_pretty(messages).map_err(io::Error::other)?;
                match agent
                    .tools
                    .execute("Write", &serde_json::json!({"path": args, "content": data}))
                    .await
                {
                    Ok(_) => body.push(format!("Conversation saved to {args}.")),
                    Err(_) => body.push(
                        "Export denied or the path is outside the workspace. Check /permissions."
                            .into(),
                    ),
                }
            }
            "/export <path.json>"
        }
        "copy" => {
            let last_assistant = messages.iter().rev().find(|m| m.role == Role::Assistant);
            if let Some(msg) = last_assistant {
                let text = msg
                    .content
                    .iter()
                    .filter_map(|c| match c {
                        Content::Text { text } => Some(text.as_str()),
                        _ => None,
                    })
                    .collect::<Vec<_>>()
                    .join("\n");
                let chars = text.chars().count();
                match super::clipboard::copy_text(&text).await {
                    Ok(()) => {
                        body.push(format!(
                            "Copied answer to the clipboard ({chars} characters)."
                        ));
                    }
                    Err(_) => {
                        body.push(
                            "Could not copy: this terminal has no system clipboard access.".into(),
                        );
                        body.push(format!("The last answer has {chars} characters. Use /export <path.json> to save it."));
                        if let Some(first) = text.lines().next() {
                            body.push(format!("Preview: {first}"));
                        }
                    }
                }
            } else {
                body.push("No assistant answer to copy in this session yet.".into());
            }
            "/export Save the full conversation"
        }
        "hooks" => {
            body.push(format!("Configured hooks: {}", agent.tools.hooks().len()));
            body.push("PreToolUse can block a call; PostToolUse receives its result.".into());
            body.push("Only configured, trusted commands run.".into());
            "~/.gitcode/config.toml · docs/hooks.md"
        }
        "skills" => {
            let home_clone = home.clone();
            let root_clone = root.clone();
            let skills =
                tokio::task::spawn_blocking(move || discover_skills(&home_clone, &root_clone))
                    .await
                    .map_err(io::Error::other)??;
            if skills.is_empty() {
                body.push("No skills found.".into());
                body.push(
                    "Add a SKILL.md at .gitcode/skills/<name>/SKILL.md or ~/.gitcode/skills/<name>/SKILL.md."
                        .into(),
                );
            } else {
                for skill in skills {
                    body.push(format!(" • {} — {}", skill.name, skill.description));
                }
            }
            ".gitcode/skills/<name>/SKILL.md"
        }
        "add-dir" => {
            body.push(format!("Primary workspace: {}", root.display()));
            if args.is_empty() {
                body.push("Specify a directory: /add-dir <directory>".into());
                for directory in &agent.tools.permissions.additional_roots {
                    body.push(format!("Additional directory: {}", directory.display()));
                }
            } else {
                match agent
                    .tools
                    .permissions
                    .add_workspace(std::path::Path::new(args))
                {
                    Ok(resolved) => {
                        agent.system.push_str(&format!(
                            "\nAdditional authorized directory: {}.",
                            resolved.display()
                        ));
                        body.push(format!("Added workspace directory: {}", resolved.display()));
                    }
                    Err(_) => body.push("Could not open that directory.".into()),
                }
            }
            "/permissions Inspect path rules"
        }
        "login" | "logout" => {
            body.push("Use interactive /login to enter a key, or /logout to manage the saved key for the active provider.".into());
            "/doctor Check credentials"
        }
        "terminal-setup" => {
            let rows = vec![
                vec![
                    "Shift+Enter or \\ + Enter".into(),
                    "Insert a new line in the prompt".into(),
                ],
                vec!["Shift+Tab".into(), "Cycle the permission mode".into()],
                vec![
                    "Ctrl+C".into(),
                    "Clear the prompt or interrupt the current turn".into(),
                ],
                vec!["Ctrl+D".into(), "Exit when the prompt is empty".into()],
                vec![
                    "Ctrl+O / Ctrl+T / Ctrl+R".into(),
                    "Tool transcript / Tasks / History".into(),
                ],
                vec!["Esc Esc".into(), "Open checkpoints (/rewind)".into()],
            ];
            body.extend(
                Table {
                    headers: &["Shortcut", "Action"],
                    rows: &rows,
                    numeric: &[],
                }
                .render(inner),
            );
            "/help Browse commands"
        }
        "exit" => {
            body.push("Closing GitCode.".into());
            "Ctrl+D Exit"
        }
        _ => {
            body.push(description(name).into());
            body.push("Custom command or extension.".into());
            "/help Browse built-in commands"
        }
    };

    Ok(Some(widgets::card_with_glyphs(
        &format!("/{name}"),
        &body,
        footer,
        width,
        glyphs,
    )))
}

#[cfg(test)]
mod help_tests {
    use super::*;
    use unicode_width::UnicodeWidthStr;

    #[test]
    fn help_is_compact_and_keeps_every_command_and_key() {
        for width in [32, 54, 80] {
            let rows = help_sheet(width);
            let all = rows.join("\n");
            for command in BUILTIN_COMMANDS {
                assert!(
                    all.contains(&format!("/{}", command.name)),
                    "{width}: {}",
                    command.name
                );
            }
            assert!(all.contains("Ctrl+O"));
            assert!(all.contains("Help"));
            assert!(rows.iter().all(|row| row.width() <= width));
            assert!(!all.contains("[session]") && !all.contains('╭'));
        }
        assert!(help_sheet(80).len() <= 22);
    }
}
