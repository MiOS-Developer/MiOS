// AI-hint: Pure model for mios-displays -- parses `hyprctl -j monitors all`, validates a requested monitor change against the live output (mode list, logical-size scale rule, transform, position, last-enabled-output guard), and renders the Hyprland Lua rule and the SSOT drop-in TOML.
// AI-related: tools/native/mios-displays/src/main.rs, tools/native/mios-gen/src/render.rs (render_hyprland::monitor_rules), usr/share/mios/mios.toml [desktop.hyprland.monitors]
// AI-functions: Monitor::from_json, parse_mode, Monitor::modes, Monitor::current_mode, Change::validate, lua_rule, fragment_toml

use mios_resolver::edid_timing::{
    detailed_timings, fastest_at, range_limits, slower_clock_modeline, Timing,
};
use serde_json::Value;

pub const HDR_SDR_BRIGHTNESS_MIN: f64 = 0.5;
pub const HDR_SDR_BRIGHTNESS_MAX: f64 = 2.0;

/// Current compositor HDR mapping; these are read back, not EDID overrides.
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct HdrMapping {
    pub bitdepth: u8,
    pub cm: String,
    pub sdr_brightness: f64,
    pub sdr_saturation: f64,
    pub sdr_min_luminance: f64,
    pub sdr_max_luminance: f64,
}

impl HdrMapping {
    fn settings_from_monitor(v: &Value) -> Option<Self> {
        let n = |k| v.get(k)?.as_f64().filter(|f| f.is_finite());
        Some(Self {
            bitdepth: 10,
            cm: "hdr".into(),
            sdr_brightness: n("sdrBrightness")?,
            sdr_saturation: n("sdrSaturation")?,
            sdr_min_luminance: n("sdrMinLuminance")?,
            sdr_max_luminance: n("sdrMaxLuminance")?,
        })
    }
}

/// The depth an output's buffer carries. Hyprland reports the buffer, not the link: 16 bits per channel is how both a
/// 12-bit and a 16-bit rule scan out, so it reads as 12, the least either asks for.
fn format_bitdepth(format: &str) -> u8 {
    match format {
        "XRGB16161616" | "ARGB16161616" | "XBGR16161616" | "ABGR16161616" => 12,
        "XRGB2101010" | "ARGB2101010" | "XBGR2101010" | "ABGR2101010" => 10,
        "XRGB8888" | "ARGB8888" | "XBGR8888" | "ABGR8888" => 8,
        _ => 0,
    }
}

fn hdr_hardware_capable(v: &Value) -> bool {
    let Some(details) = v.get("hardwareDetails") else {
        return false;
    };
    let hdr = details.get("hdr").and_then(Value::as_bool).unwrap_or(false);
    let bt2020 = details
        .get("bt2020")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let chroma_bt2020 = details.get("chroma").is_some_and(|value| match value {
        Value::String(s) => s.to_ascii_lowercase().contains("bt2020"),
        Value::Array(a) => a.iter().any(|v| {
            v.as_str()
                .is_some_and(|s| s.to_ascii_lowercase().contains("bt2020"))
        }),
        _ => false,
    });
    hdr && (bt2020 || chroma_bt2020)
}

/// The depths a monitor rule can ask for, and the ones PQ needs.
pub const DEPTHS: [u8; 4] = [8, 10, 12, 16];
pub fn hdr_depth(bitdepth: u8) -> bool {
    bitdepth >= 10 && DEPTHS.contains(&bitdepth)
}
/// Whether an output showing `live` is what a rule asking for `wanted` looks like.
pub fn same_depth(live: u8, wanted: u8) -> bool {
    live.min(12) == wanted.min(12)
}

pub fn active_color_mode(cm: &str, bitdepth: u8) -> &'static str {
    if matches!(cm, "hdr" | "hdredid") && hdr_depth(bitdepth) {
        "HDR"
    } else if cm == "srgb" && DEPTHS.contains(&bitdepth) {
        "SDR"
    } else {
        "unknown"
    }
}

/// One output as Hyprland reports it.
#[derive(Debug, Clone, PartialEq)]
pub struct Monitor {
    pub name: String,
    pub description: String,
    pub width: u32,
    pub height: u32,
    pub refresh: f64,
    pub x: i64,
    pub y: i64,
    pub scale: f64,
    pub transform: i64,
    pub disabled: bool,
    pub focused: bool,
    /// Modes between the listed ones, with the timing that makes each (see `between_modes`).
    pub between: Vec<(Mode, Timing)>,
    pub available: Vec<String>,
    /// EDID physical size; 0 for virtual/headless outputs and projectors without one.
    pub physical_w_mm: u32,
    pub physical_h_mm: u32,
    pub hdr_capable: bool,
    pub color_management: String,
    pub bitdepth: u8,
    pub hdr: Option<HdrMapping>,
    pub hdr_settings: Option<HdrMapping>,
}

/// A parsed `WxH@Hz` mode.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Mode {
    pub width: u32,
    pub height: u32,
    pub refresh: f64,
}

impl Mode {
    pub fn render(&self) -> String {
        format!("{}x{}@{:.2}", self.width, self.height, self.refresh)
    }
}

/// Mode names Hyprland resolves itself.
pub const NAMED_MODES: [&str; 4] = ["preferred", "highres", "highrr", "maxwidth"];

/// Parse `1920x1080@144`, `1920x1080@144.00Hz` (hyprctl form) or `1920x1080`.
pub fn parse_mode(s: &str) -> Option<(u32, u32, Option<f64>)> {
    if s.starts_with("modeline ") {
        let t = Timing::parse_modeline(s)?;
        return (t.hdisplay > 0 && t.vdisplay > 0 && t.refresh_hz() > 0.0)
            .then(|| (t.hdisplay, t.vdisplay, Some(t.refresh_hz())));
    }
    let s = s.trim().trim_end_matches("Hz");
    let (size, hz) = match s.split_once('@') {
        Some((size, hz)) => (
            size,
            Some(
                hz.parse::<f64>()
                    .ok()
                    .filter(|r| r.is_finite() && *r > 0.0)?,
            ),
        ),
        None => (s, None),
    };
    let (w, h) = size.split_once('x')?;
    let (w, h) = (w.parse::<u32>().ok()?, h.parse::<u32>().ok()?);
    (w > 0 && h > 0).then_some((w, h, hz))
}

/// Refresh rates the display does not list but its timing range allows: for each listed size, each of `rates` as the
/// fastest listed timing run at a slower clock. A rate within 1 Hz of a listed one is left to that mode.
pub fn between_modes(listed: &[Mode], edid: &[u8], rates: &[f64]) -> Vec<(Mode, Timing)> {
    let same = |m: &Mode, t: &Timing| {
        (m.width, m.height) == (t.hdisplay, t.vdisplay) && (m.refresh - t.refresh_hz()).abs() < 0.05
    };
    let timings: Vec<Timing> = detailed_timings(edid)
        .into_iter()
        .filter(|t| listed.iter().any(|m| same(m, t)))
        .collect();
    let limits = range_limits(edid);
    let mut sizes: Vec<(u32, u32)> = timings.iter().map(|t| (t.hdisplay, t.vdisplay)).collect();
    sizes.sort_unstable();
    sizes.dedup();
    let mut out = Vec::new();
    for (width, height) in sizes {
        let Some(base) = fastest_at(&timings, width, height) else {
            continue;
        };
        for hz in rates {
            if listed
                .iter()
                .any(|m| (m.width, m.height) == (width, height) && (m.refresh - hz).abs() < 1.0)
            {
                continue;
            }
            if let Ok(t) = slower_clock_modeline(&base, *hz, 0.05, limits.as_ref()) {
                out.push((
                    Mode {
                        width,
                        height,
                        refresh: t.refresh_hz(),
                    },
                    t,
                ));
            }
        }
    }
    out
}

impl Monitor {
    /// The rule text for a mode: the display's own by name, one between them by its full timing. A `WxH@Hz` the display
    /// does not list would make the compositor invent a timing.
    pub fn mode_text(&self, mode: &Mode) -> String {
        self.between
            .iter()
            .find(|(m, _)| m.render() == mode.render())
            .map_or_else(|| mode.render(), |(_, t)| t.modeline())
    }

    pub fn from_json(v: &Value) -> Result<Monitor, String> {
        let s = |k: &str| {
            v.get(k)
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string()
        };
        let n = |k: &str| v.get(k).and_then(Value::as_f64);
        let name = s("name");
        if name.is_empty() {
            return Err("hyprctl monitor without a name".into());
        }
        let color_management = s("colorManagementPreset");
        let bitdepth = format_bitdepth(&s("currentFormat"));
        let hdr_capable = hdr_hardware_capable(v);
        let active_hdr = active_color_mode(&color_management, bitdepth) == "HDR";
        // Volatile values are current-mode readback only. They never synthesize
        // an inactive HDR preset while the compositor is in SDR.
        let hdr = active_hdr
            .then(|| HdrMapping::settings_from_monitor(v))
            .flatten()
            .map(|settings| HdrMapping {
                cm: color_management.clone(),
                bitdepth,
                ..settings
            });
        let hdr_settings = None;
        Ok(Monitor {
            description: s("description"),
            width: n("width").unwrap_or(0.0) as u32,
            height: n("height").unwrap_or(0.0) as u32,
            refresh: n("refreshRate").unwrap_or(0.0),
            x: n("x").unwrap_or(0.0) as i64,
            y: n("y").unwrap_or(0.0) as i64,
            scale: n("scale").unwrap_or(1.0),
            transform: n("transform").unwrap_or(0.0) as i64,
            disabled: v.get("disabled").and_then(Value::as_bool).unwrap_or(false),
            focused: v.get("focused").and_then(Value::as_bool).unwrap_or(false),
            physical_w_mm: n("physicalWidth").unwrap_or(0.0).max(0.0) as u32,
            physical_h_mm: n("physicalHeight").unwrap_or(0.0).max(0.0) as u32,
            hdr_capable,
            color_management,
            bitdepth,
            hdr,
            hdr_settings,
            available: v
                .get("availableModes")
                .and_then(Value::as_array)
                .map(|a| {
                    a.iter()
                        .filter_map(Value::as_str)
                        .map(str::to_string)
                        .collect()
                })
                .unwrap_or_default(),
            between: Vec::new(),
            name,
        })
    }

    /// The listed modes and the ones between them, each size's fastest first.
    pub fn all_modes(&self) -> Vec<Mode> {
        let mut all = self.modes();
        for (mode, _) in &self.between {
            let at = all
                .iter()
                .rposition(|m| {
                    (m.width, m.height) == (mode.width, mode.height) && m.refresh > mode.refresh
                })
                .map_or(all.len(), |i| i + 1);
            all.insert(at, *mode);
        }
        all
    }

    /// Distinct modes, in Hyprland's order (preferred first).
    pub fn modes(&self) -> Vec<Mode> {
        let mut out: Vec<Mode> = Vec::new();
        for m in &self.available {
            if let Some((width, height, Some(refresh))) = parse_mode(m) {
                let mode = Mode {
                    width,
                    height,
                    refresh,
                };
                if !out.iter().any(|o| o.render() == mode.render()) {
                    out.push(mode);
                }
            }
        }
        out
    }

    pub fn current_mode(&self) -> Mode {
        Mode {
            width: self.width,
            height: self.height,
            refresh: self.refresh,
        }
    }

    pub fn position(&self) -> String {
        format!("{}x{}", self.x, self.y)
    }

    /// The JSON the UI reads for this output.
    pub fn to_json(&self) -> Value {
        serde_json::json!({
            "name": self.name,
            "description": self.description,
            "width": self.width,
            "height": self.height,
            "refresh": self.refresh,
            "mode": self.current_mode().render(),
            "x": self.x,
            "y": self.y,
            "position": self.position(),
            "scale": self.scale,
            "transform": self.transform,
            "disabled": self.disabled,
            "focused": self.focused,
            "modes": self.all_modes().iter().map(Mode::render).collect::<Vec<_>>(),
            "physical_mm": [self.physical_w_mm, self.physical_h_mm],
            "hdr": self.hdr,
            "hdr_settings": self.hdr_settings.as_ref().or(self.hdr.as_ref()),
            "hdr_capable": self.hdr_capable,
            "color_management": self.color_management,
            "bitdepth": self.bitdepth,
            "color_mode": active_color_mode(&self.color_management, self.bitdepth),
            "hdr_sdr_range": self.hdr_settings.as_ref().or(self.hdr.as_ref()).map(|_| serde_json::json!({ "min": HDR_SDR_BRIGHTNESS_MIN, "max": HDR_SDR_BRIGHTNESS_MAX })),
        })
    }
}

/// The first-logon recommendation for one output: its native (largest) resolution at the
/// highest refresh the output advertises at that size, and a scale derived from the EDID
/// physical size. Nothing here is hardware-specific: it is computed from what the output
/// reports, so it is the same on Intel, AMD, NVIDIA and virtual GPUs.
#[derive(Debug, Clone, PartialEq)]
pub struct Recommendation {
    pub output: String,
    pub mode: Mode,
    pub scale: f64,
    pub dpi: Option<f64>,
}

/// `scales` are the offered presets ([desktop.displays].scales); `reference_dpi` is the
/// pixel density that maps to scale 1 ([desktop.displays.setup].reference_dpi).
pub fn recommend(m: &Monitor, scales: &[f64], reference_dpi: f64) -> Option<Recommendation> {
    let modes = m.modes();
    let native = modes
        .iter()
        .max_by_key(|a| (a.width as u64 * a.height as u64, a.width))?;
    let mode = modes
        .iter()
        .filter(|a| a.width == native.width && a.height == native.height)
        .max_by(|a, b| a.refresh.total_cmp(&b.refresh))
        .copied()?;
    // EDID sizes of 0 (virtual GPUs, headless) or nonsense (projectors report e.g. 160x90 cm
    // or 1x1) give no usable density: stay at scale 1 there.
    let dpi = (m.physical_w_mm >= 100 && m.physical_w_mm <= 2000)
        .then_some(mode.width as f64 / (m.physical_w_mm as f64 / 25.4));
    let wanted = dpi.map(|d| d / reference_dpi).unwrap_or(1.0).max(1.0);
    let scale = scales
        .iter()
        .copied()
        .filter(|s| *s >= 1.0 && scale_ok(mode.width, mode.height, *s))
        .min_by(|a, b| (a - wanted).abs().total_cmp(&(b - wanted).abs()))
        .unwrap_or(1.0);
    Some(Recommendation {
        output: m.name.clone(),
        mode,
        scale,
        dpi,
    })
}

/// A requested change to one output; `None` keeps the live value.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Change {
    pub output: String,
    pub mode: Option<String>,
    pub position: Option<String>,
    pub scale: Option<f64>,
    /// The compositor takes every 1/120 scale ([desktop.hyprland.config.debug].disable_scale_checks).
    pub any_scale: bool,
    pub transform: Option<i64>,
    pub disabled: Option<bool>,
    pub sdr_brightness: Option<f64>,
    pub color_mode: Option<String>,
    pub bitdepth: Option<u8>,
}

/// A fully resolved monitor rule, ready to project.
#[derive(Debug, Clone, PartialEq)]
pub struct Rule {
    pub output: String,
    pub mode: String,
    pub position: String,
    pub scale: f64,
    pub transform: i64,
    pub disabled: bool,
    pub hdr_capable: bool,
    pub color_management: String,
    pub bitdepth: u8,
    pub hdr: Option<HdrMapping>,
}

impl Rule {
    pub fn of(m: &Monitor) -> Rule {
        Rule {
            output: m.name.clone(),
            mode: m.mode_text(&m.current_mode()),
            position: m.position(),
            scale: m.scale,
            transform: m.transform,
            disabled: m.disabled,
            hdr_capable: m.hdr_capable,
            color_management: if m.color_management.is_empty() {
                m.hdr.as_ref().map(|h| h.cm.clone()).unwrap_or_default()
            } else {
                m.color_management.clone()
            },
            bitdepth: if m.bitdepth == 0 {
                m.hdr.as_ref().map(|h| h.bitdepth).unwrap_or(0)
            } else {
                m.bitdepth
            },
            hdr: m.hdr_settings.clone().or_else(|| m.hdr.clone()),
        }
    }
}

fn scale_ok(width: u32, height: u32, scale: f64) -> bool {
    // Hyprland needs integer logical pixels; it silently picks another scale otherwise.
    let whole = |px: u32| {
        let l = px as f64 / scale;
        (l - l.round()).abs() < 0.01
    };
    whole(width) && whole(height)
}

fn position_ok(p: &str) -> bool {
    if p == "auto"
        || p.strip_prefix("auto-")
            .is_some_and(|d| ["left", "right", "up", "down"].contains(&d))
    {
        return true;
    }
    p.split_once('x')
        .is_some_and(|(x, y)| x.parse::<i64>().is_ok() && y.parse::<i64>().is_ok())
}

impl Change {
    /// Resolve against the live outputs; every refusal leaves the compositor untouched.
    pub fn validate(&self, monitors: &[Monitor]) -> Result<Rule, String> {
        let m = monitors
            .iter()
            .find(|m| m.name == self.output)
            .ok_or_else(|| {
                format!(
                    "unknown output {:?} (known: {})",
                    self.output,
                    names(monitors)
                )
            })?;
        let mut rule = Rule::of(m);
        // A disabled output reports 0x0; give it its preferred mode when re-enabled.
        if m.disabled || m.width == 0 {
            rule.mode = "preferred".into();
        }
        let mut size = (m.width, m.height);
        if let Some(mode) = &self.mode {
            if NAMED_MODES.contains(&mode.as_str()) {
                rule.mode = mode.clone();
                if let Some(first) = m.modes().first() {
                    size = (first.width, first.height);
                }
            } else {
                let (w, h, hz) = parse_mode(mode).ok_or_else(|| {
                    format!(
                        "invalid mode {mode:?}: expected WxH@Hz or one of {}",
                        NAMED_MODES.join("|")
                    )
                })?;
                let found = m
                    .all_modes()
                    .into_iter()
                    .find(|a| {
                        a.width == w
                            && a.height == h
                            && hz.is_none_or(|r| (a.refresh - r).abs() < 0.01)
                    })
                    .ok_or_else(|| format!("{} does not offer mode {mode:?}", m.name))?;
                rule.mode = m.mode_text(&found);
                size = (w, h);
            }
        }
        if let Some(p) = &self.position {
            if !position_ok(p) {
                return Err(format!(
                    "invalid position {p:?}: expected XxY or auto[-left|-right|-up|-down]"
                ));
            }
            rule.position = p.clone();
        }
        if let Some(t) = self.transform {
            if !(0..=7).contains(&t) {
                return Err(format!("invalid transform {t}: expected 0..7"));
            }
            rule.transform = t;
        }
        if let Some(s) = self.scale {
            if !(s.is_finite() && (0.25..=4.0).contains(&s)) {
                return Err(format!("invalid scale {s}: expected 0.25..4"));
            }
            rule.scale = s;
        }
        if self.any_scale {
            // Hyprland reports two decimals and clients are told 120ths: 1.01 is 121/120.
            rule.scale = mios_resolver::scale::of(mios_resolver::scale::nearest(rule.scale));
        } else if size.0 > 0 && !scale_ok(size.0, size.1, rule.scale) {
            return Err(format!(
                "scale {} gives a fractional logical size for {}x{} (Hyprland would pick another scale)",
                rule.scale, size.0, size.1
            ));
        }
        if let Some(d) = self.disabled {
            if d && !monitors.iter().any(|o| o.name != m.name && !o.disabled) {
                return Err(format!(
                    "refusing to disable {}: it is the only enabled output",
                    m.name
                ));
            }
            rule.disabled = d;
        }
        if let Some(mode) = &self.color_mode {
            if !m.hdr_capable {
                return Err("HDR/SDR color mode is not supported by this output".into());
            }
            if active_color_mode(&m.color_management, m.bitdepth) == "unknown" {
                return Err(
                    "cannot change color mode while the active compositor mode is unknown".into(),
                );
            }
            if !matches!(mode.as_str(), "hdr" | "sdr") {
                return Err("color mode must be hdr or sdr".into());
            }
            if mode == "hdr" {
                let settings = rule
                    .hdr
                    .as_ref()
                    .ok_or("HDR color settings are unavailable for this output")?;
                rule.color_management = settings.cm.clone();
                rule.bitdepth = settings.bitdepth;
            } else {
                rule.color_management = "srgb".into();
                rule.bitdepth = m.bitdepth.max(8);
            }
        }
        if let Some(depth) = self.bitdepth {
            if !DEPTHS.contains(&depth) {
                return Err(format!(
                    "invalid bit depth {depth}: expected 8, 10, 12 or 16"
                ));
            }
            match active_color_mode(&rule.color_management, rule.bitdepth) {
                "unknown" => {
                    return Err(
                        "cannot change bit depth while the active compositor mode is unknown"
                            .into(),
                    )
                }
                "HDR" if !hdr_depth(depth) => {
                    return Err("HDR needs at least 10 bits per channel".into())
                }
                "HDR" => {
                    if let Some(hdr) = rule.hdr.as_mut() {
                        hdr.bitdepth = depth;
                    }
                }
                _ => {}
            }
            rule.bitdepth = depth;
        }
        if let Some(b) = self.sdr_brightness {
            if !b.is_finite() || !(HDR_SDR_BRIGHTNESS_MIN..=HDR_SDR_BRIGHTNESS_MAX).contains(&b) {
                return Err("HDR SDR brightness must be between 0.5 and 2.0".into());
            }
            if rule.disabled {
                return Err("cannot adjust a disabled output".into());
            }
            if active_color_mode(&rule.color_management, rule.bitdepth) != "HDR" {
                return Err("HDR SDR brightness can only be changed in HDR mode".into());
            }
            let hdr = rule
                .hdr
                .as_mut()
                .ok_or("HDR SDR brightness not supported on this output")?;
            hdr.sdr_brightness = b;
        }
        Ok(rule)
    }
}

pub fn names(monitors: &[Monitor]) -> String {
    monitors
        .iter()
        .map(|m| m.name.as_str())
        .collect::<Vec<_>>()
        .join(", ")
}

fn lua_str(s: &str) -> String {
    serde_json::to_string(s).unwrap_or_else(|_| "\"\"".into())
}

fn num(f: f64) -> String {
    let s = format!("{f:.6}");
    s.trim_end_matches('0').trim_end_matches('.').to_string()
}

/// `hl.monitor({...})` for `hyprctl eval`, same field names as the mios-gen projection.
pub fn lua_rule(r: &Rule) -> String {
    if r.disabled {
        return format!(
            "hl.monitor({{output = {}, disabled = true}})",
            lua_str(&r.output)
        );
    }
    let mut result = format!(
        "hl.monitor({{output = {}, mode = {}, position = {}, scale = {}, transform = {}}})",
        lua_str(&r.output),
        lua_str(&r.mode),
        lua_str(&r.position),
        num(r.scale),
        r.transform
    );
    let color_mode = active_color_mode(&r.color_management, r.bitdepth);
    if color_mode != "unknown" {
        result.truncate(result.len() - 2);
        result.push_str(&format!(
            ", bitdepth = {}, cm = {}",
            r.bitdepth,
            lua_str(&r.color_management)
        ));
        if color_mode == "HDR" {
            if let Some(h) = &r.hdr {
                result.push_str(&format!(", sdrbrightness = {}, sdrsaturation = {}, sdr_min_luminance = {}, sdr_max_luminance = {}", num(h.sdr_brightness), num(h.sdr_saturation), num(h.sdr_min_luminance), num(h.sdr_max_luminance)));
            }
        }
        result.push_str("})");
    }
    result
}

/// The [desktop.hyprland.monitors.<output>] drop-in mios-displays owns.
pub fn fragment_toml(rules: &[Rule], primary: Option<&str>) -> Result<String, String> {
    let mut monitors = toml::map::Map::new();
    for r in rules {
        let mut t = toml::map::Map::new();
        if r.disabled {
            t.insert("disabled".into(), toml::Value::Boolean(true));
        } else {
            t.insert("mode".into(), toml::Value::String(r.mode.clone()));
            t.insert("position".into(), toml::Value::String(r.position.clone()));
            let scale = num(r.scale);
            t.insert(
                "scale".into(),
                match scale.parse::<i64>() {
                    Ok(i) => toml::Value::Integer(i),
                    Err(_) => toml::Value::Float(r.scale),
                },
            );
            t.insert("transform".into(), toml::Value::Integer(r.transform));
            let color_mode = active_color_mode(&r.color_management, r.bitdepth);
            if color_mode != "unknown" {
                t.insert("bitdepth".into(), toml::Value::Integer(r.bitdepth.into()));
                t.insert("cm".into(), toml::Value::String(r.color_management.clone()));
            }
            if color_mode == "HDR" {
                if let Some(h) = &r.hdr {
                    for (key, val) in [
                        ("sdrbrightness", h.sdr_brightness),
                        ("sdrsaturation", h.sdr_saturation),
                        ("sdr_min_luminance", h.sdr_min_luminance),
                        ("sdr_max_luminance", h.sdr_max_luminance),
                    ] {
                        t.insert(key.into(), toml::Value::Float(val));
                    }
                }
            }
        }
        if let Some(h) = &r.hdr {
            let mut preset = toml::map::Map::new();
            preset.insert("cm".into(), toml::Value::String(h.cm.clone()));
            preset.insert("bitdepth".into(), toml::Value::Integer(h.bitdepth.into()));
            for (key, val) in [
                ("sdrbrightness", h.sdr_brightness),
                ("sdrsaturation", h.sdr_saturation),
                ("sdr_min_luminance", h.sdr_min_luminance),
                ("sdr_max_luminance", h.sdr_max_luminance),
            ] {
                preset.insert(key.into(), toml::Value::Float(val));
            }
            t.insert("hdr_preset".into(), toml::Value::Table(preset));
        }
        if primary == Some(r.output.as_str()) {
            t.insert("primary".into(), toml::Value::Boolean(true));
        }
        monitors.insert(r.output.clone(), toml::Value::Table(t));
    }
    let mut hyprland = toml::map::Map::new();
    hyprland.insert("monitors".into(), toml::Value::Table(monitors));
    let mut desktop = toml::map::Map::new();
    desktop.insert("hyprland".into(), toml::Value::Table(hyprland));
    let mut root = toml::map::Map::new();
    root.insert("desktop".into(), toml::Value::Table(desktop));
    let body = toml::to_string(&toml::Value::Table(root)).map_err(|e| e.to_string())?;
    Ok(format!(
        "# AI-hint: Operator monitor layout written by mios-displays save (MiOS Displays app); a mios.d drop-in over [desktop.hyprland.monitors], re-projected by mios-gen render-hyprland.\n# AI-related: /usr/share/mios/mios.toml, /usr/bin/mios-displays, /usr/bin/mios-gen\n\n{body}"
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hdmi() -> Vec<Monitor> {
        let v: Value = serde_json::from_str(
            r#"[{"name":"HDMI-A-1","description":"LG","width":1920,"height":1080,"refreshRate":60.0,"x":0,"y":0,"scale":1,"transform":0,"disabled":false,"focused":true,
                "availableModes":["1920x1080@60.00Hz","1920x1080@144.00Hz","1920x1080@60.00Hz","1280x720@60.00Hz"]}]"#,
        )
        .unwrap();
        v.as_array()
            .unwrap()
            .iter()
            .map(|m| Monitor::from_json(m).unwrap())
            .collect()
    }

    fn change(f: impl FnOnce(&mut Change)) -> Change {
        let mut c = Change {
            output: "HDMI-A-1".into(),
            ..Default::default()
        };
        f(&mut c);
        c
    }

    #[test]
    fn modes_are_parsed_and_deduplicated() {
        let m = &hdmi()[0];
        let modes: Vec<String> = m.modes().iter().map(Mode::render).collect();
        assert_eq!(
            modes,
            ["1920x1080@60.00", "1920x1080@144.00", "1280x720@60.00"]
        );
        assert_eq!(
            parse_mode("1920x1080@144.00Hz"),
            Some((1920, 1080, Some(144.0)))
        );
        assert_eq!(parse_mode("1920x1080"), Some((1920, 1080, None)));
        assert_eq!(parse_mode("0x1080@60"), None);
        assert_eq!(parse_mode("huge"), None);
    }

    #[test]
    fn valid_changes_resolve_to_a_full_rule() {
        let r = change(|c| c.scale = Some(1.25)).validate(&hdmi()).unwrap();
        assert_eq!(r.mode, "1920x1080@60.00");
        assert_eq!(r.scale, 1.25);
        assert_eq!(
            lua_rule(&r),
            "hl.monitor({output = \"HDMI-A-1\", mode = \"1920x1080@60.00\", position = \"0x0\", scale = 1.25, transform = 0})"
        );
        let r = change(|c| c.mode = Some("1920x1080@144".into()))
            .validate(&hdmi())
            .unwrap();
        assert_eq!(r.mode, "1920x1080@144.00");
        let r = change(|c| {
            c.mode = Some("1280x720@60".into());
            c.scale = Some(1.25);
            c.transform = Some(1);
            c.position = Some("auto-right".into());
        })
        .validate(&hdmi())
        .unwrap();
        assert_eq!(
            (r.mode.as_str(), r.transform, r.position.as_str()),
            ("1280x720@60.00", 1, "auto-right")
        );
    }

    #[test]
    fn recommendations_follow_the_reported_hardware() {
        let mut m = hdmi()[0].clone();
        // 24" 1080p (530 mm): ~92 dpi -> scale 1, highest refresh at native size.
        m.physical_w_mm = 530;
        let r = recommend(&m, &[1.0, 1.25, 1.5, 1.75, 2.0], 110.0).unwrap();
        assert_eq!(
            (r.mode.render(), r.scale),
            ("1920x1080@144.00".to_string(), 1.0)
        );
        // 27" 4K (597 mm): ~163 dpi -> 1.5.
        m.available = vec![
            "3840x2160@60.00Hz".into(),
            "2560x1440@144.00Hz".into(),
            "3840x2160@30.00Hz".into(),
        ];
        m.physical_w_mm = 597;
        let r = recommend(&m, &[1.0, 1.25, 1.5, 1.75, 2.0], 110.0).unwrap();
        assert_eq!(
            (r.mode.render(), r.scale),
            ("3840x2160@60.00".to_string(), 1.5)
        );
        // Virtual GPU / headless: no physical size -> scale 1.
        m.physical_w_mm = 0;
        assert_eq!(recommend(&m, &[1.0, 1.5, 2.0], 110.0).unwrap().scale, 1.0);
        // No modes (disconnected) -> nothing to recommend.
        m.available.clear();
        assert!(recommend(&m, &[1.0], 110.0).is_none());
    }

    #[test]
    fn hdr_brightness_preserves_mapping_and_rejects_unsupported_output() {
        let mut mons = hdmi();
        assert!(change(|c| c.sdr_brightness = Some(1.5))
            .validate(&mons)
            .is_err());
        mons[0].hdr = Some(HdrMapping {
            bitdepth: 10,
            cm: "hdr".into(),
            sdr_brightness: 1.0,
            sdr_saturation: 1.0,
            sdr_min_luminance: 0.2,
            sdr_max_luminance: 200.0,
        });
        let r = change(|c| c.sdr_brightness = Some(1.5))
            .validate(&mons)
            .unwrap();
        let lua = lua_rule(&r);
        assert!(lua.contains("bitdepth = 10, cm = \"hdr\", sdrbrightness = 1.5"));
        assert!(lua.contains("sdrsaturation = 1, sdr_min_luminance = 0.2, sdr_max_luminance = 200"));
        assert_eq!(r.mode, mons[0].current_mode().render());
        let v: toml::Value = fragment_toml(&[r], None).unwrap().parse().unwrap();
        let cfg = &v["desktop"]["hyprland"]["monitors"]["HDMI-A-1"];
        assert_eq!(cfg["sdrbrightness"].as_float(), Some(1.5));
        assert_eq!(cfg["bitdepth"].as_integer(), Some(10));
        assert_eq!(cfg["cm"].as_str(), Some("hdr"));
        for invalid in [0.0, 2.1, f64::NAN, f64::INFINITY] {
            assert!(change(|c| c.sdr_brightness = Some(invalid))
                .validate(&mons)
                .is_err());
        }
    }

    #[test]
    fn invalid_changes_are_refused() {
        let mons = hdmi();
        for c in [
            change(|c| c.mode = Some("9999x9999@60".into())),
            change(|c| c.mode = Some("1920x1080@75".into())),
            change(|c| c.mode = Some("garbage".into())),
            change(|c| c.scale = Some(1.33)),
            change(|c| c.scale = Some(9.0)),
            change(|c| c.transform = Some(8)),
            change(|c| c.position = Some("left".into())),
            change(|c| c.disabled = Some(true)),
            change(|c| c.output = "DP-9".into()),
        ] {
            assert!(c.validate(&mons).is_err(), "{c:?}");
        }
    }

    #[test]
    fn every_percent_is_accepted_when_the_compositor_takes_any_scale() {
        for percent in 67..=300 {
            let asked = percent as f64 / 100.0;
            let rule = change(|c| {
                c.any_scale = true;
                c.scale = Some(asked);
            })
            .validate(&hdmi())
            .unwrap();
            assert!(
                (rule.scale - asked).abs() < 0.005,
                "{percent}: {}",
                rule.scale
            );
            assert!((rule.scale * 120.0 - (rule.scale * 120.0).round()).abs() < 1e-9);
        }
        // The range still holds, and a change of something else keeps a scale of that kind.
        assert!(change(|c| {
            c.any_scale = true;
            c.scale = Some(9.0);
        })
        .validate(&hdmi())
        .is_err());
        let mut live = hdmi();
        live[0].scale = 1.01;
        let kept = |any_scale| {
            change(|c| {
                c.any_scale = any_scale;
                c.mode = Some("1920x1080@144".into());
            })
            .validate(&live)
        };
        assert_eq!(kept(true).unwrap().scale, 121.0 / 120.0);
        assert!(kept(false).is_err());
    }

    #[test]
    fn fragment_round_trips_into_the_ssot_shape() {
        let mut r = change(|c| c.scale = Some(1.25)).validate(&hdmi()).unwrap();
        let text = fragment_toml(&[r.clone()], Some("HDMI-A-1")).unwrap();
        let v: toml::Value = text.parse().unwrap();
        let m = &v["desktop"]["hyprland"]["monitors"]["HDMI-A-1"];
        assert_eq!(m["mode"].as_str(), Some("1920x1080@60.00"));
        assert_eq!(m["scale"].as_float(), Some(1.25));
        assert_eq!(m["primary"].as_bool(), Some(true));
        r.scale = 1.0;
        let v: toml::Value = fragment_toml(&[r], None).unwrap().parse().unwrap();
        assert_eq!(
            v["desktop"]["hyprland"]["monitors"]["HDMI-A-1"]["scale"].as_integer(),
            Some(1)
        );
    }
}
