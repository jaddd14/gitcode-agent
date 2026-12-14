//! Small compile-time UI string table.

/// Interface locale. Legacy Russian selections still resolve to English.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Language {
    /// Legacy configuration value retained for compatibility.
    Ru,
    /// English, the interface language.
    #[default]
    En,
}

/// Stable string identifiers, independent of visible labels.
#[derive(Debug, Clone, Copy)]
pub enum Key {
    /// Input readiness label.
    Ready,
    /// Cancellation label.
    Cancelled,
    /// Permission approval action.
    Approve,
    /// Permission rejection action.
    Deny,
    /// Context usage label.
    Context,
    /// Staged image indicator in the prompt.
    ImageAttached,
    /// Successful explicit clipboard image staging.
    ImageStaged,
    /// Clipboard did not contain an image.
    ClipboardNoImage,
    /// Prefix for a failed explicit image read.
    ImageNotAttached,
    /// Slash commands cannot carry image attachments.
    CommandImageRejected,
    /// Privacy-safe completion notification.
    TurnCompleted,
}

/// Resolve an interface label without allocating.
pub fn text(_language: Language, key: Key) -> &'static str {
    match key {
        Key::Ready => "Ready",
        Key::Cancelled => "Cancelled",
        Key::Approve => "Approve",
        Key::Deny => "Deny",
        Key::Context => "Context",
        Key::ImageAttached => "[PNG attached · Enter sends · Esc/Ctrl+C clears]",
        Key::ImageStaged => "PNG attached to this draft; Enter sends, Esc/Ctrl+C clears",
        Key::ClipboardNoImage => "No image on the clipboard. The draft is unchanged.",
        Key::ImageNotAttached => "Image not attached",
        Key::CommandImageRejected => {
            "Command not run; image discarded. Paste it again with a regular prompt."
        }
        Key::TurnCompleted => "Turn completed",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn english_is_the_default_and_legacy_locales_use_english() {
        assert_eq!(Language::default(), Language::En);
        assert_eq!(text(Language::En, Key::Ready), "Ready");
        assert_eq!(text(Language::Ru, Key::Ready), "Ready");
        assert_eq!(text(Language::Ru, Key::TurnCompleted), "Turn completed");
    }
}
