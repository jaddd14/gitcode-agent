//! Compact tool calls and their results, arranged as a transcript tree.

use super::{plain, widgets};
use serde_json::Value;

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
            &format!("  {more} ещё {hidden} стр."),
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
            &format!("{continuation}… {hidden} more lines"),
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
            &format!("{continuation}… {hidden} more lines"),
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

/// One tool invocation inside a run of consecutive calls.
///
/// A run is rendered as a single tree: one line per step instead of a full
/// call block plus a full result block, so a fast model no longer floods the
/// transcript with tool output.
#[derive(Debug, Clone, PartialEq)]
pub struct Step {
    /// Tool name.
    pub name: String,
    /// Compact argument shown in parentheses.
    pub detail: String,
    /// One-line result summary; empty while running.
    pub result: String,
    /// Whether the tool failed.
    pub is_error: bool,
    /// Whether the call is still executing.
    pub running: bool,
    /// Measured duration once finished.
    pub duration_ms: u64,
}

impl Step {
    /// Start a step from the tool name and its input.
    pub fn new(name: &str, input: &Value) -> Self {
        Self {
            name: plain(name),
            detail: detail(name, input),
            result: String::new(),
            is_error: false,
            running: true,
            duration_ms: 0,
        }
    }
    /// Attach the final output and duration.
    pub fn finish(&mut self, output: &str, is_error: bool, duration_ms: u64) {
        self.result = summarize(&self.name, output, is_error, duration_ms);
        self.is_error = is_error;
        self.running = false;
        self.duration_ms = duration_ms;
    }
}

/// Render a run of consecutive tool calls as a compact tree.
pub fn tree(steps: &[Step], width: usize) -> Vec<String> {
    let glyphs = widgets::Glyphs::detect();
    let width = width.max(8);
    let (head, branch, last) = if glyphs.ascii {
        ("* ", "| ", "` ")
    } else {
        ("⏺ ", "├ ", "╰ ")
    };
    let body = width.saturating_sub(2);
    let mut rows = Vec::new();
    for (index, step) in steps.iter().enumerate() {
        let connector = if index == 0 {
            head
        } else if index + 1 == steps.len() {
            last
        } else {
            branch
        };
        let mut line = format!("{connector}{}", step.name);
        if !step.detail.is_empty() {
            line.push('(');
            line.push_str(&step.detail);
            line.push(')');
        }
        if step.running {
            line.push_str(if glyphs.ascii { "  .." } else { "  …" });
        } else if !step.result.is_empty() {
            line.push_str("  ");
            line.push_str(&step.result);
        }
        rows.push(widgets::ellipsis(&line, body, glyphs.ascii));
    }
    rows
}

/// Collapse a finished result into one short phrase.
fn summarize(name: &str, output: &str, is_error: bool, duration_ms: u64) -> String {
    let clean = plain(output);
    let mut lines = clean.lines().filter(|line| !line.trim().is_empty());
    let first = lines.next().unwrap_or("").trim().to_owned();
    if is_error {
        return format!("ошибка · {first}");
    }
    match name {
        "Read" => format!("{} стр.", lines.count() + usize::from(!first.is_empty())),
        "LS" | "Glob" => format!("{}", lines.count() + usize::from(!first.is_empty())),
        "Grep" => format!("{} совп.", lines.count() + usize::from(!first.is_empty())),
        "Bash" => {
            let exit = clean.lines().find_map(|line| {
                line.strip_prefix("[exit code: ")
                    .and_then(|s| s.strip_suffix(']'))
            });
            let status = exit.map_or_else(
                || {
                    if clean.contains("finished=false") {
                        "в фоне".into()
                    } else {
                        "готово".into()
                    }
                },
                |code| format!("exit {code}"),
            );
            format!("{status} · {}", seconds(duration_ms))
        }
        "Write" => format!("записано · {}", seconds(duration_ms)),
        "Edit" | "MultiEdit" | "NotebookEdit" | "apply_patch" => {
            format!("готово · {}", seconds(duration_ms))
        }
        _ => {
            if duration_ms >= 250 {
                format!("{} · {}", first, seconds(duration_ms))
            } else {
                first
            }
        }
    }
}

fn seconds(ms: u64) -> String {
    if ms < 60_000 {
        format!("{:.1}с", ms as f64 / 1000.0)
    } else {
        format!("{}м {:02}с", ms / 60_000, (ms % 60_000) / 1000)
    }
}

fn invocation(name: &str, input: &Value) -> String {
    let detail = detail(name, input);
    if detail.is_empty() {
        plain(name)
    } else {
        format!("{}({detail})", plain(name))
    }
}

/// Compact argument text for a tool call, before the name is attached.
fn detail(name: &str, input: &Value) -> String {
    let path = || value(input, &["path", "file_path", "notebook_path"]);
    let detail = match name {
        "Read" | "Write" | "Edit" | "MultiEdit" | "NotebookEdit" | "LS" => path(),
        "Bash" => value(input, &["command"]),
        "Agent" => {
            let kind = value(input, &["subagent_type"]);
            let task = value(input, &["description"]);
            [kind, task]
                .into_iter()
                .filter(|s| !s.is_empty())
                .collect::<Vec<_>>()
                .join(" · ")
        }
        "KillShell" => value(input, &["job_id"]),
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
    detail.replace('\r', "").replace('\n', " ↵ ")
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
    fn bash_output_keeps_indentation_and_reports_hidden_lines() {
        let rows = completed("Bash", "one\n  indented\nthree\nfour\n", false, 25, 80);
        assert!(rows[0].contains("one"));
        assert_eq!(rows[1], "       indented");
        assert!(rows[3].contains("1 more lines"));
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
        assert!(rows[3].contains(&format!("{} стр.", total - 3)));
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
    fn consecutive_calls_collapse_into_one_line_each() {
        let mut read = Step::new("Read", &json!({"path": "src/main.rs"}));
        read.finish("1\n2\n3\n", false, 12);
        let mut edit = Step::new("Edit", &json!({"path": "src/app.rs"}));
        edit.finish("ok", false, 5);
        let rows = tree(&[read, edit], 80);
        assert_eq!(rows.len(), 2);
        assert!(rows[0].starts_with('\u{23fa}'), "{}", rows[0]);
        assert!(rows[0].contains("Read(src/main.rs)"));
        assert!(rows[0].contains("3 стр."));
        assert!(rows[1].starts_with('\u{2570}'), "{}", rows[1]);
        assert!(rows[1].contains("Edit(src/app.rs)"));
        assert!(rows.iter().all(|row| !row.contains('\n')));
    }

    #[test]
    fn running_step_has_no_result_and_errors_are_reported_inline() {
        let running = Step::new("Bash", &json!({"command": "cargo build"}));
        let rows = tree(&[running], 80);
        assert_eq!(rows.len(), 1);
        assert!(rows[0].contains("Bash(cargo build)"));
        assert!(!rows[0].contains("exit"));

        let mut failed = Step::new("Bash", &json!({"command": "false"}));
        failed.finish("[exit code: 1]\nboom", true, 40);
        let rows = tree(&[failed], 80);
        assert!(rows[0].contains("ошибка"), "{}", rows[0]);
        assert!(rows[0].contains("exit code: 1"));
    }

    #[test]
    fn tree_rows_stay_inside_the_terminal_width() {
        let mut step = Step::new("Bash", &json!({"command": "x".repeat(400)}));
        step.finish("done", false, 1500);
        for width in [12, 20, 40, 80] {
            let rows = tree(&[step.clone()], width);
            for row in &rows {
                assert!(
                    unicode_width::UnicodeWidthStr::width(plain(row).as_str()) <= width,
                    "{row}"
                );
            }
        }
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
        assert!(rows[3].contains("стр."));
    }

    #[test]
    fn consecutive_calls_render_as_one_compact_tree() {
        let mut steps = vec![
            Step::new("Read", &json!({"path": "src/main.rs"})),
            Step::new("Bash", &json!({"command": "cargo test"})),
        ];
        steps[0].finish("a\nb\nc", false, 40);
        steps[1].finish("[exit code: 0]\nok", false, 3200);
        let rows = tree(&steps, 80);
        assert_eq!(rows.len(), 2, "{rows:?}");
        assert!(rows[0].contains("Read(src/main.rs)"));
        assert!(rows[0].contains("3 стр."));
        assert!(rows[1].contains("Bash(cargo test)"));
        assert!(rows[1].contains("exit 0"));
        assert!(rows[1].contains("3.2с"));
    }

    #[test]
    fn failed_step_keeps_the_first_error_line_and_reports_running() {
        let mut step = Step::new("Edit", &json!({"path": "src/lib.rs"}));
        assert!(tree(&[step.clone()], 80)[0].contains('…'));
        step.finish("no such file\nmore", true, 12);
        let rows = tree(&[step], 80);
        assert_eq!(rows.len(), 1);
        assert!(rows[0].contains("ошибка"));
        assert!(rows[0].contains("no such file"));
    }
}
