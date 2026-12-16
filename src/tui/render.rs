//! Native-scrollback output with a bounded, synchronized live area.

use super::header::{LOGO_COLUMNS, LOGO_ROWS};
use super::{clip, input::Editor, statusbar::Status};
use crate::theme::{self, ColorMode, Rgb, Theme};
use base64::{engine::general_purpose::STANDARD, Engine as _};
use std::io::{self, BufWriter, Write};
use unicode_width::UnicodeWidthStr;

const KITTY_LOGO_ID: u32 = 7_431;
const KITTY_CHUNK_SIZE: usize = 4_096;

#[derive(Clone, Copy)]
struct InlineLogo<'a> {
    png: &'a [u8],
    row: usize,
    column: usize,
}

#[derive(Clone, Copy)]
struct InlinePanel {
    row: usize,
    height: usize,
}

// A gentle fill-and-empty cycle gives the running state intermediate frames.
fn subagent_spinner(elapsed_ms: u64, ascii: bool) -> &'static str {
    const CIRCLE: [&str; 8] = ["○", "◔", "◑", "◕", "●", "◕", "◑", "◔"];
    const ASCII: [&str; 8] = ["o", "o", "O", "O", "@", "O", "O", "o"];
    let frame = ((elapsed_ms / 350) % CIRCLE.len() as u64) as usize;
    if ascii {
        ASCII[frame]
    } else {
        CIRCLE[frame]
    }
}

pub(super) fn elapsed_duration(mut seconds: u64) -> String {
    const UNITS: [(u64, &str); 5] = [
        (365 * 24 * 60 * 60, "y"),
        (7 * 24 * 60 * 60, "w"),
        (24 * 60 * 60, "d"),
        (60 * 60, "h"),
        (60, "m"),
    ];
    let mut parts = Vec::new();
    for (size, suffix) in UNITS {
        let value = seconds / size;
        if value > 0 {
            parts.push(format!("{value}{suffix}"));
            seconds %= size;
        }
    }
    parts.push(format!("{seconds}s"));
    parts.join(" ")
}
use super::capabilities::Capabilities;
use crossterm::{
    terminal::{BeginSynchronizedUpdate, EndSynchronizedUpdate},
    QueueableCommand,
};

// Keep one quiet slot, with a genuine phase and small inline counters. Tool
// identities belong to the transcript; the detach hint is only an affordance.
fn activity_row(status: &Status, width: usize, ascii: bool) -> Option<String> {
    let width = width.min(60);
    let dot = if ascii { "..." } else { "…" };
    if status.retry_notice.is_some() {
        return Some(super::widgets::ellipsis(
            &format!(" ! Reconnecting{dot}"),
            width,
            ascii,
        ));
    }
    if !status.busy {
        return None;
    }
    let marker = if ascii { "*" } else { "✶" };
    let phase_seconds = status
        .elapsed_millis
        .saturating_sub(status.activity_since_ms)
        / 1000;
    let label = if status.compacting {
        "Preparing context"
    } else {
        match status.activity {
            super::statusbar::TurnActivity::Tools => "Working",
            super::statusbar::TurnActivity::Responding => "Writing",
            super::statusbar::TurnActivity::Thinking => match phase_seconds {
                0..=2 => "Thinking",
                3..=5 => "Considering",
                6..=9 => "Working it out",
                _ => "Still thinking",
            },
        }
    };
    let mut caption = format!(" {marker} {label}{dot}");
    let divider = if ascii { " | " } else { " · " };
    let short_hint = "Ctrl+G";
    let show_hint = status.can_background
        && !status.compacting
        && caption.width() + divider.width() + short_hint.width() <= width;
    let reserve = if show_hint {
        divider.width() + short_hint.width()
    } else {
        0
    };
    let elapsed = elapsed_duration(status.elapsed_secs.max(status.elapsed_millis / 1000));
    let tokens = (status.turn_output > 0).then(|| {
        format!(
            "{}{} tokens",
            if status.turn_output_estimated {
                "~"
            } else {
                ""
            },
            super::statusbar::compact(status.turn_output)
        )
    });
    for value in [Some(elapsed), tokens].into_iter().flatten() {
        if caption.width() + divider.width() + value.width() + reserve <= width {
            caption.push_str(divider);
            caption.push_str(&value);
        }
    }
    if show_hint {
        let long_hint = "Ctrl+G to background";
        let hint = if caption.width() + divider.width() + long_hint.width() <= width {
            long_hint
        } else {
            short_hint
        };
        caption.push_str(divider);
        caption.push_str(hint);
    }
    Some(super::widgets::ellipsis(&caption, width, ascii))
}

fn is_activity_caption(row: &str) -> bool {
    if row.starts_with(" ! Reconnecting") {
        return true;
    }
    let Some(caption) = row.strip_prefix(" ✶ ").or_else(|| row.strip_prefix(" * ")) else {
        return false;
    };
    matches!(
        caption.split(['…', '.']).next(),
        Some(
            "Thinking"
                | "Considering"
                | "Working it out"
                | "Still thinking"
                | "Working"
                | "Writing"
                | "Preparing context"
        )
    )
}

pub(super) fn style_activity_row(row: &str, theme: &Theme, mode: ColorMode) -> String {
    let row = super::widgets::unstyled(row);
    let Some(rest) = row.strip_prefix(' ') else {
        return row;
    };
    let Some((marker, label)) = rest.split_once(' ') else {
        return row;
    };
    let ink = theme.transcript_chrome();
    let (name, detail) = label
        .find(" · ")
        .or_else(|| label.find(" | "))
        .map_or((label, ""), |at| label.split_at(at));
    let color = if marker == "!" {
        theme.warn
    } else {
        ink.accent
    };
    format!(
        " {}{marker} {}{name}{}{detail}{}",
        theme::foreground(color, mode),
        theme::foreground(ink.text, mode),
        theme::foreground(ink.muted, mode),
        theme::reset(mode),
    )
}

fn composer_metrics(status: &Status, width: usize) -> String {
    let line = status.line(width);
    let (details, context) = line
        .rsplit_once("ctx ")
        .map_or((line.as_str(), None), |(left, right)| (left, Some(right)));
    let details = details
        .trim_end()
        .split(" │ ")
        .filter(|field| !matches!(*field, "cache 0" | "— tok/s" | "—"))
        .collect::<Vec<_>>()
        .join(" · ");
    match context {
        Some(bar) => {
            let context = format!("ctx {}", bar.replace(" │ ", " · "));
            format!(
                "{}{context}",
                super::widgets::fit(&details, width.saturating_sub(context.width()))
            )
        }
        None => super::widgets::fit(&details, width),
    }
}

fn composer_footer(status: &Status, width: usize, ascii: bool, notice: Option<&str>) -> String {
    let hint = if width >= 70 {
        if ascii {
            "Shift+End | Latest"
        } else {
            "Shift+End · Latest"
        }
    } else {
        "Shift+End"
    };
    let gap = if width < 28 { " " } else { "  " };
    let room = width.saturating_sub(1 + hint.width() + gap.len());
    if room == 0 {
        return clip(&format!(" {hint}"), width);
    }
    let details = notice.map_or_else(
        || composer_metrics(status, room),
        |text| super::widgets::fit(text, room),
    );
    format!(" {hint}{gap}{details}")
}

fn dim_between(from: Rgb, to: Rgb, weight: u16) -> Rgb {
    let blend =
        |a: u8, b: u8| ((u16::from(a) * weight + u16::from(b) * (100 - weight)) / 100) as u8;
    Rgb(
        blend(from.0, to.0),
        blend(from.1, to.1),
        blend(from.2, to.2),
    )
}

// Keep the numbers neutral. The green direction is explicit even on an
// ANSI-16 terminal, where the normal success shade would quantize to cyan.
fn token_arrow_markup(row: &str, theme: &Theme, mode: ColorMode, muted: &str) -> String {
    let green = if mode == ColorMode::Ansi16 {
        theme::foreground(Rgb(0, 255, 0), mode)
    } else {
        theme::foreground(theme.ok, mode)
    };
    let count = |text: &str| {
        let text = text.trim_start_matches('~');
        text.bytes().any(|b| b.is_ascii_digit())
            && text
                .bytes()
                .all(|b| b.is_ascii_digit() || matches!(b, b'.' | b'k' | b'M'))
    };
    row.split(" · ")
        .map(|part| {
            let trailing = part.len() - part.trim_end().len();
            let tokens = part
                .trim_end()
                .strip_suffix('↓')
                .and_then(|text| text.split_once("↑ "));
            if let Some((input, output)) =
                tokens.filter(|(left, right)| count(left) && count(right))
            {
                format!(
                    "{input}{green}↑{muted} {output}{green}↓{muted}{}",
                    " ".repeat(trailing)
                )
            } else {
                part.to_owned()
            }
        })
        .collect::<Vec<_>>()
        .join(" · ")
}

fn style_quiet_metrics(row: &str, theme: &Theme, mode: ColorMode) -> String {
    let muted_color = theme.tool_chrome().muted;
    let muted = theme::foreground(muted_color, mode);
    let warm = theme::foreground(orange_control(mode), mode);
    let yellow = theme::foreground(
        if mode == ColorMode::Ansi16 {
            Rgb(255, 255, 0)
        } else {
            Rgb(244, 215, 119)
        },
        mode,
    );
    let reset = theme::reset(mode);
    let mut styled = String::new();
    let mut details = row;
    if let Some(tail) = row.strip_prefix(" Shift+End") {
        styled.push_str(&format!(" {warm}Shift+End{muted}"));
        let caption = [" · Latest", " | Latest"]
            .into_iter()
            .find(|caption| tail.starts_with(caption))
            .unwrap_or("");
        styled.push_str(caption);
        details = &tail[caption.len()..];
    }
    let text = details.trim_start_matches(' ');
    styled.push_str(&muted);
    styled.push_str(&details[..details.len() - text.len()]);
    details = text;
    if let Some((model, tail)) = details.split_once(" · ") {
        if !model.ends_with('↓')
            && !model.ends_with('↑')
            && !["ctx ", "✓ ", "+ "]
                .iter()
                .any(|prefix| model.starts_with(prefix))
        {
            styled.push_str(&format!("{yellow}{model}{muted} · "));
            details = tail;
        }
    }
    if let Some((before, bar)) = details.rsplit_once("ctx ") {
        let filled = bar
            .chars()
            .take_while(|c| matches!(c, '▮' | '#'))
            .map(char::len_utf8)
            .sum::<usize>();
        let color = theme::foreground(dim_between(theme.ok, muted_color, 55), mode);
        styled.push_str(&token_arrow_markup(before, theme, mode, &muted));
        styled.push_str(&format!(
            "ctx {color}{}{muted}{}",
            &bar[..filled],
            &bar[filled..]
        ));
    } else {
        styled.push_str(&token_arrow_markup(details, theme, mode, &muted));
    }
    styled.push_str(reset);
    styled
}

/// Warm controls avoid magenta on the ANSI-16 fallback.
pub(super) fn orange_control(mode: ColorMode) -> Rgb {
    if mode == ColorMode::Ansi16 {
        Rgb(128, 128, 0)
    } else {
        Rgb(255, 159, 93)
    }
}

// Frame rows remain width-tested plain text. The composer only styles its own
// known markers and leaves prompt edges and all other widgets to their renderer.
pub(super) fn style_composer_row(
    row: &str,
    theme: &Theme,
    mode: ColorMode,
    elapsed_ms: u64,
) -> String {
    let row = super::widgets::unstyled(row);
    if let Some(notice) = row.strip_prefix(" ! ") {
        let marker = theme::foreground(theme.warn, mode);
        let muted = if mode == ColorMode::Ansi16 {
            Rgb(128, 128, 128)
        } else {
            theme.tool_chrome().muted
        };
        return format!(
            " {marker}! {}{notice}{}",
            theme::foreground(muted, mode),
            theme::reset(mode)
        );
    }
    let chrome = theme.tool_chrome();
    let muted = theme::foreground(chrome.muted, mode);
    let reset = theme::reset(mode);
    if row.starts_with(" Shift+End") || row.trim_start().starts_with("ctx ") {
        return style_quiet_metrics(&row, theme, mode);
    }
    if let Some(body) = row.strip_prefix(' ') {
        if let Some(marker) = body
            .chars()
            .next()
            .filter(|c| matches!(c, '✻' | '*' | '▪' | '=' | '!'))
        {
            let marker_len = marker.len_utf8();
            if let Some(content) = body[marker_len..].strip_prefix(' ') {
                let split = content.find("  ").unwrap_or(content.len());
                let (primary, secondary) = content.split_at(split);
                let is_tool = matches!(marker, '▪' | '=');
                let failed = is_tool && primary.starts_with("Tool failed");
                let reconnect = marker == '!';
                let accent = if failed {
                    theme.error
                } else if reconnect {
                    theme.warn
                } else if is_tool {
                    chrome.accent
                } else {
                    let pulse = [100, 92, 83, 78, 83, 92][((elapsed_ms / 150) % 6) as usize];
                    dim_between(theme.rose_soft, chrome.muted, pulse)
                };
                let label =
                    theme::foreground(if reconnect { theme.warn } else { chrome.text }, mode);
                let accent = theme::foreground(accent, mode);
                let surface = if is_tool {
                    theme::background(chrome.surface, mode)
                } else {
                    String::new()
                };
                return format!(
                    " {surface}{accent}{marker} {label}{primary}{reset}{muted}{secondary}{reset}"
                );
            }
        }
    }
    super::widgets::style_live_row(&row, theme, mode, elapsed_ms)
}

// A selected slash-menu choice sits above the input. Color only its marker
// and command name; the typed command inside the protected frame keeps its
// established coloring.
fn style_slash_popup_choice(row: &str, theme: &Theme, mode: ColorMode) -> Option<String> {
    let tail = row.strip_prefix(" › /")?;
    let end = tail.find(char::is_whitespace).unwrap_or(tail.len());
    if end == 0 {
        return None;
    }
    let accent = theme::foreground(theme.transcript_chrome().accent, mode);
    let muted = theme::foreground(theme.transcript_chrome().muted, mode);
    Some(format!(
        " {accent}› /{}{muted}{}{}",
        &tail[..end],
        &tail[end..],
        theme::reset(mode),
    ))
}

// Only these existing left-edge cells take the new accent. Keep the existing
// renderer for every other cell, including slash command text and the caret.
fn style_prompt_accent(
    row: &str,
    outline: bool,
    theme: &Theme,
    mode: ColorMode,
    elapsed_ms: u64,
) -> String {
    if theme.has_black_canvas() {
        return style_composer_row(row, theme, mode, elapsed_ms);
    }
    let accent = theme.transcript_chrome().accent;
    if outline {
        let mut edge_theme = theme.clone();
        edge_theme.rose = accent;
        return style_composer_row(row, &edge_theme, mode, elapsed_ms);
    }
    let styled = style_composer_row(row, theme, mode, elapsed_ms);
    let rose = theme::foreground(theme.rose, mode);
    let amber = theme::foreground(accent, mode);
    styled.replacen(&format!("{rose}›"), &format!("{amber}›"), 1)
}

/// Cursor-aware projection ready to paint without provider or filesystem work.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Frame {
    /// Visible logical rows, each constrained to the terminal width.
    pub lines: Vec<String>,
    /// Optional input cursor location, row then column.
    pub cursor: Option<(usize, usize)>,
}
impl Frame {
    // Recognize the actual input frame, not arbitrary bordered status cards.
    fn input_outline(&self, styled_prefix: usize) -> Option<(usize, usize)> {
        let (cursor_row, _) = self.cursor?;
        let rows = self.lines.get(styled_prefix..cursor_row)?;
        let top = styled_prefix
            + rows.iter().rposition(|row| {
                (row.starts_with('╭') && row.ends_with('╮'))
                    || (row.starts_with('+') && row.ends_with('+'))
            })?;
        if !self.lines.get(top + 1)?.starts_with(" › ") {
            return None;
        }
        let bottom = cursor_row
            + self.lines.get(cursor_row..)?.iter().position(|row| {
                (row.starts_with('╰') && row.ends_with('╯'))
                    || (row.starts_with('+') && row.ends_with('+'))
            })?;
        Some((top, bottom))
    }

    fn activity_index(&self, styled_prefix: usize, outline_top: usize) -> Option<usize> {
        let rows = self.lines.get(styled_prefix..outline_top)?;
        let caption = rows.iter().rposition(|row| !row.is_empty())?;
        let label = &rows[caption];
        is_activity_caption(label).then_some(styled_prefix + caption)
    }

    /// Build a live input and status area, scrolling tall prompts around the cursor.
    pub fn input(editor: &Editor, status: &Status, width: usize, height: usize) -> Self {
        Self::input_with_scroll(editor, status, width, height, false)
    }

    pub(super) fn input_with_scroll(
        editor: &Editor,
        status: &Status,
        width: usize,
        height: usize,
        _scrolled_back: bool,
    ) -> Self {
        let width = width.max(1);
        let height = height.max(1);
        if width < 8 || height < 5 {
            return Self {
                lines: vec![composer_footer(
                    status,
                    width,
                    super::widgets::Glyphs::detect().ascii,
                    None,
                )],
                cursor: None,
            };
        }
        let glyphs = super::widgets::Glyphs::detect();
        let view = editor.view(width.saturating_sub(4).max(1));
        // Thinking, tools, retry and streaming share the same two rows
        // (one line and a separator). Changing phases must not move the chat.
        let activity = activity_row(status, width, glyphs.ascii);
        let activity_gap = height >= 8;
        let activity_rows = usize::from(activity.is_some()) * (1 + usize::from(activity_gap));
        let show_divider = height >= 7;
        let footer_rows = 1 + usize::from(show_divider);
        let agent_rows = status
            .subagents
            .len()
            .min(3)
            .min(height.saturating_sub(8 + activity_rows));
        let capacity = height
            .saturating_sub(2 + footer_rows + activity_rows + agent_rows)
            .clamp(1, 12);
        let start = (view.cursor_row + 1).saturating_sub(capacity);
        let body = view
            .lines
            .iter()
            .skip(start)
            .take(capacity)
            .map(|text| {
                if text.is_empty() && view.lines.len() == 1 {
                    "Ask or / for commands".to_owned()
                } else {
                    text.clone()
                }
            })
            .collect::<Vec<_>>();
        let footer = format!("{} · shift+tab", status.permission);
        let mut lines = super::widgets::Frame {
            title: "",
            footer: &footer,
            glyphs,
        }
        .render(&body, width);
        for (index, row) in lines.iter_mut().skip(1).take(body.len()).enumerate() {
            let content = body.get(index).map(String::as_str).unwrap_or("");
            let prefix = if index == 0 {
                " › "
            } else if glyphs.ascii {
                "|  "
            } else {
                "│  "
            };
            let edge = if glyphs.ascii { '|' } else { '│' };
            *row = format!(
                "{prefix}{}{edge}",
                super::widgets::fit(content, width.saturating_sub(4))
            );
        }
        let mut cursor = Some((
            view.cursor_row - start + 1,
            (view.cursor_col + 3).min(width - 2),
        ));
        if let Some(activity) = activity {
            if let Some((row, _)) = &mut cursor {
                *row += activity_rows;
            }
            lines.insert(0, activity);
            if activity_gap {
                lines.insert(1, String::new());
            }
        }
        let hint_line = if status.busy {
            String::new()
        } else if let Some(toast) = &status.toast {
            clip(&format!(" ! {toast}"), width)
        } else {
            String::new()
        };
        if !hint_line.is_empty() && lines.len() + footer_rows + agent_rows < height {
            lines.push(hint_line);
        }
        let copy_notice = status.copied_chars.map(|count| {
            let word = if count == 1 {
                "character"
            } else {
                "characters"
            };
            clip(
                &format!(
                    "  {} Copied · {count} {word}",
                    if glyphs.ascii { "+" } else { "✓" }
                ),
                width,
            )
        });
        lines.push(composer_footer(
            status,
            width,
            glyphs.ascii,
            copy_notice.as_deref(),
        ));
        if show_divider {
            lines.push(super::widgets::divider(width, glyphs));
        }
        for run in status.subagents.iter().rev().take(agent_rows).rev() {
            let (mark, state) = match run.state {
                crate::agent::agency::SubagentRunState::Running => (
                    subagent_spinner(status.elapsed_millis, glyphs.ascii),
                    run.current_tool.as_deref().unwrap_or("Thinking…"),
                ),
                crate::agent::agency::SubagentRunState::Completed => {
                    (if glyphs.ascii { "+" } else { "✓" }, "Done")
                }
                crate::agent::agency::SubagentRunState::Failed => {
                    (if glyphs.ascii { "x" } else { "×" }, "Failed")
                }
            };
            lines.push(clip(
                &format!(
                    "  {mark} {} · {} · {state} · {}↓",
                    super::plain(&run.name),
                    super::plain(&run.task),
                    super::statusbar::compact(run.tokens)
                )
                .replace('\n', " "),
                width,
            ));
        }
        if editor.completion_open() {
            let room = height.saturating_sub(lines.len() + 4).min(9);
            if room > 0 {
                let popup = super::commands::popup(
                    editor.text(),
                    editor.completion_selected(),
                    width,
                    room,
                );
                if let Some((row, _)) = &mut cursor {
                    *row += popup.len();
                }
                lines.splice(0..0, popup);
            }
        }
        Self { lines, cursor }
    }
}

/// Incremental painter that never enters alternate screen or captures mouse input.
pub struct Renderer<W: Write> {
    writer: BufWriter<W>,
    viewport: Option<super::viewport::Viewport>,
    in_sync: bool,
    live_rows: usize,
    live_lines: Vec<String>,
    live_cursor: Option<(usize, usize)>,
    live_valid: bool,
    live_bottom: bool,
    reserve_bottom: bool,
    remaining_bottom: Option<usize>,
    force_redraw: bool,
    cursor_saved: bool,
    size: (usize, usize),
    theme: Theme,
    mode: ColorMode,
    activity_millis: u64,
    interactive: bool,
    kitty_graphics: bool,
    kitty_logo_loaded: bool,
    kitty_logo_position: Option<(usize, usize)>,
    capabilities: Capabilities,
}
impl<W: Write> Renderer<W> {
    /// Create an output sink with historical synchronized byte output.
    /// Noninteractive mode writes finalized text only. Runtime callers should use
    /// `with_capabilities` with detected policy instead of assuming support.
    pub fn new(writer: W, width: usize, height: usize, mode: ColorMode, interactive: bool) -> Self {
        Self::with_capabilities(
            writer,
            width,
            height,
            mode,
            interactive,
            Capabilities {
                synchronized_output: true,
                ..Capabilities::default()
            },
        )
    }
    /// Create an output sink with explicit, deterministic extension policy.
    pub fn with_capabilities(
        writer: W,
        width: usize,
        height: usize,
        mode: ColorMode,
        interactive: bool,
        capabilities: Capabilities,
    ) -> Self {
        Self {
            writer: BufWriter::with_capacity(64 * 1024, writer),
            viewport: None,
            in_sync: false,
            live_rows: 0,
            live_lines: Vec::new(),
            live_cursor: None,
            live_valid: false,
            live_bottom: false,
            reserve_bottom: false,
            remaining_bottom: None,
            force_redraw: false,
            cursor_saved: false,
            size: (width.max(1), height.max(1)),
            theme: Theme::default(),
            mode,
            activity_millis: 0,
            interactive,
            kitty_graphics: interactive && kitty_graphics_available(),
            kitty_logo_loaded: false,
            kitty_logo_position: None,
            capabilities,
        }
    }
    /// Use a fixed composer with mouse scrolling and selection.
    pub fn enable_viewport(&mut self) -> io::Result<()> {
        self.viewport = Some(super::viewport::Viewport::default());
        self.writer
            .write_all(b"\x1b[2J\x1b[H\x1b[?1002h\x1b[?1006h")?;
        self.writer.flush()
    }
    pub(super) fn heading_visible(&self) -> bool {
        self.viewport
            .as_ref()
            .is_some_and(super::viewport::Viewport::heading_visible)
    }
    pub(super) fn set_heading(&mut self, rows: &[String]) -> io::Result<()> {
        if let Some(viewport) = &mut self.viewport {
            viewport.set_heading(rows);
            Ok(())
        } else {
            self.finalize_styled(rows)
        }
    }

    pub(super) fn replace_heading_mark(&mut self, rows: &[String]) {
        if let Some(viewport) = &mut self.viewport {
            viewport.replace_heading_mark(rows);
        }
    }

    pub(super) fn start_replay(&mut self) {
        if let Some(viewport) = &mut self.viewport {
            viewport.start_replay();
        }
    }

    pub(super) fn near_replay_start(&self) -> bool {
        self.viewport
            .as_ref()
            .is_some_and(super::viewport::Viewport::near_replay_start)
    }

    pub(super) fn prepend_replay(&mut self, rows: Vec<String>) {
        if let Some(viewport) = &mut self.viewport {
            viewport.prepend_replay(rows);
        }
    }

    /// Apply a mouse gesture to the conversation viewport.
    pub fn mouse(&mut self, event: crossterm::event::MouseEvent) {
        if let Some(viewport) = &mut self.viewport {
            viewport.mouse(event);
        }
    }
    /// Scroll the conversation by lines, matching Codex's pager keymap.
    pub fn scroll_lines(&mut self, rows: isize) {
        if let Some(viewport) = &mut self.viewport {
            viewport.scroll_lines(rows);
        }
    }
    /// Scroll the conversation by whole visible pages.
    pub fn scroll_page(&mut self, pages: isize) {
        if let Some(viewport) = &mut self.viewport {
            let rows = viewport.page_rows().saturating_sub(1).max(1) as isize;
            viewport.scroll_lines(rows.saturating_mul(pages));
        }
    }
    /// Return to the live tail after reading history.
    pub fn scroll_to_bottom(&mut self) {
        if let Some(viewport) = &mut self.viewport {
            viewport.scroll_to_bottom();
        }
    }
    /// Whether the operator scrolled away from the live tail.
    pub fn scrolled_back(&self) -> bool {
        self.viewport
            .as_ref()
            .is_some_and(super::viewport::Viewport::scrolled_back)
    }
    /// Rows moved per mouse-wheel notch.
    pub fn set_scroll_step(&mut self, step: usize) {
        if let Some(viewport) = &mut self.viewport {
            viewport.set_scroll_step(step);
        }
    }
    /// Clear stale mouse highlighting when keyboard input resumes.
    pub fn clear_selection(&mut self) {
        if let Some(viewport) = &mut self.viewport {
            viewport.clear_selection();
        }
    }
    /// Enable or disable mouse wheel scroll animation.
    pub fn set_scroll_animation(&mut self, enabled: bool) {
        if let Some(viewport) = &mut self.viewport {
            viewport.set_scroll_animation(enabled);
        }
    }
    /// Whether the viewport has another scrolling animation frame.
    pub fn scroll_pending(&self) -> bool {
        self.viewport
            .as_ref()
            .is_some_and(super::viewport::Viewport::scroll_pending)
    }
    /// Copy a settled selection to terminals supporting OSC 52.
    pub fn copy_selection_if_due(&mut self) -> io::Result<Option<usize>> {
        if let Some(viewport) = &mut self.viewport {
            return viewport.copy_if_due(&mut self.writer);
        }
        Ok(None)
    }
    /// Update geometry; the next event-driven paint reflows its frame.
    pub fn resize(&mut self, width: usize, height: usize) {
        self.size = (width.max(1), height.max(1));
        self.invalidate();
    }

    /// Repaint even when the frame contents have not changed.
    pub(super) fn invalidate(&mut self) {
        self.force_redraw = true;
        if let Some(viewport) = &mut self.viewport {
            viewport.invalidate();
        }
    }
    /// Apply a selected palette to subsequent live and finalized output.
    pub fn set_theme(&mut self, theme: Theme) {
        self.theme = theme;
    }
    /// Current terminal width and height.
    pub fn size(&self) -> (usize, usize) {
        self.size
    }
    /// Color capability selected for this renderer.
    pub fn color_mode(&self) -> ColorMode {
        self.mode
    }
    fn clear_live(&mut self) -> io::Result<()> {
        self.live_bottom = false;
        if self.cursor_saved {
            self.writer.write_all(b"\x1b8")?;
            self.cursor_saved = false;
        }
        if self.live_rows > 0 {
            write!(self.writer, "\r\x1b[{}A", self.live_rows)?;
            for row in 0..self.live_rows {
                self.writer.write_all(b"\x1b[2K")?;
                if row + 1 < self.live_rows {
                    self.writer.write_all(b"\x1b[1B\r")?;
                }
            }
            if self.live_rows > 1 {
                write!(self.writer, "\x1b[{}A", self.live_rows - 1)?;
            }
            self.live_rows = 0;
        }
        self.live_lines.clear();
        self.live_cursor = None;
        self.live_valid = false;
        Ok(())
    }
    fn sync(&mut self, body: impl FnOnce(&mut Self) -> io::Result<()>) -> io::Result<()> {
        if self.in_sync {
            return body(self);
        }
        if !self.capabilities.synchronized_output {
            let result = body(self);
            return result.and(self.writer.flush());
        }
        self.writer.queue(BeginSynchronizedUpdate)?;
        self.in_sync = true;
        let result = body(self);
        self.in_sync = false;
        // Close even when body fails so a recoverable write never strands sync mode.
        let close = self
            .writer
            .queue(EndSynchronizedUpdate)
            .and_then(|writer| writer.flush());
        result.and(close)
    }
    fn begin_output(&mut self, rows: usize) {
        if self.live_bottom && self.live_rows > 0 {
            self.reserve_bottom = true;
            self.remaining_bottom = Some(self.live_rows);
        }
        if let Some(remaining) = &mut self.remaining_bottom {
            *remaining = remaining.saturating_sub(rows);
        }
    }
    /// Permanently append text to native scrollback and remove the previous live area.
    pub fn finalize(&mut self, text: &str) -> io::Result<()> {
        let text = super::plain(text);
        if let Some(viewport) = &mut self.viewport {
            let rows = text
                .split('\n')
                .map(|line| super::widgets::style_frame_row(line, &self.theme, self.mode))
                .collect::<Vec<_>>();
            viewport.append(&rows);
            return Ok(());
        }
        if !self.interactive {
            writeln!(self.writer, "{text}")?;
            return self.writer.flush();
        }
        self.sync(|this| {
            this.begin_output(text.split('\n').count());
            this.clear_live()?;
            for line in text.split('\n') {
                let line = super::widgets::style_frame_row(line, &this.theme, this.mode);
                write!(this.writer, "{line}\x1b[0m\r\n")?;
            }
            Ok(())
        })
    }
    /// Append pre-sized, trusted theme-generated rows, preserving their color escapes.
    /// Never pass provider or user text to this method.
    pub fn finalize_styled(&mut self, rows: &[String]) -> io::Result<()> {
        if let Some(viewport) = &mut self.viewport {
            viewport.append(rows);
            return Ok(());
        }
        if !self.interactive {
            return self.finalize(&rows.join("\n"));
        }
        self.sync(|this| {
            this.begin_output(rows.len());
            this.clear_live()?;
            for row in rows {
                write!(this.writer, "{row}\x1b[0m\r\n")?;
            }
            Ok(())
        })
    }
    /// Keep adjacent compact tool rows in a single transcript block.
    pub(super) fn finalize_tool_group(&mut self, rows: &[String]) -> io::Result<()> {
        if let Some(viewport) = &mut self.viewport {
            viewport.append_tool_group(rows);
            return Ok(());
        }
        let mut block = Vec::new();
        super::tool_card::append_compact_group(&mut block, rows, false);
        self.finalize_styled(&block)
    }

    pub(super) fn tool_block_has_gap(&self) -> bool {
        self.viewport
            .as_ref()
            .is_some_and(super::viewport::Viewport::tool_block_has_gap)
    }

    /// Append a command or notification card with a yellow outline.
    pub fn finalize_card(&mut self, rows: &[String]) -> io::Result<()> {
        if !self.interactive {
            return self.finalize(&rows.join("\n"));
        }
        let yellow = crate::theme::foreground(self.theme.warn, self.mode);
        let reset = crate::theme::reset(self.mode);
        let styled = rows
            .iter()
            .map(|row| {
                let row = super::plain(row);
                if row.starts_with(['╭', '╰', '+']) {
                    format!("{yellow}{row}{reset}")
                } else if (row.starts_with('│') && row.ends_with('│'))
                    || (row.starts_with('|') && row.ends_with('|'))
                {
                    let first = row.chars().next().unwrap_or(' ');
                    let last = row.chars().last().unwrap_or(' ');
                    let inner = &row[first.len_utf8()..row.len() - last.len_utf8()];
                    format!("{yellow}{first}{reset}{inner}{yellow}{last}{reset}")
                } else {
                    row
                }
            })
            .collect::<Vec<_>>();
        self.finalize_styled(&styled)
    }
    /// Append an information panel to scrollback so later conversation pushes it upward.
    pub fn finalize_panel(
        &mut self,
        rows: &[String],
        logo_png: &[u8],
        logo_row: usize,
        logo_column: usize,
        panel_height: usize,
    ) -> io::Result<()> {
        if !self.interactive {
            return self.finalize(&rows.join("\n"));
        }
        self.sync(|this| {
            this.begin_output(rows.len());
            this.clear_live()?;
            for (index, row) in rows.iter().enumerate() {
                let text = clip(row, this.size.0.saturating_sub(1).max(1));
                let styled = super::widgets::style_frame_row_with_panel(
                    &text,
                    &this.theme,
                    this.mode,
                    index < panel_height,
                );
                write!(this.writer, "{styled}\x1b[0m\r\n")?;
            }
            this.writer.write_all(b"\x1b7")?;
            this.place_kitty_logo(InlineLogo {
                png: logo_png,
                row: logo_row,
                column: logo_column,
            })?;
            this.writer.write_all(b"\x1b8")?;
            Ok(())
        })
    }
    /// Clear visible rows and scrollback before beginning a fresh conversation.
    pub fn clear_terminal(&mut self) -> io::Result<()> {
        if let Some(viewport) = &mut self.viewport {
            viewport.clear();
            return Ok(());
        }
        self.sync(|this| {
            this.clear_live()?;
            this.clear_kitty_logo()?;
            this.writer
                .write_all(super::term::CLEAR_SCREEN.as_bytes())?;
            this.reserve_bottom = false;
            this.remaining_bottom = None;
            this.writer.flush()
        })
    }
    /// Paint pre-sized, trusted theme-generated rows, preserving color escapes.
    /// Never pass provider or user text to this method.
    pub fn paint_styled(&mut self, frame: &Frame) -> io::Result<()> {
        self.paint_inner(frame, true, 0, None, None, false)
    }
    /// Paint only the mutable tail; callers coalesce stream updates before invoking it.
    pub fn paint(&mut self, frame: &Frame) -> io::Result<()> {
        self.paint_inner(frame, false, 0, None, None, false)
    }
    /// Paint the mutable tail at the bottom of the terminal.
    pub fn paint_bottom(&mut self, frame: &Frame) -> io::Result<()> {
        self.paint_inner(frame, false, 0, None, None, true)
    }
    /// Paint trusted styled response rows above the ordinary bottom composer.
    pub fn paint_bottom_with_styled_prefix(
        &mut self,
        frame: &Frame,
        prefix: usize,
    ) -> io::Result<()> {
        self.paint_inner(frame, false, prefix, None, None, true)
    }
    /// Paint the conversation and composer at the current position in scrollback.
    pub fn paint_flow_with_styled_prefix(
        &mut self,
        frame: &Frame,
        prefix: usize,
    ) -> io::Result<()> {
        self.paint_inner(frame, false, prefix, None, None, false)
    }
    /// Retain rendered lines of an unvalidated reply so the viewport can
    /// scroll through the draft without publishing it to the transcript.
    pub(super) fn stage_response_rows(&mut self, rows: &[String]) {
        if let Some(viewport) = &mut self.viewport {
            viewport.append_draft(rows);
        }
    }

    pub(super) fn set_draft_receipt(&mut self, row: Option<String>) {
        if let Some(viewport) = &mut self.viewport {
            viewport.set_draft_receipt(row);
        }
    }

    pub(super) fn discard_response_rows(&mut self) {
        if let Some(viewport) = &mut self.viewport {
            viewport.discard_draft();
        }
    }

    pub(super) fn commit_response_rows(&mut self) {
        if let Some(viewport) = &mut self.viewport {
            viewport.commit_draft();
        }
    }

    /// Append stable streamed rows and continue the conversation in place.
    pub fn paint_stream_flow(
        &mut self,
        finalized: &[String],
        frame: &Frame,
        prefix: usize,
    ) -> io::Result<()> {
        if let Some(viewport) = &mut self.viewport {
            viewport.append(finalized);
            return self.paint_flow_with_styled_prefix(frame, prefix);
        }
        if !self.interactive {
            return if finalized.is_empty() {
                Ok(())
            } else {
                self.finalize_styled(finalized)
            };
        }
        if finalized.is_empty() {
            return self.paint_flow_with_styled_prefix(frame, prefix);
        }
        if self.live_valid
            && !self.live_bottom
            && !self.force_redraw
            && finalized.len() < self.live_rows
            && finalized
                .iter()
                .zip(&self.live_lines)
                .all(|(new, old)| super::widgets::unstyled(new) == super::widgets::unstyled(old))
        {
            self.live_lines.drain(..finalized.len());
            self.live_rows -= finalized.len();
            self.live_cursor = None;
            return self.paint_flow_with_styled_prefix(frame, prefix);
        }
        self.sync(|this| {
            this.finalize_styled(finalized)?;
            this.paint_flow_with_styled_prefix(frame, prefix)
        })
    }
    /// Append stable streamed rows and repaint their live continuation together.
    pub fn paint_stream(
        &mut self,
        finalized: &[String],
        frame: &Frame,
        prefix: usize,
    ) -> io::Result<()> {
        if !self.interactive {
            return if finalized.is_empty() {
                Ok(())
            } else {
                self.finalize_styled(finalized)
            };
        }
        if finalized.is_empty() {
            return self.paint_bottom_with_styled_prefix(frame, prefix);
        }
        // Already-visible stable rows can become scrollback in place. Keeping
        // the remaining rows on screen avoids erasing the response every time
        // a new line moves out of the live area.
        if self.live_valid
            && self.live_bottom
            && !self.force_redraw
            && !self.reserve_bottom
            && finalized.len() < self.live_rows
            && finalized
                .iter()
                .zip(&self.live_lines)
                .all(|(new, old)| super::widgets::unstyled(new) == super::widgets::unstyled(old))
        {
            self.live_lines.drain(..finalized.len());
            self.live_rows -= finalized.len();
            self.live_cursor = None;
            return self.paint_bottom_with_styled_prefix(frame, prefix);
        }
        self.sync(|this| {
            this.finalize_styled(finalized)?;
            this.paint_bottom_with_styled_prefix(frame, prefix)
        })
    }
    /// Paint the live frame with its tinted information panel and source logo.
    pub fn paint_with_chrome(
        &mut self,
        frame: &Frame,
        logo_png: &[u8],
        logo_row: usize,
        logo_column: usize,
        panel_row: usize,
        panel_height: usize,
    ) -> io::Result<()> {
        self.paint_inner(
            frame,
            false,
            0,
            Some(InlineLogo {
                png: logo_png,
                row: logo_row,
                column: logo_column,
            }),
            Some(InlinePanel {
                row: panel_row,
                height: panel_height,
            }),
            false,
        )
    }
    /// Set the animation phase used by the live activity indicator.
    pub fn set_activity_elapsed(&mut self, milliseconds: u64) {
        self.activity_millis = milliseconds;
    }

    fn paint_inner(
        &mut self,
        frame: &Frame,
        styled: bool,
        styled_prefix: usize,
        logo: Option<InlineLogo<'_>>,
        panel: Option<InlinePanel>,
        bottom: bool,
    ) -> io::Result<()> {
        let outline = if !styled && panel.is_none() {
            frame.input_outline(styled_prefix)
        } else {
            None
        };
        let activity = outline.and_then(|(top, _)| frame.activity_index(styled_prefix, top));
        let paint_composer = |index, row: &str, theme: &Theme, mode, elapsed| {
            if Some(index) == activity {
                style_activity_row(row, theme, mode)
            } else if let Some((top, bottom)) = outline {
                if index == top || index == bottom {
                    style_prompt_accent(row, true, theme, mode, elapsed)
                } else if index == top + 1 {
                    style_prompt_accent(row, false, theme, mode, elapsed)
                } else if index < top {
                    style_slash_popup_choice(row, theme, mode)
                        .unwrap_or_else(|| style_composer_row(row, theme, mode, elapsed))
                } else {
                    style_composer_row(row, theme, mode, elapsed)
                }
            } else {
                style_composer_row(row, theme, mode, elapsed)
            }
        };
        if let Some(viewport) = &mut self.viewport {
            let mut frame = frame.clone();
            for (index, row) in frame.lines.iter_mut().enumerate() {
                if !styled && index >= styled_prefix {
                    *row = paint_composer(index, row, &self.theme, self.mode, self.activity_millis);
                }
            }
            viewport.set_frame(&frame, styled_prefix);
            return viewport.draw_with_canvas(
                &mut self.writer,
                self.size,
                self.theme.canvas_style(self.mode),
            );
        }
        if !self.interactive {
            return Ok(());
        }
        let rows = frame.lines.len().min(self.size.1);
        let lines = frame
            .lines
            .iter()
            .take(rows)
            .enumerate()
            .map(|(index, line)| {
                if styled || index < styled_prefix {
                    return line.clone();
                }
                let text = clip(line, self.size.0.saturating_sub(1).max(1));
                let solid_panel = panel.is_some_and(|panel| {
                    index >= panel.row && index < panel.row.saturating_add(panel.height)
                });
                if solid_panel {
                    super::widgets::style_info_panel_row(&text, &self.theme, self.mode)
                } else {
                    paint_composer(index, &text, &self.theme, self.mode, self.activity_millis)
                }
            })
            .collect::<Vec<_>>();
        let logo_position = logo.map(|logo| (logo.row, logo.column));
        let logo_ready = logo_position.is_none_or(|position| {
            !self.kitty_graphics || self.kitty_logo_position == Some(position)
        });
        if self.live_valid
            && !self.force_redraw
            && self.live_lines == lines
            && self.live_cursor == frame.cursor
            && logo_ready
        {
            return Ok(());
        }
        if !bottom
            && self.live_valid
            && !self.live_bottom
            && !self.force_redraw
            && logo.is_none()
            && panel.is_none()
        {
            return self.sync(|this| {
                if this.cursor_saved {
                    this.writer.write_all(b"\x1b8")?;
                    this.cursor_saved = false;
                }
                if this.live_rows > 0 {
                    write!(this.writer, "\r\x1b[{}A", this.live_rows)?;
                }
                for (index, line) in lines.iter().enumerate() {
                    if this.live_lines.get(index) != Some(line) {
                        write!(this.writer, "{line}\x1b[0m\x1b[K")?;
                    }
                    this.writer.write_all(b"\r\n")?;
                }
                let shrink = this.live_rows.saturating_sub(lines.len());
                for index in 0..shrink {
                    this.writer.write_all(b"\x1b[2K")?;
                    if index + 1 < shrink {
                        this.writer.write_all(b"\x1b[1B\r")?;
                    }
                }
                if shrink > 1 {
                    write!(this.writer, "\x1b[{}A", shrink - 1)?;
                }
                this.live_rows = lines.len();
                this.live_lines = lines;
                this.live_cursor = frame.cursor;
                if let Some((row, col)) = frame.cursor.filter(|(row, _)| *row < this.live_rows) {
                    write!(this.writer, "\x1b7\x1b[{}A\r", this.live_rows - row)?;
                    let col = col.min(this.size.0 - 1);
                    if col > 0 {
                        write!(this.writer, "\x1b[{col}C")?;
                    }
                    this.writer.write_all(b"\x1b[?25h")?;
                    this.cursor_saved = true;
                } else {
                    this.writer.write_all(b"\x1b[?25l")?;
                }
                Ok(())
            });
        }
        if bottom && this_can_update_in_place(self, &lines) {
            return self.sync(|this| {
                if this.cursor_saved {
                    this.writer.write_all(b"\x1b8")?;
                    this.cursor_saved = false;
                }
                let old_rows = this.live_rows;
                let growth = lines.len().saturating_sub(old_rows);
                let shrink = old_rows.saturating_sub(lines.len());
                if growth > 0 {
                    write!(this.writer, "\x1b[{};1H", this.size.1)?;
                    for _ in 0..growth {
                        this.writer.write_all(b"\r\n")?;
                    }
                }
                let old_start = this.size.1.saturating_sub(old_rows).max(1);
                for index in 0..shrink {
                    write!(this.writer, "\x1b[{};1H\x1b[2K", old_start + index)?;
                }
                let start = this.size.1.saturating_sub(lines.len()).max(1);
                for (index, line) in lines.iter().enumerate() {
                    let previous = this.live_lines.get(index + shrink).map(String::as_str);
                    if previous != Some(line.as_str()) {
                        write!(this.writer, "\x1b[{};1H{line}\x1b[0m\x1b[K", start + index)?;
                    }
                }
                this.live_rows = lines.len();
                this.live_lines = lines;
                this.live_cursor = frame.cursor;
                write!(this.writer, "\x1b[{};1H", this.size.1)?;
                if let Some((row, col)) = frame.cursor.filter(|(row, _)| *row < this.live_rows) {
                    write!(this.writer, "\x1b7\x1b[{}A\r", this.live_rows - row)?;
                    let col = col.min(this.size.0 - 1);
                    if col > 0 {
                        write!(this.writer, "\x1b[{col}C")?;
                    }
                    this.writer.write_all(b"\x1b[?25h")?;
                    this.cursor_saved = true;
                } else {
                    this.writer.write_all(b"\x1b[?25l")?;
                }
                Ok(())
            });
        }
        self.sync(|this| {
            let row_count_changed = this.live_valid && this.live_rows != lines.len();
            let bottom_growth =
                if bottom && this.live_bottom && this.live_valid && !this.force_redraw {
                    lines.len().saturating_sub(this.live_rows)
                } else {
                    0
                };
            if this.force_redraw || row_count_changed {
                this.clear_live()?;
                this.force_redraw = false;
            }
            if bottom_growth > 0 {
                // A taller live area must scroll older conversation up, not paint over it.
                write!(this.writer, "\x1b[{};1H", this.size.1)?;
                for _ in 0..bottom_growth {
                    this.writer.write_all(b"\r\n")?;
                }
            }
            if this.cursor_saved {
                this.writer.write_all(b"\x1b8")?;
                this.cursor_saved = false;
            }
            if this.live_rows > 0 {
                write!(this.writer, "\r\x1b[{}A", this.live_rows)?;
            } else {
                this.writer.write_all(b"\r")?;
            }
            if bottom && this.reserve_bottom {
                // Make room below newly finalized scrollback before anchoring the composer.
                for _ in 0..lines.len() {
                    this.writer.write_all(b"\r\n")?;
                }
                let gap = this
                    .remaining_bottom
                    .take()
                    .unwrap_or(0)
                    .saturating_sub(lines.len());
                if gap > 0 {
                    // The finished live area may be taller than the new composer.
                    // Move its conversation down into the unused cleared space.
                    write!(this.writer, "\x1b[{gap}T")?;
                }
                this.reserve_bottom = false;
            }
            if bottom {
                write!(
                    this.writer,
                    "\x1b[{};1H",
                    this.size.1.saturating_sub(lines.len()).max(1)
                )?;
            }
            for (index, line) in lines.iter().enumerate() {
                let previous = this.live_lines.get(index).map(String::as_str).unwrap_or("");
                if line != previous {
                    write!(this.writer, "\x1b[2K{line}\x1b[0m")?;
                }
                this.writer.write_all(b"\r\n")?;
            }
            if let Some(logo) = logo {
                this.writer.write_all(b"\x1b7")?;
                this.place_kitty_logo(logo)?;
                this.writer.write_all(b"\x1b8")?;
            }
            this.live_rows = lines.len();
            this.live_lines = lines;
            this.live_cursor = frame.cursor;
            this.live_valid = true;
            this.live_bottom = bottom;
            if let Some((row, col)) = frame.cursor.filter(|(row, _)| *row < this.live_rows) {
                // Save the end of the live area, then place the cursor in the composer.
                write!(this.writer, "\x1b7\x1b[{}A\r", this.live_rows - row)?;
                let col = col.min(this.size.0 - 1);
                if col > 0 {
                    write!(this.writer, "\x1b[{col}C")?;
                }
                this.writer.write_all(b"\x1b[?25h")?;
                this.cursor_saved = true;
            } else {
                this.writer.write_all(b"\x1b[?25l")?;
            }
            Ok(())
        })
    }
    fn place_kitty_logo(&mut self, logo: InlineLogo<'_>) -> io::Result<()> {
        if !self.kitty_graphics || logo.row + LOGO_ROWS > self.size.1 {
            return Ok(());
        }
        let position = (logo.row, logo.column);
        if self.kitty_logo_position == Some(position) {
            return Ok(());
        }
        if self.kitty_logo_loaded {
            write!(self.writer, "\x1b_Ga=d,d=p,i={KITTY_LOGO_ID}\x1b\\")?;
        } else {
            transmit_kitty_png(&mut self.writer, KITTY_LOGO_ID, logo.png)?;
            self.kitty_logo_loaded = true;
        }
        write!(
            self.writer,
            "\x1b[{};{}H\x1b_Ga=p,i={KITTY_LOGO_ID},c={LOGO_COLUMNS},r={LOGO_ROWS},z=1,C=1\x1b\\",
            logo.row + 1,
            logo.column + 1
        )?;
        self.kitty_logo_position = Some(position);
        Ok(())
    }
    fn clear_kitty_logo(&mut self) -> io::Result<()> {
        if self.kitty_graphics && self.kitty_logo_loaded {
            write!(self.writer, "\x1b_Ga=d,d=i,i={KITTY_LOGO_ID}\x1b\\")?;
        }
        self.kitty_logo_loaded = false;
        self.kitty_logo_position = None;
        Ok(())
    }
    /// Return the output sink, useful for deterministic byte-level assertions.
    pub fn into_inner(self) -> W {
        self.writer.into_parts().0
    }
}

fn this_can_update_in_place<W: Write>(renderer: &Renderer<W>, lines: &[String]) -> bool {
    renderer.live_valid
        && renderer.live_bottom
        && !renderer.force_redraw
        && !renderer.reserve_bottom
        && lines.len() < renderer.size.1
}

fn transmit_kitty_png(writer: &mut impl Write, id: u32, png: &[u8]) -> io::Result<()> {
    let encoded = STANDARD.encode(png);
    let chunks = encoded.as_bytes().chunks(KITTY_CHUNK_SIZE);
    let count = chunks.len();
    for (index, chunk) in chunks.enumerate() {
        let more = usize::from(index + 1 < count);
        write!(
            writer,
            "\x1b_Ga=t,f=100,t=d,i={id},m={more};{}\x1b\\",
            std::str::from_utf8(chunk).map_err(io::Error::other)?
        )?;
    }
    Ok(())
}

fn kitty_graphics_available() -> bool {
    match std::env::var("GITCODE_INLINE_IMAGES").as_deref() {
        Ok("0") => return false,
        Ok("1") => return true,
        _ => {}
    }
    if std::env::var_os("TMUX").is_some() {
        return false;
    }
    let term = std::env::var("TERM")
        .unwrap_or_default()
        .to_ascii_lowercase();
    let program = std::env::var("TERM_PROGRAM")
        .unwrap_or_default()
        .to_ascii_lowercase();
    term.contains("kitty")
        || term.contains("ghostty")
        || program.contains("kitty")
        || program.contains("wezterm")
        || program.contains("ghostty")
        || std::env::var_os("KITTY_WINDOW_ID").is_some()
        || std::env::var_os("WEZTERM_PANE").is_some()
        || std::env::var_os("GHOSTTY_RESOURCES_DIR").is_some()
}

#[cfg(test)]
mod elapsed_tests {
    use super::elapsed_duration;

    #[test]
    fn displays_elapsed_time_across_unit_boundaries() {
        for (seconds, expected) in [
            (0, "0s"),
            (59, "59s"),
            (60, "1m 0s"),
            (72, "1m 12s"),
            (562, "9m 22s"),
            (3_600, "1h 0s"),
            (6_852, "1h 54m 12s"),
            (86_400, "1d 0s"),
            (604_800, "1w 0s"),
            (31_536_000, "1y 0s"),
            (32_234_472, "1y 1w 1d 2h 1m 12s"),
        ] {
            assert_eq!(elapsed_duration(seconds), expected, "{seconds}");
        }
        assert!(!elapsed_duration(u64::MAX).is_empty());
    }
}

#[cfg(test)]
mod subagent_spinner_tests {
    use super::*;
    use crate::theme::{self, ColorMode, Theme};
    use unicode_width::UnicodeWidthStr;

    #[test]
    fn circle_fills_and_empties_at_a_steady_pace_and_keeps_its_color() {
        let expected = ["○", "◔", "◑", "◕", "●", "◕", "◑", "◔", "○"];
        let theme = Theme::default();
        let rose = theme::foreground(theme.rose, ColorMode::TrueColor);
        for (step, glyph) in expected.iter().enumerate() {
            let ms = step as u64 * 350;
            assert_eq!(subagent_spinner(ms, false), *glyph);
            assert_eq!(subagent_spinner(ms + 349, false), *glyph);
            assert_eq!(glyph.width(), 1);
            let row = format!("  {glyph} explore · task · Thinking… · 0↓");
            let styled =
                super::super::widgets::style_live_row(&row, &theme, ColorMode::TrueColor, ms);
            assert!(styled.starts_with(&format!("  {rose}{glyph}")));
        }
        for frame in 0..8 {
            assert!(subagent_spinner(frame * 350, true).is_ascii());
        }
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod clipboard_notice_tests {
    use super::*;
    use crate::tui::input::Editor;
    #[test]
    fn copy_notice_keeps_the_composer_and_history_in_place() {
        for busy in [false, true] {
            let status = Status {
                busy,
                copied_chars: Some(23),
                ..Status::default()
            };
            let frame = Frame::input(&Editor::default(), &status, 80, 24);
            let notice = frame
                .lines
                .iter()
                .position(|line| line.contains("Copied · 23 characters"))
                .unwrap();
            let prompt = frame
                .lines
                .iter()
                .position(|line| line.contains("Ask or / for commands"))
                .unwrap();
            assert!(notice > prompt);
            let before = Frame::input(
                &Editor::default(),
                &Status {
                    busy,
                    ..Status::default()
                },
                80,
                24,
            );
            assert_eq!(frame.lines.len(), before.lines.len());
            assert_eq!(frame.cursor, before.cursor);
            let styled = style_composer_row(
                &frame.lines[notice],
                &Theme::default(),
                ColorMode::TrueColor,
                0,
            );
            assert!(styled.contains(&theme::foreground(
                orange_control(ColorMode::TrueColor),
                ColorMode::TrueColor
            )));
        }
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod composer_status_tests {
    use super::*;
    use crate::theme::{RosePreset, ThemeChoice, WhiteMode};

    fn status() -> Status {
        Status {
            model: "fixture".into(),
            effort: Some("high".into()),
            permission: "DEFAULT".into(),
            branch: "main".into(),
            busy: true,
            elapsed_secs: 127,
            elapsed_millis: 127_000,
            turn_output: 1_500,
            output_estimated: true,
            context_percent: Some(50.0),
            ..Status::default()
        }
    }

    #[test]
    fn compact_activity_does_not_move_the_original_input_or_footer() {
        let editor = Editor::default();
        for (width, height) in [(25, 5), (42, 12), (104, 24), (160, 40)] {
            let mut status = status();
            let thinking = Frame::input(&editor, &status, width, height);
            status.tool_activity = Some("Reading files · 2/4".into());
            status.activity = super::super::statusbar::TurnActivity::Tools;
            let tools = Frame::input(&editor, &status, width, height);
            status.retry_notice = Some("Reconnecting… · 2/4 · 3s".into());
            let retry = Frame::input(&editor, &status, width, height);
            assert!(thinking.lines[0].contains("Still thinking"));
            assert!(tools.lines[0].contains("Working"));
            assert!(!tools.lines[0].contains("Reading files"));
            assert!(retry.lines[0].contains("Reconnecting"));
            assert_eq!(thinking.cursor, tools.cursor);
            assert_eq!(tools.cursor, retry.cursor);
            assert_eq!(thinking.lines[1..], tools.lines[1..]);
            assert_eq!(tools.lines[1..], retry.lines[1..]);
            assert!(retry.lines.len() <= height);
            assert!(retry.lines.iter().all(|l| l.width() <= width));
            for frame in [&thinking, &tools, &retry] {
                assert_eq!(
                    frame.activity_index(0, frame.input_outline(0).unwrap().0),
                    Some(0)
                );
                assert!(frame.lines[0].width() <= width.min(60));
                assert!(!frame.lines[0].ends_with(' '));
                assert!(!frame.lines[0].contains("Reading files"));
                assert!(!frame.lines[0].contains("Ctrl+G"));
            }
        }
    }

    #[test]
    fn activity_uses_color_only_for_text_and_keeps_real_alerts() {
        for preset in [RosePreset::Rose, RosePreset::Black] {
            let theme = Theme::from_choice(ThemeChoice {
                preset,
                white: WhiteMode::Pure,
            });
            let style = theme.transcript_chrome();
            let mut status = status();
            status.tool_activity = Some("Reading files · 2/4".into());
            let line = activity_row(&status, 80, false).unwrap();
            let styled = style_activity_row(&line, &theme, ColorMode::TrueColor);
            assert!(styled.starts_with(&format!(
                " {}",
                theme::foreground(style.accent, ColorMode::TrueColor)
            )));
            assert!(!styled.contains("[48;"));
            assert_eq!(super::super::widgets::unstyled(&styled), line);
            assert_eq!(style_activity_row(&line, &theme, ColorMode::None), line);

            status.tool_activity = Some("Bash failed".into());
            let failed = activity_row(&status, 80, false).unwrap();
            let failed = style_activity_row(&failed, &theme, ColorMode::TrueColor);
            assert!(!failed.contains("Bash"));
            assert!(!failed.contains(&theme::foreground(theme.error, ColorMode::TrueColor)));
            status.retry_notice = Some("Reconnecting… · 2/4".into());
            let retry = activity_row(&status, 80, false).unwrap();
            let retry = style_activity_row(&retry, &theme, ColorMode::TrueColor);
            assert!(retry.contains(&theme::foreground(theme.warn, ColorMode::TrueColor)));
            assert!(!retry.contains("Bash"));
        }
    }

    #[test]
    fn short_activity_rotates_and_escalates_using_the_actual_phase_clock() {
        use super::super::statusbar::TurnActivity;
        let mut status = Status {
            busy: true,
            output: 9_999,
            ..Status::default()
        };
        for (elapsed, label) in [
            (0, "Thinking"),
            (3_000, "Considering"),
            (6_000, "Working it out"),
            (10_000, "Still thinking"),
        ] {
            status.elapsed_millis = elapsed;
            let row = activity_row(&status, 80, false).unwrap();
            assert!(row.starts_with(&format!(" ✶ {label}…")));
            assert!(row.contains(&format!("{}s", elapsed / 1000)));
            assert!(!row.contains("tokens"));
        }
        status.activity = TurnActivity::Responding;
        status.turn_output = 82;
        status.output_estimated = true;
        status.turn_output_estimated = true;
        assert_eq!(
            activity_row(&status, 80, false).as_deref(),
            Some(" ✶ Writing… · 10s · ~82 tokens")
        );
        status.turn_output_estimated = false;
        assert!(activity_row(&status, 80, false)
            .unwrap()
            .ends_with(" · 82 tokens"));
    }

    #[test]
    fn background_hint_is_shown_only_for_detachable_foreground_work() {
        let mut status = Status {
            busy: true,
            activity: super::super::statusbar::TurnActivity::Tools,
            ..Status::default()
        };
        assert_eq!(
            activity_row(&status, 80, false).as_deref(),
            Some(" ✶ Working… · 0s")
        );
        status.can_background = true;
        assert_eq!(
            activity_row(&status, 80, false).as_deref(),
            Some(" ✶ Working… · 0s · Ctrl+G to background")
        );
        assert_eq!(
            activity_row(&status, 24, true).as_deref(),
            Some(" * Working... | Ctrl+G")
        );
        status.retry_notice = Some("Reconnecting… · attempt 2/5".into());
        assert_eq!(
            activity_row(&status, 80, false).as_deref(),
            Some(" ! Reconnecting…")
        );
        status.retry_notice = None;
        status.busy = false;
        assert!(activity_row(&status, 80, false).is_none());
    }

    #[test]
    fn upper_command_menu_uses_warm_ink_without_changing_its_text() {
        let theme = Theme::default();
        let mode = ColorMode::TrueColor;
        let row = " › /usage    Show usage";
        let actual = style_slash_popup_choice(row, &theme, mode).unwrap_or_default();
        assert_eq!(super::super::widgets::unstyled(&actual), row);
        assert!(actual.contains(&format!(
            "{}› /usage",
            theme::foreground(theme.transcript_chrome().accent, mode)
        )));
        assert!(!actual.contains(&theme::foreground(theme.rose, mode)));
    }

    #[test]
    fn only_token_arrows_get_the_green_counter_ink() {
        let mut status = status();
        status.input = 3_400;
        status.output = 1_500;
        for preset in [RosePreset::Rose, RosePreset::Black] {
            let theme = Theme::from_choice(ThemeChoice {
                preset,
                ..ThemeChoice::default()
            });
            for width in [23, 38, 78, 120] {
                let footer = composer_footer(&status, width, false, None);
                assert!(footer.starts_with(" Shift+End"));
                assert!(width == 23 || footer.contains(" high"));
                assert!(!footer.contains('✿'));
                for (mode, ink) in [
                    (ColorMode::TrueColor, theme.ok),
                    (ColorMode::Ansi16, Rgb(0, 255, 0)),
                ] {
                    let styled = style_composer_row(&footer, &theme, mode, 0);
                    let green = theme::foreground(ink, mode);
                    let muted = theme::foreground(theme.tool_chrome().muted, mode);
                    assert!(styled.contains(&format!("3.4k{green}↑{muted} ~1.5k{green}↓{muted}")));
                    assert!(!styled.contains(&format!("{green}3.4k")));
                    assert_eq!(super::super::widgets::unstyled(&styled), footer);
                }
                assert_eq!(
                    style_composer_row(&footer, &theme, ColorMode::None, 0),
                    footer
                );
            }
        }
    }

    #[test]
    fn essential_service_notices_use_muted_ink_without_changing_their_text() {
        let editor = Editor::default();
        for width in [22, 38, 78, 120] {
            let frame = Frame::input(
                &editor,
                &Status {
                    toast: Some("Couldn't save the selected provider.".into()),
                    ..Status::default()
                },
                width,
                16,
            );
            let row = frame
                .lines
                .iter()
                .find(|row| row.starts_with(" ! "))
                .unwrap();
            assert!(row.width() <= width);
            for preset in [RosePreset::Rose, RosePreset::Black] {
                let theme = Theme::from_choice(ThemeChoice {
                    preset,
                    ..ThemeChoice::default()
                });
                for mode in [
                    ColorMode::TrueColor,
                    ColorMode::Indexed256,
                    ColorMode::Ansi16,
                    ColorMode::None,
                ] {
                    let styled = style_composer_row(row, &theme, mode, 0);
                    assert_eq!(super::super::widgets::unstyled(&styled), *row);
                    assert!(!styled.contains("\x1b[48;"));
                    if mode == ColorMode::TrueColor {
                        assert!(
                            styled.contains(&theme::foreground(theme.tool_chrome().muted, mode))
                        );
                        assert!(!styled.contains(&theme::foreground(theme.text, mode)));
                    }
                    if mode == ColorMode::Ansi16 {
                        assert!(styled.contains("\x1b[90m"));
                    }
                    if mode == ColorMode::None {
                        assert_eq!(styled, *row);
                    }
                }
            }
        }
    }

    #[test]
    fn activity_cannot_style_a_matching_hint_below_the_composer() {
        let editor = Editor::default();
        let idle = Status {
            toast: Some(" ✶ Working…".into()),
            ..Status::default()
        };
        let frame = Frame::input(&editor, &idle, 80, 24);
        assert!(frame.lines.iter().any(|row| row == " !  ✶ Working…"));
        assert_eq!(
            frame.activity_index(0, frame.input_outline(0).unwrap().0),
            None
        );
    }

    #[test]
    fn only_existing_left_prompt_accents_change_and_black_is_unchanged() {
        let mut editor = Editor::default();
        editor.set_text("/help › text\nеще текст");
        for preset in [RosePreset::Rose, RosePreset::Black] {
            let theme = Theme::from_choice(ThemeChoice {
                preset,
                white: WhiteMode::Pure,
            });
            let mode = ColorMode::TrueColor;
            let frame = Frame::input(&editor, &status(), 80, 24);
            let (top, bottom) = frame.input_outline(0).unwrap();
            let from = theme::foreground(theme.rose, mode);
            let to = theme::foreground(theme.transcript_chrome().accent, mode);
            for (index, row) in frame.lines.iter().enumerate() {
                let base = style_composer_row(row, &theme, mode, 0);
                if index == top || index == bottom {
                    let actual = style_prompt_accent(row, true, &theme, mode, 0);
                    let expected = if preset == RosePreset::Black {
                        base
                    } else {
                        base.replacen(&from, &to, 4)
                    };
                    assert_eq!(actual, expected);
                } else if index == top + 1 {
                    let actual = style_prompt_accent(row, false, &theme, mode, 0);
                    let expected = if preset == RosePreset::Black {
                        base
                    } else {
                        base.replacen(&format!("{from}›"), &format!("{to}›"), 1)
                    };
                    assert_eq!(actual, expected);
                }
            }
        }
    }

    #[test]
    fn footer_skips_empty_telemetry_and_keeps_real_counts() {
        let mut status = status();
        status.input = 3_400;
        status.output = 1_500;
        let idle = composer_metrics(&status, 100);
        assert!(idle.contains("3.4k↑ ~1.5k↓"));
        assert!(idle.contains("ctx "));
        assert!(!idle.contains("cache 0"));
        assert!(!idle.contains("—"));
        status.cache_read = 273;
        status.tokens_per_second = Some(8.7);
        let busy = composer_metrics(&status, 100);
        assert!(busy.contains("cache 273"));
        assert!(busy.contains("8.7 tok/s"));
        assert_eq!(busy.width(), 100);
    }

    #[test]
    fn latest_hint_stays_put_with_or_without_scroll_and_when_idle() {
        let editor = Editor::default();
        let mut status = status();
        status.busy = false;
        for width in [23, 38, 78, 120] {
            let following = Frame::input_with_scroll(&editor, &status, width, 16, false);
            let history = Frame::input_with_scroll(&editor, &status, width, 16, true);
            let footer = history
                .lines
                .iter()
                .find(|line| line.contains("Shift+End"))
                .unwrap();
            assert!(footer.starts_with(" Shift+End"));
            assert!(footer.width() <= width);
            assert_eq!(following, history);
            if width >= 70 {
                assert!(footer.contains("ctx "));
            }
        }
    }
}
