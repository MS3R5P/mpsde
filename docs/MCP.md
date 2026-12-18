# MPSDE for AI sessions (MCP)

MPSDE has an MCP server, so an AI session (Claude Code, or any MCP client) sees what you see
while you debug: the target state, your watches and locals as value trees, value history, the
build log with every warning and error, and the MDB debugger log. It can also make and edit
**mods**, the per-project custom screens (see `MODS.md`).

## Connect

Copy the command from **Mods > Copy MCP setup command** in MPSDE, or run it yourself:

```bash
claude mcp add --scope user mpsde -- /path/to/mpsde mcp
# macOS app:  /Applications/mpsde.app/Contents/MacOS/mpsde
# Linux:      ~/.local/bin/mpsde  (after scripts/install-linux.sh)
```

(`--scope user` makes it available in every project.) Then start a session and ask, for
example, "what is `motor` now?" or "make a mod that plots speed and current".

Other MCP clients: run `mpsde mcp` as a stdio server.

## How it works

`mpsde mcp` is a small process the AI session starts. It forwards each tool call through a Unix
socket (`mcp.sock` in MPSDE's settings folder: `~/Library/Application Support/mpsde/` on
macOS, `~/.config/mpsde/` on Linux; readable only by you) to the open
MPSDE window, which answers from its own state. So:

- MPSDE must be open with a project. If several MPSDE windows are open, the first one opened answers.
- Values are what MPSDE read at the last halt (or the last Live sample), the same as on screen.
- The window answers between frames. If it is minimized the system may pause it; a call then
  times out after 10 s.

## Tools

| Tool | What it gives |
|---|---|
| `status` | project, chip, tool, power, target state, where it stopped, status line, build state |
| `watches` | the Watches pane as value trees, what changed, which are live |
| `locals` | call stack with each frame's locals |
| `breakpoints` | breakpoints and their state, hardware breakpoint use |
| `build_log` | build output with levels, parsed errors/warnings (file, line, column); `since` for new lines only |
| `debug_log` | the MDB console; `since` for new lines only |
| `history` | past values of a number as [seconds, value] pairs |
| `variables` | globals and statics in the ELF, or a function's locals |
| `describe` | a variable's type layout: fields, offsets, bitfields, enum values |
| `add_watch`, `remove_watch` | change the Watches pane (you see it too) |
| `build` | run the project's build command |
| `mods` | the mods folder, every mod's state and output, and the mod guide |
| `read_mod_file`, `write_mod_file` | read and write a mod's files; a write answers with the mod's errors |
| `show_mod` | show a mod (turns it on if it was hidden) and bring it to the front |

A session cannot connect, program, run or halt the target, and cannot change the power
setting. Mod buttons can run, halt, step and write variables, but only when you click them.
