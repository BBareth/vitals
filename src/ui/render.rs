//! Direct2D drawing.
//!
//! Layout runs twice per frame: a dry pass that only advances the cursor to
//! find the panel height, then a wet pass that draws. Sharing one code path
//! means the measured height and the painted content can never disagree.
//!
//! What is drawn, in which order and in which colours comes entirely from the
//! theme; this file only knows how to draw each kind of row.

use windows::Win32::Graphics::Direct2D::Common::{D2D_RECT_F, D2D1_COLOR_F};
use windows::Win32::Graphics::Direct2D::{
    D2D1_ANTIALIAS_MODE_PER_PRIMITIVE, D2D1_DRAW_TEXT_OPTIONS_CLIP, D2D1_ROUNDED_RECT, ID2D1RenderTarget,
    ID2D1SolidColorBrush,
};
use windows::Win32::Graphics::DirectWrite::{
    DWRITE_FONT_STRETCH_NORMAL, DWRITE_FONT_STYLE_NORMAL, DWRITE_FONT_WEIGHT, DWRITE_MEASURING_MODE_NATURAL,
    DWRITE_PARAGRAPH_ALIGNMENT_CENTER, DWRITE_TEXT_ALIGNMENT, DWRITE_TEXT_ALIGNMENT_LEADING,
    DWRITE_TEXT_ALIGNMENT_TRAILING, DWRITE_WORD_WRAPPING_NO_WRAP, IDWriteFactory, IDWriteTextFormat,
};
use windows::core::PCWSTR;

use super::theme::{Color, Item, Kind, Section, Theme};
use crate::config::Config;
use crate::sensors::{Snapshot, cpu::CoreKind, fmt_bytes, fmt_rate};

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().collect()
}

fn d2d(c: Color) -> D2D1_COLOR_F {
    // Straight alpha, not premultiplied: D2D takes brush and clear colours in
    // straight alpha and premultiplies them itself when writing to a
    // premultiplied target. Scaling here as well would darken everything.
    D2D1_COLOR_F { r: c.0, g: c.1, b: c.2, a: c.3 }
}

pub struct Fonts {
    pub title: IDWriteTextFormat,
    pub hero: IDWriteTextFormat,
    pub body: IDWriteTextFormat,
    pub small: IDWriteTextFormat,
}

impl Fonts {
    pub fn new(dw: &IDWriteFactory, theme: &Theme, scale: f32) -> windows::core::Result<Self> {
        let f = &theme.font;
        let family: Vec<u16> = f.family.encode_utf16().chain(std::iter::once(0)).collect();
        let make = |size: f32, weight: u32| -> windows::core::Result<IDWriteTextFormat> {
            let locale: Vec<u16> = "en-us".encode_utf16().chain(std::iter::once(0)).collect();
            let fmt = unsafe {
                dw.CreateTextFormat(
                    PCWSTR(family.as_ptr()),
                    None,
                    DWRITE_FONT_WEIGHT(weight as i32),
                    DWRITE_FONT_STYLE_NORMAL,
                    DWRITE_FONT_STRETCH_NORMAL,
                    size * scale,
                    PCWSTR(locale.as_ptr()),
                )?
            };
            unsafe {
                // Every string in the panel is a single short line; wrapping
                // would silently push content out of the measured height.
                fmt.SetWordWrapping(DWRITE_WORD_WRAPPING_NO_WRAP)?;
                fmt.SetParagraphAlignment(DWRITE_PARAGRAPH_ALIGNMENT_CENTER)?;
            }
            Ok(fmt)
        };
        Ok(Self {
            title: make(f.title, f.title_weight)?,
            hero: make(f.hero, f.hero_weight)?,
            body: make(f.body, f.body_weight)?,
            small: make(f.small, f.body_weight)?,
        })
    }
}

pub struct Painter<'a> {
    pub rt: &'a ID2D1RenderTarget,
    pub brush: &'a ID2D1SolidColorBrush,
    pub fonts: &'a Fonts,
    pub theme: &'a Theme,
    /// Measure-only pass: advance the cursor but issue no draw calls.
    pub dry: bool,
    pub s: f32,
    pub y: f32,
    pub left: f32,
    pub width: f32,
}

impl<'a> Painter<'a> {
    fn set(&self, c: Color) {
        if !self.dry {
            unsafe { self.brush.SetColor(&d2d(c) as *const D2D1_COLOR_F) };
        }
    }

    fn fill_rrect(&self, x: f32, y: f32, w: f32, h: f32, r: f32, c: Color) {
        if self.dry || w <= 0.0 || h <= 0.0 || c.3 <= 0.0 {
            return;
        }
        self.set(c);
        let rr = D2D1_ROUNDED_RECT {
            rect: D2D_RECT_F { left: x, top: y, right: x + w, bottom: y + h },
            radiusX: r,
            radiusY: r,
        };
        unsafe { self.rt.FillRoundedRectangle(&rr, self.brush) };
    }

    fn fill_rect(&self, x: f32, y: f32, w: f32, h: f32, c: Color) {
        if self.dry || w <= 0.0 || h <= 0.0 || c.3 <= 0.0 {
            return;
        }
        self.set(c);
        let r = D2D_RECT_F { left: x, top: y, right: x + w, bottom: y + h };
        unsafe { self.rt.FillRectangle(&r, self.brush) };
    }

    /// Draws one line of text inside a band of `h` logical pixels, vertically
    /// centred (the formats all use centre paragraph alignment). Text is
    /// clipped to its band so a long name or a big font cannot spill outside
    /// the panel.
    #[allow(clippy::too_many_arguments)]
    fn text(
        &self,
        s: &str,
        fmt: &IDWriteTextFormat,
        c: Color,
        x: f32,
        y: f32,
        w: f32,
        h: f32,
        align: DWRITE_TEXT_ALIGNMENT,
    ) {
        if self.dry || s.is_empty() {
            return;
        }
        self.set(c);
        let buf = wide(s);
        unsafe {
            let _ = fmt.SetTextAlignment(align);
            let rect = D2D_RECT_F { left: x, top: y, right: x + w, bottom: y + h };
            self.rt.DrawText(&buf, fmt, &rect, self.brush, D2D1_DRAW_TEXT_OPTIONS_CLIP, DWRITE_MEASURING_MODE_NATURAL);
        }
    }

    /// Section heading, with a hairline rule above it unless it is the first
    /// in its column.
    fn section(&mut self, title: &str, accent: Color, first: bool) {
        let m = &self.theme.metrics;
        if !first {
            self.y += m.section_gap * self.s;
            if self.theme.layout.dividers {
                self.fill_rect(self.left, self.y, self.width, 1.0, self.theme.colors.divider);
            }
            self.y += m.section_gap * self.s;
        }
        let h = m.header_height * self.s;
        // A short accent tab makes each section identifiable at a glance from
        // across the room, which is the whole point of a second-monitor panel.
        let tab = m.accent_width * self.s;
        let indent = if tab > 0.0 {
            let inset = (4.0 * self.s).min(h * 0.25);
            self.fill_rrect(self.left, self.y + inset, tab, h - 2.0 * inset, tab * 0.5, accent);
            tab + 6.0 * self.s
        } else {
            0.0
        };
        self.text(
            title,
            &self.fonts.title,
            self.theme.colors.heading,
            self.left + indent,
            self.y,
            self.width - indent,
            h,
            DWRITE_TEXT_ALIGNMENT_LEADING,
        );
        self.y += h;
    }

    /// The headline of a section: a large percentage on the left and, where
    /// the component has a sensor for it, a large temperature on the right.
    fn hero(&mut self, value: &str, value_color: Color, right: Option<(String, Color)>) {
        let h = self.theme.metrics.hero_height * self.s;
        self.text(
            value,
            &self.fonts.hero,
            value_color,
            self.left,
            self.y,
            self.width,
            h,
            DWRITE_TEXT_ALIGNMENT_LEADING,
        );
        if let Some((r, c)) = right {
            self.text(&r, &self.fonts.hero, c, self.left, self.y, self.width, h, DWRITE_TEXT_ALIGNMENT_TRAILING);
        }
        self.y += h;
    }

    fn bar(&mut self, frac: f32, color: Color, height: f32) {
        let h = height * self.s;
        let r = h * 0.5;
        self.fill_rrect(self.left, self.y, self.width, h, r, self.theme.colors.track);
        let w = (self.width * frac.clamp(0.0, 1.0)).max(if frac > 0.0 { h } else { 0.0 });
        self.fill_rrect(self.left, self.y, w, h, r, color);
        self.y += h;
    }

    /// A row of narrow bars, one per logical processor.
    fn core_bars(&mut self, values: &[f32], kinds: &[CoreKind]) {
        let h = self.theme.metrics.core_bar_height * self.s;
        if values.is_empty() || h <= 0.0 {
            return;
        }
        let n = values.len();
        // Hybrid parts get a visual break between the P and E groups.
        let split = kinds.iter().position(|k| *k == CoreKind::Efficiency).filter(|p| *p > 0 && *p < n);
        let gap = 2.0 * self.s;
        let group_gap = if split.is_some() { 7.0 * self.s } else { 0.0 };
        let total_gap = gap * (n as f32 - 1.0) + group_gap;
        let bw = ((self.width - total_gap) / n as f32).max(1.0);

        let mut x = self.left;
        for (i, v) in values.iter().enumerate() {
            if Some(i) == split {
                x += group_gap;
            }
            let fill = (v / 100.0).clamp(0.0, 1.0) * h;
            self.fill_rrect(x, self.y, bw, h, 1.5 * self.s, self.theme.colors.track);
            if fill > 0.5 {
                self.fill_rrect(x, self.y + h - fill, bw, fill, 1.5 * self.s, self.theme.load_color(*v));
            }
            x += bw + gap;
        }
        self.y += h;

        if split.is_some() {
            let lh = (self.theme.font.small + 1.0) * self.s;
            let c = self.theme.colors.label;
            let y = self.y + self.s;
            self.text("P-CORES", &self.fonts.small, c, self.left, y, self.width, lh, DWRITE_TEXT_ALIGNMENT_LEADING);
            self.text("E-CORES", &self.fonts.small, c, self.left, y, self.width, lh, DWRITE_TEXT_ALIGNMENT_TRAILING);
            self.y += lh + self.s;
        }
    }

    fn kv(&mut self, k: &str, v: &str, v_color: Color) {
        let h = self.theme.metrics.row_height * self.s;
        let label = self.theme.colors.label;
        self.text(k, &self.fonts.body, label, self.left, self.y, self.width, h, DWRITE_TEXT_ALIGNMENT_LEADING);
        self.text(v, &self.fonts.body, v_color, self.left, self.y, self.width, h, DWRITE_TEXT_ALIGNMENT_TRAILING);
        self.y += h;
    }

    /// One line of text across the whole row, for model names.
    fn line(&mut self, s: &str, c: Color) {
        let h = self.theme.metrics.row_height * self.s;
        self.text(s, &self.fonts.body, c, self.left, self.y, self.width, h, DWRITE_TEXT_ALIGNMENT_LEADING);
        self.y += h;
    }

    fn gap(&mut self, n: f32) {
        self.y += n * self.s;
    }
}

fn pct(v: f32) -> String {
    format!("{v:.0}%")
}

fn degrees(t: f32) -> String {
    format!("{t:.0}\u{00B0}")
}

const DASH: &str = "\u{2014}";

/// Space around each kind of row, in logical pixels: `first` when it opens a
/// section, `before` otherwise, and `after` when another row follows. The
/// larger of the previous row's `after` and this row's `before` wins, so the
/// rhythm holds whichever rows a theme picks and in whatever order.
fn spacing(item: Item) -> (f32, f32, f32) {
    match item {
        Item::Headline => (1.0, 0.0, 2.0),
        Item::Bar => (3.0, 0.0, 7.0),
        Item::Cores => (3.0, 0.0, 5.0),
        Item::VramBar => (3.0, 1.0, 6.0),
        Item::Gap => (0.0, 0.0, 0.0),
        _ => (3.0, 0.0, 0.0),
    }
}

/// Panel width in physical pixels.
pub fn panel_width(theme: &Theme, cfg: &Config, s: f32) -> i32 {
    let w = theme.layout.width.unwrap_or(cfg.window.width);
    ((w as f32 * s).round() as i32).max(120)
}

/// Lays out the whole panel and returns its height in physical pixels.
pub fn layout(p: &mut Painter, snap: &Snapshot, cfg: &Config) -> f32 {
    let t = p.theme;
    let pad = t.metrics.padding * p.s;
    let (left, width) = (p.left, p.width);

    let visible: Vec<&Section> = t.sections.iter().filter(|s| shown(s.kind, cfg)).collect();
    let pinned = visible.iter().any(|s| s.column.is_some());
    // Without explicit columns there is no point in an empty column at the
    // end: three sections in a five-column strip fill three columns.
    let cols = if pinned { t.layout.columns } else { t.layout.columns.min(visible.len().max(1) as u32) } as usize;
    let gap = if cols > 1 { t.metrics.column_gap * p.s } else { 0.0 };
    let col_w = ((width - gap * (cols as f32 - 1.0)) / cols as f32).max(1.0);

    let mut col_y = vec![pad; cols];
    let mut col_used = vec![false; cols];
    for (i, sec) in visible.iter().enumerate() {
        let c = sec.column.map(|c| (c.max(1) as usize - 1).min(cols - 1)).unwrap_or(i % cols);
        p.left = left + c as f32 * (col_w + gap);
        p.width = col_w;
        p.y = col_y[c];
        draw_section(p, sec, snap, cfg, !col_used[c]);
        col_used[c] = true;
        col_y[c] = p.y;
    }
    let bottom = col_y.iter().copied().fold(pad, f32::max) + pad;

    if cols > 1 && t.layout.dividers {
        for c in 1..cols {
            let x = left + c as f32 * (col_w + gap) - gap * 0.5;
            p.fill_rect(x.round(), pad, 1.0, bottom - 2.0 * pad, t.colors.divider);
        }
    }

    p.left = left;
    p.width = width;
    p.y = bottom;
    bottom
}

/// `[panels]` in config.toml switches whole sections on and off.
fn shown(kind: Kind, cfg: &Config) -> bool {
    match kind {
        Kind::Cpu => cfg.panels.cpu,
        Kind::Gpu => cfg.panels.gpu && cfg.gpu.source != "none",
        Kind::Memory => cfg.panels.memory,
        Kind::Disk => cfg.panels.disk,
        Kind::Network => cfg.panels.network,
    }
}

fn draw_section(p: &mut Painter, sec: &Section, snap: &Snapshot, cfg: &Config, first: bool) {
    p.section(sec.title(), sec.accent(), first);

    // The GPU section has nothing but its reason while there is no data.
    if sec.kind == Kind::Gpu && snap.gpu.is_none() {
        // Long driver messages carry the reason in their first clause.
        let why = snap
            .gpu_error
            .as_deref()
            .map(|e| e.split([':', '(']).next().unwrap_or(e).trim().to_string())
            .unwrap_or_else(|| "not detected".into());
        p.gap(1.0);
        p.kv("gpu", &why, p.theme.colors.label);
        return;
    }

    let mut started = false;
    let mut pending = 0.0;
    for &item in sec.items() {
        if !sec.kind.items().contains(&item) || !has_content(item, sec.kind, snap, cfg) {
            continue;
        }
        let (first_gap, before, after) = spacing(item);
        if item == Item::Gap {
            pending += 8.0;
            continue;
        }
        p.gap(if started { f32::max(pending, before) } else { first_gap + pending });
        draw_item(p, item, sec, snap);
        started = true;
        pending = after;
    }
}

/// Rows with nothing to show are skipped, spacing and all.
fn has_content(item: Item, kind: Kind, snap: &Snapshot, cfg: &Config) -> bool {
    let gpu = snap.gpu.as_ref();
    match (kind, item) {
        (Kind::Cpu, Item::Name) => !snap.cpu_name.is_empty(),
        (Kind::Cpu, Item::Cores) => cfg.panels.cpu_cores && !snap.cpu.per_thread.is_empty(),
        (Kind::Cpu, Item::Clock) => snap.cpu.clock_mhz > 0.0,
        (Kind::Cpu, Item::TempHint) => snap.cpu.temp_c.is_none(),
        (Kind::Cpu, Item::Board) => snap.board_temp_c.is_some(),
        (Kind::Gpu, Item::Name) => snap.gpu_info.as_ref().is_some_and(|i| !i.name.is_empty()),
        (Kind::Gpu, Item::Vram | Item::VramBar) => gpu.is_some_and(|g| g.mem_total_bytes > 0),
        (Kind::Gpu, Item::Clock) => gpu.is_some_and(|g| g.core_clock_mhz.is_some()),
        (Kind::Gpu, Item::Power) => gpu.is_some_and(|g| g.power_w.is_some() || g.power_percent.is_some()),
        (Kind::Gpu, Item::Fan) => gpu.is_some_and(|g| g.fan_percent.is_some() || g.fan_rpm.is_some()),
        // With a single drive the headline temperature already says everything.
        (Kind::Disk, Item::Drives) => snap.disk.drives.len() > 1,
        (Kind::Memory, Item::Used) => snap.mem.total_bytes > 0,
        _ => true,
    }
}

fn draw_item(p: &mut Painter, item: Item, sec: &Section, snap: &Snapshot) {
    let t = p.theme;
    let text = t.colors.text;
    let hero_temp = |v: Option<f32>, color: &dyn Fn(f32) -> Color| -> Option<(String, Color)> {
        Some(match v {
            Some(v) => (degrees(v), color(v)),
            None => (DASH.into(), t.colors.label),
        })
    };
    let bar_h = t.metrics.bar_height;

    match (sec.kind, item) {
        (Kind::Cpu, Item::Name) => p.line(&short_model_name(&snap.cpu_name), t.colors.heading),
        (Kind::Cpu, Item::Headline) => {
            let v = snap.cpu.total;
            p.hero(&pct(v), t.load_color(v), hero_temp(snap.cpu.temp_c, &|c| t.temp_color(c)));
        }
        (Kind::Cpu, Item::Bar) => p.bar(snap.cpu.total / 100.0, t.load_color(snap.cpu.total), bar_h),
        (Kind::Cpu, Item::Cores) => p.core_bars(&snap.cpu.per_thread, &snap.cpu.thread_kind),
        (Kind::Cpu, Item::Clock) => p.kv("clock", &format!("{:.2} GHz", snap.cpu.clock_mhz / 1000.0), text),
        // Shown only while nothing supplies a temperature, so the dash in the
        // headline has a visible explanation instead of looking broken.
        (Kind::Cpu, Item::TempHint) => p.kv("temp", "no sensor source", t.colors.label),
        (Kind::Cpu, Item::Board) => {
            if let Some(b) = snap.board_temp_c {
                p.kv("board", &degrees(b), t.drive_temp_color(b));
            }
        }

        (Kind::Gpu, Item::Name) => {
            let name = snap.gpu_info.as_ref().map(|i| short_model_name(&i.name)).unwrap_or_default();
            p.line(&name, t.colors.heading);
        }
        (Kind::Gpu, _) => {
            let Some(g) = snap.gpu.as_ref() else { return };
            match item {
                Item::Headline => p.hero(
                    &pct(g.util_percent),
                    t.load_color(g.util_percent),
                    hero_temp(g.temp_c, &|c| t.temp_color(c)),
                ),
                Item::Bar => p.bar(g.util_percent / 100.0, t.load_color(g.util_percent), bar_h),
                Item::Vram => {
                    p.kv("vram", &format!("{} / {}", fmt_bytes(g.mem_used_bytes), fmt_bytes(g.mem_total_bytes)), text)
                }
                Item::VramBar => p.bar(g.mem_percent / 100.0, sec.accent().alpha(0.8), t.metrics.thin_bar_height),
                Item::Clock => {
                    if let Some(c) = g.core_clock_mhz {
                        p.kv("clock", &format!("{:.2} GHz", c as f32 / 1000.0), text);
                    }
                }
                Item::Power => match (g.power_w, g.power_limit_w, g.power_percent) {
                    (Some(w), Some(lim), _) => p.kv("power", &format!("{w:.0} / {lim:.0} W"), text),
                    (Some(w), None, _) => p.kv("power", &format!("{w:.0} W"), text),
                    (None, _, Some(pc)) => p.kv("power", &pct(pc), text),
                    _ => {}
                },
                Item::Fan => match (g.fan_percent, g.fan_rpm) {
                    (Some(f), _) => p.kv("fan", &pct(f), text),
                    (None, Some(rpm)) => p.kv("fan", &format!("{rpm} rpm"), text),
                    _ => {}
                },
                _ => {}
            }
        }

        (Kind::Memory, Item::Headline) => p.hero(&pct(snap.mem.percent), t.load_color(snap.mem.percent), None),
        (Kind::Memory, Item::Bar) => p.bar(snap.mem.percent / 100.0, t.load_color(snap.mem.percent), bar_h),
        (Kind::Memory, Item::Used) => {
            p.kv("used", &format!("{} / {}", fmt_bytes(snap.mem.used_bytes), fmt_bytes(snap.mem.total_bytes)), text)
        }

        (Kind::Disk, Item::Headline) => {
            // The headline temperature is the hottest drive, since that is the
            // one that would throttle first.
            let hottest = snap.disk.drives.iter().filter_map(|d| d.temp_c).reduce(f32::max);
            let busy = snap.disk.busy_percent;
            p.hero(&pct(busy), t.load_color(busy), hero_temp(hottest, &|c| t.drive_temp_color(c)));
        }
        (Kind::Disk, Item::Bar) => p.bar(snap.disk.busy_percent / 100.0, t.load_color(snap.disk.busy_percent), bar_h),
        (Kind::Disk, Item::Drives) => {
            for d in &snap.disk.drives {
                let value = d.temp_c.map(degrees).unwrap_or_else(|| DASH.into());
                let color = d.temp_c.map(|c| t.drive_temp_color(c)).unwrap_or(t.colors.label);
                p.kv(&short_drive_name(&d.model), &value, color);
            }
        }

        (Kind::Network, Item::Down) => p.kv("down", &fmt_rate(snap.net.down_bps), sec.accent()),
        (Kind::Network, Item::Up) => p.kv("up", &fmt_rate(snap.net.up_bps), sec.accent2()),

        _ => {}
    }
}

fn short_drive_name(model: &str) -> String {
    let m = model.replace("Samsung SSD ", "").replace("SAMSUNG ", "").replace('_', " ");
    let m = m.trim();
    if m.chars().count() > 17 { m.chars().take(17).collect::<String>().trim_end().to_string() } else { m.to_string() }
}

/// Trims the marketing out of a model string so it fits a row:
/// "Intel(R) Core(TM) i7-8700K CPU @ 3.70GHz" -> "Intel Core i7-8700K".
pub fn short_model_name(name: &str) -> String {
    let mut s = name.replace("(R)", "").replace("(TM)", "").replace("(tm)", "");
    if let Some(i) = s.find(" @ ") {
        s.truncate(i);
    }
    for noise in [" CPU", " Processor", " with Radeon Graphics", " w/ Radeon Graphics"] {
        if let Some(i) = s.find(noise) {
            s.replace_range(i..i + noise.len(), "");
        }
    }
    s.split_whitespace().filter(|w| !w.ends_with("-Core")).collect::<Vec<_>>().join(" ")
}

/// Fills the window-sized target: background, outline, then every section.
#[allow(clippy::too_many_arguments)]
pub fn paint_panel(
    rt: &ID2D1RenderTarget,
    brush: &ID2D1SolidColorBrush,
    fonts: &Fonts,
    theme: &Theme,
    snap: &Snapshot,
    cfg: &Config,
    s: f32,
    width_px: i32,
    height_px: i32,
) {
    let m = &theme.metrics;
    let (w, h) = (width_px as f32, height_px as f32);
    unsafe {
        rt.Clear(Some(&D2D1_COLOR_F { r: 0.0, g: 0.0, b: 0.0, a: 0.0 }));
        rt.SetAntialiasMode(D2D1_ANTIALIAS_MODE_PER_PRIMITIVE);

        let corner = m.corner_radius * s;
        let body = D2D1_ROUNDED_RECT {
            rect: D2D_RECT_F { left: 0.0, top: 0.0, right: w, bottom: h },
            radiusX: corner,
            radiusY: corner,
        };
        brush.SetColor(&d2d(theme.colors.background));
        rt.FillRoundedRectangle(&body, brush);

        let bw = m.border_width * s;
        if bw > 0.0 && theme.colors.border.3 > 0.0 {
            let inset = bw * 0.5;
            let outline = D2D1_ROUNDED_RECT {
                rect: D2D_RECT_F { left: inset, top: inset, right: w - inset, bottom: h - inset },
                radiusX: corner,
                radiusY: corner,
            };
            brush.SetColor(&d2d(theme.colors.border));
            rt.DrawRoundedRectangle(&outline, brush, bw, None);
        }
    }

    let pad = m.padding * s;
    let mut p =
        Painter { rt, brush, fonts, theme, dry: false, s, y: 0.0, left: pad, width: width_px as f32 - pad * 2.0 };
    layout(&mut p, snap, cfg);
}

/// Height in physical pixels the panel needs at this width.
#[allow(clippy::too_many_arguments)]
pub fn measure(
    rt: &ID2D1RenderTarget,
    brush: &ID2D1SolidColorBrush,
    fonts: &Fonts,
    theme: &Theme,
    snap: &Snapshot,
    cfg: &Config,
    s: f32,
    width_px: i32,
) -> i32 {
    let pad = theme.metrics.padding * s;
    let mut p =
        Painter { rt, brush, fonts, theme, dry: true, s, y: 0.0, left: pad, width: width_px as f32 - pad * 2.0 };
    (layout(&mut p, snap, cfg).ceil() as i32).max(40)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn model_names_lose_the_marketing() {
        assert_eq!(short_model_name("Intel(R) Core(TM) i7-8700K CPU @ 3.70GHz"), "Intel Core i7-8700K");
        assert_eq!(short_model_name("AMD Ryzen 7 7800X3D 8-Core Processor"), "AMD Ryzen 7 7800X3D");
        assert_eq!(short_model_name("AMD Ryzen 5 5600G with Radeon Graphics"), "AMD Ryzen 5 5600G");
        assert_eq!(short_model_name("NVIDIA GeForce RTX 4080"), "NVIDIA GeForce RTX 4080");
        assert_eq!(short_model_name("Intel(R) Core(TM) Ultra 7 265K"), "Intel Core Ultra 7 265K");
    }

    #[test]
    fn drive_names_are_cut_on_a_character_boundary() {
        assert_eq!(short_drive_name("Samsung SSD 990 PRO 2TB"), "990 PRO 2TB");
        assert_eq!(short_drive_name("WD_BLACK SN850X 2000GB ÄÖÜ"), "WD BLACK SN850X 2");
    }
}
