//! Fixed composer and an in-memory, incrementally painted conversation viewport.
use super::render::Frame;
use crate::theme::CanvasStyle;
use crossterm::event::{MouseButton, MouseEvent, MouseEventKind};
use std::{
    io::{self, Write},
    time::{Duration, Instant},
};
use unicode_segmentation::UnicodeSegmentation;
use unicode_width::UnicodeWidthStr;

#[derive(Default)]
pub(super) struct Viewport {
    history: Vec<String>,
    heading_rows: usize,
    replay_anchor: Option<usize>,
    tool_block: bool,
    // Completed visual lines of a still-unvalidated provider reply.
    draft: Vec<String>,
    draft_receipt: bool,
    frame: Option<Frame>,
    prefix: usize,
    offset: usize,
    target_offset: usize,
    // Rows moved per mouse-wheel notch, mirroring Codex's `tui.mouse_scroll_speed`.
    scroll_step: usize,
    scroll_animation: bool,
    previous_count: usize,
    screen: Vec<String>,
    drawn: Vec<String>,
    drawn_canvas: Option<CanvasStyle>,
    drawn_cursor: Option<(usize, usize)>,
    selection: Option<Selection>,
    // Geometry of the last painted frame, used to translate mouse rows into
    // conversation rows so a selection survives scrolling.
    view_begin: usize,
    view_chat_height: usize,
    view_width: usize,
}
/// Mouse selection anchored to conversation content, not to screen rows.
///
/// The anchor is where the button went down; the cursor follows the pointer, so
/// scrolling while the button is held extends the selection instead of dropping it.
struct Selection {
    anchor: (usize, usize),
    cursor: (usize, usize),
    // Last pointer position on screen, kept separately: the content row drifts
    // as the view scrolls, and only the screen row can tell whether the pointer
    // is resting on an edge.
    pointer: (usize, usize),
    changed: Instant,
    copied: bool,
    dragging: bool,
    composer: bool,
    text: String,
    start: (usize, usize),
    end: (usize, usize),
}
impl Viewport {
    /// Rows moved per mouse-wheel notch; clamped so a notch always moves the view.
    pub fn set_scroll_step(&mut self, step: usize) {
        self.scroll_step = step.clamp(1, 50);
    }
    pub fn set_scroll_animation(&mut self, enabled: bool) {
        self.scroll_animation = enabled;
    }
    fn step(&self) -> usize {
        if self.scroll_step == 0 {
            3
        } else {
            self.scroll_step
        }
    }
    /// Rows in the conversation viewport of the last painted frame.
    pub fn page_rows(&self) -> usize {
        self.view_chat_height.max(1)
    }
    /// Move the conversation by `rows` lines immediately, exactly like Codex:
    /// no per-frame animation, so a wheel notch lands where the operator expects.
    pub fn scroll_lines(&mut self, rows: isize) {
        // Offsets are measured backwards from the live tail.
        self.target_offset = if rows < 0 {
            self.target_offset.saturating_add(rows.unsigned_abs())
        } else {
            self.target_offset.saturating_sub(rows as usize)
        };
        self.offset = self.target_offset;
    }
    /// Return to the live tail, resuming follow-along with new output.
    pub fn scroll_to_bottom(&mut self) {
        self.target_offset = 0;
        self.offset = 0;
    }
    /// Whether the operator is reading history instead of the live tail.
    pub fn scrolled_back(&self) -> bool {
        self.offset > 0
    }
    pub(super) fn heading_visible(&self) -> bool {
        !self.scrolled_back()
            && self.selection.is_none()
            && self.view_begin == 0
            && self.view_chat_height >= 3
            && [&self.history, &self.screen].into_iter().all(|rows| {
                rows.get(..3).is_some_and(|heading| {
                    heading
                        .iter()
                        .all(|row| row.contains(super::header::MARK_END))
                })
            })
    }

    /// Replace the original header without replaying or discarding the conversation.
    pub(super) fn set_heading(&mut self, heading: &[String]) {
        if self.history[..self.heading_rows] == *heading {
            return;
        }
        if self.selection.as_ref().is_some_and(|selection| {
            !selection.composer
                && (self.heading_rows != heading.len()
                    || selection.anchor.0.min(selection.cursor.0) < self.heading_rows)
        }) {
            self.selection = None;
        }
        self.history
            .splice(..self.heading_rows, heading.iter().cloned());
        if let Some(anchor) = &mut self.replay_anchor {
            *anchor = anchor
                .saturating_sub(self.heading_rows)
                .saturating_add(heading.len());
        }
        self.heading_rows = heading.len();
    }

    pub(super) fn replace_heading_mark(&mut self, heading: &[String]) {
        if let (Some(old), Some(new)) = (self.history.get_mut(..3), heading.get(..3)) {
            for (row, next) in old.iter_mut().zip(new) {
                if let (Some((_, copy)), Some((mark, _))) = (
                    row.split_once(super::header::MARK_END),
                    next.split_once(super::header::MARK_END),
                ) {
                    *row = format!("{mark}{}{copy}", super::header::MARK_END);
                }
            }
        }
    }

    pub fn start_replay(&mut self) {
        self.replay_anchor = Some(self.history.len());
    }

    pub fn near_replay_start(&self) -> bool {
        let room = self.view_chat_height.max(1);
        let offset = self.offset.max(self.target_offset);
        self.replay_anchor.is_some()
            && offset > 0
            && offset.saturating_add(room.saturating_mul(2)) >= self.previous_count
    }

    pub fn prepend_replay(&mut self, mut rows: Vec<String>) {
        let Some(at) = self.replay_anchor else {
            return;
        };
        if self.history.get(at).is_some_and(String::is_empty)
            && rows.last().is_some_and(String::is_empty)
        {
            rows.pop();
        }
        let count = rows.len();
        self.history.splice(at..at, rows);
        // Inserting before the current view doesn't add anything beyond its tail.
        self.previous_count = self.previous_count.saturating_add(count);
        if self.view_begin >= at {
            self.view_begin = self.view_begin.saturating_add(count);
        }
        if let Some(selection) = self.selection.as_mut().filter(|s| !s.composer) {
            for point in [
                &mut selection.anchor,
                &mut selection.cursor,
                &mut selection.start,
                &mut selection.end,
            ] {
                if point.0 >= at {
                    point.0 = point.0.saturating_add(count);
                }
            }
        }
    }

    pub fn append(&mut self, rows: &[String]) {
        // One empty row separates turns; models emit runs of newlines around
        // tool calls, and repeating them stretches the transcript.
        for row in rows {
            if !row.is_empty() {
                self.tool_block = false;
            }
            if row.is_empty() && self.history.last().is_some_and(String::is_empty) {
                continue;
            }
            self.history.push(row.clone());
        }
    }
    pub fn append_tool_group(&mut self, rows: &[String]) {
        if rows.iter().any(|row| !row.is_empty()) {
            super::tool_card::append_compact_group(&mut self.history, rows, self.tool_block);
            self.tool_block = true;
        }
    }

    pub fn tool_block_has_gap(&self) -> bool {
        self.tool_block && self.draft.is_empty()
    }

    pub fn append_draft(&mut self, rows: &[String]) {
        for row in rows {
            if row.is_empty()
                && self
                    .draft
                    .last()
                    .or_else(|| self.history.last())
                    .is_some_and(String::is_empty)
            {
                continue;
            }
            self.draft.push(row.clone());
        }
    }

    pub fn set_draft_receipt(&mut self, row: Option<String>) {
        match (self.draft_receipt, row) {
            (true, Some(row)) => self.draft[0] = row,
            (false, Some(row)) => {
                self.draft.insert(0, row);
                self.draft_receipt = true;
            }
            (true, None) => {
                self.draft.remove(0);
                self.draft_receipt = false;
            }
            (false, None) => {}
        }
    }

    pub fn discard_draft(&mut self) {
        self.draft.clear();
        self.draft_receipt = false;
        // An older selection in committed history remains anchored. A selection
        // intersecting the replacement tail would otherwise copy stale text.
        if self
            .selection
            .as_ref()
            .is_some_and(|s| !s.composer && s.cursor.0.max(s.anchor.0) >= self.history.len())
        {
            self.selection = None;
        }
    }

    pub fn commit_draft(&mut self) {
        // The accepted receipt is already committed above the response.
        self.set_draft_receipt(None);
        if self.draft.iter().any(|row| !row.is_empty()) {
            self.tool_block = false;
        }
        self.history.append(&mut self.draft);
    }

    pub fn clear(&mut self) {
        let step = self.scroll_step;
        let animation = self.scroll_animation;
        *self = Self::default();
        self.scroll_step = step;
        self.scroll_animation = animation;
    }
    pub fn clear_selection(&mut self) {
        self.selection = None;
    }
    pub fn set_frame(&mut self, frame: &Frame, prefix: usize) {
        self.frame = Some(frame.clone());
        self.prefix = prefix.min(frame.lines.len());
    }
    fn content_point(&self, screen: (usize, usize)) -> (usize, usize) {
        let row = screen
            .0
            .min(self.view_chat_height.saturating_sub(1))
            .saturating_add(self.view_begin);
        (row, screen.1)
    }
    /// Resolve the content-anchored selection into ordered rows and plain text.
    fn resolve_selection(&mut self, width: usize) {
        let (history, frame_lines) = (&self.history, self.frame.as_ref());
        let Some(s) = &mut self.selection else {
            return;
        };
        let (a, b) = if s.anchor <= s.cursor {
            (s.anchor, s.cursor)
        } else {
            (s.cursor, s.anchor)
        };
        s.start = a;
        s.end = b;
        let empty: &[String] = &[];
        if s.composer {
            let mut parts = Vec::new();
            for row in a.0..=b.0.min(self.screen.len().saturating_sub(1)) {
                let line = super::plain(&self.screen[row]);
                let from = if row == a.0 { a.1.max(3) } else { 3 };
                let content_end = UnicodeWidthStr::width(line.as_str()).saturating_sub(1);
                let to = if row == b.0 {
                    b.1.saturating_add(1).min(content_end)
                } else {
                    content_end
                };
                parts.push(slice_cells(&line, from, to).trim_end().to_owned());
            }
            s.text = parts.join("\n");
            return;
        }
        s.text = selected_rows(
            history,
            &self.draft,
            frame_lines.map_or(empty, |f| f.lines.as_slice()),
            a,
            b,
            width,
        );
    }
    /// Extend a held selection by the rows the content moved under a fixed pointer.
    ///
    /// Wheel events arrive instead of drag events while the button stays down, so
    /// without this the endpoint would stay pinned to the old content row and the
    /// copy would stop at the first scroll. The shift is measured from the painted
    /// view, so clamping at the end of the conversation cannot over-extend it.
    fn follow_scroll(&mut self, rows: isize) {
        let Some(s) = &mut self.selection else {
            return;
        };
        if !s.dragging || s.composer {
            return;
        }
        s.cursor.0 = if rows < 0 {
            s.cursor.0.saturating_sub(rows.unsigned_abs())
        } else {
            s.cursor.0.saturating_add(rows as usize)
        };
        s.changed = Instant::now();
        s.copied = false;
    }
    pub fn mouse(&mut self, event: MouseEvent) {
        let screen = (event.row as usize, event.column as usize);
        match event.kind {
            MouseEventKind::ScrollUp => {
                let step = self.step();
                self.target_offset = self.target_offset.saturating_add(step);
                if !self.scroll_animation {
                    self.offset = self.target_offset;
                }
                if self
                    .selection
                    .as_ref()
                    .is_some_and(|s| s.dragging && !s.composer)
                {
                    self.offset = self.target_offset;
                }
            }
            MouseEventKind::ScrollDown => {
                let step = self.step();
                self.target_offset = self.target_offset.saturating_sub(step);
                if !self.scroll_animation {
                    self.offset = self.target_offset;
                }
                if self
                    .selection
                    .as_ref()
                    .is_some_and(|s| s.dragging && !s.composer)
                {
                    self.offset = self.target_offset;
                }
            }
            MouseEventKind::Down(MouseButton::Left) => {
                let composer = screen.0 >= self.view_chat_height
                    && self.screen.get(screen.0).is_some_and(|row| {
                        let line = super::plain(row);
                        line.starts_with(" › ")
                            || line.starts_with("│  ")
                            || line.starts_with("|  ")
                    });
                if screen.0 >= self.view_chat_height && !composer {
                    return;
                }
                let point = if composer {
                    // Padding to the right of the prompt is not text: a click there
                    // snaps to the end of the line instead of parking a block cursor
                    // in empty space.
                    let limit = self
                        .screen
                        .get(screen.0)
                        .map_or(screen.1, |row| composer_text_end(row).max(3));
                    (screen.0, screen.1.min(limit))
                } else {
                    self.content_point(screen)
                };
                self.selection = Some(Selection {
                    anchor: point,
                    cursor: point,
                    pointer: screen,
                    changed: Instant::now(),
                    copied: false,
                    dragging: true,
                    composer,
                    text: String::new(),
                    start: point,
                    end: point,
                })
            }
            MouseEventKind::Drag(MouseButton::Left) => {
                let point = if self.selection.as_ref().is_some_and(|s| s.composer) {
                    screen
                } else {
                    self.content_point(screen)
                };
                if let Some(s) = self.selection.as_mut().filter(|s| s.dragging) {
                    s.cursor = point;
                    s.pointer = screen;
                    s.changed = Instant::now();
                    s.copied = false;
                }
            }
            MouseEventKind::Up(MouseButton::Left) => {
                let point = if self.selection.as_ref().is_some_and(|s| s.composer) {
                    screen
                } else {
                    self.content_point(screen)
                };
                if let Some(s) = self.selection.as_mut().filter(|s| s.dragging) {
                    s.cursor = point;
                    s.pointer = screen;
                    s.changed = Instant::now();
                    s.copied = false;
                    s.dragging = false;
                }
            }
            _ => {}
        }
        if matches!(
            event.kind,
            MouseEventKind::Down(MouseButton::Left)
                | MouseEventKind::Drag(MouseButton::Left)
                | MouseEventKind::Up(MouseButton::Left)
                | MouseEventKind::ScrollUp
                | MouseEventKind::ScrollDown
        ) {
            let is_wheel = matches!(
                event.kind,
                MouseEventKind::ScrollUp | MouseEventKind::ScrollDown
            );
            if !is_wheel {
                self.resolve_selection(self.view_width);
            }
        }
    }
    pub fn scroll_pending(&self) -> bool {
        self.offset != self.target_offset
    }
    pub fn copy_if_due(&mut self, writer: &mut impl Write) -> io::Result<Option<usize>> {
        let Some(s) = &mut self.selection else {
            return Ok(None);
        };
        if s.dragging
            || s.copied
            || s.start == s.end
            || s.changed.elapsed() < Duration::from_secs(1)
        {
            return Ok(None);
        }
        if !s.text.is_empty() {
            super::clipboard::write_osc52(writer, &s.text)?;
            s.copied = true;
            return Ok(Some(s.text.graphemes(true).count()));
        }
        s.copied = true;
        Ok(None)
    }
    #[cfg(test)]
    fn draw(&mut self, writer: &mut impl Write, size: (usize, usize)) -> io::Result<()> {
        self.draw_with_canvas(writer, size, None)
    }

    #[allow(clippy::too_many_lines)]
    pub(super) fn draw_with_canvas(
        &mut self,
        writer: &mut impl Write,
        size: (usize, usize),
        canvas: Option<CanvasStyle>,
    ) -> io::Result<()> {
        let Some(frame) = self.frame.clone() else {
            return Ok(());
        };
        let (width, height) = size;
        let prefix = self.prefix.min(frame.lines.len());
        let composer = &frame.lines[prefix..];
        let chat_height = height.saturating_sub(composer.len());
        let fixed = self.history.len() + self.draft.len();
        let count = fixed + prefix;
        let max_offset = count.saturating_sub(chat_height);
        let previous_max = self.previous_count.saturating_sub(self.view_chat_height);
        // Keep the first content row fixed when output grows *or shrinks*,
        // and when the composer changes height. At offset zero follow the tail.
        let translate = |offset: usize| {
            if offset == 0 {
                0
            } else if max_offset >= previous_max {
                offset.saturating_add(max_offset - previous_max)
            } else {
                offset.saturating_sub(previous_max - max_offset)
            }
        };
        self.offset = translate(self.offset);
        self.target_offset = translate(self.target_offset);
        self.previous_count = count;
        self.target_offset = self.target_offset.min(max_offset);
        self.offset = self.offset.min(max_offset);
        if self.scroll_animation {
            if self.offset < self.target_offset {
                self.offset += 1;
            } else if self.offset > self.target_offset {
                self.offset -= 1;
            }
        } else {
            self.offset = self.target_offset;
        }
        if let Some(s) = &self.selection {
            if s.dragging && !s.composer {
                // A held drag that reaches an edge scrolls, so the copy keeps
                // following the pointer instead of stopping at the old view.
                let edge = chat_height.saturating_sub(1);
                if s.pointer.0 >= edge {
                    self.offset = self.offset.saturating_sub(3).min(max_offset);
                } else if s.pointer.0 == 0 {
                    self.offset = self.offset.saturating_add(3).min(max_offset);
                }
            }
        }
        if self
            .selection
            .as_ref()
            .is_some_and(|s| s.dragging && !s.composer)
        {
            self.target_offset = self.offset;
        }
        let end = count.saturating_sub(self.offset);
        let begin = end.saturating_sub(chat_height);
        let mut rows = vec![String::new(); height];
        for (screen_row, idx) in (begin..end).enumerate() {
            rows[screen_row] = if idx < self.history.len() {
                self.history[idx].clone()
            } else if idx < fixed {
                self.draft[idx - self.history.len()].clone()
            } else {
                frame.lines[idx - fixed].clone()
            };
        }
        for (i, row) in composer.iter().take(height).enumerate() {
            let target = chat_height + i;
            if target < height {
                rows[target] = row.clone();
            }
        }
        for row in &mut rows {
            if UnicodeWidthStr::width(super::plain(row).as_str()) >= width {
                *row = super::clip(row, width.saturating_sub(1));
            }
        }
        self.screen = rows.clone();
        let shift = begin as isize - self.view_begin as isize;
        self.view_begin = begin;
        self.view_chat_height = chat_height;
        self.view_width = width;
        if shift != 0 {
            self.follow_scroll(shift);
        }
        // Only a held drag moves with the view. Reconstructing an old selection
        // on every frame makes scrolling proportional to the entire selection.
        if shift != 0
            && self
                .selection
                .as_ref()
                .is_some_and(|s| s.dragging && !s.composer)
        {
            self.resolve_selection(width);
        }
        if let Some(s) = &self.selection {
            // In the composer the terminal already draws a blinking caret. A single
            // click with nothing dragged would paint one more reverse-video cell
            // right next to it, so only a real text range is highlighted.
            let skip = s.start == s.end || (s.composer && s.text.trim().is_empty());
            let first = if s.composer { chat_height } else { 0 };
            let last = if s.composer {
                rows.len()
            } else {
                chat_height.min(rows.len())
            };
            for (screen_row, row) in rows
                .iter_mut()
                .enumerate()
                .take(if skip { 0 } else { last })
                .skip(if skip { 0 } else { first })
            {
                let content_row = if s.composer {
                    screen_row
                } else {
                    begin + screen_row
                };
                if content_row < s.start.0 || content_row > s.end.0 {
                    continue;
                }
                let plain = super::plain(row);
                let from = if content_row == s.start.0 {
                    s.start.1
                } else {
                    0
                };
                let limit = if s.composer {
                    composer_text_end(&plain).saturating_add(1)
                } else {
                    width
                };
                let to = if content_row == s.end.0 {
                    s.end.1.saturating_add(1)
                } else {
                    width
                }
                .min(limit);
                if to <= from {
                    continue;
                }
                *row = format!(
                    "{}\x1b[7m{}\x1b[0m{}",
                    slice_cells(&plain, 0, from),
                    slice_cells(&plain, from, to),
                    slice_cells(&plain, to, usize::MAX)
                );
            }
        }
        let cursor = frame.cursor.and_then(|(r, c)| {
            (r >= prefix && chat_height + r - prefix < height)
                .then(|| (chat_height + r - prefix, c.min(width.saturating_sub(1))))
        });
        let canvas_changed = self.drawn_canvas != canvas;
        if !canvas_changed && self.drawn == rows && self.drawn_cursor == cursor {
            return Ok(());
        }
        // A startup mark turn only changes solid glyphs in its own cells.
        // Leave the composer, metadata and visible caret untouched.
        if !canvas_changed
            && self.selection.is_none()
            && self.drawn_cursor == cursor
            && self.drawn.len() == rows.len()
        {
            let patches = self
                .drawn
                .iter()
                .zip(&rows)
                .enumerate()
                .filter(|(_, (old, new))| old != new)
                .map(|(i, (old, new))| mark_cells(old, new).map(|cells| (i, cells)))
                .collect::<Option<Vec<_>>>();
            if let Some(patches) = patches.filter(|patches| !patches.is_empty()) {
                write!(writer, "\x1b[?2026h\x1b7")?;
                for (row, cells) in patches {
                    for (column, cell) in cells {
                        let ink = canvas
                            .as_ref()
                            .map_or_else(|| cell.clone(), |canvas| canvas.row(&cell));
                        write!(writer, "\x1b[{};{}H{ink}\x1b[0m", row + 1, column + 1)?;
                    }
                }
                write!(writer, "\x1b8\x1b[?2026l")?;
                self.drawn = rows;
                return writer.flush();
            }
        }
        self.drawn_cursor = cursor;
        write!(writer, "\x1b[?2026h\x1b[?25l")?;
        for (i, row) in rows.iter().enumerate() {
            if canvas_changed || self.drawn.get(i) != Some(row) {
                if let Some(canvas) = &canvas {
                    // Fill the part of the row after the text in the same canvas color.
                    // Reset only afterwards so the host terminal keeps its own defaults.
                    write!(
                        writer,
                        "\x1b[{};1H{}{}\x1b[K\x1b[0m",
                        i + 1,
                        canvas.row(row),
                        canvas.background
                    )?;
                } else {
                    write!(writer, "\x1b[{};1H{}\x1b[0m\x1b[K", i + 1, row)?;
                }
            }
        }
        self.drawn_canvas = canvas;
        self.drawn = rows;
        if let Some((row, col)) = cursor {
            write!(writer, "\x1b[{};{}H\x1b[?25h", row + 1, col + 1)?;
        }
        write!(writer, "\x1b[?2026l")?;
        writer.flush()
    }
    pub fn invalidate(&mut self) {
        self.drawn.clear();
    }
}
// The exact foreground-only heading format is generated by header.rs.
fn mark_cells(old: &str, new: &str) -> Option<Vec<(usize, String)>> {
    let (a, old_copy) = old.split_once(super::header::MARK_END)?;
    let (b, new_copy) = new.split_once(super::header::MARK_END)?;
    if old_copy != new_copy {
        return None;
    }
    let (a_ink, a) = a.strip_prefix(" \x1b[38;2;")?.split_once('m')?;
    let (b_ink, b) = b.strip_prefix(" \x1b[38;2;")?.split_once('m')?;
    let width = super::header::MARK_COLUMNS;
    if a_ink != b_ink || a.chars().count() != width || b.chars().count() != width {
        return None;
    }
    Some(
        a.chars()
            .zip(b.chars())
            .enumerate()
            .filter(|(_, (old, new))| old != new)
            .map(|(index, (_, glyph))| (index + 1, format!("\x1b[38;2;{b_ink}m{glyph}")))
            .collect(),
    )
}

/// Extract selected text from conversation content, independent of the viewport.
fn selected_rows(
    history: &[String],
    draft: &[String],
    frame_lines: &[String],
    start: (usize, usize),
    end: (usize, usize),
    width: usize,
) -> String {
    if start == end {
        return String::new();
    }
    let total = history.len() + draft.len() + frame_lines.len();
    let last = end.0.min(total.saturating_sub(1));
    let mut rows = Vec::new();
    for (row, source) in history
        .iter()
        .chain(draft)
        .chain(frame_lines)
        .enumerate()
        .take(last.saturating_add(1))
        .skip(start.0)
    {
        let line = super::plain(source);
        let from = if row == start.0 { start.1 } else { 0 };
        let to = if row == end.0 {
            end.1.saturating_add(1)
        } else {
            width
        };
        rows.push(slice_cells(&line, from, to).trim_end().to_owned());
    }
    rows.join("\n")
}
fn slice_cells(text: &str, from: usize, to: usize) -> String {
    let mut pos = 0;
    text.graphemes(true)
        .filter(|g| {
            let start = pos;
            pos += UnicodeWidthStr::width(*g);
            pos > from && start < to
        })
        .collect()
}
/// Last cell of real prompt text, ignoring the frame edge and right padding.
///
/// The composer paints every row as ` › text … │`, so a pointer placed past the
/// text must not anchor a selection or a block cursor in that empty space.
fn composer_text_end(row: &str) -> usize {
    let text = row
        .strip_suffix('│')
        .or_else(|| row.strip_suffix('|'))
        .unwrap_or(row);
    UnicodeWidthStr::width(text.trim_end())
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;
    use crossterm::event::{KeyModifiers, MouseEvent};

    fn mouse(kind: MouseEventKind, row: u16, column: u16) -> MouseEvent {
        MouseEvent {
            kind,
            row,
            column,
            modifiers: KeyModifiers::NONE,
        }
    }

    #[test]
    fn draft_receipt_precedes_text_and_is_not_committed_twice() {
        let mut v = Viewport::default();
        v.append(&["previous message".into()]);
        v.set_draft_receipt(Some("Ran 2 commands".into()));
        v.append_draft(&["draft answer".into()]);
        assert_eq!(v.draft, ["Ran 2 commands", "draft answer"]);
        assert_eq!(v.history, ["previous message"]);
        v.discard_draft();
        v.set_draft_receipt(Some("Ran 2 commands".into()));
        v.append_draft(&["accepted answer".into()]);
        v.append_tool_group(&["Ran 2 commands".into()]);
        v.commit_draft();
        assert_eq!(
            v.history
                .iter()
                .filter(|row| row.as_str() == "Ran 2 commands")
                .count(),
            1
        );
        assert_eq!(
            v.history.last().map(String::as_str),
            Some("accepted answer")
        );
    }

    #[test]
    fn retry_replaces_only_the_unvalidated_tail() {
        let mut v = Viewport::default();
        v.append(&["earlier accepted reply".into()]);
        v.append_draft(&["unvalidated prefix".into()]);
        v.set_frame(
            &Frame {
                lines: vec!["live tail".into(), "prompt".into()],
                cursor: None,
            },
            1,
        );
        let mut bytes = Vec::new();
        v.draw(&mut bytes, (60, 12)).unwrap();
        assert!(v.screen.iter().any(|row| row == "unvalidated prefix"));
        v.discard_draft();
        v.append_draft(&["retry succeeded".into()]);
        v.commit_draft();
        v.set_frame(
            &Frame {
                lines: vec!["prompt".into()],
                cursor: None,
            },
            0,
        );
        v.draw(&mut bytes, (60, 12)).unwrap();
        assert_eq!(v.history, ["earlier accepted reply", "retry succeeded"]);
        assert!(v.screen.iter().all(|row| !row.contains("unvalidated")));
    }

    #[test]
    fn black_canvas_repaints_empty_rows_and_does_not_change_default_colors() {
        use crate::theme::{ColorMode, RosePreset, Theme, ThemeChoice};
        let theme = Theme::from_choice(ThemeChoice {
            preset: RosePreset::Black,
            ..ThemeChoice::default()
        });
        let mut v = Viewport::default();
        v.append(&["\x1b[48;2;22;43;34msemantic tint".into()]);
        v.set_frame(
            &Frame {
                lines: vec!["prompt".into()],
                cursor: None,
            },
            0,
        );
        let mut first = Vec::new();
        v.draw_with_canvas(
            &mut first,
            (40, 4),
            theme.canvas_style(ColorMode::TrueColor),
        )
        .unwrap();
        let first = String::from_utf8(first).unwrap();
        let black = "\x1b[48;2;0;0;0m";
        assert!(first.contains(&format!("\x1b[2;1H{black}")));
        assert!(first.contains(&format!("semantic tint{black}\x1b[K\x1b[0m")));
        assert!(first.contains("\x1b[48;2;22;43;34msemantic tint"));
        let mut next = Vec::new();
        v.draw_with_canvas(&mut next, (40, 4), theme.canvas_style(ColorMode::TrueColor))
            .unwrap();
        assert!(next.is_empty());
        v.draw(&mut next, (40, 4)).unwrap();
        let next = String::from_utf8(next).unwrap();
        assert!(next.contains("\x1b[2;1H\x1b[0m\x1b[K"));
        assert!(!next.contains(black));
    }

    #[test]
    fn single_click_and_late_mouse_events_do_not_create_highlights() {
        let mut v = Viewport::default();
        v.append(&["ordinary response text".into()]);
        v.set_frame(
            &Frame {
                lines: vec!["prompt".into()],
                cursor: None,
            },
            0,
        );
        v.draw(&mut Vec::new(), (40, 3)).unwrap();
        v.mouse(mouse(MouseEventKind::Down(MouseButton::Left), 0, 2));
        v.mouse(mouse(MouseEventKind::Up(MouseButton::Left), 0, 2));
        v.mouse(mouse(MouseEventKind::Drag(MouseButton::Left), 0, 18));
        v.mouse(mouse(MouseEventKind::Up(MouseButton::Left), 0, 18));
        let mut output = Vec::new();
        v.draw(&mut output, (40, 3)).unwrap();
        assert!(!String::from_utf8(output).unwrap().contains("\x1b[7m"));
        assert_eq!(
            v.selection.as_ref().unwrap().start,
            v.selection.as_ref().unwrap().end
        );
    }

    #[test]
    fn scroll_keeps_composer_pinned_and_new_output_does_not_jump() {
        let mut v = Viewport::default();
        let rows: Vec<String> = (0..10).map(|n| format!("line {n}")).collect();
        v.append(&rows);
        v.set_frame(
            &Frame {
                lines: vec!["prompt".into()],
                cursor: Some((0, 0)),
            },
            0,
        );
        v.draw(&mut Vec::new(), (30, 5)).unwrap();
        assert_eq!(v.screen, ["line 6", "line 7", "line 8", "line 9", "prompt"]);
        v.mouse(mouse(MouseEventKind::ScrollUp, 0, 0));
        assert!(!v.scroll_pending());
        v.draw(&mut Vec::new(), (30, 5)).unwrap();
        assert_eq!(v.screen, ["line 3", "line 4", "line 5", "line 6", "prompt"]);
        v.mouse(mouse(MouseEventKind::ScrollUp, 0, 0));
        v.draw(&mut Vec::new(), (30, 5)).unwrap();
        assert_eq!(v.screen, ["line 0", "line 1", "line 2", "line 3", "prompt"]);
        v.append(&["line 10".into()]);
        v.draw(&mut Vec::new(), (30, 5)).unwrap();
        assert_eq!(v.screen, ["line 0", "line 1", "line 2", "line 3", "prompt"]);
    }

    #[test]
    fn backfilled_rows_do_not_move_the_top_row_or_composer() {
        let mut viewport = Viewport::default();
        viewport.set_heading(&["header".into()]);
        viewport.start_replay();
        viewport.append(
            &(4..12)
                .map(|id| format!("message {id}"))
                .collect::<Vec<_>>(),
        );
        viewport.set_frame(
            &Frame {
                lines: vec!["prompt".into()],
                cursor: None,
            },
            0,
        );
        viewport.draw(&mut Vec::new(), (40, 5)).unwrap();
        viewport.scroll_lines(-4);
        viewport.draw(&mut Vec::new(), (40, 5)).unwrap();
        assert_eq!(viewport.screen[0], "message 4");
        assert!(viewport.near_replay_start());
        let previous_screen = viewport.screen.clone();
        viewport.prepend_replay((0..4).map(|id| format!("message {id}")).collect());
        viewport.draw(&mut Vec::new(), (40, 5)).unwrap();
        assert_eq!(viewport.screen, previous_screen);
        viewport.scroll_lines(-4);
        viewport.draw(&mut Vec::new(), (40, 5)).unwrap();
        assert_eq!(viewport.screen[0], "message 0");
        assert_eq!(viewport.screen[4], "prompt");
    }

    #[test]
    fn keyboard_scroll_anchors_top_when_live_output_and_composer_change_size() {
        let mut v = Viewport::default();
        v.append(&(0..20).map(|n| format!("line {n}")).collect::<Vec<_>>());
        v.set_frame(
            &Frame {
                lines: vec!["live tail".into(), "prompt".into()],
                cursor: None,
            },
            1,
        );
        v.draw(&mut Vec::new(), (40, 5)).unwrap();
        assert_eq!(v.screen[0], "line 17");
        v.scroll_lines(-4);
        v.draw(&mut Vec::new(), (40, 5)).unwrap();
        assert_eq!(v.screen[0], "line 13");
        assert!(v.scrolled_back());
        v.set_frame(
            &Frame {
                lines: vec!["prompt".into(), "status".into(), "context".into()],
                cursor: None,
            },
            0,
        );
        v.draw(&mut Vec::new(), (40, 5)).unwrap();
        assert_eq!(v.screen[0], "line 13");
        v.scroll_lines(1);
        v.draw(&mut Vec::new(), (40, 5)).unwrap();
        assert_eq!(v.screen[0], "line 14");
        v.scroll_to_bottom();
        v.draw(&mut Vec::new(), (40, 5)).unwrap();
        assert_eq!(v.screen[0], "line 18");
        assert!(!v.scrolled_back());
    }

    #[test]
    fn animated_scrolling_is_optional_and_settings_survive_clear() {
        let mut v = Viewport::default();
        v.set_scroll_step(6);
        v.set_scroll_animation(true);
        v.clear();
        v.append(&(0..20).map(|n| format!("line {n}")).collect::<Vec<_>>());
        v.set_frame(
            &Frame {
                lines: vec!["prompt".into()],
                cursor: None,
            },
            0,
        );
        v.draw(&mut Vec::new(), (30, 5)).unwrap();
        v.mouse(mouse(MouseEventKind::ScrollUp, 2, 0));
        assert!(v.scroll_pending());
        v.draw(&mut Vec::new(), (30, 5)).unwrap();
        assert_eq!(v.offset, 1);
        while v.scroll_pending() {
            v.draw(&mut Vec::new(), (30, 5)).unwrap();
        }
        assert_eq!(v.offset, 6);
        v.set_scroll_animation(false);
        v.mouse(mouse(MouseEventKind::ScrollDown, 2, 0));
        assert_eq!(v.offset, 0);
        assert!(!v.scroll_pending());
    }

    #[test]
    fn completed_selection_is_not_rebuilt_on_every_frame_or_scroll() {
        let mut v = Viewport::default();
        v.append(&(0..1000).map(|n| format!("line {n}")).collect::<Vec<_>>());
        v.set_frame(
            &Frame {
                lines: vec!["prompt".into()],
                cursor: None,
            },
            0,
        );
        v.draw(&mut Vec::new(), (30, 5)).unwrap();
        v.mouse(mouse(MouseEventKind::Down(MouseButton::Left), 0, 0));
        v.mouse(mouse(MouseEventKind::Up(MouseButton::Left), 2, 3));
        v.selection.as_mut().unwrap().text = "cached".into();
        v.mouse(mouse(MouseEventKind::ScrollUp, 2, 0));
        v.draw(&mut Vec::new(), (30, 5)).unwrap();
        assert_eq!(v.selection.as_ref().unwrap().text, "cached");
    }

    #[test]
    fn composer_selection_copies_only_prompt_text() {
        let mut v = Viewport::default();
        v.set_frame(
            &Frame {
                lines: vec![
                    "╭──────────────────╮".into(),
                    " › привет мир      │".into(),
                    "╰──────────────────╯".into(),
                ],
                cursor: None,
            },
            0,
        );
        v.draw(&mut Vec::new(), (20, 6)).unwrap();
        v.mouse(mouse(MouseEventKind::Down(MouseButton::Left), 4, 3));
        v.mouse(mouse(MouseEventKind::Up(MouseButton::Left), 4, 8));
        assert_eq!(v.selection.as_ref().unwrap().text, "привет");
    }

    #[test]
    fn composer_click_past_the_text_stays_inside_prompt_content() {
        let mut v = Viewport::default();
        v.set_frame(
            &Frame {
                lines: vec![
                    "╭──────────────────╮".into(),
                    " › привет          │".into(),
                    "╰──────────────────╯".into(),
                ],
                cursor: Some((1, 2)),
            },
            0,
        );
        v.draw(&mut Vec::new(), (20, 6)).unwrap();
        // A click far right of the typed text must not anchor a block in padding.
        v.mouse(mouse(MouseEventKind::Down(MouseButton::Left), 4, 17));
        let selection = v.selection.as_ref().unwrap();
        assert!(selection.composer);
        assert_eq!(selection.anchor.1, composer_text_end(&v.screen[4]).max(3));
        v.mouse(mouse(MouseEventKind::Up(MouseButton::Left), 4, 17));
        assert!(v.selection.as_ref().unwrap().text.trim().is_empty());
        assert!(!v.screen[4].contains("\x1b[7m"));
    }

    #[test]
    fn held_selection_keeps_extending_while_the_wheel_scrolls() {
        let mut v = Viewport::default();
        let rows: Vec<String> = (0..20).map(|n| format!("line {n}")).collect();
        v.append(&rows);
        v.set_frame(
            &Frame {
                lines: vec!["prompt".into()],
                cursor: None,
            },
            0,
        );
        v.draw(&mut Vec::new(), (30, 5)).unwrap();
        v.mouse(mouse(MouseEventKind::Down(MouseButton::Left), 0, 0));
        v.mouse(mouse(MouseEventKind::Drag(MouseButton::Left), 2, 0));
        let before = v.selection.as_ref().unwrap().text.clone();
        assert_eq!(before, "line 16\nline 17\nl");

        v.mouse(mouse(MouseEventKind::ScrollUp, 2, 0));
        v.draw(&mut Vec::new(), (30, 5)).unwrap();
        v.mouse(mouse(MouseEventKind::ScrollUp, 2, 0));
        v.draw(&mut Vec::new(), (30, 5)).unwrap();
        let after = v.selection.as_ref().unwrap().text.clone();
        assert!(
            after.lines().count() > before.lines().count(),
            "scroll must extend the selection: {before:?} -> {after:?}"
        );
        assert!(!after.contains("line 17"), "{after:?}");
        assert!(after.contains("line 14"), "{after:?}");

        v.mouse(mouse(MouseEventKind::Up(MouseButton::Left), 2, 0));
        let mut bytes = Vec::new();
        v.selection.as_mut().unwrap().changed -= Duration::from_secs(1);
        assert!(v.copy_if_due(&mut bytes).unwrap().is_some());
    }

    #[test]
    fn idle_mascot_is_eligible_only_for_an_unclipped_live_heading() {
        let marker = super::super::header::MARK_END;
        let heading = vec![format!("art{marker}copy"); 3];
        let mut view = Viewport {
            history: heading.clone(),
            screen: heading.clone(),
            view_chat_height: 10,
            ..Viewport::default()
        };
        assert!(view.heading_visible());
        view.screen[0] = "clipped without the mark boundary".into();
        assert!(!view.heading_visible());
        view.screen = heading;
        view.view_begin = 1;
        assert!(!view.heading_visible());
        view.view_begin = 0;
        view.offset = 1;
        assert!(!view.heading_visible());
        view.offset = 0;
        view.replace_heading_mark(&vec![format!("pose{marker}other copy"); 3]);
        assert_eq!(view.history[0], format!("pose{marker}copy"));
    }

    #[test]
    fn refreshing_heading_preserves_the_transcript_and_draft() {
        let mut viewport = Viewport::default();
        viewport.set_heading(&["GitCode".into(), "old model".into(), String::new()]);
        viewport.append(&["previous user and assistant rows".into()]);
        viewport.append_draft(&["draft".into()]);
        viewport.set_heading(&["GitCode".into(), "new model and provider".into()]);
        assert_eq!(
            viewport.history,
            [
                "GitCode",
                "new model and provider",
                "previous user and assistant rows"
            ]
        );
        assert_eq!(viewport.draft, ["draft"]);
        viewport.set_heading(&[]);
        assert_eq!(viewport.history, ["previous user and assistant rows"]);
    }

    #[test]
    fn appended_separators_never_stack() {
        let mut v = Viewport::default();
        v.append(&["первый".into(), "".into()]);
        v.append(&["".into(), "".into(), "второй".into()]);
        assert_eq!(v.history, ["первый", "", "второй"]);
    }

    #[test]
    fn failed_selection_copy_is_retryable() {
        let mut v = Viewport::default();
        v.append(&["selected text".into()]);
        v.set_frame(
            &Frame {
                lines: vec!["prompt".into()],
                cursor: None,
            },
            0,
        );
        v.draw(&mut Vec::new(), (30, 4)).unwrap();
        v.mouse(mouse(MouseEventKind::Down(MouseButton::Left), 0, 0));
        v.mouse(mouse(MouseEventKind::Up(MouseButton::Left), 0, 7));
        v.selection.as_mut().unwrap().changed -= Duration::from_secs(1);
        assert!(v
            .copy_if_due(&mut std::io::Cursor::new(&mut [0u8; 0][..]))
            .is_err());
        assert!(!v.selection.as_ref().unwrap().copied);
        assert_eq!(v.copy_if_due(&mut Vec::new()).unwrap(), Some(8));
    }

    #[test]
    fn copies_only_after_selection_has_been_idle_for_a_second() {
        let mut v = Viewport::default();
        v.append(&["год 1799".into(), "рождение".into()]);
        v.set_frame(
            &Frame {
                lines: vec!["prompt".into()],
                cursor: None,
            },
            0,
        );
        v.draw(&mut Vec::new(), (30, 4)).unwrap();
        v.mouse(mouse(MouseEventKind::Down(MouseButton::Left), 0, 0));
        v.mouse(mouse(MouseEventKind::Drag(MouseButton::Left), 1, 2));
        let mut bytes = Vec::new();
        assert_eq!(v.copy_if_due(&mut bytes).unwrap(), None);
        assert!(bytes.is_empty());
        v.selection.as_mut().unwrap().changed -= Duration::from_secs(2);
        assert_eq!(v.copy_if_due(&mut bytes).unwrap(), None);
        v.mouse(mouse(MouseEventKind::Up(MouseButton::Left), 1, 2));
        assert_eq!(v.copy_if_due(&mut bytes).unwrap(), None);
        v.selection.as_mut().unwrap().changed -= Duration::from_secs(1);
        assert_eq!(
            v.copy_if_due(&mut bytes).unwrap(),
            Some("год 1799\nрож".graphemes(true).count())
        );
        assert_eq!(String::from_utf8(bytes).unwrap(), {
            let mut expected = Vec::new();
            super::super::clipboard::write_osc52(&mut expected, "год 1799\nрож").unwrap();
            String::from_utf8(expected).unwrap()
        });
        let mut again = Vec::new();
        assert_eq!(v.copy_if_due(&mut again).unwrap(), None);
        assert!(again.is_empty());
    }
}
