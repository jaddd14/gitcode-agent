//! Compact startup header with an original Ray character.

use crate::{
    theme::{foreground, ColorMode, Rgb, Theme},
    tui::{statusbar::Status, widgets},
};
use unicode_width::UnicodeWidthStr;

/// One blank row between the status panel and input composer.
pub const HEADER_GAP: usize = 1;
/// The startup composition may use the full terminal width.
pub const INFO_PANEL_WIDTH: usize = usize::MAX;
/// Logo width in terminal cells for the inline graphics fallback.
pub const LOGO_COLUMNS: usize = 10;
/// Logo height in terminal cells for the inline graphics fallback.
pub const LOGO_ROWS: usize = 5;
/// Number of rows in the wide startup composition.
pub const INFO_PANEL_ROWS: usize = 3;
/// Logo's zero-based column inside the information panel.
pub const LOGO_COLUMN: usize = 3;
/// Logo width in source pixels.
pub const LOGO_PIXEL_WIDTH: usize = 90;
/// Logo height in source pixels.
pub const LOGO_PIXEL_HEIGHT: usize = 77;
/// Cropped, transparent logo supplied with the reference design.
pub const LOGO_PNG: &[u8] = include_bytes!("gitcode-logo.png");
// A ray seen head-on, in a single muted salmon ink. Only the two tips
// incline at idle; the face, spine and tail keep their shape and bounds.
const BODY: &str = "▝▜█▜█▛█▛▘";
const TAIL: &str = "  ▝▜█▛▘  ";
const POSES: [[&str; 3]; 5] = [
    ["▄▖▗▟█▙▖▄█", BODY, TAIL],
    ["▟▖▗▟█▙▖▄█", BODY, TAIL],
    ["█▄▗▟█▙▖▄█", BODY, TAIL],
    ["█▄▗▟█▙▖▗▙", BODY, TAIL],
    ["█▄▗▟█▙▖▗▄", BODY, TAIL],
];
const ASCII: [&str; 3] = [r"\__---__/", " --o-o-- ", r"   \_/   "];
const MARK_INK: Rgb = Rgb(207, 140, 114);
pub(super) const MARK_COLUMNS: usize = 9;
const ART_WIDTH: usize = MARK_COLUMNS + 2;
const WIDE_MIN: usize = 42;
const COMPOSER_ROOM: usize = 6;
pub(super) const MARK_END: &str = "\x1b[39m  ";

/// Header metadata supplied by orchestration without synchronous git or network calls.
#[derive(Debug, Clone)]
pub struct Header<'a> {
    /// Application version.
    pub version: &'a str,
    /// Selected model.
    pub model: &'a str,
    /// Selected provider display name.
    pub provider: &'a str,
    /// Current working directory.
    pub cwd: &'a str,
    /// Cached branch name.
    pub branch: &'a str,
}
impl Header<'_> {
    /// Render a static initial composition, suitable for snapshots and noninteractive output.
    pub fn lines(&self, width: usize, theme: &Theme, mode: ColorMode) -> Vec<String> {
        self.styled_lines_for_size(width, &Status::default(), usize::MAX, theme, mode)
    }

    /// Render the startup composition without terminal styling.
    pub fn live_lines(&self, width: usize, status: &Status) -> Vec<String> {
        self.live_lines_for_size(width, status, usize::MAX)
    }

    /// Fit the mark and runtime metadata without crowding the input area.
    pub fn live_lines_for_size(&self, width: usize, status: &Status, height: usize) -> Vec<String> {
        self.styled_lines_for_size(width, status, height, &Theme::default(), ColorMode::None)
    }

    /// Apply the active theme to the metadata, keeping the original mark ink across themes.
    pub fn styled_lines_for_size(
        &self,
        width: usize,
        status: &Status,
        height: usize,
        theme: &Theme,
        mode: ColorMode,
    ) -> Vec<String> {
        self.startup_lines((width, height), status, theme, mode, 2)
    }

    pub(super) fn shows_mark(width: usize, height: usize) -> bool {
        width >= WIDE_MIN && height >= COMPOSER_ROOM + INFO_PANEL_ROWS
    }

    pub(super) fn startup_lines(
        &self,
        (width, height): (usize, usize),
        status: &Status,
        theme: &Theme,
        mode: ColorMode,
        pose: usize,
    ) -> Vec<String> {
        let ascii = widgets::Glyphs::detect().ascii;
        let pose = if mode == ColorMode::TrueColor {
            pose
        } else {
            2
        };
        let budget = height.saturating_sub(COMPOSER_ROOM);
        if width < 4 || budget == 0 {
            return Vec::new();
        }

        let wide = Self::shows_mark(width, height);
        let mark_width = if wide { ART_WIDTH } else { 0 };
        let width_available = width - mark_width - 2;
        let version = format!("GitCode {}", self.version);
        let provider = value_or(&status.provider, self.provider);
        let model = value_or(&status.model, self.model);
        let branch = value_or(&status.branch, self.branch);
        let project_path = self.cwd.trim_end_matches(['/', '\\']);
        let project = match project_path.rsplit(['/', '\\']).next() {
            Some(part) if !part.is_empty() => part,
            _ => self.cwd,
        };
        let branch = if status.dirty && !branch.is_empty() {
            format!("{branch}*")
        } else {
            branch.to_owned()
        };

        let title = if version.width() + 7 <= width_available {
            format!("{version}  /help")
        } else {
            version
        };
        let copy = [
            title,
            pair(model, provider, width_available, ascii),
            pair(project, &branch, width_available, ascii),
        ];
        let chrome = theme.transcript_chrome();
        let mut rows = Vec::new();
        for (index, line) in copy.iter().enumerate().take(budget) {
            if !wide && line.is_empty() {
                continue;
            }
            let copy = widgets::fit(
                &widgets::ellipsis(line, width_available, ascii),
                width_available,
            );
            let mark = if wide {
                let art = if ascii {
                    ASCII[index]
                } else {
                    POSES[pose][index]
                };
                let end = if mode == ColorMode::None {
                    "  "
                } else {
                    MARK_END
                };
                format!("{}{art}{end}", foreground(MARK_INK, mode))
            } else {
                String::new()
            };
            let ink = foreground(chrome.text, mode);
            let muted = foreground(chrome.muted, mode);
            let accent = foreground(chrome.accent, mode);
            let reset = crate::theme::reset(mode);
            let copy = if index == 0 {
                header_title(&copy, &ink, &accent, &muted, mode)
            } else {
                format!("{muted}{copy}")
            };
            rows.push(format!(" {mark}{copy}{reset} "));
        }
        let gap = HEADER_GAP.min(budget.saturating_sub(rows.len()));
        rows.extend(std::iter::repeat_n(String::new(), gap));
        rows
    }
}

fn header_title(copy: &str, ink: &str, accent: &str, muted: &str, mode: ColorMode) -> String {
    let bold = crate::theme::bold(mode);
    let Some(rest) = copy.strip_prefix("GitCode ") else {
        return format!("{ink}{bold}{copy}");
    };
    let end = rest.find(' ').unwrap_or(rest.len());
    let (version, tail) = rest.split_at(end);
    let reset = crate::theme::reset(mode);
    format!("{ink}{bold}GitCode {reset}{accent}{version}{muted}{tail}")
}

fn value_or<'a>(live: &'a str, fallback: &'a str) -> &'a str {
    if live.trim().is_empty() {
        fallback
    } else {
        live
    }
}

fn pair(first: &str, second: &str, width: usize, ascii: bool) -> String {
    let first = widgets::ellipsis(first, width, ascii);
    let second = widgets::ellipsis(second, width, ascii);
    if first.is_empty() {
        return second;
    }
    if second.is_empty() || width < 19 {
        return first;
    }
    let joiner = if ascii { " | " } else { " · " };
    let first = widgets::ellipsis(
        &first,
        width - joiner.width() - second.width().min(12),
        ascii,
    );
    let remaining = width - first.width() - joiner.width();
    format!(
        "{first}{joiner}{}",
        widgets::ellipsis(&second, remaining, ascii)
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn all_poses_keep_header_copy_and_geometry() {
        let heading = Header {
            version: env!("CARGO_PKG_VERSION"),
            model: "fixture",
            provider: "local",
            cwd: "/tmp/demo",
            branch: "main",
        };
        for mode in [
            ColorMode::None,
            ColorMode::TrueColor,
            ColorMode::Ansi16,
            ColorMode::Indexed256,
        ] {
            for size in [(80, 24), (35, 12), (80, 8)] {
                let frame = |pose| {
                    heading.startup_lines(size, &Status::default(), &Theme::default(), mode, pose)
                };
                let still = frame(2);
                for pose in [0, 1, 3, 4] {
                    let moving = frame(pose);
                    assert_eq!(moving.len(), still.len());
                    for (left, right) in moving.iter().zip(&still) {
                        let left = widgets::unstyled(left);
                        let right = widgets::unstyled(right);
                        assert_eq!(left.width(), right.width());
                        assert!(!left.contains("[48;"));
                        if mode == ColorMode::TrueColor
                            && Header::shows_mark(size.0, size.1)
                            && !widgets::Glyphs::detect().ascii
                        {
                            assert_eq!(
                                left.chars().skip(ART_WIDTH + 1).collect::<String>(),
                                right.chars().skip(ART_WIDTH + 1).collect::<String>()
                            );
                        } else {
                            assert_eq!(left, right);
                        }
                    }
                }
            }
        }
        assert!(POSES
            .iter()
            .flatten()
            .chain(ASCII.iter())
            .all(|row| row.width() == MARK_COLUMNS));
    }
}
