//! Local palette selection with live preview and explicit confirmation.

use super::{
    picker,
    render::{Frame, Renderer},
};
use crate::theme::{self, ColorMode, RosePreset, Theme, ThemeChoice, WhiteMode};
use crossterm::event::{Event, EventStream, KeyCode, KeyEventKind, KeyModifiers};
use futures_util::StreamExt;
use std::io;
use unicode_width::UnicodeWidthStr;

fn rows(
    choice: ThemeChoice,
    selected: usize,
    width: usize,
    height: usize,
    mode: ColorMode,
) -> Vec<String> {
    let theme = Theme::from_choice(choice);
    let mut out = Vec::new();
    if height >= 3 {
        out.push(picker::sheet_title(
            "Themes", "Preview", width, &theme, mode,
        ));
    }
    let show_tone = height >= 4;
    let capacity = height
        .saturating_sub(out.len() + usize::from(height >= 2) + usize::from(show_tone))
        .max(1);
    let start = picker::centered_start(selected, RosePreset::ALL.len(), capacity);
    for (index, preset) in RosePreset::ALL
        .iter()
        .enumerate()
        .skip(start)
        .take(capacity)
    {
        let sample = Theme::from_choice(ThemeChoice {
            preset: *preset,
            ..choice
        });
        let glyph = if super::widgets::Glyphs::detect().ascii {
            "[=]"
        } else {
            "■"
        };
        let swatch = (width >= 19).then(|| (width - 3).min(20));
        let row = picker::entry(
            index == selected,
            preset.label(),
            "",
            swatch.unwrap_or(width),
            &theme,
            mode,
        );
        if let Some(column) = swatch {
            let gap = column.saturating_sub(super::widgets::unstyled(&row).width());
            out.push(format!(
                "{row}{}{}",
                " ".repeat(gap),
                picker::text(glyph, 3, sample.rose, mode)
            ));
        } else {
            out.push(row);
        }
    }
    if show_tone {
        out.push(picker::text(
            match choice.white {
                WhiteMode::Soft => "   Text tone · Soft",
                WhiteMode::Pure => "   Text tone · Pure",
            },
            width,
            theme.panel_text,
            mode,
        ));
    }
    if height >= 2 {
        out.push(picker::keys(
            "↑↓ Theme   Tab Text tone   Enter Save   Esc Cancel",
            "↑↓ · Tab · Enter · Esc",
            width,
            &theme,
            mode,
        ));
    }
    out
}

/// Preview choices immediately; cancellation restores the previous runtime palette.
pub async fn select(
    renderer: &mut Renderer<io::Stdout>,
    events: &mut EventStream,
) -> io::Result<Option<ThemeChoice>> {
    let original = theme::active_choice();
    let mut choice = original;
    let total = RosePreset::ALL.len();
    let mut selected = RosePreset::ALL
        .iter()
        .position(|preset| *preset == choice.preset)
        .unwrap_or(0);
    let result = async {
        loop {
            renderer.set_theme(Theme::from_choice(choice));
            let (width, height) = renderer.size();
            let lines = rows(
                choice,
                selected,
                width.saturating_sub(1),
                picker::settings_height(height),
                renderer.color_mode(),
            );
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
                    KeyCode::Up => selected = (selected + total - 1) % total,
                    KeyCode::Down => selected = (selected + 1) % total,
                    KeyCode::Tab | KeyCode::Left | KeyCode::Right | KeyCode::Char(' ') => {
                        choice.white = match choice.white {
                            WhiteMode::Soft => WhiteMode::Pure,
                            WhiteMode::Pure => WhiteMode::Soft,
                        }
                    }
                    KeyCode::Enter => return Ok(Some(choice)),
                    _ => {}
                },
                Some(Ok(Event::Resize(w, h))) => renderer.resize(w.into(), h.into()),
                Some(Err(error)) => return Err(error),
                None => return Ok(None),
                _ => {}
            }
            choice.preset = RosePreset::ALL[selected];
        }
    }
    .await;
    renderer.set_theme(Theme::from_choice(original));
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn swatches_share_a_column_without_overflow() {
        for width in [22, 38, 82] {
            let lines = rows(ThemeChoice::default(), 0, width, 9, ColorMode::None);
            let mut columns = lines
                .iter()
                .filter_map(|row| row.find('■').map(|at| row[..at].width()));
            if let Some(first) = columns.next() {
                assert!(columns.all(|column| first == column));
            }
            assert!(lines.iter().all(|line| line.width() <= width));
        }
    }

    #[test]
    fn exposes_black_alongside_the_rose_presets() {
        let body = rows(
            ThemeChoice::default(),
            0,
            82,
            picker::height(24),
            ColorMode::None,
        )
        .join("\n");
        for preset in RosePreset::ALL {
            assert!(body.contains(preset.label()));
        }
        let black = ThemeChoice {
            preset: RosePreset::Black,
            ..ThemeChoice::default()
        };
        let narrow = rows(black, RosePreset::ALL.len() - 1, 28, 7, ColorMode::None);
        assert!(narrow.concat().contains("Black"));
        assert!(body.contains("Pure"));
        let soft = ThemeChoice {
            white: WhiteMode::Soft,
            ..ThemeChoice::default()
        };
        assert!(rows(soft, 0, 100, 20, ColorMode::None)
            .join("\n")
            .contains("Soft"));
        let pure = ThemeChoice {
            white: WhiteMode::Pure,
            ..ThemeChoice::default()
        };
        assert!(rows(pure, 0, 100, 20, ColorMode::None)
            .join("\n")
            .contains("Pure"));
    }
}
