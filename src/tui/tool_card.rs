//! Compact tool calls and their results, arranged as a transcript tree.

use super::{plain, widgets};
use crate::theme::{self, ColorMode, Theme};
use serde_json::Value;
use unicode_width::UnicodeWidthStr;

/// Keep the failure count on the same row even if the neutral counts need
/// clipping. Detailed errors and arguments remain available in the drawer.
pub(super) fn receipt_label(
    receipt: &super::tool_timeline::Receipt,
    width: usize,
    theme: &Theme,
    mode: ColorMode,
) -> String {
    receipt_label_from_summary(receipt.summary(), width, theme, mode)
}

fn receipt_label_from_summary(
    (labels, failed): (Vec<String>, usize),
    width: usize,
    theme: &Theme,
    mode: ColorMode,
) -> String {
    if width == 0 {
        return String::new();
    }
    let ascii = widgets::Glyphs::detect().ascii;
    let separator = if ascii { " / " } else { " · " };
    let neutral = labels.join(separator);
    let error = if failed == 0 {
        String::new()
    } else {
        format!("{failed} failed")
    };
    let (normal, join, error) = if error.is_empty() {
        (widgets::ellipsis(&neutral, width, ascii), "", error)
    } else if neutral.is_empty() || width <= error.width() + separator.width() + 1 {
        (String::new(), "", widgets::ellipsis(&error, width, ascii))
    } else {
        let room = width - error.width() - separator.width();
        (widgets::ellipsis(&neutral, room, ascii), separator, error)
    };
    if normal.is_empty() && error.is_empty() {
        return String::new();
    }
    let chrome = theme.transcript_chrome();
    if error.is_empty() {
        format!(
            "{}{normal}{}",
            theme::foreground(chrome.muted, mode),
            theme::reset(mode)
        )
    } else {
        format!(
            "{}{normal}{}{join}{}{error}{}",
            theme::foreground(chrome.muted, mode),
            theme::foreground(chrome.structure, mode),
            theme::foreground(theme.error, mode),
            theme::reset(mode),
        )
    }
}

pub(super) fn compact_receipt(
    receipt: &super::tool_timeline::Receipt,
    width: usize,
    theme: &Theme,
    mode: ColorMode,
) -> Vec<String> {
    compact_summary(receipt.summary(), width, theme, mode)
        .into_iter()
        .collect()
}

pub(super) fn compact_summary(
    summary: (Vec<String>, usize),
    width: usize,
    theme: &Theme,
    mode: ColorMode,
) -> Option<String> {
    let ascii = widgets::Glyphs::detect().ascii;
    let indent = " ".repeat(2.min(width.saturating_sub(12)));
    let mark = if width >= 12 {
        if ascii {
            ". "
        } else {
            "· "
        }
    } else {
        ""
    };
    let label =
        receipt_label_from_summary(summary, width - indent.len() - mark.width(), theme, mode);
    if label.is_empty() {
        return None;
    }
    Some(format!(
        "{indent}{}{mark}{label}",
        theme::foreground(theme.transcript_chrome().structure, mode),
    ))
}

// These patterns supplement the exact active provider credential; arbitrary
// unregistered secrets cannot be inferred. Render only, never modify the call.
fn preview_bash(command: &str, exact: impl Fn(&str) -> String) -> String {
    use std::sync::LazyLock;
    static PRIVATE_KEY: LazyLock<Option<regex::Regex>> = LazyLock::new(|| {
        regex::Regex::new(
        r"(?is)-----BEGIN [A-Z0-9 ]*PRIVATE KEY-----.*?(?:-----END [A-Z0-9 ]*PRIVATE KEY-----|\z)"
    ).ok()
    });
    static FIELD: LazyLock<Option<regex::Regex>> = LazyLock::new(|| {
        regex::Regex::new(r#"(?i)((?:\b(?:authorization|x-api-key|(?:[a-z0-9]+[_-])*(?:api[_-]?key|access[_-]?token|auth[_-]?token|client[_-]?secret|secret[_-]?key|password|passwd|token|secret))\b["']?\s*[:=]\s*|--(?:api[_-]?key|access[_-]?token|password|token|secret)(?:=|[ \t]+)))(?:"(?:\\.|[^"\\])*"|'[^']*'|(?:(?:bearer|basic)[ \t]+)?[^\s,;"'|&<>}]+)"#).ok()
    });
    static BEARER: LazyLock<Option<regex::Regex>> = LazyLock::new(|| {
        regex::Regex::new(r#"(?i)(\bbearer[ \t]+)["']?[A-Za-z0-9._~+/-]+=*"#).ok()
    });
    static URL_PASSWORD: LazyLock<Option<regex::Regex>> = LazyLock::new(|| {
        regex::Regex::new(r#"(?i)([a-z][a-z0-9+.-]*://[^/\s:@'"<>]+:)[^/\s@'"<>]+(@)"#).ok()
    });
    static KEY: LazyLock<Option<regex::Regex>> = LazyLock::new(|| {
        regex::Regex::new(
            r"\b(?:sk-[A-Za-z0-9_-]{8,}|gh[pousr]_[A-Za-z0-9_]{12,}|github_pat_[A-Za-z0-9_]{12,})",
        )
        .ok()
    });

    // Do it before stripping escape sequences and again afterwards, so no
    // case depends on the way the untrusted bytes were segmented.
    let masked = exact(command);
    let visual = super::markdown::wrap(&masked, usize::MAX).join("\n");
    let clean: String = visual.chars()
        .filter(|c| !matches!(*c, '\u{061c}' | '\u{200e}' | '\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}'))
        .collect();
    let mut redacted = exact(&clean);
    for (pattern, replacement) in [
        (PRIVATE_KEY.as_ref(), "[redacted]"),
        (BEARER.as_ref(), "${1}[redacted]"),
        (FIELD.as_ref(), "${1}[redacted]"),
        (URL_PASSWORD.as_ref(), "${1}[redacted]${2}"),
        (KEY.as_ref(), "[redacted]"),
    ] {
        if let Some(pattern) = pattern {
            redacted = pattern.replace_all(&redacted, replacement).into_owned();
        }
    }
    redacted
}

// A single replaceable display slot, not a queue of events. A command can
// finish while the provider is still silent. Retain its sanitized label, but
// never its pulse or shortcut, until another preview or a receipt takes over.
#[derive(Clone, PartialEq, Eq)]
struct Label {
    prefix: &'static str,
    text: String,
}

#[derive(Default)]
pub(super) struct Preview {
    shown: Option<Label>,
    shown_since: u64,
    candidate: Option<Label>,
    candidate_since: u64,
    burst_since: Option<u64>,
    // Invalidate on a tool event or a foreground-process transition, not
    // animation frames. Redacting a long command costs more than a paint.
    attached: Option<bool>,
}

impl Preview {
    pub fn invalidate(&mut self) {
        self.attached = None;
    }

    pub fn update<'a>(
        &mut self,
        steps: impl Iterator<Item = &'a super::tool_timeline::Step>,
        attached: bool,
        now: u64,
        exact: impl Fn(&str) -> String,
    ) {
        // First frame is immediate. Later commands must be readable, without
        // ever delaying tools, the next model request, or an accepted note.
        const HOLD_MS: u64 = 480;
        const STABLE_MS: u64 = 180;
        const SAMPLE_MS: u64 = 1_000;
        if self.attached != Some(attached) {
            self.attached = Some(attached);
            let next = Self::select(steps, attached, exact);
            if self.candidate != next {
                self.candidate = next;
                self.candidate_since = now;
                if self.candidate.is_some() && self.candidate != self.shown {
                    self.burst_since.get_or_insert(now);
                }
            }
        }
        let stable = now.saturating_sub(self.candidate_since) >= STABLE_MS;
        let sample = self
            .burst_since
            .is_some_and(|t| now.saturating_sub(t) >= SAMPLE_MS);
        if self.candidate.is_some()
            && self.candidate != self.shown
            && (self.shown.is_none()
                || (now.saturating_sub(self.shown_since) >= HOLD_MS && (stable || sample)))
        {
            self.shown.clone_from(&self.candidate);
            self.shown_since = now;
            self.burst_since = None;
        }
    }

    fn select<'a>(
        steps: impl Iterator<Item = &'a super::tool_timeline::Step>,
        attached: bool,
        exact: impl Fn(&str) -> String,
    ) -> Option<Label> {
        for step in steps {
            let (prefix, label) = match step.name.as_str() {
                "Bash" if step.input.get("job_id").is_some_and(|id| !id.is_null()) => {
                    ("  · ", "Checking background job".into())
                }
                "Bash" if attached => (
                    "  $ ",
                    step.input
                        .get("command")
                        .and_then(Value::as_str)
                        .map_or_else(|| "Shell command".into(), |text| preview_bash(text, &exact)),
                ),
                "Bash" | "AskUserQuestion" => continue,
                "Read" => ("  · ", "Reading files".into()),
                "LS" => ("  · ", "Listing directory".into()),
                "Grep" | "Glob" => ("  · ", "Searching files".into()),
                _ => ("  · ", "Working with a tool".into()),
            };
            return Some(Label {
                prefix,
                text: label,
            });
        }
        None
    }

    pub fn rows(
        &self,
        detach_hint: bool,
        bounds: (usize, usize),
        theme: &Theme,
        mode: ColorMode,
        elapsed: Option<u64>,
    ) -> Vec<String> {
        let (width, available) = bounds;
        if width < 6 || available == 0 {
            return Vec::new();
        }
        let Some(shown) = self.shown.as_ref() else {
            return Vec::new();
        };
        let prefix = shown.prefix;
        let label = &shown.text;
        let running = self.shown == self.candidate;
        let detach_hint = detach_hint && running;
        let elapsed = elapsed.filter(|_| running);
        let chrome = theme.transcript_chrome();
        let room = width - 4;
        let hint = if prefix == "  $ " && detach_hint {
            if room >= " (Ctrl+G to background)".len() + 8 {
                " (Ctrl+G to background)"
            } else if room >= " (Ctrl+G)".len() + 8 {
                " (Ctrl+G)"
            } else {
                ""
            }
        } else {
            ""
        };
        let limit = if prefix == "  $ " {
            available.min(4)
        } else {
            1
        };
        let mut lines = super::markdown::wrap_words(label, room);
        if lines.is_empty() {
            return Vec::new();
        }
        let budget = room.saturating_sub(hint.len());
        // Don't cut text solely to fit an affordance if another physical row
        // is available. The final row reserves room for the delayed hint.
        let needs_wrap = lines.len() < limit
            && !hint.is_empty()
            && lines.last().is_some_and(|last| last.width() > budget);
        if let Some(last) = if needs_wrap { lines.pop() } else { None } {
            lines.extend(super::markdown::wrap_words(&last, budget));
        }
        let truncated = lines.len() > limit;
        lines.truncate(limit);
        if let Some(last) = lines.last_mut() {
            if truncated || UnicodeWidthStr::width(last.as_str()) > budget {
                let dots = if widgets::Glyphs::detect().ascii {
                    "."
                } else {
                    "…"
                };
                *last = format!(
                    "{}{dots}",
                    super::clip(last, budget.saturating_sub(1)).trim_end()
                );
            }
        }
        let color = if matches!(mode, ColorMode::TrueColor | ColorMode::Indexed256) {
            let slot = (elapsed.unwrap_or(0) / 125) % 12;
            let level = slot.min(12 - slot) as u16;
            let mix =
                |a: u8, b: u8| ((u16::from(a) * (6 - level) + u16::from(b) * level) / 6) as u8;
            theme::Rgb(
                mix(chrome.muted.0, chrome.text.0),
                mix(chrome.muted.1, chrome.text.1),
                mix(chrome.muted.2, chrome.text.2),
            )
        } else {
            chrome.muted
        };
        let count = lines.len();
        lines
            .into_iter()
            .enumerate()
            .map(|(index, line)| {
                let lead = if index == 0 { prefix } else { "    " };
                let hint = if index + 1 == count { hint } else { "" };
                format!(
                    "{lead}{}{line}{}{hint}{}",
                    theme::foreground(color, mode),
                    theme::foreground(chrome.muted, mode),
                    theme::reset(mode)
                )
            })
            .collect()
    }
}

#[cfg(test)]
#[test]
fn live_preview_keeps_shell_syntax_but_redacts_credentials_and_controls() {
    let identity = |text: &str| text.to_owned();
    let benign = "printf '%s' 'secret sauce and token count' | sed 's/count/result/'";
    assert_eq!(preview_bash(benign, identity), benign);
    let text = concat!(
        "TOKEN='fake value'; curl https://me:url-secret@example.test ",
        "-H 'Authorization: Bearer bearer-secret' -H 'Authorization: Basic QWxhZGRpbjpvcGVuIHNlc2FtZQ==' API_KEY=field-secret ",
        "known-fixture-secret \x1b[2J\u{202e}",
        "-----BEGIN PRIVATE KEY-----\nkey-fragment\n-----END PRIVATE KEY-----"
    );
    let safe = preview_bash(text, |text| {
        text.replace("known-fixture-secret", "[redacted]")
    });
    for forbidden in [
        "fake value",
        "url-secret",
        "bearer-secret",
        "QWxhZGRpbjpvcGVuIHNlc2FtZQ==",
        "field-secret",
        "known-fixture-secret",
        "key-fragment",
        "\x1b",
        "\u{202e}",
    ] {
        assert!(!safe.contains(forbidden));
    }
    assert!(safe.contains("[redacted]"));
}

#[cfg(test)]
#[test]
fn live_projection_wraps_one_command_to_four_cells_bounded_rows() {
    let mut flow = super::tool_timeline::Flow::default();
    flow.started(
        "one".into(),
        "Bash".into(),
        serde_json::json!({"command":format!(
        "printf '%s' '{}'", "👩‍💻界 sample ".repeat(20))}),
    );
    flow.started(
        "two".into(),
        "Read".into(),
        serde_json::json!({"path":"second"}),
    );
    let rows = flow.preview(true, 0, str::to_owned).rows(
        true,
        (32, 99),
        &Theme::default(),
        ColorMode::None,
        None,
    );
    assert_eq!(rows.len(), 4);
    assert!(rows.iter().all(|row| row.width() <= 32));
    assert!(rows[0].starts_with("  $ printf"));
    assert!(rows[3].ends_with(" (Ctrl+G)"));
    assert!(rows[3].contains('…') || rows[3].contains('.'));
    assert!(!rows.join("").contains("Reading files"));
}

#[cfg(test)]
#[test]
fn live_projection_uses_spare_row_for_detach_hint_without_losing_command() {
    let mut flow = super::tool_timeline::Flow::default();
    let command = "printf '%s' 'small payload'";
    flow.started(
        "one".into(),
        "Bash".into(),
        serde_json::json!({"command":command}),
    );
    let rows = flow.preview(true, 0, str::to_owned).rows(
        true,
        (48, 4),
        &Theme::default(),
        ColorMode::None,
        None,
    );
    assert_eq!(rows.len(), 2);
    let joined = rows.join(" ");
    assert!(joined.contains(" (Ctrl+G to background)"));
    let actual = joined
        .split_once(" (Ctrl+G to background)")
        .map_or("", |(command, _)| command);
    assert_eq!(
        actual.split_whitespace().collect::<Vec<_>>().join(" "),
        format!("$ {command}")
    );
}

/// Keep adjacent summaries together; use a single blank at each prose boundary.
pub(super) fn append_compact_group(history: &mut Vec<String>, rows: &[String], continuation: bool) {
    if rows.iter().all(String::is_empty) {
        return;
    }
    if continuation && history.last().is_some_and(String::is_empty) {
        history.pop();
    } else if history.last().is_some_and(|row| !row.is_empty()) {
        history.push(String::new());
    }
    history.extend(rows.iter().filter(|row| !row.is_empty()).cloned());
    history.push(String::new());
}

pub(super) fn group_tree_row(
    prefix: &str,
    label: &str,
    output: bool,
    width: usize,
    theme: &Theme,
    mode: ColorMode,
) -> String {
    let ascii = widgets::Glyphs::detect().ascii;
    let prefix = widgets::ellipsis(prefix, width, ascii);
    let label = widgets::ellipsis(label, width.saturating_sub(prefix.width()), ascii);
    let colors = theme.transcript_chrome();
    format!(
        "{}{prefix}{}{label}{}",
        theme::foreground(colors.structure, mode),
        theme::foreground(if output { colors.muted } else { colors.text }, mode),
        theme::reset(mode)
    )
}

/// Render the invocation immediately, while the tool is running.
pub fn started(name: &str, input: &Value, width: usize) -> Vec<String> {
    let glyphs = widgets::Glyphs::detect();
    let marker = if glyphs.ascii { "* " } else { "● " };
    let label = invocation(name, input);
    let width = width.max(3);
    let wrapped = super::markdown::wrap_words(&label, width.saturating_sub(2).max(1));
    const MAX_ROWS: usize = 4;
    let hidden = if wrapped.len() > MAX_ROWS {
        wrapped.len() - (MAX_ROWS - 1)
    } else {
        0
    };
    let mut rows: Vec<_> = wrapped
        .into_iter()
        .take(if hidden > 0 { MAX_ROWS - 1 } else { MAX_ROWS })
        .enumerate()
        .map(|(index, line)| format!("{}{line}", if index == 0 { marker } else { "  " }))
        .collect();
    if hidden > 0 {
        let more = if glyphs.ascii { "..." } else { "…" };
        rows.push(widgets::ellipsis(
            &format!("  {more} {hidden} more {}", plural(hidden, "line", "lines")),
            width,
            glyphs.ascii,
        ));
    }
    rows
}

/// Render the result under its call. Keep indentation in command output intact.
pub fn completed(
    name: &str,
    output: &str,
    is_error: bool,
    _duration_ms: u64,
    width: usize,
) -> Vec<String> {
    let glyphs = widgets::Glyphs::detect();
    let branch = if glyphs.ascii { "  |_ " } else { "  ⎿  " };
    let continuation = "     ";
    let clean = plain(output);
    let mut lines: Vec<&str> = clean.lines().collect();
    while lines.first().is_some_and(|line| line.is_empty()) {
        lines.remove(0);
    }
    while lines.last().is_some_and(|line| line.is_empty()) {
        lines.pop();
    }
    let mut details = Vec::new();
    let mut states = Vec::new();

    if is_error {
        details.push(format!(
            "Error: {}",
            lines.first().copied().unwrap_or("Tool failed")
        ));
        details.extend(lines.iter().skip(1).map(|line| (*line).to_owned()));
    } else {
        match name {
            "Read" => details.push(format!(
                "Read {} {}",
                lines.len(),
                plural(lines.len(), "line", "lines")
            )),
            "LS" | "Glob" => {
                let (one, many) = if name == "LS" {
                    ("entry", "entries")
                } else {
                    ("match", "matches")
                };
                details.push(format!(
                    "Found {} {}",
                    lines.len(),
                    plural(lines.len(), one, many)
                ));
            }
            "Bash" => {
                for line in lines {
                    if let Some(code) = line
                        .strip_prefix("[exit code: ")
                        .and_then(|s| s.strip_suffix(']'))
                    {
                        states.push(format!("Exit code {code}"));
                    } else if line == "[command timed out]" {
                        states.push("Command timed out".into());
                    } else if line == "[output truncated]" {
                        states.push("Output truncated".into());
                    } else if let Some(state) = line.strip_prefix("finished=") {
                        details.push(if state == "true" {
                            "Finished".into()
                        } else {
                            "Running".into()
                        });
                    } else {
                        details.push(line.to_owned());
                    }
                }
                if details.is_empty() && states.is_empty() {
                    details.push("(No output)".into());
                }
            }
            _ => {
                details.extend(lines.iter().map(|line| (*line).to_owned()));
                if details.is_empty() {
                    details.push("Done".into());
                }
            }
        }
    }

    if details.is_empty() && !states.is_empty() {
        details.push(states.remove(0));
    }
    let hidden = details.len().saturating_sub(3);
    let mut rows: Vec<String> = details
        .iter()
        .take(3)
        .enumerate()
        .map(|(index, line)| {
            widgets::ellipsis(
                &format!("{}{line}", if index == 0 { branch } else { continuation }),
                width,
                glyphs.ascii,
            )
        })
        .collect();
    if hidden > 0 {
        rows.push(widgets::ellipsis(
            &format!(
                "{continuation}… {hidden} more {}",
                plural(hidden, "line", "lines")
            ),
            width,
            glyphs.ascii,
        ));
    }
    for state in states {
        rows.push(widgets::ellipsis(
            &format!("{continuation}{state}"),
            width,
            glyphs.ascii,
        ));
    }
    rows
}

/// Render a subagent's Markdown result using the existing muted tool palette.
/// Only renderer-generated styling is retained; the agent's output is sanitized.
pub fn completed_agent(
    output: &str,
    width: usize,
    theme: &crate::theme::Theme,
    mode: crate::theme::ColorMode,
) -> Vec<String> {
    use unicode_segmentation::UnicodeSegmentation;
    use unicode_width::UnicodeWidthStr;

    let glyphs = widgets::Glyphs::detect();
    let branch = if glyphs.ascii { "  |_ " } else { "  ⎿  " };
    let continuation = "     ";
    let clean = plain(output);
    let mut lines: Vec<&str> = clean.lines().collect();
    while lines.first().is_some_and(|line| line.is_empty()) {
        lines.remove(0);
    }
    while lines.last().is_some_and(|line| line.is_empty()) {
        lines.pop();
    }
    if lines.is_empty() {
        lines.push("Done");
    }
    let mut rows = Vec::new();
    for (index, line) in lines.iter().take(3).enumerate() {
        let prefix = if index == 0 { branch } else { continuation };
        let spans = super::markdown::inline(line);
        let full_width = UnicodeWidthStr::width(prefix)
            + spans
                .iter()
                .map(|span| UnicodeWidthStr::width(span.text.as_str()))
                .sum::<usize>();
        let truncated = full_width > width;
        let limit = width.saturating_sub(usize::from(truncated));
        let mut used = 0;
        let mut body = String::new();
        let mut clipped = false;
        for grapheme in prefix.graphemes(true) {
            let cells = UnicodeWidthStr::width(grapheme);
            if used + cells > limit {
                clipped = true;
                break;
            }
            body.push_str(grapheme);
            used += cells;
        }
        if !clipped {
            for span in &spans {
                let mut piece = String::new();
                for grapheme in span.text.graphemes(true) {
                    let cells = UnicodeWidthStr::width(grapheme);
                    if used + cells > limit {
                        clipped = true;
                        break;
                    }
                    piece.push_str(grapheme);
                    used += cells;
                }
                if !piece.is_empty() {
                    if mode != crate::theme::ColorMode::None
                        && span.role == super::markdown::Role::Bold
                    {
                        body.push_str("\x1b[1m");
                    }
                    if mode != crate::theme::ColorMode::None
                        && span.role == super::markdown::Role::Italic
                    {
                        body.push_str(&crate::theme::foreground(theme.rose_soft, mode));
                    }
                    body.push_str(&piece);
                    if mode != crate::theme::ColorMode::None
                        && span.role == super::markdown::Role::Bold
                    {
                        body.push_str("\x1b[22m");
                    }
                    if mode != crate::theme::ColorMode::None
                        && span.role == super::markdown::Role::Italic
                    {
                        body.push_str(&crate::theme::foreground(theme.placeholder, mode));
                    }
                }
                if clipped {
                    break;
                }
            }
        }
        if truncated && width > 0 {
            body.push_str(if glyphs.ascii { "." } else { "…" });
        }
        if mode != crate::theme::ColorMode::None {
            body = format!(
                "{}{body}{}",
                crate::theme::foreground(theme.placeholder, mode),
                crate::theme::reset(mode)
            );
        }
        rows.push(body);
    }
    let hidden = lines.len().saturating_sub(3);
    if hidden > 0 {
        let row = widgets::ellipsis(
            &format!(
                "{continuation}… {hidden} more {}",
                plural(hidden, "line", "lines")
            ),
            width,
            glyphs.ascii,
        );
        rows.push(if mode == crate::theme::ColorMode::None {
            row
        } else {
            format!(
                "{}{row}{}",
                crate::theme::foreground(theme.placeholder, mode),
                crate::theme::reset(mode)
            )
        });
    }
    rows
}

pub(super) fn invocation(name: &str, input: &Value) -> String {
    let path = || value(input, &["path", "file_path", "notebook_path"]);
    let detail = match name {
        "Read" | "Write" | "Edit" | "MultiEdit" | "NotebookEdit" | "LS" => path(),
        "Bash" => {
            let job = value(input, &["job_id"]);
            if job.is_empty() {
                value(input, &["command"])
            } else {
                format!("job {job}")
            }
        }
        "Agent" => {
            let kind = value(input, &["subagent_type"]);
            let task = value(input, &["description"]);
            [kind, task]
                .into_iter()
                .filter(|s| !s.is_empty())
                .collect::<Vec<_>>()
                .join(" · ")
        }
        "KillShell" | "Background command" => value(input, &["job_id"]),
        "Glob" => value(input, &["pattern"]),
        "Grep" => {
            let pattern = value(input, &["pattern"]);
            let path = value(input, &["path", "glob"]);
            match (pattern.is_empty(), path.is_empty()) {
                (false, false) => format!("{pattern} in {path}"),
                (false, true) => pattern,
                (true, false) => path,
                (true, true) => String::new(),
            }
        }
        "WebFetch" => value(input, &["url"]),
        "Skill" => value(input, &["name"]),
        "McpCall" => [value(input, &["server"]), value(input, &["tool"])]
            .into_iter()
            .filter(|part| !part.is_empty())
            .collect::<Vec<_>>()
            .join("/"),
        "TodoWrite" => "tasks".into(),
        _ => String::new(),
    };
    let detail = detail.replace('\r', "").replace('\n', " ↵ ");
    if detail.is_empty() {
        plain(name)
    } else {
        format!("{}({detail})", plain(name))
    }
}

fn value(input: &Value, keys: &[&str]) -> String {
    keys.iter()
        .find_map(|key| input.get(key).and_then(Value::as_str))
        .map(plain)
        .unwrap_or_default()
}
fn plural<'a>(count: usize, singular: &'a str, plural: &'a str) -> &'a str {
    if count == 1 {
        singular
    } else {
        plural
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn one_line_receipt_is_bounded_transparent_and_keeps_failures_visible() {
        use super::super::tool_timeline::Flow;
        let theme = Theme::default();
        let mut flow = Flow::default();
        flow.started(
            "r".into(),
            "Read".into(),
            json!({"path":"some private path"}),
        );
        flow.finished("r", "Read", "contents".into(), false, 1);
        flow.started(
            "b".into(),
            "Bash".into(),
            json!({"command":"private command"}),
        );
        flow.finished("b", "Bash", "detail".into(), true, 1);
        let receipt = flow.take_receipt();
        for mode in [
            ColorMode::None,
            ColorMode::Ansi16,
            ColorMode::Indexed256,
            ColorMode::TrueColor,
        ] {
            for width in 0..79 {
                let rows = compact_receipt(&receipt, width, &theme, mode);
                assert!(rows.len() <= 1);
                let row = rows.concat();
                let stripped = plain(&row);
                assert!(stripped.width() <= width);
                assert!(!stripped.contains(['▸', '▾', '>']));
                assert!(!stripped.contains("private"));
                let background = theme::background(theme.transcript_chrome().surface, mode);
                assert!(background.is_empty() || !row.contains(&background));
                if width >= 9 {
                    assert!(stripped.ends_with("1 failed"), "{stripped}");
                }
                if width >= 28 {
                    assert!(stripped.contains("Read 1 file"), "{stripped}");
                }
                if mode != ColorMode::None && width >= 9 {
                    assert!(
                        row.contains(&format!("{}1 failed", theme::foreground(theme.error, mode)))
                    );
                }
            }
        }
    }

    #[test]
    fn consecutive_groups_keep_one_gap_at_prose_edges() {
        let mut rows = vec!["Assistant paragraph".into()];
        append_compact_group(&mut rows, &["    Read 2 files ".into()], false);
        append_compact_group(&mut rows, &["    Ran 1 command ".into()], true);
        rows.push("Assistant reply".into());
        assert_eq!(
            rows,
            [
                "Assistant paragraph",
                "",
                "    Read 2 files ",
                "    Ran 1 command ",
                "",
                "Assistant reply"
            ]
        );
    }

    #[test]
    fn bash_output_keeps_indentation_and_reports_hidden_lines() {
        let rows = completed("Bash", "one\n  indented\nthree\nfour\n", false, 25, 80);
        assert!(rows[0].contains("one"));
        assert_eq!(rows[1], "       indented");
        assert!(rows[3].contains("1 more line"));
        assert!(!rows.iter().any(|row| row.contains("Exit 0")));
    }

    #[test]
    fn bash_empty_and_failure_states_are_visible() {
        assert!(completed("Bash", "", false, 0, 80)[0].contains("No output"));
        assert!(completed("Bash", "bad\n[exit code: 2]", false, 0, 80)
            .iter()
            .any(|r| r.contains("Exit code 2")));
        assert!(completed("Bash", "denied", true, 0, 80)[0].contains("Error: denied"));
    }

    #[test]
    fn agent_results_render_bold_and_inline_code_without_trusting_controls() {
        use crate::theme::{ColorMode, Theme};
        let theme = Theme::default();
        let output = "- **ОС:** Ubuntu 22.04\n- **Ядро:** Linux `6.8.0`\n- **Архитектура:** aarch64\n- **Скрыто:** ещё\n\x1b[31mred";
        let rows = completed_agent(output, 80, &theme, ColorMode::TrueColor);
        assert!(rows[0].contains("\x1b[1mОС:\x1b[22m"));
        assert!(rows[1].contains("\x1b[1mЯдро:\x1b[22m"));
        assert!(rows[1].contains("Linux 6.8.0"));
        assert!(!rows
            .iter()
            .any(|row| row.contains("**") || row.contains('`') || row.contains("\x1b[31m")));
        assert!(rows[0].starts_with(&crate::theme::foreground(
            theme.placeholder,
            ColorMode::TrueColor
        )));
        assert!(plain(&rows[3]).contains("2 more lines"));
        let plain_rows = completed_agent(output, 80, &theme, ColorMode::None);
        assert!(!plain_rows[0].contains('\x1b'));
        assert!(plain_rows[0].contains("ОС: Ubuntu"));
    }

    #[test]
    fn agent_emphasis_avoids_terminal_standout() {
        use crate::theme::{foreground, ColorMode, Theme};
        let theme = Theme::default();
        let rows = completed_agent(
            "- *«текст»* и context_window_value",
            80,
            &theme,
            ColorMode::TrueColor,
        );
        assert!(rows[0].contains(&format!(
            "{}«текст»",
            foreground(theme.rose_soft, ColorMode::TrueColor)
        )));
        assert!(!rows[0].contains("\x1b[3m"));
        assert!(plain(&rows[0]).contains("context_window_value"));
    }

    #[test]
    fn agent_bold_is_parsed_before_clipping_on_unicode_cell_boundaries() {
        use crate::theme::{ColorMode, Theme};
        let theme = Theme::default();
        for width in 0..30 {
            let rows = completed_agent(
                "- **Очень длинное название 界:** значение",
                width,
                &theme,
                ColorMode::TrueColor,
            );
            assert!(rows
                .iter()
                .all(|row| unicode_width::UnicodeWidthStr::width(plain(row).as_str()) <= width));
            assert!(rows.iter().all(|row| !plain(row).contains("**")));
            if rows[0].contains("\x1b[1m") {
                assert!(rows[0].contains("\x1b[22m"));
            }
        }
    }

    #[test]
    fn long_invocation_wraps_and_terminal_controls_are_removed() {
        let rows = started(
            "Bash",
            &json!({"command": "printf hello && printf world\u{1b}[31m"}),
            20,
        );
        assert!(rows.len() > 1);
        assert!(rows
            .iter()
            .all(|row| unicode_width::UnicodeWidthStr::width(row.as_str()) <= 20));
        assert!(rows.iter().all(|row| !row.contains('\u{1b}')));
    }

    #[test]
    fn long_invocations_are_capped_and_count_hidden_screen_rows() {
        let input =
            json!({"command": (0..30).map(|i| format!("line_{i}")).collect::<Vec<_>>().join("\n")});
        let label = invocation("Bash", &input);
        let total = crate::tui::markdown::wrap_words(&label, 38).len();
        let rows = started("Bash", &input, 40);
        assert!(total > 4);
        assert_eq!(rows.len(), 4);
        assert!(rows[0].contains("Bash(line_0"));
        assert!(rows[3].contains(&format!("{} more lines", total - 3)));
        assert!(!rows.iter().any(|row| row.contains("line_29")));
        assert!(rows
            .iter()
            .all(|row| unicode_width::UnicodeWidthStr::width(row.as_str()) <= 40));
        assert_eq!(
            input["command"].as_str().map(|text| text.lines().count()),
            Some(30)
        );
    }

    #[test]
    fn short_invocations_and_other_tools_remain_readable() {
        let short = started("Bash", &json!({"command":"git status"}), 80);
        assert_eq!(short.len(), 1);
        assert!(short[0].contains("Bash(git status)"));
        let long_path = "nested/".repeat(100);
        let rows = started("Read", &json!({"path":long_path}), 30);
        assert_eq!(rows.len(), 4);
        assert!(rows[0].contains("Read("));
        assert!(rows[3].contains("more lines"));
    }
}
