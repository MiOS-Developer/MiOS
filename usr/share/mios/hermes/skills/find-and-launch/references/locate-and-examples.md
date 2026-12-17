<!-- AI-hint: Reference for the find-and-launch Hermes skill: NTFS index query syntax, generative app-name resolution on Linux and Windows, the shell launch paths that fail from the agent uid, the locate anti-patterns and worked examples.
     AI-related: /usr/share/mios/hermes/skills/find-and-launch/SKILL.md, mios-launch, mios-launcher -->

# find-and-launch reference

## NTFS / Windows file-search query syntax

`windows_file_search` (and the Windows half of `find_file_fast`) query the
live NTFS index. It is never stale, so prefer it over any cached inventory
when an install might be new.

| Want | How |
| --- | --- |
| Substring on the filename | plain `query`, e.g. `windows_file_search(query="<name>")` |
| A specific extension | pass `ext`, e.g. `windows_file_search(query="<name>", ext="exe")` |
| Executable or shortcut | `ext="exe"`, then retry `ext="lnk"` (Start Menu shortcuts often resolve when the bare .exe does not) |
| Narrow to a folder | include a path fragment in `query` (a `steamapps` or `Program Files` substring) |
| Disambiguate many hits | enumerate with `list_installed_apps()` first, or show the candidates and ask |

When you do not know which drive or OS holds the file, use
`find_file_fast(query, ext?)`: one call across the Linux FHS and every
mounted Windows drive.

## Resolving a fuzzy app name

Resolution is generative on both OSes; there is no name-to-path table.

- **Linux:** the app is its flatpak app-id or XDG .desktop id. The launch
  target is the .desktop `Exec` key (full path, else `$PATH`).
  `app_search` / `list_installed_apps` read the live `flatpak list` and
  `/usr/share/applications`.
- **Windows:** a bare name resolves through the App Paths registry
  (`HKCU`/`HKLM\SOFTWARE\Microsoft\Windows\CurrentVersion\App Paths\<name>.exe`),
  then the System32 / Windows system dirs, then the Start Menu, then the
  NTFS file index. `resolve_launch_command` runs this chain; `app_search`
  exposes it for resolve-without-launch.

## Launch paths that fail from the agent uid

| Do not | Why |
| --- | --- |
| `powershell_run: wsl <app>` | The agent is already inside WSL; there is no `wsl` binary in its PATH |
| `powershell_run: cmd /c start <app>` | `cmd.exe` lives at `/mnt/c/Windows/System32/cmd.exe`; the agent uid cannot exec DrvFs binaries ("Permission denied") |
| `powershell_run: powershell ...` | Same DrvFs exec wall as cmd.exe; "command not found" in the agent's PATH |
| `run_sandboxed_code: steam://...` | A URI is not a shell command; bash exits 127 |
| `run_sandboxed_code: flatpak run ...` | The agent's user session is not the operator's; flatpak inherits the wrong WAYLAND_DISPLAY and the window never surfaces |
| `open_url https://...` for an app | `open_url` is for URLs/URIs, not native app windows; its CDP backend (port 9222) is up only when the operator runs chromedev |

The launcher broker exists to bypass all of these, and
`launch_windows_app` uses it.

## Locate anti-patterns

| Do not | Instead |
| --- | --- |
| Assume `/mnt/c/Windows/System32/<x>.exe` or any fixed path | `find_file_fast` / `windows_file_search` resolve it live |
| Run a raw recursive scan (`find / -name ...`, `Get-ChildItem -Recurse`, `dir /s`) from the agent uid | `linux_file_search` (plocate in the broker context) / `windows_file_search` (the NTFS index): far faster, no FS lock |
| Keep a mental list of "known apps" | `list_installed_apps` is the inventory and `app_search` the resolver; both read the live system |
| Claim "X is not installed" without querying | run `windows_file_search` / `find_file_fast` first; only the live index can confirm a negative |
| Fabricate a path when a tool is unreachable | fall back to another tool and, if all fail, say so |

## Launch examples

```
# "open BeamNG"
launch_windows_app(name="beamng")
# -> {"success": true, "target": "steam://rungameid/284160", ...}

# "launch wallpaper engine"
launch_windows_app(name="wallpaper engine")
# -> {"success": true, "target": "steam://rungameid/431960", ...}

# "open chromedev"
launch_windows_app(name="chromedev")
# -> {"success": true, "target": "/usr/bin/flatpak run --branch=stable com.google.ChromeDev", ...}

# "open the cockpit dashboard"
launch_windows_app(name="cockpit")
# -> {"success": true, "target": "https://localhost:9090", ...}

# "launch notepad"
launch_windows_app(name="notepad")
# -> {"success": true, "target": "/mnt/c/Windows/System32/notepad.exe", ...}

# retry after "it didn't open" (prior turn tried Epiphany)
launch_windows_app(name="epiphany")
verify_launch(app="epiphany")
```

## Locate examples

```
# "where is the agent-pipe server?"
linux_file_search(query="server.py", path="/usr/lib/mios/agent-pipe")

# "is VSCodium installed?"
app_search(query="codium")            # -> launch target if present, else candidates

# "find the chrome executable on Windows"
windows_file_search(query="chrome", ext="exe")
#   if the Windows index is unreachable -> app_search(query="chrome")  (Start Menu / App Paths)

# "is <game> on disk anywhere?" (authoritative; never answer no without this)
windows_file_search(query="<game>", ext="exe")   # then retry ext="lnk" if empty

# "find a file but I'm not sure which drive it's on"
find_file_fast(query="invoice", ext="pdf")

# "list everything I can launch"
list_installed_apps()

# "have we fixed the executor hang before?"
knowledge_search(query="executor window enumeration hang")
```
