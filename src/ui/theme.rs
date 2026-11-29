//! The look and arrangement of the panel, read from a theme file.
//!
//! A theme is plain TOML and works like a stylesheet: every key is optional,
//! and anything a theme leaves out keeps its default. Colours, fonts, sizes and
//! thresholds are single values; `[[section]]` blocks decide which sections
//! appear, in which order, and which rows each one shows. See docs/THEMES.md.
//!
//! Every length is in logical pixels and gets multiplied by the monitor scale
//! at paint time, so the panel stays the same physical size on a 4K display as
//! on a 1080p one.
//!
//! Nothing here touches Windows, so the parsing is testable anywhere.

use std::path::PathBuf;

use serde::{Deserialize, Deserializer};

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Color(pub f32, pub f32, pub f32, pub f32);

impl Color {
    /// Hex is written the way it appears in a design tool: 0xRRGGBB.
    pub const fn hex(rgb: u32, a: f32) -> Self {
        Color(((rgb >> 16) & 0xFF) as f32 / 255.0, ((rgb >> 8) & 0xFF) as f32 / 255.0, (rgb & 0xFF) as f32 / 255.0, a)
    }

    /// 0xRRGGBBAA, the same byte order as `#RRGGBBAA` in a theme file.
    pub const fn rgba(v: u32) -> Self {
        Color::hex(v >> 8, (v & 0xFF) as f32 / 255.0)
    }

    pub fn alpha(self, a: f32) -> Self {
        Color(self.0, self.1, self.2, a)
    }

    pub fn mix(self, other: Color, t: f32) -> Self {
        // Exact at the ends, so a reading past the last threshold is exactly
        // the theme's colour rather than a rounding error away from it.
        if t >= 1.0 {
            return other;
        }
        let t = t.max(0.0);
        Color(
            self.0 + (other.0 - self.0) * t,
            self.1 + (other.1 - self.1) * t,
            self.2 + (other.2 - self.2) * t,
            self.3 + (other.3 - self.3) * t,
        )
    }

    /// `#RGB`, `#RGBA`, `#RRGGBB`, `#RRGGBBAA` (CSS order, alpha last), or
    /// `transparent`.
    pub fn parse(s: &str) -> Option<Self> {
        let s = s.trim();
        if s.eq_ignore_ascii_case("transparent") {
            return Some(Color(0.0, 0.0, 0.0, 0.0));
        }
        let h = s.strip_prefix('#')?;
        if !h.chars().all(|c| c.is_ascii_hexdigit()) {
            return None;
        }
        let digit = |i: usize| u8::from_str_radix(&h[i..i + 1], 16).ok().map(|v| v * 17);
        let pair = |i: usize| u8::from_str_radix(&h[i..i + 2], 16).ok();
        let (r, g, b, a) = match h.len() {
            3 => (digit(0)?, digit(1)?, digit(2)?, 255),
            4 => (digit(0)?, digit(1)?, digit(2)?, digit(3)?),
            6 => (pair(0)?, pair(2)?, pair(4)?, 255),
            8 => (pair(0)?, pair(2)?, pair(4)?, pair(6)?),
            _ => return None,
        };
        Some(Color(r as f32 / 255.0, g as f32 / 255.0, b as f32 / 255.0, a as f32 / 255.0))
    }
}

impl<'de> Deserialize<'de> for Color {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        let s = String::deserialize(d)?;
        Color::parse(&s)
            .ok_or_else(|| serde::de::Error::custom(format!("`{s}` is not a colour; use #RRGGBB or #RRGGBBAA")))
    }
}

#[derive(Clone, Debug, PartialEq, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Theme {
    pub font: Font,
    pub colors: Colors,
    pub metrics: Metrics,
    pub thresholds: Thresholds,
    pub layout: Layout,
    /// The sections, top to bottom. Listing any replaces the whole default list.
    #[serde(rename = "section")]
    pub sections: Vec<Section>,
}

#[derive(Clone, Debug, PartialEq, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Font {
    pub family: String,
    /// Sizes in logical pixels.
    pub title: f32,
    pub hero: f32,
    pub body: f32,
    pub small: f32,
    /// Weights from 100 (thin) to 900 (black); 400 is regular, 600 semibold.
    pub title_weight: u32,
    pub hero_weight: u32,
    pub body_weight: u32,
}

#[derive(Clone, Debug, PartialEq, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Colors {
    pub background: Color,
    pub border: Color,
    pub divider: Color,
    /// Values in detail rows.
    pub text: Color,
    /// Section titles.
    pub heading: Color,
    /// Row labels, captions and "no reading" dashes.
    pub label: Color,
    /// The empty part of every bar.
    pub track: Color,
    /// The load and temperature scale: calm, warning, hot.
    pub good: Color,
    pub warn: Color,
    pub hot: Color,
}

#[derive(Clone, Debug, PartialEq, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Metrics {
    pub padding: f32,
    pub corner_radius: f32,
    /// 0 draws no outline.
    pub border_width: f32,
    pub section_gap: f32,
    pub header_height: f32,
    /// The big percentage-and-temperature row that heads each section.
    pub hero_height: f32,
    /// Detail rows ("clock", "vram", ...).
    pub row_height: f32,
    pub bar_height: f32,
    pub thin_bar_height: f32,
    pub core_bar_height: f32,
    pub column_gap: f32,
    /// Width of the coloured tab before each section title; 0 hides it.
    pub accent_width: f32,
}

/// Three points on each scale: below the first a reading is `good`, it blends
/// to `warn` by the second and to `hot` by the third.
#[derive(Clone, Debug, PartialEq, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Thresholds {
    /// Load percentages.
    pub load: [f32; 3],
    /// CPU and GPU temperatures, which are comfortable to about 70 C.
    pub temp: [f32; 3],
    /// Drive temperatures; controllers throttle earlier than CPU or GPU dies.
    pub drive_temp: [f32; 3],
}

#[derive(Clone, Debug, PartialEq, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Layout {
    /// Sections are dealt into this many columns, left to right.
    pub columns: u32,
    /// Panel width in logical pixels. Unset uses `width` from config.toml.
    pub width: Option<u32>,
    /// Hairlines between sections and between columns.
    pub dividers: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Kind {
    Cpu,
    Gpu,
    Memory,
    #[serde(alias = "storage")]
    Disk,
    Network,
}

/// A row of a section. Each kind supports the rows listed in `Kind::items`;
/// others are ignored, and a row with nothing to show takes no space.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Item {
    /// CPU or GPU model.
    Name,
    /// Big load percentage, with a temperature on the right where there is one.
    Headline,
    /// Load bar.
    Bar,
    /// CPU: one bar per thread, split into P- and E-cores on hybrid parts.
    Cores,
    Clock,
    /// CPU: explains a missing temperature.
    TempHint,
    /// CPU: mainboard temperature from the sensor bridge.
    Board,
    Vram,
    VramBar,
    Power,
    Fan,
    /// Memory: used / total.
    Used,
    /// Storage: one row per drive with its temperature.
    Drives,
    Down,
    Up,
    /// Extra space.
    Gap,
}

impl Kind {
    pub fn items(self) -> &'static [Item] {
        use Item::*;
        match self {
            Kind::Cpu => &[Name, Headline, Bar, Cores, Clock, TempHint, Board, Gap],
            Kind::Gpu => &[Name, Headline, Bar, Vram, VramBar, Clock, Power, Fan, Gap],
            Kind::Memory => &[Headline, Bar, Used, Gap],
            Kind::Disk => &[Headline, Bar, Drives, Gap],
            Kind::Network => &[Down, Up, Gap],
        }
    }

    fn default_items(self) -> &'static [Item] {
        use Item::*;
        match self {
            Kind::Cpu => &[Headline, Bar, Cores, Clock, TempHint, Board],
            Kind::Gpu => &[Headline, Bar, Vram, VramBar, Clock, Power, Fan],
            Kind::Memory => &[Headline, Bar],
            Kind::Disk => &[Headline, Bar, Drives],
            Kind::Network => &[Down, Up],
        }
    }

    fn default_title(self) -> &'static str {
        match self {
            Kind::Cpu => "CPU",
            Kind::Gpu => "GPU",
            Kind::Memory => "MEMORY",
            Kind::Disk => "STORAGE",
            Kind::Network => "NETWORK",
        }
    }

    fn default_accent(self) -> Color {
        match self {
            Kind::Cpu => Color::hex(0x60A5FA, 1.0),
            Kind::Gpu => Color::hex(0xA78BFA, 1.0),
            Kind::Memory => Color::hex(0x38BDF8, 1.0),
            Kind::Disk => Color::hex(0xFBBF24, 1.0),
            Kind::Network => Color::hex(0x4ADE80, 1.0),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Section {
    pub kind: Kind,
    pub title: Option<String>,
    pub accent: Option<Color>,
    /// A second colour: the upload row of the network section.
    pub accent2: Option<Color>,
    pub show: Option<Vec<Item>>,
    /// 1-based column, for multi-column layouts. Unset deals sections out in turn.
    pub column: Option<u32>,
}

impl Section {
    pub fn of(kind: Kind) -> Self {
        Section { kind, title: None, accent: None, accent2: None, show: None, column: None }
    }

    pub fn title(&self) -> &str {
        self.title.as_deref().unwrap_or(self.kind.default_title())
    }

    pub fn accent(&self) -> Color {
        self.accent.unwrap_or(self.kind.default_accent())
    }

    pub fn accent2(&self) -> Color {
        self.accent2.unwrap_or(match self.kind {
            Kind::Network => Color::hex(0x60A5FA, 1.0),
            _ => self.accent(),
        })
    }

    pub fn items(&self) -> &[Item] {
        self.show.as_deref().unwrap_or(self.kind.default_items())
    }
}

impl Default for Font {
    fn default() -> Self {
        Self {
            family: "Segoe UI".into(),
            title: 12.0,
            hero: 26.0,
            body: 12.5,
            small: 11.0,
            title_weight: 600,
            hero_weight: 400,
            body_weight: 400,
        }
    }
}

impl Default for Colors {
    fn default() -> Self {
        Self {
            // Fully opaque on purpose: the window's own `opacity` setting is
            // the place translucency is meant to come from, so the two do not
            // multiply together by accident.
            background: Color::hex(0x10131A, 1.0),
            border: Color::rgba(0xFFFFFF1A),
            divider: Color::rgba(0xFFFFFF0F),
            text: Color::hex(0xE9ECF4, 1.0),
            heading: Color::hex(0x8A92A6, 1.0),
            label: Color::hex(0x6B7488, 1.0),
            track: Color::rgba(0xFFFFFF14),
            good: Color::hex(0x4ADE80, 1.0),
            warn: Color::hex(0xFBBF24, 1.0),
            hot: Color::hex(0xF87171, 1.0),
        }
    }
}

impl Default for Metrics {
    fn default() -> Self {
        Self {
            padding: 12.0,
            corner_radius: 10.0,
            border_width: 1.0,
            section_gap: 8.0,
            header_height: 17.0,
            hero_height: 33.0,
            row_height: 18.0,
            bar_height: 8.0,
            thin_bar_height: 4.0,
            core_bar_height: 20.0,
            column_gap: 16.0,
            accent_width: 3.0,
        }
    }
}

impl Default for Thresholds {
    fn default() -> Self {
        Self { load: [55.0, 80.0, 100.0], temp: [60.0, 80.0, 95.0], drive_temp: [50.0, 65.0, 80.0] }
    }
}

impl Default for Layout {
    fn default() -> Self {
        Self { columns: 1, width: None, dividers: true }
    }
}

impl Default for Theme {
    fn default() -> Self {
        Self {
            font: Font::default(),
            colors: Colors::default(),
            metrics: Metrics::default(),
            thresholds: Thresholds::default(),
            layout: Layout::default(),
            sections: [Kind::Cpu, Kind::Gpu, Kind::Memory, Kind::Disk, Kind::Network].map(Section::of).to_vec(),
        }
    }
}

/// Built-in themes, usable by name from config.toml. The files under themes/
/// are the source; `default` is also what a new theme.toml starts as.
pub const BUILTIN: &[(&str, &str)] = &[
    ("default", include_str!("../../themes/default.toml")),
    ("light", include_str!("../../themes/light.toml")),
    ("compact", include_str!("../../themes/compact.toml")),
    ("strip", include_str!("../../themes/strip.toml")),
];

impl Theme {
    pub fn parse(text: &str) -> Result<Self, String> {
        let t: Theme = toml::from_str(text).map_err(|e| e.to_string())?;
        t.validate()?;
        Ok(t)
    }

    fn validate(&self) -> Result<(), String> {
        let f = &self.font;
        for (name, v) in [("title", f.title), ("hero", f.hero), ("body", f.body), ("small", f.small)] {
            if !(4.0..=200.0).contains(&v) {
                return Err(format!("font.{name} = {v} is out of range (4 to 200)"));
            }
        }
        for (name, v) in
            [("title_weight", f.title_weight), ("hero_weight", f.hero_weight), ("body_weight", f.body_weight)]
        {
            if !(100..=950).contains(&v) {
                return Err(format!("font.{name} = {v} is out of range (100 to 950)"));
            }
        }
        if !(1..=8).contains(&self.layout.columns) {
            return Err(format!("layout.columns = {} is out of range (1 to 8)", self.layout.columns));
        }
        if self.layout.width.is_some_and(|w| !(80..=4000).contains(&w)) {
            return Err("layout.width is out of range (80 to 4000)".into());
        }
        for (name, t) in
            [("load", self.thresholds.load), ("temp", self.thresholds.temp), ("drive_temp", self.thresholds.drive_temp)]
        {
            if !(t[0] <= t[1] && t[1] <= t[2]) {
                return Err(format!("thresholds.{name} must go up: {t:?}"));
            }
        }
        let m = &self.metrics;
        for v in [
            m.padding,
            m.corner_radius,
            m.border_width,
            m.section_gap,
            m.header_height,
            m.hero_height,
            m.row_height,
            m.bar_height,
            m.thin_bar_height,
            m.core_bar_height,
            m.column_gap,
            m.accent_width,
        ] {
            if !(0.0..=400.0).contains(&v) {
                return Err(format!("metrics value {v} is out of range (0 to 400)"));
            }
        }
        Ok(())
    }

    /// The file a theme name refers to, or None for a built-in.
    pub fn file_for(name: &str) -> Option<PathBuf> {
        if BUILTIN.iter().any(|(n, _)| n.eq_ignore_ascii_case(name)) {
            return None;
        }
        let p = PathBuf::from(name);
        Some(if p.is_absolute() { p } else { crate::config::config_dir().join(p) })
    }

    /// Loads a theme by name. A missing `theme.toml` is created from the
    /// default theme so there is always a file to edit; a broken file falls
    /// back to the default theme and says why.
    pub fn load(name: &str) -> (Self, Option<String>) {
        let name = if name.trim().is_empty() { "theme.toml" } else { name.trim() };
        let Some(path) = Self::file_for(name) else {
            let text = BUILTIN.iter().find(|(n, _)| n.eq_ignore_ascii_case(name)).map(|(_, t)| *t).unwrap_or("");
            return match Self::parse(text) {
                Ok(t) => (t, None),
                Err(e) => (Theme::default(), Some(format!("built-in theme {name} is invalid ({e})"))),
            };
        };
        if !path.exists() {
            if path.file_name().is_some_and(|f| f == "theme.toml") {
                let _ = std::fs::create_dir_all(crate::config::config_dir());
                let _ = std::fs::write(&path, BUILTIN[0].1);
                return (Theme::default(), None);
            }
            return (
                Theme::default(),
                Some(format!("theme file {} not found; using the default theme", path.display())),
            );
        }
        match Self::try_load_file(&path) {
            Ok(t) => (t, None),
            Err(e) => (Theme::default(), Some(format!("{e}; using the default theme"))),
        }
    }

    pub fn try_load_file(path: &std::path::Path) -> Result<Self, String> {
        let text = std::fs::read_to_string(path).map_err(|e| format!("could not read {} ({e})", path.display()))?;
        Self::parse(&text).map_err(|e| format!("{} is invalid ({e})", path.display()))
    }

    fn scale(&self, v: f32, t: [f32; 3]) -> Color {
        let c = &self.colors;
        if v < t[0] {
            c.good
        } else if v < t[1] {
            c.good.mix(c.warn, (v - t[0]) / (t[1] - t[0]).max(0.001))
        } else {
            c.warn.mix(c.hot, ((v - t[1]) / (t[2] - t[1]).max(0.001)).min(1.0))
        }
    }

    /// Load colouring: calm until it matters, then unmistakable.
    pub fn load_color(&self, percent: f32) -> Color {
        self.scale(percent, self.thresholds.load)
    }

    pub fn temp_color(&self, c: f32) -> Color {
        self.scale(c, self.thresholds.temp)
    }

    pub fn drive_temp_color(&self, c: f32) -> Color {
        self.scale(c, self.thresholds.drive_temp)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// What a section actually draws with, whether a value was written out
    /// or left to its default.
    type Resolved = (Kind, String, Color, Color, Vec<Item>, Option<u32>);

    fn resolved(t: &Theme) -> Vec<Resolved> {
        t.sections
            .iter()
            .map(|s| (s.kind, s.title().to_string(), s.accent(), s.accent2(), s.items().to_vec(), s.column))
            .collect()
    }

    #[test]
    fn the_default_file_is_the_default_theme() {
        // theme.toml starts as this file, so it must not drift from the code.
        let file = Theme::parse(BUILTIN[0].1).unwrap();
        let code = Theme::default();
        assert_eq!(resolved(&file), resolved(&code));
        assert_eq!(Theme { sections: vec![], ..file }, Theme { sections: vec![], ..code });
    }

    #[test]
    fn every_builtin_parses() {
        for (name, text) in BUILTIN {
            Theme::parse(text).unwrap_or_else(|e| panic!("{name}: {e}"));
        }
    }

    #[test]
    fn an_empty_theme_is_the_default() {
        assert_eq!(Theme::parse("").unwrap(), Theme::default());
    }

    #[test]
    fn a_partial_theme_keeps_everything_else() {
        let t = Theme::parse("[colors]\nbackground = \"#FFFFFF\"\n").unwrap();
        assert_eq!(t.colors.background, Color(1.0, 1.0, 1.0, 1.0));
        assert_eq!(t.colors.text, Colors::default().text);
        assert_eq!(t.sections, Theme::default().sections);
    }

    #[test]
    fn sections_replace_the_list_in_order() {
        let t = Theme::parse(
            "[[section]]\nkind = \"gpu\"\nshow = [\"name\", \"headline\"]\n\n[[section]]\nkind = \"storage\"\n",
        )
        .unwrap();
        assert_eq!(t.sections.len(), 2);
        assert_eq!(t.sections[0].kind, Kind::Gpu);
        assert_eq!(t.sections[0].items(), &[Item::Name, Item::Headline]);
        assert_eq!(t.sections[1].kind, Kind::Disk);
        assert_eq!(t.sections[1].title(), "STORAGE");
    }

    #[test]
    fn typos_are_errors_not_silence() {
        assert!(Theme::parse("[colours]\ntext = \"#fff\"\n").is_err());
        assert!(Theme::parse("[colors]\ntxt = \"#fff\"\n").is_err());
        assert!(Theme::parse("[[section]]\nkind = \"gpu\"\nshow = [\"vrma\"]\n").is_err());
        assert!(Theme::parse("[colors]\ntext = \"blue\"\n").is_err());
        assert!(Theme::parse("[layout]\ncolumns = 0\n").is_err());
        assert!(Theme::parse("[thresholds]\nload = [80, 50, 100]\n").is_err());
    }

    #[test]
    fn parses_css_hex_colours() {
        assert_eq!(Color::parse("#fff"), Some(Color(1.0, 1.0, 1.0, 1.0)));
        assert_eq!(Color::parse("#ffffff80").map(|c| (c.3 * 255.0).round()), Some(128.0));
        assert_eq!(Color::parse("#0000"), Some(Color(0.0, 0.0, 0.0, 0.0)));
        assert_eq!(Color::parse("transparent"), Some(Color(0.0, 0.0, 0.0, 0.0)));
        assert_eq!(Color::parse("#10131A"), Some(Color::hex(0x10131A, 1.0)));
        assert_eq!(Color::parse("10131A"), None);
        assert_eq!(Color::parse("#12345"), None);
        assert_eq!(Color::parse("#gggggg"), None);
    }

    #[test]
    fn the_scale_blends_between_its_points() {
        let t = Theme::default();
        assert_eq!(t.load_color(10.0), t.colors.good);
        assert_eq!(t.load_color(80.0), t.colors.warn);
        assert_eq!(t.load_color(100.0), t.colors.hot);
        assert_eq!(t.load_color(150.0), t.colors.hot);
        let mid = t.load_color(67.5);
        assert_ne!(mid, t.colors.good);
        assert_ne!(mid, t.colors.warn);
    }

    #[test]
    fn builtins_are_names_and_files_are_paths() {
        assert!(Theme::file_for("light").is_none());
        assert!(Theme::file_for("Light").is_none());
        assert!(Theme::file_for("theme.toml").is_some());
        assert!(Theme::file_for("mine.toml").is_some());
    }
}
