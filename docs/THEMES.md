# Themes

Everything about how the panel looks lives in one TOML file: colours, fonts,
sizes, colour thresholds, how many columns, which sections appear in which
order, and which rows each section shows. Think of it as the panel's
stylesheet.

- The file is `%APPDATA%\Vitals\theme.toml`. Vitals creates it on first run
  with every setting written out and commented.
- Save it and the panel redraws within a second. No restart, no tray click.
- Every key is optional. Leave one out and it keeps its default, so a theme can
  be as short as one line.
- A mistake never blanks the panel. The panel keeps the last theme that worked
  and `%APPDATA%\Vitals\vitals.log` names the problem.

`config.toml` picks the theme:

```toml
[appearance]
theme = "theme.toml"   # a file in %APPDATA%\Vitals\, an absolute path, or a built-in name
```

## Built-in themes

| `theme =` | |
| --- | --- |
| `default` | The dark panel. `theme.toml` starts as a copy of it. |
| `light` | The same layout on a light background. |
| `compact` | Headline numbers and bars only, 230 px wide. |
| `strip` | Every section side by side in one wide bar. |

<p>
  <img src="./themes/default.png" width="220" alt="default theme">
  <img src="./themes/light.png" width="220" alt="light theme">
  <img src="./themes/compact.png" width="170" alt="compact theme">
</p>
<p><img src="./themes/strip.png" width="760" alt="strip theme"></p>

The sources are in [`themes/`](../themes). To start from one, copy it to
`%APPDATA%\Vitals\` under any name and point `[appearance] theme` at it.

## Seeing a theme without the panel

```powershell
Start-Process .\vitals.exe -ArgumentList '--preview', 'panel.png' -Wait
```

This writes `panel.png` using the theme `config.toml` names, with fixed sample
readings, and does not touch a running panel. Options:

| Option | |
| --- | --- |
| `--theme <name or file>` | Render another theme instead. |
| `--scale <n>` | `2` gives a sharp image for screenshots. |
| `--all` | Show every section, including ones `[panels]` switches off. |

From a terminal it prints `wrote panel.png (300x589)` or what is wrong with the
theme, and exits with 0 on success, 1 when the theme or the drawing fails, and
2 for bad options. Unlike the panel, the preview does not fall back to the
default theme when yours is broken: it fails and says why.

## Reference

Colours are CSS hex: `#RGB`, `#RGBA`, `#RRGGBB` or `#RRGGBBAA` (alpha last), or
`transparent`. Lengths and font sizes are logical pixels; Windows display
scaling and `[window] scale` in `config.toml` are applied on top.

### `[font]`

| Key | Default | |
| --- | --- | --- |
| `family` | `"Segoe UI"` | Any installed font. An unknown name falls back to the system font. |
| `title` | `12.0` | Section titles. |
| `hero` | `26.0` | The big percentage and temperature. |
| `body` | `12.5` | Detail rows. |
| `small` | `11.0` | Captions under the per-core bars. |
| `title_weight` | `600` | 100 thin, 400 regular, 600 semibold, 700 bold, 900 black. |
| `hero_weight` | `400` | |
| `body_weight` | `400` | Also used for `small`. |

### `[colors]`

| Key | Default | Used for |
| --- | --- | --- |
| `background` | `#10131A` | The panel. Keep it opaque and use `[window] opacity` in `config.toml` for translucency. |
| `border` | `#FFFFFF1A` | The outline. |
| `divider` | `#FFFFFF0F` | Hairlines between sections and columns. |
| `text` | `#E9ECF4` | Values in detail rows. |
| `heading` | `#8A92A6` | Section titles and model names. |
| `label` | `#6B7488` | Row labels, captions, and the dash shown for a missing reading. |
| `track` | `#FFFFFF14` | The empty part of every bar. |
| `good` | `#4ADE80` | Load and temperature scale, low end. |
| `warn` | `#FBBF24` | Middle. |
| `hot` | `#F87171` | Top. |

### `[metrics]`

| Key | Default | |
| --- | --- | --- |
| `padding` | `12` | Inside the panel's edge. |
| `corner_radius` | `10` | `0` for square corners. |
| `border_width` | `1` | `0` for no outline. |
| `section_gap` | `8` | Above and below each divider. |
| `header_height` | `17` | Section title row. |
| `hero_height` | `33` | The big-number row. |
| `row_height` | `18` | Detail rows. |
| `bar_height` | `8` | Load bars. |
| `thin_bar_height` | `4` | The VRAM bar. |
| `core_bar_height` | `20` | Per-thread bars. |
| `column_gap` | `16` | Between columns. |
| `accent_width` | `3` | The coloured tab before each title. `0` hides it. |

### `[thresholds]`

Three points per scale: below the first a reading is `good`, it blends to
`warn` by the second and to `hot` by the third. The numbers must go up.

| Key | Default | |
| --- | --- | --- |
| `load` | `[55, 80, 100]` | Percentages: CPU, GPU, memory, disk activity, core bars. |
| `temp` | `[60, 80, 95]` | CPU and GPU, °C. |
| `drive_temp` | `[50, 65, 80]` | NVMe drives and the mainboard, °C. |

### `[layout]`

| Key | Default | |
| --- | --- | --- |
| `columns` | `1` | Sections are dealt into columns left to right, in order. Columns nobody fills are dropped. |
| `width` | unset | Panel width. Unset uses `[window] width` from `config.toml`. Set it when a layout needs a particular width, as `strip` does. |
| `dividers` | `true` | Hairlines between sections and columns. |

### `[[section]]`

Each `[[section]]` block is one section, and the blocks are drawn in file
order. Listing any section replaces the default list, so list every section
you want. A theme with no `[[section]]` blocks keeps the default five.

| Key | | |
| --- | --- | --- |
| `kind` | required | `cpu`, `gpu`, `memory`, `storage` (or `disk`), `network` |
| `title` | `CPU`, `GPU`, `MEMORY`, `STORAGE`, `NETWORK` | Any text. |
| `accent` | per kind | Title tab; the VRAM bar; the network download value. |
| `accent2` | `#60A5FA` for network, else `accent` | The network upload value. |
| `show` | per kind, see below | Rows, top to bottom. |
| `column` | unset | 1-based column, to place sections by hand in a multi-column layout. |

Rows each kind can show (the default `show` is in bold):

| Kind | Rows |
| --- | --- |
| `cpu` | `name`, **`headline`**, **`bar`**, **`cores`**, **`clock`**, **`temp_hint`**, **`board`**, `gap` |
| `gpu` | `name`, **`headline`**, **`bar`**, **`vram`**, **`vram_bar`**, **`clock`**, **`power`**, **`fan`**, `gap` |
| `memory` | **`headline`**, **`bar`**, `used`, `gap` |
| `storage` | **`headline`**, **`bar`**, **`drives`**, `gap` |
| `network` | **`down`**, **`up`**, `gap` |

| Row | Shows |
| --- | --- |
| `name` | The CPU or GPU model, shortened ("AMD Ryzen 7 7800X3D"). |
| `headline` | Load in large type, with the temperature on the right where there is a sensor. Storage shows the hottest drive. |
| `bar` | Load bar. |
| `cores` | One bar per thread, split into P- and E-cores on hybrid CPUs. Only while `[panels] cpu_cores = true`. |
| `clock` | Current clock. |
| `temp_hint` | "no sensor source", only while the CPU temperature is missing. |
| `board` | Mainboard temperature, when the sensor bridge supplies one. |
| `vram`, `vram_bar` | VRAM in use, as text and as a thin bar. |
| `power` | Watts against the limit (NVIDIA), or percent of the limit (other GPUs, where the driver reports it). |
| `fan` | Percent (NVIDIA) or RPM (other GPUs, where the driver reports it). |
| `used` | Memory in use against the total. |
| `drives` | One row per drive with its temperature, when there is more than one. |
| `down`, `up` | Network throughput. |
| `gap` | Empty space. |

A row with nothing to show (no temperature sensor, a single drive, a GPU that
reports no fan) takes no space, so one theme fits every machine. `[panels]` in
`config.toml` still switches whole sections on and off.

## Recipes

A bigger, bolder panel for a monitor across the room:

```toml
[font]
hero = 34.0
hero_weight = 600

[metrics]
hero_height = 42

[layout]
width = 360
```

GPU first, with its name, and no storage section:

```toml
[[section]]
kind = "gpu"
show = ["name", "headline", "bar", "vram", "power"]

[[section]]
kind = "cpu"
show = ["headline", "bar", "clock"]

[[section]]
kind = "memory"
show = ["headline", "bar", "used"]
```

Two columns, CPU and memory on the left, GPU on the right:

```toml
[layout]
columns = 2
width = 520

[[section]]
kind = "cpu"
column = 1

[[section]]
kind = "memory"
column = 1

[[section]]
kind = "gpu"
column = 2
```

Monochrome, where only the hot end of the scale has colour:

```toml
[colors]
good = "#C8CCD4"
warn = "#C8CCD4"
hot  = "#F87171"

[thresholds]
load = [70, 90, 100]
```

## For AI agents

To restyle the panel on someone's behalf:

1. Edit `%APPDATA%\Vitals\theme.toml` (or the file `[appearance] theme` in
   `%APPDATA%\Vitals\config.toml` names). Use only the keys and row names
   above; unknown keys are rejected on purpose, so typos surface.
2. Render it: `Start-Process .\vitals.exe -ArgumentList '--preview','preview.png','--all' -Wait`,
   then look at `preview.png`. A non-zero exit and the printed message mean
   the theme did not load.
3. The running panel picks up the saved file by itself. If the change does
   not appear, the last lines of `%APPDATA%\Vitals\vitals.log` say why.
