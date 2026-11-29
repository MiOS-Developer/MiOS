# Brief: convert this MiOS-Xbox Blade to a Headless Blade, live, with an Xbox-mode toggle back

You are an agent running **locally on the MiOS-Xbox Blade** (Windows host, tailnet name `mios-1`, account `admin`).
The operator is remote. The graphical Windows/Xbox desktop session(s) are **locked** and must stay **logged in**.

## Hard rules
- **No reboot. No logoff.** Do not end, sign out or disconnect any logged-in session (`query user` / `quser` lists them). Do not kill `winlogon.exe`, `csrss.exe`, `lsass.exe`, `dwm.exe` or `LogonUI.exe`, or any session-0 system process.
- **Keep remote access alive** the whole time. Never stop or disable these:
  - `sshd`
  - Tailscale (`Tailscale` service, `tailscaled`/`tailscale-ipn`)
  - `WinRM`
  - `TermService` (RDP)
  - `LanmanServer`
  - Hyper-V / VM services (`vmms`, `vmcompute`, `hns`)
  - WSL / `LxssManager` (if present)
  - the `podman-MiOS-DEV` machine
  - networking (`Dhcp`, `Dnscache`, `NlaSvc`, `nsi`, `BFE`, `mpssvc`)
  - `EventLog`, `Winmgmt`, `RpcSs`, `Schedule`, `CryptSvc`
  - `wuauserv`: leave its start type as it is
- **Snapshot before every change.** Everything must be restorable by one command.
- If the operator's MiOS checkout is present, read its `CLAUDE.md` and `AGENTS.md`. They are under `C:\MiOS`, `C:\mios-bootstrap` or `%USERPROFILE%`. Follow MiOS conventions: SSOT in `usr/share/mios/mios.toml` `[windows.xbox.*]`, no hardcoded tunables, and no new PowerShell-as-program for anything that ships in the OS repo. This brief's live actions are operator-requested host operations, not OS-repo code.

## Steps
1. **Inventory.** Write it to `C:\ProgramData\MiOS\headless\snapshot-<UTC timestamp>.json`, and also write it as `snapshot-latest.json`. Record:
   - `quser` output
   - every process: name, session id, path, command line
   - every service: name, status, StartType
   - Run / RunOnce keys and Startup folders, for HKLM and for each logged-in user hive
   - scheduled tasks that are enabled
   - the active power plan, plus monitor/sleep/hibernate timeouts (`powercfg /q`)
   - Windows optional features (`Get-WindowsOptionalFeature -Online`) and capabilities
   - Game Bar / Game Mode / Xbox registry values (`HKCU\Software\Microsoft\GameBar`, `HKCU\System\GameConfigStore`)
   - which process listens on TCP 22 (`Get-NetTCPConnection -LocalPort 22 -State Listen`)
2. **Go headless live.** Do this without touching the sessions' existence.
   - Stop GUI-only user apps in the locked session(s):
     - Xbox app / `XboxPcApp`, `GameBar`, `GameBarFTServer`
     - widgets (`Widgets`, `WidgetService`)
     - `msedge` background processes, Teams/OneDrive/Phone Link if running
     - `SearchHost`, `StartMenuExperienceHost`, `TextInputHost`
     - Steam/launchers
     - `explorer.exe` *only if the operator confirms*. Killing the shell does not log off, but default to keeping it.
   - Stop the desktop-only services and set them to **Manual**, not Disabled, so Xbox mode can return:
     - `XblAuthManager`, `XblGameSave`, `XboxNetApiSvc`, `XboxGipSvc`
     - `GamingServices`, `GamingServicesNet`, `BcastDVRUserService*`
     - `WSearch`, `SysMain`, `DiagTrack`, `dmwappushservice`, `Spooler`, `WpnUserService*`
     - `TabletInputService`, `MapsBroker`, `RetailDemo`, `Fax`
     - Leave anything you are unsure of, and list it.
   - Disable the auto-start entries (Run keys, Startup items, scheduled tasks) for those apps. Each entry must be recorded in the snapshot.
   - Power: no sleep or hibernate on AC (`powercfg /change standby-timeout-ac 0`, `hibernate-timeout-ac 0`), monitor off after 1 minute, and the High performance / Ultimate plan if present.
   - Game Mode and Game Bar off (registry values, recorded in the snapshot).
3. **Windows components.** Disable the optional features and capabilities that are desktop-only and safe to drop, such as the Xbox Game Bar–related items, `Printing-*`, `WorkFolders-Client`, `MediaPlayback` and `WindowsMediaPlayer`. Use `-NoRestart`. Disabling a feature normally needs a reboot to finish. **Do not reboot.** Report exactly which features are now *pending reboot*.
4. **tmux-os login for SSH.** Make SSH logins land in the MiOS tmux-os session.
   - Set `HKLM\SOFTWARE\OpenSSH\DefaultShell` to a small launcher. It should start or attach the MiOS tmux-os session, in this order:
     1. Inside the MiOS-DEV machine, if `podman machine ssh MiOS-DEV` or the native MiOS-Tmux for Windows is available, run `tmux new -A -s mios`.
     2. Otherwise, a plain `pwsh` / `powershell`.
   - Keep `ssh admin@<blade> -t powershell` working as the escape hatch.
   - Record the previous DefaultShell in the snapshot.
5. **The toggle.** Write `C:\ProgramData\MiOS\headless\mios-blade-mode.ps1` with:
   - `-Mode headless` re-applies steps 2–4.
   - `-Mode xbox` restores everything from `snapshot-latest.json`: service start types and states, Run / Startup / scheduled-task entries, the power plan and timeouts, Game Mode / Game Bar values, and the previous OpenSSH DefaultShell. It also re-enables any features step 3 disabled; that change is pending reboot, which is fine.
   - `-Mode status` prints the current mode.
   Run `-Mode status` after step 4 and show the output. Do **not** run `-Mode xbox` unless asked.
6. **Report back** to the operator, and to remote session `session_01LbqTYTnLHfJzAY3et5LFtk` if you can reach it. Include:
   - the snapshot path
   - what was stopped or disabled, and what was left alone and why
   - the features pending reboot
   - current RAM/CPU use, before and after
   - the exact restore command: `powershell -ExecutionPolicy Bypass -File C:\ProgramData\MiOS\headless\mios-blade-mode.ps1 -Mode xbox`
   - what process owns TCP 22

## Afterwards
The remote session will turn the toggle into a SSOT-driven `mios blade mode headless|xbox` verb in the MiOS repo, with the lists declared under `[windows.xbox.*]`. Keep your snapshot format plain JSON so it can be read back.
