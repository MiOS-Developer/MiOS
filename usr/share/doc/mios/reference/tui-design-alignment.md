<!-- AI-hint: Inventory of the MiOS terminal surfaces and how each aligns with the shared TUI design tokens in mios_tui_design.py (glyph mode, title bars, selectors).
     AI-related: usr/lib/mios/mios_tui_design.py -->
# MiOS TUI design alignment (#3823)

Shared tokens: `usr/lib/mios/mios_tui_design.py` (`mode()` = nerd | unicode | ascii via `MIOS_TUI_GLYPHS`, `TERM`, locale, `MIOS_NERD_FONT=1`).
`python3 mios_tui_design.py --snapshot` prints title bars at 120/80/48 columns in all modes; `--cols N --selector TITLE [FOOTER] < items` renders a selector.

## Surface inventory

| Surface | Platform | Status |
|---|---|---|
| Dashboard / sysinfo panels (`mios-mon.py`, `mios-dashboard`) | Linux, WSL | tokens applied (rounded/ASCII box, focus border, padding) |
| Agent views (`mios_agent_tui.py`) | Linux, WSL | focus cues (commit 147f29a3c0); further edits owned by lane-3821 |
| Launcher candidate lists (`mios-launch`) | Linux, WSL | selector renderer applied (ambiguous / closest candidates) |
| `mios-share-picker` | Linux | thin exec wrapper, no TUI of its own |
| Workspace system-monitor strip (`mios-sysmon-line`) | Linux, WSL | lane-3821; should consume `glyphs(mode())` and `tokens()` |
| tmux theme / pane headers (Rust-generated) | Linux, WSL | remaining, no edits |
| PowerShell / Windows console surfaces | Windows | remaining (ASCII mode applies by default under conhost) |

## Snapshots (launcher selector; nerd private-use glyphs omitted by viewer)

```
== nerd 80c
▌Launcher: ambiguous                                                        3
▌ Steam
  Steam Link
  SteamVR Beta with a very long display name for clipping
  Re-run with the exact display name
== nerd 40c
▌Launcher: ambiguous
▌ Steam
  Steam Link
  SteamVR Beta with a very long display…
  Re-run with the exact display name
== ascii 80c
|Launcher: ambiguous >                                                      < 3
| Steam
  Steam Link
  SteamVR Beta with a very long display name for clipping
  Re-run with the exact display name
== ascii 40c
|Launcher: ambiguous
| Steam
  Steam Link
  SteamVR Beta with a very long display~
  Re-run with the exact display name
```
