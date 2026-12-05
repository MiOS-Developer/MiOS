<!-- AI-hint: Chapter 68: Living Wallpaper WebGL Shaders, FOSS Licensing & Real-Time Theme Synchronization. -->
# <a name="68_living_wallpaper_shaders_and_ssot_theme_engine"></a>Chapter 68: Living Wallpaper WebGL Shaders, FOSS Licensing & Real-Time Theme Synchronization

> Part I: User Experience & Theming of the [MiOS manual](../manual.md).
> Path Reference: `/usr/share/doc/mios/manual.md#68_living_wallpaper_shaders_and_ssot_theme_engine`

#### Overview

Under Architectural Law 8 (SSOT-AS-SYSTEM-DOTFILES / ADR-0010), `mios.toml` is the single source of truth projecting visual appearance, palettes, and dotfiles across Linux, Windows, and virtualized surfaces.

#### <a name="68_living_wallpaper_shader"></a>68.1 GPU-Accelerated Living Wallpaper Shaders

* **Self-Authored Shaders**: 40-line zero-dependency WebGL/WGSL shaders running on Mesa Vulkan iGPUs.
* **FOSS License Filter**: Strictly enforces OSI compliance; packages with Commons Clause or commercial restrictions (e.g. `neat`) are disqualified.
* **System Load Adaptation**: Wallpaper wave velocity and particle dynamics adapt in real-time to host CPU and GPU utilization uniforms (`u_load`, `u_speed`).
* **Degrade-Open Ladder**: Animated GPU shader $	o$ static SSOT gradient JPG $	o$ solid accent color.

#### <a name="68_live_theme_sync"></a>68.2 Real-Time Multi-Surface Theme Synchronization

When the operator changes palette colors in the Portal:
1. Updates write to PostgreSQL and materialize `mios.toml`.
2. `mios-theme-render` projects GTK CSS, Windows Registry entries, and terminal configs.
3. SIGHUP signals reload running daemons (tmux, btop, Hyprland).
4. WebGL uniform updates stream over IPC to `mios-wallpaperd` for instant visual transition with zero application restarts.

#### <a name="68_every_kind_of_program"></a>68.3 How every kind of program gets the look

The values are `[colors]`, `[theme]` (dark or light, font, opacity, cursor, shapes) and `[appearance]`. At a login, and when a layer of `mios.toml` changes (`mios-shell-settings.path`), `mios-theme-render --gtk --qt --settings` gives them to all programs. Programs that are already open follow dark or light, accent, fonts and cursor at once, and colors when they are started again.

| Kind of program | Where the look comes from |
| --- | --- |
| GTK 4 and libadwaita | `~/.config/gtk-4.0`: libadwaita's own CSS variables. Never `GTK_THEME` or `ADW_DEBUG_COLOR_SCHEME` |
| GTK 3 | the adw-gtk3 theme with the colors of `~/.config/gtk-3.0` |
| Qt 6 and Qt 5 | qt6ct and qt5ct: a KDE color scheme, the shapes as a style sheet, the font |
| KDE programs | the same color scheme in `~/.config/kdeglobals` |
| Hyprland's own windows (what to share, questions) | `~/.config/hypr/hyprtoolkit.conf` |
| Chrome and Chromium | their GTK theme, which they use because `XDG_CURRENT_DESKTOP` also names GNOME for them |
| Electron | dark or light, from the settings portal. The rest is drawn by the program |
| MiOS Portal and Zen | `mios-dotfiles-render` (`portal-*`) and `mios-theme-render --web` |
| Flatpak programs | the same files, shared into the sandbox, and the settings portal (`[flatpak.overrides.global]`) |
| Programs on XWayland | the same files of their toolkit |

Qt windows are opaque: Qt's own styles have no see-through windows, so the glass shows at their edge only. Programs that draw themselves (Spotify, Steam, games) keep their own look inside the window. Windows programs in Wine keep Wine's look.

MiOS has one set of colors. With `[theme].mode = "light"` programs are asked for their light side, but their windows keep the colors of `[colors]`, and text on them stays readable. Websites in the MiOS Portal and Zen lie on the MiOS background, so they stay dark until `[colors].bg` is a light color.
