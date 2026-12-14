//! Shared, borderless styling for interactive selection menus.
use crate::theme::{self, ColorMode, Rgb, Theme};
use unicode_segmentation::UnicodeSegmentation;
use unicode_width::UnicodeWidthStr;

pub(super) fn text(value: &str, width: usize, color: Rgb, mode: ColorMode) -> String {
    let value = super::widgets::ellipsis(value, width, super::widgets::Glyphs::detect().ascii);
    format!(
        "{}{}{}",
        theme::foreground(color, mode),
        value,
        theme::reset(mode)
    )
}

pub(super) fn heading(value: &str, width: usize, theme: &Theme, mode: ColorMode) -> String {
    format!(
        "{}{}",
        theme::bold(mode),
        text(value, width, theme.text, mode)
    )
}

pub(super) fn choice(
    marker: bool,
    primary: &str,
    description: &str,
    width: usize,
    theme: &Theme,
    mode: ColorMode,
) -> String {
    let marker_text = if marker { "› " } else { "  " };
    let marker_part = text(&format!(" {marker_text}"), width, theme.rose, mode);
    let remaining = width.saturating_sub(3);
    let primary_part = text(
        primary,
        remaining,
        if marker { theme.text } else { theme.panel_text },
        mode,
    );
    let used = super::widgets::unstyled(&primary_part).width();
    let description_part = text(
        description,
        remaining.saturating_sub(used),
        theme.placeholder,
        mode,
    );
    format!("{marker_part}{primary_part}{description_part}")
}

pub(super) fn height(terminal_height: usize) -> usize {
    terminal_height
        .saturating_mul(35)
        .div_ceil(100)
        .max(3)
        .min(terminal_height)
}

pub(super) fn constrain(mut lines: Vec<String>, height: usize) -> Vec<String> {
    while lines.len() > height {
        if let Some(index) = lines
            .iter()
            .position(|line| super::widgets::unstyled(line).trim().is_empty())
        {
            lines.remove(index);
        } else if lines.len() > 2 {
            lines.remove(1);
        } else {
            lines.remove(0);
        }
    }
    lines
}

// A prompt placeholder can fade into the canvas, but instructions and labels
// need enough contrast to remain useful in every settings palette.
pub(super) fn note_color(theme: &Theme) -> Rgb {
    fn channel(low: u8, high: u8) -> u8 {
        ((2 * u16::from(low) + 3 * u16::from(high)) / 5) as u8
    }
    let low = theme.placeholder;
    let high = theme.panel_text;
    Rgb(
        channel(low.0, high.0),
        channel(low.1, high.1),
        channel(low.2, high.2),
    )
}

/// Match placement across settings sheets without taking over the terminal.
pub(super) fn settings_height(terminal_height: usize) -> usize {
    height(terminal_height).max(5).min(terminal_height)
}

pub(super) fn centered_start(selected: usize, total: usize, count: usize) -> usize {
    selected
        .saturating_sub(count / 2)
        .min(total.saturating_sub(count))
}

pub(super) fn sheet_title(
    title: &str,
    meta: &str,
    width: usize,
    theme: &Theme,
    mode: ColorMode,
) -> String {
    let title = format!("  {title}");
    let gap = width.saturating_sub(title.width() + meta.width() + 2);
    if meta.is_empty() || gap < 2 {
        return heading(&title, width, theme, mode);
    }
    format!(
        "{}{}{}  ",
        heading(&title, width, theme, mode),
        " ".repeat(gap),
        text(meta, meta.width(), note_color(theme), mode)
    )
}

pub(super) fn keys(
    full: &str,
    compact: &str,
    width: usize,
    theme: &Theme,
    mode: ColorMode,
) -> String {
    let value = if full.width() + 2 <= width {
        full
    } else {
        compact
    };
    text(&format!("  {value}"), width, note_color(theme), mode)
}

fn take_cells<'a>(chars: impl Iterator<Item = &'a str>, limit: usize) -> Vec<&'a str> {
    let mut remaining = limit;
    chars
        .take_while(|piece| {
            let width = piece.width();
            if width > remaining {
                false
            } else {
                remaining -= width;
                true
            }
        })
        .collect()
}

fn ellipsis_mark() -> &'static str {
    if super::widgets::Glyphs::detect().ascii {
        "..."
    } else {
        "…"
    }
}

pub(super) fn middle_clip(value: &str, width: usize) -> String {
    if value.width() <= width {
        return value.to_owned();
    }
    let ellipsis = ellipsis_mark();
    if width <= ellipsis.width() + 3 {
        return super::widgets::ellipsis(value, width, super::widgets::Glyphs::detect().ascii);
    }
    let available = width - ellipsis.width();
    let tail = take_cells(value.graphemes(true).rev(), available / 2);
    let used = tail.iter().map(|piece| piece.width()).sum::<usize>();
    let front = take_cells(value.graphemes(true), available - used);
    format!(
        "{}{}{}",
        front.concat(),
        ellipsis,
        tail.into_iter().rev().collect::<String>()
    )
}

pub(super) fn entry(
    selected: bool,
    label: &str,
    badge: &str,
    width: usize,
    theme: &Theme,
    mode: ColorMode,
) -> String {
    let available = width.saturating_sub(3);
    let badge = if !badge.is_empty() && available >= badge.width() + 8 {
        badge
    } else {
        ""
    };
    let label_limit = if badge.is_empty() {
        available
    } else {
        available - badge.width() - 2
    };
    let label = middle_clip(label, label_limit);
    let prefix = if !selected {
        "   "
    } else if super::widgets::Glyphs::detect().ascii {
        " > "
    } else {
        " › "
    };
    let label_color = if selected {
        theme.text
    } else {
        theme.panel_text
    };
    let lead = text(prefix, width, theme.rose, mode);
    let body = text(&label, label_limit, label_color, mode);
    if badge.is_empty() {
        format!("{lead}{body}")
    } else {
        let gap = available.saturating_sub(label.width() + badge.width());
        let badge = text(badge, badge.width(), note_color(theme), mode);
        format!("{lead}{body}{}{badge}", " ".repeat(gap))
    }
}

/// Show the editable tail, with a caret following the visible graphemes.
pub(super) fn field_value(
    value: &str,
    placeholder: &str,
    width: usize,
    theme: &Theme,
    mode: ColorMode,
) -> (String, usize) {
    const INDENT: usize = 3;
    let content_width = width.saturating_sub(INDENT + 1);
    let content = if value.is_empty() {
        placeholder.to_owned()
    } else if value.width() <= content_width {
        value.to_owned()
    } else {
        let mark = ellipsis_mark();
        if mark.width() >= content_width {
            String::new()
        } else {
            let pieces = take_cells(value.graphemes(true).rev(), content_width - mark.width());
            format!("{mark}{}", pieces.into_iter().rev().collect::<String>())
        }
    };
    let caret = if value.is_empty() {
        INDENT
    } else {
        INDENT + content.width()
    };
    (
        text(
            &format!("   {content}"),
            width,
            if value.is_empty() {
                note_color(theme)
            } else {
                theme.text
            },
            mode,
        ),
        caret.min(width.saturating_sub(1)),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn form_and_entry_keep_unicode_suffix_and_cursor_within_the_cell_budget() {
        let theme = Theme::default();
        for width in [13, 24, 45, 80] {
            let name = "длинное-название-👩‍💻-модели-с-окончанием-v2";
            let (field, caret) = field_value(name, "Empty", width, &theme, ColorMode::None);
            assert!(field.width() <= width && caret < width);
            assert!(field.ends_with("v2"), "{field}");
            let row = entry(true, name, "saved", width, &theme, ColorMode::None);
            assert!(row.width() <= width && row.contains("v2"), "{row}");
        }
        let (empty, caret) = field_value("", "Enter endpoint", 30, &theme, ColorMode::None);
        assert!(empty.contains("Enter endpoint"));
        assert_eq!(caret, 3);
    }
}
