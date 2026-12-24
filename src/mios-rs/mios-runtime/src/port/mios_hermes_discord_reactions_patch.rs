// AI-hint: Hermes integration helpers: adds staged progress reactions to the installed chat gateway source, and projects the MiOS skin and MCP server into Hermes homes.
// AI-related: usr/libexec/mios/mios-hermes-discord-reactions-patch, usr/libexec/mios/mios-hermes-surface.py, usr/libexec/mios/mios-hermes-soul-sync, usr/lib/systemd/system/hermes-worker.service
use crate::support::{self, at, Json, Outcome};
use std::{
    fs,
    io::Write,
    ops::Range,
    os::unix::fs::{fchown, MetadataExt, OpenOptionsExt},
    path::Path,
};

pub const TOOLS: &[crate::Tool] = &[
    ("mios-hermes-discord-reactions-patch", reactions_main),
    ("mios-hermes-surface.py", surface_main),
];

const MARKER: &str = "# MiOS-patch: progressive thinking reactions";
const NEW_BLOCK: &str = r##"    # MiOS-patch: progressive thinking reactions

    _MIOS_PHASE_EMOJIS = ("📡", "🧠", "🛠️", "⏳", "👀")
    _MIOS_PHASE_TIMERS = (
        (2.0,  "🧠"),
        (8.0,  "🛠️"),
        (20.0, "⏳"),
    )

    async def _react_progression(self, message: "Any") -> None:
        """Add emojis on a timer to show the agent is still working.
        Cancelled by on_processing_complete when the run finishes."""
        import asyncio as _asyncio
        try:
            for delay, emoji in self._MIOS_PHASE_TIMERS:
                await _asyncio.sleep(delay)
                await self._add_reaction(message, emoji)
        except _asyncio.CancelledError:
            pass

    async def on_processing_start(self, event: "MessageEvent") -> None:
        """Add the initial 📡 received reaction + spawn the progression."""
        if not self._reactions_enabled():
            return
        message = event.raw_message
        if not hasattr(message, "add_reaction"):
            return
        await self._add_reaction(message, "📡")
        import asyncio as _asyncio
        if not hasattr(self, "_mios_processing_tasks"):
            self._mios_processing_tasks = {}
        mid = getattr(message, "id", None)
        if mid is not None:
            t = _asyncio.create_task(self._react_progression(message))
            self._mios_processing_tasks[mid] = t

    async def on_processing_complete(self, event: "MessageEvent", outcome: "ProcessingOutcome") -> None:
        """Cancel the progression task + clear phase emojis + add final."""
        if not self._reactions_enabled():
            return
        message = event.raw_message
        mid = getattr(message, "id", None)
        if mid is not None and hasattr(self, "_mios_processing_tasks"):
            t = self._mios_processing_tasks.pop(mid, None)
            if t and not t.done():
                t.cancel()
        if hasattr(message, "remove_reaction"):
            for e in self._MIOS_PHASE_EMOJIS:
                await self._remove_reaction(message, e)
            if outcome == ProcessingOutcome.SUCCESS:
                await self._add_reaction(message, "✅")
            elif outcome == ProcessingOutcome.FAILURE:
                await self._add_reaction(message, "❌")

"##;
const PATCH_DOC: &str = "Patch the gateway source in place so a message being processed shows staged progress reactions.
A file that already carries the patch is left alone.

Usage: mios-hermes-discord-reactions-patch /path/to/discord.py";

fn reactions_main(args: &[String]) -> i32 {
    support::quiet_pipe();
    if let Some(code) =
        support::standard_flags("mios-hermes-discord-reactions-patch", PATCH_DOC, args)
    {
        return code;
    }
    let [path] = args else {
        eprintln!("usage: mios-hermes-discord-reactions-patch /path/to/discord.py");
        return 64;
    };
    if !Path::new(path).is_file() {
        eprintln!("discord-reactions-patch: file not found: {path}");
        return 1;
    }
    match patch_file(path) {
        Ok(Some(done)) => {
            println!("discord-reactions-patch: {done}");
            0
        }
        Ok(None) => {
            eprintln!(
                "discord-reactions-patch: target block (on_processing_start + _complete pair) \
                 not found. Upstream gateway/platforms/discord.py may have been refactored; \
                 the patch needs an updated locator."
            );
            2
        }
        Err(error) => {
            eprintln!("discord-reactions-patch: {path}: {error}");
            1
        }
    }
}

/// What was done, or None when the methods to replace are not there.
fn patch_file(path: &str) -> Outcome<Option<String>> {
    let src = fs::read_to_string(path)?
        .replace("\r\n", "\n")
        .replace('\r', "\n");
    if src.contains(MARKER) {
        return Ok(Some("already applied (marker present)".into()));
    }
    let lines: Vec<&str> = src.split_inclusive('\n').collect();
    let Some(block) = target_block(&lines) else {
        return Ok(None);
    };
    let new = [
        &lines[..block.start].concat(),
        NEW_BLOCK,
        &lines[block.end..].concat(),
    ]
    .concat();
    fs::write(path, &new)?;
    Ok(Some(format!(
        "applied (file went {} -> {} chars; replaced {} lines)",
        src.chars().count(),
        new.chars().count(),
        block.len()
    )))
}

/// The on_processing_start + on_processing_complete pair, up to the next method.
fn target_block(lines: &[&str]) -> Option<Range<usize>> {
    let start = lines
        .iter()
        .position(|l| l.starts_with("    async def on_processing_start("))?;
    let complete = (start + 1..lines.len().min(start + 50))
        .find(|i| lines[*i].starts_with("    async def on_processing_complete("))?;
    let end = (complete + 1..lines.len())
        .find(|i| lines[*i].starts_with("    async def ") || lines[*i].starts_with("    def "));
    Some(start..end.unwrap_or(lines.len()))
}

const SKIN: &str = "mios";
/// The MCP server the shipped Hermes config declares.
const SERVER: &str = "mios";
/// Skin role and the [colors] token that fills it.
const ROLES: &[(&str, &str)] = &[
    ("background", "bg"),
    ("banner_border", "primary_surface"),
    ("banner_title", "primary_surface"),
    ("banner_accent", "subtle"),
    ("banner_dim", "muted"),
    ("banner_text", "fg"),
    ("session_border", "muted"),
    ("ui_accent", "primary_surface"),
    ("ui_label", "subtle"),
    ("ui_ok", "success"),
    ("ui_error", "error"),
    ("ui_warn", "warning"),
    ("ui_tool", "primary_surface"),
    ("ui_thinking", "muted"),
    ("prompt", "fg"),
    ("input_rule", "primary_surface"),
    ("response_border", "primary_surface"),
    ("status_bar_bg", "bg"),
    ("status_bar_text", "fg"),
    ("status_bar_strong", "primary_surface"),
    ("status_bar_dim", "muted"),
    ("status_bar_good", "success"),
    ("status_bar_warn", "warning"),
    ("status_bar_bad", "error"),
    ("status_bar_critical", "error"),
    ("selection_bg", "canvas"),
    ("completion_menu_bg", "bg"),
    ("completion_menu_current_bg", "canvas"),
    ("completion_menu_meta_bg", "bg"),
    ("completion_menu_meta_current_bg", "canvas"),
];
const SURFACE_USAGE: &str =
    "usage: mios-hermes-surface.py [-h] [--owner OWNER] [--share SHARE] homes [homes ...]";

type Owner = (u32, Option<u32>);

fn surface_main(args: &[String]) -> i32 {
    support::quiet_pipe();
    let (mut homes, mut owner, mut share) = (Vec::new(), None, None);
    let mut rest = args.iter();
    while let Some(arg) = rest.next() {
        let (flag, inline) = match arg.split_once('=') {
            Some((flag, value)) => (flag, Some(value.to_owned())),
            None => (arg.as_str(), None),
        };
        let slot = match flag {
            "-h" | "--help" => {
                println!(
                    "{SURFACE_USAGE}\n\nProject the MiOS skin and MCP server into Hermes homes\n\n  \
                     homes          Hermes home directories (each holds config.yaml)\n  \
                     --owner OWNER  user:group to own what is written\n  \
                     --share SHARE  where [branding] paths resolve"
                );
                return 0;
            }
            "--" => {
                homes.extend(rest.by_ref().cloned());
                break;
            }
            "--owner" => &mut owner,
            "--share" => &mut share,
            _ if arg.len() > 1 && arg.starts_with('-') => {
                return usage(&format!("unrecognized arguments: {arg}"));
            }
            _ => {
                homes.push(arg.clone());
                continue;
            }
        };
        let is_flag = |arg: &&String| arg.len() > 1 && arg.starts_with('-');
        *slot = inline.or_else(|| rest.next().filter(|arg| !is_flag(arg)).cloned());
        if slot.is_none() {
            return usage(&format!("argument {flag}: expected one argument"));
        }
    }
    if homes.is_empty() {
        return usage("the following arguments are required: homes");
    }
    let share = share
        .or_else(|| std::env::var("MIOS_SHARE_DIR").ok())
        .unwrap_or_else(|| "/usr/share/mios".into());
    let work = || -> Outcome<()> {
        let owner = match owner.as_deref() {
            None | Some("") => None,
            Some(named) => Some(ids(named)?),
        };
        let skin = render_skin(&support::config()?, Path::new(&share))?;
        for home in &homes {
            project(Path::new(home), &skin, owner).map_err(|e| format!("{home}: {e}"))?;
            println!("mios-hermes-surface: {home}: skin {SKIN}, mcp server {SERVER} enabled");
        }
        Ok(())
    };
    work().map_or_else(
        |error| {
            eprintln!("mios-hermes-surface: {error}");
            1
        },
        |()| 0,
    )
}

fn usage(problem: &str) -> i32 {
    eprintln!("{SURFACE_USAGE}\nmios-hermes-surface.py: error: {problem}");
    2
}

/// `user` or `user:group` by name.
fn ids(owner: &str) -> Outcome<Owner> {
    let (user, group) = owner.split_once(':').unwrap_or((owner, ""));
    let name = std::ffi::CString::new(user)?;
    // SAFETY: `name` is NUL-terminated, and the entry is read before any other lookup.
    let uid = unsafe { libc::getpwnam(name.as_ptr()).as_ref() }.map(|entry| entry.pw_uid);
    let uid = uid.ok_or_else(|| format!("no such user: {user}"))?;
    if group.is_empty() {
        return Ok((uid, None));
    }
    let name = std::ffi::CString::new(group)?;
    // SAFETY: as above.
    let gid = unsafe { libc::getgrnam(name.as_ptr()).as_ref() }.map(|entry| entry.gr_gid);
    Ok((
        uid,
        Some(gid.ok_or_else(|| format!("no such group: {group}"))?),
    ))
}

fn render_skin(ssot: &toml::Value, share: &Path) -> Outcome<Json> {
    let text = |key: &str| {
        at(ssot, key)
            .and_then(toml::Value::as_str)
            .ok_or_else(|| format!("mios.toml has no {key}"))
    };
    let color = |token: &str| text(&format!("colors.{token}"));
    let (name, tagline, logo) = (
        text("mios.name")?,
        text("branding.tagline")?,
        text("branding.logo_ascii")?,
    );
    let file = share.join(logo);
    let art = fs::read_to_string(&file).map_err(|e| format!("{}: {e}", file.display()))?;
    let art: Vec<&str> = art
        .lines()
        .filter(|line| !line.starts_with('#'))
        .map(str::trim_end)
        .collect();
    let filled = |line: &&str| !line.is_empty();
    let (Some(first), Some(last)) = (art.iter().position(filled), art.iter().rposition(filled))
    else {
        return Err(format!("[branding].logo_ascii {logo} holds no art").into());
    };
    // Rich markup: only an opening bracket needs escaping in literal art.
    let markup = |text: &str| text.replace('[', "\\[");
    let hero = format!(
        "[bold {}]{}[/]\n\n[{}]{}[/]",
        color("primary_surface")?,
        markup(&art[first..=last].join("\n")),
        color("subtle")?,
        markup(tagline)
    );
    let palette = ROLES
        .iter()
        .map(|(role, token)| Ok((role.to_string(), Json::Str(color(token)?.into()))))
        .collect::<Outcome<Vec<_>>>()?;
    let dict = |rows: &[(&str, &str)]| {
        let rows = rows
            .iter()
            .map(|(k, v)| (k.to_string(), Json::Str(v.to_string())));
        Json::Dict(rows.collect())
    };
    let branding = dict(&[
        ("agent_name", name),
        ("welcome", name),
        ("goodbye", &format!("{name} session closed.")),
        ("response_label", &format!(" {name} ")),
        ("prompt_symbol", ">"),
        ("help_header", &format!("{name} commands")),
        (
            "title",
            format!("{name} {}", text("meta.mios_version")?).trim(),
        ),
        ("compact_title", &format!("{name} - {tagline}")),
        ("compact_tiny", name),
        ("credit", ""),
        ("status_mark", ""),
        ("working_mark", "*"),
    ]);
    let text = |value: &str| Json::Str(value.into());
    Ok(Json::Dict(vec![
        ("name".into(), text(SKIN)),
        (
            "description".into(),
            text(&format!(
                "{name}: generated from mios.toml by mios-hermes-surface"
            )),
        ),
        ("colors".into(), Json::Dict(palette)),
        ("banner_logo".into(), text(" ")),
        ("banner_hero".into(), text(&hero)),
        ("branding".into(), branding),
    ]))
}

fn project(home: &Path, skin: &Json, owner: Option<Owner>) -> Outcome<()> {
    fs::create_dir_all(home.join("skins"))?;
    // JSON is YAML: the skin loader reads it, and no art needs YAML block quoting.
    let text = skin.pretty(2, false, false) + "\n";
    replace(
        &home.join("skins").join(format!("{SKIN}.yaml")),
        &text,
        owner,
    )?;
    let config = home.join("config.yaml");
    if config.is_file() {
        if let Some(text) = apply_config(&fs::read_to_string(&config)?)? {
            replace(&config, &text, owner)?;
        }
    }
    Ok(())
}

/// Atomic replacement that keeps the mode of the file it replaces: a config can hold keys.
fn replace(path: &Path, text: &str, owner: Option<Owner>) -> Outcome<()> {
    let mut tmp = path.as_os_str().to_owned();
    tmp.push(".tmp");
    // The home belongs to its user, so a link planted at the temporary name must not be followed.
    let _ = fs::remove_file(&tmp);
    let mut file = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(fs::metadata(path).map_or(0o666, |old| old.mode() & 0o777))
        .open(&tmp)?;
    let done = file.write_all(text.as_bytes()).and_then(|()| {
        if let Some((uid, gid)) = owner {
            fchown(&file, Some(uid), gid)?;
        }
        fs::rename(&tmp, path)
    });
    if done.is_err() {
        let _ = fs::remove_file(&tmp);
    }
    Ok(done?)
}

/// Select the skin unless the person chose another, and keep the mios MCP server on.
/// Edits the YAML by line, so comments and every other key stay as written.
/// None when the document is not a mapping, Err when it is written in a form this cannot follow.
fn apply_config(text: &str) -> Outcome<Option<String>> {
    let text = text.trim_start_matches('\u{feff}');
    let mut lines: Vec<String> = text.lines().map(str::to_owned).collect();
    let marker =
        |line: &str, mark: &str| !line.starts_with(char::is_whitespace) && bare(line) == mark;
    if let Some(end) = lines.iter().position(|line| marker(line, "...")) {
        if lines[end + 1..].iter().any(|line| filled(line)) {
            return Err("config.yaml holds more than one document; left unchanged".into());
        }
        lines.truncate(end);
    }
    let content = |line: &String| filled(line) && !marker(line, "---") && !line.starts_with('%');
    let rows: Vec<&str> = lines
        .iter()
        .filter(|l| content(l))
        .map(|l| l.trim())
        .collect();
    if let Some(start) = rows.first() {
        if rows.len() == 1 && ["{}", "[]", "~", "null", "''", "\"\""].contains(&bare(start)) {
            lines.retain(|line| !content(line));
        } else if start.starts_with('{') {
            let one_line = match rows[..] {
                [only] => bare(only).to_owned(),
                _ => Json::parse(text)?.dumps(false, false),
            };
            let edited = flow_document(&one_line).ok_or_else(|| unreadable("its top level"))?;
            return Ok(Some(edited + "\n"));
        } else if start.starts_with(['&', '!']) {
            return Err(unreadable("its top level"));
        } else if key_of(start).is_none() && !start.starts_with("? ") {
            return Ok(None);
        }
    }
    let whole = |lines: &[String]| {
        let first = lines.iter().position(content).unwrap_or(lines.len());
        first..lines.len()
    };
    let top = whole(&lines);
    let pad = lines.get(top.start).map_or(0, |line| indent(line));
    for (number, line) in lines.iter().enumerate().skip(top.start) {
        let row = line.trim();
        let begins = key_of(row).is_some() || is_item(row) || row.starts_with(['?', ':', ']', '}']);
        if filled(line)
            && (line.starts_with('\t') || indent(line) < pad || indent(line) == pad && !begins)
        {
            return Err(format!(
                "config.yaml line {} is malformed; left unchanged",
                number + 1
            )
            .into());
        }
    }

    if let Some(servers) = child(&lines, top, "mcp_servers")? {
        if !edit_flow(&mut lines[servers.start], "mcp_servers", flow_servers)? {
            if let Some(server) = child(&lines, servers.start + 1..servers.end, SERVER)? {
                if !edit_flow(&mut lines[server.start], SERVER, flow_server)? {
                    turn_on(&mut lines, server)?;
                }
            }
        }
    }

    let Some(display) = child(&lines, whole(&lines), "display")? else {
        lines.push(format!("{:pad$}display:\n{:pad$}  skin: {SKIN}", "", ""));
        return Ok(Some(lines.join("\n") + "\n"));
    };
    if edit_flow(&mut lines[display.start], "display", flow_display)? {
        return Ok(Some(lines.join("\n") + "\n"));
    }
    let body = display.start + 1..display.end;
    let inner = body.clone().find(|i| filled(&lines[*i]));
    if !value(&lines[display.start]).is_empty() {
        return Ok(Some(lines.join("\n") + "\n"));
    }
    if let Some(skin) = child(&lines, body, "skin")? {
        let mut parts = vec![value(&lines[skin.start])];
        parts.extend(
            lines[skin.start + 1..skin.end]
                .iter()
                .filter(|l| filled(l))
                .map(|l| l.trim()),
        );
        let chosen = match parts[..] {
            [only] | ["", only] => only,
            [">-" | "|-", only] if only == "default" || only == SKIN => only,
            _ => "?",
        };
        if parts[0].starts_with(['&', '*', '!']) {
            return Err(unreadable("skin"));
        }
        if unset(chosen) {
            let line = format!("{:1$}skin: {SKIN}", "", indent(&lines[skin.start]));
            lines.splice(skin, [line]);
        }
    } else if let Some(first) = inner {
        let row = lines[first].trim();
        if key_of(row).is_some() || row.starts_with("? ") {
            let line = format!("{:1$}skin: {SKIN}", "", indent(&lines[first]));
            lines.insert(first, line);
        }
    }
    Ok(Some(lines.join("\n") + "\n"))
}

fn unreadable(place: &str) -> Box<dyn std::error::Error + Send + Sync> {
    format!("config.yaml writes {place} in a form this cannot edit; left unchanged").into()
}

/// Drop `enabled` from the server whose block is `server`.
fn turn_on(lines: &mut Vec<String>, mut server: Range<usize>) -> Outcome<()> {
    while let Some(enabled) = child(lines, server.start + 1..server.end, "enabled")? {
        let closes = |line: &String| line.trim_start().starts_with([']', '}']);
        if value(&lines[enabled.start]).starts_with('&')
            || lines.get(enabled.end).is_some_and(closes)
        {
            return Err(unreadable("enabled"));
        }
        server.end -= enabled.len();
        lines.drain(enabled);
        if !lines[server.start + 1..server.end]
            .iter()
            .any(|l| filled(l))
        {
            let pad = indent(&lines[server.start]);
            lines[server.start] = format!("{:pad$}{SERVER}: {{}}", "");
        }
    }
    Ok(())
}

/// Whether the skin written as `text` means that nobody chose one.
fn unset(text: &str) -> bool {
    let plain = text.trim_matches(['"', '\'']);
    ["", "default", SKIN].contains(&plain) || ["~", "null", "Null", "NULL"].contains(&text)
}

/// The entries of a `{key: value, ...}` written on one line, as written.
fn entries(text: &str) -> Option<Vec<(&str, String)>> {
    let inner = text.strip_prefix('{')?.strip_suffix('}')?;
    let (mut rows, mut from, mut depth, mut quote, mut before) = (Vec::new(), 0, 0, None, ',');
    let mut chars = inner.char_indices().chain([(inner.len(), ',')]).peekable();
    while let Some((i, c)) = chars.next() {
        match (quote, c) {
            (Some('"'), '\\') => {
                chars.next();
            }
            (Some('\''), '\'') if chars.peek().is_some_and(|next| next.1 == '\'') => {
                chars.next();
            }
            (Some(open), _) if open == c => quote = None,
            (Some(_), _) => {}
            (None, '"' | '\'') if "{[,:".contains(before) => quote = Some(c),
            (None, '{' | '[') => depth += 1,
            (None, '}' | ']') => depth -= 1,
            (None, ',') if depth == 0 => {
                let row = inner[from..i].trim();
                if !row.is_empty() {
                    let (key, value) = key_of(row)?;
                    rows.push((key, value.trim().to_owned()));
                }
                from = i + 1;
            }
            _ => {}
        }
        if depth < 0 {
            return None;
        }
        if !c.is_whitespace() {
            before = c;
        }
    }
    (depth == 0 && quote.is_none()).then_some(rows)
}

fn flow(rows: &[(&str, String)]) -> String {
    let rows: Vec<String> = rows.iter().map(|(k, v)| format!("{k}: {v}")).collect();
    format!("{{{}}}", rows.join(", "))
}

fn flow_display(text: &str) -> Option<String> {
    let mut rows = entries(text)?;
    match rows.iter_mut().rfind(|row| name(row.0) == "skin") {
        Some(row) if row.1.starts_with(['&', '*', '!']) => return None,
        Some(row) if unset(&row.1) => row.1 = SKIN.into(),
        Some(_) => {}
        None => rows.push(("skin", SKIN.into())),
    }
    Some(flow(&rows))
}

fn flow_server(text: &str) -> Option<String> {
    let mut rows = entries(text)?;
    rows.retain(|row| name(row.0) != "enabled");
    Some(flow(&rows))
}

fn flow_servers(text: &str) -> Option<String> {
    let mut rows = entries(text)?;
    flow_child(&mut rows, SERVER, flow_server)?;
    Some(flow(&rows))
}

fn flow_document(text: &str) -> Option<String> {
    let mut rows = entries(text)?;
    flow_child(&mut rows, "mcp_servers", flow_servers)?;
    if !flow_child(&mut rows, "display", flow_display)? {
        rows.push(("display", format!("{{skin: {SKIN}}}")));
    }
    Some(flow(&rows))
}

/// Edit the mapping at `key`, if it is one; false when there is no such key.
fn flow_child(
    rows: &mut [(&str, String)],
    key: &str,
    edit: fn(&str) -> Option<String>,
) -> Option<bool> {
    let Some(row) = rows.iter_mut().rfind(|row| name(row.0) == key) else {
        return Some(false);
    };
    if row.1.starts_with(['&', '*', '!']) {
        return None;
    }
    if row.1.starts_with('{') {
        row.1 = edit(&row.1)?;
    }
    Some(true)
}

/// Edit the `{...}` that is the value on `line`; false when the value is a block or a scalar.
fn edit_flow(line: &mut String, key: &str, edit: fn(&str) -> Option<String>) -> Outcome<bool> {
    let text = value(line).to_owned();
    if text.starts_with(['&', '*', '!']) {
        return Err(unreadable(key));
    }
    if !text.starts_with('{') {
        return Ok(false);
    }
    let edited = edit(&text).ok_or_else(|| unreadable(key))?;
    let start = line.len() - key_of(line).map_or(0, |(_, rest)| rest.len());
    let at = start + line[start..].find('{').unwrap_or(0);
    line.replace_range(at..at + text.len(), &edited);
    Ok(true)
}

fn filled(line: &str) -> bool {
    !line.trim().is_empty() && !line.trim_start().starts_with('#')
}

fn indent(line: &str) -> usize {
    line.len() - line.trim_start_matches(' ').len()
}

fn is_item(row: &str) -> bool {
    row == "-" || row.starts_with("- ")
}

/// `text` without its trailing comment.
fn bare(text: &str) -> &str {
    text.split(" #").next().unwrap_or_default().trim()
}

/// The key of a mapping line as written, and the text after its colon.
fn key_of(line: &str) -> Option<(&str, &str)> {
    let line = line.trim_start();
    if is_item(line) || line.starts_with("? ") {
        return None;
    }
    let mut from = 0;
    if let Some(quote) = line.chars().next().filter(|c| ['"', '\''].contains(c)) {
        let mut chars = line.char_indices().skip(1).peekable();
        loop {
            let (i, c) = chars.next()?;
            if quote == '"' && c == '\\' || c == quote && quote == '\'' && chars.peek()?.1 == '\'' {
                chars.next();
            } else if c == quote {
                from = i + 1;
                break;
            }
        }
        let rest = line[from..].trim_start().strip_prefix(':')?;
        return Some((&line[..from], rest));
    }
    loop {
        let colon = from + line[from..].find(':')?;
        let rest = &line[colon + 1..];
        if line[..colon].contains(" #") {
            return None;
        }
        if rest.is_empty() || rest.starts_with([' ', '\t']) {
            return Some((line[..colon].trim(), rest));
        }
        from = colon + 1;
    }
}

/// A key without its quotes.
fn name(key: &str) -> &str {
    key.trim_matches(['"', '\''])
}

fn value(line: &str) -> &str {
    key_of(line).map_or("", |(_, rest)| {
        if rest.trim_start().starts_with('#') {
            ""
        } else {
            bare(rest)
        }
    })
}

/// The lines of `key` directly under the mapping whose lines are `within`.
fn child(lines: &[String], within: Range<usize>, key: &str) -> Outcome<Option<Range<usize>>> {
    let Some(depth) = within
        .clone()
        .find(|i| filled(&lines[*i]))
        .map(|i| indent(&lines[i]))
    else {
        return Ok(None);
    };
    let here = |i: &usize| indent(&lines[*i]) == depth;
    let explicit = |i: usize| {
        lines[i]
            .trim()
            .strip_prefix("? ")
            .is_some_and(|k| name(bare(k)) == key)
    };
    if within.clone().filter(here).any(explicit) {
        return Err(unreadable(key));
    }
    let named = |i: &usize| here(i) && key_of(&lines[*i]).is_some_and(|(k, _)| name(k) == key);
    let Some(start) = within.clone().rfind(named) else {
        return Ok(None);
    };
    let more = |line: &String| indent(line) > depth || is_item(line.trim());
    let last = (start + 1..within.end)
        .take_while(|i| !filled(&lines[*i]) || more(&lines[*i]))
        .filter(|i| filled(&lines[*i]))
        .last();
    Ok(Some(start..last.unwrap_or(start) + 1))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeSet;

    const GATEWAY: &str = "class A:\n    def x(self):\n        pass\n\n    async def on_processing_start(self, event):\n        a\n\n    async def on_processing_complete(self, event, outcome):\n        b\n\n    def after(self):\n        pass\n";

    #[test]
    fn the_patch_replaces_the_pair_once() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("discord.py");
        let args = [path.to_str().unwrap().to_owned()];
        assert_eq!(reactions_main(&args), 1);
        assert_eq!(reactions_main(&[]), 64);
        fs::write(&path, GATEWAY).unwrap();
        assert_eq!(
            patch_file(&args[0]).unwrap().unwrap(),
            "applied (file went 204 -> 2311 chars; replaced 6 lines)"
        );
        let patched = fs::read_to_string(&path).unwrap();
        assert!(patched.starts_with("class A:\n    def x(self):\n        pass\n\n    # MiOS-patch"));
        assert!(patched.ends_with("\"❌\")\n\n    def after(self):\n        pass\n"));
        assert!(patch_file(&args[0])
            .unwrap()
            .unwrap()
            .starts_with("already"));
        assert_eq!(fs::read_to_string(&path).unwrap(), patched);

        fs::write(&path, "class A:\n    pass\n").unwrap();
        assert_eq!(reactions_main(&args), 2);
        assert_eq!(fs::read_to_string(&path).unwrap(), "class A:\n    pass\n");
    }

    #[test]
    fn the_config_edit_selects_the_skin_and_turns_the_server_on() {
        for (before, after) in [
            ("", "display:\n  skin: mios\n"),
            ("{}\n", "display:\n  skin: mios\n"),
            ("a: 1\ndisplay: {}\nb: 2\n", "a: 1\ndisplay: {skin: mios}\nb: 2\n"),
            (
                "# note\ndisplay:\n    # why\n    skin: ''  # none yet\n    x: 1\n",
                "# note\ndisplay:\n    # why\n    skin: mios\n    x: 1\n",
            ),
            (
                "display:\n  x:\n    skin: ares\n",
                "display:\n  skin: mios\n  x:\n    skin: ares\n",
            ),
            (
                "mcp_servers:\n  other:\n    enabled: false\n  mios:\n    command: x\n    enabled: false\n    args:\n    - a\ndisplay:\n  skin: ares\n",
                "mcp_servers:\n  other:\n    enabled: false\n  mios:\n    command: x\n    args:\n    - a\ndisplay:\n  skin: ares\n",
            ),
            (
                "mcp_servers:\n  mios:\n    enabled: false\ndisplay: null\n",
                "mcp_servers:\n  mios: {}\ndisplay: null\n",
            ),
            (
                "mcp_servers:\n  mios: {command: 'a, b', enabled: false} # on\ndisplay: {skin: ares}\n",
                "mcp_servers:\n  mios: {command: 'a, b'} # on\ndisplay: {skin: ares}\n",
            ),
            (
                "{\"mcp_servers\":{\"mios\":{\"enabled\":false}}}\n",
                "{\"mcp_servers\": {\"mios\": {}}, display: {skin: mios}}\n",
            ),
            (
                "mcp_servers:\n  mios:\n    command: /usr/libexec/mios/mios-mcp-server\n    enabled: false\n",
                "mcp_servers:\n  mios:\n    command: /usr/libexec/mios/mios-mcp-server\ndisplay:\n  skin: mios\n",
            ),
            ("display:\n  skin: 'null'\n", "display:\n  skin: 'null'\n"),
            ("display:\n  skin:\n    default\n  x: 1\n", "display:\n  skin: mios\n  x: 1\n"),
            (
                "display:\n  'a # b':\n    skin: ares\n",
                "display:\n  skin: mios\n  'a # b':\n    skin: ares\n",
            ),
        ] {
            assert_eq!(apply_config(before).unwrap().unwrap(), after, "{before}");
        }
        assert_eq!(apply_config("- a: 1\n").unwrap(), None);
        for refused in [
            "a: 1\n---\nb: 2\n",
            "a: 1\nstray\n",
            "display: &d\n  skin: default\n",
            "mcp_servers:\n  mios: {enabled: false\n",
            "? display\n: skin: default\n",
        ] {
            assert!(apply_config(refused).is_err(), "{refused}");
        }
    }

    #[test]
    fn the_shipped_settings_make_a_skin_without_upstream_marks() {
        let share = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../usr/share/mios");
        let ssot = fs::read_to_string(share.join("mios.toml")).unwrap();
        let ssot: toml::Value = ssot.parse().unwrap();
        let of = |key: &str| at(&ssot, key).unwrap().as_str().unwrap();
        let skin = render_skin(&ssot, &share).unwrap();

        let hero = skin.get("banner_hero").and_then(Json::as_str).unwrap();
        let art = fs::read_to_string(share.join(of("branding.logo_ascii"))).unwrap();
        let art = art
            .lines()
            .filter(|line| !line.trim().is_empty() && !line.starts_with('#'))
            .map(str::trim);
        assert!(art.clone().count() > 0);
        for part in art.chain([of("branding.tagline")]) {
            assert!(hero.contains(part), "{part}");
        }

        let palette = at(&ssot, "colors").unwrap().as_table().unwrap();
        let Some(Json::Dict(colors)) = skin.get("colors") else {
            panic!("no colors");
        };
        let named: BTreeSet<_> = colors.iter().map(|(role, _)| role.as_str()).collect();
        assert_eq!(named, ROLES.iter().map(|(role, _)| *role).collect());
        for (role, color) in colors {
            let known = palette.values().any(|c| c.as_str() == color.as_str());
            assert!(known, "{role}");
        }

        let title = format!("{} {}", of("mios.name"), of("meta.mios_version"));
        let branding = skin.get("branding").unwrap();
        for (key, want) in [
            ("agent_name", of("mios.name")),
            ("title", &title),
            ("credit", ""),
            ("status_mark", ""),
        ] {
            assert_eq!(
                branding.get(key).and_then(Json::as_str),
                Some(want),
                "{key}"
            );
        }
        let text = skin.pretty(2, false, false);
        for mark in ["Nous", "\u{2695}"] {
            assert!(!text.contains(mark), "{mark}");
        }
    }

    #[test]
    fn a_home_gets_the_skin_and_keeps_its_config_private() {
        use std::os::unix::fs::{symlink, PermissionsExt};
        let dir = tempfile::tempdir().unwrap();
        let mut ssot: toml::Table = toml::from_str(
            "[mios]\nname='M'\n[meta]\nmios_version='1'\n[branding]\ntagline='t [x]'\nlogo_ascii='logo'\n",
        )
        .unwrap();
        let colors = ROLES
            .iter()
            .map(|(_, t)| (t.to_string(), format!("#{t}").into()));
        ssot.insert("colors".into(), toml::Value::Table(colors.collect()));
        let ssot = toml::Value::Table(ssot);
        let missing = render_skin(&ssot, dir.path()).unwrap_err().to_string();
        assert!(missing.contains("No such file"), "{missing}");
        fs::write(dir.path().join("logo"), "# head\n\n  [a  \n\n b\n\n").unwrap();
        let skin = render_skin(&ssot, dir.path()).unwrap();
        assert_eq!(
            skin.get("banner_hero").and_then(Json::as_str),
            Some("[bold #primary_surface]  \\[a\n\n b[/]\n\n[#subtle]t \\[x][/]")
        );

        let (config, victim) = (dir.path().join("config.yaml"), dir.path().join("victim"));
        fs::write(&config, "a: 1\n").unwrap();
        fs::set_permissions(&config, fs::Permissions::from_mode(0o600)).unwrap();
        fs::write(&victim, "kept").unwrap();
        symlink(&victim, dir.path().join("config.yaml.tmp")).unwrap();
        project(dir.path(), &skin, None).unwrap();
        assert_eq!(fs::read_to_string(&victim).unwrap(), "kept");
        assert_eq!(fs::metadata(&config).unwrap().mode() & 0o777, 0o600);
        assert!(fs::read_to_string(&config)
            .unwrap()
            .ends_with("skin: mios\n"));
        let written = fs::read_to_string(dir.path().join("skins/mios.yaml")).unwrap();
        assert_eq!(Json::parse(&written).unwrap(), skin);
    }
}
