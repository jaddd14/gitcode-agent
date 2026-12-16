//! Terminal safety for titles, independent of the subject and language.

use crate::{
    credentials::Secret,
    provider::canonical::{Content, Message, Role},
};

pub(crate) const TITLE_INPUT_LIMIT: usize = 4_096;

pub(crate) fn safe_title_text<'a>(prompt: &'a str, secret: Option<&Secret>) -> Option<&'a str> {
    let prompt = prompt.trim();
    if prompt.is_empty()
        || prompt
            .chars()
            .any(|c| c.is_control() && !matches!(c, '\n' | '\r' | '\t'))
        || crate::credentials::redact(prompt, secret.map(std::slice::from_ref).unwrap_or_default())
            != prompt
    {
        return None;
    }
    if std::env::vars_os().any(|(key, value)| {
        let key = key.to_string_lossy().to_ascii_uppercase();
        value.to_str().is_some_and(|value| {
            value.len() >= 8
                && ["KEY", "TOKEN", "SECRET", "PASSWORD"]
                    .iter()
                    .any(|part| key.contains(part))
                && prompt.contains(value)
        })
    }) {
        return None;
    }
    let lower = prompt.to_lowercase();
    if [
        "http://",
        "https://",
        "-----begin",
        "password:",
        "passphrase:",
        "secret:",
        "пароль:",
        "токен:",
        "секрет:",
        "ключ:",
    ]
    .iter()
    .any(|marker| lower.contains(marker))
    {
        return None;
    }
    Some(&prompt[..prompt.floor_char_boundary(TITLE_INPUT_LIMIT.min(prompt.len()))])
}

// Render a preview in the picker only. Never persist it as the session name.
pub(super) fn preview(message: &Message) -> Option<String> {
    let [Content::Text { text }] = message.content.as_slice() else {
        return None;
    };
    if message.role != Role::User || text.starts_with('[') || text.contains(['@', '=', '\\']) {
        return None;
    }
    manual(safe_title_text(text, None)?)
}

pub(crate) fn valid(title: &str) -> bool {
    !title.trim().is_empty() && title.chars().count() <= 200 && !title.chars().any(unsafe_char)
}

fn unsafe_char(c: char) -> bool {
    c.is_control()
        || matches!(c, '\u{00ad}' | '\u{061c}' | '\u{200b}'..='\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2060}'..='\u{206f}' | '\u{feff}')
}

// Preserve readable manual names without storing terminal or bidi controls.
pub(super) fn manual(name: &str) -> Option<String> {
    let cleaned: String = name
        .chars()
        .map(|c| if unsafe_char(c) { ' ' } else { c })
        .collect();
    let name: String = cleaned
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .chars()
        .take(200)
        .collect();
    (!name.is_empty()).then(|| name.trim_end().to_owned())
}
