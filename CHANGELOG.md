# Changelog

All notable changes to this project are documented here.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.1.0/),
and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [Unreleased]

## [0.2.1] - 2026-12-22

### Fixed

- `[bridge] source` and `lhm_url` now take effect when `config.toml` is saved,
  like the rest of the config, instead of only at startup. The old bridge
  worker is stopped and its last reading cleared, so the panel never keeps
  showing a reading from the previous source.
- Dragging the panel onto another monitor saves that monitor as
  `[window] monitor`, switches to its DPI and recomputes the margins for the
  new scale, so the panel stays where it was dropped after the repaint and
  after a restart. A DPI change while dragging no longer snaps the panel back
  to the old monitor.
- A panel anchored to the centre no longer snaps back to the middle when it is
  dragged. Dragging it switches `anchor` to `top-left` with matching margins.
- Out-of-range values in `config.toml` are clamped when it is read: `scale`
  to 0.25–8 (and NaN to 1), NaN `opacity` to 1, `width` to at most 4000, and
  `interval_ms` to at most `u32::MAX`. A `scale = 0`, negative or NaN no
  longer stops the overlay from starting. Unknown keys are still ignored
  rather than resetting the rest of the file.

## [0.2.0] - 2026-11-29

Any GPU, and a theme file for the look and layout.

### Added

- AMD, Intel and any other GPU with a current driver. The GPU helper lists the
  hardware GPUs through DXGI and reads the one with the most VRAM, or the one
  `[gpu] adapter` names, through WDDM: the statistics Windows keeps for every
  GPU and Task Manager shows. That gives load, VRAM, and where the driver
  reports them, temperature, clock, power as a share of the limit and fan RPM.
  NVIDIA cards are still read through NVML, for watts against the board limit.
  `[gpu] source` picks `auto`, `nvml`, `wddm` or `none`.
- `%APPDATA%\Vitals\theme.toml`: colours, fonts, sizes, colour thresholds,
  columns, and the order and rows of every section. Every key is optional.
  Built-in themes `default`, `light`, `compact` and `strip`, picked with
  `[appearance] theme`. Reference in [docs/THEMES.md](./docs/THEMES.md).
- `vitals.exe --preview out.png` renders the panel to a PNG with sample
  readings, for checking a theme without the overlay.
- Optional `name` rows for the CPU and GPU model, and a `used` row for memory.
- GPU temperature from HWiNFO or LibreHardwareMonitor when the GPU driver does
  not report one.
- **Edit theme file** in the tray menu.

### Changed

- `config.toml` and the theme reload as soon as they are saved. A file caught
  half-written, or with a mistake in it, leaves the last good settings in
  place and is logged once.
- No GPU helper runs while the GPU section is switched off.
- The GPU section's status row reads `gpu restarting` rather than
  `nvidia restarting`.

### Fixed

- A drive model name with non-ASCII characters near the cut-off could panic
  while being shortened.

## [0.1.0] - 2026-11-07

First public release. `vitals.exe` is a single unsigned x64 binary: download
it, run it, and pick **Start with Windows** from the tray menu if you want it
always up.

### Added

- A topmost, click-through hardware panel on the monitor of your choice,
  toggled with `Win+Alt+O`. It shows CPU load, clock and package temperature,
  NVIDIA GPU load, temperature, VRAM, clock, power and fan, memory load, and
  storage activity with the temperature of every NVMe drive.
- CPU package and mainboard temperatures read from HWiNFO shared memory or
  the LibreHardwareMonitor web server, so Vitals itself ships no kernel driver.
- Optional per-thread P-core/E-core bars and network throughput rows.
- `%APPDATA%\Vitals\config.toml`, reloadable from the tray without a restart.
- `%APPDATA%\Vitals\vitals.log`, capped at 64 KB, which records every GPU
  helper restart and why it happened, and why a `config.toml` was rejected.

### Fixed

- NVIDIA driver updates no longer take the panel down. Before this release
  the overlay called NVML in-process, and every driver update crashed it with
  an access violation inside `nvml.dll` a few seconds after the install
  finished: the old library stayed loaded while the driver underneath it was
  replaced. NVML now runs in a child process (`vitals.exe --gpu-helper`) that
  the panel supervises and restarts, and a display-adapter change restarts it
  on purpose. The GPU section reads `nvidia restarting` for a moment instead of
  the whole panel disappearing.

[Unreleased]: https://github.com/BBareth/vitals/compare/v0.2.1...HEAD
[0.2.1]: https://github.com/BBareth/vitals/compare/v0.2.0...v0.2.1
[0.2.0]: https://github.com/BBareth/vitals/compare/v0.1.0...v0.2.0
[0.1.0]: https://github.com/BBareth/vitals/releases/tag/v0.1.0
