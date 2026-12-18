---
name: find-and-launch
description: |
  Locate files and apps on a MiOS host and launch any app, game, URL
  or service. Load it for "launch / open / start / run X" (a Windows
  .exe, a Steam/Epic/Xbox game, a flatpak, an RPM .desktop entry or an
  internal MiOS service URL), for launch retries ("it didn't open",
  "try again"), and for "where is X", "is X installed", "find the X
  config" or any step that needs a concrete path. MiOS spans the Linux
  FHS and the Windows drives (/mnt/<drive>, App Paths, Start Menu, the
  NTFS index); each has a discovery tool. Discover by querying the live
  system, never by guessing a path, and never claim "not found" before
  a real query came back empty. Launch only through the native
  launch_windows_app tool and confirm with verify_launch; never shell
  out to wsl, cmd, powershell, xdg-open, flatpak run or steam.exe
  yourself, because the agent uid cannot reach the operator session.
metadata:
  hermes:
    requires_tools:
      - launch_windows_app
      - resolve_launch_command
      - verify_launch
      - find_file_fast
      - app_search
      - list_installed_apps
      - linux_file_search
      - windows_file_search
      - knowledge_search
      - tool_search
---
<!-- AI-hint: Hermes skill that locates files and apps across the Linux FHS and the Windows drives (find_file_fast, app_search, list_installed_apps, linux_file_search, windows_file_search) and launches anything through launch_windows_app plus verify_launch via the operator-side launcher broker; query syntax, resolution order and examples live in references/.
     AI-related: /usr/share/mios/hermes/skills/find-and-launch/SKILL.md._, /usr/share/mios/hermes/skills/find-and-launch/references/locate-and-examples.md, mios-launch, mios-launcher, /usr/lib/mios/agent-pipe
     AI-functions: launch_windows_app, resolve_launch_command, verify_launch, app_search, find_file_fast, windows_file_search, linux_file_search, list_installed_apps -->

# Find and launch on MiOS

> _MiOS-managed: seeded from
> /usr/share/mios/hermes/skills/find-and-launch/SKILL.md._

Query syntax, name resolution order, the full "do not" tables and worked
examples are in `references/locate-and-examples.md`
(`skill_view name=find-and-launch file_path=references/locate-and-examples.md`).

## Rules

1. **Launch with one tool.** For any launch intent the first (and usually
   only) call is `launch_windows_app(name="<exact-or-substring>")`. It
   resolves through the mios-launch chain (service alias -> URL/URI ->
   Windows GUI shortname -> games inventory -> MiOS shim -> Linux GUI ->
   plain CLI) and dispatches through the operator-side launcher broker
   (`/run/mios-launcher/launcher.sock`), which has the WSL interop env and
   Windows ACL access the agent uid lacks. Trust the tool.
2. **Never shell out to launch.** `wsl`, `cmd /c start`, `powershell`,
   `flatpak run`, a bare `steam://` URI in a shell, or `open_url` for a
   native app all fail from the agent uid (see the reference for why each
   one fails). Use them only when the operator says verbatim to run that
   raw shell command with `powershell_run`.
3. **Discover, never guess.** Every "where is X / is X installed" question
   has a tool that queries the live system. Act on the concrete path it
   returns. When unsure which tool, start with `find_file_fast`.
4. **Never fabricate a negative.** Say "X is not installed" or "I searched
   Steam and found nothing" only after the matching tool really ran. The
   NTFS index (`windows_file_search`, or `find_file_fast` across drives)
   covers every mounted Windows drive and is authoritative.
5. **Act this turn.** A launch intent is a command. Call the tools and
   report their real result. Do not print a command for the operator to
   run, and do not ask "would you like me to launch it now?".

## Pick the tool

| You want | Tool | Covers |
| --- | --- | --- |
| Launch an app, game, URL or service | `launch_windows_app(name)` | the whole mios-launch chain via the broker |
| The resolved target without running it | `resolve_launch_command(name)` | App Paths registry, System32, Start Menu, NTFS index, .desktop `Exec` |
| Confirm a launch surfaced | `verify_launch(app)` | returns `{launched, verdict}` from the window verifier |
| An app to launch (any OS) | `app_search(query)` | flatpak ids, .desktop, `$PATH` CLIs, Start Menu, App Paths, games, MiOS shims |
| The full app inventory | `list_installed_apps()` | every Linux and Windows app; use to disambiguate |
| A file on the Linux side | `linux_file_search(query, ext?, path?, type?)` | plocate/locate/find over the FHS, offline |
| A file on the Windows side | `windows_file_search(query, ext?)` | the live NTFS index on every mounted drive |
| A file on either side | `find_file_fast(query, ext?)` | one call across the FHS and the Windows drives |
| Prior knowledge or a skill | `knowledge_search(query)` | notes and skills, not disk files |
| A tool you cannot name | `tool_search(query)` | discover it at runtime instead of guessing |

## Launch, then verify

```
launch_windows_app(name="<name>")   # -> {"success": true, "target": "...", ...}
verify_launch(app="<name>")         # -> {"launched": true, "verdict": "presented"}
```

- `launched: true`: report success and stop. Do not re-fire.
- `launched: false`: read the error and recover once: locate the app
  (`windows_file_search` / `find_file_fast`), resolve it with
  `resolve_launch_command`, retry `launch_windows_app` with the discovered
  path, or `focus_window` for a hidden window. Re-verify once and report
  honestly, without asking permission.
- Unsure which dispatch shape a name takes: call
  `resolve_launch_command(name=...)` first, then launch and verify.
- Several candidates (exit_code=2, stderr lists matches): call again with
  a more specific name from the list, or show the candidates and ask.
- `success=false` with "no resolution" in stderr: only then search the
  disk (`windows_file_search`, `find_file_fast`), resolve the found path,
  and retry the launch with it.

## Retry and "it didn't launch" follow-ups

Follow-up and retry phrases are listed in SSOT `[routing].launch_followup_phrases`
and `launch_retry_phrases`.

1. The app is the one from the immediately prior launch turn; take it
   from the carried session context or scratchpad. Never answer "I need
   the name of the application".
2. Call `launch_windows_app(name="<that app>")` again, then
   `verify_launch(app="<that app>")`, and report the real verdict.
3. Only with no prior target in this session, read
   `/var/lib/mios/scratch/agent-nudges.md` and
   `/var/lib/mios/daemon/launch_failures.json`, and ask the operator only
   if both are empty.

Never answer a retry follow-up with launch advice and a permission question.

## Locating a path you do not know

1. Inventory: `list_installed_apps()` / `app_search(query)`.
2. Live index: `windows_file_search(query, ext="exe")`, then retry with
   `ext="lnk"`; use `find_file_fast` when the OS is unknown.
3. Resolve: `resolve_launch_command(name=...)` or pass the found path.
4. Launch and `verify_launch(...)`.

Pre-resolve with `app_search` / `find_file_fast` only when you need the
path itself (to read or edit a file, pass an argument, or disambiguate).

## When a search or index fails

- `windows_file_search` reports the index unreachable: fall back to
  `linux_file_search` (FHS), `find_file_fast` (cross-drive) and
  `app_search` / `list_installed_apps` (Start Menu and App Paths). Tell the
  operator the Windows file index is unavailable only if a Windows file
  still cannot be found.
- Several candidates: show them and ask; never pick one.
- Empty result: widen the query (drop the extension, shorter substring),
  try another spelling, the other extension (`exe` <-> `lnk`) and the other
  OS's tool, then report honestly.
- Never run a raw recursive scan (`find / -name`, `Get-ChildItem -Recurse`,
  `dir /s`) from the agent uid, and never keep a private list of "known
  apps"; the inventory and resolver read the live system.
