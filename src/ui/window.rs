//! The overlay window itself.
//!
//! It is a layered, topmost, tool window painted with Direct2D into a DIB and
//! pushed to the screen with UpdateLayeredWindow. That combination is what
//! gives real per-pixel transparency (rounded corners, soft edges) over
//! whatever is underneath, without compositing a full GPU swapchain for a
//! panel that changes once a second.

use std::ffi::c_void;
use std::path::PathBuf;
use std::time::SystemTime;

use windows::Win32::Foundation::{COLORREF, HWND, LPARAM, LRESULT, POINT, RECT, SIZE, WPARAM};
use windows::Win32::Graphics::Direct2D::Common::{D2D1_ALPHA_MODE_PREMULTIPLIED, D2D1_COLOR_F, D2D1_PIXEL_FORMAT};
use windows::Win32::Graphics::Direct2D::{
    D2D1_FACTORY_TYPE_SINGLE_THREADED, D2D1_FEATURE_LEVEL_DEFAULT, D2D1_RENDER_TARGET_PROPERTIES,
    D2D1_RENDER_TARGET_TYPE_SOFTWARE, D2D1_RENDER_TARGET_USAGE_NONE, D2D1CreateFactory, ID2D1DCRenderTarget,
    ID2D1Factory, ID2D1RenderTarget, ID2D1SolidColorBrush,
};
use windows::Win32::Graphics::DirectWrite::{DWRITE_FACTORY_TYPE_SHARED, DWriteCreateFactory, IDWriteFactory};
use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_B8G8R8A8_UNORM;
use windows::Win32::Graphics::Gdi::{
    AC_SRC_ALPHA, AC_SRC_OVER, BI_RGB, BITMAPINFO, BITMAPINFOHEADER, CreateCompatibleDC, CreateDIBSection,
    DIB_RGB_COLORS, DeleteDC, DeleteObject, GetDC, HBITMAP, HDC, HGDIOBJ, HMONITOR, MONITOR_DEFAULTTOPRIMARY,
    MONITORINFO, MONITORINFOEXW, MonitorFromWindow, ReleaseDC, SelectObject,
};
use windows::Win32::UI::HiDpi::{
    DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, GetDpiForMonitor, MDT_EFFECTIVE_DPI, SetProcessDpiAwarenessContext,
};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    HOT_KEY_MODIFIERS, MOD_ALT, MOD_CONTROL, MOD_NOREPEAT, MOD_SHIFT, MOD_WIN, RegisterHotKey, UnregisterHotKey,
};
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::{PCWSTR, Result, w};

use super::render::{self, Fonts};
use super::theme::Theme;
use super::tray;
use crate::config::Config;
use crate::sensors::{Sensors, Snapshot};

const TIMER_ID: usize = 1;
const HOTKEY_ID: i32 = 0xB01D;

/// Posted by a second launch to the instance that is already running.
const WM_VITALS_TOGGLE: u32 = WM_APP + 2;

pub struct App {
    hwnd: HWND,
    cfg: Config,
    theme: Theme,
    /// config.toml and the theme file, polled each tick so a save shows up
    /// on the panel without touching the tray.
    watch: Watch,
    /// The last reload error, so a file left broken is logged once rather
    /// than every second until it is fixed.
    reload_error: Option<String>,
    sensors: Sensors,
    snap: Snapshot,

    /// Retained purely to keep the Direct2D factory alive for as long as the
    /// render target created from it.
    _d2d: ID2D1Factory,
    dwrite: IDWriteFactory,
    rt: ID2D1DCRenderTarget,
    brush: Option<ID2D1SolidColorBrush>,
    fonts: Fonts,

    hdc_mem: HDC,
    hbmp: Option<HBITMAP>,
    old_obj: HGDIOBJ,
    surface: (i32, i32),

    icon: Option<HICON>,
    visible: bool,
    dragging: bool,
    scale: f32,
    dpi: u32,
    ticks: u64,
    hotkey_ok: bool,
    /// Set when the user drags the panel, so painting stops re-anchoring it.
    manual_pos: Option<(i32, i32)>,
}

pub fn run() -> Result<()> {
    unsafe {
        // Per-monitor v2 so the panel is crisp on a scaled display and reacts
        // when it is moved between monitors with different scaling.
        let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
    }

    // A second instance cannot register the hotkey the first one holds, and
    // would sit there silently doing nothing. Treat launching again as a
    // request to toggle the panel that is already up.
    if let Some(existing) = find_running_instance() {
        unsafe {
            let _ = PostMessageW(Some(existing), WM_VITALS_TOGGLE, WPARAM(0), LPARAM(0));
        }
        return Ok(());
    }

    let (cfg, warn) = Config::load();
    let (theme, theme_warn) = Theme::load(&cfg.appearance.theme);
    for w in [warn, theme_warn].into_iter().flatten() {
        eprintln!("vitals: {w}");
        crate::diag::log(&w);
    }

    let hinstance = unsafe { windows::Win32::System::LibraryLoader::GetModuleHandleW(None)? };
    let class = w!("VitalsOverlayWindow");

    unsafe {
        let wc = WNDCLASSEXW {
            cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
            lpfnWndProc: Some(wndproc),
            hInstance: hinstance.into(),
            lpszClassName: class,
            hCursor: LoadCursorW(None, IDC_ARROW)?,
            ..Default::default()
        };
        if RegisterClassExW(&wc) == 0 {
            return Err(windows::core::Error::from_thread());
        }
    }

    let mut ex_style = WS_EX_LAYERED | WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE;
    if cfg.window.click_through {
        ex_style |= WS_EX_TRANSPARENT;
    }

    let hwnd = unsafe {
        CreateWindowExW(
            ex_style,
            class,
            w!("Vitals"),
            WS_POPUP,
            0,
            0,
            10,
            10,
            None,
            None,
            Some(hinstance.into()),
            None,
        )?
    };

    let d2d: ID2D1Factory = unsafe { D2D1CreateFactory(D2D1_FACTORY_TYPE_SINGLE_THREADED, None)? };
    let dwrite: IDWriteFactory = unsafe { DWriteCreateFactory(DWRITE_FACTORY_TYPE_SHARED)? };

    let props = D2D1_RENDER_TARGET_PROPERTIES {
        r#type: D2D1_RENDER_TARGET_TYPE_SOFTWARE,
        pixelFormat: D2D1_PIXEL_FORMAT { format: DXGI_FORMAT_B8G8R8A8_UNORM, alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED },
        // Fixed at 96: the layout already multiplies every length by the
        // monitor scale, so letting D2D scale again would double-apply it.
        dpiX: 96.0,
        dpiY: 96.0,
        usage: D2D1_RENDER_TARGET_USAGE_NONE,
        minLevel: D2D1_FEATURE_LEVEL_DEFAULT,
    };
    let rt = unsafe { d2d.CreateDCRenderTarget(&props)? };

    let dpi = monitor_dpi_for(hwnd);
    let scale = (dpi as f32 / 96.0) * cfg.window.scale;
    let fonts = match Fonts::new(&dwrite, &theme, scale) {
        Ok(f) => f,
        // An unknown font family is not fatal; DirectWrite falls back on its
        // own. Anything else is, but try the default theme's fonts first.
        Err(_) => Fonts::new(&dwrite, &Theme::default(), scale)?,
    };

    let hdc_mem = unsafe {
        let screen = GetDC(None);
        let dc = CreateCompatibleDC(Some(screen));
        ReleaseDC(None, screen);
        dc
    };

    let icon = tray::make_icon();
    let sensors = Sensors::new(&cfg);
    register_adapter_notifications(hwnd);

    let app = Box::new(App {
        hwnd,
        visible: !cfg.window.start_hidden,
        watch: Watch::new(watched_files(&cfg)),
        reload_error: None,
        cfg,
        theme,
        sensors,
        snap: Snapshot::default(),
        _d2d: d2d,
        dwrite,
        rt,
        brush: None,
        fonts,
        hdc_mem,
        hbmp: None,
        old_obj: HGDIOBJ::default(),
        surface: (0, 0),
        icon,
        dragging: false,
        scale,
        dpi,
        ticks: 0,
        hotkey_ok: false,
        manual_pos: None,
    });
    let ptr = Box::into_raw(app);
    unsafe { SetWindowLongPtrW(hwnd, GWLP_USERDATA, ptr as isize) };

    let app = unsafe { &mut *ptr };
    app.hotkey_ok = app.register_hotkey();
    let tray_ok = tray::add(hwnd, app.icon);
    #[cfg(debug_assertions)]
    eprintln!(
        "[startup] icon={} tray={} hotkey={} monitors={}",
        app.icon.is_some(),
        tray_ok,
        app.hotkey_ok,
        enumerate_monitors().len()
    );
    let _ = tray_ok;

    // First sample immediately so the panel has real numbers on screen rather
    // than a frame of zeroes.
    app.tick();
    if app.visible {
        unsafe {
            let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE);
        }
    }

    unsafe {
        SetTimer(Some(hwnd), TIMER_ID, app.cfg.update.interval_ms.max(200) as u32, None);
    }

    let mut msg = MSG::default();
    unsafe {
        while GetMessageW(&mut msg, None, 0, 0).into() {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }
    Ok(())
}

impl App {
    fn register_hotkey(&self) -> bool {
        let Some((mods, vk)) = parse_hotkey(&self.cfg.hotkey.toggle) else {
            return false;
        };
        unsafe { RegisterHotKey(Some(self.hwnd), HOTKEY_ID, mods | MOD_NOREPEAT, vk).is_ok() }
    }

    fn tick(&mut self) {
        if self.watch.changed() {
            self.reload_config();
        }
        self.snap = self.sensors.sample();
        self.ticks += 1;
        if self.visible && !self.dragging {
            self.paint();
        }
        if self.ticks % 10 == 1 {
            let g = self.snap.gpu.as_ref();
            let deg = |v: Option<f32>| v.map(|x| format!(" {x:.0}°")).unwrap_or_default();
            let mut tip = format!(
                "Vitals · {} to toggle
CPU {:.0}%{}   GPU {:.0}%{}
RAM {:.0}%",
                self.cfg.hotkey.toggle,
                self.snap.cpu.total,
                deg(self.snap.cpu.temp_c),
                g.map(|g| g.util_percent).unwrap_or(0.0),
                deg(g.and_then(|g| g.temp_c)),
                self.snap.mem.percent,
            );
            // Which sensor supplies the CPU temperature matters for trusting
            // the number, but not enough to spend a row of a small panel.
            if let Some(label) = &self.snap.cpu_temp_label {
                tip.push_str(&format!(
                    "
temp via {} · {label}",
                    self.snap.bridge_source.label()
                ));
            }
            tray::update_tip(self.hwnd, self.icon, &tip);
        }
        // Startup touches a lot of pages that are never read again (font
        // enumeration, NVML init, D2D setup). This app then idles at ~0.01% CPU,
        // so handing those pages back costs nothing and keeps the resident set
        // proportional to what a once-a-second repaint actually needs.
        if self.ticks == 3 || self.ticks.is_multiple_of(600) {
            unsafe {
                let _ = windows::Win32::System::ProcessStatus::EmptyWorkingSet(
                    windows::Win32::System::Threading::GetCurrentProcess(),
                );
            }
        }

        // Fullscreen apps can displace a topmost window; periodically reclaim
        // the position without stealing focus.
        if self.visible && self.ticks.is_multiple_of(5) {
            unsafe {
                let _ =
                    SetWindowPos(self.hwnd, Some(HWND_TOPMOST), 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE);
            }
        }
    }

    fn ensure_surface(&mut self, w: i32, h: i32) -> bool {
        if self.surface == (w, h) && self.hbmp.is_some() {
            return true;
        }
        unsafe {
            if let Some(old) = self.hbmp.take() {
                SelectObject(self.hdc_mem, self.old_obj);
                let _ = DeleteObject(HGDIOBJ(old.0));
            }
            let bi = BITMAPINFO {
                bmiHeader: BITMAPINFOHEADER {
                    biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                    biWidth: w,
                    biHeight: -h, // top-down, matching D2D's origin
                    biPlanes: 1,
                    biBitCount: 32,
                    biCompression: BI_RGB.0,
                    ..Default::default()
                },
                ..Default::default()
            };
            let mut bits: *mut c_void = std::ptr::null_mut();
            let screen = GetDC(None);
            let bmp = CreateDIBSection(Some(screen), &bi, DIB_RGB_COLORS, &mut bits, None, 0);
            ReleaseDC(None, screen);
            let Ok(bmp) = bmp else { return false };
            self.old_obj = SelectObject(self.hdc_mem, HGDIOBJ(bmp.0));
            self.hbmp = Some(bmp);
            self.surface = (w, h);
        }
        true
    }

    fn paint(&mut self) {
        let s = self.scale;
        let width_px = render::panel_width(&self.theme, &self.cfg, s);
        let brush = match self.brush.clone() {
            Some(b) => b,
            None => match self.make_brush() {
                Some(b) => b,
                None => return,
            },
        };

        // Measure pass: no drawing, just cursor advance, to learn the height.
        let rt_base: &ID2D1RenderTarget = &self.rt;
        let height_px = render::measure(rt_base, &brush, &self.fonts, &self.theme, &self.snap, &self.cfg, s, width_px);

        if !self.ensure_surface(width_px, height_px) {
            return;
        }

        let bind_rect = RECT { left: 0, top: 0, right: width_px, bottom: height_px };
        if unsafe { self.rt.BindDC(self.hdc_mem, &bind_rect) }.is_err() {
            return;
        }

        unsafe {
            self.rt.BeginDraw();
            let rt_base: &ID2D1RenderTarget = &self.rt;
            render::paint_panel(
                rt_base,
                &brush,
                &self.fonts,
                &self.theme,
                &self.snap,
                &self.cfg,
                s,
                width_px,
                height_px,
            );
            let _ = self.rt.EndDraw(None, None);
        }

        let (x, y) = match self.manual_pos {
            Some(p) => p,
            None => self.anchor_position(width_px, height_px),
        };

        let alpha = (self.cfg.window.opacity.clamp(0.05, 1.0) * 255.0) as u8;
        let blend = windows::Win32::Graphics::Gdi::BLENDFUNCTION {
            BlendOp: AC_SRC_OVER as u8,
            BlendFlags: 0,
            SourceConstantAlpha: alpha,
            AlphaFormat: AC_SRC_ALPHA as u8,
        };
        let pt_dst = POINT { x, y };
        let size = SIZE { cx: width_px, cy: height_px };
        let pt_src = POINT { x: 0, y: 0 };

        unsafe {
            let screen = GetDC(None);
            let _ = UpdateLayeredWindow(
                self.hwnd,
                Some(screen),
                Some(&pt_dst),
                Some(&size),
                Some(self.hdc_mem),
                Some(&pt_src),
                COLORREF(0),
                Some(&blend),
                windows::Win32::UI::WindowsAndMessaging::ULW_ALPHA,
            );
            ReleaseDC(None, screen);
        }
    }

    fn make_brush(&mut self) -> Option<ID2D1SolidColorBrush> {
        // A 1x1 bind is enough to make the target valid for resource creation
        // before the first real paint.
        let r = RECT { left: 0, top: 0, right: 1, bottom: 1 };
        unsafe {
            if self.hbmp.is_none() && !self.ensure_surface(1, 1) {
                return None;
            }
            let _ = self.rt.BindDC(self.hdc_mem, &r);
            let b = self.rt.CreateSolidColorBrush(&D2D1_COLOR_F { r: 1.0, g: 1.0, b: 1.0, a: 1.0 }, None).ok()?;
            self.brush = Some(b.clone());
            Some(b)
        }
    }

    fn anchor_position(&self, w: i32, h: i32) -> (i32, i32) {
        let monitors = enumerate_monitors();
        if monitors.is_empty() {
            return (0, 0);
        }
        let idx = (self.cfg.window.monitor.max(1) as usize - 1).min(monitors.len() - 1);
        anchor_to_position(
            &self.cfg.window.anchor,
            monitors[idx].rect,
            w,
            h,
            (self.cfg.window.margin_x, self.cfg.window.margin_y),
            self.scale,
        )
    }

    fn set_visible(&mut self, on: bool) {
        self.visible = on;
        unsafe {
            if on {
                let _ = ShowWindow(self.hwnd, SW_SHOWNOACTIVATE);
                let _ =
                    SetWindowPos(self.hwnd, Some(HWND_TOPMOST), 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE);
            } else {
                let _ = ShowWindow(self.hwnd, SW_HIDE);
            }
        }
        if on {
            self.paint();
        }
    }

    fn set_click_through(&mut self, on: bool) {
        self.apply_click_through(on);
        crate::config::patch_scalar("click_through", if on { "true" } else { "false" });
        self.watch.sync();
    }

    fn apply_click_through(&mut self, on: bool) {
        self.cfg.window.click_through = on;
        unsafe {
            let mut ex = GetWindowLongPtrW(self.hwnd, GWL_EXSTYLE) as u32;
            if on {
                ex |= WS_EX_TRANSPARENT.0;
            } else {
                ex &= !WS_EX_TRANSPARENT.0;
            }
            SetWindowLongPtrW(self.hwnd, GWL_EXSTYLE, ex as isize);
        }
    }

    fn next_monitor(&mut self) {
        let n = enumerate_monitors().len().max(1) as u32;
        self.cfg.window.monitor = self.cfg.window.monitor % n + 1;
        self.manual_pos = None;
        crate::config::patch_scalar("monitor", &self.cfg.window.monitor.to_string());
        self.watch.sync();
        self.refresh_scale();
        self.paint();
    }

    fn refresh_scale(&mut self) {
        let monitors = enumerate_monitors();
        if monitors.is_empty() {
            return;
        }
        let idx = (self.cfg.window.monitor.max(1) as usize - 1).min(monitors.len() - 1);
        self.apply_dpi(monitors[idx].dpi);
    }

    fn apply_dpi(&mut self, dpi: u32) {
        let dpi = dpi.max(48);
        let scale = (dpi as f32 / 96.0) * self.cfg.window.scale;
        if dpi != self.dpi || scale != self.scale {
            self.dpi = dpi;
            self.scale = scale;
            self.rebuild_fonts();
        }
    }

    /// Font sizes are baked into the text formats, so they have to be rebuilt
    /// whenever the effective scale or the theme's fonts change.
    fn rebuild_fonts(&mut self) {
        if let Ok(f) = Fonts::new(&self.dwrite, &self.theme, self.scale) {
            self.fonts = f;
        }
    }

    /// Re-reads config.toml and the theme. A file that does not parse (often
    /// one caught half-saved) leaves the current settings in place, and the
    /// watch keeps trying until it parses or changes again.
    fn reload_config(&mut self) {
        let cfg = match Config::try_load() {
            Ok(c) => c,
            Err(e) => return self.reload_failed(e),
        };
        let theme = match Theme::file_for(&cfg.appearance.theme) {
            Some(path) if !path.exists() => Theme::load(&cfg.appearance.theme).0,
            Some(path) => match Theme::try_load_file(&path) {
                Ok(t) => t,
                Err(e) => return self.reload_failed(e),
            },
            None => Theme::load(&cfg.appearance.theme).0,
        };
        if self.reload_error.take().is_some() {
            crate::diag::log("config and theme load again");
        }

        let hotkey_changed = cfg.hotkey.toggle != self.cfg.hotkey.toggle;
        let interval_changed = cfg.update.interval_ms != self.cfg.update.interval_ms;
        let click = cfg.window.click_through;
        let fonts_changed = theme.font != self.theme.font;
        self.cfg = cfg;
        self.theme = theme;
        self.manual_pos = None;
        self.watch = Watch::new(watched_files(&self.cfg));

        if hotkey_changed {
            unsafe {
                let _ = UnregisterHotKey(Some(self.hwnd), HOTKEY_ID);
            }
            self.hotkey_ok = self.register_hotkey();
        }
        if interval_changed {
            unsafe {
                SetTimer(Some(self.hwnd), TIMER_ID, self.cfg.update.interval_ms.max(200) as u32, None);
            }
        }
        self.sensors.configure(&self.cfg);
        self.apply_click_through(click);
        if fonts_changed {
            self.rebuild_fonts();
        }
        self.refresh_scale();
        self.surface = (0, 0); // force the DIB to be rebuilt at the new size
        if self.visible {
            self.paint();
        }
    }

    fn reload_failed(&mut self, e: String) {
        if self.reload_error.as_deref() != Some(e.as_str()) {
            crate::diag::log(&format!("{e}; keeping the current settings"));
            self.reload_error = Some(e);
        }
        // Retry on the next tick: the file may simply not be fully written yet.
        self.watch.invalidate();
    }

    fn save_dragged_position(&mut self) {
        let mut r = RECT::default();
        if unsafe { GetWindowRect(self.hwnd, &mut r) }.is_err() {
            return;
        }
        let dropped = (r.left, r.top);
        self.manual_pos = Some(dropped);

        let monitors = enumerate_monitors();
        if monitors.is_empty() {
            self.manual_pos = None;
            return;
        }
        let idx = monitor_index_for_window(r, &monitors);
        let m = monitors[idx];
        let monitor = idx as u32 + 1;
        if self.cfg.window.monitor != monitor {
            self.cfg.window.monitor = monitor;
            crate::config::patch_scalar("monitor", &monitor.to_string());
        }
        self.apply_dpi(m.dpi);
        self.surface = (0, 0); // repaint at the new scale's pixel size

        // Measure at the new scale first: anchors on the right/bottom (and
        // the centre) subtract the panel's pixel size, so using the dragged
        // window's old size would let the panel drift on the next repaint.
        let (w, h) = self.panel_size((r.right - r.left, r.bottom - r.top));
        let (mx, my) = position_to_margins(&self.cfg.window.anchor, m.rect, w, h, dropped.0, dropped.1, self.scale);
        self.cfg.window.margin_x = mx;
        self.cfg.window.margin_y = my;
        crate::config::patch_scalar("margin_x", &mx.to_string());
        crate::config::patch_scalar("margin_y", &my.to_string());
        self.watch.sync();
        self.manual_pos = None;
        self.paint();
    }

    fn panel_size(&mut self, fallback: (i32, i32)) -> (i32, i32) {
        let s = self.scale;
        let width_px = render::panel_width(&self.theme, &self.cfg, s);
        let brush = match self.brush.clone() {
            Some(b) => b,
            None => match self.make_brush() {
                Some(b) => b,
                None => return fallback,
            },
        };
        let rt_base: &ID2D1RenderTarget = &self.rt;
        let height_px = render::measure(rt_base, &brush, &self.fonts, &self.theme, &self.snap, &self.cfg, s, width_px);
        (width_px, height_px)
    }
}

impl Drop for App {
    fn drop(&mut self) {
        unsafe {
            if let Some(b) = self.hbmp.take() {
                SelectObject(self.hdc_mem, self.old_obj);
                let _ = DeleteObject(HGDIOBJ(b.0));
            }
            let _ = DeleteDC(self.hdc_mem);
        }
    }
}

/// Files whose modification time is checked every tick.
struct Watch {
    files: Vec<(PathBuf, Option<SystemTime>)>,
}

fn mtime(p: &std::path::Path) -> Option<SystemTime> {
    std::fs::metadata(p).and_then(|m| m.modified()).ok()
}

fn watched_files(cfg: &Config) -> Vec<PathBuf> {
    let mut v = vec![crate::config::config_path()];
    v.extend(Theme::file_for(&cfg.appearance.theme));
    v
}

impl Watch {
    fn new(paths: Vec<PathBuf>) -> Self {
        let mut w = Self { files: paths.into_iter().map(|p| (p, None)).collect() };
        w.sync();
        w
    }

    /// True once per change. Two metadata calls a second cost nothing next to
    /// the sensor reads around them.
    fn changed(&mut self) -> bool {
        let mut changed = false;
        for (p, seen) in &mut self.files {
            let now = mtime(p);
            if now != *seen {
                *seen = now;
                changed = true;
            }
        }
        changed
    }

    /// Accepts the files as they are now, after Vitals itself wrote one.
    fn sync(&mut self) {
        for (p, seen) in &mut self.files {
            *seen = mtime(p);
        }
    }

    /// Makes the next `changed` report a change.
    fn invalidate(&mut self) {
        for (_, seen) in &mut self.files {
            *seen = None;
        }
    }
}

/// Picks the monitor a dragged panel ended up on: the one it overlaps most,
/// or the nearest one if it was dropped past every edge.
fn monitor_index_for_window(window: RECT, monitors: &[MonitorEntry]) -> usize {
    if monitors.is_empty() {
        return 0;
    }
    let mut best = 0usize;
    let mut best_area = 0i64;
    for (i, m) in monitors.iter().enumerate() {
        let overlap_w = (window.right.min(m.rect.right) - window.left.max(m.rect.left)).max(0) as i64;
        let overlap_h = (window.bottom.min(m.rect.bottom) - window.top.max(m.rect.top)).max(0) as i64;
        let area = overlap_w * overlap_h;
        if area > best_area {
            best_area = area;
            best = i;
        }
    }
    if best_area > 0 {
        return best;
    }
    let cx = (window.left as i64 + window.right as i64) / 2;
    let cy = (window.top as i64 + window.bottom as i64) / 2;
    monitors
        .iter()
        .enumerate()
        .min_by_key(|(_, m)| {
            let mx = (m.rect.left as i64 + m.rect.right as i64) / 2;
            let my = (m.rect.top as i64 + m.rect.bottom as i64) / 2;
            let dx = cx - mx;
            let dy = cy - my;
            dx * dx + dy * dy
        })
        .map(|(i, _)| i)
        .unwrap_or(0)
}

/// Converts an unscaled margin in logical pixels to physical pixels.
fn scaled_margin(margin: i32, scale: f32) -> i32 {
    (margin as f32 * scale).round() as i32
}

/// Top-left corner of a panel on `monitor` for `anchor`, where margins are
/// logical pixels scaled by `scale`. For `center`, margins are an offset from
/// the monitor centre.
fn anchor_to_position(
    anchor: &str,
    monitor: RECT,
    width: i32,
    height: i32,
    (margin_x, margin_y): (i32, i32),
    scale: f32,
) -> (i32, i32) {
    let mx = scaled_margin(margin_x, scale);
    let my = scaled_margin(margin_y, scale);
    let center_x = monitor.left + (monitor.right - monitor.left - width) / 2;
    let center_y = monitor.top + (monitor.bottom - monitor.top - height) / 2;
    match anchor {
        "top-left" => (monitor.left + mx, monitor.top + my),
        "bottom-left" => (monitor.left + mx, monitor.bottom - height - my),
        "bottom-right" => (monitor.right - width - mx, monitor.bottom - height - my),
        "center" => (center_x + mx, center_y + my),
        _ => (monitor.right - width - mx, monitor.top + my), // top-right
    }
}

/// Inverse of `anchor_to_position`: the logical margins that put the panel's
/// top-left corner at `(x, y)` on `monitor`.
fn position_to_margins(anchor: &str, monitor: RECT, width: i32, height: i32, x: i32, y: i32, scale: f32) -> (i32, i32) {
    let center_x = monitor.left + (monitor.right - monitor.left - width) / 2;
    let center_y = monitor.top + (monitor.bottom - monitor.top - height) / 2;
    let (mx, my) = match anchor {
        "top-left" => (x - monitor.left, y - monitor.top),
        "bottom-left" => (x - monitor.left, monitor.bottom - height - y),
        "bottom-right" => (monitor.right - width - x, monitor.bottom - height - y),
        "center" => (x - center_x, y - center_y),
        _ => (monitor.right - width - x, y - monitor.top),
    };
    let inv = 1.0 / scale.max(0.1);
    ((mx as f32 * inv).round() as i32, (my as f32 * inv).round() as i32)
}

#[derive(Clone, Copy)]
pub struct MonitorEntry {
    pub rect: RECT,
    pub primary: bool,
    pub dpi: u32,
}

/// Monitors ordered as "1 = primary, then left to right". Raw enumeration order
/// is not stable across driver and layout changes, and this ordering is what a
/// person picking a number in a config file expects.
pub fn enumerate_monitors() -> Vec<MonitorEntry> {
    unsafe extern "system" fn cb(h: HMONITOR, _dc: HDC, _r: *mut RECT, data: LPARAM) -> windows::core::BOOL {
        let list = unsafe { &mut *(data.0 as *mut Vec<MonitorEntry>) };
        let mut mi = MONITORINFOEXW::default();
        mi.monitorInfo.cbSize = std::mem::size_of::<MONITORINFOEXW>() as u32;
        let ok = unsafe { windows::Win32::Graphics::Gdi::GetMonitorInfoW(h, &mut mi as *mut _ as *mut MONITORINFO) };
        if ok.as_bool() {
            let mut dx = 96u32;
            let mut dy = 96u32;
            let _ = unsafe { GetDpiForMonitor(h, MDT_EFFECTIVE_DPI, &mut dx, &mut dy) };
            list.push(MonitorEntry {
                rect: mi.monitorInfo.rcMonitor,
                primary: mi.monitorInfo.dwFlags & 1 != 0, // MONITORINFOF_PRIMARY
                dpi: dx.max(48),
            });
        }
        true.into()
    }

    let mut list: Vec<MonitorEntry> = Vec::new();
    unsafe {
        let _ = windows::Win32::Graphics::Gdi::EnumDisplayMonitors(
            None,
            None,
            Some(cb),
            LPARAM(&mut list as *mut _ as isize),
        );
    }
    list.sort_by_key(|m| (!m.primary, m.rect.left, m.rect.top));
    list
}

/// Returns the window of an instance that is already running, if any.
fn find_running_instance() -> Option<HWND> {
    let hwnd = unsafe { FindWindowW(w!("VitalsOverlayWindow"), None) };
    match hwnd {
        Ok(h) if !h.is_invalid() => Some(h),
        _ => None,
    }
}

fn monitor_dpi_for(hwnd: HWND) -> u32 {
    unsafe {
        let h = MonitorFromWindow(hwnd, MONITOR_DEFAULTTOPRIMARY);
        let mut dx = 96u32;
        let mut dy = 96u32;
        let _ = GetDpiForMonitor(h, MDT_EFFECTIVE_DPI, &mut dx, &mut dy);
        dx.max(48)
    }
}

/// Parses strings like "Win+Alt+O" or "Ctrl+Shift+F12".
fn parse_hotkey(spec: &str) -> Option<(HOT_KEY_MODIFIERS, u32)> {
    let mut mods = HOT_KEY_MODIFIERS(0);
    let mut vk: Option<u32> = None;

    for part in spec.split('+').map(str::trim).filter(|p| !p.is_empty()) {
        match part.to_ascii_lowercase().as_str() {
            "ctrl" | "control" => mods |= MOD_CONTROL,
            "alt" => mods |= MOD_ALT,
            "shift" => mods |= MOD_SHIFT,
            "win" | "super" | "meta" => mods |= MOD_WIN,
            key => {
                let k = key.to_ascii_uppercase();
                let code = if k.len() == 1 {
                    let c = k.as_bytes()[0];
                    match c {
                        b'A'..=b'Z' | b'0'..=b'9' => Some(c as u32),
                        _ => None,
                    }
                } else if let Some(n) = k.strip_prefix('F').and_then(|n| n.parse::<u32>().ok()) {
                    (1..=24).contains(&n).then(|| 0x6F + n) // VK_F1 = 0x70
                } else {
                    None
                };
                vk = code.or(vk);
            }
        }
    }
    // A bare key with no modifier would swallow that key system-wide.
    if mods.0 == 0 { None } else { vk.map(|v| (mods, v)) }
}

unsafe extern "system" fn wndproc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    let ptr = unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) } as *mut App;
    if ptr.is_null() {
        return unsafe { DefWindowProcW(hwnd, msg, wp, lp) };
    }
    let app = unsafe { &mut *ptr };

    match msg {
        WM_TIMER if wp.0 == TIMER_ID => {
            app.tick();
            LRESULT(0)
        }
        WM_HOTKEY if wp.0 as i32 == HOTKEY_ID => {
            let v = !app.visible;
            app.set_visible(v);
            LRESULT(0)
        }
        WM_VITALS_TOGGLE => {
            let v = !app.visible;
            app.set_visible(v);
            LRESULT(0)
        }
        tray::WM_TRAY => {
            let event = (lp.0 as u32) & 0xFFFF;
            match event {
                WM_LBUTTONUP => {
                    let v = !app.visible;
                    app.set_visible(v);
                }
                WM_RBUTTONUP | WM_CONTEXTMENU => {
                    let mut pt = POINT::default();
                    let _ = unsafe { GetCursorPos(&mut pt) };
                    let state = tray::MenuState {
                        visible: app.visible,
                        click_through: app.cfg.window.click_through,
                        autostart: tray::autostart_enabled(),
                        hotkey: if app.hotkey_ok { app.cfg.hotkey.toggle.clone() } else { "hotkey unavailable".into() },
                        monitor: app.cfg.window.monitor,
                        bridge: app.snap.bridge_source.label(),
                    };
                    if let Some(id) = tray::show_menu(hwnd, pt.x, pt.y, &state) {
                        handle_command(app, id);
                    }
                }
                _ => {}
            }
            LRESULT(0)
        }
        WM_NCHITTEST => {
            // With click-through off the whole panel acts as a title bar, so it
            // can be dragged anywhere without a visible caption.
            if app.cfg.window.click_through {
                unsafe { DefWindowProcW(hwnd, msg, wp, lp) }
            } else {
                LRESULT(HTCAPTION as isize)
            }
        }
        WM_ENTERSIZEMOVE => {
            app.dragging = true;
            LRESULT(0)
        }
        WM_EXITSIZEMOVE => {
            app.dragging = false;
            app.save_dragged_position();
            LRESULT(0)
        }
        WM_DEVICECHANGE => {
            // A display adapter arriving or leaving is what a driver install
            // or GPU reset looks like here. The NVML helper still has the old
            // driver's DLL mapped, so it is replaced before it polls again.
            let event = wp.0 as u32;
            if (event == DBT_DEVICEARRIVAL || event == DBT_DEVICEREMOVECOMPLETE) && lp.0 != 0 {
                let hdr = unsafe { &*(lp.0 as *const DEV_BROADCAST_HDR) };
                if hdr.dbch_devicetype == DBT_DEVTYP_DEVICEINTERFACE {
                    let what =
                        if event == DBT_DEVICEARRIVAL { "display adapter arrived" } else { "display adapter removed" };
                    app.sensors.gpu.restart(what);
                }
            }
            LRESULT(1)
        }
        WM_DISPLAYCHANGE => {
            app.refresh_scale();
            app.surface = (0, 0);
            app.paint();
            LRESULT(0)
        }
        WM_DPICHANGED => {
            if app.dragging {
                // While the user drags across monitors, follow the DPI of the
                // monitor under the pointer and keep the panel where it is
                // instead of snapping back to the configured monitor's anchor.
                let dpi = (wp.0 & 0xFFFF) as u32;
                let mut r = RECT::default();
                if unsafe { GetWindowRect(hwnd, &mut r) }.is_ok() {
                    app.manual_pos = Some((r.left, r.top));
                }
                if dpi >= 48 {
                    app.apply_dpi(dpi);
                } else {
                    app.refresh_scale();
                }
            } else {
                app.refresh_scale();
            }
            app.surface = (0, 0);
            app.paint();
            LRESULT(0)
        }
        WM_DESTROY => {
            unsafe {
                let _ = UnregisterHotKey(Some(hwnd), HOTKEY_ID);
                KillTimer(Some(hwnd), TIMER_ID).ok();
            }
            tray::remove(hwnd);
            unsafe {
                SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
                drop(Box::from_raw(ptr));
                PostQuitMessage(0);
            }
            LRESULT(0)
        }
        _ => unsafe { DefWindowProcW(hwnd, msg, wp, lp) },
    }
}

/// Asks for WM_DEVICECHANGE whenever a display adapter interface comes or
/// goes. The registration lives as long as the window, so the handle is never
/// unregistered explicitly.
fn register_adapter_notifications(hwnd: HWND) {
    // GUID_DEVINTERFACE_DISPLAY_ADAPTER
    const DISPLAY_ADAPTER: windows::core::GUID = windows::core::GUID::from_u128(0x5b45201d_f2f2_4f3b_85bb_30ff1f953599);
    let filter = DEV_BROADCAST_DEVICEINTERFACE_W {
        dbcc_size: std::mem::size_of::<DEV_BROADCAST_DEVICEINTERFACE_W>() as u32,
        dbcc_devicetype: DBT_DEVTYP_DEVICEINTERFACE.0,
        dbcc_classguid: DISPLAY_ADAPTER,
        ..Default::default()
    };
    let r = unsafe {
        RegisterDeviceNotificationW(
            windows::Win32::Foundation::HANDLE(hwnd.0),
            &filter as *const _ as *const core::ffi::c_void,
            DEVICE_NOTIFY_WINDOW_HANDLE,
        )
    };
    if let Err(e) = r {
        crate::diag::log(&format!("RegisterDeviceNotification failed: {e}"));
    }
}

fn open_file(path: &std::path::Path) {
    let p: Vec<u16> = path.to_string_lossy().encode_utf16().chain(std::iter::once(0)).collect();
    unsafe {
        windows::Win32::UI::Shell::ShellExecuteW(
            None,
            w!("open"),
            PCWSTR(p.as_ptr()),
            PCWSTR::null(),
            PCWSTR::null(),
            SW_SHOWNORMAL,
        );
    }
}

fn handle_command(app: &mut App, id: usize) {
    match id {
        tray::ID_TOGGLE => {
            let v = !app.visible;
            app.set_visible(v);
        }
        tray::ID_CLICKTHRU => {
            let v = !app.cfg.window.click_through;
            app.set_click_through(v);
        }
        tray::ID_NEXT_MON => app.next_monitor(),
        tray::ID_RELOAD => app.reload_config(),
        tray::ID_OPEN_CFG => open_file(&crate::config::config_path()),
        tray::ID_OPEN_THEME => match Theme::file_for(&app.cfg.appearance.theme) {
            Some(p) => open_file(&p),
            // A built-in theme has no file of its own; config.toml is where
            // it is chosen, and where a file can be named instead.
            None => open_file(&crate::config::config_path()),
        },
        tray::ID_AUTOSTART => {
            let on = !tray::autostart_enabled();
            tray::set_autostart(on);
        }
        tray::ID_EXIT => unsafe {
            let _ = DestroyWindow(app.hwnd);
        },
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const ANCHORS: [&str; 5] = ["top-left", "top-right", "bottom-left", "bottom-right", "center"];
    const SCALES: [f32; 9] = [0.5, 0.75, 1.0, 1.25, 1.5, 1.75, 2.0, 2.5, 3.0];
    const MONITORS: [RECT; 4] = [
        RECT { left: 0, top: 0, right: 1920, bottom: 1080 },
        RECT { left: -1920, top: 0, right: 0, bottom: 1080 },
        RECT { left: -2560, top: -1440, right: -1280, bottom: -720 },
        RECT { left: 1920, top: -200, right: 3840, bottom: 880 },
    ];

    #[test]
    fn anchor_and_margin_math_round_trips_for_all_anchors_scales_and_monitor_origins() {
        let (w, h) = (300, 420);
        let margins = (37, -18);
        for anchor in ANCHORS {
            for scale in SCALES {
                for monitor in MONITORS {
                    let pos = anchor_to_position(anchor, monitor, w, h, margins, scale);
                    let back = position_to_margins(anchor, monitor, w, h, pos.0, pos.1, scale);
                    if scale >= 1.0 {
                        assert_eq!(back, margins, "{anchor} at {scale} on {monitor:?}");
                    } else {
                        // Below 100%, one physical pixel is more than one
                        // logical pixel, so a logical margin can round by 1.
                        assert!(
                            (back.0 - margins.0).abs() <= 1 && (back.1 - margins.1).abs() <= 1,
                            "{anchor} at {scale} on {monitor:?}: {margins:?} -> {back:?}"
                        );
                    }
                    let again = anchor_to_position(anchor, monitor, w, h, back, scale);
                    if scale <= 1.0 {
                        assert_eq!(again, pos, "{anchor} at {scale} on {monitor:?}");
                    } else {
                        assert!(
                            (again.0 - pos.0).abs() <= 1 && (again.1 - pos.1).abs() <= 1,
                            "{anchor} at {scale} on {monitor:?}: {pos:?} -> {again:?}"
                        );
                    }
                }
            }
        }
    }

    #[test]
    fn dropped_pixel_positions_round_trip_through_saved_margins() {
        let (w, h) = (300, 420);
        let positions = [(123, 456), (-1700, 80), (-2500, -1300), (2100, -150), (-1, -1)];
        for anchor in ANCHORS {
            for scale in SCALES {
                for monitor in MONITORS {
                    for (x, y) in positions {
                        let margins = position_to_margins(anchor, monitor, w, h, x, y, scale);
                        let again = anchor_to_position(anchor, monitor, w, h, margins, scale);
                        if scale <= 1.0 {
                            assert_eq!(again, (x, y), "{anchor} at {scale} on {monitor:?}");
                        } else {
                            assert!(
                                (again.0 - x).abs() <= 1 && (again.1 - y).abs() <= 1,
                                "{anchor} at {scale} on {monitor:?}: ({x},{y}) -> {again:?}"
                            );
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn center_margins_are_an_offset_from_the_monitor_centre() {
        let m = RECT { left: -1920, top: 0, right: 0, bottom: 1080 };
        let (x, y) = anchor_to_position("center", m, 300, 200, (10, -20), 2.0);
        assert_eq!((x, y), (-1090, 400));
    }

    #[test]
    fn dropped_window_picks_the_monitor_it_is_on() {
        let monitors = [
            MonitorEntry { rect: RECT { left: 0, top: 0, right: 1920, bottom: 1080 }, primary: true, dpi: 96 },
            MonitorEntry { rect: RECT { left: -1920, top: 0, right: 0, bottom: 1080 }, primary: false, dpi: 144 },
            MonitorEntry {
                rect: RECT { left: -2560, top: -1440, right: -1280, bottom: -720 },
                primary: false,
                dpi: 120,
            },
        ];
        let r = |left, top, w, h| RECT { left, top, right: left + w, bottom: top + h };
        assert_eq!(monitor_index_for_window(r(100, 100, 300, 400), &monitors), 0);
        assert_eq!(monitor_index_for_window(r(-1800, 50, 300, 400), &monitors), 1);
        assert_eq!(monitor_index_for_window(r(-2200, -1000, 300, 400), &monitors), 2);
        // Straddling: the monitor with the larger overlap wins.
        assert_eq!(monitor_index_for_window(r(-250, 100, 300, 400), &monitors), 1);
        assert_eq!(monitor_index_for_window(r(-50, 100, 300, 400), &monitors), 0);
        // Dropped past every edge: nearest monitor by centre.
        assert_eq!(monitor_index_for_window(r(5000, 100, 300, 400), &monitors), 0);
    }
}
