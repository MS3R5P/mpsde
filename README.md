# MPSDE

A fast, native debugger for Microchip PIC, dsPIC and PIC32 firmware, written in Rust with
[egui](https://github.com/emilk/egui). It runs on Linux and macOS.

MPSDE does not replace Microchip's debug engine: it drives **MDB** (`mdb.sh`), the command-line
debugger that ships with MPLAB X, and shows its state in a quick UI built for stepping through
C, watching variables and reading registers. You can edit the code in it, or keep using your own editor.

A project can use [OPEN-ICSP](https://github.com/MS3R5P/OPEN-ICSP), an open programmer and debugger box,
instead of MDB. See [MDB or OPEN-ICSP](#mdb-or-open-icsp).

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
| PIC32C (Arm: PIC32CK, CM, CX, CZ) | XC32; new and not tested on a chip yet, no SFR list |

MPSDE picks the compiler from the chip name in the project (`pic = "PIC16F18877"`).

## Requirements

- **MPLAB X IDE** (tested with v6.35) for MDB and the device packs.
- The **MPLAB XC compiler** for your chip (table above), for its preprocessor and, where it has
  them, `nm` and `readelf`. XC8 has neither: MPSDE then uses GNU binutils (`readelf`, `nm`) from
  your PATH, or XC32's if it is installed.
- **Rust** (stable, edition 2024) to build MPSDE.
- A debug probe MDB supports (PICkit 4/5, ICD 4/5, Snap, ...), MDB's simulator, or an OPEN-ICSP box.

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

Without an argument it shows the start page with your projects, the last one on top: press Enter to open it.
Once MPSDE is installed (below), a double click on a `.mpsde` file opens it too, in a new window
if another project is open.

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
# debugger = "openicsp"  # use an OPEN-ICSP box; without this line MPSDE uses MDB
hwtool = "pickit5"       # pickit5, pickit4, icd5, snap, sim, ... (anything MDB's Hwtool takes)
power_target = false     # true: the probe powers the board
voltage = 3.3            # volts, only used when power_target = true
# complex_breakpoints = 3  # only for a chip Microchip's files do not cover: the datasheet's
# simple_breakpoints = 5   #   breakpoint counts ("Three Complex, Five Simple")

[build]
# leave command and elf out and MPSDE builds with the compiler for the chip (see below)
command = "make debug"              # runs in the project file's folder; output in the Build tab
# clean = "rm -rf build"            # what Clean and build runs first; found by itself for make and cmake
elf = "build/debug/app.elf"
# image = "build/all.hex"           # optional: what Program writes when the ELF is not everything
# build_before_program = false      # Program builds first; by itself off without a command or with an ELF as image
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

**Firmware from two projects** (a bootloader and an application, or the secure and non-secure halves of
a TrustZone chip): each ELF is only one part, and programming erases the other. **Program** therefore
writes the unified hex MPLAB X puts next to the ELF (`*.production.unified.hex`) when it is not older
than the ELF, or the file you name as `image`. **Debug** always loads the ELF, since MDB has no symbols
with a hex.

**Automatic build:** a project with no `command` and no `elf` gets its build command from the chip: enter
the chip, and MPSDE picks the compiler (XC8, XC-DSC, XC16 or XC32), the chip flags and the device pack, and
builds every `.c` file next to the project file into `build/app.elf`. The startup code, the linker script
and the registers come from the compiler and the pack. It sets no clock, pins or configuration bits. The
command is shown in Settings > Project > Build and follows the chip; edit it there to use your own (for
source files in other folders, or make), and *Use the automatic command* goes back. With an `elf` but no
`command`, MPSDE builds nothing and programs that file as it is.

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
then it sends `set voltagevalue <V>` and `set poweroptions.powerenable true`. The bottom right corner
says in red when the probe powers the target. Power keys are never taken from `[mdb_options]`.
MDB does not check option names: a mistyped key is ignored silently. Saving the project in
Settings rewrites the file without comments.

## Use

Toolbar: the project menu (New, Open, Show folder), **Build**, **Program**, **Debug**, then the
run controls: **Run** (it turns into **Halt** while the target runs), **Step over**, **Step into**,
**Run to cursor**, **Reset**. At the right are the target and **Settings**: click **Connect** to
connect; then the same place shows the target's state, with **Disconnect** and **Kill MDB** (ends a
hung MDB at once; **Stop OPEN-ICSP at once** with that box) in its menu.

**Debug** builds (unless the project only names an ELF), connects if needed, programs and runs; each
step starts only when the one before succeeded.

Files cannot be changed during a debug session, that is from **Debug** or **Connect** until **Disconnect**:
the lines on screen stay those of the firmware on the chip. This goes for typing, replacing, new files,
renaming, moving and deleting, and for the git commands that change files. A message says so, and its **Stop
debugging** button disconnects. Selecting and copying work as always. Other programs can still change them.

The arrow beside **Build**, **Program** and **Debug** does the same after a clean, so everything is built
again. The clean command follows a `make` or `cmake --build` command by itself (`make debug` becomes
`make clean`). For anything else, such as a script, set it in **Settings > Project > Clean command**.

**Program** and **Debug** leave different things on the chip:

- **Program** writes the firmware to stay. It builds, connects to the probe as a plain programmer,
  writes the ELF and disconnects; a failed build programs nothing. Untick *Always build on Program* in
  **Settings > Project** to write the last build instead. It is off by itself when there is no build
  command, or when you choose an ELF under *Program with*: that file is written as it is.
  The chip then runs on its own, also after you unplug the probe. It starts right after programming. There is no halting or stepping. An open debug session is closed first. (Not with the simulator.)
- **Debug** programs a debug image: Halt, stepping, breakpoints and watches work, but the firmware
  only runs with the probe connected. Click **Program** when you are done debugging.

### Light and dark

**Settings > General** has three looks: *Same as system*, *Light* and *Dark*. Colors report the
target and mean the same in both: amber is this stop (the current line, the PC, values that
changed), green is running and live, red is breakpoints and errors, orange with a triangle is a
warning, and blue is only focus, links and the selected row.

### Shortcuts

`Cmd` is ⌘ on macOS and Ctrl on Linux.

| Action | Default |
|---|---|
| Build | Cmd+B |
| Debug | Cmd+D |
| Open project | Cmd+K O (second key with or without Cmd) |
| Settings | Cmd+, |
| Save file | Cmd+S |
| Run / Halt | F5 / ⇧F5 |
| Step into / Step over | F11 / F10 |
| Quick menu | Cmd+Shift+P |
| Find file | Cmd+P |
| New file | Cmd+N |
| Find / Find and replace | Cmd+F / Cmd+H |
| Duplicate line up / down | Ctrl+Shift+Up / Ctrl+Shift+Down |
| Program, Reset, Run to cursor | none |

macOS can keep Ctrl with an arrow key for Mission Control. If a line is not duplicated, switch that off
in System Settings > Keyboard > Keyboard Shortcuts > Mission Control, or record other keys in MPSDE.
Cmd+H is Replace here and does not hide MPSDE; *Hide mpsde* is still in the menu bar.

Change them in **Settings > General**: type `Cmd+Shift+B` or `Cmd+K O`, or click
*Record* and press the keys. They are saved with the look and the recent projects in `settings.toml` in
MPSDE's settings folder: `~/.config/mpsde/` on Linux, `~/Library/Application Support/mpsde/`
on macOS.

### Quick menu

**Cmd+Shift+P**, or the magnifying glass, opens one field with every command below it. Type a few
letters, pick with the arrow keys, Enter. What is not possible now is grey and says why. Some commands
go on to a list: *New watch* (the firmware's variables, or any expression you type), *Open file*, *Git
switch branch*, *Git switch worktree* and *Git add*. Esc goes back.

*Terminal* opens your own shell in the project's folder. It goes on running while the menu is closed,
until you type `exit`, open another project or quit. `terminal >> make size` in the field, or just
`>> make size`, runs that command in it. Right-click it to copy or clear; Esc goes back, except in a
full-screen program such as `less` or `vim`, which gets the Esc itself.

*Git add* lists the changed files, each with a tick box: **Space** ticks, **Enter** adds. The first row
has *Select all*, *Deselect all* and the button that adds. Files that are added already are ticked:
untick one to take it out of the next commit again. Nothing happens in git before Enter. **Cmd+Enter**
adds and goes on to the commit. A conflict is only added when you tick it yourself, since that tells
git it is solved.

*Git commit* opens a window for the message, with the files that are about to be committed below it.
**Cmd+Enter** commits. Esc keeps what you typed for the next time. *Git push* and *Git pull* run at
once; the first push of a branch makes it on the remote. They use your own git settings and keys, and
cannot ask for a password: when git needs one, a message says so.

### Find a file

**Cmd+P** lists the project's files at the left and shows the picked one at the right, before you open it.
Type part of a name or a path (`motor.c`, `tests/mo`). Under each name is its path from the source root,
which tells two files of the same name apart. The arrow keys or a click pick a file, Page Up and Page Down
or the mouse scroll the preview, Enter or a double click opens it. With nothing typed, the files you had
open last come first, so Cmd+P and Enter goes back to the one before. Unsaved changes are in the preview.

### Make a file

**Cmd+N** opens the same kind of window with the project's folders at the left and what is in the picked one
at the right. Type the name, pick the folder with Up and Down, open one with **Space**, and Enter makes
the file and opens it. It starts in the open file's folder. A name can have folders in it that are not there
yet (`hal/spi/spi.c`), and one that ends with `/` makes a folder. In Cmd+P a name that no file has offers
to make it, and goes on to this window.

### Find and replace

**Cmd+F** finds in the open file, **Cmd+H** also replaces. Enter goes to the next one, Shift+Enter to the one
before. *Replace next* (Enter in the lower field) replaces the marked one and goes on, *Replace all*
(Cmd+Enter) takes all at once, and one Cmd+Z takes it back. With one word selected, that word is looked for.
With more selected, only the selected part is searched and changed; a blue line marks it, and *In selection*
turns that off. *Aa* minds capitals, *Word* takes whole words only.

### Git

When the source root is in a git repository, two menus in the toolbar show the **worktree** and the
**branch**. Another branch is checked out in place (`git switch`; a remote's branch gets one here that
follows it). MPSDE does not do it with unsaved files or during a build, and git itself refuses when
changes would be lost. The menu lists the local and the remote branches, each with its last commit's
author, age, hash and message; the pointer on one shows all of it. A third menu is there when there are
**stashes**: *Pop* puts the changes back and deletes the stash, *Apply* keeps it, and the bin deletes it after
a question. The first row of each menu makes a new one. A new worktree goes into a folder beside the
first one, named after the branch. The first stash is made from the branch menu or the quick menu; new files
go into it too.

Another worktree opens the same project file there; if it has none, because
project files are often ignored, MPSDE offers to copy this one.

The column at the left edge of the files is each file's state against the last commit:

| | |
|---|---|
| U | unchanged |
| N | new |
| E | edited |
| D | deleted (still listed, struck through) |
| ! | conflict |

A letter in a filled box is added for the next commit, in an outlined one added and then changed again.
Ignored files have none, and a dot marks a folder with a change in it. Right-click a file to add it or
take it out. MPSDE runs your own `git` and reads the state every two seconds. It never fetches on its own,
so how far a branch is behind is as of the last pull or fetch.

The **Git** tab beside *Breakpoints* shows the commits of all branches as a graph, each line in its own color.
The ring is where you are. The pointer on a commit shows its branch, author, date, hash and whole message.
Right-click one to load it or a branch at it, to start a branch there, or to copy its hash. Loading a commit
puts its files on disk and leaves you on no branch; load a branch to go back. Drag the panel wider for
authors and ages.

### Panes

Files and breakpoints are at the left, the call stack, locals and watches at the right, all visible
at once. The tools (console, memory, SFRs, log, build and mods) are tabs below the source. Drag the
lines between them to resize.

- **Files**: the source root as a folder tree, folders first, like it is on disk (hidden and
  `build*` folders left out). A filter shows matching paths. Icons are colored by type: .c blue, .h purple, assembly orange, docs green, project and build files teal.
  The tree opens down to the file where the target stopped. It follows the folder on its own
  (checked every second), and a new ELF from a build outside MPSDE (terminal, Zed, git) is
  loaded once it stops changing. **Rescan** (the round arrow) reads everything again at once: the folder, the
  open file, the ELF, the SFR and syslog headers and the mods.
  Right-click a file to rename it, delete it, save it, or reload it from disk, which discards its unsaved
  changes. Right-click a folder to make a new file or folder in it, to rename or delete it or to reload
  everything in it. **Delete** asks first and moves to the Trash (on Linux with `gio trash`). Drag files and folders
  onto a folder to move them; nothing is ever replaced. `#include` lines, makefiles and the project
  file are not changed. A dot marks files with unsaved changes.
- **Source**: an editor (**Cmd+S** saves; Enter keeps the indentation, Tab and Shift+Tab move the
  selected lines, Ctrl+Shift+Up and Down duplicate them, Cmd+Z undoes). **Build**, **Program** and **Debug** save all changed files first. A file keeps its tabs, line ends and encoding.
  Unsaved changes stay when you open another file, and come back after you quit. If the file also changed on
  disk, MPSDE keeps your version and asks: *Overwrite* or *Reload*. It has C syntax colors after MPLAB X (bold blue keywords, green
  preprocessor, grey comments, orange strings, purple macros and SFR names). Code in an `#if` /
  `#ifdef` branch the build leaves out is dark grey: the compiler's own preprocessor decides,
  with the chip's flags, `__DEBUG` when the ELF is a debug build, `[build] defines` and every
  source folder as an include path (when it cannot, a note in the file's header says why). Moving the mouse
  over a variable from the ELF (global, static or local, also `cfg.uart.baud` or `p->len`)
  shows a pill; right-click it for *Add watch* or *Add live watch*. Click the gutter to set or clear a breakpoint; right-click for *Run to here*. The amber line is where the target
  stopped. Small dots mark lines that have code. The file reloads when it changes on disk
  (its time or size), and a warning shows when it is newer than the ELF.
- **Breakpoints**: **+** adds one at a function by name; line breakpoints come from the source
  view. Click a breakpoint's dot to turn it off or on, its name to go there, its cross to delete it,
  the bin to delete all. The bar shows how many hardware breakpoints are used out of the chip's
  count, which MPSDE takes from MPLAB X's table for the chip and debug tool (else the device file).
  Adding more than that shows a message that can turn on software breakpoints. A breakpoint that
  does not fit shows *waiting* and is set as soon as another one is turned off or deleted. MPSDE
  never sends more than the chip has: after MDB refuses one, breakpoints cannot be set or deleted in
  that session, and the old ones keep stopping the CPU. If it happens, press **Debug**: it starts a
  new session. Software breakpoints (Settings > Project) have no limit, but wear the flash.
  MDB reads the tool settings when a session starts: after changing one while connected, press **Debug**.
- **Call stack** and **Locals**: click a function in the call stack to go to its line and see its
  locals. Structs and arrays fold open, with the field names from the ELF's debug info (MDB itself
  prints values without names). Right-click a field to watch it.
- **Watches**: `motor`, `motor.speed_rpm`, `cfg.uart[2].baud`, `buf[3]`, ... A watch on a global or
  static is read straight from memory (`x`) and decoded with the ELF's types: every field,
  nested structs, arrays, enums by name, bitfields, floats. Anything else goes through MDB's
  `Print`. Structs and arrays fold open as a tree. Values that changed since the last read are
  amber with a dot. Each value has its own format menu: dec, hex, char or bool (enums also
  by name), with a preview of the value in each.
  **Click a value to change it** (target halted; also in Locals): type the new one and press Enter, or
  pick an enum's name or true and false from the list. It is written with `write /r`; a byte or a
  bitfield is read first so the rest of its data word stays as it was. Any format works (`2500`,
  `0x9C4`, `0b101`, `'$'`, `true`). Globals and statics can always be changed. Plain locals live on the
  stack or in a register: on PIC24 and dsPIC those of the top function can be changed too, once MPSDE
  has found the memory that holds the value MDB shows. When it cannot, clicking says why.
  **Live**: each top-level watch has a dot, filled green when it is live; a struct is live as a
  whole, with all its fields. Marking a watch live turns the *Live* switch on (the switch pauses all live watches);
  then the live watches are read every 500 ms while the target
  runs (halt, read, resume). This is intrusive: the program stops for the read, while timers
  and peripherals keep running. Other watches update when the target stops and show grey
  while it runs. Right-click a watch to remove it.
- **Console**: every command and reply; type any MDB command. JVM log lines are hidden
  unless you tick the box.
  Click in the text, then Cmd+A and Cmd+C copy all of it, or right-click for *Select all*, *Copy all* and
  *Clear*; the same in **Build**.
- **Memory**: an address, an ELF symbol or an SFR name (`RCON`, `0xF80`, `uptime_ms`);
  data memory in the chip's word size (8, 16 or 32 bits), or on PIC24/dsPIC program memory as
  24-bit words. Re-read on every halt.
- **SFRs**: all registers of the device. The selected one is drawn as in the datasheet, one box per
  bit field, filled when it is not zero. Only the registers matching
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
at the right of the tool tabs lists them with a checkbox each, so only the ones you want show, and makes new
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

## MDB or OPEN-ICSP

Choose it per project: **Settings > Project > Debug tool > Debugger**, *MDB (official)* or *OPEN-ICSP*.
MDB is the default, and projects made before this choice keep using it. OPEN-ICSP is built into MPSDE
(the Rust `openicsp` library), so nothing else has to be installed or started for it.

| | MDB (official) | OPEN-ICSP |
|---|---|---|
| Probe | PICkit, ICD, Snap, simulator | the OPEN-ICSP box |
| Program | the chips MDB supports | the PIC chips in OPEN-ICSP's list (about 1,900) |
| Debug | the chips MDB supports | **PIC16F18877 only**, for now |
| Powers the board | if the probe can | no |

- Settings says whether the box is found and whether it can debug or only program your chip. **Debug** and
  **Connect** are refused for a chip it can only program.
- It writes HEX files: the `.hex` the compiler left beside the ELF, or one made from the ELF with the
  compiler's `bin2hex`.
- The PIC16F18877 has one hardware breakpoint. With software breakpoints on, the others go into flash.
- **Step** finishes a delay or a loop that is all on one line at full speed. If the line never ends, press **Halt**.
- MPLAB X is still needed for the device packs (register names), and the XC compiler to build.

Tested on real chips through MPSDE: the PIC16F18877 (Program and Debug) and the dsPIC33CK1024MP710 (Program). OPEN-ICSP itself has tested most
of the other chips only in simulation.

## How it works around MDB

- MDB resolves `Break file:line` by file *name* only (paths fail), so `uart.c:30`
  picks one of several files with that name. The app instead looks the line up in the ELF's DWARF line
  table (`readelf --debug-dump=decodedline`) and sets `Break *0xADDR`. A line without code
  moves to the next line that has code.
- MDB has no enable/disable: disabling a breakpoint deletes it in MDB and enabling sets it
  again. After Debug programs the chip all breakpoints are set again, because addresses may have moved.
- A hardware breakpoint stops one instruction after its address (skid).
- `Print &var` and `x &var` do not work in MDB; symbol addresses come from `nm`.
- Struct values come without field names (`{0x724E 0x646C ...}`): that is how MDB prints them.
  MPSDE names the fields itself from the ELF's debug info.
- The PICkit's connect banner says `BLE version ... Query failed` even when all is well;
  connecting counts as done when MDB prints `Target device ... found.`
- Some chips make MDB ask `Do you wish to continue?` while it connects or programs. MDB takes
  everything already sent as the answer, the `echo` too, so MPSDE repeats the `echo` until it is answered.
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
