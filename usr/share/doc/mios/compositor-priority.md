<!-- AI-hint: Why and how MiOS gives every compositor priority, the fewest processor cores and its graphics memory; what the rights allow, what each make of graphics card supports, the measurements, how to check and switch off. -->
<!-- AI-related: usr/share/mios/mios.toml, src/mios-rs/miosd/src/compositor.rs, src/mios-rs/miosd/src/bin/mios-compositor-exec.rs, usr/share/mios/hyprland/plugins/mios-pacing/fork_guard.hpp, usr/lib/systemd/system/mios-compositor.service -->

# Compositors before everything else

The compositor draws the screen. When it waits for other programs, the pointer and every window stutter.
`mios-compositor.service` (`miosd compositor serve`) looks after every compositor MiOS runs: the desktop, remote, headless
and nested sessions, the greeter and GNOME. All settings are in `[desktop.compositor]` in `mios.toml`.

| What | How |
|---|---|
| **Priority** | The threads that draw get real-time priority 1 (round robin). That is before every ordinary program, behind sound and the kernel. |
| **Cores** | They are pinned to the fewest cores their measured load needs. That is one core on most desktops. More load (4K, HDR, a high refresh rate, several screens) adds a core at once; less load for a minute takes it away. |
| **Graphics memory** | When the card is full, programs outside the sessions, such as AI models, lose their memory there first. The compositor shares this with the programs and games of its session. Nothing is refused memory. |
| **Graphics priority** | A high-priority graphics context, so its work goes before that of games and AI models. |

`miosd compositor status` shows what was measured and set.

## Started programs are not affected

- Priority has "reset on fork": what the compositor starts runs at normal priority.
- Pinned cores are inherited, and the kernel has no reset for that. Hyprland is therefore pinned only while the `mios-pacing`
  plugin is loaded, which gives every started program all cores. The service itself frees the few programs that start another way.
- GNOME has no such guard. It gets priority, but is not pinned.

## It cannot lock up the machine

- A drawing thread that never sleeps for 1.5 seconds gets normal priority until it does.
- A compositor that uses more than half of the processor (drawing without a graphics card) gets normal priority.
- The kernel keeps 5% of every core for ordinary programs.
- The service avoids the core that serves the graphics card's interrupt, and cores that other real-time threads are bound to.
- Stopping the service undoes everything.

## Graphics cards

| Card | Priority | Memory |
|---|---|---|
| **AMD** (`amdgpu`) | The kernel gives it to the program that owns the screen. | Protected. |
| **Intel** (`xe`) | Needs `CAP_SYS_NICE`, see below. | Protected. |
| **Intel** (`i915`) | Needs `CAP_SYS_NICE`, see below. | The driver has no protection. |
| **NVIDIA** | Needs `CAP_SYS_NICE`, see below. | The driver has no protection. |
| **Nouveau** | The driver has no priorities. | Protected. |
| **Virtual machine, WSL** | The host decides. Priority and cores work inside the guest. | The host decides. |

A session that does not own a screen (remote, headless, nested) has normal graphics priority.
Hyprland's log line "Got a high priority context" only says that it asked: Mesa falls back to normal without a word.

The kernel protects the memory of all sessions together, and only while they use no more than the protected amount.
It counts for a session only from its start. After the first installation it is protected from the next login on.

## Rights

- **The service** runs as a user of its own, not as root. It has `CAP_SYS_NICE` (set priority and cores of other programs) and
  `CAP_SYS_PTRACE` (see which program a process is). The system calls that attach to or read another process are blocked.
  One command runs as root when it starts and stops: it sets the protected graphics memory.
  The service needs no secrets: a settings file it may not read (one with passwords, readable only by root and `mios-ai`) is
  left out, and its log names the file.
- **`mios-compositor-exec`** is the only program with a file capability, `cap_sys_nice=p`. It is used only on Intel and NVIDIA
  cards and only by members of the group `video`. It passes the capability to `/usr/bin/Hyprland` with the MiOS session
  configuration and nothing else. Hyprland does not pass it on to what it starts, and the `mios-pacing` plugin gives it up when
  the graphics context exists. With the capability a program can change priority and cores of every program; it can not read
  or change data. A person who can already sign in could use it to slow the machine down. Off: `gpu_priority = false`.

## Measurements

Lost frames per round, as a median, while other programs kept the processor fully busy. Fewer is better.

| | Normal | Priority | Priority, one core | Priority, half a core |
|---|---|---|---|---|
| **Hyprland, 60 Hz**: 8 cores, integrated AMD graphics, 240 frames per round | 4 | 12 | **2** | 12 |
| **Slowest 1% of frames** took at least | 29 ms | 35 ms | **25 ms** | 39 ms |
| **144 Hz**: stand-in compositor in a virtual machine, 1440 frames per round | 1436 | 78 | **48** | |
| **60 Hz**: the same, 600 frames per round | 72 | 22 | **19** | |

- **Half a core** is one of the two hardware threads of a core. Hyprland draws with one thread and hands the work to the card
  with another, so it always gets both (`min_threads = 2`).
- Priority with and without pinning are equal within the spread between rounds (0 to 13 pinned, 0 to 106 unpinned in the first
  row). Pinning does no harm there, and it keeps the compositor away from the other cores.
- The virtual machine rows count only rounds in which its host took away at most 3% of the processor (one to three each). A
  host that takes away more costs frames in every mode; the service then sees that the compositor waits and gives it more cores.
- A normal desktop (1920x1080, 60 Hz) uses 14 to 27% of one hardware thread, 41% at its busiest. That is one core.
- Not measured: 4K, HDR and several screens, and Intel and NVIDIA cards. Their number of cores comes from the same measurement
  on the machine itself.

## Check and switch off

```
miosd compositor status                                  # what it measured and set
systemctl status mios-compositor.service
sudo systemctl disable --now mios-compositor.service     # everything back to normal at once
```
