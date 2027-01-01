// AI-hint: SSOT tmux theme renderer deriving active pane styles and status bar formatting from mios.toml [colors] and [theme.tmux] (ADR-0021 gen category).
// AI-doc: usr/share/doc/mios/manual/tools.md
// AI-related: usr/share/mios/mios.toml, usr/share/mios/tmux/mios-theme.tmux.conf, tools/sync-generated.sh, automation/98-drift-checks.sh, tools/native/mios-unit-gen/src/tmux_os.rs

#![forbid(unsafe_code)]

use std::collections::BTreeMap;
use std::env;

#[derive(Debug, Clone)]
pub struct PromptSettings {
    pub powerline_left: String,
    pub powerline_right: String,
    pub powerline_right_soft: String,
}

#[derive(Debug, Clone)]
pub struct IconSettings {
    pub icon_os: String,
    pub icon_terminal: String,
    pub icon_time: String,
    pub icon_date: String,
    pub icon_user: String,
}

#[derive(Debug, Clone)]
#[allow(dead_code)]
pub struct TmuxThemeEngine {
    pub style: String,
    pub status_position: String,
    pub pane_background: String,
    pub status_background: String,
    pub glyph_mode: String,
    pub font: String,
    pub status_interval_s: i64,
    pub palette: BTreeMap<String, String>,
    pub prompt: PromptSettings,
    pub icons: IconSettings,
    pub is_transparent: bool,
    pub border_options: Vec<(String, String)>,
    pub workspace_startup: Option<String>,
    /// [theme.tmux].truecolor_terms: client TERM patterns granted 24-bit colour (terminal-features RGB, terminal-overrides Tc).
    pub truecolor_terms: Vec<String>,
    /// [theme.tmux].remote_truecolor_terms: TERM patterns a remote (SSH) client attaches as `remote_term` instead.
    pub remote_truecolor_terms: Vec<String>,
    pub remote_term: String,
    /// [theme.tmux].narrow_cols: clients narrower than this get the compact status line (0 = always the wide one).
    pub narrow_cols: i64,
    /// [theme.tmux].narrow_sysmon_cols: column budget of the compact sysmon segment (items past it drop from the end).
    pub narrow_sysmon_cols: i64,
    /// The status line runs /usr/libexec/mios/mios-sysmon-line: Linux only (render-host-tmux clears it).
    pub sysmon: bool,
    /// [theme.tmux].workspace_hooks: tmux events that run the workspace auto-split (guarded per session).
    pub workspace_hooks: Vec<String>,
    /// [theme.tmux.console]: named colours and the TERM patterns of Linux-console clients.
    pub console: ConsoleSettings,
    /// tmux format: true for a session pickers may list ([terminal.sessions].hidden_session_prefixes).
    pub visible_session: String,
    pub agent_hud: Option<AgentHud>,
    pub header: Option<HeaderSettings>,
}

/// Agent-only status selection and bounded native segment command from the SSOT.
#[derive(Debug, Clone)]
pub struct AgentHud {
    pub selector: String,
    pub command: String,
}

impl AgentHud {
    fn from_toml(doc: &toml::Value) -> Result<Option<Self>, String> {
        let tmux = &doc["theme"]["tmux"];
        let Some(agent) = tmux.get("presets").and_then(|p| p.get("agent")) else {
            return Ok(None);
        };
        if agent.get("enabled").and_then(toml::Value::as_bool) != Some(true) {
            return Ok(None);
        }
        for (key, allowed) in [
            (
                "segments",
                &[
                    "identity",
                    "state",
                    "relay",
                    "permission",
                    "worktree",
                    "result",
                ][..],
            ),
            ("compact_segments", &["identity", "state", "unread"][..]),
        ] {
            let actual = agent
                .get(key)
                .and_then(toml::Value::as_array)
                .ok_or("missing agent HUD segments")?;
            if actual.len() != allowed.len()
                || actual
                    .iter()
                    .filter_map(toml::Value::as_str)
                    .collect::<Vec<_>>()
                    != allowed
            {
                return Err(format!(
                    "agent HUD {key} must contain only its documented operational fields"
                ));
            }
        }
        let safe = |s: &str| {
            !s.is_empty()
                && s.len() <= 160
                && s.bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b" _-.*?/".contains(&b))
        };
        let mut conditions = vec!["#{!=:#{@mios-agent-kind},}".to_string()];
        for (key, field, op) in [
            ("session_patterns", "session_name", "m"),
            ("window_names", "window_name", "=="),
        ] {
            for v in agent
                .get(key)
                .and_then(toml::Value::as_array)
                .ok_or("missing agent selectors")?
            {
                let v = v
                    .as_str()
                    .filter(|s| safe(s))
                    .ok_or("unsafe agent selector")?;
                conditions.push(format!("#{{{op}:{v},#{{{field}}}}}"));
            }
        }
        if let Some(profiles) = tmux
            .get("preset_by_profile")
            .and_then(toml::Value::as_table)
        {
            for (profile, preset) in profiles {
                if !safe(profile) || preset.as_str() != Some("agent") {
                    return Err("invalid preset_by_profile".into());
                }
                if tmux.get("profile").and_then(toml::Value::as_str) == Some(profile) {
                    conditions.push("1".into());
                }
                for key in ["@mios-profile", "MIOS_PROFILE"] {
                    conditions.push(format!("#{{==:#{{{key}}},{profile}}}"));
                }
            }
        }
        let selector = conditions
            .into_iter()
            .reduce(|a, b| format!("#{{||:{a},{b}}}"))
            .unwrap();
        let binary = doc["mcp"]["agents"]["binary"]
            .as_str()
            .filter(|s| s.starts_with('/') && !s.contains([' ', '*', '?']) && safe(s))
            .ok_or("invalid agent binary")?;
        let directory = doc["mcp"]["agents"]["state_directory"]
            .as_str()
            .filter(|s| {
                safe(s)
                    && !s.contains([' ', '*', '?'])
                    && !s.starts_with('/')
                    && !s.split('/').any(|p| p == "..")
            })
            .ok_or("invalid relay state directory")?;
        let budget = agent
            .get("budget_ms")
            .and_then(toml::Value::as_integer)
            .filter(|n| (10..=1000).contains(n))
            .ok_or("invalid HUD budget_ms")?;
        let interval = tmux["status_interval_s"]
            .as_integer()
            .filter(|n| *n > 0)
            .ok_or("invalid status interval")?;
        let limit = doc["mcp"]["agents"]["max_state_bytes"]
            .as_integer()
            .filter(|n| *n > 0)
            .ok_or("invalid relay state budget")?;
        Ok(Some(Self { selector, command: format!("{binary} --status-segment #{{q:pane_id}} --socket #{{q:socket_path}} --interval {interval} --budget-ms {budget} --state-directory {directory} --max-bytes {limit}") }))
    }
}

/// Shared tiled and popup headers. Values are inert SSOT text, never tmux commands.
#[derive(Debug, Clone)]
pub struct HeaderSettings {
    controls: Vec<String>,
    pane_controls: Vec<String>,
    floating_controls: Vec<String>,
    title_fill: String,
    title_text: String,
    title_label_fill: String,
    title_label_text: String,
    control_glyphs: BTreeMap<String, String>,
    control_colors: BTreeMap<String, String>,
    status_glyphs: BTreeMap<String, String>,
    status_colors: BTreeMap<String, String>,
    ascii: BTreeMap<String, String>,
    apps: BTreeMap<String, (String, String)>,
    app_glyph: String,
    app_ascii: String,
}

impl HeaderSettings {
    fn from_toml(doc: &toml::Value) -> Result<Option<Self>, String> {
        let Some(h) = doc["theme"]["tmux"].get("header") else {
            return Ok(None);
        };
        let inert = |v: &toml::Value| -> Result<String, String> {
            let s = v.as_str().ok_or("header value must be text")?;
            if s.is_empty()
                || s.len() > 64
                || s.chars().any(|c| c.is_control() || "#'\"\\,{}".contains(c))
            {
                return Err("unsafe tmux header text".into());
            }
            Ok(s.into())
        };
        let table = |name: &str| -> Result<BTreeMap<String, String>, String> {
            h.get(name)
                .and_then(toml::Value::as_table)
                .ok_or_else(|| format!("missing header {name}"))?
                .iter()
                .map(|(k, v)| Ok((k.clone(), inert(v)?)))
                .collect()
        };
        if h.get("align").and_then(toml::Value::as_str) != Some("centre") {
            return Err("header align must be centre".into());
        }
        let controls = h
            .get("controls")
            .and_then(toml::Value::as_array)
            .ok_or("missing header controls")?
            .iter()
            .map(inert)
            .collect::<Result<Vec<_>, _>>()?;
        let allowed = ["close", "park", "zoom", "float"];
        let unique = controls.iter().collect::<std::collections::BTreeSet<_>>();
        if controls.len() != allowed.len()
            || unique.len() != controls.len()
            || controls.iter().any(|s| !allowed.contains(&s.as_str()))
        {
            return Err("header controls must contain close, park, zoom and float once".into());
        }
        let scoped_controls = |key: &str, fallback: &[&str]| -> Result<Vec<String>, String> {
            let values = match h.get(key) {
                Some(v) => v
                    .as_array()
                    .ok_or("header control subset must be an array")?
                    .iter()
                    .map(inert)
                    .collect::<Result<Vec<_>, _>>()?,
                None => fallback.iter().map(|v| v.to_string()).collect(),
            };
            let count = values
                .iter()
                .collect::<std::collections::BTreeSet<_>>()
                .len();
            if !(2..=3).contains(&values.len())
                || count != values.len()
                || values
                    .iter()
                    .any(|v| !matches!(v.as_str(), "close" | "zoom" | "float"))
            {
                return Err(format!("invalid native control subset: {key}"));
            }
            Ok(values)
        };
        let pane_controls = scoped_controls("pane_controls", &["close", "zoom"])?;
        let floating_controls = scoped_controls("floating_controls", &["close", "zoom", "float"])?;
        let title_token = |setting: &str, fallback: &str| -> Result<String, String> {
            let reference = h
                .get(setting)
                .and_then(toml::Value::as_str)
                .unwrap_or(fallback);
            let key = reference
                .strip_prefix("colors.")
                .ok_or("title colour must reference colors")?;
            if doc["colors"]
                .get(key)
                .and_then(toml::Value::as_str)
                .is_none()
            {
                return Err(format!("unknown title colour token {key}"));
            }
            Ok(key.to_owned())
        };
        let title_fill = title_token("title_fill", "colors.accent")?;
        let title_text = title_token("title_text", "colors.fg")?;
        let title_label_fill = title_token("title_label_fill", "colors.bg")?;
        let title_label_text = title_token("title_label_text", "colors.fg")?;
        let control_glyphs = table("control_glyphs")?;
        let control_colors = table("control_colors")?;
        let status_glyphs = table("status_glyphs")?;
        let status_colors = table("status_colors")?;
        let ascii = table("ascii_fallback")?;
        for key in &controls {
            if !control_glyphs.contains_key(key)
                || !control_colors.contains_key(key)
                || !ascii.contains_key(key)
            {
                return Err(format!("missing header control {key}"));
            }
        }
        for key in [
            "running", "queued", "waiting", "blocked", "parked", "error", "done", "unknown",
        ] {
            if !status_glyphs.contains_key(key)
                || !status_colors.contains_key(key)
                || !ascii.contains_key(key)
            {
                return Err(format!("missing header state {key}"));
            }
        }
        for key in status_glyphs.keys() {
            if ![
                "running", "queued", "waiting", "blocked", "parked", "error", "done", "unknown",
            ]
            .contains(&key.as_str())
            {
                return Err("unknown header state".into());
            }
        }
        for reference in control_colors.values().chain(status_colors.values()) {
            let key = reference
                .strip_prefix("colors.")
                .ok_or("header colours must reference colors tokens")?;
            if doc
                .get("colors")
                .and_then(|c| c.get(key))
                .and_then(toml::Value::as_str)
                .is_none()
            {
                return Err(format!("unknown header colour token {key}"));
            }
        }
        if ascii.values().any(|s| !s.is_ascii()) {
            return Err("header fallback must be ASCII".into());
        }
        let mut apps = BTreeMap::new();
        if let Some(rows) = doc
            .get("agent_cli")
            .and_then(|c| c.get("tools"))
            .and_then(toml::Value::as_array)
        {
            for row in rows {
                let name = row
                    .get("name")
                    .and_then(toml::Value::as_str)
                    .ok_or("missing agent name")?;
                if !name
                    .bytes()
                    .all(|c| c.is_ascii_alphanumeric() || b"_-".contains(&c))
                {
                    return Err("unsafe agent name for header".into());
                }
                if let (Some(glyph), Some(ascii)) =
                    (row.get("header_glyph"), row.get("header_ascii"))
                {
                    let ascii = inert(ascii)?;
                    if !ascii.is_ascii() {
                        return Err("agent header fallback must be ASCII".into());
                    }
                    apps.insert(name.into(), (inert(glyph)?, ascii));
                }
            }
        }
        let app_glyph = inert(h.get("app_glyph").ok_or("missing header app_glyph")?)?;
        let app_ascii = inert(h.get("app_ascii").ok_or("missing header app_ascii")?)?;
        if !app_ascii.is_ascii() {
            return Err("header app_ascii must be ASCII".into());
        }
        Ok(Some(Self {
            controls,
            pane_controls,
            floating_controls,
            title_fill,
            title_text,
            title_label_fill,
            title_label_text,
            control_glyphs,
            control_colors,
            status_glyphs,
            status_colors,
            ascii,
            apps,
            app_glyph,
            app_ascii,
        }))
    }

    fn lines(&self, engine: &TmuxThemeEngine) -> Vec<String> {
        let ascii_mode = engine.glyph_mode == "ascii";
        let mut lines = Vec::new();
        let mut set =
            |key: &str, value: &str| lines.push(format!("set -g @mios-{key} \"{value}\""));
        for tier in ["nerd", "ascii", "vt"] {
            let color = |reference: &str| -> &str {
                let key = reference.trim_start_matches("colors.");
                if tier == "vt" {
                    engine
                        .console
                        .colors
                        .get(key)
                        .map(String::as_str)
                        .unwrap_or(&engine.console.colors["fg"])
                } else {
                    &engine.palette[key]
                }
            };
            let controls = self
                .controls
                .iter()
                .map(|key| {
                    let glyph = if tier == "nerd" && !ascii_mode {
                        &self.control_glyphs[key]
                    } else {
                        &self.ascii[key]
                    };
                    format!(
                        "#[fg={}]{}#[default]",
                        color(&self.control_colors[key]),
                        glyph
                    )
                })
                .collect::<Vec<_>>()
                .join(" ");
            set(
                &format!("header-controls-{tier}"),
                &format!("#[align=left]{controls}"),
            );
            let nerd = tier == "nerd" && !ascii_mode;
            let (rail, ink, label, label_ink, canvas) = if tier == "vt" {
                (
                    color("colors.fg"),
                    color("colors.bg"),
                    color("colors.bg"),
                    color("colors.fg"),
                    color("colors.bg"),
                )
            } else {
                (
                    color(&self.title_fill),
                    color(&self.title_text),
                    color(&self.title_label_fill),
                    color(&self.title_label_text),
                    engine.pane_bg(),
                )
            };
            let left = &engine.prompt.powerline_left;
            let right = &engine.prompt.powerline_right;
            for (name, keys) in [
                ("tiled-controls", &self.pane_controls),
                ("popup-controls", &self.pane_controls),
                ("floating-pane-controls", &self.floating_controls),
            ] {
                let strip = keys.iter().map(|key| {
                    let range = match key.as_str() { "float" => 7, "zoom" => 8, _ => 9 };
                    let glyph = if nerd { &self.control_glyphs[key] } else { &self.ascii[key] };
                    let foreground = if tier == "vt" && name == "tiled-controls" { ink } else { color(&self.control_colors[key]) };
                    if name == "tiled-controls" {
                        format!("#[range=control|{range},fg={foreground},bg={rail}] {glyph}#[norange]")
                    } else {
                        format!("#[range=control|{range},fg={foreground},bg={rail}]{glyph}#[norange]")
                    }
                }).collect::<Vec<_>>().join(if name == "tiled-controls" { "" } else { " " });
                set(&format!("{name}-{tier}"), &strip);
            }
            let mut state = format!("#{{E:@mios-header-state-{tier}-unknown}}");
            let mut tile_state = format!("#{{E:@mios-tiled-state-{tier}-unknown}}");
            for (key, glyph) in &self.status_glyphs {
                let glyph = if tier == "nerd" && !ascii_mode {
                    glyph
                } else {
                    &self.ascii[key]
                };
                let option = format!("header-state-{tier}-{key}");
                set(
                    &option,
                    &format!(
                        "#[fg={}]{}#[default]",
                        color(&self.status_colors[key]),
                        glyph
                    ),
                );
                // Normalize presentation only; the supervisor's raw lifecycle state is preserved.
                let aliases: &[&str] = match key.as_str() {
                    "waiting" => &[
                        "waiting-auth",
                        "waiting sign-in",
                        "waiting-sign-in",
                        "waiting-signin",
                    ],
                    "blocked" => &["waiting-resume"],
                    _ => &[],
                };
                for value in std::iter::once(key.as_str()).chain(aliases.iter().copied()) {
                    state = format!(
                        "#{{?#{{==:#{{@mios-agent-state}},{value}}},#{{E:@mios-{option}}},{state}}}"
                    );
                }
                let tile_option = format!("tiled-state-{tier}-{key}");
                // The status fits inside the shared rail; no inner cap creates a gap.
                let badge = if tier == "nerd" && !ascii_mode && key != "unknown" {
                    format!("#[fg={ink},bg={rail}]{glyph} {}", self.ascii[key])
                } else {
                    format!("#[fg={ink},bg={rail}]{glyph}")
                };
                set(&tile_option, &badge);
                for value in std::iter::once(key.as_str()).chain(aliases.iter().copied()) {
                    tile_state = format!(
                        "#{{?#{{==:#{{@mios-agent-state}},{value}}},#{{E:@mios-{tile_option}}},{tile_state}}}"
                    );
                }
            }
            set(&format!("header-state-{tier}"), &state);
            set(&format!("tiled-state-{tier}"), &tile_state);
            let mut app = if tier == "nerd" && !ascii_mode {
                self.app_glyph.clone()
            } else {
                self.app_ascii.clone()
            };
            for (name, (glyph, ascii)) in &self.apps {
                let value = if tier == "nerd" && !ascii_mode {
                    glyph
                } else {
                    ascii
                };
                app = format!("#{{?#{{==:#{{@mios-agent-kind}},{name}}},{value},{app}}}");
            }
            set(&format!("header-app-{tier}"), &app);
            // Only an owned live worker gets the compact stable workspace title.
            // The reservation remains "Agents"; the physical transport slot is not a label.
            let owned_worker = "#{&&:#{!=:#{@mios-workspace-worker},},#{&&:#{!=:#{@mios-workspace-slot},},#{!=:#{pane_pid},#{@mios-workspace-reserved}}}}";
            let mut short_app = "#{?@mios-agent-kind,#{=/7:@mios-agent-kind},Agents}".to_owned();
            for (kind, label) in [
                ("codex", "Codex"),
                ("codex-cloud", "CxCloud"),
                ("agy", "AGY"),
                ("opencode", "Open"),
                ("claude", "Claude"),
                ("gemini", "Gemini"),
                ("vibe", "Vibe"),
                ("copilot", "Copilot"),
                ("zcode", "Zcode"),
            ] {
                short_app =
                    format!("#{{?#{{==:#{{@mios-agent-kind}},{kind}}},{label},{short_app}}}");
            }
            // A task keeps its own ID when it moves to a different PTY or page.
            // An unassigned/reserved worker has no synthetic job number.
            let task_tag = "#{?#{m/r:^task[-_][0-9]+$,#{@mios-workspace-task-id}},#{s|^task[-_]|T-|:@mios-workspace-task-id},#{?@mios-workspace-task-tag,#{=/12:@mios-workspace-task-tag},#{=/12:@mios-workspace-task-id}}}";
            let short_worker = format!("#{{?@mios-workspace-task-id,{task_tag},#{{?@mios-workspace-short-name,#{{=/8:@mios-workspace-short-name}},{short_app}}}}}");
            // A live launch has a generated task caption. Preserve the task ID for
            // automation and fall back to it when no alias is available.
            let short_worker = format!("#{{?#{{&&:#{{!=:#{{@mios-worker-launch-id}},}},#{{!=:#{{@mios-workspace-short-name}},}}}},#{{=/18:@mios-workspace-short-name}},{short_worker}}}");
            let worker_or_title = format!("#{{?{owned_worker},{short_worker},#{{pane_title}}}}");
            let role_title = "#{?#{==:#{pane_id},#{@mios-workspace-head}},MiOS head,#{?#{==:#{pane_id},#{@mios-workspace-resource}},System,#{?#{==:#{pane_id},#{@mios-workspace-observer}},Agent monitor,#{pane_title}}}}";
            let role_title = role_title.replace("#{pane_title}", &worker_or_title);
            let role_status = "#{?#{pane_dead}, | exited,#{?#{==:#{pane_id},#{@mios-workspace-resource}}, | metrics,#{?#{==:#{pane_id},#{@mios-workspace-observer}}, | system,#{?#{&&:#{!=:#{@mios-workspace-reserved},},#{==:#{pane_pid},#{@mios-workspace-reserved}}}, | ready,}}}}";
            let ticker = if engine.sysmon {
                "#(/usr/libexec/mios/mios-tmux-title-ticker #{pane_width} 30 #{q:pane_title} #{E:@mios-console-client})"
            } else {
                "#{pane_title}"
            };
            let ticker = format!("#{{?{owned_worker},{short_worker},{ticker}}}");
            let start = if nerd {
                format!("#[fg={rail},bg={canvas}]{left}")
            } else {
                format!("#[fg={ink},bg={rail}][")
            };
            let to_label = if nerd {
                format!("#[fg={rail},bg={label}]{right}")
            } else {
                format!("#[fg={ink},bg={rail}]|")
            };
            let to_status = if nerd {
                format!("#[fg={label},bg={rail}]{right}")
            } else {
                format!("#[fg={label_ink},bg={label}]|")
            };
            let end = if nerd {
                format!("#[fg={rail},bg={canvas}]{right}#[default]")
            } else {
                format!("#[fg={ink},bg={rail}]]#[default]")
            };
            let lead = format!("#[align=left]{start}#{{E:@mios-tiled-controls-{tier}}}#[fg={ink},bg={rail}] #{{E:@mios-header-app-{tier}}} {to_label}#[fg={label_ink},bg={label}] ");
            set(
                &format!("tiled-pane-plain-{tier}"),
                &format!("{lead}{role_title} {to_status}#[fg={ink},bg={rail}]{role_status} {end}"),
            );
            set(&format!("pane-header-agent-{tier}"),
                &format!("{lead}{ticker} {to_status} #[fg={ink},bg={rail}]#{{E:@mios-tiled-state-{tier}}} {end}"));
            // Keep the same control and glyph hit areas in a compact tile.
            // No HUD here: the status glyph and bounded title fit in portrait.
            let compact_plain = format!("#{{=/18:{role_title}}}");
            let compact_agent = if engine.sysmon {
                "#(/usr/libexec/mios/mios-tmux-title-ticker #{pane_width} 18 #{q:pane_title} #{E:@mios-console-client})"
            } else {
                "#{=/18:pane_title}"
            };
            let compact_agent = format!("#{{?{owned_worker},{short_worker},{compact_agent}}}");
            set(
                &format!("compact-pane-plain-{tier}"),
                &format!(
                    "{lead}{compact_plain} {to_status}#[fg={ink},bg={rail}]{role_status} {end}"
                ),
            );
            set(&format!("compact-pane-agent-{tier}"),
                &format!("{lead}{compact_agent} {to_status} #[fg={ink},bg={rail}]#{{E:@mios-tiled-state-{tier}}} {end}"));
        }
        // Geometry controls title length, not glyph capability. An 80-column
        // Nerd Font terminal gets the compact graphical title; true VTs keep ASCII.
        for key in [
            "header-controls",
            "header-state",
            "header-app",
            "tiled-controls",
            "popup-controls",
            "floating-pane-controls",
            "pane-header-agent",
            "tiled-pane-plain",
            "compact-pane-plain",
            "compact-pane-agent",
        ] {
            let ordinary = if ascii_mode {
                format!("#{{E:@mios-{key}-ascii}}")
            } else {
                format!("#{{E:@mios-{key}-nerd}}")
            };
            set(
                key,
                &format!("#{{?#{{E:@mios-console-client}},#{{E:@mios-{key}-vt}},{ordinary}}}"),
            );
        }
        let color = &engine.palette;
        let console = &engine.console.colors;
        // The pane background setting is a policy, not a tmux colour. Both
        // caps must resolve it identically so neither inherits the border style.
        let cap_bg = engine.pane_bg();
        let (lcap, rcap) = if ascii_mode {
            ("[", "]")
        } else {
            ("", "")
        };
        set(
            "title-left-nerd",
            &format!(
                "#[fg={},bg={}]{lcap}#[fg={},bg={}]",
                color[&self.title_fill], cap_bg, color[&self.title_text], color[&self.title_fill]
            ),
        );
        set(
            "title-right-nerd",
            &format!(
                "#[fg={},bg={}]{rcap}#[default]",
                color[&self.title_fill], cap_bg
            ),
        );
        set(
            "title-left-console",
            &format!("#[fg={},bg={}][", console["fg"], console["accent"]),
        );
        set(
            "title-right-console",
            &format!("]#[fg={},bg={}]#[default]", console["fg"], console["bg"]),
        );
        set("title-state", "#{?#{m/r:^(running|queued|waiting|blocked|parked|error|done|unknown)$,#{@mios-agent-state}},#{@mios-agent-state},#{?#{m/r:^(waiting-auth|waiting sign-in|waiting-sign-in|waiting-signin)$,#{@mios-agent-state}},waiting,#{?#{==:#{@mios-agent-state},waiting-resume},blocked,unknown}}}");
        set("title-frame-left", "#{?#{E:@mios-console-client},#{E:@mios-title-left-console},#{E:@mios-title-left-nerd}}");
        set("title-frame-right", "#{?#{E:@mios-console-client},#{E:@mios-title-right-console},#{E:@mios-title-right-nerd}}");
        set("pane-header-role", "#[align=left]#{E:@mios-title-frame-left} #{?#{==:#{pane_id},#{@mios-workspace-head}},MiOS head,#{?#{==:#{pane_id},#{@mios-workspace-resource}},System,#{?#{==:#{pane_id},#{@mios-workspace-observer}},Agent monitor,#{pane_title}}}} #{E:@mios-title-frame-right}");
        set(
            "title-name-left-nerd",
            &format!(
                "#[fg={},bg={}]{lcap}#[fg={},bg={}]",
                color[&self.title_label_fill],
                color[&self.title_fill],
                color[&self.title_label_text],
                color[&self.title_label_fill]
            ),
        );
        set(
            "title-name-left-vt",
            &format!("#[fg={},bg={}][", console["fg"], console["bg"]),
        );
        set("title-name-left", "#{?#{E:@mios-console-client},#{E:@mios-title-name-left-vt},#{E:@mios-title-name-left-nerd}}");
        set(
            "title-name-right-nerd",
            &format!(
                "#[fg={},bg={}]{rcap}#[default]",
                color[&self.title_label_fill], color[&self.title_fill]
            ),
        );
        set(
            "title-name-right-vt",
            &format!(
                "]#[fg={},bg={}]#[default]",
                console["fg"], console["accent"]
            ),
        );
        set("title-name-right", "#{?#{E:@mios-console-client},#{E:@mios-title-name-right-vt},#{E:@mios-title-name-right-nerd}}");
        set(
            "floating-title-fill-nerd",
            &format!(
                "#[fill={},bg={},fg={}]",
                color[&self.title_fill], color[&self.title_fill], color[&self.title_text]
            ),
        );
        set(
            "floating-title-fill-vt",
            &format!(
                "#[fill={},bg={},fg={}]",
                console["accent"], console["accent"], console["fg"]
            ),
        );
        set("floating-title-fill", "#{?#{E:@mios-console-client},#{E:@mios-floating-title-fill-vt},#{E:@mios-floating-title-fill-nerd}}");
        set(
            "floating-app-badge-nerd",
            &format!(
                "#[fg={},bg={}]#{{E:@mios-header-app}}",
                color[&self.title_label_text], color[&self.title_label_fill]
            ),
        );
        set(
            "floating-app-badge-vt",
            &format!(
                "#[fg={},bg={}]#{{E:@mios-header-app}}",
                console["fg"], console["bg"]
            ),
        );
        set("floating-app-badge", "#{?#{E:@mios-console-client},#{E:@mios-floating-app-badge-vt},#{E:@mios-floating-app-badge-nerd}}");
        set(
            "window-state",
            "#{?#{!=:#{@mios-agent-kind},},#{E:@mios-header-state},#{E:@mios-popup-state}}",
        );
        set("popup-state", "#{?#{pane_dead},exited,ready}");
        set(
            "popup-app",
            &format!(
                "#{{?#{{E:@mios-console-client}},{},{}}}",
                self.app_ascii,
                if ascii_mode {
                    &self.app_ascii
                } else {
                    &self.app_glyph
                }
            ),
        );
        set("tiled-pane-header", "#{?#{!=:#{@mios-agent-kind},},#{E:@mios-pane-header-agent},#{E:@mios-tiled-pane-plain}}");
        let floating_ticker = if engine.sysmon {
            "#(/usr/libexec/mios/mios-tmux-title-ticker #{pane_width} 24 #{q:pane_title} #{E:@mios-console-client})"
        } else {
            "#{pane_title}"
        };
        set("floating-pane-header", &"#{E:@mios-floating-title-fill}#[align=left]#{E:@mios-title-frame-left}#{E:@mios-floating-pane-controls}#{E:@mios-floating-title-fill} #{E:@mios-floating-app-badge}#{E:@mios-floating-title-fill} #{E:@mios-window-state} #[align=absolute-centre]#{E:@mios-title-name-left} @MIOS_FLOAT_TICKER@ #{E:@mios-title-name-right}#[align=right]#{E:@mios-title-frame-right}".replace("@MIOS_FLOAT_TICKER@", floating_ticker));
        set("pane-header", "#{?#{pane_floating_flag},#{E:@mios-floating-pane-header},#{E:@mios-tiled-pane-header}}");
        set("compact-pane-header", "#{?#{pane_floating_flag},#{E:@mios-floating-pane-header},#{?#{!=:#{@mios-agent-kind},},#{E:@mios-compact-pane-agent},#{E:@mios-compact-pane-plain}}}");
        let popup_ticker = if engine.sysmon {
            "#(/usr/libexec/mios/mios-tmux-title-ticker #{pane_width} 24 #{q:pane_title} #{E:@mios-console-client})"
        } else {
            "#{?#{!=:#{@mios-popup-title},},#{@mios-popup-title},#{pane_title}}"
        };
        set("popup-header", &"#{E:@mios-floating-title-fill}#[align=left]#{E:@mios-title-frame-left}#{E:@mios-popup-controls}#{E:@mios-floating-title-fill} #{E:@mios-floating-app-badge}#{E:@mios-floating-title-fill} #{E:@mios-window-state} #[align=absolute-centre]#{E:@mios-title-name-left} @MIOS_POPUP_TICKER@ #{E:@mios-title-name-right}#[align=right]#{E:@mios-title-frame-right}".replace("@MIOS_POPUP_TICKER@", popup_ticker));
        lines
    }
}

/// Linux-console variant of the status line and menus ([theme.tmux.console]).
#[derive(Debug, Clone)]
pub struct ConsoleSettings {
    pub terms: Vec<String>,
    pub colors: BTreeMap<String, String>,
}

/// Hook events whose slot [90] MiOS may own: cleared on every reload so a shrunk workspace_hooks list leaves
/// nothing stale behind.
const OWNED_HOOKS: &[&str] = &[
    "client-attached",
    "client-detached",
    "client-session-changed",
    "client-resized",
    "client-active",
    "client-focus-in",
    "client-focus-out",
    "session-created",
    "window-linked",
];
/// Named tmux colours accepted for [theme.tmux.console] (8/16-colour kernel console).
const CONSOLE_COLOURS: &[&str] = &[
    "default",
    "black",
    "red",
    "green",
    "yellow",
    "blue",
    "magenta",
    "cyan",
    "white",
    "brightblack",
    "brightred",
    "brightgreen",
    "brightyellow",
    "brightblue",
    "brightmagenta",
    "brightcyan",
    "brightwhite",
];

/// Shared native popup title. The label is literal, not a tmux expression.
pub fn popup_chrome_title(label: &str) -> String {
    let label: String = label.chars().filter(|c| !c.is_control()).take(32).collect();
    let label = label.replace('#', "##");
    format!(
        "#[align=left]#{{E:@mios-title-frame-left}}#{{E:@mios-popup-controls}} #{{E:@mios-popup-app}} {label} #{{E:@mios-popup-state}} #{{E:@mios-title-frame-right}}"
    )
}

/// tmux window option the native workspace hook (mios-agent-relay --workspace-hook) sets to the size it laid out.
pub const WORKSPACE_APPLIED_OPTION: &str = "@mios-workspace-applied";

/// tmux format, true while a window is not laid out for its current size. Every workspace hook (these client hooks
/// and the relay's window-resized hook) runs only under `if-shell -F` of it, so the events a layout pass itself
/// causes, and repeated events at one size, start no process at all.
pub fn workspace_spawn_guard() -> String {
    format!(
        "#{{||:#{{!=:#{{{WORKSPACE_APPLIED_OPTION}}},#{{window_width}}x#{{window_height}}}},#{{!=:#{{@mios-workspace-viewport}},#{{window_width}}x#{{window_height}}}}}}"
    )
}

/// The Linux-only status emitter; a host without it (render-host-tmux) renders no sysmon segment.
pub const SYSMON_LINE: &str = "/usr/libexec/mios/mios-sysmon-line";
/// First array index of the MiOS-owned terminal-features / terminal-overrides entries: indexed assignment keeps
/// re-sourcing the theme (every attach) idempotent instead of appending another copy each time.
const TERMINAL_CAPS_INDEX: usize = 90;

/// tmux matches terminal-features / terminal-overrides patterns against the client TERM with fnmatch(3);
/// the SSOT patterns use its `*` and `?` subset.
pub fn term_pattern_matches(pattern: &str, term: &str) -> bool {
    fn go(p: &[u8], t: &[u8]) -> bool {
        match p.split_first() {
            None => t.is_empty(),
            Some((b'*', rest)) => (0..=t.len()).any(|i| go(rest, &t[i..])),
            Some((b'?', rest)) => !t.is_empty() && go(rest, &t[1..]),
            Some((c, rest)) => t.first() == Some(c) && go(rest, &t[1..]),
        }
    }
    go(pattern.as_bytes(), term.as_bytes())
}

/// A TERM name (or pattern) safe inside a tmux option value and a shell assignment: no `,` `:` quotes or space.
fn valid_term(s: &str, pattern: bool) -> bool {
    !s.is_empty()
        && s.len() <= 64
        && s.bytes().all(|b| {
            b.is_ascii_alphanumeric() || b"._+-".contains(&b) || (pattern && b"*?".contains(&b))
        })
}

/// A compiled terminfo entry for `term` exists in one of `dirs` (`x/xterm-256color`, or the hashed `78/xterm-256color`).
pub fn terminfo_exists(term: &str, dirs: &[std::path::PathBuf]) -> bool {
    let Some(first) = term.chars().next() else {
        return false;
    };
    valid_term(term, false)
        && dirs.iter().any(|d| {
            d.join(first.to_string()).join(term).is_file()
                || d.join(format!("{:x}", first as u32)).join(term).is_file()
        })
}

pub fn is_remote_terminal() -> bool {
    [
        "SSH_CONNECTION",
        "SSH_CLIENT",
        "SSH_TTY",
        "MIOS_REMOTE_TERMINAL",
    ]
    .iter()
    .any(|k| env::var(k).map(|v| !v.trim().is_empty()).unwrap_or(false))
}

/// The status line and the pane headers draw with the same glyphs: "auto" is ASCII on a remote client or a plain font.
fn client_glyphs(mode: &str, remote: bool, font: &str) -> &'static str {
    let plain = remote || !font.to_lowercase().contains("nerd");
    if mode == "ascii" || (mode == "auto" && plain) {
        "ascii"
    } else {
        "nerd"
    }
}

impl TmuxThemeEngine {
    pub fn from_toml(
        doc: &toml::Value,
        override_style: Option<&str>,
        override_position: Option<&str>,
    ) -> Result<Self, String> {
        let theme_tbl = doc
            .get("theme")
            .and_then(|v| v.as_table())
            .ok_or_else(|| "Missing [theme] section in mios.toml".to_string())?;

        let tmux_tbl = theme_tbl
            .get("tmux")
            .and_then(|v| v.as_table())
            .ok_or_else(|| "Missing [theme.tmux] section in mios.toml".to_string())?;

        let initial_style = override_style
            .map(|s| s.to_string())
            .or_else(|| {
                tmux_tbl
                    .get("style")
                    .and_then(|v| v.as_str())
                    .map(|s| s.to_string())
            })
            .unwrap_or_else(|| "rounded".to_string());

        if initial_style != "rounded" && initial_style != "powerline" && initial_style != "minimal"
        {
            return Err("[theme.tmux].style must be rounded, powerline or minimal".to_string());
        }

        let status_position = override_position
            .map(|s| s.to_string())
            .or_else(|| {
                tmux_tbl
                    .get("status_position")
                    .and_then(|v| v.as_str())
                    .map(|s| s.to_string())
            })
            .unwrap_or_else(|| "bottom".to_string());

        if status_position != "top" && status_position != "bottom" {
            return Err("[theme.tmux].status_position must be top or bottom".to_string());
        }

        let pane_bg = tmux_tbl
            .get("pane_background")
            .and_then(|v| v.as_str())
            .unwrap_or("terminal")
            .to_string();

        if pane_bg != "terminal" && pane_bg != "theme" {
            return Err("[theme.tmux].pane_background must be terminal or theme".to_string());
        }

        let status_bg_setting = tmux_tbl
            .get("status_background")
            .and_then(|v| v.as_str())
            .unwrap_or("auto")
            .to_string();

        if status_bg_setting != "auto"
            && status_bg_setting != "terminal"
            && status_bg_setting != "theme"
        {
            return Err(
                "[theme.tmux].status_background must be auto, terminal or theme".to_string(),
            );
        }

        let remote = is_remote_terminal();
        let mode_key = if remote {
            "remote_glyph_mode"
        } else {
            "glyph_mode"
        };
        let mode = tmux_tbl
            .get(mode_key)
            .and_then(|v| v.as_str())
            .unwrap_or("auto")
            .to_string();

        if mode != "auto" && mode != "nerd" && mode != "ascii" {
            return Err("[theme.tmux].glyph_mode must be auto, nerd or ascii".to_string());
        }

        let font_family = theme_tbl
            .get("font")
            .and_then(|v| v.as_table())
            .and_then(|f| f.get("family"))
            .and_then(|v| v.as_str())
            .unwrap_or("GeistMono Nerd Font Mono")
            .to_string();

        let mode = client_glyphs(&mode, remote, &font_family).to_string();
        let mut final_style = initial_style;
        if mode == "ascii" {
            final_style = "minimal".to_string();
        }

        let status_interval_s = tmux_tbl
            .get("status_interval_s")
            .and_then(|v| v.as_integer())
            .unwrap_or(2);

        if status_interval_s <= 0 {
            return Err("[theme.tmux].status_interval_s must be positive".to_string());
        }

        let acrylic = theme_tbl
            .get("acrylic")
            .and_then(|v| v.as_bool())
            .unwrap_or(false);
        let opacity = theme_tbl
            .get("opacity")
            .and_then(|v| v.as_integer())
            .unwrap_or(100);
        let is_transparent = acrylic && opacity < 100;

        // Parse and validate colors
        let colors_tbl = doc
            .get("colors")
            .and_then(|v| v.as_table())
            .ok_or_else(|| "Missing [colors] section in mios.toml".to_string())?;

        let mut palette = BTreeMap::new();
        for (k, v) in colors_tbl {
            if let Some(s) = v.as_str() {
                if s.len() != 7
                    || !s.starts_with('#')
                    || !s.as_bytes()[1..].iter().all(u8::is_ascii_hexdigit)
                {
                    return Err(format!("[colors].{k}: expected #rrggbb"));
                }
                palette.insert(k.clone(), s.to_string());
            } else {
                return Err(format!("[colors].{k}: expected #rrggbb"));
            }
        }

        // Resolve references against the original palette, independently of
        // table order (a light override can itself reference an ANSI slot).
        let variant = theme_tbl
            .get("mode")
            .and_then(toml::Value::as_str)
            .unwrap_or("dark");
        if let Some(variants) = theme_tbl.get("palette").and_then(toml::Value::as_table) {
            let overrides = variants
                .get(variant)
                .and_then(toml::Value::as_table)
                .ok_or_else(|| format!("missing [theme.palette.{variant}]"))?;
            let base = palette.clone();
            for (key, value) in overrides {
                let source = value
                    .as_str()
                    .ok_or("expected a palette reference or #RRGGBB")?;
                let color = match source.strip_prefix("colors.") {
                    Some(name) => base.get(name).ok_or_else(|| format!("unknown {source}"))?,
                    None if source.len() == 7
                        && source.starts_with('#')
                        && source.as_bytes()[1..].iter().all(u8::is_ascii_hexdigit) =>
                    {
                        source
                    }
                    None => return Err(format!("invalid [theme.palette.{variant}].{key}")),
                };
                palette.insert(key.clone(), color.to_owned());
            }
        }

        // Chrome roles reuse canonical palette entries; ANSI indices stay intact.
        for (role, legacy) in [("active", "cursor"), ("wave", "success"), ("canvas", "bg")] {
            let key = format!("chrome_{role}");
            let source = match tmux_tbl.get("chrome") {
                Some(chrome) => chrome
                    .get(role)
                    .and_then(toml::Value::as_str)
                    .and_then(|s| s.strip_prefix("colors."))
                    .ok_or_else(|| format!("[theme.tmux.chrome].{role} must reference [colors]"))?,
                None => legacy,
            };
            let color = palette
                .get(source)
                .cloned()
                .ok_or_else(|| format!("[theme.tmux.chrome].{role}: unknown [colors].{source}"))?;
            palette.insert(key, color);
        }

        // Validate required color keys
        for required in &["bg", "fg", "accent", "cursor", "muted", "subtle", "success"] {
            if !palette.contains_key(*required) {
                return Err(format!(
                    "Missing required color [colors].{required} in mios.toml"
                ));
            }
        }

        // Parse [theme.prompt]
        let prompt_tbl = theme_tbl.get("prompt").and_then(|v| v.as_table());

        let powerline_left = prompt_tbl
            .and_then(|p| p.get("powerline_left"))
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string();

        let powerline_right = prompt_tbl
            .and_then(|p| p.get("powerline_right"))
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string();

        let powerline_right_soft = prompt_tbl
            .and_then(|p| p.get("powerline_right_soft"))
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string();

        let prompt = PromptSettings {
            powerline_left,
            powerline_right,
            powerline_right_soft,
        };

        let icons = IconSettings {
            icon_os: tmux_tbl
                .get("icon_os")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string(),
            icon_terminal: tmux_tbl
                .get("icon_terminal")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string(),
            icon_time: tmux_tbl
                .get("icon_time")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string(),
            icon_date: tmux_tbl
                .get("icon_date")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string(),
            icon_user: tmux_tbl
                .get("icon_user")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string(),
        };

        let mut border_options = Vec::new();
        for (key, option, allowed) in [
            (
                "pane_border_lines",
                "pane-border-lines",
                &[
                    "single", "double", "heavy", "simple", "number", "spaces", "none", "rounded",
                ][..],
            ),
            (
                "popup_border_lines",
                "popup-border-lines",
                &["single", "double", "heavy", "simple", "rounded", "none"][..],
            ),
            (
                "menu_border_lines",
                "menu-border-lines",
                &["single", "double", "heavy", "simple", "rounded", "none"][..],
            ),
        ] {
            if let Some(value) = tmux_tbl.get(key) {
                let value = value
                    .as_str()
                    .filter(|value| allowed.contains(value))
                    .ok_or_else(|| format!("invalid [theme.tmux].{key}"))?;
                border_options.push((option.to_string(), value.to_string()));
            }
        }

        let workspace_startup = if doc
            .get("mcp")
            .and_then(|v| v.get("tmux"))
            .and_then(|v| v.get("workspace"))
            .and_then(|v| v.get("global_sessions"))
            .and_then(|v| v.as_bool())
            == Some(true)
        {
            // The native relay hook (single-flight, idempotent); never an interpreter per tmux event.
            let relay = doc
                .get("mcp")
                .and_then(|v| v.get("agents"))
                .and_then(|v| v.get("binary"))
                .and_then(|v| v.as_str())
                .ok_or("Missing [mcp.agents].binary for the native workspace hook")?;
            if !relay.starts_with('/') || relay.contains(['\n', '\r', '\0']) {
                return Err("Unsafe [mcp.agents].binary for the workspace hook".into());
            }
            let quoted_relay = format!("'{}'", relay.replace('\'', "'\\''"));
            Some(format!("env TMUX='#{{socket_path}},#{{pid}},#{{session_id}}' TMUX_PANE='#{{pane_id}}' {quoted_relay} --workspace-hook ensure"))
        } else {
            None
        };

        let term_list = |key: &str, default: &[&str]| -> Result<Vec<String>, String> {
            match tmux_tbl.get(key) {
                None => Ok(default.iter().map(|s| s.to_string()).collect()),
                Some(v) => v
                    .as_array()
                    .ok_or_else(|| format!("[theme.tmux].{key} must be an array of TERM patterns"))?
                    .iter()
                    .map(|p| {
                        p.as_str()
                            .filter(|p| valid_term(p, true))
                            .map(str::to_string)
                            .ok_or_else(|| format!("[theme.tmux].{key}: invalid TERM pattern {p}"))
                    })
                    .collect(),
            }
        };
        let truecolor_terms = term_list("truecolor_terms", &["xterm*"])?;
        let remote_truecolor_terms = term_list("remote_truecolor_terms", &[])?;
        let remote_term = match tmux_tbl.get("remote_term") {
            None => "xterm-256color".to_string(),
            Some(v) => v
                .as_str()
                .filter(|s| valid_term(s, false))
                .ok_or("[theme.tmux].remote_term must be a TERM name")?
                .to_string(),
        };
        if !remote_truecolor_terms.is_empty()
            && !truecolor_terms
                .iter()
                .any(|p| term_pattern_matches(p, &remote_term))
        {
            return Err(
                "[theme.tmux].remote_term must match a [theme.tmux].truecolor_terms pattern".into(),
            );
        }
        let cols = |key: &str| -> Result<i64, String> {
            match tmux_tbl.get(key) {
                None => Ok(0),
                Some(v) => v
                    .as_integer()
                    .filter(|n| (0..=1000).contains(n))
                    .ok_or_else(|| format!("[theme.tmux].{key} must be an integer 0..1000")),
            }
        };
        let narrow_cols = cols("narrow_cols")?;
        let narrow_sysmon_cols = cols("narrow_sysmon_cols")?;
        let workspace_hooks: Vec<String> = match tmux_tbl.get("workspace_hooks") {
            None => return Err("[theme.tmux].workspace_hooks is missing from SSOT".into()),
            Some(v) => v
                .as_array()
                .ok_or("[theme.tmux].workspace_hooks must be an array of tmux hook names")?
                .iter()
                .map(|h| {
                    h.as_str()
                        .filter(|h| OWNED_HOOKS.contains(h))
                        .map(str::to_string)
                        .ok_or_else(|| {
                            format!(
                                "[theme.tmux].workspace_hooks: {h} is not one of {OWNED_HOOKS:?}"
                            )
                        })
                })
                .collect::<Result<_, _>>()?,
        };
        let console_tbl = tmux_tbl
            .get("console")
            .and_then(|v| v.as_table())
            .ok_or("Missing [theme.tmux.console] section in mios.toml")?;
        let mut console_colors = BTreeMap::new();
        for key in [
            "fg", "bg", "accent", "cursor", "muted", "success", "error", "warning",
        ] {
            let v = console_tbl
                .get(key)
                .and_then(|v| v.as_str())
                .filter(|v| CONSOLE_COLOURS.contains(v))
                .ok_or_else(|| {
                    format!("[theme.tmux.console].{key} must be a named console colour")
                })?;
            console_colors.insert(key.to_string(), v.to_string());
        }
        let console = ConsoleSettings {
            terms: mios_unit_gen::tmux_os::console_terms(doc)?,
            colors: console_colors,
        };
        let visible_session = mios_unit_gen::tmux_os::visible_session_format(
            &mios_unit_gen::tmux_os::hidden_session_prefixes(doc)?,
        );

        Ok(Self {
            style: final_style,
            status_position,
            pane_background: pane_bg,
            status_background: status_bg_setting,
            glyph_mode: mode,
            font: font_family,
            status_interval_s,
            palette,
            prompt,
            icons,
            is_transparent,
            border_options,
            workspace_startup,
            truecolor_terms,
            remote_truecolor_terms,
            remote_term,
            narrow_cols,
            narrow_sysmon_cols,
            sysmon: true,
            workspace_hooks,
            console,
            visible_session,
            agent_hud: AgentHud::from_toml(doc)?,
            header: HeaderSettings::from_toml(doc)?,
        })
    }

    /// The (TERM, COLORTERM) a client must attach with. Only a remote (SSH) client whose TERM matches
    /// [theme.tmux].remote_truecolor_terms (phone apps declare the Linux console) is re-declared as `remote_term`;
    /// a local console, an unlisted TERM, or a TERM already granted RGB stays exactly as it is.
    pub fn remote_client_env(&self, term: &str, remote: bool) -> Option<(String, String)> {
        if !remote
            || term == self.remote_term
            || self
                .truecolor_terms
                .iter()
                .any(|p| term_pattern_matches(p, term))
            || !self
                .remote_truecolor_terms
                .iter()
                .any(|p| term_pattern_matches(p, term))
        {
            return None;
        }
        Some((self.remote_term.clone(), "truecolor".to_string()))
    }

    fn pane_bg(&self) -> &str {
        if self.pane_background == "terminal" {
            "default"
        } else {
            &self.palette["chrome_canvas"]
        }
    }

    pub fn generate_config(&self) -> Result<String, String> {
        let p = &self.palette;
        let bg = p.get("ink").unwrap_or(&p["bg"]);
        let fg = &p["fg"];
        let pane_bg = self.pane_bg();
        let accent = &p["accent"];
        let cursor = &p["chrome_active"];
        let muted = &p["muted"];
        let subtle = &p["subtle"];
        let success = &p["chrome_wave"];

        let status_bg = match self.status_background.as_str() {
            "terminal" => "default",
            "theme" => p["chrome_canvas"].as_str(),
            _ => {
                if self.is_transparent {
                    "default"
                } else {
                    p["chrome_canvas"].as_str()
                }
            }
        };

        let mut lines = vec![
            "# AI-hint: tmux theme rendered by native MiOS Rust from mios.toml [colors]; tmux has no outer padding".to_string(),
            "# =====================================================================".to_string(),
            "# MiOS Canonical Tmux Theme".to_string(),
            format!("# Generated from mios.toml SSOT (Style: {})", self.style),
            format!("# Client font: {}; font size is controlled by the SSH/terminal client.", self.font),
            "# =====================================================================".to_string(),
            "".to_string(),
            "# Status Bar Placement & Refresh Interval".to_string(),
            "set -g status on".to_string(),
            format!("set -g status-interval {}", self.status_interval_s),
            format!("set -g status-position {}", self.status_position),
            format!("set -g status-style \"bg={},fg={}\"", status_bg, fg),
            format!("set -g window-style \"bg={},fg={}\"", pane_bg, fg),
            format!("set -g window-active-style \"bg={},fg={}\"", pane_bg, fg),
            "".to_string(),
            "# Window Status Alignment & Separation".to_string(),
            "set -g status-justify left".to_string(),
            "set -g window-status-separator \"\"".to_string(),
            "".to_string(),
            "# Terminal Capabilities & Extended Keys".to_string(),
            "set -g default-terminal \"tmux-256color\"".to_string(),
        ];
        // 24-bit colour for the SSOT client TERMs, at MiOS-owned array indexes (re-sourcing stays idempotent).
        for (i, term) in self.truecolor_terms.iter().enumerate() {
            lines.push(format!(
                "set -s terminal-features[{}] \"{term}:RGB\"",
                TERMINAL_CAPS_INDEX + i
            ));
        }
        for (i, term) in self.truecolor_terms.iter().enumerate() {
            lines.push(format!(
                "set -s terminal-overrides[{}] \"{term}:Tc\"",
                TERMINAL_CAPS_INDEX + i
            ));
        }
        lines.extend(vec![
            "".to_string(),
            "# Pane Borders".to_string(),
            format!("set -g @mios-frame-flare \"{}\"", p["cursor"]),
            format!("set -g pane-border-style \"fg=#{{?#{{==:#{{@mios-frame-flash}},1}},#{{@mios-frame-flare}},{muted}}},bg=terminal\""),
            format!("set -g pane-active-border-style \"fg=#{{?#{{==:#{{@mios-frame-flash}},1}},#{{@mios-frame-flare}},{success}}},bg=terminal\""),
            r##"set-hook -g alert-bell[82] { if-shell -F "#{!=:#{@mios-frame-flash},1}" { set -w @mios-frame-flash 1 ; run-shell -C -b -d 0.35 "set -wu -t #{window_id} @mios-frame-flash ; refresh-client" ; refresh-client } }"##.to_string(),
            "".to_string(),
            "# Selection & Copy Mode".to_string(),
            format!("set -g mode-style \"bg={},fg={}\"", accent, fg),
            "".to_string(),
            "# Message & Command Prompt".to_string(),
            format!("set -g message-style \"bg={},fg={}\"", accent, fg),
            format!("set -g message-command-style \"bg={},fg={}\"", bg, cursor),
            "".to_string(),
        ]);

        // Map indexed TUI colors through SSOT rather than the SSH client's palette.
        for i in 0..16 {
            let prefix = format!("ansi_{i}_");
            if let Some((_, color)) = p.iter().find(|(key, _)| key.starts_with(&prefix)) {
                lines.push(format!("set -g pane-colours[{i}] \"{color}\""));
            }
        }

        for (option, value) in &self.border_options {
            if option == "pane-border-lines" && value == "rounded" {
                // Older and stock servers lack this native capability; no shell probe,
                // version guess, client subprocess, or unsupported option on those servers.
                lines.push("if -F '#{mios_rounded_pane_borders}' 'set -g pane-border-lines rounded' 'set -g pane-border-lines single'".into());
            } else {
                lines.push(format!("set -g {option} {value}"));
            }
        }
        // Menus and popups follow the palette instead of tmux's stock yellow selection.
        lines.extend([
            format!("set -g menu-style \"bg={bg},fg={fg}\""),
            format!("set -g menu-selected-style \"bg={cursor},fg={bg},bold\""),
            format!("set -g menu-border-style \"fg={subtle}\""),
            format!("set -g popup-style \"bg={bg},fg={fg}\""),
            format!("set -g popup-border-style \"fg={subtle}\""),
        ]);
        lines.push("set -g window-size latest".to_string());
        // Native tmux defaults the current tab to "underscore". The shared
        // active format already gives it contrast, so never inherit underline.
        lines.push("set -g window-status-style default".into());
        lines.push("set -g window-status-current-style default".into());
        // Per-client and per-session formats every MiOS-Tmux surface shares (mios-unit-gen tmux_os).
        lines.push(format!(
            "set -g @mios-console-client '{}'",
            mios_unit_gen::tmux_os::console_client_format(&self.console.terms)
        ));
        lines.push(format!(
            "set -g @mios-visible-session '{}'",
            self.visible_session
        ));

        for hook in OWNED_HOOKS {
            lines.push(format!("set-hook -gu {hook}[90]"));
        }
        lines.push("set -g @mios-workspace-relay-command ''".into());
        if let Some(command) = &self.workspace_startup {
            // Mouse callbacks share the validated SSOT binary and the event's pane/socket.
            let relay_command = command
                .strip_suffix(" --workspace-hook ensure")
                .ok_or("invalid workspace callback command")?;
            lines.push(format!(
                "set -g @mios-workspace-relay-command {}",
                serde_json::to_string(relay_command).map_err(|e| e.to_string())?
            ));
            let run = format!(
                "run-shell -b {}",
                serde_json::to_string(command).map_err(|e| e.to_string())?
            );
            // Decided inside tmux, without a process: bare Tmux-OS sessions, hidden (float, worker-parking) sessions
            // and windows already laid out for their size never spawn the native hook.
            let guarded = format!(
                "if-shell -F '#{{&&:#{{!=:#{{@mios-bare}},1}},#{{&&:#{{E:@mios-visible-session}},{}}}}}' {}",
                workspace_spawn_guard(),
                serde_json::to_string(&run).map_err(|e| e.to_string())?
            );
            let argument = serde_json::to_string(&guarded).map_err(|e| e.to_string())?;
            for hook in &self.workspace_hooks {
                lines.push(format!("set-hook -g {hook}[90] {argument}"));
            }
        }

        // Status line: a wide and a narrow (phone) variant per side. A client narrower than [theme.tmux].narrow_cols
        // (#{client_width}) gets the session pill, the window list, the compact sysmon segment ([desktop.topbar.sysmon]
        // mobile_items without watts, cut to narrow_sysmon_cols) and the time; wider clients keep the full line.
        let sysmon = |args: &str| -> String {
            if args.is_empty() {
                format!("#({SYSMON_LINE})")
            } else {
                format!("#({SYSMON_LINE} {args})")
            }
        };
        let compact = |ascii: bool| -> String {
            let budget = self.narrow_sysmon_cols;
            sysmon(&if ascii {
                format!("--compact {budget} --ascii")
            } else {
                format!("--compact {budget}")
            })
        };
        let header: &str;
        let (left_len, right_len): (u32, u32);
        let (left_wide, left_narrow, right_wide, right_narrow): (String, String, String, String);
        let window_formats: Vec<String>;
        if self.style == "powerline" {
            header = "# Powerline Segment Formatting";
            (left_len, right_len) = (40, 160);
            left_wide = format!(
                "#[fg={fg},bg={accent},bold] #S #[fg={accent},bg={status_bg},nobold]\u{e0b0} "
            );
            left_narrow = left_wide.clone();
            window_formats = vec![
                format!("set -g window-status-format \"#[fg={},bg={}] #I:#W \"", muted, status_bg),
                format!("set -g window-status-current-format \"#[fg={},bg={}]#[fg={},bg={},bold] #I:#W #[fg={},bg={},nobold]\"", status_bg, accent, fg, accent, accent, status_bg),
            ];
            let date_on = format!("#[fg={bg},bg={success},bold] %a %-d %b #[fg={accent},bg={success}]\u{e0b2}#[fg={fg},bg={accent},bold] %H:%M #[fg={cursor},bg={accent}]\u{e0b2}#[fg={bg},bg={cursor},bold] #H ");
            let time_on = format!("#[fg={bg},bg={success},bold] %H:%M ");
            if self.sysmon {
                right_wide = format!("#[fg={accent},bg={status_bg}]\u{e0b2}#[fg={fg},bg={accent}] {} #[fg={success},bg={accent}]\u{e0b2}{date_on}", sysmon(""));
                right_narrow = format!("#[fg={accent},bg={status_bg}]\u{e0b2}#[fg={fg},bg={accent}] {} #[fg={success},bg={accent}]\u{e0b2}{time_on}", compact(false));
            } else {
                right_wide = format!("#[fg={success},bg={status_bg}]\u{e0b2}{date_on}");
                right_narrow = format!("#[fg={success},bg={status_bg}]\u{e0b2}{time_on}");
            }
        } else if self.style == "rounded" {
            header = "# Rounded Glyph Formatting & Oh-My-Posh Graphics";
            (left_len, right_len) = (50, 160);
            left_wide = format!("#[fg={accent},bg={status_bg}]\u{e0b6}#[fg={fg},bg={accent},bold] \u{f17c} MiOS #[fg={accent},bg={success}]\u{e0b4}#[fg={bg},bg={success},bold] \u{e795} #S #[fg={success},bg={status_bg}]\u{e0b4} ");
            left_narrow = format!("#[fg={success},bg={status_bg}]\u{e0b6}#[fg={bg},bg={success},bold] \u{e795} #S #[fg={success},bg={status_bg}]\u{e0b4} ");
            window_formats = vec![
                format!("set -g window-status-format \"#[fg={},bg={}]  #I  #W  \"", muted, status_bg),
                format!("set -g window-status-current-format \"#[fg={cursor},bg={status_bg}]\u{e0b6}#[fg={bg},bg={cursor},bold] #I  #W #[fg={cursor},bg={status_bg}]\u{e0b4}\""),
            ];
            let date_on = format!("#[fg={bg},bg={success},bold] \u{f073} %a %-d %b #[fg={accent},bg={success}]\u{e0b6}#[fg={fg},bg={accent},bold] \u{f017} %H:%M #[fg={cursor},bg={accent}]\u{e0b6}#[fg={bg},bg={cursor},bold] \u{f007} #H #[fg={cursor},bg={status_bg}]\u{e0b4}");
            let time_on = format!("#[fg={bg},bg={success},bold] \u{f017} %H:%M #[fg={success},bg={status_bg}]\u{e0b4}");
            if self.sysmon {
                right_wide = format!("#[fg={accent},bg={status_bg}]\u{e0b6}#[fg={fg},bg={accent}] {} #[fg={success},bg={accent}]\u{e0b6}{date_on}", sysmon(""));
                right_narrow = format!("#[fg={accent},bg={status_bg}]\u{e0b6}#[fg={fg},bg={accent}] {} #[fg={success},bg={accent}]\u{e0b6}{time_on}", compact(false));
            } else {
                right_wide = format!("#[fg={success},bg={status_bg}]\u{e0b6}{date_on}");
                right_narrow = format!("#[fg={success},bg={status_bg}]\u{e0b6}{time_on}");
            }
        } else {
            // minimal / plain
            header = "# Minimal Status Line Formatting";
            (left_len, right_len) = (30, 120);
            left_wide = format!("#[fg={accent},bold][#S] ");
            left_narrow = left_wide.clone();
            window_formats = vec![
                format!("set -g window-status-format \"#[fg={}]#I:#W\"", muted),
                format!("set -g window-status-current-format \"#[fg={cursor},bold][#I:#W]\""),
            ];
            if self.sysmon {
                right_wide = format!(
                    "#[fg={subtle}]{}  %a %-d %b %H:%M #[fg={fg},bold]#H",
                    sysmon("--ascii")
                );
                right_narrow = format!("#[fg={subtle}]{} #[fg={fg},bold]%H:%M", compact(true));
            } else {
                right_wide = format!("#[fg={subtle}]%a %-d %b %H:%M #[fg={fg},bold]#H");
                right_narrow = format!("#[fg={fg},bold]%H:%M");
            }
        }
        // Linux-console variant: ASCII glyphs and named colours (a hex palette collapses on 8/16 colours).
        let c = &self.console.colors;
        let (vfg, vaccent, vcursor, vmuted) = (&c["fg"], &c["accent"], &c["cursor"], &c["muted"]);
        let vt_left = format!("#[fg={vaccent},bold][#S] ");
        let (vt_right_wide, vt_right_narrow) = if self.sysmon {
            (
                format!(
                    "#[fg={vmuted}]{}  %a %-d %b %H:%M #[fg={vfg},bold]#H",
                    sysmon("--ascii")
                ),
                format!("#[fg={vmuted}]{} #[fg={vfg},bold]%H:%M", compact(true)),
            )
        } else {
            (
                format!("#[fg={vmuted}]%a %-d %b %H:%M #[fg={vfg},bold]#H"),
                format!("#[fg={vfg},bold]%H:%M"),
            )
        };
        let vt_windows = [
            ("window-status-format", format!("#[fg={vmuted}]#I:#W")),
            (
                "window-status-current-format",
                format!("#[fg={vcursor},bold][#I:#W]"),
            ),
        ];
        // Styled and console variants live in their own options and are chosen per client by indirection: a
        // literal #{?cond,A,B} would split at the commas inside #[fg=..,bg=..] and blank the status line.
        // `#{T:@option}` expands the stored format with strftime(3), as status-left/right themselves are expanded.
        let console_on = "#{E:@mios-console-client}";
        let narrow = format!("#{{e|<:#{{client_width}},{}}}", self.narrow_cols);
        let pick = |name: &str, suffix: &str| -> String {
            if self.narrow_cols > 0 {
                format!("#{{?{narrow},#{{T:@mios-{name}{suffix}-narrow}},#{{T:@mios-{name}{suffix}-wide}}}}")
            } else {
                format!("#{{T:@mios-{name}{suffix}-wide}}")
            }
        };
        let side = |name: &str,
                    wide: &str,
                    compact: &str,
                    vt_wide: &str,
                    vt_narrow: &str|
         -> Vec<String> {
            let mut out = vec![format!("set -g @mios-{name}-wide \"{wide}\"")];
            if self.narrow_cols > 0 {
                out.push(format!("set -g @mios-{name}-narrow \"{compact}\""));
            }
            out.push(format!("set -g @mios-{name}-vt-wide \"{vt_wide}\""));
            if self.narrow_cols > 0 {
                out.push(format!("set -g @mios-{name}-vt-narrow \"{vt_narrow}\""));
            }
            out.push(format!(
                "set -g {name} \"#{{?{console_on},{},{}}}\"",
                pick(name, "-vt"),
                pick(name, "")
            ));
            out
        };
        lines.push(header.to_string());
        lines.push(format!("set -g status-left-length {left_len}"));
        lines.extend(side(
            "status-left",
            &left_wide,
            &left_narrow,
            &vt_left,
            &vt_left,
        ));
        for (styled, (name, vt)) in window_formats.iter().zip(vt_windows.iter()) {
            let prefix = format!("set -g {name} \"");
            let value = styled
                .strip_prefix(&prefix)
                .and_then(|v| v.strip_suffix('"'))
                .ok_or("internal: window format shape")?;
            lines.push(format!("set -g @mios-{name}-sty \"{value}\""));
            lines.push(format!("set -g @mios-{name}-vt \"{vt}\""));
            lines.push(format!(
                "set -g {name} \"#{{?{console_on},#{{E:@mios-{name}-vt}},#{{E:@mios-{name}-sty}}}}\""
            ));
        }
        lines.push(format!("set -g status-right-length {right_len}"));
        lines.extend(side(
            "status-right",
            &right_wide,
            &right_narrow,
            &vt_right_wide,
            &vt_right_narrow,
        ));

        // The native relay, like sysmon, is available in the Linux guest only.
        if let Some(hud) = self.agent_hud.as_ref().filter(|_| self.sysmon) {
            // Preserve tmux's desktop layout and its left/right budgets exactly. Select the HUD
            // only outside workspaces and only when it has content. Workspaces keep
            // their desktop navigation; agent state remains in the pane header.
            // Capture once, making source-file idempotent; no styles appear inside conditionals.
            lines.push("if-shell -F '#{==:#{@mios-status-format-desktop},}' 'set -gF @mios-status-format-desktop \"#{status-format[0]}\"'".into());
            lines.push(format!("set -g @mios-agent-selected '{}'", hud.selector));
            lines.push(format!(
                "set -g @mios-agent-hud-wide \"#({})\"",
                hud.command
            ));
            lines.push(format!(
                "set -g @mios-agent-hud-narrow \"#({} --compact)\"",
                hud.command
            ));
            lines.push(format!("set -g @mios-agent-hud \"#{{?{narrow},#{{E:@mios-agent-hud-narrow}},#{{E:@mios-agent-hud-wide}}}}\""));
            lines.push("set -g status-format[0] \"#{?#{&&:#{==:#{@mios-workspace-head},},#{&&:#{E:@mios-agent-selected},#{!=:#{E:@mios-agent-hud},}}},#{E:@mios-agent-hud},#{E:@mios-status-format-desktop}}\"".into());
        } else {
            // Disabling the preset on reload restores the saved desktop row.
            lines.push("if-shell -F '#{!=:#{@mios-status-format-desktop},}' 'set -gF status-format[0] \"#{@mios-status-format-desktop}\"'".into());
        }

        if let Some(header) = &self.header {
            lines.push("set -gw pane-border-status top".to_string());
            lines.push("set -gw @mios-float-chrome 1".to_string());
            lines.push("set -gw @mios-rounded-tiled-piping 1".to_string());
            lines.push(r##"set -gw pane-border-format "#{E:@mios-pane-header}""##.to_string());
            // A non-executable palette record for the pre-login greeter.
            // Both UIs consume the same rendered color and glyph roles.
            let token = |name: &str| &p[name.trim_start_matches("colors.")];
            let fields = [
                &p["chrome_canvas"],
                &p["fg"],
                token(&header.title_fill),
                token(&header.title_text),
                token(&header.title_label_fill),
                token(&header.title_label_text),
                token(&header.control_colors["close"]),
                token(&header.control_colors["zoom"]),
                &p["cursor"],
                &self.prompt.powerline_left,
                &self.prompt.powerline_right,
                &header.control_glyphs["close"],
                &header.control_glyphs["zoom"],
                &header.app_glyph,
                &self.icons.icon_time,
            ];
            // The Windows host has no greeter, and its ASCII configuration stays ASCII.
            let windows_ascii = !self.sysmon && self.glyph_mode == "ascii";
            if !windows_ascii
                && fields
                    .iter()
                    .all(|s| !s.is_empty() && !s.contains(char::is_whitespace))
            {
                let record = fields.map(String::as_str).join(" ");
                lines.push(format!("# mios-greeter-v1 {record}"));
            }
            lines.extend(header.lines(self));
        }

        let substitutions: Vec<(char, &str)> = vec![
            ('', &self.prompt.powerline_left),
            ('', &self.prompt.powerline_right),
            ('', &self.prompt.powerline_right_soft),
            ('', &self.prompt.powerline_right),
            ('', &self.prompt.powerline_left),
            ('', &self.icons.icon_os),
            ('', &self.icons.icon_terminal),
            ('', &self.icons.icon_time),
            ('', &self.icons.icon_date),
            ('', &self.icons.icon_user),
        ];

        for (_, val) in &substitutions {
            if val
                .chars()
                .any(|c| c == '\n' || c == '\r' || c == '\0' || c == '"' || c == '\\')
            {
                return Err("[theme.tmux]/[theme.prompt] unsafe tmux glyph".to_string());
            }
        }

        let mut raw = lines.join("\n");
        raw.push('\n');

        let mut translated = String::with_capacity(raw.len());
        for ch in raw.chars() {
            if let Some((_, repl)) = substitutions.iter().find(|(k, _)| *k == ch) {
                translated.push_str(repl);
            } else {
                translated.push(ch);
            }
        }

        Ok(translated)
    }
}

#[cfg(test)]
mod border_policy_tests {
    use super::*;

    #[test]
    fn native_tmux_border_projection_gates_rounded_panes_on_capability() {
        let mut doc: toml::Value = include_str!("../../../../usr/share/mios/mios.toml")
            .parse()
            .unwrap();
        let default = TmuxThemeEngine::from_toml(&doc, None, None)
            .unwrap()
            .generate_config()
            .unwrap();
        assert!(default.contains("set -g pane-border-lines single"));
        doc["theme"]["tmux"]["pane_border_lines"] = toml::Value::String("rounded".into());
        let config = TmuxThemeEngine::from_toml(&doc, None, None)
            .unwrap()
            .generate_config()
            .unwrap();
        assert!(config.contains("if -F '#{mios_rounded_pane_borders}' 'set -g pane-border-lines rounded' 'set -g pane-border-lines single'"));
        assert!(config.contains("set -g popup-border-lines rounded"));
        assert!(config.contains("set -g window-status-style default"));
        assert!(config.contains("set -g window-status-current-style default"));
        assert!(config.contains("set -g menu-border-lines rounded"));
        doc["theme"]["tmux"]["pane_border_lines"] = toml::Value::String("invalid".into());
        assert!(TmuxThemeEngine::from_toml(&doc, None, None)
            .unwrap_err()
            .contains("pane_border_lines"));
    }
}

#[cfg(test)]
mod remote_status_tests {
    use super::*;

    fn ssot() -> toml::Value {
        include_str!("../../../../usr/share/mios/mios.toml")
            .parse()
            .unwrap()
    }
    fn with(mut doc: toml::Value, edits: &[(&str, toml::Value)]) -> toml::Value {
        for (k, v) in edits {
            doc["theme"]["tmux"]
                .as_table_mut()
                .unwrap()
                .insert(k.to_string(), v.clone());
        }
        doc
    }
    fn strs(v: &[&str]) -> toml::Value {
        toml::Value::Array(
            v.iter()
                .map(|s| toml::Value::String(s.to_string()))
                .collect(),
        )
    }
    fn render(doc: &toml::Value, style: &str, sysmon: bool) -> String {
        let mut engine = TmuxThemeEngine::from_toml(doc, Some(style), None).unwrap();
        engine.style = style.to_string();
        engine.sysmon = sysmon;
        engine.generate_config().unwrap()
    }
    /// The quoted value of `set -g <name> "..."` in a rendered config.
    fn value(config: &str, name: &str) -> String {
        let prefix = format!("set -g {name} \"");
        let line = config
            .lines()
            .find(|l| l.starts_with(&prefix))
            .unwrap_or_else(|| panic!("{name} missing"));
        line[prefix.len()..line.len() - 1].to_string()
    }
    fn narrow_doc() -> toml::Value {
        with(
            ssot(),
            &[
                ("narrow_cols", toml::Value::Integer(100)),
                ("narrow_sysmon_cols", toml::Value::Integer(24)),
            ],
        )
    }
    fn legacy_doc() -> toml::Value {
        with(ssot(), &[("narrow_cols", toml::Value::Integer(0))])
    }

    #[test]
    fn agent_preset_contains_only_bounded_operational_command_and_desktop_is_unchanged() {
        let enabled = ssot();
        let mut disabled = enabled.clone();
        disabled["theme"]["tmux"]["presets"]["agent"]["enabled"] = false.into();
        for style in ["rounded", "powerline", "minimal"] {
            let on = render(&enabled, style, true);
            let off = render(&disabled, style, true);
            for name in [
                "status-left",
                "status-right",
                "window-status-format",
                "window-status-current-format",
            ] {
                assert_eq!(value(&on, name), value(&off, name));
            }
            for name in ["status-left-length", "status-right-length"] {
                let prefix = format!("set -g {name} ");
                assert_eq!(
                    on.lines().find(|l| l.starts_with(&prefix)),
                    off.lines().find(|l| l.starts_with(&prefix))
                );
            }
            for name in ["@mios-agent-hud-wide", "@mios-agent-hud-narrow"] {
                let hud = value(&on, name);
                assert!(hud.contains("--status-segment #{q:pane_id} --socket #{q:socket_path}"));
                assert!(hud.contains("--interval 2") && hud.contains("--budget-ms 200"));
                for forbidden in ["sysmon", "%H", "%a", "#H", "#[", "weather", "music"] {
                    assert!(!hud.contains(forbidden), "{name}: {hud}");
                }
            }
            // Indirection keeps style commas out of the conditional, including on Linux VTs.
            assert_eq!(value(&on, "status-format[0]"),
                "#{?#{&&:#{==:#{@mios-workspace-head},},#{&&:#{E:@mios-agent-selected},#{!=:#{E:@mios-agent-hud},}}},#{E:@mios-agent-hud},#{E:@mios-status-format-desktop}}");
        }
    }

    #[test]
    fn agent_preset_rejects_injection_extra_fields_and_invalid_budgets() {
        for (key, val) in [
            ("budget_ms", toml::Value::Integer(0)),
            ("budget_ms", toml::Value::Integer(1001)),
            ("session_patterns", strs(&["lane-*,#(touch bad)"])),
            ("window_names", strs(&["bad'quote"])),
            (
                "compact_segments",
                strs(&["identity", "state", "unread", "clock"]),
            ),
            (
                "segments",
                toml::Value::Array(vec![toml::Value::Integer(0)]),
            ),
        ] {
            let mut doc = ssot();
            doc["theme"]["tmux"]["presets"]["agent"][key] = val;
            assert!(TmuxThemeEngine::from_toml(&doc, None, None).is_err());
        }
    }

    #[test]
    fn headers_share_palette_and_owned_tiled_controls() {
        let doc = ssot();
        let config = render(&doc, "rounded", true);
        let controls = value(&config, "@mios-header-controls-nerd");
        assert!(controls.starts_with("#[align=left]"));
        for key in ["close", "park", "zoom", "float"] {
            let reference = doc["theme"]["tmux"]["header"]["control_colors"][key]
                .as_str()
                .unwrap();
            let color = doc["colors"][reference.strip_prefix("colors.").unwrap()]
                .as_str()
                .unwrap();
            assert!(controls.contains(&format!("#[fg={color}]")));
        }
        for tier in ["nerd", "ascii", "vt"] {
            let header = value(&config, &format!("@mios-pane-header-agent-{tier}"));
            assert!(header.starts_with("#[align=left]"));
            let control = header
                .find("@mios-tiled-controls-")
                .expect("owned tile controls");
            let app = header.find("@mios-header-app-").expect("application glyph");
            assert!(control < app);
            assert!(header.contains("mios-tmux-title-ticker"));
            assert!(header.contains("@mios-workspace-short-name"));
            assert!(header.contains("@mios-workspace-task-id"));
            assert!(header.contains("@mios-workspace-task-tag"));
            assert!(header.contains("@mios-workspace-slot")); // ownership predicate only
            assert!(!header.contains("},Job"));
            if tier != "vt" {
                assert!(!header.contains("@mios-workspace-task-title"));
                assert!(header.contains("T-"));
            }
            assert!(!header.contains("@mios-agent-hud"));
            assert!(!header.contains("@mios-title-state"));
            for kind in ["plain", "agent"] {
                let compact = value(&config, &format!("@mios-compact-pane-{kind}-{tier}"));
                assert!(compact.starts_with("#[align=left]"));
                assert!(
                    compact.find("@mios-tiled-controls-").unwrap()
                        < compact.find("@mios-header-app-").unwrap()
                );
                assert!(!compact.contains("@mios-agent-hud"));
            }
        }
        assert_eq!(
            doc["terminal"]["desktop"]["layout"]["workspace"]["compact_border_format"].as_str(),
            Some("#{E:@mios-compact-pane-header}")
        );
        assert!(value(&config, "@mios-header-controls-vt").is_ascii());
        assert!(value(&config, "@mios-header-controls-vt").contains("#[fg=white][x]"));
        assert!(value(&config, "@mios-popup-header").contains("@mios-popup-controls"));
        assert_eq!(
            doc["terminal"]["desktop"]["layout"]["workspace"]["desktop_border_lines"].as_str(),
            Some("single")
        );
    }

    #[test]
    fn popup_title_reuses_chrome_and_treats_title_as_literal() {
        let title = popup_chrome_title("Launcher\n#(example)");
        assert!(title.contains("@mios-popup-controls"));
        assert!(title.contains("@mios-popup-app") && title.contains("@mios-popup-state"));
        assert!(title.contains("Launcher##(example)") && !title.contains('\n'));
        let cfg = render(&ssot(), "rounded", true);
        assert!(cfg.contains(r##"set -gw pane-border-format "#{E:@mios-pane-header}""##));
        assert!(cfg.contains("set -gw pane-border-status top"));
    }

    #[test]
    fn terminal_palette_is_projected_for_both_clients() {
        for mode in ["light", "dark"] {
            let mut doc = ssot();
            doc["theme"]["mode"] = mode.into();
            let config = render(&doc, "rounded", true);
            let fields = config
                .lines()
                .find_map(|line| line.strip_prefix("# mios-greeter-v1 "))
                .unwrap();
            let words: Vec<_> = fields.split_whitespace().collect();
            assert_eq!(words.len(), 15);
            let key = if mode == "light" { "silver" } else { "bg" };
            assert_eq!(words[0], doc["colors"][key].as_str().unwrap());
            assert_ne!(words[0], words[1]);
            assert_eq!(
                words[9],
                doc["theme"]["prompt"]["powerline_left"].as_str().unwrap()
            );
            assert_eq!(
                words[11],
                doc["theme"]["tmux"]["header"]["control_glyphs"]["close"]
                    .as_str()
                    .unwrap()
            );
        }
    }

    #[test]
    fn tiled_title_uses_shared_dots_joined_to_name_and_status() {
        for mode in ["dark", "light"] {
            let mut doc = ssot();
            doc["theme"]["mode"] = mode.into();
            let cfg = render(&doc, "rounded", true);
            let nerd = value(&cfg, "@mios-tiled-controls-nerd");
            let float = value(&cfg, "@mios-floating-pane-controls-nerd");
            let glyphs = &doc["theme"]["tmux"]["header"]["control_glyphs"];
            for action in ["close", "zoom"] {
                let glyph = glyphs[action].as_str().unwrap();
                assert!(nerd.contains(glyph) && float.contains(glyph));
            }
            let left = doc["theme"]["prompt"]["powerline_left"].as_str().unwrap();
            let right = doc["theme"]["prompt"]["powerline_right"].as_str().unwrap();
            assert_eq!(nerd.matches("range=control|").count(), 2);
            assert!(!nerd.contains(left) && !nerd.contains(right));
            let frame = value(&cfg, "@mios-title-left-nerd");
            let rail = frame
                .split("fg=")
                .nth(1)
                .unwrap()
                .split(',')
                .next()
                .unwrap();
            for key in [
                "@mios-tiled-controls-nerd",
                "@mios-popup-controls-nerd",
                "@mios-floating-pane-controls-nerd",
            ] {
                let controls = value(&cfg, key);
                assert_eq!(
                    controls.matches("range=control|").count(),
                    controls.matches(&format!("bg={rail}]")).count()
                );
            }
            for key in [
                "@mios-tiled-pane-plain-nerd",
                "@mios-pane-header-agent-nerd",
                "@mios-compact-pane-plain-nerd",
                "@mios-compact-pane-agent-nerd",
            ] {
                let header = value(&cfg, key);
                assert!(header.starts_with(&format!("#[align=left]#[fg={rail},")));
                assert!(header
                    .rsplit_once("#[fg=")
                    .unwrap()
                    .1
                    .starts_with(&format!("{rail},bg=")));
                assert!(header.ends_with(&format!("{right}#[default]")));
                assert!(!header.contains("#[align=centre]"));
            }
            for key in [
                "@mios-tiled-pane-plain-nerd",
                "@mios-pane-header-agent-nerd",
            ] {
                let header = value(&cfg, key);
                assert_eq!(header.matches(left).count(), 1);
                assert!(header.matches(right).count() >= 2);
                assert!(header.contains("@mios-tiled-controls-nerd"));
            }
            let vt = value(&cfg, "@mios-tiled-controls-vt");
            assert!(vt.contains("fg=black,bg=white] [x]") && vt.contains(" [+]") && vt.is_ascii());
            let running = value(&cfg, "@mios-tiled-state-nerd-running");
            assert!(!running.contains(left) && !running.contains(right));
            assert_ne!(running, value(&cfg, "@mios-tiled-state-nerd-blocked"));
            assert!(value(&cfg, "@mios-tiled-state-vt-running").contains("fg=black,bg=white]run"));
            let pinned = value(&cfg, "@mios-tiled-pane-plain-nerd");
            assert!(pinned.contains(" | metrics") && pinned.contains(" | system"));
            assert!(pinned.contains("@mios-workspace-reserved") && pinned.contains(" | ready"));
            assert!(!pinned.contains("@mios-agent-state"));
        }
    }

    /// Evaluates the real header, tiled and title state formats on a private tmux server.
    /// Fails (never skips) when tmux is absent.
    #[test]
    fn waiting_state_aliases_map_in_header_tiled_and_title_formats() {
        use std::process::Command;
        struct Server(std::path::PathBuf);
        impl Drop for Server {
            fn drop(&mut self) {
                let _ = Command::new("tmux")
                    .arg("-S")
                    .arg(&self.0)
                    .arg("kill-server")
                    .output();
            }
        }
        let dir = tempfile::Builder::new()
            .prefix("mios-waiting-alias-")
            .tempdir()
            .unwrap();
        let server = Server(dir.path().join("tmux"));
        let tmux = |args: &[&str]| -> String {
            let out = Command::new("tmux")
                .arg("-S")
                .arg(&server.0)
                .args(args)
                .output()
                .expect("tmux must be installed to run this test");
            assert!(
                out.status.success(),
                "tmux {args:?}: {}",
                String::from_utf8_lossy(&out.stderr)
            );
            String::from_utf8(out.stdout)
                .unwrap()
                .trim_end()
                .to_string()
        };
        tmux(&[
            "-f",
            "/dev/null",
            "new-session",
            "-d",
            "-s",
            "alias",
            "-n",
            "shell",
        ]);
        let config = render(&ssot(), "rounded", true);
        let selected = config
            .lines()
            .filter(|l| {
                l.starts_with("set -g @mios-header-state-")
                    || l.starts_with("set -g @mios-tiled-state-")
                    || l.starts_with("set -g @mios-title-state ")
            })
            .collect::<Vec<_>>()
            .join("\n");
        let path = dir.path().join("states.conf");
        std::fs::write(&path, selected).unwrap();
        tmux(&["source-file", path.to_str().unwrap()]);
        let eval = |state: &str, option: &str| -> String {
            tmux(&["set-option", "-p", "@mios-agent-state", state]);
            tmux(&["display-message", "-p", &format!("#{{E:@mios-{option}}}")])
        };
        for (raw, canonical) in [
            ("waiting-auth", "waiting"),
            ("waiting sign-in", "waiting"),
            ("waiting-sign-in", "waiting"),
            ("waiting-signin", "waiting"),
            ("waiting-resume", "blocked"),
            ("stopped", "unknown"),
        ] {
            for tier in ["nerd", "ascii", "vt"] {
                for family in ["header-state", "tiled-state"] {
                    assert_eq!(
                        eval(raw, &format!("{family}-{tier}")),
                        eval(canonical, &format!("{family}-{tier}-{canonical}")),
                        "{raw} {family} {tier}"
                    );
                }
            }
            assert_eq!(eval(raw, "title-state"), canonical, "{raw} title-state");
            assert_eq!(tmux(&["show-options", "-pv", "@mios-agent-state"]), raw);
        }
        // The aliases must map to distinct presentations; unknown must not collapse into them.
        assert_ne!(
            eval("waiting-auth", "header-state-ascii"),
            eval("stopped", "header-state-ascii")
        );
        assert_ne!(
            eval("waiting-resume", "title-state"),
            eval("stopped", "title-state")
        );
    }

    #[test]
    fn header_rejects_unsafe_text_and_nonpalette_colors() {
        for (table, key, bad) in [
            ("control_colors", "close", "red"),
            ("control_colors", "close", "colors.absent"),
            ("control_glyphs", "close", "#(unsafe)"),
            ("ascii_fallback", "running", "▶"),
            ("status_glyphs", "waiting", "bad,format"),
        ] {
            let mut doc = ssot();
            doc["theme"]["tmux"]["header"][table][key] = bad.into();
            assert!(TmuxThemeEngine::from_toml(&doc, None, None).is_err());
        }
    }

    #[test]
    #[ignore = "requires tmux; run explicitly on the native build host"]
    fn agent_hud_live_tmux_selection_reload_and_console_formats() {
        use std::process::Command;
        struct Server(std::path::PathBuf);
        impl Drop for Server {
            fn drop(&mut self) {
                let _ = Command::new("tmux")
                    .args(["-S"])
                    .arg(&self.0)
                    .arg("kill-server")
                    .output();
            }
        }
        let dir = tempfile::Builder::new()
            .prefix("mios-agent-hud-")
            .tempdir()
            .unwrap();
        let server = Server(dir.path().join("tmux"));
        let tmux = |args: &[&str]| -> String {
            let out = Command::new("tmux")
                .arg("-S")
                .arg(&server.0)
                .args(args)
                .output()
                .unwrap();
            assert!(
                out.status.success(),
                "tmux {args:?}: {}",
                String::from_utf8_lossy(&out.stderr)
            );
            String::from_utf8(out.stdout)
                .unwrap()
                .trim_end()
                .to_string()
        };
        tmux(&[
            "-f",
            "/dev/null",
            "new-session",
            "-d",
            "-s",
            "desktop",
            "-n",
            "shell",
        ]);
        let desktop = tmux(&["show-options", "-gv", "status-format[0]"]);
        let mut doc = ssot();
        let apply = |doc: &toml::Value| {
            let config = render(doc, "rounded", true);
            // Exercise real tmux syntax while leaving workspace/desktop hooks outside this fixture.
            let selected = config
                .lines()
                .filter(|l| {
                    l.starts_with("set -g @mios-agent-")
                        || l.starts_with("set -g @mios-header-")
                        || l.starts_with("set -g @mios-pane-header")
                        || l.starts_with("set -g @mios-popup-header")
                        || l.starts_with("set -g status-format[0]")
                        || l.starts_with("if-shell -F '#{")
                            && l.contains("@mios-status-format-desktop")
                })
                .collect::<Vec<_>>()
                .join("\n");
            let path = dir.path().join("theme.conf");
            std::fs::write(&path, selected).unwrap();
            tmux(&["source-file", path.to_str().unwrap()]);
        };
        apply(&doc);
        apply(&doc);
        assert_eq!(
            tmux(&["show-options", "-gv", "@mios-status-format-desktop"]),
            desktop
        );
        let chosen = || tmux(&["display-message", "-p", "#{E:@mios-agent-selected}"]);
        assert_eq!(chosen(), "0");
        for session in ["lane-12", "lane-test"] {
            tmux(&["rename-session", session]);
            assert_eq!(chosen(), "1");
        }
        tmux(&["rename-session", "desktop"]);
        for window in ["MiOS AI", "MiOS AI Workers", "cloud-lanes"] {
            tmux(&["rename-window", window]);
            assert_eq!(chosen(), "1");
        }
        tmux(&["rename-window", "shell"]);
        tmux(&["set-option", "-p", "@mios-agent-kind", "cli"]);
        assert_eq!(chosen(), "1");
        tmux(&["set-option", "-pu", "@mios-agent-kind"]);
        for profile in ["dev", "devcontainer"] {
            tmux(&["set-option", "@mios-profile", profile]);
            assert_eq!(chosen(), "1");
            tmux(&["set-option", "-u", "@mios-profile"]);
            doc["theme"]["tmux"]["profile"] = profile.into();
            apply(&doc);
            assert_eq!(chosen(), "1");
            doc["theme"]["tmux"]["profile"] = "".into();
            apply(&doc);
            assert_eq!(chosen(), "0");
        }
        tmux(&["set-option", "-p", "@mios-agent-kind", "cli"]);
        tmux(&[
            "set-option",
            "-g",
            "@mios-agent-hud-wide",
            "lane-12 running unread:0",
        ]);
        tmux(&[
            "set-option",
            "-g",
            "@mios-agent-hud-narrow",
            "lane-12 running unread:0",
        ]);
        tmux(&["set-option", "-g", "@mios-console-client", "1"]);
        assert_eq!(
            tmux(&["display-message", "-p", "#{E:status-format[0]}"]),
            "lane-12 running unread:0"
        );
        let selected_row = || tmux(&["display-message", "-p", "#{E:status-format[0]}"]);
        tmux(&[
            "set-option",
            "-g",
            "@mios-status-format-desktop",
            "Desktop navigation",
        ]);
        tmux(&["set-option", "-w", "@mios-workspace-head", "%0"]);
        assert_eq!(selected_row(), "Desktop navigation");
        tmux(&["set-option", "-wu", "@mios-workspace-head"]);
        for name in ["@mios-agent-hud-wide", "@mios-agent-hud-narrow"] {
            tmux(&["set-option", "-g", name, ""]);
        }
        assert_eq!(selected_row(), "Desktop navigation");
        tmux(&["set-option", "-g", "@mios-status-format-desktop", &desktop]);
        let pane_pid = tmux(&["display-message", "-p", "#{pane_pid}"]);
        doc["theme"]["tmux"]["glyph_mode"] = "nerd".into();
        doc["theme"]["tmux"]["remote_glyph_mode"] = "nerd".into();
        doc["theme"]["tmux"]["narrow_cols"] = 0.into();
        apply(&doc);
        for (raw, canonical) in [
            ("waiting-auth", "waiting"),
            ("waiting sign-in", "waiting"),
            ("waiting-sign-in", "waiting"),
            ("waiting-signin", "waiting"),
            ("waiting-resume", "blocked"),
            ("stopped", "unknown"),
            ("exited", "unknown"),
        ] {
            tmux(&["set-option", "-p", "@mios-agent-state", raw]);
            for tier in ["nerd", "ascii", "vt"] {
                for family in ["header-state", "tiled-state"] {
                    assert_eq!(
                        tmux(&[
                            "display-message",
                            "-p",
                            &format!("#{{E:@mios-{family}-{tier}}}")
                        ]),
                        tmux(&[
                            "display-message",
                            "-p",
                            &format!("#{{E:@mios-{family}-{tier}-{canonical}}}")
                        ]),
                        "{raw} {family} {tier}"
                    );
                }
            }
            assert_eq!(tmux(&["show-options", "-pv", "@mios-agent-state"]), raw);
        }
        tmux(&["set-option", "-p", "@mios-agent-state", "running"]);
        tmux(&["select-pane", "-T", "lane-12"]);
        tmux(&["set-option", "-g", "@mios-agent-hud-wide", "unread:0"]);
        tmux(&["set-option", "-g", "@mios-console-client", "0"]);
        let nerd = tmux(&["display-message", "-p", "#{E:@mios-pane-header}"]);
        assert!(
            nerd.contains('') && nerd.contains("#[align=centre]lane-12"),
            "{nerd}"
        );
        assert!(!nerd.contains(''));
        assert!(tmux(&["display-message", "-p", "#{E:@mios-popup-header}"]).contains(''));
        tmux(&["set-option", "-g", "@mios-console-client", "1"]);
        let ascii = tmux(&["display-message", "-p", "#{E:@mios-pane-header}"]);
        assert!(
            ascii.is_ascii() && ascii.contains("#[fg=green]run#[default]"),
            "{ascii}"
        );
        assert!(
            tmux(&["display-message", "-p", "#{E:@mios-popup-header}"]).contains("#[fg=red][x]")
        );
        assert_eq!(tmux(&["display-message", "-p", "#{pane_pid}"]), pane_pid);
        doc["theme"]["tmux"]["presets"]["agent"]["enabled"] = false.into();
        apply(&doc);
        assert_eq!(tmux(&["show-options", "-gv", "status-format[0]"]), desktop);
    }
    #[test]
    fn wide_status_is_byte_identical_to_the_single_line_status() {
        for style in ["rounded", "powerline", "minimal"] {
            let legacy = render(&legacy_doc(), style, true);
            let responsive = render(&narrow_doc(), style, true);
            for side in ["status-left", "status-right"] {
                assert_eq!(
                    value(&legacy, &format!("@mios-{side}-wide")),
                    value(&responsive, &format!("@mios-{side}-wide")),
                    "{style} {side}"
                );
                assert_eq!(
                    value(&legacy, side),
                    format!("#{{?#{{E:@mios-console-client}},#{{T:@mios-{side}-vt-wide}},#{{T:@mios-{side}-wide}}}}")
                );
                assert_eq!(
                    value(&responsive, side),
                    format!("#{{?#{{E:@mios-console-client}},#{{?#{{e|<:#{{client_width}},100}},#{{T:@mios-{side}-vt-narrow}},#{{T:@mios-{side}-vt-wide}}}},#{{?#{{e|<:#{{client_width}},100}},#{{T:@mios-{side}-narrow}},#{{T:@mios-{side}-wide}}}}}}")
                );
            }
            for fmt in ["window-status-format", "window-status-current-format"] {
                assert_eq!(
                    value(&legacy, fmt),
                    value(&responsive, fmt),
                    "{style} {fmt}"
                );
            }
        }
    }

    #[test]
    fn wide_rounded_status_matches_the_pre_responsive_projection() {
        // The exact format the theme rendered before the narrow variant existed (placeholders before substitution).
        let doc = narrow_doc();
        let mut engine = TmuxThemeEngine::from_toml(&doc, Some("rounded"), None).unwrap();
        engine.style = "rounded".into();
        let p = engine.palette.clone();
        let (bg, fg, accent, cursor, success) = (
            p.get("ink").unwrap_or(&p["bg"]),
            &p["fg"],
            &p["accent"],
            &p["chrome_active"],
            &p["chrome_wave"],
        );
        let status_bg = match engine.status_background.as_str() {
            "terminal" => "default",
            "theme" => p["chrome_canvas"].as_str(),
            _ => {
                if engine.is_transparent {
                    "default"
                } else {
                    p["chrome_canvas"].as_str()
                }
            }
        };
        engine.prompt = PromptSettings {
            powerline_left: "\u{e0b6}".into(),
            powerline_right: "\u{e0b4}".into(),
            powerline_right_soft: "\u{e0b1}".into(),
        };
        engine.icons = IconSettings {
            icon_os: "\u{f17c}".into(),
            icon_terminal: "\u{e795}".into(),
            icon_time: "\u{f017}".into(),
            icon_date: "\u{f073}".into(),
            icon_user: "\u{f007}".into(),
        };
        let config = engine.generate_config().unwrap();
        assert_eq!(
            value(&config, "@mios-status-left-wide"),
            format!("#[fg={},bg={}]\u{e0b6}#[fg={},bg={},bold] \u{f17c} MiOS #[fg={},bg={}]\u{e0b4}#[fg={},bg={},bold] \u{e795} #S #[fg={},bg={}]\u{e0b4} ", accent, status_bg, fg, accent, accent, success, bg, success, success, status_bg)
        );
        assert_eq!(
            value(&config, "@mios-status-right-wide"),
            format!("#[fg={},bg={}]\u{e0b6}#[fg={},bg={}] #(/usr/libexec/mios/mios-sysmon-line) #[fg={},bg={}]\u{e0b6}#[fg={},bg={},bold] \u{f073} %a %-d %b #[fg={},bg={}]\u{e0b6}#[fg={},bg={},bold] \u{f017} %H:%M #[fg={},bg={}]\u{e0b6}#[fg={},bg={},bold] \u{f007} #H #[fg={},bg={}]\u{e0b4}", accent, status_bg, fg, accent, success, accent, bg, success, accent, success, fg, accent, cursor, accent, bg, cursor, cursor, status_bg)
        );
    }

    #[test]
    fn narrow_status_keeps_session_windows_compact_sysmon_and_time() {
        for style in ["rounded", "powerline", "minimal"] {
            let config = render(&narrow_doc(), style, true);
            let left = value(&config, "@mios-status-left-narrow");
            let right = value(&config, "@mios-status-right-narrow");
            assert!(
                left.contains("#S") && !left.contains("MiOS"),
                "{style}: {left}"
            );
            let compact = if style == "minimal" {
                "#(/usr/libexec/mios/mios-sysmon-line --compact 24 --ascii)"
            } else {
                "#(/usr/libexec/mios/mios-sysmon-line --compact 24)"
            };
            assert!(right.contains(compact), "{style}: {right}");
            assert!(right.contains("%H:%M"), "{style}: {right}");
            for dropped in ["%a", "%-d", "%b", "#H"] {
                assert!(!right.contains(dropped), "{style} keeps {dropped}: {right}");
            }
            // the window list is not conditional: narrow clients keep it
            assert!(config.contains("set -g window-status-format \""));
            assert!(config.contains("set -g window-status-current-format \""));
        }
    }

    #[test]
    fn truecolor_terms_render_indexed_rgb_and_tc_entries() {
        let doc = with(
            ssot(),
            &[
                ("truecolor_terms", strs(&["xterm*", "alacritty*"])),
                ("remote_truecolor_terms", strs(&["linux"])),
            ],
        );
        let config = render(&doc, "rounded", true);
        for line in [
            "set -s terminal-features[90] \"xterm*:RGB\"",
            "set -s terminal-features[91] \"alacritty*:RGB\"",
            "set -s terminal-overrides[90] \"xterm*:Tc\"",
            "set -s terminal-overrides[91] \"alacritty*:Tc\"",
        ] {
            assert!(config.lines().any(|l| l == line), "{line}");
        }
        // indexed, never appended: sourcing on every attach must not grow the arrays
        assert!(!config.contains("set -as terminal-"));
        // the Linux console is never granted RGB globally: a local VT keeps its 8 colours
        assert!(!config.contains("\"linux"));
    }

    #[test]
    fn unsafe_or_uncovered_terminal_settings_are_rejected() {
        for (key, v) in [
            ("truecolor_terms", strs(&["xterm*,linux:RGB"])),
            ("truecolor_terms", strs(&["xterm\"*"])),
            ("remote_truecolor_terms", strs(&["linux vt100"])),
            (
                "remote_term",
                toml::Value::String("xterm-256color:RGB".into()),
            ),
            ("narrow_cols", toml::Value::Integer(-1)),
            ("narrow_sysmon_cols", toml::Value::String("24".into())),
        ] {
            let doc = with(ssot(), &[(key, v.clone())]);
            assert!(
                TmuxThemeEngine::from_toml(&doc, None, None).is_err(),
                "{key} = {v}"
            );
        }
        // remote_term must itself be granted RGB, or the upgrade would not reach the palette
        let doc = with(
            ssot(),
            &[
                ("truecolor_terms", strs(&["alacritty*"])),
                ("remote_truecolor_terms", strs(&["linux"])),
                ("remote_term", toml::Value::String("xterm-256color".into())),
            ],
        );
        assert!(TmuxThemeEngine::from_toml(&doc, None, None)
            .unwrap_err()
            .contains("remote_term"));
    }

    #[test]
    fn remote_client_env_upgrades_only_listed_ssh_terms() {
        let doc = with(
            ssot(),
            &[
                ("truecolor_terms", strs(&["xterm*", "alacritty*"])),
                ("remote_truecolor_terms", strs(&["linux", "vt*"])),
                ("remote_term", toml::Value::String("xterm-256color".into())),
            ],
        );
        let engine = TmuxThemeEngine::from_toml(&doc, None, None).unwrap();
        let up = Some(("xterm-256color".to_string(), "truecolor".to_string()));
        assert_eq!(engine.remote_client_env("linux", true), up);
        assert_eq!(engine.remote_client_env("vt220", true), up);
        // a real local Linux VT console (no SSH) is never touched
        assert_eq!(engine.remote_client_env("linux", false), None);
        assert_eq!(engine.remote_client_env("vt220", false), None);
        // an unknown or unlisted TERM is never upgraded, even over SSH
        assert_eq!(engine.remote_client_env("dumb", true), None);
        assert_eq!(engine.remote_client_env("screen", true), None);
        assert_eq!(engine.remote_client_env("linux-16color", true), None);
        assert_eq!(engine.remote_client_env("", true), None);
        // a TERM already granted RGB keeps its own terminfo
        assert_eq!(engine.remote_client_env("xterm-256color", true), None);
        assert_eq!(engine.remote_client_env("alacritty", true), None);
        // no list, no upgrade
        let doc = with(ssot(), &[("remote_truecolor_terms", strs(&[]))]);
        let engine = TmuxThemeEngine::from_toml(&doc, None, None).unwrap();
        assert_eq!(engine.remote_client_env("linux", true), None);
    }

    #[test]
    fn host_guard_drops_the_linux_only_sysmon_path() {
        for style in ["rounded", "powerline", "minimal"] {
            for doc in [narrow_doc(), legacy_doc()] {
                let config = render(&doc, style, false);
                assert!(!config.contains("mios-sysmon-line"), "{style}");
                assert!(!config.contains("#("), "{style}: no shell job on the host");
                assert!(config.contains("%H:%M"), "{style}");
            }
            let config = render(&narrow_doc(), style, false);
            assert!(value(&config, "@mios-status-right-wide").contains("%a %-d %b"));
            assert!(!value(&config, "@mios-status-right-narrow").contains("%a"));
        }
    }

    #[test]
    fn menus_and_popups_take_the_palette() {
        let doc = ssot();
        let config = render(&doc, "rounded", true);
        let engine = TmuxThemeEngine::from_toml(&doc, None, None).unwrap();
        let p = &engine.palette;
        let surface = p.get("ink").unwrap_or(&p["bg"]);
        assert!(config.contains(&format!(
            "set -g menu-selected-style \"bg={},fg={},bold\"",
            p["chrome_active"], surface
        )));
        assert!(config.contains(&format!(
            "set -g menu-style \"bg={},fg={}\"",
            surface, p["fg"]
        )));
        assert!(config.contains(&format!("set -g popup-border-style \"fg={}\"", p["subtle"])));
    }

    #[test]
    fn automatic_glyphs_are_ascii_on_a_remote_client_or_a_plain_font() {
        for (mode, remote, font, wanted) in [
            ("auto", false, "Any Nerd Font", "nerd"),
            ("auto", true, "Any Nerd Font", "ascii"),
            ("auto", false, "Plain Mono", "ascii"),
            ("nerd", true, "Plain Mono", "nerd"),
            ("ascii", false, "Any Nerd Font", "ascii"),
        ] {
            let glyphs = client_glyphs(mode, remote, font);
            assert_eq!(glyphs, wanted, "{mode} {remote} {font}");
        }
    }

    #[test]
    fn mirrored_title_caps_resolve_the_same_canvas_colour() {
        for policy in ["theme", "terminal"] {
            let doc = with(ssot(), &[("pane_background", policy.into())]);
            let engine = TmuxThemeEngine::from_toml(&doc, Some("rounded"), None).unwrap();
            let canvas = if policy == "theme" {
                engine.palette["chrome_canvas"].as_str()
            } else {
                "default"
            };
            let config = engine.generate_config().unwrap();
            for (edge, glyph) in [("left", ''), ("right", '')] {
                let cap = value(&config, &format!("@mios-title-{edge}-nerd"));
                assert!(
                    cap.contains(&format!(",bg={canvas}]{glyph}")),
                    "{policy}/{edge}: {cap}"
                );
            }
        }
    }

    #[test]
    fn console_variants_use_named_colours_and_no_unescaped_branch_commas() {
        for style in ["rounded", "powerline", "minimal"] {
            for doc in [narrow_doc(), legacy_doc()] {
                let config = render(&doc, style, true);
                for line in config
                    .lines()
                    .filter(|l| l.starts_with("set -g @mios-") && l.contains("-vt"))
                {
                    assert!(
                        !line.contains("#[fg=#") && !line.contains("bg=#"),
                        "{style}: hex colour in console variant: {line}"
                    );
                    assert!(line.is_ascii(), "{style}: glyph in console variant: {line}");
                }
                // Every #{?..} the status uses picks between option indirections, never inline #[a,b] styles.
                for name in [
                    "status-left",
                    "status-right",
                    "window-status-format",
                    "window-status-current-format",
                ] {
                    let v = value(&config, name);
                    assert!(
                        !v.contains("#["),
                        "{style} {name}: inline style inside a conditional: {v}"
                    );
                }
            }
        }
        assert!(render(&ssot(), "rounded", true)
            .contains("set -g @mios-console-client '#{||:#{m:linux*,#{client_termname}},"));
    }

    #[test]
    fn workspace_hooks_come_from_the_ssot_and_skip_bare_and_hidden_sessions() {
        let config = render(&ssot(), "rounded", true);
        let hooks: Vec<&str> = config
            .lines()
            .filter(|l| l.starts_with("set-hook -g ") && l.contains("[90]"))
            .collect();
        assert_eq!(hooks.len(), 4);
        assert!(config.contains("set-hook -g alert-bell[82]"));
        for h in &hooks {
            assert!(
                h.contains("if-shell -F '#{&&:#{!=:#{@mios-bare},1},#{&&:#{E:@mios-visible-session},#{||:#{!=:#{@mios-workspace-applied},#{window_width}x#{window_height}},#{!=:#{@mios-workspace-viewport},#{window_width}x#{window_height}}}}}'"),
                "{h}"
            );
            assert!(h.contains("--workspace-hook ensure"), "native hook: {h}");
            assert!(
                !h.contains("python") && !h.contains("mios-mcp-server"),
                "never an interpreter per tmux event: {h}"
            );
        }
        assert!(config.contains("set-hook -gu client-focus-in[90]"));
        let doc = with(ssot(), &[("workspace_hooks", strs(&["client-attached"]))]);
        let one = render(&doc, "rounded", true);
        assert_eq!(
            one.lines()
                .filter(|l| l.starts_with("set-hook -g ") && l.contains("[90]"))
                .count(),
            1
        );
        let bad = with(ssot(), &[("workspace_hooks", strs(&["after-new-window"]))]);
        assert!(TmuxThemeEngine::from_toml(&bad, None, None)
            .unwrap_err()
            .contains("workspace_hooks"));
        assert!(config.contains("set -g @mios-visible-session '#{&&:#{!:#{m:mios-float-*,#{session_name}}},#{!:#{m:mios-workspace-*,#{session_name}}}}'"));
    }

    #[test]
    fn term_patterns_follow_tmux_fnmatch_subset() {
        assert!(term_pattern_matches("xterm*", "xterm-256color"));
        assert!(term_pattern_matches("xterm*", "xterm"));
        assert!(term_pattern_matches("*kitty*", "xterm-kitty"));
        assert!(term_pattern_matches("vt?20", "vt220"));
        assert!(term_pattern_matches("linux", "linux"));
        assert!(!term_pattern_matches("linux", "linux-16color"));
        assert!(!term_pattern_matches("vt*", "xterm"));
        assert!(!term_pattern_matches("", "linux"));
    }

    #[test]
    fn terminfo_lookup_needs_a_compiled_entry() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(dir.path().join("x")).unwrap();
        std::fs::write(dir.path().join("x/xterm-256color"), b"\x1a\x01").unwrap();
        std::fs::create_dir_all(dir.path().join("66")).unwrap();
        std::fs::write(dir.path().join("66/foot"), b"\x1a\x01").unwrap();
        let dirs = vec![dir.path().to_path_buf()];
        assert!(terminfo_exists("xterm-256color", &dirs));
        assert!(terminfo_exists("foot", &dirs));
        assert!(!terminfo_exists("xterm-kitty", &dirs));
        assert!(!terminfo_exists("../x/xterm-256color", &dirs));
        assert!(!terminfo_exists("", &dirs));
    }
}
