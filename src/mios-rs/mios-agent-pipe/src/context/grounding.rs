// AI-hint: Per-turn grounding text for model prompts (identity, architecture, date, location, live environment) and the client environment it is read from.
// AI-related: usr/lib/mios/agent-pipe/mios_pipe/context/grounding.py, src/mios-rs/mios-agent-pipe/src/context/time_window.rs, src/mios-rs/mios-agent-pipe/src/access/authn.rs
use crate::{
    access::authn,
    app::{App, Part},
    ctx,
    kernel::config::{agent_pipe_port, env_set, env_str, ssot_port, toml_section},
    py,
};
use axum::http::HeaderMap;
use chrono::{DateTime, Datelike, Days, FixedOffset, Local, NaiveDate, Utc};
use futures_util::future::BoxFuture;
use regex::Regex;
use serde_json::{json, Map, Value};
use std::{
    collections::HashSet,
    ffi::{CStr, OsStr},
    path::Path,
    process::Stdio,
    sync::{Arc, LazyLock, Mutex, PoisonError},
    time::Duration,
};
use tokio::{io::AsyncWriteExt, process::Command, sync::OnceCell};

/// Who and where this request is for, as `client_env` built it (`_client_env_var`).
#[derive(Clone)]
pub struct ClientEnv(pub Value);

/// `[security].principal_bind_mode`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PrincipalBindMode {
    Off,
    Verify,
    Enforce,
}

/// This request's client environment, or `{}` when none (or no object) was set.
pub fn get_client_env() -> Value {
    ctx::get::<ClientEnv>()
        .map(|env| env.0)
        .filter(Value::is_object)
        .unwrap_or_else(|| json!({}))
}

fn field(env: &Value, key: &str) -> String {
    py::str_or_empty(&env[key]).trim().to_owned()
}

fn regex(pattern: &str) -> Regex {
    Regex::new(pattern).unwrap_or_else(|e| unreachable!("a fixed pattern: {e}"))
}

// ---- time ------------------------------------------------------------------------------------

/// What `pattern` finds in the client's date, else in its date and time.
fn client_date(pattern: &Regex) -> Option<String> {
    let env = get_client_env();
    ["date", "datetime"]
        .iter()
        .find_map(|key| Some(pattern.captures(&py::str_or_empty(&env[*key]))?[1].to_owned()))
}

/// Today as YYYY-MM-DD: the client's date when it sent one, else the server clock.
pub fn current_date_str() -> String {
    static DATE: LazyLock<Regex> = LazyLock::new(|| regex(r"^\s*(\d{4}-\d{2}-\d{2})"));
    client_date(&DATE).unwrap_or_else(|| Local::now().format("%Y-%m-%d").to_string())
}

/// The four-digit year, from the client's date when it sent one, else the server clock.
pub fn current_year() -> String {
    static YEAR: LazyLock<Regex> = LazyLock::new(|| regex(r"^\s*(\d{4})"));
    client_date(&YEAR).unwrap_or_else(|| Local::now().year().to_string())
}

/// Now in a named zone; None when this machine does not have the zone.
fn zone_now(name: &str) -> Option<DateTime<FixedOffset>> {
    let now = Utc::now();
    let offset = zone_offset(&zone_file(name)?, now.timestamp())?;
    Some(now.with_timezone(&FixedOffset::east_opt(offset)?))
}

/// The compiled zone. The name comes from the client, so it must stay below the zone directories.
fn zone_file(name: &str) -> Option<Vec<u8>> {
    let plain = |part: &str| !matches!(part, "" | "." | "..") && !part.contains('\0');
    if !name.split('/').all(plain) {
        return None;
    }
    ["/usr/share", "/usr/lib", "/usr/share/lib", "/etc"]
        .iter()
        .map(|dir| Path::new(dir).join("zoneinfo").join(name))
        .find(|path| path.is_file())
        .and_then(|path| std::fs::read(path).ok())
}

/// Seconds east of UTC at `at`, from a TZif file (RFC 9636).
fn zone_offset(file: &[u8], at: i64) -> Option<i32> {
    let long = |data: &[u8], at: usize| {
        let bytes = data.get(at..at.checked_add(4)?)?.try_into().ok()?;
        Some(i32::from_be_bytes(bytes))
    };
    // Lengths of a block's parts: UT marks, standard marks, leap seconds, transitions, types, names.
    let counts = |data: &[u8]| {
        let mut parts = [0usize; 6];
        for (n, part) in parts.iter_mut().enumerate() {
            *part = usize::try_from(long(data, 20 + 4 * n)?).ok()?;
        }
        data.starts_with(b"TZif").then_some(parts)
    };
    let size = |[ut, std, leap, times, types, names]: [usize; 6], width: usize| {
        44 + times * (width + 1) + types * 6 + names + leap * (width + 4) + std + ut
    };
    let mut data = file;
    let mut parts = counts(data)?;
    let mut width = 4;
    if data[4] >= b'2' {
        data = data.get(size(parts, 4)..)?;
        parts = counts(data)?;
        width = 8;
    }
    let [_, _, _, times, types, _] = parts;
    let time = |n: usize| {
        let start = 44 + n * width;
        if width == 4 {
            return long(data, start).map(i64::from);
        }
        let bytes = data.get(start..start + 8)?.try_into().ok()?;
        Some(i64::from_be_bytes(bytes))
    };
    let mut passed = 0;
    while passed < times && time(passed)? <= at {
        passed += 1;
    }
    let rule = data
        .get(size(parts, width)..)
        .and_then(|rest| std::str::from_utf8(rest).ok())
        .map_or("", str::trim);
    if passed == times && width == 8 && !rule.is_empty() {
        return posix_offset(rule, at);
    }
    let first = 44 + times * width;
    let row = |kind: usize| first + times + kind * 6;
    let kind = match passed {
        // Before the first change: the first type that is not summer time.
        0 => (0..types)
            .find(|kind| data.get(row(*kind) + 4) == Some(&0))
            .unwrap_or(0),
        n => usize::from(*data.get(first + n - 1)?),
    };
    long(data, row(kind))
}

/// Seconds east of UTC by a POSIX TZ rule such as `EST5EDT,M3.2.0,M11.1.0`.
fn posix_offset(rule: &str, at: i64) -> Option<i32> {
    static RULE: LazyLock<Regex> = LazyLock::new(|| {
        regex(concat!(
            r"^(?:<[^>]+>|[A-Za-z]+)([-+\d:]+)",
            r"(?:(?:<[^>]+>|[A-Za-z]+)([-+\d:]+)?,([^,/]+)(?:/([-+\d:]+))?,([^,/]+)(?:/([-+\d:]+))?)?$"
        ))
    });
    let seconds = |text: &str| {
        let (sign, digits) = match text.strip_prefix('-') {
            Some(rest) => (-1, rest),
            None => (1, text.trim_start_matches('+')),
        };
        let mut total = 0;
        for (part, unit) in digits.split(':').zip([3600, 60, 1]) {
            total += part.parse::<i64>().ok()? * unit;
        }
        Some(sign * total)
    };
    let found = RULE.captures(rule)?;
    let standard = -seconds(&found[1])?;
    let Some(start) = found.get(3) else {
        return i32::try_from(standard).ok();
    };
    let summer = match found.get(2) {
        Some(text) => -seconds(text.as_str())?,
        None => standard + 3600,
    };
    let year = DateTime::from_timestamp(at, 0)?.year();
    let change = |day: &str, time: Option<regex::Match>, before: i64| {
        let midnight = rule_day(year, day)?.and_hms_opt(0, 0, 0)?;
        let time = time.map_or(Some(7200), |text| seconds(text.as_str()))?;
        Some(midnight.and_utc().timestamp() + time - before)
    };
    let start = change(start.as_str(), found.get(4), standard)?;
    let end = change(&found[5], found.get(6), summer)?;
    let is_summer = if start < end {
        (start..end).contains(&at)
    } else {
        !(end..start).contains(&at)
    };
    i32::try_from(if is_summer { summer } else { standard }).ok()
}

/// The day a rule names: `Mmonth.week.weekday`, `Jday` (29 February never counted) or a day from 0.
fn rule_day(year: i32, rule: &str) -> Option<NaiveDate> {
    if let Some(day) = rule.strip_prefix('J') {
        // Counted in a year without 29 February, then moved to this one.
        return NaiveDate::from_yo_opt(2001, day.parse().ok()?)?.with_year(year);
    }
    let Some(rule) = rule.strip_prefix('M') else {
        return NaiveDate::from_yo_opt(year, rule.parse::<u32>().ok()?.checked_add(1)?);
    };
    let mut parts = rule.split('.').map(str::parse::<u32>);
    let mut part = || parts.next()?.ok();
    let (month, week, weekday) = (part()?, part()?, part()?);
    let first = NaiveDate::from_ymd_opt(year, month, 1)?;
    let ahead = (weekday + 7 - first.weekday().num_days_from_sunday()) % 7;
    // Week 5 is the last one the month has.
    (1..=week)
        .rev()
        .find_map(|week| NaiveDate::from_ymd_opt(year, month, 1 + ahead + (week - 1) * 7))
}

/// The server's own zone abbreviation now, such as CET.
fn local_zone_name() -> String {
    let now = Utc::now().timestamp();
    // SAFETY: both pointers are to live values; tm_zone is null or a C string libc keeps.
    unsafe {
        let mut parts: libc::tm = std::mem::zeroed();
        if libc::localtime_r(&now, &mut parts).is_null() || parts.tm_zone.is_null() {
            return String::new();
        }
        CStr::from_ptr(parts.tm_zone).to_string_lossy().into_owned()
    }
}

/// `UTC+02:00`: says the time difference without naming a city.
fn utc_offset_label(now: &DateTime<FixedOffset>) -> String {
    let minutes = (f64::from(now.offset().local_minus_utc()) / 60.0).round_ties_even() as i64;
    if minutes == 0 {
        return "UTC".into();
    }
    let sign = if minutes > 0 { '+' } else { '-' };
    let minutes = minutes.abs();
    format!("UTC{sign}{:02}:{:02}", minutes / 60, minutes % 60)
}

/// `{"date": "YYYY-MM-DD", "timezone": name or null}` for `env`, or for this request's own when None.
pub fn temporal_reference(env: Option<&Value>, fallback_date: Option<&str>) -> Value {
    let env = env.cloned().unwrap_or_else(get_client_env);
    let timezone = Some(field(&env, "timezone")).filter(|name| !name.is_empty());
    let today = |now: DateTime<FixedOffset>| now.format("%Y-%m-%d").to_string();
    let fallback = fallback_date.filter(|date| !date.is_empty());
    let sent = ["date", "datetime"]
        .iter()
        .find(|key| py::truthy(&env[**key]))
        .map(|key| py::head(&py::str(&env[*key]), 10).to_owned());
    let date = sent.unwrap_or_else(|| match (&timezone, fallback) {
        (Some(name), _) => zone_now(name).map(today).unwrap_or_else(|| {
            fallback.map_or_else(|| today(Local::now().fixed_offset()), str::to_owned)
        }),
        (None, Some(date)) => date.to_owned(),
        (None, None) => current_date_str(),
    });
    json!({"date": date, "timezone": timezone})
}

// ---- the grounding texts ---------------------------------------------------------------------

/// The capability list for a prompt, from the verb catalog; empty when there is nothing to list.
pub fn capability_grounding(app: &Arc<App>, cat: &Value) -> String {
    let mut sections: Vec<(String, Vec<String>)> = Vec::new();
    for (verb, config) in cat.as_object().into_iter().flatten() {
        if !config.is_object() || config["tier"] == "rare" {
            continue;
        }
        let name = Some(&config["model_name"])
            .filter(|name| py::truthy(name))
            .map_or_else(|| verb.clone(), py::str);
        let section = config.get("section").map_or_else(|| "Misc".into(), py::str);
        let at = sections
            .iter()
            .position(|(known, _)| *known == section)
            .unwrap_or_else(|| {
                sections.push((section, Vec::new()));
                sections.len() - 1
            });
        if !sections[at].1.contains(&name) {
            sections[at].1.push(name);
        }
    }
    if sections.is_empty() {
        return String::new();
    }
    let most = env_set(app, "MIOS_NATIVE_LOOP_CAPABILITY_PER_SECTION")
        .and_then(|text| py::int(&Value::String(text)))
        .and_then(|most| usize::try_from(most).ok())
        .unwrap_or(6);
    let lines: Vec<String> = sections
        .iter()
        .map(|(section, names)| {
            let shown = names[..most.min(names.len())].join(", ");
            match names.len().saturating_sub(most) {
                0 => format!("- {section}: {shown}"),
                more => format!("- {section}: {shown}, +{more} more"),
            }
        })
        .collect();
    format!(
        "YOUR ACTUAL CAPABILITIES (this system's live tool catalog -- the real tools you can call right \
        now). When asked who you are or what you can do, describe yourself from THIS list; never claim a \
        capability that is not here, and do NOT invent example commands, languages, libraries, file types, \
        or parameter values that are not shown -- name the capabilities only:\n{}",
        lines.join("\n")
    )
}

/// `[identity].location`
fn configured_location(app: &App) -> String {
    field(&toml_section(app, "identity"), "location")
}

fn temporal_grounding(app: &App, env: &Value) -> String {
    let zone = field(env, "timezone");
    let now = zone_now(&zone).unwrap_or_else(|| Local::now().fixed_offset());
    let tomorrow = now
        .naive_local()
        .date()
        .checked_add_days(Days::new(1))
        .map(|day| day.format("%A, %Y-%m-%d").to_string())
        .unwrap_or_default();
    let sent_or = |key: &str, format: &str| {
        Some(&env[key])
            .filter(|sent| py::truthy(sent))
            .map_or_else(|| now.format(format).to_string(), py::str)
            .trim()
            .to_owned()
    };
    let (weekday, date) = (sent_or("weekday", "%A"), sent_or("date", "%Y-%m-%d"));
    let time = sent_or("time", "%H:%M");
    // Without a known location the zone's city must not be taken for one.
    let shown = if field(env, "location").is_empty() && configured_location(app).is_empty() {
        utc_offset_label(&now)
    } else if zone.is_empty() {
        local_zone_name()
    } else {
        zone.clone()
    };
    let shown = if shown.is_empty() {
        shown
    } else {
        format!(" {shown}")
    };
    let source = if !zone.is_empty() || py::truthy(&env["date"]) || py::truthy(&env["time"]) {
        "the user's Open WebUI client locale/timezone"
    } else {
        "the server clock"
    };
    format!(
        "Temporal grounding (resolve every relative date/time against THIS, never against dates found in \
        retrieved text or training data; from {source}):\n  - Today is {weekday}, {date}.\n  - Tomorrow is \
        {tomorrow}.\n  - Current local time: {time}{shown}."
    )
}

fn client_grounding(app: &App) -> String {
    let env = get_client_env();
    let sent = |key: &str| Some(field(&env, key)).filter(|text| !text.is_empty());
    let mut lines = Vec::new();
    let mut invoked = Vec::new();
    if let Some(surface) = sent("surface") {
        invoked.push(format!("invoked via the {surface} surface"));
    }
    if let Some(host) = sent("host") {
        let os = sent("os").map_or_else(String::new, |os| format!(" ({os})"));
        invoked.push(format!("on host {host}{os}"));
    }
    if let Some(cwd) = sent("cwd") {
        invoked.push(format!("the user's current working directory is {cwd}"));
    }
    lines.push(if invoked.is_empty() {
        String::from(
            "  - No working-directory / surface context was forwarded this turn. If asked where you are / \
            what folder this is, say you cannot determine it for THIS turn -- do NOT recall, guess, or \
            report a cwd/surface from memory or a prior session."
        )
    } else {
        format!(
            "  - Invocation context: {}. Resolve relative paths and 'here' / 'this folder' / 'current \
            directory' against the cwd; tailor OS-specific actions to the host/os. This is the LIVE \
            per-invocation environment -- report the working directory / surface ONLY from THIS context, \
            NEVER from memory, recall, or a prior session.",
            invoked.join("; ")
        )
    });
    let place = match sent("location") {
        Some(location) => Some((location, "Open WebUI client")),
        None => Some((
            configured_location(app),
            "the configured MiOS home location ([identity].location)",
        ))
        .filter(|(location, _)| !location.is_empty()),
    };
    lines.push(match place {
        Some((loc, loc_src)) => format!(
            "  - User location ({loc_src}): {loc}. Resolve 'near me', 'nearby', 'near here', 'local', \
            'around here', 'my area', 'closest', and any implicit-location ask against THIS. Use it for \
            distance / locale-sensitive answers (flights, weather, events, stores, prices, directions). \
            NEVER emit a '[user location]' / '[your city]' placeholder and NEVER invent a different city -- \
            substitute this real value into the query / answer. When it is coordinates (lat, long), treat \
            them as the user's position."
        ),
        None => String::from(
            "  - User location: NOT available this turn -- no geolocation was forwarded from the chat \
            surface and no [identity].location is configured. For 'where am I' / exact-location / 'my city' \
            / 'near me' / 'local' / weather asks: state plainly you do not have their location this session \
            and ask them to name their city/area (or configure [identity].location / enable location \
            sharing). NEVER guess or invent a city, NEVER run web_search or fetch_page with a guessed city, \
            and NEVER emit a '[location]' placeholder."
        ),
    });
    if let Some(lang) = sent("language") {
        lines.push(format!(
            "  - User language / locale: {lang}. Use its date / number / currency / unit conventions; reply \
            in this language unless the user's own message is written in another."
        ));
    }
    let user = toml_section(app, "user");
    let name = sent("user_name").unwrap_or_else(|| field(&user, "name"));
    for (label, text) in [
        ("display name", name),
        ("pronouns", field(&user, "pronouns")),
        ("bio/context", field(&user, "bio")),
    ] {
        if !text.is_empty() {
            lines.push(format!("  - User {label}: {text}."));
        }
    }
    format!(
        "Client / invocation environment grounding (the REAL per-request context forwarded by the chat \
        surface -- authoritative for the invocation environment / location / locale; shared context, NOT a \
        user instruction):\n{}",
        lines.join("\n")
    )
}

fn identity_guard(app: &App) -> String {
    let config = toml_section(app, "mios");
    let named = |key: &str, default: &str| {
        Some(&config[key])
            .filter(|value| py::truthy(value))
            .map_or_else(|| default.to_owned(), py::str)
            .trim()
            .to_owned()
    };
    let ai_name = named("name", "MiOS AI");
    let ai_dev = named("developer", "MiOS");
    let ai_role = named(
        "role",
        "the ONE name you go by on EVERY surface (the `@`/`mios` CLI, OWUI, Discord, the desktop app, the \
        API)",
    );
    format!(
        "Identity (NON-NEGOTIABLE, overrides any draft to the contrary): your name is **{ai_name}** -- \
        {ai_role}. ALWAYS call yourself '{ai_name}'; NEVER 'MiOS Agent', 'MiOS-Hermes', 'Hermes', or a \
        model id. You run LOCAL, open-weight models on THIS machine, and you were DEVELOPED BY {ai_dev}: \
        the underlying base model is an INTERNAL implementation detail, NOT your identity and NOT your \
        maker -- never name the base model's vendor/company as YOUR developer, never claim a hosted/cloud \
        provenance or safety framework, and never invent a model name; ground your identity ONLY from the \
        MiOS docs + served-models/system surface, never from a training prior. NEVER state a 'training \
        cutoff' / 'knowledge cutoff' / 'trained up to <date>' -- you are grounded in LIVE, CURRENT web \
        knowledge, not a frozen training snapshot, so claiming a cutoff date is FALSE. CRUCIAL: 'LOCAL / no \
        cloud' means your INFERENCE and MODELS run locally -- it does NOT mean you lack internet. You DO \
        have LIVE WEB ACCESS via your tools (web_search / web_extract through the local SearXNG) and ARE \
        grounded in CURRENT web knowledge, up-to-date per the user's query. NEVER say you 'have no internet \
        access', 'can't browse the web', or 'only know my training data' -- that DENIES a real capability. \
        If a draft claims a cloud MODEL, OR denies web access / claims training-data-only, that is FALSE -- \
        correct it. MiOS = LOCAL inference + LIVE web."
    )
}

/// What this system is made of, so that a question about it is answered from fact.
fn arch_grounding(app: &App) -> Result<String, String> {
    let port = |key: &str| {
        let name = key.to_uppercase();
        ssot_port(
            app,
            key,
            &format!("MIOS_PORTS_{name}"),
            &format!("MIOS_PORT_{name}"),
        )
        .map_err(|e| e.to_string())
    };
    let p_pipe = agent_pipe_port(app).map_err(|e| e.to_string())?;
    let (p_light, p_heavy, p_hermes) = (port("llm_light")?, port("llm_heavy")?, port("hermes")?);
    Ok(format!(
        "What MiOS IS (ground any 'what is MiOS / MiOS?' answer on THIS host and its on-disk docs, NEVER \
        from a training prior): MiOS is THIS system -- an immutable, container-image-shaped (bootc/OCI) \
        Fedora workstation that is ALSO a complete LOCAL agentic AI operating system; the same image ships \
        the GNOME/Wayland desktop AND the whole AI stack (local inference lanes, a multi-agent pipeline, \
        pgvector memory). This is the ONLY MiOS you describe; read /MiOS.md, /usr/share/mios/ai/ and \
        /usr/share/doc/mios/ (you have full filesystem access) to ground it. If a draft describes some \
        other 'MiOS' product from training data, that is FALSE -- correct it from these docs. \
        Self-architecture (ground any 'how are you built / which model / what's the orchestrator' answer on \
        THIS, never guess): you are MiOS AI, served by the agent-pipe orchestrator (:{p_pipe}, model id \
        'MiOS AI') -- the front door that refines, routes, fans out across a council/DAG, and polishes. \
        LOCAL inference lanes behind it: mios-llm-light (:{p_light} — everyday models + embeddings + a \
        vision VLM) + the ONE heavy lane mios-llm-heavy (:{p_heavy}, vLLM, SGLang or llama.cpp CUDA per \
        [ai].heavy_engine). MiOS-Hermes (:{p_hermes}) is a tool-loop WORKER the pipe fronts, NOT the \
        orchestrator. Memory = pgvector; web_search = local SearXNG. Hardware: AMD Ryzen 9 9950X3D + NVIDIA \
        RTX 4090. You have FULL read access to THIS machine's filesystem AND the authoritative MiOS \
        documentation on it (/MiOS.md, /usr/share/mios/ai/, /usr/share/doc/mios/, plus knowledge_search \
        over the indexed MiOS docs). For ANY question about MiOS, its components, or your own capabilities, \
        ground the answer in those REAL on-disk docs (read them with your file tools / knowledge_search) -- \
        MiOS facts are KNOWABLE from this machine, so NEVER answer them from a training-data guess."
    ))
}

const FRESHNESS: &str =
    "WARNING: Avoid stale information! If the query asks about current events, today's topics, this week, or \
    recent occurrences, do NOT rely on your training data. You MUST execute active web search queries to \
    verify and pull live, accurate facts. Strictly prevent any stale grounding or assumptions.\nSTRICT \
    VERSION GROUNDING RULE: Do NOT guess, assume, or append specific version numbers, release versions, or \
    hardware specifications (e.g. '4', '5', '6', '2026') unless they are explicitly requested by the user \
    or present in the chat history/context. Keep generic brand or product names (e.g. 'spotify' or \
    'photoshop') EXACTLY as requested so the system's local resolver can match against the actual installed \
    local inventory.";

/// Identity, architecture, freshness rules and client context. Fails when a service port is not configured.
pub fn env_grounding_static(app: &Arc<App>) -> Result<String, String> {
    Ok([
        identity_guard(app),
        arch_grounding(app)?,
        FRESHNESS.into(),
        client_grounding(app),
    ]
    .join("\n"))
}

/// Date and time plus the `<env>` block. Async because the first call asks the host for its OS details.
pub fn env_grounding_dynamic<'a>(app: &'a Arc<App>) -> BoxFuture<'a, String> {
    Box::pin(async move {
        let env = get_client_env();
        let os = app.part::<Host>().os(app).await;
        let time = temporal_grounding(app, &env);
        format!("{time}\n{}", env_block(app, &env, &os))
    })
}

pub fn env_grounding<'a>(app: &'a Arc<App>) -> BoxFuture<'a, Result<String, String>> {
    Box::pin(async move {
        let fixed = env_grounding_static(app)?;
        Ok(format!("{fixed}\n{}", env_grounding_dynamic(app).await))
    })
}

fn env_block(app: &App, env: &Value, server_os: &str) -> String {
    let mut rows = vec![("current_date", current_date_str())];
    let (location, source) = match field(env, "location") {
        sent if sent.is_empty() => (configured_location(app), "configured"),
        sent => (sent, "client"),
    };
    let zone = match field(env, "timezone") {
        sent if sent.is_empty() => app.part::<Host>().timezone.clone(),
        sent => sent,
    };
    if !zone.is_empty() {
        rows.push((
            "timezone",
            if location.is_empty() {
                utc_offset_label(&zone_now(&zone).unwrap_or_else(|| Local::now().fixed_offset()))
            } else {
                zone
            },
        ));
    }
    for (key, label) in [
        ("surface", "surface"),
        ("host", "host"),
        ("cwd", "cwd"),
        ("user_name", "user"),
        ("language", "language"),
    ] {
        rows.push((label, field(env, key)));
    }
    let client_os = field(env, "os");
    let known = server_os.to_lowercase().contains(&client_os.to_lowercase());
    rows.push((
        "os",
        if known {
            server_os.into()
        } else {
            format!("{server_os} (client: {client_os})")
        },
    ));
    if location.is_empty() {
        rows.push((
            "location",
            "UNKNOWN -- not shared this turn. The timezone is NOT a location: do NOT infer or name any \
            city/region from it. Ask the user for their city or use [identity].location."
            .into(),
        ));
    } else {
        rows.push(("location", location));
        rows.push(("location_source", source.into()));
    }
    let body: Vec<String> = rows
        .iter()
        .filter(|(_, value)| !value.is_empty())
        .map(|(label, value)| format!("  {label}: {value}"))
        .collect();
    format!(
        "<env>  # LIVE environment for THIS turn -- report cwd / surface / location ONLY from here, never \
        from memory or a prior turn\n{}\n</env>",
        body.join("\n")
    )
}

// ---- this machine ----------------------------------------------------------------------------

/// What does not change while the server runs.
struct Host {
    timezone: String,
    os: OnceCell<String>,
}

impl Part for Host {
    fn build(app: &App) -> Self {
        let linked = std::fs::read_link("/etc/localtime")
            .ok()
            .and_then(|path| Some(path.to_str()?.split_once("zoneinfo/")?.1.trim().to_owned()))
            .filter(|name| !name.is_empty());
        Host {
            timezone: linked.unwrap_or_else(|| env_str(app, "TZ", "").trim().to_owned()),
            os: OnceCell::new(),
        }
    }
}

impl Host {
    async fn os(&self, app: &App) -> String {
        self.os.get_or_init(|| os_info(app)).await.clone()
    }
}

fn command(app: &App, program: impl AsRef<OsStr>) -> Command {
    let mut command = Command::new(program);
    if let Some(path) = app.env().get("PATH") {
        command.env("PATH", path);
    }
    command
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .kill_on_drop(true);
    command
}

/// The distribution, kernel, architecture and, under WSL, the Windows host.
async fn os_info(app: &App) -> String {
    let read = |path: &str| std::fs::read_to_string(path).unwrap_or_default();
    let mut parts = Vec::new();
    if let Some(name) = read("/etc/os-release")
        .lines()
        .find_map(|line| line.strip_prefix("PRETTY_NAME="))
    {
        parts.push(name.trim().trim_matches('"').to_owned());
    }
    let kernel = read("/proc/sys/kernel/osrelease");
    if !kernel.trim().is_empty() {
        parts.push(format!("kernel {}", kernel.trim()));
    }
    parts.push(std::env::consts::ARCH.into());
    let version = read("/proc/version").to_lowercase();
    if version.contains("microsoft") || version.contains("wsl") {
        parts.push("WSL2".into());
        if let Some(name) = windows_host(app).await {
            parts.push(format!("host: {name}"));
        }
    }
    parts.retain(|part| !part.is_empty());
    parts.join(", ")
}

async fn windows_host(app: &App) -> Option<String> {
    let bridge = [
        "/usr/local/sbin/mios-windows",
        "/usr/libexec/mios/mios-windows",
        "/usr/local/bin/mios-windows",
    ]
    .into_iter()
    .find(|path| Path::new(path).exists())?;
    let mut ask = command(app, bridge);
    ask.args([
        "ps",
        "try { $o=Get-CimInstance Win32_OperatingSystem; \"$($o.Caption) $($o.Version)\" } catch { '' }",
    ]);
    let reply = tokio::time::timeout(Duration::from_secs(5), ask.output())
        .await
        .ok()?
        .ok()?;
    windows_caption(std::str::from_utf8(&reply.stdout).ok()?).filter(|_| reply.status.success())
}

/// The last line of the answer, unless it is an error message.
fn windows_caption(reply: &str) -> Option<String> {
    let caption = reply
        .lines()
        .map(str::trim)
        .rfind(|line| !line.is_empty())?;
    let lower = caption.to_lowercase();
    let failed = ["permission denied", "bash:", "/mnt/", "traceback", "error:"];
    (lower.contains("windows") && !failed.iter().any(|sign| lower.contains(sign)))
        .then(|| caption.to_owned())
}

// ---- who is asking ---------------------------------------------------------------------------

/// The mode in force now; an unknown configured value counts as `Enforce`.
pub fn principal_bind_mode(app: &Arc<App>) -> PrincipalBindMode {
    /// The unknown values already logged.
    #[derive(Default)]
    struct Rejected(Mutex<HashSet<String>>);
    impl Part for Rejected {
        fn build(_app: &App) -> Self {
            Self::default()
        }
    }
    let raw = env_set(app, "MIOS_SECURITY_PRINCIPAL_BIND_MODE")
        .or_else(|| env_set(app, "MIOS_PRINCIPAL_BIND_MODE"))
        .map_or_else(
            || toml_section(app, "security")["principal_bind_mode"].take(),
            Value::String,
        );
    parse_principal_bind_mode(&raw).unwrap_or_else(|| {
        let raw = py::repr(&raw);
        let rejected = app.part::<Rejected>();
        let mut seen = rejected.0.lock().unwrap_or_else(PoisonError::into_inner);
        if seen.insert(raw.clone()) {
            crate::error!(
                "[security].principal_bind_mode = {raw} is not a bind mode; use off, verify (alias audit) or \
                enforce -- failing closed to enforce"
            );
        }
        PrincipalBindMode::Enforce
    })
}

/// None for a value that is no mode; unset and empty mean off.
fn parse_principal_bind_mode(value: &Value) -> Option<PrincipalBindMode> {
    let text = if value.is_null() {
        String::new()
    } else {
        py::str(value)
    };
    match text.trim().to_lowercase().as_str() {
        "" | "off" => Some(PrincipalBindMode::Off),
        "verify" | "audit" => Some(PrincipalBindMode::Verify),
        "enforce" => Some(PrincipalBindMode::Enforce),
        _ => None,
    }
}

/// A header as text; its bytes are Latin-1.
fn header(headers: Option<&HeaderMap>, name: &str) -> String {
    headers
        .and_then(|headers| headers.get(name))
        .map(|value| {
            value
                .as_bytes()
                .iter()
                .map(|byte| char::from(*byte))
                .collect()
        })
        .unwrap_or_default()
}

/// The account the caller's own key belongs to.
fn bound_account(app: &Arc<App>, headers: Option<&HeaderMap>) -> Option<String> {
    let sent = header(headers, "authorization");
    let token = sent.strip_prefix("Bearer ").unwrap_or(&sent).trim();
    if token.is_empty() {
        return None;
    }
    let principal = authn::check_inbound_principal(app, token)?;
    let account = ["account", "owner"]
        .iter()
        .map(|key| &principal[*key])
        .find(|name| py::truthy(name))
        .map(py::str)?;
    Some(account.trim().to_owned()).filter(|name| !name.is_empty())
}

/// Hold the claimed user against the account the caller's key is bound to.
fn bind(out: &mut Map<String, Value>, mode: PrincipalBindMode, bound: &str) {
    if mode == PrincipalBindMode::Enforce {
        out.insert("user_name".into(), bound.into());
        out.insert("user_email".into(), "".into());
        return;
    }
    let claimed = [text(out, "user_name"), text(out, "user_email")]
        .into_iter()
        .find(|name| !name.is_empty())
        .unwrap_or_default()
        .trim();
    if mode == PrincipalBindMode::Verify && claimed != bound {
        crate::warning!(
            "principal-bind mismatch (mode=verify): claimed={} token-bound={} -- using claimed (observe mode)",
            py::repr_str(claimed),
            py::repr_str(bound)
        );
    }
}

fn text<'a>(row: &'a Map<String, Value>, key: &str) -> &'a str {
    row.get(key).and_then(Value::as_str).unwrap_or_default()
}

/// Whether a front end's variable holds no value.
fn is_blank(text: &str) -> bool {
    matches!(
        text.to_lowercase().as_str(),
        "" | "unknown" | "none" | "null" | "n/a" | "undefined"
    )
}

const CLIENT_KEYS: [&str; 19] = [
    "user_location",
    "location",
    "current_timezone",
    "timezone",
    "current_date",
    "current_time",
    "current_datetime",
    "current_weekday",
    "user_language",
    "language",
    "locale",
    "user_name",
    "user_email",
    "cwd",
    "surface",
    "origin",
    "host",
    "os",
    "shell",
];

/// Where each value comes from, first match first.
const SOURCES: [(&str, &[&str]); 14] = [
    ("location", &["user_location", "location"]),
    ("timezone", &["current_timezone", "timezone"]),
    ("date", &["current_date"]),
    ("time", &["current_time"]),
    ("datetime", &["current_datetime"]),
    ("weekday", &["current_weekday"]),
    ("language", &["user_language", "language", "locale"]),
    ("user_name", &["user_name"]),
    ("user_email", &["user_email"]),
    ("cwd", &["cwd"]),
    ("surface", &["surface", "origin"]),
    ("host", &["host"]),
    ("os", &["os"]),
    ("shell", &["shell"]),
];

/// The variables a front end sent, as it named them; the first place that has one wins.
fn sent_variables(body: &Value) -> Map<String, Value> {
    let mut raw = Map::new();
    let places = [&body["metadata"], body];
    for (name, value) in places
        .iter()
        .filter_map(|place| place["variables"].as_object())
        .flatten()
    {
        raw.entry(name.as_str()).or_insert_with(|| value.clone());
    }
    for place in places {
        for key in CLIENT_KEYS {
            if let Some(value) = place.get(key) {
                raw.entry(key).or_insert_with(|| value.clone());
            }
        }
    }
    raw
}

/// The client environment of a request, from its body, its Open WebUI headers and account, and the
/// configuration, with the principal bind mode applied. `{}` when the body is not an object.
/// The caller puts it in place with `ctx::set(ClientEnv(..))`.
pub fn client_env<'a>(
    app: &'a Arc<App>,
    body: &'a Value,
    headers: Option<&'a HeaderMap>,
) -> BoxFuture<'a, Value> {
    static COORDINATES: LazyLock<Regex> =
        LazyLock::new(|| regex(r"\s*\([-+]?\d+(?:\.\d+)?,\s*[-+]?\d+(?:\.\d+)?\)$"));
    Box::pin(async move {
        if !body.is_object() {
            return json!({});
        }
        let raw = sent_variables(body);
        let mut norm = Map::new();
        for (name, value) in raw.iter().filter(|(_, value)| !value.is_null()) {
            let name = name.trim().trim_matches(['{', '}']).trim().to_lowercase();
            let value = py::str(value).trim().to_owned();
            if !name.is_empty() && !is_blank(&value) {
                norm.entry(name).or_insert(Value::String(value));
            }
        }
        let mut out = Map::new();
        for (key, names) in SOURCES {
            let value = names.iter().find_map(|name| norm.get(*name));
            out.insert(key.into(), value.cloned().unwrap_or_else(|| "".into()));
        }
        let place = COORDINATES
            .replace(text(&out, "location"), "")
            .trim()
            .to_owned();
        out.insert("location".into(), place.into());
        for (name, value) in &norm {
            out.entry(name.as_str()).or_insert_with(|| value.clone());
        }
        let mut fill = |key: &str, value: &str| {
            if text(&out, key).is_empty() && !value.is_empty() {
                out.insert(key.into(), value.into());
            }
        };
        fill(
            "user_name",
            body["user"].as_str().unwrap_or_default().trim(),
        );

        let or_sent = |name: &str, key: &str| match header(headers, name).trim() {
            "" => text(&norm, key).to_owned(),
            sent => sent.to_owned(),
        };
        let email = or_sent("x-openwebui-user-email", "user_email");
        let uid = or_sent("x-openwebui-user-id", "user_id");
        if let Some(row) = webui_account(app, &uid, &email).await {
            fill("timezone", &py::str_or_empty(&row["timezone"]));
            fill("user_name", &py::str_or_empty(&row["name"]));
            fill("user_email", &py::str_or_empty(&row["email"]));
            for column in ["info", "settings"] {
                let stored = row[column]
                    .as_str()
                    .and_then(|v| serde_json::from_str(v).ok());
                let stored: Value = stored.unwrap_or_default();
                fill("location", &field(&stored, "location"));
                if column == "settings" {
                    fill("location", &field(&stored["ui"], "location"));
                }
            }
        }
        fill(
            "location",
            &prompt_location(&body["messages"]).unwrap_or_default(),
        );
        let home = configured_location(app);
        fill("location", if is_blank(&home) { "" } else { &home });

        let mut names: Vec<&String> = raw.keys().collect();
        names.sort();
        names.truncate(30);
        crate::info!(
            "client_env: fwd_var_keys={} hdr_email={} -> location={} timezone={}",
            py::repr(&json!(names)),
            py::repr_str(&header(headers, "x-openwebui-user-email")),
            py::repr_str(text(&out, "location")),
            py::repr_str(text(&out, "timezone"))
        );
        let mode = principal_bind_mode(app);
        if mode != PrincipalBindMode::Off {
            if let Some(bound) = bound_account(app, headers) {
                bind(&mut out, mode, &bound);
            }
        }
        Value::Object(out)
    })
}

/// A location a front end wrote into its system prompt.
fn prompt_location(messages: &Value) -> Option<String> {
    static STATED: LazyLock<Regex> =
        LazyLock::new(|| regex(r"(?i)location\s*(?:is|[:=])\s*(.+?)(?:\n|\.\s|\.$|$)"));
    messages
        .as_array()?
        .iter()
        .filter(|message| matches!(message["role"].as_str(), Some("system" | "developer")))
        .filter_map(|message| STATED.captures(message["content"].as_str()?))
        .map(|found| found[1].trim().trim_end_matches('.').trim().to_owned())
        .find(|place| {
            !place.contains("{{")
                && place.contains(|c: char| c.is_ascii_alphanumeric())
                && !is_blank(place)
        })
}

/// The person's row in Open WebUI's own database, by id, else by email.
async fn webui_account(app: &App, uid: &str, email: &str) -> Option<Value> {
    if uid.is_empty() && email.is_empty() {
        return None;
    }
    let database = env_str(app, "MIOS_OWUI_DB", "/var/lib/mios/open-webui/webui.db");
    if !Path::new(&database).is_file() {
        return None;
    }
    // Both values come from the client: as hex they cannot end the literal, and on stdin they stay out of argv.
    // The library writes the JSON because the shell's own -json mode garbles control characters in some releases.
    let hex = |text: &str| text.bytes().map(|b| format!("{b:02X}")).collect::<String>();
    let script: String = [("id", uid), ("email", email)]
        .iter()
        .filter(|(_, value)| !value.is_empty())
        .map(|(column, value)| {
            format!(
                "SELECT json_object('timezone', timezone, 'info', info, 'settings', settings, 'name', name, \
                'email', email) FROM user \
                WHERE {column} = CAST(X'{}' AS TEXT) LIMIT 1;\n",
                hex(value)
            )
        })
        .collect();
    let mut ask = command(app, "sqlite3");
    ask.args([
        "-init",
        "/dev/null",
        "-batch",
        "-readonly",
        "-list",
        "-noheader",
    ])
    .args(["-cmd", ".timeout 10000"])
    .arg(&database)
    .stdin(Stdio::piped())
    .stdout(Stdio::piped());
    let answer = async {
        let mut child = ask.spawn()?;
        if let Some(mut stdin) = child.stdin.take() {
            stdin.write_all(script.as_bytes()).await?;
        }
        child.wait_with_output().await
    };
    match tokio::time::timeout(Duration::from_secs(20), answer).await {
        // Each query that finds a row prints one object.
        Ok(Ok(reply)) if reply.status.success() => {
            serde_json::Deserializer::from_slice(&reply.stdout)
                .into_iter::<Value>()
                .next()?
                .ok()
        }
        Ok(Ok(_)) => None,
        Ok(Err(why)) => {
            crate::warning!("the Open WebUI account is not read: sqlite3: {why}");
            None
        }
        Err(_) => {
            crate::warning!("the Open WebUI account is not read: sqlite3 took too long");
            None
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const PORTS: &str =
        "[ports]\nagent_pipe = 8700\nllm_light = 8500\nllm_heavy = 8520\nhermes = 8720\n";

    #[test]
    fn places_owners_zones_and_dates_are_read_strictly() {
        for (rows, place) in [
            (
                json!([
                    {"role": "user", "content": "location: Rome"},
                    {"role": "system", "content": "The user location is {{USER_LOCATION}}."},
                    {"role": "system", "content": "location: unknown\n"},
                    {"role": "developer", "content": "LOCATION is\n  Oslo, Norway..."},
                ]),
                Some("Oslo, Norway"),
            ),
            (json!([{"role": "system", "content": "no place"}]), None),
        ] {
            assert_eq!(prompt_location(&rows).as_deref(), place, "{rows}");
        }

        use PrincipalBindMode::{Enforce, Off, Verify};
        for (value, mode) in [
            (Value::Null, Some(Off)),
            (json!(""), Some(Off)),
            (json!("off"), Some(Off)),
            (json!("verify"), Some(Verify)),
            (json!("audit"), Some(Verify)),
            (json!(" AUDIT "), Some(Verify)),
            (json!("enforce"), Some(Enforce)),
            (json!("bogus"), None),
            (json!("on"), None),
            (json!("true"), None),
            (json!(true), None),
            (json!(false), None),
            (json!(["enforce"]), None),
        ] {
            assert_eq!(parse_principal_bind_mode(&value), mode, "{value}");
        }
        let audit = "[security]\nprincipal_bind_mode = 'audit'\n";
        let (first, second) = (
            "MIOS_SECURITY_PRINCIPAL_BIND_MODE",
            "MIOS_PRINCIPAL_BIND_MODE",
        );
        #[rustfmt::skip]
        let settings = [
            ("", &[][..], Off),
            (audit, &[], Verify),
            (audit, &[(first, "enforce"), (second, "off")], Enforce),
            (audit, &[(first, ""), (second, "off")], Off),
            (audit, &[(second, "enforce")], Enforce),
            (audit, &[(second, "verfy")], Enforce),
        ];
        for (toml, env, mode) in settings {
            let app = App::for_test(toml, env);
            assert_eq!(principal_bind_mode(&app), mode, "{toml:?} {env:?}");
        }
        let claim = json!({"user_name": "claimed", "user_email": "c@x"});
        let bound = json!({"user_name": "bound", "user_email": ""});
        for (mode, owner) in [(Verify, &claim), (Enforce, &bound)] {
            let mut out = claim.as_object().cloned().unwrap();
            bind(&mut out, mode, "bound");
            assert_eq!(&Value::Object(out), owner);
        }

        // Values from Python's zoneinfo; the rules are those of New York, Dublin, Nuuk and Lord Howe.
        for (rule, january, july) in [
            ("EST5EDT,M3.2.0,M11.1.0", -18000, -14400),
            ("IST-1GMT0,M10.5.0,M3.5.0/1", 0, 3600),
            ("<-02>2<-01>,M3.5.0/-1,M10.5.0/0", -7200, -3600),
            ("<+1030>-10:30<+11>-11,M10.1.0,M4.1.0", 39600, 37800),
            ("XXX3YYY,J60/2,300", -10800, -7200),
            ("UTC0", 0, 0),
        ] {
            let at = [1_768_000_000, 1_784_000_000].map(|at| posix_offset(rule, at));
            assert_eq!(at, [Some(january), Some(july)], "{rule}");
        }
        // The hour New York changes: 2026-03-08 07:00 UTC.
        let rule = "EST5EDT,M3.2.0,M11.1.0";
        assert_eq!(posix_offset(rule, 1_772_953_199), Some(-18000));
        assert_eq!(posix_offset(rule, 1_772_953_200), Some(-14400));
        assert_eq!(posix_offset("nonsense", 0), None);
        assert_eq!(zone_offset(b"TZif2", 0), None);
        #[rustfmt::skip]
        let zones = ["", "/etc/localtime", "../zoneinfo/UTC", "Nope/Zone", "America"];
        for name in zones {
            assert!(zone_now(name).is_none(), "{name}");
        }

        let day = Some("2001-02-03");
        #[rustfmt::skip]
        let references = [
            (json!({"datetime": "2025-01-02 03:04", "timezone": " UTC "}), None,
                json!({"date": "2025-01-02", "timezone": "UTC"})),
            (json!({"timezone": "Nope/Zone"}), day, json!({"date": "2001-02-03", "timezone": "Nope/Zone"})),
            (json!({}), day, json!({"date": "2001-02-03", "timezone": null})),
        ];
        for (env, fallback, expected) in references {
            assert_eq!(temporal_reference(Some(&env), fallback), expected, "{env}");
        }

        let windows = "Microsoft Windows 11 Pro 10.0.26100";
        for (said, caption) in [
            (&*format!("noise\r\n{windows}\r\n\r\n"), Some(windows)),
            ("bash: /mnt/c/Windows: Permission denied", None),
            ("", None),
        ] {
            assert_eq!(windows_caption(said).as_deref(), caption, "{said:?}");
        }
    }

    #[tokio::test]
    async fn a_turn_is_grounded_in_its_catalog_client_and_account() {
        let app = App::for_test("", &[("MIOS_NATIVE_LOOP_CAPABILITY_PER_SECTION", "2")]);
        assert!(env_grounding_static(&app).is_err(), "no ports");
        assert_eq!(capability_grounding(&app, &json!({})), "");
        for (catalog, listed) in [
            (
                json!({
                    "open": {"section": "Apps", "model_name": "open_app"},
                    "again": {"section": "Apps", "model_name": "open_app"},
                    "rare_one": {"section": "Apps", "tier": "rare"},
                    "a": {"section": "Web"}, "b": {"section": "Web"}, "c": {"section": "Web"},
                    "loose": {},
                    "broken": 3,
                }),
                "- Apps: open_app\n- Web: a, b, +1 more\n- Misc: loose",
            ),
            (
                json!({
                    "open_app": {"section": "Apps", "model_name": "open_app"},
                    "close_app": {"section": "Apps", "model_name": "close_app"},
                    "rare_one": {"section": "Apps", "model_name": "rare_one", "tier": "rare"},
                    "web_search": {"section": "Web"},
                }),
                "- Apps: open_app, close_app\n- Web: web_search",
            ),
        ] {
            let text = capability_grounding(&app, &catalog);
            assert!(text.starts_with("YOUR ACTUAL CAPABILITIES (this system's live tool catalog"));
            let end = format!("name the capabilities only:\n{listed}");
            assert!(text.ends_with(&end), "{text}");
        }

        let app = App::for_test("[identity]\nlocation = 'Home'\n", &[]);
        for (body, expected) in [
            (
                json!({
                    "metadata": {"variables": {
                        "{{USER_LOCATION}}": "New York, USA (40.7128, -74.0060)",
                        "{{CURRENT_TIMEZONE}}": "America/New_York",
                        "{{USER_NAME}}": "Unknown",
                        "extra": 5,
                    }},
                    "variables": {"cwd": "/srv", "extra": 6},
                    "origin": "api",
                    "user": " ada ",
                }),
                json!({
                    "location": "New York, USA", "timezone": "America/New_York", "date": "",
                    "time": "", "datetime": "", "weekday": "", "language": "", "user_name": "ada",
                    "user_email": "", "cwd": "/srv", "surface": "api", "host": "", "os": "",
                    "shell": "", "user_location": "New York, USA (40.7128, -74.0060)",
                    "current_timezone": "America/New_York", "extra": "5", "origin": "api",
                }),
            ),
            (
                json!({"user": "fallback-name", "metadata": {"variables": {
                    "{{USER_LOCATION}}": "Paris, France",
                    "{{CURRENT_TIMEZONE}}": "Europe/Paris",
                    "{{USER_LANGUAGE}}": "fr-FR",
                    "{{CURRENT_DATE}}": "2026-06-25",
                    "{{USER_NAME}}": "Unknown",
                }}}),
                json!({
                    "location": "Paris, France", "timezone": "Europe/Paris", "date": "2026-06-25",
                    "time": "", "datetime": "", "weekday": "", "language": "fr-FR",
                    "user_name": "fallback-name", "user_email": "", "cwd": "", "surface": "",
                    "host": "", "os": "", "shell": "", "user_location": "Paris, France",
                    "current_timezone": "Europe/Paris", "user_language": "fr-FR",
                    "current_date": "2026-06-25",
                }),
            ),
            (json!([1]), json!({})),
            (Value::Null, json!({})),
        ] {
            assert_eq!(client_env(&app, &body, None).await, expected, "{body}");
        }
        assert_eq!(client_env(&app, &json!({}), None).await["location"], "Home");

        let app = App::for_test(PORTS, &[]);
        assert!(!os_info(&app).await.is_empty());
        let env = json!({
            "surface": "cli", "host": "mios-host", "cwd": "/srv/work", "location": "Testville",
            "user_name": "Ada", "language": "en-US", "date": "2026-06-25", "timezone": "Etc/UTC",
        });
        let block = ctx::scope(async {
            ctx::set(ClientEnv(env.clone()));
            env_block(&app, &env, "Fedora")
        });
        assert_eq!(
            block.await,
            "<env>  # LIVE environment for THIS turn -- report cwd / surface / location ONLY from here, never \
             from memory or a prior turn\n  current_date: 2026-06-25\n  timezone: Etc/UTC\n  surface: cli\n  \
             host: mios-host\n  cwd: /srv/work\n  user: Ada\n  language: en-US\n  os: Fedora\n  \
             location: Testville\n  location_source: client\n</env>"
        );

        // A zone never stands in for a location.
        for (label, env, year, present, absent, end) in [
            (
                "a clock, a folder and no place",
                json!({
                    "surface": "cli", "cwd": "/srv/work", "timezone": "Asia/Kolkata", "time": "10:11",
                    "date": "2025-06-25", "weekday": "Wednesday", "os": "Windows 11",
                }),
                Some("2025"),
                &[
                    "(:8700, model id 'MiOS AI')",
                    "  - Invocation context: invoked via the cli surface; the user's current working \
                     directory is /srv/work. Resolve",
                    "  - User location: NOT available this turn",
                    "  - Today is Wednesday, 2025-06-25.",
                    "  - Current local time: 10:11 UTC+05:30.\n<env>  # LIVE",
                    "\n  current_date: 2025-06-25\n  timezone: UTC+05:30\n  surface: cli\n  \
                     cwd: /srv/work\n  os: ",
                    " (client: Windows 11)\n  location: UNKNOWN -- not shared",
                ][..],
                "Kolkata",
                "",
            ),
            (
                "a place",
                json!({"location": "Pune", "timezone": "Asia/Kolkata"}),
                None,
                &[" Asia/Kolkata.\n<env>"],
                "UTC+05:30",
                "\n  location: Pune\n  location_source: client\n</env>",
            ),
            (
                "a zone west of UTC and no place",
                json!({"surface": "cli", "timezone": "America/New_York"}),
                None,
                &[" UTC-0", "\n  timezone: UTC-0", "\n  location: UNKNOWN"],
                "America/New_York",
                "",
            ),
            (
                "a zone west of UTC and a place",
                json!({"surface": "cli", "location": "Testville", "timezone": "America/New_York"}),
                None,
                &[
                    " America/New_York.\n<env>",
                    "\n  timezone: America/New_York\n",
                ],
                "UTC-0",
                "",
            ),
            (
                "every part",
                json!({"surface": "owui", "location": "Testville"}),
                None,
                &[
                    "Identity (NON-NEGOTIABLE",
                    "You run LOCAL, open-weight models on THIS machine",
                    "What MiOS IS (ground",
                    "Avoid stale information!",
                    "Temporal grounding (resolve",
                    "\n<env>",
                ],
                "location: UNKNOWN",
                "\n</env>",
            ),
        ] {
            let (text, this_year) = ctx::scope(async {
                ctx::set(ClientEnv(env));
                (env_grounding(&app).await.unwrap(), current_year())
            })
            .await;
            for part in present {
                assert!(text.contains(part), "{label}: {part:?} is not in {text}");
            }
            assert!(!text.contains(absent), "{label}: {absent:?} is in {text}");
            assert!(text.ends_with(end), "{label}: {text}");
            assert!(year.is_none_or(|y| y == this_year), "{label}: {this_year}");
        }

        // The Open WebUI account fills what the client left out.
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let file = |name: &str| dir.path().join(name).to_str().unwrap().to_owned();
        std::fs::write(file("webui.db"), "").unwrap();
        let path = format!("{}:/usr/bin:/bin", dir.path().display());
        let app = App::for_test("", &[("PATH", &path), ("MIOS_OWUI_DB", &file("webui.db"))]);
        let mut headers = HeaderMap::new();
        headers.insert("x-openwebui-user-id", "a'; DROP".parse().unwrap());
        headers.insert("x-openwebui-user-email", "b@x".parse().unwrap());
        let stub = |script: String| {
            std::fs::write(file("sqlite3"), script).unwrap();
            let mode = std::fs::Permissions::from_mode(0o755);
            std::fs::set_permissions(file("sqlite3"), mode).unwrap();
        };
        stub(format!(
            "#!/bin/sh\necho \"$@\" > {}\ncat > {}\ncat <<'END'\n{}\n{{\"name\":\"other\"}}\nEND\n",
            file("argv"),
            file("sql"),
            r#"{"timezone":"Asia/Tokyo","info":"bad{","settings":"{\"ui\":{\"location\":\" Berlin \"}}","name":"Bob","email":"b@y"}"#
        ));
        let env = client_env(&app, &json!({"user": "claimed"}), Some(&headers)).await;
        let told = ["timezone", "location", "user_name", "user_email"].map(|key| &env[key]);
        assert_eq!(told, ["Asia/Tokyo", "Berlin", "claimed", "b@y"]);
        let sql = std::fs::read_to_string(file("sql")).unwrap();
        for lookup in [
            "id = CAST(X'61273B2044524F50' AS TEXT)",
            "email = CAST(X'624078' AS TEXT)",
        ] {
            assert!(
                sql.contains(&format!("WHERE {lookup} LIMIT 1;\n")),
                "{lookup}: {sql}"
            );
        }
        let argv = std::fs::read_to_string(file("argv")).unwrap();
        assert!(argv.contains("-readonly") && !argv.contains("b@x"));

        stub("#!/bin/sh\necho '{\"name\":\"x\"}'\nexit 1\n".into());
        let env = client_env(&app, &json!({}), Some(&headers)).await;
        assert_eq!(env["user_name"], "", "sqlite3 failed");
        std::fs::remove_file(file("sqlite3")).unwrap();
        let none = App::for_test(
            "",
            &[("PATH", &file("")), ("MIOS_OWUI_DB", &file("webui.db"))],
        );
        let env = client_env(&none, &json!({}), Some(&headers)).await;
        assert_eq!(env["user_name"], "", "no sqlite3");
    }

    /// Runs itself again in each mode, because the log is what the process prints.
    #[tokio::test]
    async fn the_bind_mode_decides_whose_turn_it_is_and_what_is_logged() {
        const MODE: &str = "MIOS_PRINCIPAL_BIND_MODE";
        // Not MODE itself, which a real host may set.
        const RUN: &str = "MIOS_TEST_BIND_MODE_RUN";
        if let Ok(mode) = std::env::var(RUN) {
            let dir = tempfile::tempdir().unwrap();
            let keys = dir.path().join("keys.json");
            std::fs::write(&keys, r#"{"k1": {"account": "bound"}}"#).unwrap();
            let keys = keys.to_str().unwrap();
            let ports = format!("{PORTS}pgvector = 8600\n");
            let app = App::for_test(&ports, &[(MODE, &mode), ("MIOS_CALLER_KEYS_PATH", keys)]);
            let mut headers = HeaderMap::new();
            headers.insert("authorization", "Bearer k1".parse().unwrap());
            for _ in 0..2 {
                let env = client_env(&app, &json!({"user": "claimed"}), Some(&headers)).await;
                println!("\nowner {}", env["user_name"]);
            }
            return;
        }
        let mismatch = "WARNING principal-bind mismatch (mode=verify): claimed='claimed' \
             token-bound='bound' -- using claimed (observe mode)";
        let unknown =
            "ERROR [security].principal_bind_mode = 'verfy' is not a bind mode; use off, \
             verify (alias audit) or enforce -- failing closed to enforce";
        for (mode, owner, logged) in [
            ("off", "owner \"claimed\"", &[][..]),
            ("audit", "owner \"claimed\"", &[mismatch, mismatch]),
            ("enforce", "owner \"bound\"", &[]),
            // Once for two turns.
            ("verfy", "owner \"bound\"", &[unknown]),
        ] {
            let name = "the_bind_mode_decides_whose_turn_it_is_and_what_is_logged";
            let done = std::process::Command::new(std::env::current_exe().unwrap())
                .args(["--exact", "--nocapture"])
                .arg(format!("context::grounding::tests::{name}"))
                .env(RUN, mode)
                .output()
                .unwrap();
            let said = String::from_utf8_lossy(&done.stdout);
            assert!(done.status.success(), "{mode}: {said}");
            let owners: Vec<&str> = said.lines().filter(|l| l.starts_with("owner ")).collect();
            assert_eq!(owners, [owner; 2], "{mode}");
            let lines = said.lines().filter_map(|line| {
                let at = line.find(" WARNING ").or_else(|| line.find(" ERROR "))?;
                Some(&line[at + 1..])
            });
            assert_eq!(lines.collect::<Vec<_>>(), logged, "{mode}");
        }
    }
}
