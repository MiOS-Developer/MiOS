// AI-hint: Per-view render policy (tasks 3876-3885), pure: the context key every rendering decision is stored under, the
//          transport-independent policy identity, the destination framebuffer size, the one resolution of scene scale and
//          multisampling shared by `mios-gen hyprland-3d-toggle` and `miosd framerate`, effect scopes, the capability
//          record, the versioned request/reply and the staged apply. No I/O.
// AI-related: tools/native/mios-resolver/src/framerate.rs, src/mios-rs/miosd/src/framerate.rs,
// AI-related: tools/native/mios-gen/src/render.rs, usr/share/mios/mios.toml, usr/share/doc/mios/framerate.md
//! Every downgrade carries a reason. Nothing here claims an applied value: `RenderViews::commit` records one only after
//! the caller confirmed it, and a rejected update leaves the last confirmed value in place.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use toml::Value;

// ---------------------------------------------------------------- identity (3876, 3877)

/// How the pixels of a view reach its viewer. Never part of the policy identity.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Transport {
    /// a connector of this machine
    Local,
    /// a compositor nested in another one on the same host
    Localhost,
    /// a virtual output read by a network client
    Remote,
}

impl Transport {
    /// `remote`: the output is on the SSOT's list of virtual outputs ([desktop.framerate].exclude_prefixes).
    pub fn of_output(output: &str, remote: bool) -> Transport {
        if remote || output.starts_with("HEADLESS-") {
            Transport::Remote
        } else if output.starts_with("WAYLAND-") {
            Transport::Localhost
        } else {
            Transport::Local
        }
    }
}

/// What a saved policy belongs to. It survives a move to another output or transport.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct PolicyId {
    pub account: u32,
    /// the compositor instance: two seats of one account are two sessions
    pub session: String,
    pub view: String,
}

/// What one decision belongs to: the policy identity on one output, in one generation of its geometry.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct ViewKey {
    #[serde(flatten)]
    pub policy: PolicyId,
    pub output: String,
    pub generation: u64,
}

// ---------------------------------------------------------------- viewport (3878)

/// The destination framebuffer in physical pixels.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Viewport {
    pub width: u32,
    pub height: u32,
}

impl Viewport {
    /// From an output's mode and its wl_output transform. A quarter turn swaps the axes. The desktop scale only
    /// changes logical coordinates, so it is not an input. None while the output has no mode.
    pub fn of_mode(width: u32, height: u32, transform: i64) -> Option<Viewport> {
        if width == 0 || height == 0 || !(0..=7).contains(&transform) {
            return None;
        }
        Some(if transform % 2 == 1 {
            Viewport {
                width: height,
                height: width,
            }
        } else {
            Viewport { width, height }
        })
    }

    /// The scene buffer for a render scale.
    pub fn scene(self, scale: f64) -> Viewport {
        let axis = |v: u32| (f64::from(v) * scale).round().max(1.0) as u32;
        Viewport {
            width: axis(self.width),
            height: axis(self.height),
        }
    }
}

// ---------------------------------------------------------------- scene scale and multisampling (3879, 3880)

/// A resolved setting: what was asked for, what may be used, and why they differ.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Setting<T> {
    /// None: nothing was configured
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub requested: Option<T>,
    pub effective: T,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

pub const NATIVE_SCALE: f64 = 1.0;
/// Sample counts the scene buffer can be asked for (0 = off).
pub const SAMPLE_COUNTS: [u32; 5] = [0, 2, 4, 8, 16];

fn get<'a>(v: &'a Value, path: &[&str]) -> Option<&'a Value> {
    path.iter().try_fold(v, |cur, key| cur.get(*key))
}

fn number(v: &Value) -> Option<f64> {
    v.as_float()
        .or_else(|| v.as_integer().map(|i| i as f64))
        .filter(|f| f.is_finite())
}

const RENDER: [&str; 5] = ["desktop", "hyprland", "hypr3d", "config", "render"];

/// Sub-native scenes are the operator's opt-in (`render.allow_subnative_scene`).
pub fn allow_subnative(doc: &Value) -> bool {
    get(doc, &RENDER)
        .and_then(|r| r.get("allow_subnative_scene"))
        .and_then(Value::as_bool)
        == Some(true)
}

/// The running hardware profile: the session's, else the kernel's `mios.desktop.gpu=`, else the SSOT default.
pub fn hardware_profile(
    doc: &Value,
    session: Option<&str>,
    cmdline: &str,
) -> Result<String, String> {
    let h = get(doc, &["desktop", "hyprland"])
        .filter(|h| h.is_table())
        .ok_or("Missing or invalid desktop.hyprland table")?;
    let name = session
        .or_else(|| {
            cmdline
                .split_whitespace()
                .find_map(|arg| arg.strip_prefix("mios.desktop.gpu="))
        })
        .or_else(|| h.get("hardware_profile").and_then(Value::as_str))
        .unwrap_or("igpu");
    if name.is_empty()
        || !name
            .bytes()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == b'-')
    {
        return Err("Invalid desktop hardware profile".into());
    }
    let profiles = h.get("hardware_profiles");
    if (name != "igpu" && profiles.is_none()) || profiles.is_some_and(|p| p.get(name).is_none()) {
        return Err(format!("Unknown desktop hardware profile: {name}"));
    }
    Ok(name.into())
}

/// The scene scale of a session on `profile`. The operator's per-profile key wins over `render.scale`; with neither the
/// scale is 1 on every hardware tier. An invalid value is an error naming its key.
pub fn scene_scale(doc: &Value, profile: Option<&str>) -> Result<Setting<f64>, String> {
    let own = profile.and_then(|p| {
        get(
            doc,
            &[
                "desktop",
                "hyprland",
                "hardware_profiles",
                p,
                "hypr3d_render_scale",
            ],
        )
        .map(|v| {
            (
                v,
                format!("desktop.hyprland.hardware_profiles.{p}.hypr3d_render_scale"),
                1.0,
                "1..4",
            )
        })
    });
    let global = || {
        let (low, range) = if allow_subnative(doc) {
            (crate::scale::RENDER_SCALES[5], "0.333..4")
        } else {
            (1.0, "1..4")
        };
        get(doc, &RENDER).and_then(|r| r.get("scale")).map(|v| {
            (
                v,
                "desktop.hyprland.hypr3d.config.render.scale".to_owned(),
                low,
                range,
            )
        })
    };
    let Some((value, key, low, range)) = own.or_else(global) else {
        return Ok(Setting {
            requested: None,
            effective: NATIVE_SCALE,
            reason: None,
        });
    };
    match number(value).filter(|s| (low..=4.0).contains(s)) {
        Some(s) => Ok(Setting {
            requested: Some(s),
            effective: s,
            reason: None,
        }),
        None => Err(format!("{key} must be a number in {range}")),
    }
}

/// The multisample count for a request. `supported` is the GPU's list when a probe answered. Unset is off; a count that
/// cannot be used is off with a reason, never another count.
pub fn multisampling(requested: Option<&Value>, supported: Option<&[u32]>) -> Setting<i64> {
    let Some(value) = requested else {
        return Setting {
            requested: None,
            effective: 0,
            reason: None,
        };
    };
    let Some(count) = value.as_integer() else {
        return Setting {
            requested: None,
            effective: 0,
            reason: Some("render.msaa is not an integer".into()),
        };
    };
    let known = u32::try_from(count)
        .ok()
        .filter(|c| SAMPLE_COUNTS.contains(c));
    let reason = match (known, supported) {
        (None, _) => Some(format!(
            "{count} is not a multisample count (0, 2, 4, 8, 16)"
        )),
        (Some(c), Some(list)) if c != 0 && !list.contains(&c) => {
            Some(format!("the GPU does not support {c} samples"))
        }
        _ => None,
    };
    Setting {
        requested: Some(count),
        effective: if reason.is_some() { 0 } else { count },
        reason,
    }
}

/// `[desktop.hyprland.hypr3d.config.render].msaa` of a merged SSOT.
pub fn session_multisampling(doc: &Value, supported: Option<&[u32]>) -> Setting<i64> {
    multisampling(get(doc, &RENDER).and_then(|r| r.get("msaa")), supported)
}

// ---------------------------------------------------------------- effect scope (3881)

/// What a screen effect covers. There is no default: an absent choice is `Off`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "scope", rename_all = "kebab-case")]
pub enum EffectScope {
    #[default]
    Off,
    /// one surface, with the process that owned it when it was chosen (an address is reused)
    Window {
        address: String,
        pid: i64,
    },
    Canvas,
}

impl EffectScope {
    /// The scope that holds against the live windows (address, pid). A closed or reused target turns the effect off. It
    /// never becomes the canvas.
    pub fn resolve(&self, live: &[(String, i64)]) -> Setting<EffectScope> {
        let gone = match self {
            EffectScope::Window { address, pid } => match live.iter().find(|(a, _)| a == address) {
                None => Some("the selected window is closed"),
                Some((_, owner)) if owner != pid => {
                    Some("the window address now belongs to another process")
                }
                Some(_) => None,
            },
            _ => None,
        };
        Setting {
            requested: Some(self.clone()),
            effective: if gone.is_some() {
                EffectScope::Off
            } else {
                self.clone()
            },
            reason: gone.map(str::to_owned),
        }
    }
}

// ---------------------------------------------------------------- capabilities (3882)

/// What the probes of one view answered. A field stays None until something measured it.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Capabilities {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub format: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub gpu_timer: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub samples: Option<Vec<u32>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub memory_limit_bytes: Option<u64>,
    /// reconstruction shaders that compiled on this device
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub shaders: Option<Vec<Reconstruction>>,
}

impl Capabilities {
    /// Ok when every probe reconstruction depends on answered and `mode` is among them, else why the view stays native.
    pub fn admits(&self, mode: Reconstruction) -> Result<(), String> {
        if mode == Reconstruction::Native {
            return Ok(());
        }
        let missing: Vec<&str> = [
            ("format", self.format.is_none()),
            ("gpu_timer", self.gpu_timer.is_none()),
            ("memory_limit_bytes", self.memory_limit_bytes.is_none()),
            ("shaders", self.shaders.is_none()),
        ]
        .into_iter()
        .filter_map(|(name, absent)| absent.then_some(name))
        .collect();
        if !missing.is_empty() {
            return Err(format!("not probed: {}", missing.join(", ")));
        }
        if self.gpu_timer == Some(false) {
            return Err("no GPU timer: savings cannot be measured".into());
        }
        if !self.shaders.as_ref().is_some_and(|s| s.contains(&mode)) {
            return Err(format!("the {} shader is not available", mode.as_str()));
        }
        Ok(())
    }
}

// ---------------------------------------------------------------- versioned requests (3883)

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Reconstruction {
    #[default]
    Native,
    Spatial,
    Learned,
}

impl Reconstruction {
    pub fn as_str(self) -> &'static str {
        match self {
            Reconstruction::Native => "native",
            Reconstruction::Spatial => "spatial",
            Reconstruction::Learned => "learned",
        }
    }
}

/// 1: scale and msaa. 2: adds scope and reconstruction.
pub const PROTOCOL: u32 = 2;
const V1_FIELDS: [&str; 3] = ["version", "scale", "msaa"];
const V2_FIELDS: [&str; 5] = ["version", "scale", "msaa", "scope", "reconstruction"];

/// One complete policy for one view.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Settings {
    pub scale: f64,
    pub msaa: i64,
    /// None: the service that reports this view does not own its effects
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scope: Option<EffectScope>,
    pub reconstruction: Reconstruction,
}

impl Default for Settings {
    fn default() -> Self {
        Settings {
            scale: NATIVE_SCALE,
            msaa: 0,
            scope: None,
            reconstruction: Reconstruction::Native,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Reply {
    /// the protocol both sides speak
    pub version: u32,
    pub settings: Settings,
    /// field -> why it is not what was asked for
    pub reasons: BTreeMap<String, String>,
}

/// Answer a client's request (JSON object; no `version` means the first protocol). Fields the spoken version does not
/// have keep `current` and are named in `reasons`. An unusable scale or scope rejects the whole request.
pub fn negotiate(
    request: &serde_json::Value,
    current: &Settings,
    caps: &Capabilities,
) -> Result<Reply, String> {
    let fields = request
        .as_object()
        .ok_or("a render request must be a JSON object")?;
    let asked = match fields.get("version") {
        None => 1,
        Some(v) => v
            .as_u64()
            .filter(|v| *v >= 1)
            .ok_or("version must be a positive integer")?,
    };
    let version = asked.min(u64::from(PROTOCOL)) as u32;
    let spoken: &[&str] = if version == 1 { &V1_FIELDS } else { &V2_FIELDS };
    let mut settings = current.clone();
    let mut reasons = BTreeMap::new();
    for name in fields.keys().filter(|k| !spoken.contains(&k.as_str())) {
        reasons.insert(name.clone(), format!("not part of protocol {version}"));
    }
    if let Some(v) = fields.get("scale") {
        settings.scale = v
            .as_f64()
            .filter(|s| (0.5..=4.0).contains(s))
            .ok_or("scale must be a number in 0.5..4")?;
    }
    if let Some(v) = fields.get("msaa") {
        let count = v.as_i64().map(Value::Integer);
        let got = multisampling(
            Some(count.as_ref().unwrap_or(&Value::Boolean(false))),
            caps.samples.as_deref(),
        );
        settings.msaa = got.effective;
        if let Some(why) = got.reason {
            reasons.insert("msaa".into(), why);
        }
    }
    if version >= 2 {
        if let Some(v) = fields.get("scope") {
            let scope = serde_json::from_value(v.clone()).map_err(|e| format!("scope: {e}"))?;
            settings.scope = Some(scope);
        }
        if let Some(v) = fields.get("reconstruction") {
            let (mode, why) = match serde_json::from_value::<Reconstruction>(v.clone()) {
                Err(_) => (
                    Reconstruction::Native,
                    Some(format!("unknown reconstruction mode {v}")),
                ),
                Ok(mode) => match caps.admits(mode) {
                    Ok(()) => (mode, None),
                    Err(why) => (Reconstruction::Native, Some(why)),
                },
            };
            settings.reconstruction = mode;
            if let Some(why) = why {
                reasons.insert("reconstruction".into(), why);
            }
        }
    }
    Ok(Reply {
        version,
        settings,
        reasons,
    })
}

// ---------------------------------------------------------------- the views of a service (3876, 3884, 3885)

/// One view as `miosd framerate status` reports it.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ViewState {
    #[serde(flatten)]
    pub key: ViewKey,
    pub transport: Transport,
    pub viewport: Viewport,
    pub requested: Settings,
    /// None until an update was confirmed for this generation
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub applied: Option<Settings>,
    /// field -> downgrade reason
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub reasons: BTreeMap<String, String>,
    pub capabilities: Capabilities,
}

#[derive(Clone, Debug)]
struct Entry {
    generation: u64,
    state: ViewState,
    staged: Option<(Settings, BTreeMap<String, String>)>,
}

/// Every view one service decides for. Generations come from one counter, so a key is never valid again after its
/// output was resized or unplugged.
#[derive(Clone, Debug, Default)]
pub struct RenderViews {
    last: u64,
    views: BTreeMap<(PolicyId, String), Entry>,
}

impl RenderViews {
    /// The key of this view now. New geometry, format or transport starts a generation with nothing applied.
    pub fn observe(
        &mut self,
        policy: &PolicyId,
        output: &str,
        transport: Transport,
        viewport: Viewport,
        capabilities: Capabilities,
    ) -> ViewKey {
        let slot = (policy.clone(), output.to_owned());
        if let Some(e) = self.views.get(&slot) {
            let s = &e.state;
            if s.transport == transport && s.viewport == viewport && s.capabilities == capabilities
            {
                return s.key.clone();
            }
        }
        self.last += 1;
        let key = ViewKey {
            policy: policy.clone(),
            output: output.to_owned(),
            generation: self.last,
        };
        self.views.insert(
            slot,
            Entry {
                generation: self.last,
                state: ViewState {
                    key: key.clone(),
                    transport,
                    viewport,
                    requested: Settings::default(),
                    applied: None,
                    reasons: BTreeMap::new(),
                    capabilities,
                },
                staged: None,
            },
        );
        key
    }

    /// Forget every view that is not in `live`.
    pub fn retain(&mut self, live: &[ViewKey]) {
        self.views
            .retain(|_, e| live.iter().any(|k| *k == e.state.key));
    }

    fn entry(&mut self, key: &ViewKey) -> Result<&mut Entry, String> {
        self.views
            .get_mut(&(key.policy.clone(), key.output.clone()))
            .filter(|e| e.generation == key.generation)
            .ok_or_else(|| format!("view {} generation {} is gone", key.output, key.generation))
    }

    /// Hold a complete update for the next frame boundary. The applied settings do not change.
    pub fn stage(
        &mut self,
        key: &ViewKey,
        settings: Settings,
        reasons: BTreeMap<String, String>,
    ) -> Result<(), String> {
        let e = self.entry(key)?;
        e.state.requested = settings.clone();
        e.staged = Some((settings, reasons));
        Ok(())
    }

    /// The renderer took the staged update and reports `confirmed`. A difference is never silent.
    pub fn commit(&mut self, key: &ViewKey, confirmed: Settings) -> Result<(), String> {
        let e = self.entry(key)?;
        let (settings, mut reasons) = e.staged.take().ok_or("nothing is staged for this view")?;
        if confirmed != settings {
            reasons
                .entry("applied".into())
                .or_insert_with(|| "the renderer uses other settings than requested".into());
        }
        e.state.applied = Some(confirmed);
        e.state.reasons = reasons;
        Ok(())
    }

    /// The renderer refused the staged update: the last applied settings stay, with the reason.
    pub fn reject(&mut self, key: &ViewKey, why: &str) -> Result<(), String> {
        let e = self.entry(key)?;
        let (_, mut reasons) = e.staged.take().ok_or("nothing is staged for this view")?;
        reasons.insert("update".into(), why.to_owned());
        e.state.reasons = reasons;
        Ok(())
    }

    pub fn get(&self, key: &ViewKey) -> Option<&ViewState> {
        self.views
            .get(&(key.policy.clone(), key.output.clone()))
            .filter(|e| e.generation == key.generation)
            .map(|e| &e.state)
    }

    pub fn states(&self) -> Vec<ViewState> {
        self.views.values().map(|e| e.state.clone()).collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn id(session: &str) -> PolicyId {
        PolicyId {
            account: 1000,
            session: session.into(),
            view: "desktop".into(),
        }
    }

    const QHD: Viewport = Viewport {
        width: 2560,
        height: 1440,
    };

    fn see(v: &mut RenderViews, session: &str, output: &str, port: Viewport) -> ViewKey {
        v.observe(
            &id(session),
            output,
            Transport::of_output(output, false),
            port,
            Capabilities::default(),
        )
    }

    fn scaled(scale: f64) -> Settings {
        Settings {
            scale,
            ..Settings::default()
        }
    }

    fn doc(text: &str) -> Value {
        toml::from_str(text).unwrap()
    }

    #[test]
    fn two_seats_on_one_gpu_never_overwrite_each_other() {
        let mut v = RenderViews::default();
        let a = see(&mut v, "seat0", "DP-1", QHD);
        let b = see(&mut v, "seat1", "DP-1", QHD);
        assert_ne!(a, b);
        v.stage(&a, scaled(2.0), BTreeMap::new()).unwrap();
        v.commit(&a, scaled(2.0)).unwrap();
        assert_eq!(v.get(&a).unwrap().applied, Some(scaled(2.0)));
        assert_eq!(v.get(&b).unwrap().applied, None);
        let mut other = a.clone();
        other.policy.account = 1001;
        assert!(v.get(&other).is_none(), "another account reads nothing");
        assert!(v.stage(&other, scaled(1.0), BTreeMap::new()).is_err());
    }

    #[test]
    fn a_transport_switch_keeps_the_policy_identity_and_starts_a_generation() {
        let mut v = RenderViews::default();
        let keys = ["DP-1", "WAYLAND-1", "HEADLESS-MIOS-RDP"].map(|o| see(&mut v, "s", o, QHD));
        assert!(keys.iter().all(|k| k.policy == keys[0].policy));
        assert_eq!(
            keys.each_ref().map(|k| v.get(k).unwrap().transport),
            [Transport::Local, Transport::Localhost, Transport::Remote]
        );
        assert_eq!(Transport::of_output("VNC-1", true), Transport::Remote);
        // the same output again is the same key; a resize or a return after unplugging is not
        assert_eq!(see(&mut v, "s", "DP-1", QHD), keys[0]);
        v.retain(&keys[1..]);
        let back = see(&mut v, "s", "DP-1", QHD);
        assert!(back.generation > keys[2].generation);
        assert!(
            v.commit(&keys[0], scaled(1.0)).is_err(),
            "a stale key writes nothing"
        );
    }

    #[test]
    fn the_viewport_is_the_mode_after_rotation_and_ignores_desktop_scale() {
        assert_eq!(Viewport::of_mode(2560, 1440, 0), Some(QHD));
        assert_eq!(QHD.scene(NATIVE_SCALE), QHD);
        for turned in [1, 3, 5, 7] {
            let v = Viewport::of_mode(2560, 1440, turned).unwrap();
            assert_eq!((v.width, v.height), (1440, 2560));
        }
        assert_eq!(Viewport::of_mode(2560, 1440, 6), Some(QHD));
        assert_eq!(Viewport::of_mode(0, 1440, 0), None);
        assert_eq!(Viewport::of_mode(2560, 1440, 8), None);
        let half = QHD.scene(0.5);
        assert_eq!((half.width, half.height), (1280, 720));
    }

    const TIERS: &str =
        "[desktop.hyprland.hardware_profiles.igpu]\n[desktop.hyprland.hardware_profiles.dgpu]\n";

    #[test]
    fn an_unset_scale_is_native_on_every_tier_and_overrides_survive() {
        let bare = doc(TIERS);
        for p in [None, Some("igpu"), Some("dgpu")] {
            let s = scene_scale(&bare, p).unwrap();
            assert_eq!((s.requested, s.effective), (None, 1.0));
        }
        let own = doc("[desktop.hyprland.hypr3d.config.render]\nscale = 1.25\n[desktop.hyprland.hardware_profiles.igpu]\n[desktop.hyprland.hardware_profiles.dgpu]\nhypr3d_render_scale = 2\n");
        assert_eq!(scene_scale(&own, Some("dgpu")).unwrap().effective, 2.0);
        assert_eq!(scene_scale(&own, Some("igpu")).unwrap().effective, 1.25);
        let low = |allow: bool| {
            doc(&format!("[desktop.hyprland.hypr3d.config.render]\nscale = 0.75\nallow_subnative_scene = {allow}\n"))
        };
        assert_eq!(scene_scale(&low(true), None).unwrap().effective, 0.75);
        assert!(scene_scale(&low(false), None)
            .unwrap_err()
            .contains("render.scale"));
    }

    #[test]
    fn the_hardware_profile_follows_session_then_kernel_then_ssot() {
        let d = doc(&format!(
            "[desktop.hyprland]\nhardware_profile = \"dgpu\"\n{TIERS}"
        ));
        let p = |s, c| hardware_profile(&d, s, c);
        assert_eq!(p(Some("igpu"), "mios.desktop.gpu=dgpu").unwrap(), "igpu");
        assert_eq!(p(None, "quiet mios.desktop.gpu=igpu").unwrap(), "igpu");
        assert_eq!(p(None, "").unwrap(), "dgpu");
        assert!(p(Some("npu"), "").is_err());
        assert!(p(Some("../x"), "").is_err());
    }

    #[test]
    fn multisampling_is_off_unless_asked_and_never_substituted() {
        let ask = |v: i64, s: Option<&[u32]>| multisampling(Some(&Value::Integer(v)), s);
        assert_eq!(multisampling(None, None).effective, 0);
        assert_eq!(ask(0, Some(&[2, 4])).reason, None);
        assert_eq!(ask(4, None).effective, 4);
        for (count, supported) in [(3, None), (-4, None), (64, None), (8, Some(&[2u32, 4][..]))] {
            let got = ask(count, supported);
            assert_eq!(got.effective, 0, "{count}");
            assert!(got.reason.is_some(), "{count}");
        }
        assert!(multisampling(Some(&Value::Boolean(true)), None)
            .reason
            .is_some());
    }

    #[test]
    fn a_closed_or_reused_window_turns_the_effect_off() {
        let w = EffectScope::Window {
            address: "0xa".into(),
            pid: 7,
        };
        assert_eq!(w.resolve(&[("0xa".into(), 7)]).effective, w);
        for live in [
            vec![],
            vec![("0xb".to_owned(), 7)],
            vec![("0xa".to_owned(), 8)],
        ] {
            let got = w.resolve(&live);
            assert_eq!(got.effective, EffectScope::Off);
            assert!(got.reason.is_some());
        }
        assert_eq!(
            EffectScope::Canvas.resolve(&[]).effective,
            EffectScope::Canvas
        );
        assert_eq!(EffectScope::default(), EffectScope::Off);
    }

    fn probed() -> Capabilities {
        Capabilities {
            format: Some("XRGB8888".into()),
            gpu_timer: Some(true),
            samples: Some(vec![2, 4]),
            memory_limit_bytes: Some(256 << 20),
            shaders: Some(vec![Reconstruction::Spatial]),
        }
    }

    #[test]
    fn missing_probes_admit_native_output_only() {
        let none = Capabilities::default();
        assert!(none.admits(Reconstruction::Native).is_ok());
        assert!(none.admits(Reconstruction::Spatial).is_err());
        assert!(probed().admits(Reconstruction::Spatial).is_ok());
        assert!(probed().admits(Reconstruction::Learned).is_err());
        for drop in 0..4 {
            let mut c = probed();
            match drop {
                0 => c.format = None,
                1 => c.gpu_timer = None,
                2 => c.memory_limit_bytes = None,
                _ => c.shaders = None,
            }
            assert!(c.admits(Reconstruction::Spatial).is_err(), "{drop}");
        }
    }

    #[test]
    fn older_and_newer_clients_get_the_fields_they_share() {
        let now = Settings::default();
        let old = negotiate(
            &json!({"scale": 1.5, "reconstruction": "spatial"}),
            &now,
            &probed(),
        )
        .unwrap();
        assert_eq!((old.version, old.settings.scale), (1, 1.5));
        assert_eq!(old.settings.reconstruction, Reconstruction::Native);
        assert!(old.reasons.contains_key("reconstruction"));
        let new = negotiate(
            &json!({"version": 9, "reconstruction": "spatial", "lens": 1}),
            &now,
            &probed(),
        )
        .unwrap();
        assert_eq!(new.version, PROTOCOL);
        assert_eq!(new.settings.reconstruction, Reconstruction::Spatial);
        assert!(new.reasons.contains_key("lens"));
        let odd = negotiate(
            &json!({"version": 2, "reconstruction": "dream"}),
            &now,
            &probed(),
        )
        .unwrap();
        assert_eq!(odd.settings.reconstruction, Reconstruction::Native);
        assert!(odd.reasons["reconstruction"].contains("dream"));
        for bad in [
            json!([]),
            json!({"version": 0}),
            json!({"scale": 9}),
            json!({"version": 2, "scope": {"scope": "all"}}),
        ] {
            assert!(negotiate(&bad, &now, &probed()).is_err(), "{bad}");
        }
    }

    #[test]
    fn a_rejected_update_keeps_the_last_applied_settings() {
        let mut v = RenderViews::default();
        let k = see(&mut v, "s", "DP-1", QHD);
        v.stage(&k, scaled(1.5), BTreeMap::new()).unwrap();
        assert_eq!(v.get(&k).unwrap().applied, None, "staged is not applied");
        v.commit(&k, scaled(1.5)).unwrap();
        assert!(v.get(&k).unwrap().reasons.is_empty());
        v.stage(&k, scaled(0.5), BTreeMap::new()).unwrap();
        v.reject(&k, "allocation failed").unwrap();
        let s = v.get(&k).unwrap();
        assert_eq!(s.applied, Some(scaled(1.5)));
        assert_eq!(s.requested, scaled(0.5));
        assert_eq!(s.reasons["update"], "allocation failed");
        assert!(
            v.commit(&k, scaled(0.5)).is_err(),
            "a rejected update cannot be committed later"
        );
        // the late confirmation of an update for the old size changes nothing
        v.stage(&k, scaled(2.0), BTreeMap::new()).unwrap();
        let resized = see(&mut v, "s", "DP-1", QHD.scene(0.5));
        assert!(v.commit(&k, scaled(2.0)).is_err());
        assert_eq!(v.get(&resized).unwrap().applied, None);
        // a renderer that clamps is reported as such
        v.stage(&resized, scaled(4.0), BTreeMap::new()).unwrap();
        v.commit(&resized, scaled(2.0)).unwrap();
        let s = v.get(&resized).unwrap();
        assert_eq!(
            (s.requested.scale, s.applied.as_ref().unwrap().scale),
            (4.0, 2.0)
        );
        assert!(s.reasons.contains_key("applied"));
    }

    #[test]
    fn a_view_state_round_trips() {
        let mut v = RenderViews::default();
        see(&mut v, "s", "DP-1", QHD);
        see(&mut v, "s", "WAYLAND-1", QHD.scene(0.5));
        let all = v.states();
        let text = serde_json::to_string(&all).unwrap();
        assert_eq!(serde_json::from_str::<Vec<ViewState>>(&text).unwrap(), all);
        assert!(!text.contains("applied"), "nothing was confirmed: {text}");
    }
}
