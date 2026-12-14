//! Searchable, paginated model selection backed by the current provider.
use super::{
    picker,
    render::{Frame, Renderer},
};
use crate::{
    provider::transport::Client,
    theme::{ColorMode, Theme},
};
use crossterm::event::{Event, EventStream, KeyCode, KeyEventKind, KeyModifiers};
use futures_util::StreamExt;
use std::io;

fn filter(models: &[String], query: &str) -> Vec<usize> {
    let query = query.to_lowercase();
    models
        .iter()
        .enumerate()
        .filter_map(|(i, model)| model.to_lowercase().contains(&query).then_some(i))
        .collect()
}

fn capacity(height: usize) -> usize {
    height
        .saturating_sub(
            usize::from(height >= 3)
                + usize::from(height >= 4)
                + usize::from(height >= 2)
                + usize::from(height >= 7)
                + usize::from(height >= 9),
        )
        .max(1)
}

#[allow(clippy::too_many_arguments)]
fn rows(
    models: &[String],
    results: &[usize],
    current: &str,
    query: &str,
    selected: usize,
    width: usize,
    height: usize,
    mode: ColorMode,
) -> Vec<String> {
    let theme = Theme::default();
    let capacity = capacity(height);
    let active = selected.min(results.len().saturating_sub(1));
    let page = active / capacity;
    let mut out = Vec::new();
    if height >= 3 {
        let detail = if results.is_empty() {
            "No matches".to_owned()
        } else {
            format!("{} of {}", active + 1, results.len())
        };
        out.push(picker::sheet_title("Models", &detail, width, &theme, mode));
    }
    if height >= 9 {
        out.push(String::new());
    }
    if height >= 4 {
        let search = if query.is_empty() {
            "   Search · start typing".to_owned()
        } else {
            format!(
                "   Search · {}",
                picker::middle_clip(&super::plain(query), width.saturating_sub(11))
            )
        };
        out.push(picker::text(
            &search,
            width,
            picker::note_color(&theme),
            mode,
        ));
    }
    if results.is_empty() {
        out.push(picker::text(
            "   No models found",
            width,
            theme.panel_text,
            mode,
        ));
    } else {
        for (position, index) in results
            .iter()
            .enumerate()
            .skip(page * capacity)
            .take(capacity)
        {
            let model = &models[*index];
            out.push(picker::entry(
                position == active,
                &super::plain(model),
                if model == current { "active" } else { "" },
                width,
                &theme,
                mode,
            ));
        }
    }
    if height >= 7 {
        out.push(String::new());
    }
    if height >= 2 {
        out.push(picker::keys(
            "↑↓ Choose   PgUp/PgDn Page   Enter Apply   Esc Back",
            "↑↓ · PgUp/Dn · Enter · Esc",
            width,
            &theme,
            mode,
        ));
    }
    out
}

fn catalog_status(
    renderer: &mut Renderer<io::Stdout>,
    message: &str,
    failure: bool,
) -> io::Result<()> {
    let (width, height) = renderer.size();
    let width = width.saturating_sub(1);
    let theme = Theme::default();
    let mode = renderer.color_mode();
    let mut lines = vec![
        picker::sheet_title(
            "Models",
            if failure {
                "Catalog unavailable"
            } else {
                "Provider catalog"
            },
            width,
            &theme,
            mode,
        ),
        picker::text(
            &format!("   {message}"),
            width,
            if failure {
                theme.error
            } else {
                theme.panel_text
            },
            mode,
        ),
    ];
    if failure && height >= 5 {
        lines.push(picker::text(
            "   Or enter /model <ID>",
            width,
            picker::note_color(&theme),
            mode,
        ));
    }
    lines.push(picker::keys(
        if failure {
            "R Retry   Esc Back"
        } else {
            "Esc Cancel"
        },
        if failure { "R · Esc" } else { "Esc" },
        width,
        &theme,
        mode,
    ));
    renderer.paint_styled(&Frame {
        lines: picker::constrain(lines, height),
        cursor: None,
    })
}

fn paste_query(query: &mut String, text: &str) {
    let capacity = 128usize.saturating_sub(query.chars().count());
    query.extend(
        text.trim()
            .chars()
            .filter(|c| !c.is_control())
            .take(capacity),
    );
}

/// Fetch and select a model; cancellation preserves the current selection.
pub async fn select(
    renderer: &mut Renderer<io::Stdout>,
    events: &mut EventStream,
    current: &str,
    client: &Client,
) -> io::Result<Option<String>> {
    let models = 'fetch: loop {
        catalog_status(renderer, "Loading provider models…", false)?;
        let request = client.list_models();
        tokio::pin!(request);
        let result = loop {
            tokio::select! {
                result = &mut request => break result,
                event = events.next() => match event {
                    Some(Ok(Event::Key(key))) if key.kind != KeyEventKind::Release && (key.code == KeyCode::Esc || (key.code == KeyCode::Char('c') && key.modifiers.contains(KeyModifiers::CONTROL))) => return Ok(None),
                    Some(Ok(Event::Resize(w, h))) => {
                        renderer.resize(w.into(), h.into());
                        catalog_status(renderer, "Loading provider models…", false)?;
                    },
                    Some(Err(error)) => return Err(error),
                    None => return Ok(None),
                    _ => {}
                }
            }
        };
        match result {
            Ok(models) => break 'fetch models,
            Err(message) => loop {
                catalog_status(renderer, &super::plain(&message), true)?;
                match events.next().await {
                    Some(Ok(Event::Key(key))) if key.kind != KeyEventKind::Release => {
                        match key.code {
                            KeyCode::Char('r' | 'R' | 'к' | 'К') => continue 'fetch,
                            KeyCode::Esc => return Ok(None),
                            KeyCode::Char('c') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                                return Ok(None)
                            }
                            _ => {}
                        }
                    }
                    Some(Ok(Event::Resize(w, h))) => renderer.resize(w.into(), h.into()),
                    Some(Err(error)) => return Err(error),
                    None => return Ok(None),
                    _ => {}
                }
            },
        }
    };
    let mut query = String::new();
    let mut selected = models.iter().position(|m| m == current).unwrap_or(0);
    loop {
        let results = filter(&models, &query);
        selected = selected.min(results.len().saturating_sub(1));
        let (width, height) = renderer.size();
        let menu_height = picker::settings_height(height);
        let capacity = capacity(menu_height);
        renderer.paint_styled(&Frame {
            lines: rows(
                &models,
                &results,
                current,
                &query,
                selected,
                width.saturating_sub(1),
                menu_height,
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
                KeyCode::Up => selected = selected.saturating_sub(1),
                KeyCode::Down => selected = (selected + 1).min(results.len().saturating_sub(1)),
                KeyCode::PageUp | KeyCode::Left => selected = selected.saturating_sub(capacity),
                KeyCode::PageDown | KeyCode::Right => {
                    selected = (selected + capacity).min(results.len().saturating_sub(1))
                }
                KeyCode::Enter => {
                    if let Some(index) = results.get(selected) {
                        return Ok(Some(models[*index].clone()));
                    }
                }
                KeyCode::Backspace => {
                    query.pop();
                    selected = 0;
                }
                KeyCode::Char(c)
                    if !key.modifiers.intersects(
                        KeyModifiers::CONTROL | KeyModifiers::ALT | KeyModifiers::SUPER,
                    ) && query.chars().count() < 128 =>
                {
                    query.push(c);
                    selected = 0;
                }
                _ => {}
            },
            Some(Ok(Event::Paste(text))) => {
                paste_query(&mut query, &text);
                selected = 0;
            }
            Some(Ok(Event::Resize(w, h))) => renderer.resize(w.into(), h.into()),
            Some(Err(error)) => return Err(error),
            None => return Ok(None),
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn pasted_model_fragment_uses_the_same_bounded_search() {
        let mut query = "provider/".to_owned();
        paste_query(&mut query, "  example-model\t\n");
        assert_eq!(query, "provider/example-model");
        assert_eq!(filter(&["provider/EXAMPLE-MODEL".into()], &query), [0]);
        paste_query(&mut query, &"界".repeat(200));
        assert_eq!(query.chars().count(), 128);
    }

    #[test]
    fn large_catalog_is_searchable_and_each_page_keeps_the_selection_visible() {
        let models: Vec<_> = (0..400).map(|i| format!("model-{i:03}")).collect();
        let results = filter(&models, "");
        for selected in [0, 4, 5, 120, 399] {
            let output = rows(
                &models,
                &results,
                "model-120",
                "",
                selected,
                80,
                10,
                ColorMode::None,
            );
            assert!(output.len() <= 10);
            assert!(output
                .join("\n")
                .contains(&format!("› {}", models[selected])));
            assert!(!output.join("\n").contains('╭'));
        }
        assert_eq!(filter(&models, "MODEL-399"), vec![399]);
        assert!(filter(&models, "absent").is_empty());
    }

    #[test]
    fn narrow_picker_keeps_model_variant_and_keyboard_hints() {
        use unicode_width::UnicodeWidthStr;
        let models = ["org/a-long-кириллическое-название-2026-v2".into()];
        let body = rows(&models, &[0], &models[0], "", 0, 29, 5, ColorMode::None);
        assert!(body
            .iter()
            .any(|line| line.contains("2026-v2") && line.contains("active")));
        assert!(body
            .iter()
            .any(|line| line.contains("Enter") && line.contains("Esc")));
        assert!(body.iter().all(|line| line.width() <= 29));
    }
}
