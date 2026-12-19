# MPSDE

A fast, native debugger for Microchip PIC, dsPIC and PIC32 firmware, written in Rust with
[egui](https://github.com/emilk/egui). It runs on Linux and macOS.

MPSDE does not replace Microchip's debug engine: it drives **MDB** (`mdb.sh`), the command-line
debugger that ships with MPLAB X, and shows its state in a quick UI built for stepping through
C, watching variables and reading registers. You keep writing code in your own editor.

One MDB process stays open for the whole session (starting its JVM and connecting to the debug
probe is the slow part). MPSDE writes commands to MDB's stdin and parses its text replies. After
every command it sends `echo MDBG<n>`; MDB prints `/*MDBG<n>*/` when the command is done, which
marks the end of the reply. Halts can arrive at any time and are parsed from the stream
(`Stop at` / `address:` / `file:` / `source line:`).

> MPSDE is an independent project. It is not made, endorsed or supported by Microchip Technology
> Inc. See [Microchip software](#microchip-software) below.

## Supported chips

| Chips | Compiler |
|---|---|
| PIC10, PIC12, PIC16, PIC18 | XC8 |
| PIC24, dsPIC30, dsPIC33 | XC-DSC or XC16 |
| dsPIC33A | XC-DSC |
| PIC32M | XC32 |

MPSDE picks the compiler from the chip name in the project (`pic = "PIC16F18877"`).

## Requirements

- **MPLAB X IDE** (tested with v6.35) for MDB and the device packs.
- The **MPLAB XC compiler** for your chip (table above), for its preprocessor and, where it has
  them, `nm` and `readelf`. XC8 has neither: MPSDE then uses GNU binutils (`readelf`, `nm`) from
  your PATH, or XC32's if it is installed.
- **Rust** (stable, edition 2024) to build MPSDE.
- A debug probe MDB supports (PICkit 4/5, ICD 4/5, Snap, ...) or MDB's simulator.

**Close the MPLAB X IDE while you debug with MPSDE**: a probe works with one program at a time.

### Installing the Microchip tools

Microchip's licenses do not allow these tools to be redistributed, so MPSDE does not include or
download them. Download them yourself from microchip.com (free; you accept Microchip's license
in their installer), then let the helper script find and run the installers:

```bash
scripts/install-microchip.sh           # opens the download pages, then runs the installers from ~/Downloads
scripts/install-microchip.sh FILE...   # runs the installers you name
scripts/install-microchip.sh --check   # shows what MPSDE finds
```

MPSDE looks in Microchip's default folders, `/opt/microchip` on Linux and
`/Applications/microchip` on macOS, in `~/microchip` (an install without root), and in
`MPSDE_MICROCHIP_DIR` if you set it. On Linux the MPLAB X installer
also adds the udev rules that let you use the probe without root; plug the probe in again
afterwards.

## Build and run

```bash
cargo build --release
./target/release/mpsde path/to/your.mpsde
```

Without an argument it opens the last project, or a welcome page with Open / New / Recent.

Install it like any other app:

```bash
scripts/install-linux.sh   # Linux: ~/.local/bin/mpsde and a menu entry (GNOME, KDE, wofi, rofi, ...)
scripts/make-app.sh        # macOS: /Applications/mpsde.app (icon needs `brew install librsvg`)
```

Run the script again after you change the code. The macOS app is signed only ad hoc: on another
Mac, right-click it and choose Open the first time. Started from Finder the app has a minimal
PATH, so the Build command also gets `/opt/homebrew/bin` and `/usr/local/bin`.

## Projects: the .mpsde file

Every project has its own `.mpsde` file (TOML). Make one with **New project…** (project menu or
welcome page) and fill it in under **Settings > Project**, or start from
[examples/example.mpsde](examples/example.mpsde). Relative paths are relative to the file's
folder, so the natural place for it is the firmware folder.

```toml
name = "my-board"
pic = "dsPIC33CK256MP508"

[tool]
hwtool = "pickit5"       # pickit5, pickit4, icd5, snap, sim, ... (anything MDB's Hwtool takes)
power_target = false     # true: the probe powers the board
voltage = 3.3            # volts, only used when power_target = true
complex_breakpoints = 3  # optional: the datasheet's breakpoint counts ("Three Complex,
simple_breakpoints = 5   #   Five Simple"); without them the device file's count is used

[build]
command = "make debug"              # runs in the project file's folder; output in the Build tab
elf = "build/debug/app.elf"
source_root = "."                   # folder the compiler ran in; the Files tree shows it
defines = ["MY_FEATURE=1"]          # optional: -D macros of the build (for greying #if branches)

[mdb_options]            # optional: more MDB tool options, sent as `set <key> <value>`
"programoptions.pgmspeed" = "Med"

[syslog]                 # optional: RAM log decoder (Log tab)
header = "syslog.h"

[paths]                  # optional: everything here is found automatically
# mdb = "/opt/microchip/mplabx/v6.35/mplab_platform/bin/mdb.sh"
# toolchain_bin = "/opt/microchip/xc-dsc/v3.31.01/bin"
# toolchain_prefix = "xc-dsc"
# sfr_header = ".../xc16/support/dsPIC33C/h/p33CK256MP508.h"
# sfr_linker_script, device_edc
```

Found automatically: the newest MPLAB X (`mdb.sh`), or else an MDB-only tree
(`<install folder>/mdb/vX/bin/mdb`) or `mdb` on your PATH; the newest compiler for the chip's family,
and the newest device pack that has the chip (in MPLAB X's packs, `~/.mchp_packs` and
`<install folder>/packs`). The device header, the linker script and the EDC file come from that
pack.

**XC8 debug builds:** XC8 leaves no mark of a debug build in the ELF, so add
`defines = ["__DEBUG"]` under `[build]` when you debug a debug build; otherwise MPSDE greys the
`#ifdef __DEBUG` code as if it were left out.

### Checking a project

```bash
mpsde check path/to/your.mpsde
```

prints what MPSDE finds for the project without opening a window or starting MDB: the chip
family, compiler, `nm`/`readelf`, MDB, pack, device header, SFRs, the ELF's symbols and variables,
and which `#if` lines it greys. Start here when something is not found.

```bash
mpsde check path/to/your.mpsde --sim
```

runs the project on MDB's simulator with the same code the window uses: it programs the ELF,
stops at `main`, steps over two lines, reads every global, writes a 16-bit value, a bitfield and a
byte and reads them back, reads memory and `PORTA`, and resets. It needs MDB and the chip's device
pack (MDB reads its own pack folder; it did not accept symlinked pack folders when tested).

Power: connecting always sends `set poweroptions.powerenable false` unless `power_target` is on;
then it sends `set voltagevalue <V>` and `set poweroptions.powerenable true`. The toolbar shows a
red label while the probe powers the target. Power keys are never taken from `[mdb_options]`.
MDB does not check option names: a mistyped key is ignored silently. Saving the project in
Settings rewrites the file without comments.

## Use

Toolbar: the project menu (New, Open, Show folder), **Settings**, **Mods**, **Connect**, **Build**,
**Debug**, **Program**, **Run**, **Halt**, **Step**, **Step over**, **Reset**, **Run to cursor**.
**Kill MDB** ends a hung MDB at once.

**Debug** builds (if there is a build command), connects if needed, programs and runs; each
step starts only when the one before succeeded.

### Shortcuts

`Cmd` is ⌘ on macOS and Ctrl on Linux.

| Action | Default |
|---|---|
| Build | Cmd+B |
| Debug | Cmd+D |
| Open project | Cmd+K O (second key with or without Cmd) |
| Settings | Cmd+, |
| Run / Halt | F5 / ⇧F5 |
| Step into / Step over | F11 / F10 |
| Program, Reset, Run to cursor | none |

Change them in **Settings > Shortcuts**: type `Cmd+Shift+B` or `Cmd+K O`, or click
*Record* and press the keys. They are saved with the recent projects in `settings.toml` in
MPSDE's settings folder: `~/.config/mpsde/` on Linux, `~/Library/Application Support/mpsde/`
on macOS.

### Panes

- **Files**: the source root as a folder tree, folders first, like it is on disk (hidden and
  `build*` folders left out). A filter shows matching paths. Names and icons are colored by type: .c blue, .h purple, assembly orange, docs green, project and build files teal.
  The tree opens down to the file where the target stopped. It follows the folder on its own
  (checked every second), and a new ELF from a build outside MPSDE (terminal, Zed, git) is
  loaded once it stops changing. **Rescan** reads everything again at once: the folder, the
  open file, the ELF, the SFR and syslog headers and the mods.
- **Source**: read-only, with C syntax colors after MPLAB X (bold blue keywords, green
  preprocessor, grey comments, orange strings, purple macros and SFR names). Code in an `#if` /
  `#ifdef` branch the build leaves out is dark grey: the compiler's own preprocessor decides,
  with the chip's flags, `__DEBUG` when the ELF is a debug build, `[build] defines` and every
  source folder as an include path (when it cannot, a note in the file's header says why). Moving the mouse
  over a variable from the ELF (global, static or local, also `cfg.uart.baud` or `p->len`)
  shows a pill; right-click it for *Add watch* or *Add live watch*. Click the gutter to set or clear a breakpoint; click a line to put
  the cursor there; right-click for *Run to here*. The yellow line is where the target
  stopped. Small dots mark lines that have code. The file reloads when it changes on disk
  (its time or size), and a warning shows when it is newer than the ELF.
- **Breakpoints**: function breakpoints by name, line breakpoints from the source view,
  enable/disable, delete one, **DELETE ALL**. Shows how many hardware breakpoints are used
  out of the chip's count: `complex_breakpoints` + `simple_breakpoints` from the project , else
  the device file's count. MPSDE never
  sends more than that: after MDB refuses one, it refuses every breakpoint in that session.
- **Variables**: the call stack and each frame's locals as a tree: structs and arrays fold
  open, with the field names from the ELF's debug info (MDB itself prints values without
  names). Right-click a field to watch it.
- **Watches**: `motor`, `motor.speed_rpm`, `cfg.uart[2].baud`, `buf[3]`, ... A watch on a global or
  static is read straight from memory (`x`) and decoded with the ELF's types: every field,
  nested structs, arrays, enums by name, bitfields, floats. Anything else goes through MDB's
  `Print`. Structs and arrays fold open as a tree. Values that changed since the last read are
  amber with a dot. Each value has its own format menu: dec, hex, char or bool (enums also
  by name), with a preview of the value in each.
  **Double-click a value to change it** (target halted): it is written with `write /r`; a byte
  or a bitfield is read first so the rest of its data word stays as it was. You can type the
  value in any format (`2500`, `0x9C4`, `'$'`, `true`). Values on the stack (plain locals)
  cannot be changed, only globals and statics.
  **Live**: each top-level watch has a LIVE button; a struct is live as a whole, with all its
  fields. Marking a watch LIVE turns the *Live* switch on (the switch pauses all live watches);
  then the live watches are read every 500 ms while the target
  runs (halt, read, resume). This is intrusive: the program stops for the read, while timers
  and peripherals keep running. Other watches update when the target stops and show grey
  while it runs. Right-click a watch to remove it.
- **MDB console**: every command and reply; type any MDB command. JVM log lines are hidden
  unless you tick the box.
- **Memory**: an address, an ELF symbol or an SFR name (`RCON`, `0xF80`, `uptime_ms`);
  data memory in the chip's word size (8, 16 or 32 bits), or on PIC24/dsPIC program memory as
  24-bit words. Re-read on every halt.
- **SFRs**: all registers of the device with their bit fields. Only the registers matching
  the filter are read (max 256). Careful: reading some SFRs has side effects (reading
  `UxRXREG` pops the receive FIFO), so filter before reading.
- **Log** (when `[syslog]` is set): a RAM log ring in the firmware (`uint16_t store[]` with
  `store_head`, `store_used`, `store_size`), oldest first, decoded as `module << 10 | code` with
  module names from an enum (`LogModule_t`) in the header you give.

## Mods: custom screens per project

A mod is a folder in the project's `mpsde-mods/` (next to the `.mpsde` file; `mods = "..."` in
the `.mpsde` changes it) with a `mod.toml` (which variables to read) and a `view.rhai` script
that builds the screen from the values: stats, gauges, line plots over time, x/y plots, bit
lamps, tables, maps and buttons. A mod is reloaded as soon as a file is saved. The **Mods** menu
in the toolbar lists them with a checkbox each, so only the ones you want show, and makes new
ones. A mod shows as a tab in the bottom panel or as its own window: **Pop out** and **Dock** in
its header move it, and MPSDE remembers this per project. A hidden mod reads nothing from the
target. Every value read on a halt or live sample is kept as history (5000 samples per value),
which the plots draw. Full reference and an example: [docs/MODS.md](docs/MODS.md).

## AI sessions (MCP)

`mpsde mcp` is an MCP server that shows AI sessions what MPSDE shows (state, watches, locals,
history, build log with parsed errors and warnings, MDB log) and lets them write mods. It cannot
connect, program, run or halt the target. Connect Claude Code with:

```bash
claude mcp add --scope user mpsde -- /path/to/mpsde mcp
```

or copy the exact command from **Mods > Copy MCP setup command**. Details: [docs/MCP.md](docs/MCP.md).

## How it works around MDB

- MDB resolves `Break file:line` by file *name* only (paths fail), so `uart.c:30`
  picks one of several files with that name. The app instead looks the line up in the ELF's DWARF line
  table (`readelf --debug-dump=decodedline`) and sets `Break *0xADDR`. A line without code
  moves to the next line that has code.
- MDB has no enable/disable: disabling a breakpoint deletes it in MDB and enabling sets it
  again. After Program all breakpoints are set again, because addresses may have moved.
- A hardware breakpoint stops one instruction after its address (skid).
- `Print &var` and `x &var` do not work in MDB; symbol addresses come from `nm`.
- Struct values come without field names (`{0x724E 0x646C ...}`): that is how MDB prints them.
  MPSDE names the fields itself from the ELF's debug info.
- The PICkit's connect banner says `BLE version ... Query failed` even when all is well;
  connecting counts as done when MDB prints `Target device ... found.`
- When the target resets by itself (brown-out, watchdog, `reset` instruction) MDB stops at
  address 0x0. Read `RCON` in the Memory tab right then to see why.

## Microchip software

MPSDE contains no Microchip software, device packs or headers, and it does not download any. It
runs the MPLAB X and XC compiler installation you installed yourself under Microchip's license
agreements, the same way a script or a terminal would: MDB through its documented command-line
interface, and the compiler's `nm`, `readelf` and preprocessor. Your use of those tools stays
under Microchip's terms.

Microchip, MPLAB, PIC, dsPIC, PICkit and MPLAB ICD are trademarks of Microchip Technology
Incorporated. They are used here only to say which products MPSDE works with.

## Fonts

MPSDE embeds [Inter](https://rsms.me/inter/) and [JetBrains Mono](https://www.jetbrains.com/lp/mono/),
both under the SIL Open Font License 1.1 (`assets/fonts/*-OFL.txt`).

## License

Copyright (C) 2026 Mark Ptičar

MPSDE is free software: you can redistribute it and/or modify it under the terms of the GNU
General Public License, version 3, as published by the Free Software Foundation. It is
distributed WITHOUT ANY WARRANTY; see [LICENSE](LICENSE) for the full text.
