// AI-hint: Renders the NanoKVM AI Mode panel's config from mios.toml [nanokvm] and the tailnet view, and installs it on the devices over ssh.
// AI-related: usr/share/mios/mios.toml, usr/share/doc/mios/guides/nanokvm-ai-mode.md
use crate::support::{self, at, Json, Outcome};
use mios_resolver::emit_shell::shlex_quote;
use std::{
    io::Write,
    process::{Command, Stdio},
    sync::LazyLock,
};
use toml::{Table, Value};

pub const TOOLS: &[crate::Tool] = &[("mios-nanokvm-render", main)];

const DOC: &str = "mios-nanokvm-render -- [nanokvm.ai_mode] SSOT -> the NanoKVM AI Mode config.

Usage:
  mios-nanokvm-render [--status FILE] [--out FILE]   # print (or write) the rendered JSON
  mios-nanokvm-render --push [--status FILE]         # install on every [nanokvm].devices host

--status reads a saved `tailscale status --json`; without it the local tailscale CLI is asked.";

const THEME_KEYS: &str = "bg fg accent cursor success warning error info muted subtle";
const EFFORTS: [&str; 4] = ["low", "medium", "high", "max"];
const ACCESS: [&str; 3] = ["ask", "smart", "full"];
const PLACEMENT_KEYS: &str =
    "width_ratio aspect min_width_px min_height_px max_width_px max_width_ratio \
    max_height_ratio";
/// What the viewer shares with the Portal browser's panel layout.
const PORTAL_LAYOUT_KEYS: &str =
    "tabs_at_start chat_at_end tabs_min_width_px chat_min_width_px panel_min_height_px \
    chat_below_aspect panel_reveal_px panel_reveal_delay_ms panel_transition_ms \
    panel_pinned_gap_px panel_page_min_px panel_page_light_pct term_enabled term_share \
    term_min_height_px fill_mode_default panel_resizable";
/// Hyprland's built-in curves; [desktop.hyprland].curves overrides them by name.
const DEFAULT_CURVE: [f64; 4] = [0.0, 0.75, 0.15, 1.0];
const LINEAR_CURVE: [f64; 4] = [0.0, 0.0, 1.0, 1.0];
/// The Portal spreads its panel shadow over this share of the compositor's shadow range, with a blur of twice that.
const SHADOW_SPREAD: f64 = 0.28;

/// Runs on the device, which is not a MiOS image: keeps its own vision_fallback unless the SSOT withdrew it.
const INSTALL: &str = r#"
import json, os, sys
new = json.load(sys.stdin); path = sys.argv[1]
try:
    old = json.load(open(path))
except Exception:
    old = {}
if new.get("vision_fallback_allowed") and old.get("vision_fallback"):
    new["vision_fallback"] = old["vision_fallback"]
os.makedirs(os.path.dirname(path), exist_ok=True)
tmp = path + ".new"
with open(tmp, "w") as f:
    json.dump(new, f, indent=2)
os.chmod(tmp, 0o600); os.replace(tmp, path)
print("installed", path, "endpoints:", len(new["endpoints"]))
"#;

static EMPTY: LazyLock<Table> = LazyLock::new(Table::new);

fn section<'a>(merged: &'a Value, name: &str) -> &'a Table {
    at(merged, name).and_then(Value::as_table).unwrap_or(&EMPTY)
}
fn sub<'a>(table: &'a Table, key: &str) -> &'a Table {
    table.get(key).and_then(Value::as_table).unwrap_or(&EMPTY)
}

/// Python truth of an SSOT value.
fn truthy(value: &Value) -> bool {
    match value {
        Value::Boolean(on) => *on,
        Value::Integer(n) => *n != 0,
        Value::Float(n) => *n != 0.0,
        Value::String(text) => !text.is_empty(),
        Value::Array(rows) => !rows.is_empty(),
        Value::Table(rows) => !rows.is_empty(),
        Value::Datetime(_) => true,
    }
}
fn set<'a>(table: &'a Table, key: &str) -> Option<&'a Value> {
    table.get(key).filter(|value| truthy(value))
}
fn flag(table: &Table, key: &str, default: bool) -> bool {
    table.get(key).map_or(default, truthy)
}
fn text(value: &Value) -> String {
    value
        .as_str()
        .map_or_else(|| value.to_string(), str::to_owned)
}
fn string(table: &Table, key: &str, default: &str) -> String {
    table.get(key).map_or_else(|| default.to_owned(), text)
}
/// A list of strings; absent or empty is none, anything but a list is refused.
fn strings(table: &Table, key: &str) -> Outcome<Vec<String>> {
    match set(table, key) {
        None => Ok(Vec::new()),
        Some(Value::Array(rows)) => Ok(rows.iter().map(text).collect()),
        Some(_) => Err(format!("mios-nanokvm-render: {key} must be a list").into()),
    }
}

fn to_float(key: &str, value: &Value) -> Outcome<f64> {
    match value {
        Value::Boolean(on) => Some(f64::from(u8::from(*on))),
        Value::Integer(n) => Some(*n as f64),
        Value::Float(n) => Some(*n),
        Value::String(text) => text.trim().parse().ok(),
        _ => None,
    }
    .filter(|n| n.is_finite())
    .ok_or_else(|| format!("mios-nanokvm-render: {key} is not a number: {value}").into())
}
fn float(table: &Table, key: &str, default: f64) -> Outcome<f64> {
    table
        .get(key)
        .map_or(Ok(default), |value| to_float(key, value))
}
fn need<'a>(table: &'a Table, key: &str) -> Outcome<&'a Value> {
    let missing =
        || format!("mios-nanokvm-render: mios.toml has no {key} where one is required").into();
    table.get(key).ok_or_else(missing)
}
fn need_float(table: &Table, key: &str) -> Outcome<f64> {
    to_float(key, need(table, key)?)
}
fn to_int(key: &str, value: &Value) -> Outcome<i64> {
    match value {
        Value::Integer(n) => Ok(*n),
        Value::String(text) => text.trim().parse().map_err(|_| {
            format!("mios-nanokvm-render: {key} is not a whole number: {value}").into()
        }),
        _ => Ok(to_float(key, value)?.trunc() as i64),
    }
}
fn int(table: &Table, key: &str, default: i64) -> Outcome<i64> {
    table
        .get(key)
        .map_or(Ok(default), |value| to_int(key, value))
}

/// A whole number prints without its fraction.
fn num(value: f64) -> Json {
    if value.fract() == 0.0 && value.abs() < 9e15 {
        Json::Int(value as i64)
    } else {
        Json::Float(value)
    }
}
fn round6(value: f64) -> f64 {
    format!("{value:.6}").parse().unwrap_or(value)
}
fn json(value: &Value) -> Outcome<Json> {
    Ok(value.clone().try_into()?)
}
fn json_or(table: &Table, key: &str, default: &str) -> Outcome<Json> {
    table.get(key).map_or_else(|| Ok(s(default)), json)
}
fn s(value: impl Into<String>) -> Json {
    Json::Str(value.into())
}
fn dict<'a>(rows: impl IntoIterator<Item = (&'a str, Json)>) -> Json {
    let owned = rows.into_iter().map(|(key, value)| (key.to_owned(), value));
    Json::Dict(owned.collect())
}
/// One output row that carries an SSOT key under its own name.
fn num_row<'a>(table: &Table, key: &'a str, default: f64) -> Outcome<(&'a str, Json)> {
    Ok((key, num(float(table, key, default)?)))
}
fn int_row<'a>(table: &Table, key: &'a str, default: i64) -> Outcome<(&'a str, Json)> {
    Ok((key, Json::Int(int(table, key, default)?)))
}
fn text_row<'a>(table: &Table, key: &'a str, default: &str) -> Outcome<(&'a str, Json)> {
    Ok((key, json_or(table, key, default)?))
}
fn flag_row<'a>(table: &Table, key: &'a str, default: bool) -> (&'a str, Json) {
    (key, Json::Bool(flag(table, key, default)))
}
fn list(rows: Vec<String>) -> Json {
    Json::List(rows.into_iter().map(Json::Str).collect())
}
/// The named keys `table` has, in the order of `keys`.
fn picked(table: &Table, keys: &str) -> Outcome<Json> {
    let found = keys
        .split_whitespace()
        .filter_map(|key| Some((key, table.get(key)?)));
    let rows: Vec<_> = found
        .map(|(key, value)| Ok((key, json(value)?)))
        .collect::<Outcome<_>>()?;
    Ok(dict(rows))
}

#[derive(Clone)]
struct Peer<'a> {
    name: &'a str,
    ip: &'a str,
    online: bool,
    tags: Vec<&'a str>,
}

/// Every named node of the tailnet view, this host first, with its first IPv4 address.
fn peers(status: &Json) -> Vec<Peer<'_>> {
    fn list_of<'a>(node: &'a Json, key: &str) -> Vec<&'a str> {
        match node.get(key) {
            Some(Json::List(rows)) => rows.iter().filter_map(Json::as_str).collect(),
            _ => Vec::new(),
        }
    }
    let others = match status.get("Peer") {
        Some(Json::Dict(rows)) => rows.as_slice(),
        _ => &[],
    };
    let nodes = status
        .get("Self")
        .into_iter()
        .chain(others.iter().map(|row| &row.1));
    nodes
        .filter_map(|node| {
            Some(Peer {
                name: node
                    .get("HostName")?
                    .as_str()
                    .filter(|name| !name.is_empty())?,
                ip: list_of(node, "TailscaleIPs")
                    .into_iter()
                    .find(|ip| !ip.contains(':'))?,
                online: !matches!(node.get("Online"), Some(Json::Bool(false) | Json::Null)),
                tags: list_of(node, "Tags"),
            })
        })
        .collect()
}

/// A shell-style host pattern (`*`, `?`, `[a-z]`, `[!a]`), case-sensitive.
fn host_pattern(glob: &str) -> Outcome<regex::Regex> {
    let mut out = String::from(r"(?s)\A");
    let mut rest = glob;
    while let Some(c) = rest.chars().next() {
        rest = &rest[c.len_utf8()..];
        // A ']' right after the opening (and its '!') is a member, not the end.
        let skip = usize::from(rest.starts_with('!'));
        let mut members = rest[skip..].char_indices().skip(1);
        let end = members
            .find(|member| c == '[' && member.1 == ']')
            .map(|member| skip + member.0);
        match (c, end) {
            ('*', _) => out.push_str(".*"),
            ('?', _) => out.push('.'),
            ('[', Some(end)) => {
                let members: Vec<char> = rest[skip..end].chars().collect();
                let member = |c: char| regex::escape(&c.to_string());
                let (mut set, mut place) = (String::new(), 0);
                while let Some(&low) = members.get(place) {
                    match (members.get(place + 1), members.get(place + 2)) {
                        (Some('-'), Some(&high)) => {
                            // A backwards range holds nothing.
                            if low <= high {
                                set += &format!("{}-{}", member(low), member(high));
                            }
                            place += 3;
                        }
                        _ => {
                            set += &member(low);
                            place += 1;
                        }
                    }
                }
                out.push_str(&match (skip == 1, set.is_empty()) {
                    (true, true) => ".".into(),
                    (false, true) => r"[^\s\S]".into(),
                    (true, false) => format!("[^{set}]"),
                    (false, false) => format!("[{set}]"),
                });
                rest = &rest[end + 1..];
            }
            _ => out.push_str(&regex::escape(c.encode_utf8(&mut [0; 4]))),
        }
    }
    Ok(regex::Regex::new(&(out + r"\z"))?)
}

/// The online hosts whose lanes may be used, Blades first.
fn lane_hosts<'a>(merged: &Value, status: &'a Json) -> Outcome<Vec<Peer<'a>>> {
    let pattern = string(section(merged, "tailscale.ai_lanes"), "hosts", "mios-*");
    let pattern = host_pattern(&pattern)?;
    let tags = strings(section(merged, "nanokvm.ai_mode"), "lane_tags")?;
    let mut hosts = peers(status);
    hosts.retain(|peer| {
        let tagged = tags.is_empty() || tags.iter().any(|tag| peer.tags.contains(&tag.as_str()));
        peer.online && tagged && pattern.is_match(peer.name)
    });
    hosts.sort_by_key(|peer| (!peer.tags.contains(&"tag:mios-blade"), peer.name));
    Ok(hosts)
}

/// The tailnet's DNS suffix, or "" without a tailnet view.
fn suffix(status: &Json) -> &str {
    let named = status.get("MagicDNSSuffix").and_then(Json::as_str);
    named.unwrap_or_default().trim_matches('.')
}

/// The ordered failover list for [nanokvm.ai_mode].endpoints.
fn endpoints(merged: &Value, status: &Json) -> Outcome<Json> {
    let ports = section(merged, "ports");
    let hosts = lane_hosts(merged, status)?;
    let suffix = suffix(status);
    let mut out = Vec::new();
    for entry in strings(section(merged, "nanokvm.ai_mode"), "endpoints")? {
        if let Some(label) = entry.strip_prefix("svc:") {
            if !suffix.is_empty() {
                out.push(s(format!("https://{label}.{suffix}/v1")));
            }
            continue;
        }
        let port = text(set(ports, &entry).ok_or_else(|| {
            format!("[nanokvm.ai_mode].endpoints names '{entry}', which is not a [ports] key")
        })?);
        out.extend(
            hosts
                .iter()
                .map(|peer| s(format!("http://{}:{port}/v1", peer.ip))),
        );
    }
    Ok(Json::List(out))
}

/// The MiOS Portal on every online lane host.
fn portal_links(merged: &Value, status: &Json) -> Outcome<Json> {
    let Some(port) = set(section(merged, "ports"), "agent_pipe").map(text) else {
        return Ok(Json::List(Vec::new()));
    };
    let link = |peer: Peer| {
        let url = format!("http://{}:{port}/", peer.ip);
        dict([("host", s(peer.name)), ("url", s(url))])
    };
    Ok(Json::List(
        lane_hosts(merged, status)?.into_iter().map(link).collect(),
    ))
}

/// Pane open/close motion is the compositor's window animation, so a pane opens like a MiOS window.
fn motion_tokens(merged: &Value) -> Outcome<Json> {
    let hypr = section(merged, "desktop.hyprland");
    let rows = |key: &str| match set(hypr, key) {
        None => Ok(&[][..]),
        Some(Value::Array(rows)) => Ok(rows.as_slice()),
        Some(_) => Err(format!(
            "mios-nanokvm-render: [desktop.hyprland].{key} must be a list"
        )),
    };
    let fixed = |points: [f64; 4]| Json::List(points.map(Json::Float).to_vec());
    let mut curves = vec![
        ("default", fixed(DEFAULT_CURVE)),
        ("linear", fixed(LINEAR_CURVE)),
    ];
    for curve in rows("curves")? {
        let points = at(curve, "points").and_then(Value::as_array);
        let points: Option<Vec<_>> = points
            .into_iter()
            .flatten()
            .map(|point| point.as_array().filter(|point| point.len() == 2))
            .collect();
        let name = at(curve, "name").and_then(Value::as_str);
        let (Some(name), Some([from, to])) = (name, points.as_deref()) else {
            return Err(
                "mios-nanokvm-render: a [desktop.hyprland].curves row needs a name and two points"
                    .into(),
            );
        };
        curves.push((
            name,
            Json::List(from.iter().chain(*to).map(json).collect::<Outcome<_>>()?),
        ));
    }
    let animations = rows("animations")?;
    if animations.iter().any(|row| at(row, "leaf").is_none()) {
        return Err("mios-nanokvm-render: a [desktop.hyprland].animations row needs a leaf".into());
    }
    let popup = int(section(merged, "desktop.topbar"), "popup_ms", 200)?;
    let mut out = vec![("popup_ms", Json::Int(popup))];
    for (leaf, key) in [
        ("windowsIn", "open"),
        ("windowsOut", "close"),
        ("fadeIn", "fade_in"),
        ("fadeOut", "fade_out"),
    ] {
        let named = |row: &&Value| at(row, "leaf").and_then(Value::as_str) == Some(leaf);
        let Some(row) = animations.iter().rfind(named).and_then(Value::as_table) else {
            continue;
        };
        let style = string(row, "style", "");
        let mut words = style.split_whitespace();
        let kind = words.next().unwrap_or("fade");
        let popin = words.next().filter(|_| style.starts_with("popin"));
        let scale = match popin
            .map(|share| share.trim_end_matches('%'))
            .filter(|p| !p.is_empty())
        {
            Some(share) => num(to_float("a popin style", &Value::String(share.into()))? / 100.0),
            None => Json::Int(1),
        };
        let wanted = string(row, "bezier", "default");
        let bezier = curves.iter().rev().find(|curve| curve.0 == wanted);
        // The compositor's speed unit is 100 ms.
        let ms = (float(row, "speed", 1.0)? * 100.0).round_ties_even() as i64;
        let tokens = dict([
            ("ms", Json::Int(ms)),
            (
                "bezier",
                bezier.map_or_else(|| fixed(DEFAULT_CURVE), |curve| curve.1.clone()),
            ),
            ("style", s(kind)),
            ("scale_from", scale),
        ]);
        out.push((key, tokens));
    }
    Ok(dict(out))
}

/// The MCP servers the AI Mode agent may call besides the KVM's own.
fn mcp_servers(merged: &Value, status: &Json) -> Outcome<Json> {
    let mcp = section(merged, "nanokvm.ai_mode.mcp");
    let suffix = suffix(status);
    let mut out = Vec::new();
    for name in strings(mcp, "servers")? {
        let spec = mcp.get(&name).and_then(Value::as_table).ok_or_else(|| {
            format!("[nanokvm.ai_mode.mcp].servers names '{name}', which has no [nanokvm.ai_mode.mcp.{name}]")
        })?;
        let address = string(spec, "address", "");
        let url = if let Some(service) = address.strip_prefix("svc:") {
            if suffix.is_empty() {
                continue; // no tailnet view: the server is left out, not guessed
            }
            let (label, path) = service.split_once('/').unwrap_or((service, ""));
            format!(
                "https://{label}.{suffix}/{}",
                if path.is_empty() { "mcp" } else { path }
            )
        } else if address.starts_with("https://") {
            address
        } else {
            return Err(format!(
                "[nanokvm.ai_mode.mcp.{name}].address must be svc:<label>[/path] or https://..."
            )
            .into());
        };
        out.push(dict([
            ("name", s(name)),
            ("url", s(url)),
            text_row(spec, "auth", "portal")?,
            text_row(spec, "note", "")?,
        ]));
    }
    Ok(Json::List(out))
}

/// The Portal's shared glass stylesheet as a URL the viewer page can load; None ("off") keeps the viewer's own glass.
fn portal_glass_url(merged: &Value, status: &Json) -> Outcome<Option<String>> {
    let Some(address) = set(section(merged, "nanokvm.ai_mode"), "portal_glass")
        .map(text)
        .filter(|address| address != "off")
    else {
        return Ok(None);
    };
    if let Some(service) = address.strip_prefix("svc:") {
        let (label, path) = service.split_once('/').unwrap_or((service, ""));
        let suffix = suffix(status);
        let known = !(suffix.is_empty() || label.is_empty() || path.is_empty());
        return Ok(known.then(|| format!("https://{label}.{suffix}/{path}")));
    }
    if address.starts_with("https://") {
        return Ok(Some(address));
    }
    Err("[nanokvm.ai_mode].portal_glass must be svc:<label>/<path>, https://... or \"off\"".into())
}

/// The terminal panel's thin-client target. No secret: the key is made and kept on the KVM.
fn terminal(merged: &Value, status: &Json) -> Outcome<Json> {
    let term = section(merged, "nanokvm.ai_mode.terminal");
    if !flag(term, "enabled", false) {
        return Ok(dict([("enabled", Json::Bool(false))]));
    }
    let wanted = strings(term, "nodes")?;
    let hosts = if wanted.is_empty() {
        lane_hosts(merged, status)?
    } else {
        let mut online = peers(status);
        online.retain(|peer| peer.online);
        let find = |name: &String| online.iter().rev().find(|peer| peer.name == name).cloned();
        wanted.iter().filter_map(find).collect()
    };
    let port = set(term, "port").or_else(|| set(section(merged, "terminal.sessions"), "ssh_port"));
    let port = port.map_or(Ok(0), |port| to_int("the terminal port", port))?;
    let policy = string(term, "host_key_policy", "yes");
    if !["yes", "accept-new"].contains(&policy.as_str()) {
        return Err(
            "[nanokvm.ai_mode.terminal].host_key_policy must be \"yes\" or \"accept-new\"".into(),
        );
    }
    if !(1..65536).contains(&port) {
        return Err(
            "[nanokvm.ai_mode.terminal].port is 0 and [terminal.sessions].ssh_port is unset".into(),
        );
    }
    let node = |peer: Peer| dict([("host", s(peer.name)), ("address", s(peer.ip))]);
    Ok(dict([
        ("enabled", Json::Bool(true)),
        ("nodes", Json::List(hosts.into_iter().map(node).collect())),
        text_row(term, "user", "")?,
        ("port", Json::Int(port)),
        ("command", list(strings(term, "command")?)),
        text_row(term, "identity", "")?,
        text_row(term, "known_hosts", "")?,
        ("host_key_policy", s(policy)),
        int_row(term, "connect_timeout_s", 5)?,
    ]))
}

/// Hyprland's rgba(RRGGBBAA) as CSS #RRGGBBAA; anything else passes as it is.
fn hypr_colour(value: &Value) -> String {
    let colour = text(value).trim().to_owned();
    let hex = colour
        .strip_prefix("rgba(")
        .and_then(|rest| rest.strip_suffix(')'));
    match hex.filter(|hex| !hex.is_empty() && hex.chars().all(char::is_alphanumeric)) {
        Some(hex) => format!("#{hex}"),
        None => colour,
    }
}

/// The glass of a desktop window as the MiOS Portal draws its panels, so a viewer panel looks like one.
/// blur_px is the frost as one gaussian sigma in device pixels: 4 x blur_strength x sqrt(blur_iterations).
fn panel_glass(merged: &Value) -> Outcome<Json> {
    let deco = section(merged, "desktop.hyprland.config.decoration");
    let shadow = sub(deco, "shadow");
    let glass = section(merged, "desktop.hyprland.hyprglass");
    let config = sub(glass, "config");
    let preset = sub(
        sub(glass, "presets"),
        &string(config, "default_preset", "mios"),
    );
    let look = sub(preset, &string(config, "default_theme", "dark"));
    let colours = section(merged, "colors");
    let colour = |key: &str, other: &str| {
        let named = look
            .get(key)
            .and_then(Value::as_str)
            .and_then(|name| colours.get(name));
        named
            .or_else(|| colours.get(other))
            .map_or(Ok(Json::Null), json)
    };
    let size = need_float(sub(deco, "blur"), "size")?;
    let strength = need_float(preset, "blur_strength")?;
    let passes = need_float(preset, "blur_iterations")?;
    if passes < 0.0 {
        return Err("mios-nanokvm-render: blur_iterations must not be negative".into());
    }
    let spread = SHADOW_SPREAD * need_float(shadow, "range")?;
    Ok(dict([
        ("rounding_px", num(need_float(deco, "rounding")?)),
        ("blur_size_px", num(size)),
        ("blur_strength", num(strength)),
        ("blur_iterations", num(passes)),
        ("blur_px", num(round6(4.0 * strength * passes.sqrt()))),
        ("page_blur_px", num(size * passes)),
        ("tint_color", colour("palette_tint", "bg")?),
        (
            "tint_pct",
            num(round6(100.0 * float(look, "tint_alpha", 0.0)?)),
        ),
        ("bevel_color", colour("palette_bevel", "fg")?),
        num_row(look, "bevel_alpha", 1.0)?,
        (
            "shadow_color",
            s(hypr_colour(need(shadow, "color_inactive")?)),
        ),
        ("shadow_spread_px", num(round6(spread))),
        ("shadow_blur_px", num(round6(2.0 * spread))),
        ("bevel_size_px", num(need_float(preset, "bevel_size")?)),
        ("bevel_strength", num(need_float(preset, "bevel_strength")?)),
        ("bevel_shadow", num(need_float(preset, "bevel_shadow")?)),
        num_row(preset, "bevel_angle", 0.0)?,
        num_row(preset, "specular_angle", 0.0)?,
        num_row(config, "edge_pass", 0.0)?,
    ]))
}

/// The colours the panel is drawn with.
fn theme_colours(merged: &Value) -> &Table {
    let named = string(section(merged, "nanokvm.ai_mode"), "theme", "colors");
    section(merged, &named)
}

/// The frame glow while the agent holds input; width and period default to the captured-dock glow.
fn agent_glow(merged: &Value) -> Outcome<Json> {
    let glow = section(merged, "nanokvm.ai_mode.agent_glow");
    let dock = section(merged, "desktop.dock.capture.border_glow");
    let colours = theme_colours(merged);
    let palette = match glow.get("palette") {
        Some(_) => strings(glow, "palette")?,
        None => vec!["cursor".into(), "accent".into()],
    };
    let mut stops = Vec::new();
    for key in palette {
        let colour = colours.get(&key).map_or_else(|| key.clone(), text);
        if !colour.starts_with('#') || ![7, 9].contains(&colour.chars().count()) {
            return Err(format!("[nanokvm.ai_mode.agent_glow].palette: '{key}' is not a [colors] key or #hex colour").into());
        }
        stops.push(colour);
    }
    if stops.len() < 2 {
        return Err("[nanokvm.ai_mode.agent_glow].palette needs at least two colours".into());
    }
    let width = float(glow, "width_px", float(dock, "width_px", 4.0)?)?;
    let period = int(glow, "period_ms", int(dock, "period_ms", 2400)?)?;
    if width <= 0.0 || period < 100 {
        return Err(
            "[nanokvm.ai_mode.agent_glow] width_px must be > 0 and period_ms >= 100".into(),
        );
    }
    let bloom = float(glow, "bloom_px", 0.0)?;
    let shadow = int(glow, "shadow_alpha_pct", 28)?;
    if !(0..=35).contains(&shadow) {
        return Err("[nanokvm.ai_mode.agent_glow] shadow_alpha_pct must be 0..35".into());
    }
    Ok(dict([
        flag_row(glow, "enabled", true),
        ("colors", list(stops)),
        ("width_px", num(width)),
        ("period_ms", Json::Int(period)),
        (
            "bloom_px",
            num(if bloom == 0.0 { 6.0 * width } else { bloom }),
        ),
        ("shadow_alpha_pct", Json::Int(shadow)),
        int_row(glow, "paused_alpha_pct", 45)?,
    ]))
}

/// The panel's geometry, glass and motion from the same values every Hyprland window and shell surface uses.
fn ui_tokens(merged: &Value, status: &Json) -> Outcome<Json> {
    let (shell, font) = (
        section(merged, "theme.shell"),
        section(merged, "theme.font"),
    );
    let deco = section(merged, "desktop.hyprland.config.decoration");
    let (blur, shadow) = (sub(deco, "blur"), sub(deco, "shadow"));
    let placement = section(merged, "desktop.hyprland.placement");
    let layout = section(merged, "nanokvm.ai_mode.layout");
    let radius = float(deco, "rounding", 28.0)?;
    let bar = need_float(shell, "top_height_px")?;
    let inset = need_float(shell, "inset_px")?;
    let gap = need_float(shell, "edge_margin_px")?;
    let power = need_float(shell, "corner_power")?;
    if bar < 2.0 * inset + 2.0 || !(2.0..=10.0).contains(&power) {
        return Err("[theme.shell] inset_px / corner_power out of range (design language)".into());
    }
    let frost = float(blur, "size", 10.0)? * float(blur, "passes", 1.0)? / 2.0;
    let frost = if flag(blur, "enabled", true) {
        frost
    } else {
        0.0
    };
    let drop = float(shadow, "range", 0.0)?;
    let drop = if flag(shadow, "enabled", true) {
        drop
    } else {
        0.0
    };
    let states = json(&Value::Table(sub(shell, "glass_states").clone()))?;
    let portal = section(merged, "desktop.portal.gecko.layout");
    let panes = match layout.get("panes") {
        Some(_) => strings(layout, "panes")?,
        None => vec!["chat".into(), "controls".into()],
    };
    let aspect = float(placement, "aspect", 1.414)?;
    if aspect == 0.0 {
        return Err("mios-nanokvm-render: [desktop.hyprland.placement].aspect is 0".into());
    }
    let snap_halves = flag(section(merged, "os_control"), "region_snap_halves", true);
    let design = dict([
        ("bar_px", num(bar)),
        ("inset_px", num(inset)),
        ("gap_px", num(gap)),
        ("control_px", num(bar - 2.0 * inset)),
        ("radius_px", num(radius)),
        ("panel_radius_px", num(radius.min(bar / 2.0 + inset))),
        ("panel_pad_px", num(inset.max(radius - bar / 2.0))),
        ("hairline_px", Json::Int(1)),
        ("corner_power", Json::Float(power)),
    ]);
    let glass = dict([
        int_row(shell, "fill_opacity_pct", 22)?,
        int_row(shell, "outline_opacity_pct", 14)?,
        ("states", states),
        ("blur_px", num(frost)),
        ("saturate", num(1.0 + float(blur, "vibrancy", 0.0)?)),
        num_row(blur, "brightness", 1.0)?,
        num_row(blur, "contrast", 1.0)?,
        ("shadow_px", num(drop)),
        num_row(deco, "inactive_opacity", 1.0)?,
        int_row(shell, "hover_opacity_pct", 50)?,
        int_row(shell, "selection_opacity_pct", 65)?,
        int_row(section(merged, "desktop.portal"), "surface_opacity_pct", 55)?,
    ]);
    let title = dict([
        text_row(font, "family", "monospace")?,
        ("size_px", num(float(font, "size", 12.0)?)),
        (
            "title_step_px",
            num(float(shell, "title_font_step_px", 4.0)?),
        ),
    ]);
    let panel = dict([
        text_row(layout, "background", "desktop")?,
        ("panes", list(panes)),
        text_row(layout, "arrangement", "float")?,
        num_row(layout, "split_ratio", 1.0 / aspect)?,
        num_row(layout, "min_pane_px", 10.0 * bar)?,
        num_row(layout, "snap_px", 2.0 * gap)?,
        int_row(layout, "preview_interval_ms", 1000)?,
        int_row(layout, "screenshot_quality", 60)?,
        ("snap_halves", Json::Bool(snap_halves)),
    ]);
    let mut out = vec![
        ("design", design),
        ("glass", glass),
        ("panel_glass", panel_glass(merged)?),
        ("font", title),
        ("motion", motion_tokens(merged)?),
        ("agent_glow", agent_glow(merged)?),
        ("placement", picked(placement, PLACEMENT_KEYS)?),
        ("portal_layout", picked(portal, PORTAL_LAYOUT_KEYS)?),
        ("layout", panel),
    ];
    if let Some(url) = portal_glass_url(merged, status)? {
        out.push(("portal_glass_css", s(url)));
    }
    Ok(dict(out))
}

/// An effort table with exactly the four efforts, each above 0.
fn tiers(mode: &Table, key: &str, whole: bool) -> Outcome<Option<Json>> {
    let Some(value) = mode.get(key) else {
        return Ok(None);
    };
    let refused = || {
        format!(
            "mios-nanokvm-render: [nanokvm.ai_mode].{key} needs exactly {}, each above 0",
            EFFORTS.join(", ")
        )
    };
    let table = value
        .as_table()
        .filter(|table| table.len() == EFFORTS.len())
        .ok_or_else(refused)?;
    let mut out = Vec::new();
    for effort in EFFORTS {
        let value = table.get(effort).ok_or_else(refused)?;
        let (shown, above) = if whole {
            let number = to_int(key, value)?;
            (Json::Int(number), number > 0)
        } else {
            let number = to_float(key, value)?;
            (Json::Float(number), number > 0.0)
        };
        if !above {
            return Err(refused().into());
        }
        out.push((effort, shown));
    }
    Ok(Some(dict(out)))
}

fn render(merged: &Value, status: &Json) -> Outcome<Json> {
    let (mode, ai) = (section(merged, "nanokvm.ai_mode"), section(merged, "ai"));
    let colours = theme_colours(merged);
    let model =
        |own: &str, shared: &str| set(mode, own).map_or_else(|| json_or(ai, shared, ""), json);
    let mut out = vec![
        (
            "_generated_by",
            s("mios-nanokvm-render from mios.toml [nanokvm.ai_mode]; do not edit on the device"),
        ),
        text_row(mode, "title", "MiOS AI Mode")?,
        int_row(mode, "port", 5000)?,
        flag_row(mode, "auth", true),
        ("endpoints", endpoints(merged, status)?),
        (
            "vision_model",
            model("vision_model", "vision_grounding_model")?,
        ),
        ("chat_model", model("chat_model", "agent_model")?),
        int_row(mode, "img_keep_n", 3)?,
        int_row(mode, "max_rounds", 20)?,
        flag_row(mode, "vision_fallback_allowed", false),
    ];
    for (key, known) in [("access", &ACCESS[..]), ("effort", &EFFORTS[..])] {
        if let Some(value) = mode
            .get(key)
            .and_then(Value::as_str)
            .filter(|v| known.contains(v))
        {
            out.push((key, s(value)));
        }
    }
    for (key, whole) in [("effort_round_scale", false), ("ask_tool_rounds", true)] {
        out.extend(tiers(mode, key, whole)?.map(|table| (key, table)));
    }
    out.extend([
        ("theme", picked(colours, THEME_KEYS)?),
        ("ui", ui_tokens(merged, status)?),
        ("portal", portal_links(merged, status)?),
        ("terminal", terminal(merged, status)?),
        ("mcp_servers", mcp_servers(merged, status)?),
        text_row(ai, "api_key", "")?,
    ]);
    Ok(dict(out))
}

fn read_status(path: Option<&str>) -> Outcome<Json> {
    let text = match path.filter(|path| !path.is_empty()) {
        Some(path) => std::fs::read_to_string(path).map_err(|why| format!("{path}: {why}"))?,
        None => {
            let done = support::run(&["tailscale", "status", "--json"], None, None)
                .map_err(|why| format!("mios-nanokvm-render: tailscale: {why}"))?;
            if done.code != 0 {
                let why = String::from_utf8_lossy(&done.stderr);
                return Err(format!(
                    "mios-nanokvm-render: tailscale status exited {}: {}",
                    done.code,
                    why.trim()
                )
                .into());
            }
            String::from_utf8(done.stdout)?
        }
    };
    match Json::parse(&text)? {
        status @ Json::Dict(_) => Ok(status),
        _ => Err("mios-nanokvm-render: the tailnet status is not a JSON object".into()),
    }
}

/// The ssh arguments that install the config on each device. The config itself holds a key, so it only goes over stdin.
fn ssh_calls(merged: &Value, status: &Json) -> Outcome<Vec<[String; 4]>> {
    let kvm = section(merged, "nanokvm");
    let peers = peers(status);
    let path = string(kvm, "config_path", "/etc/mios/nanokvm-ai.json");
    let service = string(section(merged, "nanokvm.ai_mode"), "service", "cua.service");
    let user = string(kvm, "ssh_user", "root");
    let remote = format!(
        "python3 -c {} {} && systemctl restart {}",
        shlex_quote(INSTALL),
        shlex_quote(&path),
        shlex_quote(&service)
    );
    let call = |host: String| {
        let known = peers.iter().rev().find(|peer| peer.name == host);
        let address = known.map_or(host.as_str(), |peer| peer.ip);
        let target = format!("{user}@{address}");
        ["-o".into(), "BatchMode=yes".into(), target, remote.clone()]
    };
    Ok(strings(kvm, "devices")?.into_iter().map(call).collect())
}

/// Install the config on every device; the first failing ssh status is the result.
fn push(merged: &Value, config: &Json, status: &Json) -> Outcome<i32> {
    use std::os::unix::process::ExitStatusExt;
    let body = config.dumps(false, true);
    let mut first = 0;
    for call in ssh_calls(merged, status)? {
        let mut ssh = Command::new("ssh")
            .args(call)
            .stdin(Stdio::piped())
            .spawn()
            .map_err(|why| format!("mios-nanokvm-render: ssh: {why}"))?;
        if let Some(mut pipe) = ssh.stdin.take() {
            // An ssh that ended early reports through its exit status.
            let _ = pipe.write_all(body.as_bytes());
        }
        let ended = ssh.wait()?;
        if first == 0 {
            first = ended.code().unwrap_or_else(|| -ended.signal().unwrap_or(1));
        }
    }
    Ok(first)
}

fn option<'a>(args: &'a [String], name: &str) -> Outcome<Option<&'a str>> {
    let Some(place) = args.iter().position(|arg| arg == name) else {
        return Ok(None);
    };
    let value = args
        .get(place + 1)
        .ok_or_else(|| format!("mios-nanokvm-render: {name} needs a file"))?;
    Ok(Some(value))
}

fn work(args: &[String]) -> Outcome<i32> {
    let merged = support::config()?;
    let mut stdout = std::io::stdout();
    if !flag(section(&merged, "nanokvm"), "enabled", false) {
        writeln!(stdout, "[nanokvm].enabled is false; nothing to render")?;
        return Ok(0);
    }
    let status = read_status(option(args, "--status")?)?;
    let config = render(&merged, &status)?;
    if args.iter().any(|arg| arg == "--push") {
        return push(&merged, &config, &status);
    }
    let text = config.pretty(2, false, true) + "\n";
    match option(args, "--out")?.filter(|path| !path.is_empty()) {
        Some(path) => std::fs::write(path, text).map_err(|why| format!("{path}: {why}"))?,
        None => stdout.write_all(text.as_bytes())?,
    }
    Ok(0)
}

fn main(args: &[String]) -> i32 {
    if let Some(code) = support::standard_flags("mios-nanokvm-render", DOC, args) {
        return code;
    }
    work(args).unwrap_or_else(|why| {
        let _ = writeln!(std::io::stderr(), "{why}");
        1
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const SSOT: &str = r##"
[ports]
agent_pipe = 8700
[ai]
agent_model = "chat"
api_key = "k\u00e9y"
[colors]
bg = "#000001"
fg = "#000002"
cursor = "#000003"
[tailscale.ai_lanes]
hosts = "mios-[!n]*"
[terminal.sessions]
ssh_port = 8100
[theme.shell]
top_height_px = 28
inset_px = 6
edge_margin_px = 8
corner_power = 2
[desktop.hyprland]
curves = [{ name = "z", points = [[0, 0.1], [1, 2.5]] }]
animations = [{ leaf = "windowsIn", speed = 4.525, bezier = "z", style = "popin 87%" }]
[desktop.hyprland.config.decoration]
rounding = 28
blur = { size = 10, passes = 3 }
shadow = { range = 36, color_inactive = "rgba(0A0A0A33)" }
[desktop.hyprland.hyprglass.presets.mios]
blur_strength = 0.25
blur_iterations = 2
bevel_size = 10
bevel_strength = 0.12
bevel_shadow = 0.12
dark = { palette_tint = "cursor", tint_alpha = 0.07 }
[nanokvm]
enabled = true
[nanokvm.ai_mode]
endpoints = ["svc:ai", "agent_pipe"]
lane_tags = ["tag:blade-less", "tag:mios-blade"]
access = "root"
effort = "high"
effort_round_scale = { max = 5, high = 2.5, medium = 1, low = 0.5 }
portal_glass = "svc:portal/glass.css"
[nanokvm.ai_mode.agent_glow]
palette = ["cursor", "#00ff00"]
[nanokvm.ai_mode.terminal]
enabled = true
[nanokvm.ai_mode.mcp]
servers = ["m"]
m = { address = "svc:ai/x" }
"##;
    const STATUS: &str = r##"{"MagicDNSSuffix":"t.net.","Self":{"HostName":"mios-a","TailscaleIPs":["fd::1","100.64.0.9"],"Tags":["tag:blade-less"]},"Peer":{"1":{"HostName":"mios-b","TailscaleIPs":["100.64.0.2"],"Tags":["tag:mios-blade"]},"2":{"HostName":"mios-c","TailscaleIPs":["100.64.0.3"],"Online":false,"Tags":["tag:mios-blade"]},"3":{"HostName":"mios-nano","TailscaleIPs":["100.64.0.4"],"Tags":["tag:mios-blade"]},"4":{"HostName":"mios-d","TailscaleIPs":["100.64.0.5"],"Tags":null}}}"##;
    /// What the Python printed for SSOT and STATUS.
    const RENDERED: &str = r##"{"_generated_by": "mios-nanokvm-render from mios.toml [nanokvm.ai_mode]; do not edit on the device", "title": "MiOS AI Mode", "port": 5000, "auth": true, "endpoints": ["https://ai.t.net/v1", "http://100.64.0.2:8700/v1", "http://100.64.0.9:8700/v1"], "vision_model": "", "chat_model": "chat", "img_keep_n": 3, "max_rounds": 20, "vision_fallback_allowed": false, "effort": "high", "effort_round_scale": {"low": 0.5, "medium": 1.0, "high": 2.5, "max": 5.0}, "theme": {"bg": "#000001", "fg": "#000002", "cursor": "#000003"}, "ui": {"design": {"bar_px": 28, "inset_px": 6, "gap_px": 8, "control_px": 16, "radius_px": 28, "panel_radius_px": 20, "panel_pad_px": 14, "hairline_px": 1, "corner_power": 2.0}, "glass": {"fill_opacity_pct": 22, "outline_opacity_pct": 14, "states": {}, "blur_px": 15, "saturate": 1, "brightness": 1, "contrast": 1, "shadow_px": 36, "inactive_opacity": 1, "hover_opacity_pct": 50, "selection_opacity_pct": 65, "surface_opacity_pct": 55}, "panel_glass": {"rounding_px": 28, "blur_size_px": 10, "blur_strength": 0.25, "blur_iterations": 2, "blur_px": 1.414214, "page_blur_px": 20, "tint_color": "#000003", "tint_pct": 7, "bevel_color": "#000002", "bevel_alpha": 1, "shadow_color": "#0A0A0A33", "shadow_spread_px": 10.08, "shadow_blur_px": 20.16, "bevel_size_px": 10, "bevel_strength": 0.12, "bevel_shadow": 0.12, "bevel_angle": 0, "specular_angle": 0, "edge_pass": 0}, "font": {"family": "monospace", "size_px": 12, "title_step_px": 4}, "motion": {"popup_ms": 200, "open": {"ms": 453, "bezier": [0, 0.1, 1, 2.5], "style": "popin", "scale_from": 0.87}}, "agent_glow": {"enabled": true, "colors": ["#000003", "#00ff00"], "width_px": 4, "period_ms": 2400, "bloom_px": 24, "shadow_alpha_pct": 28, "paused_alpha_pct": 45}, "placement": {}, "portal_layout": {}, "layout": {"background": "desktop", "panes": ["chat", "controls"], "arrangement": "float", "split_ratio": 0.7072135785007072, "min_pane_px": 280, "snap_px": 16, "preview_interval_ms": 1000, "screenshot_quality": 60, "snap_halves": true}, "portal_glass_css": "https://portal.t.net/glass.css"}, "portal": [{"host": "mios-b", "url": "http://100.64.0.2:8700/"}, {"host": "mios-a", "url": "http://100.64.0.9:8700/"}], "terminal": {"enabled": true, "nodes": [{"host": "mios-b", "address": "100.64.0.2"}, {"host": "mios-a", "address": "100.64.0.9"}], "user": "", "port": 8100, "command": [], "identity": "", "known_hosts": "", "host_key_policy": "yes", "connect_timeout_s": 5}, "mcp_servers": [{"name": "m", "url": "https://ai.t.net/x", "auth": "portal", "note": ""}], "api_key": "k\u00e9y"}"##;

    #[test]
    fn the_config_is_rendered_and_pushed_or_refused() {
        let status = Json::parse(STATUS).unwrap();
        let rendered = |ssot: &str| render(&ssot.parse().unwrap(), &status);
        assert_eq!(rendered(SSOT).unwrap().dumps(false, true), RENDERED);

        // Without a tailnet view the named services are left out.
        let config = render(&SSOT.parse().unwrap(), &Json::parse("{}").unwrap()).unwrap();
        for key in ["endpoints", "portal", "mcp_servers"] {
            assert_eq!(config.get(key), Some(&Json::List(Vec::new())), "{key}");
        }
        assert!(config.get("ui").unwrap().get("portal_glass_css").is_none());

        #[rustfmt::skip]
        let refused = [
            (r#""svc:ai", "#, r#""nope", "#, "'nope', which is not a [ports] key"),
            ("low = 0.5", "low = 0", "effort_round_scale needs exactly"),
            ("svc:portal/glass.css", "http://x", "portal_glass must be"),
            ("svc:ai/x", "http://x", "[nanokvm.ai_mode.mcp.m].address"),
            (r#"["m"]"#, r#"["ghost"]"#, "names 'ghost'"),
            ("#00ff00", "nah", "'nah' is not a [colors] key"),
            ("ssh_port = 8100", "", "ssh_port is unset"),
            ("corner_power = 2", "corner_power = 1", "corner_power out of range"),
            ("inset_px = 6", "", "no inset_px"),
            ("ssh_port = 8100", r#"ssh_port = "8.5""#, "not a whole number"),
            ("[[0, 0.1], [1, 2.5]]", "[[0, 0.1, 1], [2.5]]", "two points"),
            (r#"leaf = "windowsIn", "#, "", "needs a leaf"),
            (r#"["tag:blade-less", "tag:mios-blade"]"#, r#""x""#, "lane_tags must be a list"),
        ];
        for (from, to, named) in refused {
            assert!(SSOT.contains(from), "{from}");
            let why = rendered(&SSOT.replace(from, to)).unwrap_err().to_string();
            assert!(why.contains(named), "{from} -> {to}: {why}");
        }

        // A push quotes the command and keeps the key out of it.
        let ssot = SSOT.replace(
            "[nanokvm]\n",
            "[nanokvm]\ndevices = [\"mios-c\", \"kvm.example\"]\nssh_user = \"u\"\nconfig_path = \"/etc/a b\"\n",
        );
        let calls = ssh_calls(&ssot.parse().unwrap(), &status).unwrap();
        let targets: Vec<_> = calls.iter().map(|call| call[2].as_str()).collect();
        assert_eq!(targets, ["u@100.64.0.3", "u@kvm.example"]);
        for call in &calls {
            assert_eq!(call[..2], ["-o", "BatchMode=yes"]);
            assert!(call[3].starts_with("python3 -c '\nimport json"));
            assert!(call[3].ends_with("' '/etc/a b' && systemctl restart cua.service"));
            assert!(!call.concat().contains("k\u{e9}y"));
        }
    }

    /// The shipped settings: the panel must look like every MiOS window and reach only what the tailnet offers.
    #[test]
    fn the_shipped_settings_give_the_desktop_look_and_the_lane_hosts() {
        const TAILNET: &str = r#"{"MagicDNSSuffix":"example.ts.net.",
"Self":{"HostName":"mios-cloud-x","TailscaleIPs":["100.70.0.1"],"Online":true,"Tags":["tag:mios-cloud"]},"Peer":{
"a":{"HostName":"mios-x570","TailscaleIPs":["100.64.0.2"],"Online":true,"Tags":["tag:mios-dev"]},
"b":{"HostName":"mios-b550","TailscaleIPs":["100.64.0.3"],"Online":true,"Tags":["tag:mios-blade"]},
"c":{"HostName":"mios-x870e","TailscaleIPs":["100.64.0.4"],"Online":false,"Tags":["tag:mios-blade"]},
"d":{"HostName":"mios-nanokvm-pro","TailscaleIPs":["100.64.0.5"],"Online":true,"Tags":[]}}}"#;
        let toml = concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../../usr/share/mios/mios.toml"
        );
        let shipped: Value = std::fs::read_to_string(toml).unwrap().parse().unwrap();
        let rendered = |changes: &str, status: &str| {
            let mut data = shipped.clone();
            mios_resolver::merge::deep_merge(&mut data, changes.parse().unwrap());
            let config = render(&data, &Json::parse(status).unwrap());
            let read = |config: Json| serde_json::from_str(&config.dumps(false, true)).unwrap();
            config.map(read).map_err(|e| e.to_string())
        };
        let config: serde_json::Value = rendered("", TAILNET).unwrap();
        let set = |path: &str| at(&shipped, path).unwrap_or_else(|| panic!("no {path}"));
        let n = |path: &str| to_float(path, set(path)).unwrap();
        let mios = |key: &str| n(&format!("desktop.hyprland.hyprglass.presets.mios.{key}"));
        let deco = |key: &str| n(&format!("desktop.hyprland.config.decoration.{key}"));
        let shell = |key: &str| n(&format!("theme.shell.{key}"));
        let dock = |key: &str| n(&format!("desktop.dock.capture.border_glow.{key}"));

        let theme = set("desktop.hyprland.hyprglass.config.default_theme");
        let look = format!("desktop.hyprland.hyprglass.presets.mios.{}", text(theme));
        let (bar, inset, gap) = (
            shell("top_height_px"),
            shell("inset_px"),
            shell("edge_margin_px"),
        );
        #[rustfmt::skip]
        let numbers = [
            ("design/bar_px", bar),
            ("design/inset_px", inset),
            ("design/gap_px", gap),
            ("design/control_px", bar - 2.0 * inset),
            ("design/radius_px", deco("rounding")),
            ("design/panel_radius_px", deco("rounding").min(bar / 2.0 + inset)),
            ("design/panel_pad_px", inset.max(deco("rounding") - bar / 2.0)),
            ("design/corner_power", shell("corner_power")),
            ("layout/snap_px", 2.0 * gap),
            ("layout/min_pane_px", 10.0 * bar),
            ("panel_glass/rounding_px", deco("rounding")),
            ("panel_glass/blur_px", 4.0 * mios("blur_strength") * mios("blur_iterations").sqrt()),
            ("panel_glass/page_blur_px", deco("blur.size") * mios("blur_iterations")),
            ("panel_glass/tint_pct", 100.0 * n(&format!("{look}.tint_alpha"))),
            ("panel_glass/bevel_alpha", n(&format!("{look}.bevel_alpha"))),
            ("panel_glass/shadow_spread_px", 0.28 * deco("shadow.range")),
            ("panel_glass/shadow_blur_px", 0.56 * deco("shadow.range")),
            ("panel_glass/bevel_size_px", mios("bevel_size")),
            ("panel_glass/bevel_strength", mios("bevel_strength")),
            ("panel_glass/bevel_shadow", mios("bevel_shadow")),
            ("panel_glass/bevel_angle", mios("bevel_angle")),
            ("panel_glass/specular_angle", mios("specular_angle")),
            ("panel_glass/edge_pass", n("desktop.hyprland.hyprglass.config.edge_pass")),
            ("placement/max_height_ratio", n("desktop.hyprland.placement.max_height_ratio")),
            ("agent_glow/width_px", dock("width_px")),
            ("agent_glow/period_ms", dock("period_ms")),
            ("agent_glow/bloom_px", 6.0 * dock("width_px")),
        ];
        for (path, want) in numbers {
            let have = config["ui"].pointer(&format!("/{path}"));
            let have = have.and_then(serde_json::Value::as_f64).unwrap();
            assert!((have - want).abs() < 1e-6, "{path}: {have}, not {want}");
        }

        let same = |have: &serde_json::Value, path: &str| {
            assert_eq!(*have, serde_json::to_value(set(path)).unwrap(), "{path}");
        };
        let glass = &config["ui"]["panel_glass"];
        for (key, role) in [
            ("tint_color", "palette_tint"),
            ("bevel_color", "palette_bevel"),
        ] {
            let colour = text(set(&format!("{look}.{role}")));
            same(&glass[key], &format!("colors.{colour}"));
        }
        let shadow = text(set(
            "desktop.hyprland.config.decoration.shadow.color_inactive",
        ));
        assert_eq!(
            format!("rgba({})", &glass["shadow_color"].as_str().unwrap()[1..]),
            shadow
        );
        assert_eq!(shadow.len(), "rgba(RRGGBBAA)".len());
        assert!(config["theme"]["bg"].is_string());
        for (key, colour) in config["theme"].as_object().unwrap() {
            same(colour, &format!("colors.{key}"));
        }
        let glow = &config["ui"]["agent_glow"];
        assert_eq!(glow["enabled"], true);
        let stops = strings(section(&shipped, "nanokvm.ai_mode.agent_glow"), "palette").unwrap();
        assert_eq!(glow["colors"].as_array().unwrap().len(), stops.len());
        for (i, key) in stops.iter().enumerate() {
            same(&glow["colors"][i], &format!("colors.{key}"));
        }
        for key in ["access", "effort", "ask_tool_rounds", "effort_round_scale"] {
            same(&config[key], &format!("nanokvm.ai_mode.{key}"));
        }
        // The viewer lays out its terminal and fill mode as the Portal browser does, and gets no other key of it.
        let layout = &config["ui"]["portal_layout"];
        for key in "term_enabled term_share term_min_height_px fill_mode_default panel_resizable"
            .split_whitespace()
        {
            same(&layout[key], &format!("desktop.portal.gecko.layout.{key}"));
        }
        assert!(layout.get("fill_key").is_none() && layout.get("term_port_key").is_none());

        // Blades first; no cloud node, offline node or the KVM itself.
        let endpoints = config["endpoints"].to_string();
        assert!(endpoints.starts_with(r#"["https://ai.example.ts.net/v1","http://100.64.0.3:"#));
        for absent in ["100.64.0.4", "100.64.0.5", "100.70.0.1"] {
            assert!(!endpoints.contains(absent), "{endpoints}");
        }
        let css = "https://portal.example.ts.net/portal/glass.css";
        assert_eq!(config["ui"]["portal_glass_css"], css);
        let servers: Vec<_> = config["mcp_servers"].as_array().unwrap().iter().collect();
        let servers: Vec<_> = servers
            .iter()
            .map(|s| ["name", "url", "auth"].map(|key| s[key].as_str().unwrap()))
            .collect();
        let gateway = "https://ai.example.ts.net/mcp";
        let computer = format!("{gateway}/computer");
        assert_eq!(servers[0], ["mios", gateway, "portal"]);
        assert_eq!(servers[1][..2], ["computer", &*computer]);
        let hosts = |config: &serde_json::Value| -> Vec<String> {
            let nodes = config["terminal"]["nodes"].as_array().unwrap();
            let named = |n: &serde_json::Value| format!("{} {}", n["host"], n["address"]);
            nodes.iter().map(|n| named(n).replace('"', "")).collect()
        };
        // X570's MiOS-DEV has no mesh sshd for the KVM's account yet.
        assert_eq!(hosts(&config), ["mios-b550 100.64.0.3"]);
        let terminal = &config["terminal"];
        same(&terminal["port"], "terminal.sessions.ssh_port");
        assert_eq!(terminal["enabled"], true);
        assert_eq!(
            terminal["command"],
            serde_json::json!(["/usr/libexec/mios/mios-terminal"])
        );
        assert!(!terminal.to_string().contains("PRIVATE KEY"));

        // Changed settings change the result.
        let alone = rendered("", r#"{"MagicDNSSuffix":"example.ts.net","Peer":{}}"#).unwrap();
        assert!(!alone["endpoints"].to_string().contains("http://"));
        let any = rendered("nanokvm.ai_mode.terminal.nodes = []", TAILNET).unwrap();
        assert_eq!(
            hosts(&any),
            ["mios-b550 100.64.0.3", "mios-x570 100.64.0.2"]
        );
        let changes = r##"
colors.cursor = "#00FF00"
desktop.dock.capture.border_glow.period_ms = 900
desktop.hyprland.hyprglass.presets.mios.blur_strength = 0.5
desktop.hyprland.config.decoration.shadow.color_inactive = "rgba(11223344)"
nanokvm.ai_mode.access = "root"
nanokvm.ai_mode.terminal.enabled = false
"##;
        let changed = rendered(changes, TAILNET).unwrap();
        let ui = &changed["ui"];
        assert_eq!(ui["agent_glow"]["colors"][0], "#00FF00");
        assert_eq!(ui["agent_glow"]["period_ms"], 900);
        let blur = 2.0 * mios("blur_iterations").sqrt();
        assert!((ui["panel_glass"]["blur_px"].as_f64().unwrap() - blur).abs() < 1e-6);
        assert_eq!(ui["panel_glass"]["shadow_color"], "#11223344");
        assert!(changed.get("access").is_none());
        // "off", not "": a higher settings layer cannot clear a value.
        let plain = rendered("nanokvm.ai_mode.portal_glass = 'off'", TAILNET).unwrap();
        assert!(plain["ui"].get("portal_glass_css").is_none());
        assert_eq!(changed["terminal"], serde_json::json!({"enabled": false}));
        for (changes, why) in [
            ("terminal.host_key_policy = 'no'", "host_key_policy"),
            ("ask_tool_rounds = { low = 6, high = 0 }", "ask_tool_rounds"),
        ] {
            let refused = rendered(&format!("[nanokvm.ai_mode]\n{changes}"), TAILNET);
            assert!(refused.unwrap_err().contains(why), "{changes}");
        }
    }

    #[test]
    fn host_patterns_match_as_the_python_did() {
        for (glob, name, hit) in [
            ("mios-*", "mios-b550", true),
            ("mios-*", "MIOS-b550", false),
            ("mios-?", "mios-ab", false),
            ("m[!a-c]x.", "mdx.", true),
            ("m[!a-c]x.", "mbx.", false),
            ("m[]]", "m]", true),
            ("m[", "m[", true),
            ("m-[éa]", "m-é", true),
            ("m-[!é]", "m-é", false),
            ("m[z-a]", "mz", false),
            ("m[!z-a]", "mz", true),
            ("m[a--]", "mb", false),
        ] {
            let pattern = host_pattern(glob).unwrap();
            assert_eq!(pattern.is_match(name), hit, "{glob} {name}");
        }
    }
}
