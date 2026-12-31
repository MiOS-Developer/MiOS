// AI-hint: mios-controls validation: renders the draft's compositor Lua through mios-gen (stdout only, the draft as a private user tier), runs the gate's keybind-collision analysis over the merged draft, adds controller system-layer checks, loads the merged draft through mios-inputd's own config validator (room table, Guide layer, ownership contract), renders tmux-os keys for a tmux change (private 0700 dir, removed after), and reports only findings the draft introduces.
// AI-related: src/mios-rs/mios-gate/src/keybinds.rs, tools/native/mios-gen/src/global_bindings.rs, tools/native/mios-inputd/src/config.rs (GlobalConfig::from_value), tools/native/mios-gen/src/terminal.rs (render-tmux-theme --runtime), tools/native/mios-controls/src/model.rs
// AI-functions: Validator::run, render_lua, render_tmux, inputd_findings, controller_findings, controller_role_findings, quirk_findings, Outcome::new_findings
use crate::model::{at, str_list, Layers};
use std::collections::BTreeSet;
use std::io::Write;
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use toml::Value;

#[derive(Clone, Debug, Default)]
pub struct Outcome {
    pub findings: Vec<String>,
    pub baseline: BTreeSet<String>,
    /// Baseline findings that only say a row's `controller` / `console.native` column disagrees with the controller
    /// tables of the layers as they are (a hand-edited tier moved a button). mios-inputd follows the tables, so
    /// `check` prints these as notes; a draft that adds one is still refused (it is a new finding).
    pub stale_columns: BTreeSet<String>,
    pub summary: String,
    /// the compositor session rendered for the draft (the editor shows its binds)
    pub lua: Option<String>,
}

impl Outcome {
    /// Findings the draft introduces; a defect already present below the draft never blocks an unrelated edit.
    pub fn new_findings(&self) -> Vec<&String> {
        self.findings
            .iter()
            .filter(|f| !self.baseline.contains(*f))
            .collect()
    }
    pub fn mentions(&self, id: &str) -> Vec<&String> {
        let needle = [format!("{id}:"), format!("{id} ["), format!("{id}#")];
        self.findings
            .iter()
            .filter(|f| needle.iter().any(|n| f.contains(n.as_str())))
            .collect()
    }
}

#[derive(Clone)]
pub struct Validator {
    pub mios_gen: PathBuf,
}

impl Validator {
    /// `MIOS_GEN` (a candidate generator under test, as mios-sync-theme reads it) wins over
    /// [desktop.controls].mios_gen.
    pub fn from_ssot(merged: &Value) -> Self {
        if let Some(p) = std::env::var_os("MIOS_GEN").filter(|p| !p.is_empty()) {
            return Self {
                mios_gen: PathBuf::from(p),
            };
        }
        let mios_gen = at(merged, "desktop.controls.mios_gen")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .unwrap_or("/usr/bin/mios-gen");
        Self {
            mios_gen: PathBuf::from(mios_gen),
        }
    }

    /// The Lua session the compositor would load for `user_text` as the user tier. mios-gen prints it with
    /// --runtime and writes nothing; the draft lives in a private 0600 file only for the call.
    /// The draft as a private 0600 user tier for the duration of `f` (removed afterwards).
    fn with_draft<T>(
        user_text: &str,
        f: impl FnOnce(&Path) -> Result<T, String>,
    ) -> Result<T, String> {
        let dir = runtime_dir();
        let n = SEQ.fetch_add(1, Ordering::Relaxed);
        let path = dir.join(format!(
            ".mios-controls-draft-{}-{n}.toml",
            std::process::id()
        ));
        let _cleanup = Remove(path.clone());
        let mut file = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&path)
            .map_err(|e| format!("{}: {e}", path.display()))?;
        file.write_all(user_text.as_bytes())
            .map_err(|e| e.to_string())?;
        drop(file);
        f(&path)
    }

    fn mios_gen(
        &self,
        layers: &Layers,
        draft: &Path,
        args: &[&str],
    ) -> Result<std::process::Output, String> {
        let root = layers.root.display().to_string();
        let mut cmd = Command::new(&self.mios_gen);
        if crate::model::rooted(&layers.root) {
            // the explicit root's vendor tier, never the session's MIOS_TOML / MIOS_VENDOR_TOML
            cmd.env_remove("MIOS_TOML")
                .env_remove("MIOS_VENDOR_TOML_D")
                .env(
                    "MIOS_VENDOR_TOML",
                    layers.root.join("usr/share/mios/mios.toml"),
                );
        }
        cmd.args(args)
            .args(["--root", &root])
            .env("MIOS_USER_TOML", draft)
            .env("MIOS_TOML_ROOT", &root)
            .env("MIOS_HOST_TOML", layers.root.join("etc/mios/mios.toml"))
            .stdin(Stdio::null())
            .output()
            .map_err(|e| format!("{}: {e}", self.mios_gen.display()))
    }

    /// The Lua session the compositor would load for `user_text` as the user tier. mios-gen prints it with
    /// --runtime and writes nothing.
    pub fn render_lua(&self, layers: &Layers, user_text: &str) -> Result<String, String> {
        Self::with_draft(user_text, |path| {
            let out = self.mios_gen(layers, path, &["render-hyprland", "--runtime"])?;
            if !out.status.success() {
                let err = String::from_utf8_lossy(&out.stderr);
                return Err(format!(
                    "render-hyprland rejected the draft: {}",
                    err.lines().last().unwrap_or("").trim()
                ));
            }
            String::from_utf8(out.stdout)
                .map_err(|_| "render-hyprland printed non-UTF-8 Lua".into())
        })
    }

    /// The tmux-os configuration for `user_text` as the user tier, projected by the same engine the terminal uses
    /// (mios-unit-gen's key grammar and duplicate checks) into a private 0700 directory that is removed afterwards.
    pub fn render_tmux(&self, layers: &Layers, user_text: &str) -> Result<String, String> {
        Self::with_draft(user_text, |path| {
            let n = SEQ.fetch_add(1, Ordering::Relaxed);
            let dir = runtime_dir().join(format!(".mios-controls-tmux-{}-{n}", std::process::id()));
            std::fs::DirBuilder::new()
                .mode(0o700)
                .create(&dir)
                .map_err(|e| format!("{}: {e}", dir.display()))?;
            let _cleanup = RemoveDir(dir.clone());
            let d = dir.display().to_string();
            let out = self.mios_gen(layers, path, &["render-tmux-theme", "--runtime", &d])?;
            if !out.status.success() {
                let err = String::from_utf8_lossy(&out.stderr);
                return Err(err
                    .lines()
                    .rfind(|l| !l.trim().is_empty())
                    .unwrap_or("failed")
                    .trim()
                    .to_owned());
            }
            std::fs::read_to_string(dir.join("tmux.conf")).map_err(|e| format!("tmux.conf: {e}"))
        })
    }

    fn analyze(
        &self,
        layers: &Layers,
        user_text: &str,
        check_tmux: bool,
    ) -> Result<(Vec<String>, String, String, BTreeSet<String>), String> {
        let user = crate::model::parse_value(user_text)?;
        let merged = layers.merged_with(user);
        let lua = self.render_lua(layers, user_text)?;
        let a = crate::keybinds::analyze(&merged, Some(&lua))?;
        // The Dock rule (Guide tap = Dock) binds the vendor defaults, which `mios-gate keybind-collisions` audits;
        // a host or user tier may move or unbind the Guide tap.
        let mut findings = a.findings;
        findings.retain(|f| !a.vendor_rule.contains(f));
        let claims: BTreeSet<String> = a.column_claims.into_iter().collect();
        findings.extend(controller_findings(&merged));
        findings.extend(inputd_findings(&merged));
        if check_tmux {
            if let Err(e) = self.render_tmux(layers, user_text) {
                findings.push(format!("tmux-os: the tmux-os keys do not project: {e}"));
            }
        }
        let summary = format!(
            "{} binding(s), {} compositor bind line(s), {} finding(s)",
            a.bindings,
            a.lua_literal,
            findings.len()
        );
        Ok((findings, summary, lua, claims))
    }

    /// Validate `draft_text` (the projected user tier) against the current user tier as the baseline.
    pub fn run(&self, layers: &Layers, draft_text: &str) -> Result<Outcome, String> {
        let (baseline, _, base_lua, stale) = self.analyze(layers, &layers.user_text, false)?;
        let stale_columns: BTreeSet<String> =
            stale.into_iter().filter(|f| baseline.contains(f)).collect();
        let (findings, summary, lua, _) = if draft_text == layers.user_text {
            let s = format!(
                "{} finding(s) (no changes)",
                baseline.len() - stale_columns.len()
            );
            (baseline.clone(), s, base_lua, BTreeSet::new())
        } else {
            let tmux_changed = crate::model::parse_value(draft_text)
                .ok()
                .and_then(|v| at(&v, "keybindings.tmux").cloned())
                != at(&layers.user_value, "keybindings.tmux").cloned();
            self.analyze(layers, draft_text, tmux_changed)?
        };
        Ok(Outcome {
            findings,
            baseline: baseline.into_iter().collect(),
            stale_columns,
            summary,
            lua: Some(lua),
        })
    }
}

static SEQ: AtomicU64 = AtomicU64::new(0);

fn runtime_dir() -> PathBuf {
    std::env::var_os("XDG_RUNTIME_DIR")
        .map(PathBuf::from)
        .filter(|p| p.is_dir())
        .unwrap_or_else(std::env::temp_dir)
}

struct RemoveDir(PathBuf);
impl Drop for RemoveDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// mios-inputd's own loader over the merged draft: the room table grammar, Guide layer, ownership contract (the
/// North capture button and the toggle chord cannot be room bindings) and action argv. The router refuses to start on
/// a map it rejects, so the editor refuses to write one.
pub fn inputd_findings(merged: &Value) -> Vec<String> {
    match mios_inputd::GlobalConfig::from_value(merged) {
        Ok(_) => Vec::new(),
        Err(e) => vec![format!("mios-inputd: {e}")],
    }
}

struct Remove(PathBuf);
impl Drop for Remove {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

/// Every controller role outside the system layer names a real button a device can press: the stick pseudo-keys
/// (LS_*/RS_*) are system-layer keys only, so a toggle chord, capture button or Guide bound to one could never fire.
/// The same rule mios-inputd's loader applies (mios_resolver::keybindings::button_code).
pub fn controller_role_findings(merged: &Value) -> Vec<String> {
    const LEGACY: [&str; 8] = [
        "grab_button",
        "resize_button",
        "view_mode_button",
        "jump_button",
        "crouch_button",
        "fullscreen_button",
        "shaderglass_toggle_button",
        "shaderglass_cycle_button",
    ];
    let mut out = Vec::new();
    let mut check = |tag: String, name: &str| {
        if let Err(e) = mios_resolver::keybindings::button_code(name) {
            out.push(format!("{tag}: {e}"));
        }
    };
    let strs = |path: &str| -> Vec<String> {
        at(merged, path)
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .map(str::to_owned)
            .collect()
    };
    for key in ["guide_button", "cursor_mode_button"] {
        if let Some(b) =
            at(merged, &format!("keybindings.global.controller.{key}")).and_then(Value::as_str)
        {
            check(format!("controller.{key}"), b);
        }
    }
    for b in strs("keybindings.global.controller.mode_override_chord") {
        check("controller.mode_override_chord".into(), &b);
    }
    if let Some(room) = at(merged, "keybindings.global.controller.room").and_then(Value::as_table) {
        for b in room.keys() {
            check(format!("controller.room.{b}"), b);
        }
    }
    for b in strs("desktop.hyprland.hypr3d.controller.toggle_chord") {
        check("hypr3d.controller.toggle_chord".into(), &b);
    }
    for key in LEGACY {
        if let Some(b) =
            at(merged, &format!("desktop.hyprland.hypr3d.controller.{key}")).and_then(Value::as_str)
        {
            check(format!("hypr3d.controller.{key}"), b);
        }
    }
    for b in strs("keybindings.controller.hypr3d_toggle_chord") {
        check("keybindings.controller.hypr3d_toggle_chord".into(), &b);
    }
    out.extend(quirk_findings(merged));
    out
}

/// A quirk remap code: a button name (never a stick pseudo-key) or a hex evdev key code in 0x100..=0x2ff
/// (mios-inputd config.rs quirk_code, the same rule).
fn quirk_code(name: &str) -> Result<u16, String> {
    if let Some(hex) = name.strip_prefix("0x") {
        let c = u16::from_str_radix(hex, 16)
            .map_err(|_| format!("quirk code {name}: hex evdev key code"))?;
        return if (0x100..=0x2ff).contains(&c) {
            Ok(c)
        } else {
            Err(format!(
                "quirk code {name}: outside the evdev button range 0x100..0x2ff"
            ))
        };
    }
    mios_resolver::keybindings::button_code(name).map_err(|e| format!("quirk code {name}: {e}"))
}

/// `[keybindings.global.controller.quirks.<name>].remap`: the checks mios-inputd's loader refuses a quirk for
/// (config.rs Quirk::codes): every code is a real button or an evdev hex code, the map is one-to-one, and a target in
/// the face/shoulder/stick-click block (BTN_SOUTH..BTN_THUMBR) is itself remapped (a swap).
pub fn quirk_findings(merged: &Value) -> Vec<String> {
    const GAMEPAD_BLOCK: std::ops::RangeInclusive<u16> = 0x130..=0x13e;
    let mut out = Vec::new();
    let Some(quirks) = at(merged, "keybindings.global.controller.quirks").and_then(Value::as_table)
    else {
        return out;
    };
    for (name, q) in quirks {
        let tag = format!("controller.quirks.{name}");
        let Some(remap) = q.get("remap") else {
            continue;
        };
        let Some(remap) = remap.as_table() else {
            out.push(format!(
                "{tag}.remap: must be a table of reported = positional codes"
            ));
            continue;
        };
        let mut codes = std::collections::BTreeMap::new();
        let mut targets = BTreeSet::new();
        for (from, to) in remap {
            let Some(to) = to.as_str() else {
                out.push(format!(
                    "{tag}.remap.{from}: the target must be a button name"
                ));
                continue;
            };
            match (quirk_code(from), quirk_code(to)) {
                (Ok(f), Ok(t)) => {
                    if !targets.insert(t) {
                        out.push(format!("{tag}.remap: {to} is the target of two codes (the map must be one-to-one)"));
                    }
                    codes.insert(f, (t, from.clone(), to.to_owned()));
                }
                (f, t) => {
                    for e in [f.err(), t.err()].into_iter().flatten() {
                        out.push(format!("{tag}.remap: {e}"));
                    }
                }
            }
        }
        for (t, from, to) in codes.values() {
            if GAMEPAD_BLOCK.contains(t) && !codes.contains_key(t) {
                out.push(format!("{tag}.remap: {from} -> {to} leaves {to} itself unmapped, so two buttons would report {to} (remap it too: a swap)"));
            }
        }
    }
    out
}

/// The controller system layer: real evdev button names or stick pseudo-keys, never the guide button itself (it is
/// the layer's modifier), and actions under the same namespace/implemented rules the keyboard bindings follow.
pub fn controller_findings(merged: &Value) -> Vec<String> {
    let mut out = controller_role_findings(merged);
    let Some(layer) =
        at(merged, "keybindings.global.controller.system_layer").and_then(Value::as_table)
    else {
        return out;
    };
    let guide = at(merged, "keybindings.global.controller.guide_button")
        .and_then(Value::as_str)
        .unwrap_or("BTN_MODE");
    let namespaces: BTreeSet<String> = str_list(at(merged, "keybindings.global.action_namespaces"))
        .into_iter()
        .collect();
    let planned: BTreeSet<String> = str_list(at(merged, "keybindings.global.planned_actions"))
        .into_iter()
        .collect();
    let implemented: BTreeSet<String> = at(merged, "keybindings.global.action_argv")
        .and_then(Value::as_table)
        .map(|t| t.keys().cloned().collect())
        .unwrap_or_default();
    let native: BTreeSet<String> = at(merged, "keybindings.global.native_actions")
        .and_then(Value::as_table)
        .map(|t| t.keys().cloned().collect())
        .unwrap_or_default();
    for (button, action) in layer {
        let tag = format!("controller.system_layer.{button}");
        // The system layer is the one table that also takes the stick pseudo-keys (LS_*/RS_*: one action per flick).
        if let Err(e) = mios_resolver::keybindings::system_layer_code(button) {
            out.push(format!("{tag}: {e}"));
        }
        if button == guide {
            out.push(format!("{tag}: the guide button {guide} is the system layer's modifier and cannot carry an action"));
        }
        let Some(action) = action.as_str() else {
            out.push(format!("{tag}: action must be a string"));
            continue;
        };
        match action.split_once(':') {
            Some((ns, verb)) if !verb.is_empty() && namespaces.contains(ns) => {
                if (ns == "quickshell" || ns == "mios") && !implemented.contains(action) && !planned.contains(action) && !native.contains(action) {
                    out.push(format!("{tag}: action {action:?} is neither in [keybindings.global.action_argv] nor planned_actions"));
                }
            }
            _ => out.push(format!("{tag}: action {action:?} must be <namespace>:<verb> with a namespace in action_namespaces")),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn merged(layer: &str) -> Value {
        format!(
            "[keybindings.global]\naction_namespaces=[\"hypr\",\"exec\",\"mios\"]\n[keybindings.global.action_argv]\n\"mios:ok\"=[\"/bin/true\"]\n[keybindings.global.controller]\nguide_button=\"BTN_MODE\"\n[keybindings.global.controller.system_layer]\n{layer}"
        )
        .parse()
        .unwrap()
    }

    #[test]
    fn valid_system_layer_has_no_findings() {
        assert!(controller_findings(&merged(
            "BTN_SOUTH=\"hypr:togglefloating\"\nBTN_WEST=\"mios:ok\"\n"
        ))
        .is_empty());
    }

    #[test]
    fn system_layer_rejects_bad_buttons_guide_namespaces_and_unimplemented_actions() {
        let f = controller_findings(&merged("BTN_BOGUS=\"hypr:x\"\nBTN_MODE=\"hypr:x\"\nBTN_SOUTH=\"nope:x\"\nBTN_WEST=\"mios:missing\"\nBTN_EAST=\"hypr:\"\n"));
        assert_eq!(f.len(), 5, "{f:#?}");
        assert!(f
            .iter()
            .any(|x| x.contains("BTN_BOGUS") && x.contains("unknown controller button")));
        assert!(f
            .iter()
            .any(|x| x.contains("BTN_MODE") && x.contains("modifier")));
        assert!(f
            .iter()
            .any(|x| x.contains("BTN_SOUTH") && x.contains("namespace")));
        assert!(f
            .iter()
            .any(|x| x.contains("BTN_WEST") && x.contains("planned_actions")));
        assert!(f.iter().any(|x| x.contains("BTN_EAST")));
    }

    #[test]
    fn stick_pseudo_keys_are_system_layer_keys_only() {
        // D1: LS_*/RS_* name one flick in the system layer; every other role needs a button a device can press.
        assert!(controller_findings(&merged(
            "LS_UP=\"mios:ok\"\nRS_LEFT=\"hypr:movewindow left\"\n"
        ))
        .is_empty());
        let roles: Value = "[keybindings.global.controller]\nguide_button=\"BTN_MODE\"\ncursor_mode_button=\"RS_UP\"\nmode_override_chord=[\"BTN_SELECT\",\"LS_DOWN\"]\n[keybindings.global.controller.room]\nRS_RIGHT=\"hypr:hypr3d:cancel\"\nBTN_EAST=\"hypr:hypr3d:cancel\"\n[desktop.hyprland.hypr3d.controller]\ntoggle_chord=[\"LS_UP\",\"BTN_THUMBR\"]\nfullscreen_button=\"RS_DOWN\"\ngrab_button=\"BTN_TR2\"\n[keybindings.controller]\nhypr3d_toggle_chord=[\"BTN_THUMBL\",\"LS_LEFT\"]\n".parse().unwrap();
        let f = controller_findings(&roles);
        for tag in [
            "controller.cursor_mode_button",
            "controller.mode_override_chord",
            "controller.room.RS_RIGHT",
            "hypr3d.controller.toggle_chord",
            "hypr3d.controller.fullscreen_button",
            "keybindings.controller.hypr3d_toggle_chord",
        ] {
            assert!(
                f.iter()
                    .any(|x| x.starts_with(&format!("{tag}:")) && x.contains("stick direction")),
                "{tag} not flagged: {f:#?}"
            );
        }
        assert_eq!(f.len(), 6, "real buttons are not flagged: {f:#?}");
    }

    #[test]
    fn quirk_codes_follow_the_inputd_loader() {
        let q = |remap: &str| -> Value {
            format!("[keybindings.global.controller.quirks.xpad]\ndrivers=[\"xpad\"]\nremap={{ {remap} }}\n").parse().unwrap()
        };
        // positive: the vendor xpad quirk (a face swap plus hex d-pad codes) is clean
        let ok = controller_findings(&q("BTN_NORTH=\"BTN_WEST\", BTN_WEST=\"BTN_NORTH\", \"0x2c0\"=\"BTN_DPAD_LEFT\", \"0x2c3\"=\"BTN_DPAD_DOWN\""));
        assert!(ok.is_empty(), "{ok:#?}");
        // negatives, one per refusal mios-inputd makes
        for (remap, want) in [
            ("LS_UP=\"BTN_WEST\", BTN_WEST=\"BTN_NORTH\", BTN_NORTH=\"BTN_EAST\", BTN_EAST=\"LS_UP\"", "stick direction"),
            ("BTN_NORTH=\"RS_DOWN\"", "stick direction"),
            ("\"0x400\"=\"BTN_DPAD_UP\"", "outside the evdev button range"),
            ("BTN_NORTH=\"BTN_WEST\", BTN_SOUTH=\"BTN_WEST\", BTN_WEST=\"BTN_NORTH\"", "one-to-one"),
            ("BTN_WEST=\"BTN_NORTH\"", "a swap"),
            ("BTN_BOGUS=\"BTN_NORTH\"", "unknown controller button"),
        ] {
            let f = controller_findings(&q(remap));
            assert!(f.iter().any(|x| x.starts_with("controller.quirks.xpad.remap") && x.contains(want)), "{remap} -> want {want:?}: {f:#?}");
        }
    }

    #[test]
    fn new_findings_exclude_the_baseline() {
        let o = Outcome {
            findings: vec!["old".into(), "new".into()],
            baseline: ["old".to_string()].into_iter().collect(),
            stale_columns: BTreeSet::new(),
            summary: String::new(),
            lua: None,
        };
        assert_eq!(o.new_findings(), vec![&"new".to_string()]);
    }
}
