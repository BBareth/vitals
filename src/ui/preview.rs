//! `vitals.exe --preview panel.png` draws the panel into an image file
//! instead of onto the screen, with fixed sample readings. It is the quick way
//! to see a theme while editing it, for a person or for an agent that can look
//! at images, and it is how the screenshots in the README are made.
//!
//! The drawing code is the same one the overlay uses; only the target differs
//! (a WIC bitmap instead of the window's DIB).

use std::path::PathBuf;

use windows::Win32::Foundation::GENERIC_WRITE;
use windows::Win32::Graphics::Direct2D::Common::{D2D1_ALPHA_MODE_PREMULTIPLIED, D2D1_COLOR_F, D2D1_PIXEL_FORMAT};
use windows::Win32::Graphics::Direct2D::{
    D2D1_FACTORY_TYPE_SINGLE_THREADED, D2D1_FEATURE_LEVEL_DEFAULT, D2D1_RENDER_TARGET_PROPERTIES,
    D2D1_RENDER_TARGET_TYPE_SOFTWARE, D2D1_RENDER_TARGET_USAGE_NONE, D2D1CreateFactory, ID2D1Factory,
    ID2D1RenderTarget,
};
use windows::Win32::Graphics::DirectWrite::{DWRITE_FACTORY_TYPE_SHARED, DWriteCreateFactory, IDWriteFactory};
use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_B8G8R8A8_UNORM;
use windows::Win32::Graphics::Imaging::{
    CLSID_WICImagingFactory, GUID_ContainerFormatPng, GUID_WICPixelFormat32bppPBGRA, IWICBitmap, IWICImagingFactory,
    WICBitmapCacheOnLoad, WICBitmapEncoderNoCache,
};
use windows::Win32::System::Com::{CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx};
use windows::core::HSTRING;

use super::render::{self, Fonts};
use super::theme::Theme;
use crate::config::Config;
use crate::sensors::Snapshot;

pub const ARG: &str = "--preview";

const USAGE: &str = "usage: vitals.exe --preview <out.png> [--theme <name or file>] [--scale <n>] [--all]

  --theme  a built-in theme (default, light, compact, strip) or a theme file;
           without it, the theme config.toml names
  --scale  size multiplier, e.g. 2 for a sharp screenshot (default 1)
  --all    show every section, even ones [panels] in config.toml turns off";

struct Opts {
    out: PathBuf,
    theme: Option<String>,
    scale: f32,
    all: bool,
}

fn parse(args: &[String]) -> Result<Opts, String> {
    let mut out = None;
    let mut theme = None;
    let mut scale = 1.0f32;
    let mut all = false;
    let mut it = args.iter();
    while let Some(a) = it.next() {
        match a.as_str() {
            "--theme" => theme = Some(it.next().ok_or("--theme needs a value")?.clone()),
            "--scale" => {
                let v = it.next().ok_or("--scale needs a value")?;
                scale = v.parse().map_err(|_| format!("--scale: `{v}` is not a number"))?;
                if !(0.25..=8.0).contains(&scale) {
                    return Err("--scale must be between 0.25 and 8".into());
                }
            }
            "--all" => all = true,
            s if s.starts_with("--") => return Err(format!("unknown option {s}")),
            s if out.is_none() => out = Some(PathBuf::from(s)),
            s => return Err(format!("unexpected argument {s}")),
        }
    }
    let out = out.ok_or("no output file given")?;
    Ok(Opts { out, theme, scale, all })
}

/// Entry point; returns the process exit code.
pub fn main(args: &[String]) -> i32 {
    attach_console();
    let opts = match parse(args) {
        Ok(o) => o,
        Err(e) => {
            say(&format!("vitals --preview: {e}\n\n{USAGE}"));
            return 2;
        }
    };
    match render_png(&opts) {
        Ok((w, h)) => {
            say(&format!("wrote {} ({w}x{h})", opts.out.display()));
            0
        }
        Err(e) => {
            say(&format!("vitals --preview: {e}"));
            1
        }
    }
}

/// Release builds have no console of their own. Borrowing the parent's lets
/// a terminal show the result; when stdout is redirected it goes there anyway.
fn attach_console() {
    unsafe {
        let _ = windows::Win32::System::Console::AttachConsole(windows::Win32::System::Console::ATTACH_PARENT_PROCESS);
    }
}

fn say(msg: &str) {
    use std::io::Write;
    let mut out = std::io::stdout();
    let _ = writeln!(out, "{msg}");
    let _ = out.flush();
}

fn load_theme(name: &str) -> Result<Theme, String> {
    match Theme::file_for(name) {
        // Strict here, unlike the overlay: a preview exists to show what is
        // wrong, not to quietly fall back to the default.
        Some(p) if p.exists() => Theme::try_load_file(&p),
        Some(p) if p.file_name().is_some_and(|f| f == "theme.toml") => Ok(Theme::load(name).0),
        Some(p) => Err(format!("theme file {} not found", p.display())),
        None => {
            let (t, warn) = Theme::load(name);
            warn.map_or(Ok(t), Err)
        }
    }
}

/// Turns a COM failure into a message that says which step failed.
fn e(what: &'static str) -> impl Fn(windows::core::Error) -> String {
    move |err| format!("{what}: {err}")
}

fn render_png(o: &Opts) -> Result<(u32, u32), String> {
    let (mut cfg, _) = Config::load();
    if o.all {
        let p = &mut cfg.panels;
        (p.cpu, p.cpu_cores, p.gpu, p.memory, p.disk, p.network) = (true, true, true, true, true, true);
        cfg.gpu.source = "auto".into();
    }
    let theme = load_theme(o.theme.as_deref().unwrap_or(&cfg.appearance.theme))?;
    let snap = Snapshot::sample();
    // Config::load clamps [window] scale to the same range --scale accepts.
    let s = o.scale * cfg.window.scale;

    unsafe {
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
        let d2d: ID2D1Factory = D2D1CreateFactory(D2D1_FACTORY_TYPE_SINGLE_THREADED, None).map_err(e("Direct2D"))?;
        let dwrite: IDWriteFactory = DWriteCreateFactory(DWRITE_FACTORY_TYPE_SHARED).map_err(e("DirectWrite"))?;
        let wic: IWICImagingFactory =
            CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER).map_err(e("WIC"))?;
        let fonts = Fonts::new(&dwrite, &theme, s).map_err(e("fonts"))?;

        let props = D2D1_RENDER_TARGET_PROPERTIES {
            r#type: D2D1_RENDER_TARGET_TYPE_SOFTWARE,
            pixelFormat: D2D1_PIXEL_FORMAT {
                format: DXGI_FORMAT_B8G8R8A8_UNORM,
                alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED,
            },
            // 96 for the same reason as the overlay: the layout scales itself.
            dpiX: 96.0,
            dpiY: 96.0,
            usage: D2D1_RENDER_TARGET_USAGE_NONE,
            minLevel: D2D1_FEATURE_LEVEL_DEFAULT,
        };
        let target = |w: u32, h: u32| -> Result<(IWICBitmap, ID2D1RenderTarget), String> {
            let bmp =
                wic.CreateBitmap(w, h, &GUID_WICPixelFormat32bppPBGRA, WICBitmapCacheOnLoad).map_err(e("bitmap"))?;
            let rt = d2d.CreateWicBitmapRenderTarget(&bmp, &props).map_err(e("render target"))?;
            Ok((bmp, rt))
        };

        let width = render::panel_width(&theme, &cfg, s);
        // Measuring needs a target to make a brush on, but draws nothing.
        let (_, probe) = target(1, 1)?;
        let brush =
            probe.CreateSolidColorBrush(&D2D1_COLOR_F { r: 1.0, g: 1.0, b: 1.0, a: 1.0 }, None).map_err(e("brush"))?;
        let height = render::measure(&probe, &brush, &fonts, &theme, &snap, &cfg, s, width);

        let (bmp, rt) = target(width as u32, height as u32)?;
        let brush =
            rt.CreateSolidColorBrush(&D2D1_COLOR_F { r: 1.0, g: 1.0, b: 1.0, a: 1.0 }, None).map_err(e("brush"))?;
        rt.BeginDraw();
        render::paint_panel(&rt, &brush, &fonts, &theme, &snap, &cfg, s, width, height);
        rt.EndDraw(None, None).map_err(e("drawing"))?;

        let stream = wic.CreateStream().map_err(e("stream"))?;
        stream
            .InitializeFromFilename(&HSTRING::from(o.out.as_os_str()), GENERIC_WRITE.0)
            .map_err(|err| format!("cannot write {}: {err}", o.out.display()))?;
        let encoder = wic.CreateEncoder(&GUID_ContainerFormatPng, std::ptr::null()).map_err(e("PNG encoder"))?;
        encoder.Initialize(&stream, WICBitmapEncoderNoCache).map_err(e("PNG encoder"))?;
        let mut frame = None;
        let mut options = None;
        encoder.CreateNewFrame(&mut frame, &mut options).map_err(e("PNG frame"))?;
        let frame = frame.ok_or("PNG frame missing")?;
        frame.Initialize(options.as_ref()).map_err(e("PNG frame"))?;
        frame.SetSize(width as u32, height as u32).map_err(e("PNG frame"))?;
        // PNG stores straight alpha; WriteSource converts from the
        // premultiplied bitmap to whatever format the encoder settles on.
        let mut format = GUID_WICPixelFormat32bppPBGRA;
        frame.SetPixelFormat(&mut format).map_err(e("PNG format"))?;
        frame.WriteSource(&bmp, std::ptr::null()).map_err(e("PNG pixels"))?;
        frame.Commit().map_err(e("PNG frame"))?;
        encoder.Commit().map_err(e("PNG file"))?;

        Ok((width as u32, height as u32))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(s: &str) -> Vec<String> {
        s.split_whitespace().map(String::from).collect()
    }

    #[test]
    fn parses_the_options() {
        let o = parse(&args("out.png --theme light --scale 2 --all")).unwrap();
        assert_eq!(o.out, PathBuf::from("out.png"));
        assert_eq!(o.theme.as_deref(), Some("light"));
        assert_eq!(o.scale, 2.0);
        assert!(o.all);
    }

    #[test]
    fn rejects_bad_options() {
        assert!(parse(&args("")).is_err());
        assert!(parse(&args("a.png b.png")).is_err());
        assert!(parse(&args("a.png --scale big")).is_err());
        assert!(parse(&args("a.png --scale 20")).is_err());
        assert!(parse(&args("a.png --theme")).is_err());
        assert!(parse(&args("a.png --wat")).is_err());
    }
}
