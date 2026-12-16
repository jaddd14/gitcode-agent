//! Keyboard-operated transcript with expandable tool results.

use super::{
    picker,
    render::Frame,
    tool_card,
    tool_timeline::{self, Item},
    widgets::Glyphs,
};
use crate::{
    provider::canonical::{Message, Role},
    theme::{ColorMode, Theme},
};
use crossterm::event::{Event, KeyCode, KeyEventKind, KeyModifiers};
use std::collections::BTreeSet;

#[derive(Clone, Copy)]
enum RowStyle {
    Text,
    Group,
    Detail { branch: &'static str, output: bool },
}

struct Row {
    text: String,
    group: Option<usize>,
    style: RowStyle,
}

impl Row {
    fn text(text: String) -> Self {
        Self {
            text,
            group: None,
            style: RowStyle::Text,
        }
    }

    fn detail(text: String, group: usize, branch: &'static str, output: bool) -> Self {
        Self {
            text,
            group: Some(group),
            style: RowStyle::Detail { branch, output },
        }
    }

    fn is_group(&self) -> bool {
        matches!(self.style, RowStyle::Group)
    }
}

pub(super) struct Transcript {
    items: Vec<Item>,
    local_results: Vec<Item>,
    expanded: BTreeSet<usize>,
    rows: Vec<Row>,
    width: usize,
    selected: Option<usize>,
}

impl Transcript {
    pub fn new(messages: &[Message]) -> Self {
        Self {
            items: tool_timeline::items(messages),
            local_results: Vec::new(),
            expanded: BTreeSet::new(),
            rows: Vec::new(),
            width: 0,
            selected: None,
        }
    }

    pub fn refresh(&mut self, messages: &[Message]) {
        let previous_count = self.items.len();
        self.items = tool_timeline::items(messages);
        self.expanded = self
            .expanded
            .iter()
            .map(|&index| {
                if index < previous_count {
                    index
                } else {
                    self.items.len() + (index - previous_count)
                }
            })
            .collect();
        self.rows.clear();
    }

    pub fn set_local_results<'a>(
        &mut self,
        results: impl Iterator<Item = &'a crate::tools::BackgroundCompletion>,
    ) {
        self.local_results = results
            .map(|result| {
                Item::Tools(tool_timeline::Receipt {
                    groups: vec![tool_timeline::Group::from_local_completion(result)],
                })
            })
            .collect();
        self.rows.clear();
    }

    fn item(&self, index: usize) -> Option<&Item> {
        index.checked_sub(self.items.len()).map_or_else(
            || self.items.get(index),
            |local_index| self.local_results.get(local_index),
        )
    }

    fn layout(&mut self, width: usize) {
        let width = width.max(1);
        if self.width == width && !self.rows.is_empty() {
            return;
        }
        self.width = width;
        let ascii = Glyphs::detect().ascii;
        let mut rows = Vec::new();
        for (index, item) in self.items.iter().chain(&self.local_results).enumerate() {
            match item {
                Item::Text { role, text } => {
                    let speaker = if *role == Role::User {
                        "You"
                    } else {
                        "GitCode"
                    };
                    let prefix = format!("{speaker}: ");
                    let indent = " ".repeat(prefix.chars().count());
                    let available = width.saturating_sub(prefix.chars().count() + 2).max(1);
                    for (line_index, line) in wrap_lines(text, available).enumerate() {
                        let head = if line_index == 0 { &prefix } else { &indent };
                        rows.push(Row::text(format!("{head}{line}")));
                    }
                }
                Item::Tools(receipt) => {
                    rows.push(Row {
                        text: String::new(),
                        group: Some(index),
                        style: RowStyle::Group,
                    });
                    if self.expanded.contains(&index) {
                        let available = width.saturating_sub(8).max(1);
                        let mut steps = receipt.steps().peekable();
                        while let Some(step) = steps.next() {
                            let last = steps.peek().is_none();
                            let branch = match (ascii, last) {
                                (true, false) => "  |- ",
                                (true, true) => "  \\- ",
                                (false, false) => "  ├─ ",
                                (false, true) => "  └─ ",
                            };
                            let indent = if last {
                                "     "
                            } else if ascii {
                                "  |  "
                            } else {
                                "  │  "
                            };
                            let label = step.detail_label();
                            for (line_index, line) in wrap_lines(&label, available).enumerate() {
                                let lead = if line_index == 0 { branch } else { indent };
                                rows.push(Row::detail(line, index, lead, false));
                            }
                            let output = super::plain(&step.output.replace('\t', "    "));
                            for line in
                                wrap_lines(&output, available).filter(|_| !output.is_empty())
                            {
                                rows.push(Row::detail(line, index, indent, true));
                            }
                        }
                    }
                }
            }
        }
        if rows.is_empty() {
            rows.push(Row::text("No conversation history yet.".into()));
        }
        let last = rows.len() - 1;
        self.selected = Some(
            self.selected
                .or_else(|| rows.iter().rposition(Row::is_group))
                .unwrap_or(last)
                .min(last),
        );
        self.rows = rows;
    }

    pub fn frame(&mut self, width: usize, height: usize, mode: ColorMode) -> Frame {
        self.layout(width);
        let theme = Theme::default();
        let chrome = theme.transcript_chrome();
        let capacity = height.saturating_sub(2).max(1);
        let selected = self.selected.unwrap_or(0);
        let last_start = self.rows.len().saturating_sub(capacity);
        let start = selected.saturating_sub(capacity / 2).min(last_start);
        let mut lines = vec![picker::heading(
            &format!("  Transcript · {}/{}", selected + 1, self.rows.len()),
            width,
            &theme,
            mode,
        )];
        for (index, row) in self.rows.iter().enumerate().skip(start).take(capacity) {
            let selected = index == selected;
            lines.push(match row.style {
                RowStyle::Text => {
                    let lead = picker::text(
                        if selected { "*  " } else { "   " },
                        width,
                        chrome.accent,
                        mode,
                    );
                    let body = picker::text(
                        &row.text,
                        width.saturating_sub(3),
                        if selected { chrome.text } else { chrome.muted },
                        mode,
                    );
                    format!("{lead}{body}")
                }

                RowStyle::Group => {
                    let expanded = row
                        .group
                        .is_some_and(|group| self.expanded.contains(&group));
                    let toggle = if expanded { '-' } else { '+' };
                    let marker = if selected { '*' } else { ' ' };
                    let lead = picker::text(
                        &format!("{marker} {toggle} "),
                        width,
                        if selected {
                            chrome.accent
                        } else {
                            chrome.structure
                        },
                        mode,
                    );
                    let label = row
                        .group
                        .and_then(|group| self.item(group))
                        .and_then(|item| {
                            if let Item::Tools(receipt) = item {
                                Some(tool_card::receipt_label(
                                    receipt,
                                    width.saturating_sub(4),
                                    &theme,
                                    mode,
                                ))
                            } else {
                                None
                            }
                        })
                        .unwrap_or_default();
                    format!("{lead}{label}")
                }
                RowStyle::Detail { branch, output } => {
                    let marker = picker::text(
                        if selected { "*  " } else { "   " },
                        width,
                        chrome.accent,
                        mode,
                    );
                    format!(
                        "{marker}{}",
                        tool_card::group_tree_row(
                            branch,
                            &row.text,
                            output,
                            width.saturating_sub(3),
                            &theme,
                            mode
                        )
                    )
                }
            });
        }
        lines.resize(capacity + 1, String::new());
        lines.push(picker::text(
            "  ↑↓ / PgUp / PgDn   p/n groups   Enter details   Esc back",
            width,
            chrome.muted,
            mode,
        ));
        Frame {
            lines: picker::constrain(lines, height),
            cursor: None,
        }
    }

    /// Return true if the viewer should close.
    pub fn key(&mut self, event: &Event, width: usize, height: usize) -> bool {
        let Event::Key(key) = event else { return false };
        if key.kind == KeyEventKind::Release {
            return false;
        }
        self.layout(width);
        let selected = self.selected.unwrap_or(0);
        let page = height.saturating_sub(2).max(1);
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        let last = self.rows.len().saturating_sub(1);
        self.selected = Some(match key.code {
            KeyCode::Esc | KeyCode::Char('q') => return true,
            KeyCode::Char('o' | 'c') if ctrl => return true,
            KeyCode::Up | KeyCode::Char('k') => selected.saturating_sub(1),
            KeyCode::Down | KeyCode::Char('j') => (selected + 1).min(last),
            KeyCode::PageUp => selected.saturating_sub(page),
            KeyCode::PageDown => selected.saturating_add(page).min(last),
            KeyCode::Home => 0,
            KeyCode::End => last,
            KeyCode::Char('p') => self.rows[..selected]
                .iter()
                .rposition(Row::is_group)
                .unwrap_or(selected),
            KeyCode::Char('n') => self
                .rows
                .iter()
                .enumerate()
                .skip(selected + 1)
                .find_map(|(index, row)| row.is_group().then_some(index))
                .unwrap_or(selected),
            KeyCode::Enter => {
                if let Some(group) = self.rows.get(selected).and_then(|row| row.group) {
                    if !self.expanded.remove(&group) {
                        self.expanded.insert(group);
                    }
                    self.rows.clear();
                    self.layout(width);
                    self.rows
                        .iter()
                        .position(|row| row.is_group() && row.group == Some(group))
                        .unwrap_or(selected.min(self.rows.len().saturating_sub(1)))
                } else {
                    selected
                }
            }
            _ => selected,
        });
        false
    }
}

fn wrap_lines(text: &str, width: usize) -> impl Iterator<Item = String> + '_ {
    text.split('\n').flat_map(move |line| {
        if line.is_empty() {
            vec![String::new()]
        } else {
            super::markdown::wrap(line, width)
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::provider::canonical::Content;
    use crossterm::event::KeyEvent;
    use serde_json::json;

    fn key(code: KeyCode) -> Event {
        Event::Key(KeyEvent::new(code, KeyModifiers::NONE))
    }

    #[test]
    fn transcript_labels_are_english_without_rewriting_messages() {
        let messages = vec![Message::text(Role::User, "Пример пользователя")];
        let mut viewer = Transcript::new(&messages);
        let frame = viewer.frame(78, 12, ColorMode::None).lines.join("\n");
        assert!(frame.contains("Transcript ·"));
        assert!(frame.contains("You: Пример пользователя"));
        assert!(frame.contains("Enter details"));
        let empty = Transcript::new(&[]).frame(78, 12, ColorMode::None);
        assert!(empty
            .lines
            .join("\n")
            .contains("No conversation history yet."));
    }

    #[test]
    fn transcript_reaches_recent_messages_and_expands_a_real_tree() {
        let mut messages: Vec<_> = (0..15)
            .map(|index| Message::text(Role::User, format!("old message {index}")))
            .collect();
        let calls = (1..=2)
            .map(|id| Content::ToolUse {
                id: id.to_string(),
                name: "Read".into(),
                input: json!({"path": format!("file-{id}.txt")}),
            })
            .collect();
        let results = (1..=2)
            .map(|id| Content::ToolResult {
                tool_use_id: id.to_string(),
                content: format!("result {id}\nsecond line"),
                is_error: false,
            })
            .collect();
        messages.push(Message {
            role: Role::Assistant,
            content: calls,
        });
        messages.push(Message {
            role: Role::User,
            content: results,
        });
        let mut viewer = Transcript::new(&messages);
        let frame = viewer.frame(80, 8, ColorMode::None).lines.join("\n");
        assert!(frame.contains("old message 14"));
        assert!(frame.contains("Read 2 files"));
        assert!(frame.contains("+ Read 2 files"));
        assert!(!frame.contains(['▸', '▾']));
        assert!(!frame.contains("result 1"));
        assert!(!viewer.key(&key(KeyCode::Enter), 80, 16));
        let frame = viewer.frame(80, 16, ColorMode::None).lines.join("\n");
        let glyph = if Glyphs::detect().ascii {
            "\\-"
        } else {
            "└─"
        };
        assert!(frame.contains(&format!("{glyph} Read(file-2.txt)")));
        assert!(frame.contains("- Read 2 files"));
        assert!(!frame.contains(['▸', '▾']));
        assert!(frame.contains("result 2"));
        assert!(!viewer.key(&key(KeyCode::Enter), 80, 16));
        assert!(!viewer
            .frame(80, 16, ColorMode::None)
            .lines
            .join("\n")
            .contains("result 2"));
        assert!(viewer.key(&key(KeyCode::Esc), 80, 16));
    }
}
