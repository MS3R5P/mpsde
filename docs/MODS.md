# MPSDE mods

A mod is a custom screen for one project: plots, gauges, numbers, bit flags, tables and buttons,
fed directly by the debugger. Mods live in the project's mods folder (`mpsde-mods/` next to the
`.mpsde` file, or the folder set by `mods = "..."` in the `.mpsde`). Each mod is one folder:

```
mpsde-mods/
  motor/
    mod.toml      # what to read and where to show it
    view.rhai     # the script that builds the screen
```

MPSDE reloads a mod as soon as one of its files is saved, so edit and look.

## mod.toml

```toml
name = "Motor"                     # tab or window title
description = "speed, current and state"
place = "tab"                      # where it shows the first time: "tab" (bottom panel) or "window"
watch = ["motor", "uptime_ms"]     # what to read from the target
live = true                        # also read while the target runs (needs Live on)
script = "view.rhai"               # optional, this is the default
```

Every mod has a checkbox in the **Mods** menu: only checked mods show, and a hidden mod reads
nothing from the target. **Pop out** and **Dock** in a mod's header move it between a tab and
its own window. MPSDE remembers both per project, so `place` only matters the first time.

`watch` takes the same expressions as the Watches pane: globals and statics (`uptime_ms`),
whole structs (`motor`), fields (`motor.speed_rpm`) and array elements
(`buf[3]`). Watching a struct makes every field available, nested fields included. Globals and
statics are read straight from memory with the ELF's types; other expressions go through MDB's
`Print`.

Values are read on every halt (breakpoint, step, Halt). With `live = true` and the **Live**
switch on (in the mod's header or in Watches), they are also read every 500 ms while the target
runs. That briefly halts the CPU for each read; timers and peripherals keep running.

## view.rhai

The script is [Rhai](https://rhai.rs/book/) (a small scripting language, close to Rust and
JavaScript). It runs from top to bottom every time new values arrive, and each widget function
it calls adds that widget to the screen, in order. Loops, `if`, `let`, functions and math work
as usual. A script that runs too long is stopped and its error is shown.

### Reading values

Paths are C expressions: `motor.speed_rpm`, `cfg.uart[2].baud`, `buf[3]`.
A path is available when it, or a struct or array that contains it, is in `watch`. Locals of the
function where the target stopped are available by name too.

| Function | Returns |
|---|---|
| `value(path)` | the number (float), the text for non-numbers, or `()` when missing |
| `text(path)` | the value as the Watches pane shows it, `""` when missing |
| `has(path)` | whether the path has a value |
| `history(path)` | array of past numbers, oldest first (up to 5000 per path) |
| `times(path)` | array of seconds since MPSDE started, one per `history` entry |
| `target()` | `"off"`, `"connecting"`, `"halted"` or `"running"` |
| `fmt(x, decimals)` | a number as text with fixed decimals |

Check for missing values before doing math: `if has("x") { ... }`.

### Widgets

| Function | Shows |
|---|---|
| `heading(text)` | a section title |
| `label(text)`, `label(text, color)` | a line of text |
| `separator()` | a thin line |
| `stat(title, value, unit)`, `stat(title, value, unit, color)` | a big number card |
| `gauge(title, value, min, max, unit)`, `gauge(..., color)` | a horizontal bar |
| `plot(title, series)`, `plot(title, series, opts)` | a line chart over time |
| `xy(title, xs, ys)`, `xy(title, xs, ys, opts)` | a scatter plot of two arrays |
| `bits(title, value, names)` | one box per bit, filled when it is set; `names[i]` is bit i, `""` skips a bit |
| `table(headers, rows)` | a table; `rows` is an array of arrays |
| `row()` ... `end_row()` | the widgets in between side by side, equal widths |
| `button(label, action)` | `action`: `"run"`, `"halt"`, `"step"`, `"step_over"`, `"reset"`, `"build"` |
| `button(label, path, value)` | writes `value` to the variable (target halted; the path must be watched) |
| `link(label, url)` | a button that opens an `https://` link in the browser (for example a map) |
| `map(title, lat, lon)`, `map(title, lat, lon, opts)` | a position in degrees on a local map, north up |

Colors: `"red"`, `"green"`, `"amber"`, `"blue"`, `"purple"`, `"teal"`, `"grey"`, `"white"`, or `"#RRGGBB"`.

**plot series**: each item is a path (its history is drawn) or a map:

```rhai
plot("Speed", [
    "motor.speed_rpm",                                            // a path
    #{ path: "motor.current_ma", scale: 0.001, offset: 0, label: "A", color: "blue" },
    #{ values: [1.0, 2.0, 3.0], label: "computed" },              // numbers from the script
    #{ values: ys, times: ts, label: "with times" },
]);
```

**plot / xy options** (a map, all optional): `min`, `max` (y range, default: fit the data),
`height` (points, default 150), `x: "time"` (seconds on the x axis instead of sample numbers),
`last` (show only the newest N samples, or N seconds with `x: "time"`; default 300 samples or
60 s), and for `xy` a `color`.

**map options** (all optional): `track_lat`, `track_lon` (arrays of degrees: the path so far,
drawn fading with age), `heading` (degrees from north, clockwise: draws an arrow instead of a
dot), `accuracy` (meters: a circle around the point), `radius` (meters shown from the center;
default: fit the track), `height` (default 320), `color` (of the track). There are no map tiles:
it shows distances and the track around the point; add a `link` to an online map for the
streets.

### Example

A motor controller whose firmware keeps `struct { uint16_t speed_rpm; uint16_t current_ma;
uint8_t state; uint8_t faults; } motor;`:

```rhai
// speed in rpm, current in mA, faults as bit flags
heading("Motor");
if !has("motor.speed_rpm") {
    label("No values yet: halt the target or turn Live on.", "grey");
} else {
    let rpm = value("motor.speed_rpm");
    let amps = value("motor.current_ma") / 1000.0;
    row();
    stat("Speed", rpm, "rpm");
    stat("Current", fmt(amps, 2), "A", if amps > 2.0 { "red" } else { "white" });
    gauge("Load", amps, 0, 3, "A");
    end_row();
    plot("Speed", ["motor.speed_rpm"], #{ x: "time", last: 60 });
    bits("Faults", value("motor.faults"), ["overcurrent", "overtemp", "stall", "", "undervoltage"]);
    row(); button("Halt", "halt"); button("Run", "run"); button("Clear faults", "motor.faults", 0); end_row();
}
```

## Working with an AI session

Connect the session to MPSDE's MCP server (see `docs/MCP.md`). It can then list the
firmware's variables (`variables`, `describe`), read the values you see (`watches`, `locals`,
`history`), and create or edit mods (`mods`, `read_mod_file`, `write_mod_file`). A write returns
the mod's compile or run error, if any, so the session can fix it at once.
