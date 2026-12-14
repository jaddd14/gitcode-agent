//! Flat terminal palette and deterministic capability fallbacks.

/// Flat sRGB color.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Rgb(pub u8, pub u8, pub u8);

/// Terminal output capability.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ColorMode {
    /// ANSI 24-bit color.
    TrueColor,
    /// Indexed xterm palette.
    Indexed256,
    /// Basic ANSI palette.
    Ansi16,
    /// Plain output for NO_COLOR or non-TTY destinations.
    None,
}

use serde::{Deserialize, Serialize};
use std::sync::atomic::{AtomicU8, Ordering};

/// Available terminal palettes. The legacy type name preserves the public config API.
#[derive(Debug, Clone, Copy, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "kebab-case")]
#[repr(u8)]
pub enum RosePreset {
    /// Classic rose accent.
    #[default]
    Rose,
    /// Darker rose accent.
    DarkRose,
    /// Muted rose accent.
    DustyRose,
    /// Wine-toned rose accent.
    WineRose,
    /// Neutral black canvas with gray chrome and bright text.
    Black,
}

impl RosePreset {
    /// Stable picker ordering.
    pub const ALL: [Self; 5] = [
        Self::Rose,
        Self::DarkRose,
        Self::DustyRose,
        Self::WineRose,
        Self::Black,
    ];

    /// User-facing palette name.
    pub fn label(self) -> &'static str {
        match self {
            Self::Rose => "Rose",
            Self::DarkRose => "Dark Rose",
            Self::DustyRose => "Dusty Rose",
            Self::WineRose => "Wine Rose",
            Self::Black => "Black",
        }
    }

    fn color(self) -> Rgb {
        match self {
            Self::Rose => Rgb(184, 74, 116),
            Self::DarkRose => Rgb(144, 57, 88),
            Self::DustyRose => Rgb(166, 99, 123),
            Self::WineRose => Rgb(143, 53, 83),
            Self::Black => Rgb(218, 218, 218),
        }
    }
}

/// Text-white intensity independent of accent selection.
#[derive(Debug, Clone, Copy, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "kebab-case")]
pub enum WhiteMode {
    /// Full-intensity white.
    #[default]
    Pure,
    /// Slightly softened white.
    Soft,
}

/// Serializable user palette preference.
#[derive(Debug, Clone, Copy, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(default, deny_unknown_fields)]
pub struct ThemeChoice {
    /// Selected palette.
    pub preset: RosePreset,
    /// Selected text-white intensity.
    pub white: WhiteMode,
}

const PRESET_MASK: u8 = 0b0111;
const PURE_WHITE: u8 = 0b1000;
static ACTIVE: AtomicU8 = AtomicU8::new(PURE_WHITE);

fn encode_choice(choice: ThemeChoice) -> u8 {
    choice.preset as u8
        | if choice.white == WhiteMode::Pure {
            PURE_WHITE
        } else {
            0
        }
}

fn decode_choice(value: u8) -> ThemeChoice {
    ThemeChoice {
        preset: RosePreset::ALL
            .get(usize::from(value & PRESET_MASK))
            .copied()
            .unwrap_or_default(),
        white: if value & PURE_WHITE == 0 {
            WhiteMode::Soft
        } else {
            WhiteMode::Pure
        },
    }
}

/// Read the process-local palette preference without accessing configuration.
pub fn active_choice() -> ThemeChoice {
    decode_choice(ACTIVE.load(Ordering::Relaxed))
}

/// Apply the process-local palette without writing user configuration.
pub fn set_active(choice: ThemeChoice) {
    ACTIVE.store(encode_choice(choice), Ordering::Relaxed);
}

/// Quiet interaction colors for ordinary tool runs, independent of the action accent.
///
/// Use the surface as a small in-row fill around content, not as room-wide chrome.
/// Warnings, permission requests and errors retain their own semantic styling.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ToolChrome {
    /// Opaque neutral fill for compact command chips.
    pub surface: Rgb,
    /// Primary command and tool-result text.
    pub text: Rgb,
    /// Secondary details, such as a tool count or timing.
    pub muted: Rgb,
    /// Structural mark or divider for ordinary tool activity.
    pub accent: Rgb,
}

/// Dedicated upper-transcript colors; never use these for the composer or its status row.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TranscriptChrome {
    /// Restrained foreground accent for upper markers or short headings.
    pub accent: Rgb,
    /// Main upper-transcript ink.
    pub text: Rgb,
    /// Secondary text for metadata and quiet evidence.
    pub muted: Rgb,
    /// Non-text structure, such as a branch or running marker.
    pub structure: Rgb,
    /// Neutral fill only where syntax needs a small, readable code treatment.
    pub surface: Rgb,
}

/// Single source of terminal visual identity.
#[derive(Debug, Clone)]
pub struct Theme {
    /// Main background.
    pub bg: Rgb,
    /// Raised panel background.
    pub panel: Rgb,
    /// Muted text used inside the compact status panel.
    pub panel_text: Rgb,
    /// Panel hover / subtle highlight background.
    pub panel_hover: Rgb,
    /// Selection row background.
    pub selection: Rgb,
    /// Structural border.
    pub border: Rgb,
    /// Strong action accent.
    pub rose_deep: Rgb,
    /// Primary action accent.
    pub rose: Rgb,
    /// Soft decoration accent.
    pub rose_soft: Rgb,
    /// Main text and metadata.
    pub text: Rgb,
    /// Success and output-counter color.
    pub ok: Rgb,
    /// Muted prompt placeholder text.
    pub placeholder: Rgb,
    /// Warning indicator.
    pub warn: Rgb,
    /// Error indicator.
    pub error: Rgb,
    /// Flat background tint for added diff lines.
    pub diff_add_bg: Rgb,
    /// Flat background tint for deleted diff lines.
    pub diff_del_bg: Rgb,
}

impl Default for Theme {
    fn default() -> Self {
        Self::from_choice(active_choice())
    }
}

impl Theme {
    /// Resolve a palette deterministically without changing the active preference.
    pub fn from_choice(choice: ThemeChoice) -> Self {
        let rose = choice.preset.color();
        let classic = Self {
            bg: Rgb(20, 17, 19),
            panel: Rgb(12, 10, 12),
            panel_text: Rgb(171, 169, 174),
            panel_hover: Rgb(42, 31, 36),
            selection: Rgb(57, 35, 44),
            border: Rgb(68, 66, 70),
            rose,
            rose_soft: shift_hsl(rose, -0.05, 0.12),
            rose_deep: shift_hsl(rose, 0.0, -0.18),
            text: match choice.white {
                WhiteMode::Soft => Rgb(237, 233, 235),
                WhiteMode::Pure => Rgb(255, 255, 255),
            },
            ok: Rgb(78, 187, 137),
            placeholder: Rgb(85, 84, 82),
            warn: Rgb(244, 201, 93),
            error: Rgb(255, 92, 122),
            diff_add_bg: Rgb(22, 43, 34),
            diff_del_bg: Rgb(54, 20, 36),
        };
        if choice.preset == RosePreset::Black {
            Self {
                bg: Rgb(0, 0, 0),
                panel: Rgb(13, 13, 13),
                panel_text: Rgb(182, 182, 182),
                panel_hover: Rgb(25, 25, 25),
                selection: Rgb(39, 39, 39),
                border: Rgb(87, 87, 87),
                rose_soft: Rgb(239, 239, 239),
                rose_deep: Rgb(156, 156, 156),
                text: if choice.white == WhiteMode::Soft {
                    Rgb(232, 232, 232)
                } else {
                    classic.text
                },
                placeholder: Rgb(144, 144, 144),
                ..classic
            }
        } else {
            classic
        }
    }

    /// Neutral tool tones that stay readable on a short chip over a translucent terminal.
    pub fn tool_chrome(&self) -> ToolChrome {
        let surface = if self.has_black_canvas() {
            Rgb(22, 22, 22)
        } else {
            Rgb(34, 34, 34)
        };
        ToolChrome {
            surface,
            text: Rgb(228, 228, 228),
            muted: Rgb(168, 168, 168),
            accent: Rgb(153, 153, 153),
        }
    }

    /// Scoped upper palette. The existing composer and semantic colors remain unchanged.
    ///
    /// Rose variants now use the same warm upper treatment without a config
    /// migration. Black stays monochrome. No host background changes are implied.
    pub fn transcript_chrome(&self) -> TranscriptChrome {
        if self.has_black_canvas() {
            TranscriptChrome {
                accent: Rgb(189, 189, 189),
                text: Rgb(228, 228, 228),
                muted: Rgb(168, 168, 168),
                structure: Rgb(128, 128, 128),
                surface: Rgb(22, 22, 22),
            }
        } else {
            TranscriptChrome {
                accent: Rgb(218, 159, 92),
                text: Rgb(233, 227, 217),
                muted: Rgb(180, 172, 160),
                structure: Rgb(145, 134, 119),
                surface: Rgb(33, 31, 29),
            }
        }
    }

    /// Whether this palette owns the black background of its rendered cells.
    pub fn has_black_canvas(&self) -> bool {
        self.bg == Rgb(0, 0, 0)
    }

    /// Keep a styled row on the black canvas without overriding inline highlight colors.
    ///
    /// The caller sets terminal line bounds and emits its usual reset after writing.
    /// Other palettes and no-color output continue to use the host terminal defaults.
    pub fn canvas_row(&self, styled: &str, mode: ColorMode) -> String {
        self.canvas_style(mode)
            .map_or_else(|| styled.to_owned(), |canvas| canvas.row(styled))
    }

    pub(crate) fn canvas_style(&self, mode: ColorMode) -> Option<CanvasStyle> {
        (self.has_black_canvas() && mode != ColorMode::None).then(|| CanvasStyle {
            background: background(self.bg, mode),
            foreground: foreground(self.text, mode),
        })
    }
}

/// ANSI defaults owned by one viewport paint, not by the host terminal.
#[derive(PartialEq, Eq)]
pub(crate) struct CanvasStyle {
    pub(crate) background: String,
    foreground: String,
}

impl CanvasStyle {
    pub(crate) fn row(&self, styled: &str) -> String {
        let mut row = format!("{}{}", self.background, self.foreground);
        let mut tail = styled;
        while let Some(index) = tail.find('\x1b') {
            row.push_str(&tail[..index]);
            tail = &tail[index..];
            let escape = ["\x1b[0m", "\x1b[m", "\x1b[39m", "\x1b[49m"]
                .into_iter()
                .find(|escape| tail.starts_with(escape));
            if let Some(escape) = escape {
                match escape {
                    "\x1b[39m" => row.push_str(&self.foreground),
                    "\x1b[49m" => row.push_str(&self.background),
                    _ => {
                        row.push_str(escape);
                        row.push_str(&self.background);
                        row.push_str(&self.foreground);
                    }
                }
                tail = &tail[escape.len()..];
            } else {
                row.push('\x1b');
                tail = &tail[1..];
            }
        }
        row.push_str(tail);
        row
    }
}

fn to_hsl(Rgb(r, g, b): Rgb) -> (f64, f64, f64) {
    let (r, g, b) = (
        f64::from(r) / 255.0,
        f64::from(g) / 255.0,
        f64::from(b) / 255.0,
    );
    let max = r.max(g).max(b);
    let min = r.min(g).min(b);
    let delta = max - min;
    let light = (max + min) / 2.0;
    if delta == 0.0 {
        return (0.0, 0.0, light);
    }
    let hue = if max == r {
        ((g - b) / delta).rem_euclid(6.0)
    } else if max == g {
        (b - r) / delta + 2.0
    } else {
        (r - g) / delta + 4.0
    } / 6.0;
    (hue, delta / (1.0 - (2.0 * light - 1.0).abs()), light)
}

fn shift_hsl(color: Rgb, saturation: f64, lightness: f64) -> Rgb {
    let (h, s, l) = to_hsl(color);
    let s = (s + saturation).clamp(0.0, 1.0);
    let l = (l + lightness).clamp(0.0, 1.0);
    let c = (1.0 - (2.0 * l - 1.0).abs()) * s;
    let x = c * (1.0 - ((h * 6.0).rem_euclid(2.0) - 1.0).abs());
    let (r, g, b) = match (h * 6.0).floor() as u8 {
        0 => (c, x, 0.0),
        1 => (x, c, 0.0),
        2 => (0.0, c, x),
        3 => (0.0, x, c),
        4 => (x, 0.0, c),
        _ => (c, 0.0, x),
    };
    let channel = |v: f64| ((v + l - c / 2.0) * 255.0).round() as u8;
    Rgb(channel(r), channel(g), channel(b))
}

const ANSI: [Rgb; 16] = [
    Rgb(0, 0, 0),
    Rgb(128, 0, 0),
    Rgb(0, 128, 0),
    Rgb(128, 128, 0),
    Rgb(0, 0, 128),
    Rgb(128, 0, 128),
    Rgb(0, 128, 128),
    Rgb(192, 192, 192),
    Rgb(128, 128, 128),
    Rgb(255, 0, 0),
    Rgb(0, 255, 0),
    Rgb(255, 255, 0),
    Rgb(0, 0, 255),
    Rgb(255, 0, 255),
    Rgb(0, 255, 255),
    Rgb(255, 255, 255),
];

fn indexed(index: u8) -> Rgb {
    match index {
        0..=15 => ANSI[index as usize],
        16..=231 => {
            let n = index - 16;
            let component = |x| if x == 0 { 0 } else { 55 + 40 * x };
            Rgb(component(n / 36), component(n / 6 % 6), component(n % 6))
        }
        _ => {
            let v = 8 + 10 * (index - 232);
            Rgb(v, v, v)
        }
    }
}

fn nearest(color: Rgb, count: u16) -> u8 {
    (0..count)
        .min_by_key(|i| {
            let p = indexed(*i as u8);
            let d = |a: u8, b: u8| (i32::from(a) - i32::from(b)).pow(2);
            d(color.0, p.0) + d(color.1, p.1) + d(color.2, p.2)
        })
        .unwrap_or(0) as u8
}

/// Format a foreground escape; plain mode emits nothing.
pub fn foreground(color: Rgb, mode: ColorMode) -> String {
    match mode {
        ColorMode::TrueColor => format!("\x1b[38;2;{};{};{}m", color.0, color.1, color.2),
        ColorMode::Indexed256 => format!("\x1b[38;5;{}m", nearest(color, 256)),
        ColorMode::Ansi16 => {
            let n = nearest(color, 16);
            format!("\x1b[{}m", if n < 8 { 30 + n } else { 90 + n - 8 })
        }
        ColorMode::None => String::new(),
    }
}

/// Format a background escape; plain mode emits nothing.
pub fn background(color: Rgb, mode: ColorMode) -> String {
    match mode {
        ColorMode::TrueColor => format!("\x1b[48;2;{};{};{}m", color.0, color.1, color.2),
        ColorMode::Indexed256 => format!("\x1b[48;5;{}m", nearest(color, 256)),
        ColorMode::Ansi16 => {
            let n = nearest(color, 16);
            format!("\x1b[{}m", if n < 8 { 40 + n } else { 100 + n - 8 })
        }
        ColorMode::None => String::new(),
    }
}

/// Restore the terminal's default foreground without changing other attributes.
pub fn default_foreground(mode: ColorMode) -> &'static str {
    if mode == ColorMode::None {
        ""
    } else {
        "\x1b[39m"
    }
}

/// Format a bold escape; plain mode emits nothing.
pub fn bold(mode: ColorMode) -> &'static str {
    if mode == ColorMode::None {
        ""
    } else {
        "\x1b[1m"
    }
}

/// Format an attribute reset escape; plain mode emits nothing.
pub fn reset(mode: ColorMode) -> &'static str {
    if mode == ColorMode::None {
        ""
    } else {
        "\x1b[0m"
    }
}

/// Choose output mode without querying the terminal or making network calls.
pub fn detect(tty: bool, no_color: bool, colorterm: Option<&str>, term: Option<&str>) -> ColorMode {
    if !tty || no_color || term == Some("dumb") {
        ColorMode::None
    } else if matches!(colorterm, Some("truecolor" | "24bit")) {
        ColorMode::TrueColor
    } else if term.is_some_and(|s| s.contains("256color")) {
        ColorMode::Indexed256
    } else {
        ColorMode::Ansi16
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn rose_variants_follow_hsl_offsets() {
        for preset in RosePreset::ALL
            .into_iter()
            .filter(|preset| *preset != RosePreset::Black)
        {
            let theme = Theme::from_choice(ThemeChoice {
                preset,
                white: WhiteMode::Soft,
            });
            let (h, s, l) = to_hsl(theme.rose);
            let (soft_h, soft_s, soft_l) = to_hsl(theme.rose_soft);
            let (deep_h, deep_s, deep_l) = to_hsl(theme.rose_deep);
            assert!((h - soft_h).abs() < 0.005);
            assert!((h - deep_h).abs() < 0.005);
            assert!((soft_s - (s - 0.05)).abs() < 0.01);
            assert!((soft_l - (l + 0.12)).abs() < 0.005);
            assert!((deep_s - s).abs() < 0.01);
            assert!((deep_l - (l - 0.18)).abs() < 0.005);
        }
        let pure = Theme::from_choice(ThemeChoice {
            white: WhiteMode::Pure,
            ..ThemeChoice::default()
        });
        assert_eq!(pure.text, Rgb(255, 255, 255));
    }

    #[test]
    fn rose_variants_use_hsl_offsets() {
        for preset in RosePreset::ALL
            .into_iter()
            .filter(|preset| *preset != RosePreset::Black)
        {
            let theme = Theme::from_choice(ThemeChoice {
                preset,
                white: WhiteMode::Soft,
            });
            let (h, s, l) = to_hsl(theme.rose);
            let (soft_h, soft_s, soft_l) = to_hsl(theme.rose_soft);
            let (deep_h, deep_s, deep_l) = to_hsl(theme.rose_deep);
            assert!((soft_h - h).abs() < 0.005);
            assert!((soft_s - (s - 0.05)).abs() < 0.01);
            assert!((soft_l - (l + 0.12)).abs() < 0.005);
            assert!((deep_h - h).abs() < 0.005);
            assert!((deep_s - s).abs() < 0.01);
            assert!((deep_l - (l - 0.18)).abs() < 0.005);
        }
        assert_eq!(
            Theme::from_choice(ThemeChoice::default()).rose,
            Rgb(184, 74, 116)
        );
        assert_eq!(
            Theme::from_choice(ThemeChoice {
                white: WhiteMode::Pure,
                ..ThemeChoice::default()
            })
            .text,
            Rgb(255, 255, 255)
        );
    }

    #[test]
    fn black_is_neutral_legible_and_configurable_without_changing_the_default(
    ) -> Result<(), Box<dyn std::error::Error>> {
        let config: ThemeChoice = toml::from_str("preset = \"black\"\nwhite = \"soft\"")?;
        assert_eq!(config.preset, RosePreset::Black);
        assert_eq!(decode_choice(encode_choice(config)), config);
        assert_eq!(decode_choice(PURE_WHITE), ThemeChoice::default());
        let serialized = toml::to_string(&config)?;
        assert_eq!(toml::from_str::<ThemeChoice>(&serialized)?, config);
        let black = Theme::from_choice(config);
        assert!(black.has_black_canvas());
        assert_eq!(black.bg, Rgb(0, 0, 0));
        for Rgb(r, g, b) in [
            black.panel,
            black.panel_text,
            black.panel_hover,
            black.selection,
            black.border,
            black.rose,
            black.rose_soft,
            black.rose_deep,
            black.text,
            black.placeholder,
        ] {
            assert_eq!(r, g);
            assert_eq!(g, b);
        }
        assert!(black.text.0 >= 230);
        assert!(black.panel_text.0 >= 170);
        assert!(black.placeholder.0 >= 140);
        let classic = Theme::from_choice(ThemeChoice::default());
        assert_eq!(classic.rose, Rgb(184, 74, 116));
        assert_eq!(classic.bg, Rgb(20, 17, 19));
        assert_eq!(black.warn, classic.warn);
        assert_eq!(black.error, classic.error);
        Ok(())
    }

    #[test]
    fn tool_chrome_is_neutral_readable_and_does_not_replace_semantic_colors() {
        fn luminance(Rgb(r, g, b): Rgb) -> f64 {
            let channel = |v| {
                let v = f64::from(v) / 255.0;
                if v <= 0.04045 {
                    v / 12.92
                } else {
                    ((v + 0.055) / 1.055).powf(2.4)
                }
            };
            0.2126 * channel(r) + 0.7152 * channel(g) + 0.0722 * channel(b)
        }

        for preset in RosePreset::ALL {
            let theme = Theme::from_choice(ThemeChoice {
                preset,
                ..ThemeChoice::default()
            });
            let tool = theme.tool_chrome();
            assert!(luminance(tool.surface) > luminance(theme.bg));
            for color in [tool.surface, tool.text, tool.muted, tool.accent] {
                assert_eq!(color.0, color.1);
                assert_eq!(color.1, color.2);
            }
            for ink in [tool.text, tool.muted, tool.accent] {
                assert!((luminance(ink) + 0.05) / (luminance(tool.surface) + 0.05) >= 4.5);
            }
            assert_ne!(tool.accent, theme.warn);
            assert_ne!(tool.accent, theme.error);
        }
    }

    #[test]
    fn tool_chrome_has_legible_basic_color_and_no_color_fallback() {
        let tool = Theme::from_choice(ThemeChoice::default()).tool_chrome();
        assert_eq!(
            background(tool.surface, ColorMode::TrueColor),
            "\x1b[48;2;34;34;34m"
        );
        assert_eq!(background(tool.surface, ColorMode::Ansi16), "\x1b[40m");
        assert_eq!(foreground(tool.text, ColorMode::Ansi16), "\x1b[97m");
        assert_eq!(foreground(tool.muted, ColorMode::Ansi16), "\x1b[37m");
        assert_eq!(background(tool.surface, ColorMode::None), "");
        assert_eq!(foreground(tool.text, ColorMode::None), "");
    }

    #[test]
    fn amber_upper_roles_keep_saved_presets_and_composer_colors_intact() {
        let saved = [
            (RosePreset::Rose, Rgb(184, 74, 116)),
            (RosePreset::DarkRose, Rgb(144, 57, 88)),
            (RosePreset::DustyRose, Rgb(166, 99, 123)),
            (RosePreset::WineRose, Rgb(143, 53, 83)),
        ];
        for (preset, legacy) in saved {
            let theme = Theme::from_choice(ThemeChoice {
                preset,
                ..ThemeChoice::default()
            });
            let upper = theme.transcript_chrome();
            assert_eq!(upper.accent, Rgb(218, 159, 92));
            assert_eq!(upper.surface, Rgb(33, 31, 29));
            assert_eq!(theme.rose, legacy);
            assert_eq!(theme.border, Rgb(68, 66, 70));
            assert_eq!(theme.placeholder, Rgb(85, 84, 82));
            assert_eq!(theme.error, Rgb(255, 92, 122));
            assert_eq!(theme.warn, Rgb(244, 201, 93));
            assert!(!theme.has_black_canvas());
        }
        let black = Theme::from_choice(ThemeChoice {
            preset: RosePreset::Black,
            ..ThemeChoice::default()
        });
        let upper = black.transcript_chrome();
        for Rgb(r, g, b) in [
            upper.accent,
            upper.text,
            upper.muted,
            upper.structure,
            upper.surface,
        ] {
            assert_eq!(r, g);
            assert_eq!(g, b);
        }
        assert!(black.has_black_canvas());
    }

    #[test]
    fn upper_ink_keeps_primary_and_secondary_text_legible_on_dark_translucency() {
        fn luminance(Rgb(r, g, b): Rgb) -> f64 {
            let linear = |v| {
                let v = f64::from(v) / 255.0;
                if v <= 0.04045 {
                    v / 12.92
                } else {
                    ((v + 0.055) / 1.055).powf(2.4)
                }
            };
            0.2126 * linear(r) + 0.7152 * linear(g) + 0.0722 * linear(b)
        }

        let theme = Theme::from_choice(ThemeChoice::default());
        let chrome = theme.transcript_chrome();
        let backdrop = luminance(Rgb(52, 48, 61)) + 0.05;
        for ink in [chrome.accent, chrome.text, chrome.muted] {
            assert!((luminance(ink) + 0.05) / backdrop >= 4.5);
        }
        assert!((luminance(chrome.structure) + 0.05) / backdrop >= 3.0);
    }

    #[test]
    fn canvas_defaults_restore_after_inline_styles_without_affecting_other_themes() {
        let row = "a\x1b[48;2;13;13;13mhighlight\x1b[0m plain\x1b[39m tone\x1b[49m";
        let black = Theme::from_choice(ThemeChoice {
            preset: RosePreset::Black,
            ..ThemeChoice::default()
        });
        let result = black.canvas_row(row, ColorMode::TrueColor);
        let ink = "\x1b[48;2;0;0;0m\x1b[38;2;255;255;255m";
        assert!(result.starts_with(ink));
        assert!(result.contains("\x1b[48;2;13;13;13mhighlight"));
        assert!(result.contains(&format!("\x1b[0m{ink} plain")));
        assert!(result.ends_with("\x1b[38;2;255;255;255m tone\x1b[48;2;0;0;0m"));
        assert_eq!(black.canvas_row(row, ColorMode::None), row);
        assert_eq!(
            Theme::from_choice(ThemeChoice::default()).canvas_row(row, ColorMode::TrueColor),
            row
        );
    }

    #[test]
    fn flat_fallbacks_and_plain_output() {
        let theme = Theme::from_choice(ThemeChoice::default());
        assert_eq!(
            foreground(theme.rose, ColorMode::TrueColor),
            "\x1b[38;2;184;74;116m"
        );
        assert_eq!(foreground(theme.rose, ColorMode::None), "");
        assert_eq!(
            background(theme.panel_hover, ColorMode::TrueColor),
            "\x1b[48;2;42;31;36m"
        );
        assert_eq!(background(theme.selection, ColorMode::None), "");
        assert_eq!(bold(ColorMode::TrueColor), "\x1b[1m");
        assert_eq!(bold(ColorMode::None), "");
        assert_eq!(reset(ColorMode::TrueColor), "\x1b[0m");
        assert_eq!(reset(ColorMode::None), "");
        assert_eq!(theme.diff_add_bg, Rgb(22, 43, 34));
        assert_eq!(theme.diff_del_bg, Rgb(54, 20, 36));
        assert_eq!(
            detect(false, false, Some("truecolor"), None),
            ColorMode::None
        );
        assert_eq!(detect(true, true, Some("truecolor"), None), ColorMode::None);
        assert_eq!(nearest(Rgb(255, 0, 0), 16), 9);
        assert_eq!(indexed(255), Rgb(238, 238, 238));
    }
}
