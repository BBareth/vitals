//! User configuration, persisted as TOML in %APPDATA%\Vitals\config.toml.

use serde::{Deserialize, Serialize};
use std::path::PathBuf;

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
#[derive(Default)]
pub struct Config {
    pub window: WindowCfg,
    pub hotkey: HotkeyCfg,
    pub update: UpdateCfg,
    pub panels: PanelCfg,
    pub gpu: GpuCfg,
    pub bridge: BridgeCfg,
    pub appearance: AppearanceCfg,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct WindowCfg {
    /// 1 = primary, 2 = second monitor, and so on (in Windows' enumeration order).
    pub monitor: u32,
    /// top-left | top-right | bottom-left | bottom-right | center
    pub anchor: String,
    pub margin_x: i32,
    pub margin_y: i32,
    pub width: u32,
    pub opacity: f32,
    /// When true the panel ignores the mouse entirely; clicks land on whatever is beneath.
    pub click_through: bool,
    pub start_hidden: bool,
    /// Extra multiplier applied on top of the monitor's own DPI scaling.
    pub scale: f32,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct HotkeyCfg {
    /// Modifiers joined with '+', e.g. "Win+Alt+O", "Ctrl+Shift+F12".
    pub toggle: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct UpdateCfg {
    pub interval_ms: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct PanelCfg {
    pub cpu: bool,
    pub cpu_cores: bool,
    pub gpu: bool,
    pub memory: bool,
    pub disk: bool,
    pub network: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct GpuCfg {
    /// auto | nvml | wddm | none
    pub source: String,
    /// Empty picks the GPU with the most dedicated memory; otherwise a 1-based
    /// position in the adapter list or part of the adapter's name.
    pub adapter: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct AppearanceCfg {
    /// A theme file in the config folder (or an absolute path), or the name of
    /// a built-in theme.
    pub theme: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct BridgeCfg {
    /// auto | none | hwinfo | lhm  -- optional source for CPU package temperature.
    pub source: String,
    pub lhm_url: String,
}

impl Default for WindowCfg {
    fn default() -> Self {
        Self {
            monitor: 2,
            anchor: "top-right".into(),
            margin_x: 24,
            margin_y: 24,
            width: 300,
            opacity: 1.0,
            click_through: true,
            start_hidden: false,
            scale: 1.0,
        }
    }
}

impl Default for HotkeyCfg {
    fn default() -> Self {
        // Win+Alt+G is taken by Game Bar's "record that"; Win+Alt+O is free.
        Self { toggle: "Win+Alt+O".into() }
    }
}

impl Default for UpdateCfg {
    fn default() -> Self {
        Self { interval_ms: 1000 }
    }
}

impl Default for PanelCfg {
    fn default() -> Self {
        // Core bars and the network rows are off by default to keep the
        // panel compact; both are one flag away.
        Self { cpu: true, cpu_cores: false, gpu: true, memory: true, disk: true, network: false }
    }
}

impl Default for GpuCfg {
    fn default() -> Self {
        Self { source: "auto".into(), adapter: String::new() }
    }
}

impl Default for AppearanceCfg {
    fn default() -> Self {
        Self { theme: "theme.toml".into() }
    }
}

impl Default for BridgeCfg {
    fn default() -> Self {
        Self { source: "auto".into(), lhm_url: "http://127.0.0.1:8085/data.json".into() }
    }
}

pub fn config_dir() -> PathBuf {
    let base = std::env::var("APPDATA").unwrap_or_else(|_| ".".into());
    PathBuf::from(base).join("Vitals")
}

pub fn config_path() -> PathBuf {
    config_dir().join("config.toml")
}

impl Config {
    /// Loads the config, writing a commented default file if none exists yet.
    /// A malformed file is never overwritten -- we fall back to defaults and say so.
    pub fn load() -> (Self, Option<String>) {
        let path = config_path();
        if !path.exists() {
            let cfg = Config::default().sanitized();
            let _ = std::fs::create_dir_all(config_dir());
            let _ = std::fs::write(&path, DEFAULT_TOML);
            return (cfg, None);
        }
        match Self::try_load() {
            Ok(cfg) => (cfg, None),
            Err(e) => (Config::default().sanitized(), Some(format!("{e}; using defaults"))),
        }
    }

    /// Reads the file without falling back, for reloads: a file caught half
    /// saved by an editor should leave the running settings alone.
    pub fn try_load() -> Result<Self, String> {
        let text = std::fs::read_to_string(config_path()).map_err(|e| format!("could not read config.toml ({e})"))?;
        let cfg = toml::from_str::<Config>(&text).map_err(|e| format!("config.toml is invalid ({e})"))?;
        Ok(cfg.sanitized())
    }

    /// Clamps values that would otherwise stop the panel from starting or
    /// drawing. Startup, reloads and `--preview` all read the file through
    /// this, so they see the same bounds.
    fn sanitized(mut self) -> Self {
        // A zero, negative or NaN scale reaches DirectWrite's CreateTextFormat
        // and can stop the overlay starting at all; match --scale's range.
        self.window.scale = clamp_finite(self.window.scale, 0.25, 8.0, 1.0);
        // The overlay already clamps finite opacity to 0.05..=1.0 when
        // painting, but f32::clamp passes NaN through, which casts to alpha
        // 0 and hides the panel.
        if self.window.opacity.is_nan() {
            self.window.opacity = 1.0;
        }
        // panel_width() already floors zero and small widths at 120 px; cap
        // the upper end at the bound theme.layout.width enforces so a typo
        // cannot ask WIC or CreateDIBSection for a gigapixel bitmap.
        self.window.width = self.window.width.min(4000);
        // The minimum is enforced where SetTimer and GpuReader use the value,
        // but anything above u32::MAX truncates in SetTimer and can overflow
        // the GPU reader's stale-timeout multiplication.
        self.update.interval_ms = self.update.interval_ms.min(u32::MAX as u64);
        self
    }
}

/// `f32::clamp` lets NaN through; use the fallback for NaN and clamp the rest,
/// including infinities.
fn clamp_finite(v: f32, min: f32, max: f32, fallback: f32) -> f32 {
    if v.is_nan() { fallback } else { v.clamp(min, max) }
}

/// Rewrites a single `key = value` line in place.
///
/// The config file is meant to be read and edited by hand, so re-serialising
/// the whole struct (which would discard every comment) is not acceptable for
/// the small settings the tray menu can change.
pub fn patch_scalar(key: &str, value: &str) {
    let path = config_path();
    let Ok(text) = std::fs::read_to_string(&path) else {
        return;
    };
    let mut changed = false;
    let out: Vec<String> = text
        .lines()
        .map(|line| {
            if changed {
                return line.to_string();
            }
            let trimmed = line.trim_start();
            let Some(rest) = trimmed.strip_prefix(key) else {
                return line.to_string();
            };
            // Guard against `margin_x` matching a hypothetical `margin_xy`.
            if !rest.trim_start().starts_with('=') {
                return line.to_string();
            }
            changed = true;
            let indent = &line[..line.len() - trimmed.len()];
            match line.split_once('#') {
                Some((_, comment)) => format!("{indent}{key} = {value}  #{comment}"),
                None => format!("{indent}{key} = {value}"),
            }
        })
        .collect();

    if changed {
        let _ = std::fs::write(&path, out.join("\r\n") + "\r\n");
    }
}

pub const DEFAULT_TOML: &str = r#"# Vitals - configuration
# Changes apply as soon as you save this file; no restart needed.

[window]
monitor       = 2            # 1 = primary display, 2 = second, ...
anchor        = "top-right"  # top-left | top-right | bottom-left | bottom-right | center
margin_x      = 24           # inset from the edge; for center, offset from the middle
margin_y      = 24
width         = 300          # logical pixels; scaled by the monitor's DPI
opacity       = 1.0          # lower for a translucent panel; text bleeds through below ~0.95
click_through = true         # false lets you drag the panel with the mouse
start_hidden  = false
scale         = 1.0          # extra size multiplier on top of DPI scaling (0.25 to 8)

[hotkey]
toggle = "Win+Alt+O"         # show/hide, like Win+G for the Game Bar

[update]
interval_ms = 1000

[panels]
cpu       = true
cpu_cores = false            # per-thread P/E core bars; adds about 35px
gpu       = true
memory    = true
disk      = true
network   = false            # down/up throughput rows

[gpu]
# auto - NVML for an NVIDIA card, WDDM (works with any GPU) for everything else
# nvml - NVIDIA only: adds watts against the board limit
# wddm - any GPU (AMD, Intel, NVIDIA), the same data Task Manager shows
# none - no GPU readings at all
source  = "auto"
adapter = ""                 # empty = the GPU with the most VRAM; or "2", or part of a name like "Radeon"

[appearance]
# Colours, fonts, sizes and the order and contents of every section live in a
# theme file. Edit theme.toml (it reloads as soon as you save), or name a
# built-in: "default", "light", "compact", "strip".
theme = "theme.toml"

[bridge]
# CPU package temperature needs kernel-level MSR access, which Vitals
# deliberately does not ship a driver for. If you run HWiNFO or
# LibreHardwareMonitor, Vitals will read the temperature from it.
#   auto   - try HWiNFO shared memory, then LibreHardwareMonitor
#   none   - never look; CPU temp shows as a dash
#   hwinfo - HWiNFO only (enable Settings > Shared Memory Support)
#   lhm    - LibreHardwareMonitor only (enable Options > Remote Web Server)
source  = "auto"
lhm_url = "http://127.0.0.1:8085/data.json"
"#;

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(text: &str) -> Config {
        toml::from_str::<Config>(text).expect("valid TOML").sanitized()
    }

    #[test]
    fn scale_is_clamped_to_the_supported_range() {
        assert_eq!(parse("[window]\nscale = 0.0").window.scale, 0.25);
        assert_eq!(parse("[window]\nscale = -2.0").window.scale, 0.25);
        assert_eq!(parse("[window]\nscale = nan").window.scale, 1.0);
        assert_eq!(parse("[window]\nscale = inf").window.scale, 8.0);
        assert_eq!(parse("[window]\nscale = 100.0").window.scale, 8.0);
        assert_eq!(parse("[window]\nscale = 1.5").window.scale, 1.5);
    }

    #[test]
    fn other_broken_values_are_guarded() {
        let cfg = parse("[window]\nopacity = nan\nwidth = 1000000\n[update]\ninterval_ms = 18446744073709551615");
        assert_eq!(cfg.window.opacity, 1.0);
        assert_eq!(cfg.window.width, 4000);
        assert_eq!(cfg.update.interval_ms, u32::MAX as u64);

        // Opacity's normal range and the width floor are already guarded at
        // their use sites (paint and panel_width), so they pass through here.
        let cfg = parse("[window]\nopacity = -1.0\nwidth = 0");
        assert_eq!(cfg.window.opacity, -1.0);
        assert_eq!(cfg.window.width, 0);
    }

    #[test]
    fn unknown_keys_are_ignored_without_resetting_the_config() {
        // deny_unknown_fields would reject the whole file and lose every
        // other setting at startup.
        let cfg = parse("typo_key = 1\n[window]\nscale = 0.0\nopacity = 0.5\nnot_a_window_key = true");
        assert_eq!(cfg.window.scale, 0.25);
        assert_eq!(cfg.window.opacity, 0.5);
        assert_eq!(cfg.window.width, WindowCfg::default().width);
    }
}
