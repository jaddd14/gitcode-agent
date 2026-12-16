//! One bounded, request-local walk over this client's configured credentials.
//! Only the preferred index is shared; no secrets, locks or tasks outlive a call
//! just to schedule failover.

use crate::credentials::Secret;
use std::sync::{
    atomic::{AtomicUsize, Ordering},
    Arc,
};

/// At most five replacements after the first credential, per logical request.
const MAX_SWITCHES: usize = 5;

#[derive(Clone, Default)]
pub(super) struct Preference(Option<Arc<AtomicUsize>>);

impl Preference {
    pub(super) fn new(secret: Option<&Secret>) -> Self {
        Self(
            secret
                .is_some_and(|s| s.values().len() > 1)
                .then(|| Arc::new(AtomicUsize::new(0))),
        )
    }

    pub(super) fn attempts<'a>(&'a self, secret: Option<&'a Secret>) -> Attempts<'a> {
        Attempts {
            secret,
            preference: self.0.as_deref(),
            first: self.0.as_ref().map_or(0, |p| p.load(Ordering::Relaxed)),
            offset: 0,
        }
    }
}

pub(super) struct Attempts<'a> {
    secret: Option<&'a Secret>,
    preference: Option<&'a AtomicUsize>,
    first: usize,
    offset: usize,
}

impl<'a> Attempts<'a> {
    pub(super) fn multiple(&self) -> bool {
        self.preference.is_some()
    }

    pub(super) fn current(&self) -> Option<&'a str> {
        let secret = self.secret?;
        if !self.multiple() {
            return Some(secret.expose());
        }
        let mut values = secret.values();
        let index = (self.first + self.offset) % values.len();
        values.nth(index)
    }

    /// Avoid overriding a concurrent successful promotion from a sibling request.
    fn prefer(&self, index: usize) {
        if let Some(preference) = self.preference {
            let _ = preference.compare_exchange(
                self.first,
                index,
                Ordering::Relaxed,
                Ordering::Relaxed,
            );
        }
    }

    pub(super) fn success(&self) {
        if self.offset > 0 {
            if let Some(secret) = self.secret {
                self.prefer((self.first + self.offset) % secret.values().len());
            }
        }
    }

    pub(super) fn advance(&mut self, reason: Reason, primary_request: bool) -> bool {
        let Some(secret) = self.secret else {
            return false;
        };
        let count = secret.values().len();
        if self.offset + 1 >= count {
            return false;
        }
        if self.offset == MAX_SWITCHES {
            // With a larger list, do not permanently starve credentials 7+ if
            // every credential in the first window has expired. Auxiliary requests
            // and failures shared across the service cannot steer the next turn.
            if primary_request && reason == Reason::Credential {
                self.prefer((self.first + self.offset + 1) % count);
            }
            return false;
        }
        self.offset += 1;
        true
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Reason {
    Credential,
    Transient,
}

pub(super) fn candidate(status: u16) -> bool {
    matches!(status, 401..=403 | 408 | 429 | 500 | 502..=504 | 529)
}

// Only inspect the bounded rejection body; it must never be logged or included
// in the eventual error. A generic rate limit is not a per-key rejection.
pub(super) fn classify(status: u16, body: &str) -> Option<Reason> {
    let details = body.to_ascii_lowercase().replace(['_', '-'], " ");
    if [
        "provider wide",
        "service unavailable",
        "overloaded",
        "global",
        "organization",
        "organisation",
        "account suspended",
        "account disabled",
        "account quota",
        "account limit",
        "account deactivated",
        "account blocked",
        "account wide",
        "project wide",
        "provider unavailable",
        "project quota",
        "project limit",
        "billing limit",
        "ip limit",
        "model not found",
        "invalid model",
        "context length exceeded",
        "model unavailable",
        "model rate limit",
        "unsupported region",
        "content policy",
        "safety policy",
    ]
    .iter()
    .any(|marker| details.contains(marker))
    {
        return None;
    }
    if let Ok(value) = serde_json::from_str::<serde_json::Value>(body) {
        let error = value.get("error").unwrap_or(&value);
        let scope = error
            .get("scope")
            .or_else(|| value.get("scope"))
            .and_then(|v| v.as_str());
        if scope.is_some_and(|s| !matches!(s, "key" | "api_key" | "token")) {
            return None;
        }
        if status == 429 {
            let per_key = scope.is_some()
                || ["code", "type"].into_iter().any(|field| {
                    error.get(field).and_then(|v| v.as_str()).is_some_and(|s| {
                        matches!(
                            s,
                            "key_quota_exceeded"
                                | "api_key_quota_exceeded"
                                | "token_quota_exceeded"
                                | "key_quota_exhausted"
                                | "api_key_quota_exhausted"
                                | "token_quota_exhausted"
                        )
                    })
                });
            return per_key.then_some(Reason::Credential);
        }
    }
    match status {
        401..=403 => Some(Reason::Credential),
        408 | 500 | 502..=504 | 529 => Some(Reason::Transient),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn one_key_spaces_and_duplicate_lines_cannot_enable_rotation() {
        for text in ["alpha", "alpha\n", "alpha\r\n\r\nalpha\r\n"] {
            let secret = Secret::from_file(text.to_owned());
            let preference = Preference::new(Some(&secret));
            let mut keys = preference.attempts(Some(&secret));
            assert!(!keys.multiple());
            assert_eq!(keys.current(), Some("alpha"));
            assert!(!keys.advance(Reason::Credential, true));
        }
        let no_key = Preference::new(None);
        assert!(no_key.attempts(None).current().is_none());
    }

    #[test]
    fn window_is_bounded_distinct_and_can_wrap_on_a_new_request() {
        let secret = Secret::from_file("a\nb\nc\nd\ne\nf\ng\nh\ni\nj".to_owned());
        let pool = Preference::new(Some(&secret));
        for expected in [
            vec!["a", "b", "c", "d", "e", "f"],
            vec!["g", "h", "i", "j", "a", "b"],
        ] {
            let mut keys = pool.attempts(Some(&secret));
            let mut actual = vec![keys.current().unwrap_or_default()];
            while keys.advance(Reason::Credential, true) {
                actual.push(keys.current().unwrap_or_default());
            }
            assert_eq!(actual, expected);
        }
    }

    #[test]
    fn cancellation_and_stale_answers_do_not_clobber_a_successful_key() {
        let secret = Secret::from_file("a\nb\nc".to_owned());
        let pool = Preference::new(Some(&secret));
        let clone = pool.clone();
        let mut a = pool.attempts(Some(&secret));
        let mut b = clone.attempts(Some(&secret));
        assert!(a.advance(Reason::Credential, true));
        assert!(b.advance(Reason::Transient, true));
        assert!(b.advance(Reason::Credential, true));
        assert_eq!(pool.attempts(Some(&secret)).current(), Some("a"));
        b.success();
        a.success();
        assert_eq!(clone.attempts(Some(&secret)).current(), Some("c"));
        assert_eq!(
            Preference::new(Some(&secret))
                .attempts(Some(&secret))
                .current(),
            Some("a")
        );
    }

    #[test]
    fn global_rejections_are_not_per_key_failures() {
        assert!(classify(
            401,
            r#"{"error":{"type":"invalid_request_error","code":"invalid_api_key"}}"#
        )
        .is_some());
        assert!(classify(429, r#"{"error":{"code":"api_key_quota_exceeded"}}"#).is_some());
        assert!(classify(429, r#"{"error":{"scope":"api_key"}}"#).is_some());
        for (code, body) in [
            (403, "safety policy"),
            (401, "account suspended"),
            (429, ""),
            (429, r#"{"error":{"type":"insufficient_quota"}}"#),
            (
                429,
                r#"{"error":{"scope":"provider","code":"key_quota_exhausted"}}"#,
            ),
            (
                429,
                r#"{"error":{"scope":"key","message":"organization quota"}}"#,
            ),
            (503, "service unavailable"),
            (529, "overloaded_error"),
            (400, "invalid_api_key"),
            (502, "context_length_exceeded"),
        ] {
            assert!(classify(code, body).is_none());
        }
    }
}
