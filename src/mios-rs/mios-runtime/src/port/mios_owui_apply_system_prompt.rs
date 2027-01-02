// AI-hint: Creates or updates the native MiOS workspace model in Open WebUI, reroutes its legacy aliases to it, and applies the managed tool-search settings.
// AI-related: usr/share/mios/open-webui/system-prompts/mios-agent.md, usr/libexec/mios/mios-hermes-firstboot, usr/libexec/mios/mios-suggestion-refresh, usr/libexec/mios/mios-owui-install-pipe, usr/share/mios/mios.toml [owui]
//! Existing parameters, metadata and prompts that are not MiOS-managed are kept, as are other presets and all chats.
use crate::{
    shared::{
        mios_credentials::{operator_load, surface_password, RANDOM_OPT_IN},
        mios_owui_accounts::admin_session,
        sqlite::{first, Sqlite},
    },
    support::{at, config, http, quiet_pipe, Json, Outcome},
};
use mios_resolver::runtime;
use sha2::{Digest, Sha256};
use std::{
    env, fs,
    path::{Path, PathBuf},
    time::Duration,
};

pub const TOOLS: &[crate::Tool] = &[("mios-owui-apply-system-prompt", main)];

const PROMPT: &str = "/usr/share/mios/open-webui/system-prompts/mios-agent.md";
const MARKER: &str = "MiOS-managed";
const DESCRIPTION: &str = "MiOS AI -- the local agentic AI of this MiOS workstation (front-door agent-pipe over local inference lanes + live web).";
const DB: &str = "/var/lib/mios/open-webui/webui.db";
const PIPE: &str = "/usr/share/mios/owui/pipes/mios_agent_pipe.py";
/// SHA-256 of the pipes that MiOS shipped before: a machine still has the one it was set up with.
const SHIPPED_PIPES: [&str; 2] = [
    "5e1182ad72249ad6ed9636ccfd4e3a4bdcccdecf354578e695999835d8422c9b",
    "aa7a32403a2a2e4c372db52ea4ce1e166cf3b06180165ea81a06bb27cd6aed4e",
];
/// The compatibility aliases that earlier releases made beside the legacy model name.
const ALIASES: [&str; 2] = ["mios-agent", "mios_agent.mios-agent"];
#[rustfmt::skip]
const CAPABILITIES: [&str; 10] = [
    "file_context", "vision", "file_upload", "web_search", "code_interpreter", "terminal", "citations",
    "status_updates", "usage", "builtin_tools",
];
const MODEL: &str = "id,name,base_model_id,meta,params,is_active";
const FUNCTION: &str = "id,name,content,type,is_active,is_global";

/// Why it stopped: "HTTP <status>" or a fixed text. Bodies, addresses and other programs' errors can hold secrets, so
/// they never get in here.
#[derive(Debug)]
struct Wrong(String);
type Res<T> = Result<T, Wrong>;

impl std::fmt::Display for Wrong {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}
impl std::error::Error for Wrong {}

fn wrong(why: &str) -> Wrong {
    Wrong(why.into())
}

fn ensure(holds: bool, why: &str) -> Res<()> {
    holds.then_some(()).ok_or_else(|| wrong(why))
}

fn setting(name: &str) -> Res<String> {
    let value = runtime::require(name).ok();
    // The environment may hold a value as mios.toml writes it, naming other settings.
    let value = value.and_then(|value| runtime::expand_refs(&value).ok());
    value.ok_or_else(|| Wrong(format!("{name} is not set")))
}

/// Every line end becomes a plain one, so that a checkout with other line ends still matches what Open WebUI holds.
fn read(path: &Path) -> Res<String> {
    let text = fs::read_to_string(path);
    let text = text.map_err(|_| wrong("a MiOS source file cannot be read"))?;
    Ok(text.replace("\r\n", "\n").replace('\r', "\n"))
}

fn log(message: &str) {
    eprintln!("[mios-owui-apply-system-prompt] {message}");
}

fn main(args: &[String]) -> i32 {
    quiet_pipe();
    let args: Vec<_> = args.iter().map(String::as_str).collect();
    let write = match args[..] {
        ["--tool-visibility-only", ref rest @ ..] => return tool_visibility(rest),
        [] | ["--identity-only"] => true,
        ["--identity-plan"] => false,
        _ => {
            log("usage: mios-owui-apply-system-prompt [--identity-plan|--identity-only|--tool-visibility-only]");
            return 2;
        }
    };
    let named = |name| env::var(name).unwrap_or_default();
    let sources = [
        named("MIOS_OWUI_SYSTEM_PROMPT_SRC"),
        PROMPT.into(),
        named("MIOS_REPO") + PROMPT,
    ];
    let Some(prompt) = sources.iter().map(PathBuf::from).find(|p| p.is_file()) else {
        log("canonical system-prompt source unavailable");
        return 2;
    };
    match workspace(prompt, write) {
        Ok(done) if write => log(&done),
        Ok(plan) => println!("{plan}"),
        Err(why) => {
            log(&format!(
                "workspace model configuration failed ({why}); existing accounts preserved"
            ));
            return 1;
        }
    }
    0
}

fn workspace(prompt: PathBuf, write: bool) -> Res<String> {
    let wanted = Workspace::from(setting, prompt)?;
    wanted.seed(&OpenWebUi::sign_in(true)?, write)
}

/// The operator's own session at `base`.
fn password_session(base: String, data: &toml::Value) -> Outcome<(String, Json)> {
    let password = surface_password("owui", data)?.value;
    if password.is_empty() || password == RANDOM_OPT_IN {
        return Err(wrong("existing Open WebUI credential unavailable").into());
    }
    let email = at(data, "identity.email").and_then(toml::Value::as_str);
    let email = email.ok_or_else(|| wrong("identity.email is not set"))?;
    let form = dict([("email", string(email)), ("password", Json::Str(password))]);
    let token = String::new();
    let session = OpenWebUi { base, token };
    let answer = session.request("/api/v1/auths/signin", Some(&form))?;
    Ok((session.base, answer))
}

struct OpenWebUi {
    base: String,
    token: String,
}

impl OpenWebUi {
    /// Both commands need a session; only the workspace one insists that it is an administrator's.
    fn sign_in(as_admin: bool) -> Res<Self> {
        let with_password = || -> Outcome<(String, Json)> {
            password_session(setting("MIOS_URLS_OPEN_WEBUI")?, &operator_load()?.data)
        };
        let (base, session) = admin_session(with_password).map_err(|error| {
            let ours = error.downcast::<Wrong>().map(|why| *why);
            ours.unwrap_or_else(|_| wrong("no administrator session"))
        })?;
        let token = text(&session, "token");
        ensure(
            !token.is_empty() && (!as_admin || text(&session, "role") == "admin"),
            "authentication returned no session",
        )?;
        let token = token.to_owned();
        Ok(OpenWebUi { base, token })
    }

    fn fetch(&self, path: &str, payload: Option<&Json>) -> Res<String> {
        let bearer = format!("Bearer {}", self.token);
        let mut headers = vec![("Content-Type", "application/json")];
        if !self.token.is_empty() {
            headers.push(("Authorization", &bearer));
        }
        let url = self.base.trim_end_matches('/').to_owned() + path;
        let method = if payload.is_some() { "POST" } else { "GET" };
        let body = payload.map(|payload| payload.dumps(false, true));
        let body = body.as_deref().map(str::as_bytes);
        let reply = http(method, &url, &headers, body, Duration::from_secs(20))
            .map_err(|_| wrong("Open WebUI does not answer"))?;
        if !(200..300).contains(&reply.status) {
            return Err(Wrong(format!("HTTP {}", reply.status)));
        }
        String::from_utf8(reply.body).map_err(|_| wrong("an answer is not text"))
    }

    fn request(&self, path: &str, payload: Option<&Json>) -> Res<Json> {
        Json::parse(&self.fetch(path, payload)?).map_err(|_| wrong("an answer is not JSON"))
    }

    fn model(&self, id: &str) -> Res<Option<Json>> {
        match self.fetch(&format!("/api/v1/models/model?id={}", query_text(id)), None) {
            Err(why) if why.0 == "HTTP 404" => Ok(None),
            // It is written back, so it must be held unchanged.
            answer => match Json::parse_exact(&answer?) {
                Ok(Json::Null) => Ok(None),
                Ok(model @ Json::Dict(_)) => Ok(Some(model)),
                _ => Err(wrong("a workspace model cannot be read")),
            },
        }
    }

    /// Proves that the native provider at `endpoint` serves `model_id`.
    fn verify_provider(&self, model_id: &str, endpoint: &str) -> Res<()> {
        let config = self.request("/openai/config", None)?;
        let models = self.request("/openai/models", None)?;
        let Some(Json::List(models)) = models.get("data") else {
            return Err(wrong("native provider model catalogue unavailable"));
        };
        let mut found = models.iter().filter(|m| text(m, "id") == model_id);
        let (Some(model), None) = (found.next(), found.next()) else {
            return Err(wrong("canonical provider model is missing or duplicated"));
        };
        let url = match (model.get("urlIdx"), config.get("OPENAI_API_BASE_URLS")) {
            (Some(Json::Int(index)), Some(Json::List(urls))) => {
                usize::try_from(*index).ok().and_then(|i| urls.get(i))
            }
            _ => None,
        };
        let served = url.and_then(Json::as_str).and_then(provider);
        ensure(
            served.is_some() && served == provider(endpoint),
            "canonical model belongs to another provider",
        )
    }
}

/// Scheme, host and port of a provider's /v1 address, every name of this machine being one. None for any other address.
fn provider(url: &str) -> Option<(String, String, u16)> {
    let address: ureq::http::Uri = url.parse().ok()?;
    let scheme = address.scheme_str()?.to_lowercase();
    let default = match scheme.as_str() {
        "http" => 80,
        "https" => 443,
        _ => return None,
    };
    let plain = address.path().trim_end_matches('/') == "/v1"
        && address.query().unwrap_or_default().is_empty()
        && !url.contains(['#', '@']);
    let host = match address.host()?.to_lowercase().as_str() {
        "localhost" | "127.0.0.1" | "[::1]" | "host.containers.internal" => "loopback".into(),
        host => host.to_owned(),
    };
    let port = address.port_u16().filter(|port| *port != 0);
    plain.then(|| (scheme, host, port.unwrap_or(default)))
}

struct Workspace {
    model_id: String,
    display: String,
    legacy_id: String,
    endpoint: String,
    prompt: PathBuf,
    db: PathBuf,
    pipe: PathBuf,
    shipped: &'static [&'static str],
}

/// Rows to change, each with the text of all its columns when it was planned.
#[derive(Debug, Default)]
struct Plan {
    aliases: Vec<(String, String)>,
    unmanaged: Vec<String>,
    function: Option<String>,
}

impl Workspace {
    fn from(setting: impl Fn(&str) -> Res<String>, prompt: PathBuf) -> Res<Self> {
        let model_id = setting("MIOS_OWUI_MODEL_ID")?;
        ensure(
            !model_id.contains(char::is_whitespace),
            "workspace model ID contains whitespace",
        )?;
        Ok(Workspace {
            display: setting("MIOS_OWUI_DISPLAY_NAME")?,
            legacy_id: setting("MIOS_AI_AGENT_MODEL")?,
            endpoint: setting("MIOS_AI_ENDPOINT")?,
            db: env::var("MIOS_OWUI_DB")
                .unwrap_or_else(|_| DB.into())
                .into(),
            pipe: PIPE.into(),
            shipped: &SHIPPED_PIPES,
            model_id,
            prompt,
        })
    }

    /// Makes the workspace model and its aliases what they should be, or only reports what that would change.
    fn seed(&self, ui: &OpenWebUi, write: bool) -> Res<String> {
        ui.verify_provider(&self.model_id, &self.endpoint)?;
        let existing = ui.model(&self.model_id)?;
        let legacy = if existing.is_none() && self.legacy_id != self.model_id {
            ui.model(&self.legacy_id)?
        } else {
            None
        };
        let base = existing.as_ref().and_then(|m| m.get("base_model_id"));
        if let Some(base) = base.filter(|base| **base != Json::Null) {
            ensure(
                [&*self.model_id, &*self.legacy_id]
                    .map(Some)
                    .contains(&base.as_str()),
                "canonical workspace belongs to another preset route",
            )?;
        }
        let reference = existing.as_ref().or(legacy.as_ref());
        // While the canonical workspace is disabled the aliases stay visible.
        let hide = reference.is_none_or(|m| m.get("is_active") != Some(&Json::Bool(false)));
        let plan = self.plan(hide)?;
        let images = ui.request("/api/v1/images/config", None)?;
        let images = images.get("ENABLE_IMAGE_GENERATION") == Some(&Json::Bool(true));
        let candidate = self.candidate(existing.as_ref(), reference, images)?;
        let agrees = |model: &Json, key: &str, value: &Json| {
            same(model.get(key).unwrap_or(&Json::Null), value)
        };
        let unchanged = existing
            .as_ref()
            .is_some_and(|model| candidate.iter().all(|(k, v)| agrees(model, k, v)));
        if !write {
            let aliases = plan.aliases.iter().map(|alias| string(&alias.0));
            let unmanaged = plan.unmanaged.iter().map(|id| string(id));
            return Ok(dict([
                ("model_id", string(&self.model_id)),
                ("canonical_update", Json::Bool(!unchanged)),
                ("aliases", Json::List(aliases.collect())),
                ("retire_legacy_pipe", Json::Bool(plan.function.is_some())),
                ("unmanaged_presets", Json::List(unmanaged.collect())),
                ("verified", Json::Bool(false)),
            ])
            .dumps(false, true));
        }
        if !unchanged {
            let now = ui.model(&self.model_id)?;
            ensure(
                match (&now, &existing) {
                    (Some(now), Some(then)) => same(now, then),
                    (now, then) => now.is_none() && then.is_none(),
                },
                "canonical workspace changed concurrently",
            )?;
            let route = match existing {
                Some(_) => "/api/v1/models/model/update",
                None => "/api/v1/models/create",
            };
            ui.request(route, Some(&Json::Dict(candidate.clone())))?;
            let after = ui.model(&self.model_id)?;
            let kept = |after: &Json| {
                candidate.iter().all(|(key, value)| match value {
                    // The API may add optional null fields to the metadata; what was given must survive.
                    Json::Dict(meta) if key == "meta" => {
                        let got = after.get("meta").unwrap_or(&Json::Null);
                        meta.iter().all(|(k, v)| agrees(got, k, v))
                    }
                    _ => agrees(after, key, value),
                })
            };
            ensure(
                after.as_ref().is_some_and(kept),
                "workspace model update verification failed",
            )?;
        }
        if !plan.aliases.is_empty() || plan.function.is_some() {
            ui.verify_provider(&self.model_id, &self.endpoint)?;
            self.apply(&plan, hide)?;
            ui.request("/api/models?refresh=true", None)?;
            let left = self.plan(hide)?;
            ensure(
                left.aliases.is_empty() && left.function.is_none(),
                "legacy identity verification failed",
            )?;
        }
        Ok(match (unchanged, existing) {
            (true, _) => "workspace model already configured",
            (_, Some(_)) => "workspace model updated",
            _ => "workspace model created; legacy row preserved",
        }
        .into())
    }

    /// The fields the workspace model should have: those of `reference`, or MiOS's own for a first one.
    fn candidate(
        &self,
        existing: Option<&Json>,
        reference: Option<&Json>,
        images: bool,
    ) -> Res<Vec<(String, Json)>> {
        let yes = Json::Bool(true);
        let first;
        let model = match reference {
            Some(model) => model,
            None => {
                let mut features = vec![string("web_search")];
                features.extend(images.then(|| string("image_generation")));
                let meta = dict([
                    ("profile_image_url", string("/static/favicon.png")),
                    ("description", string(DESCRIPTION)),
                    ("capabilities", dict(CAPABILITIES.map(|c| (c, yes.clone())))),
                    ("suggestion_prompts", Json::Null),
                    ("tags", Json::List(Vec::new())),
                    ("defaultFeatureIds", Json::List(features)),
                ]);
                let params = dict([("system", Json::Str(read(&self.prompt)?))]);
                first = dict([("params", params), ("meta", meta), ("is_active", yes)]);
                &first
            }
        };
        let mut fields: Vec<_> = ["meta", "params", "access_grants", "is_active"]
            .iter()
            .filter_map(|key| Some((key.to_string(), model.get(key)?.clone())))
            .collect();
        let name = match existing {
            Some(model) => model.get("name").cloned(),
            None => Some(string(&self.display)),
        };
        fields.extend([
            ("id".into(), string(&self.model_id)),
            (
                "name".into(),
                name.ok_or_else(|| wrong("the workspace has no name"))?,
            ),
            ("base_model_id".into(), Json::Null),
        ]);
        let params = fields.iter_mut().find(|row| row.0 == "params");
        if let (Some(_), Some((_, params))) = (existing, params) {
            ensure(
                matches!(params, Json::Dict(_)),
                "the workspace has fields of another shape",
            )?;
            if text(params, "system").contains(MARKER) {
                *entry(params, "system")? = Json::Str(read(&self.prompt)?);
            }
        }
        let meta = fields.iter_mut().find(|row| row.0 == "meta");
        let (_, meta) = meta.ok_or_else(|| wrong("the workspace has no metadata"))?;
        *entry(meta, "hidden")? = Json::Bool(false);
        if meta.get("description").is_none() {
            *entry(meta, "description")? = string(DESCRIPTION);
        }
        if meta.get("capabilities").is_none() {
            *entry(meta, "capabilities")? = Json::Dict(Vec::new());
        }
        // An operator who switched it off for this workspace keeps it off when images become available.
        if !images || reference.is_none() {
            *entry(entry(meta, "capabilities")?, "image_generation")? = Json::Bool(images);
        }
        if !images && meta.get("defaultFeatureIds").is_some() {
            let features = entry(meta, "defaultFeatureIds")?;
            match features {
                Json::List(ids) => ids.retain(|id| id.as_str() != Some("image_generation")),
                _ => *features = Json::List(Vec::new()),
            }
        }
        Ok(fields)
    }

    /// Finds the aliases and the pipe that are provably MiOS's own. The API refuses historical IDs with spaces, so
    /// these rows are read and changed in the database itself.
    fn plan(&self, hide: bool) -> Res<Plan> {
        ensure(self.db.is_file(), "workspace database unavailable")?;
        let mut ids = vec![self.legacy_id.as_str()];
        ids.extend(ALIASES.iter().filter(|id| **id != self.legacy_id));
        ids.retain(|id| *id != self.model_id);
        let mut script = String::new();
        for id in &ids {
            script += &format!(
                "SELECT hex(json_array({},id,name,base_model_id,meta)) FROM model WHERE id={};\n",
                columns(MODEL),
                literal(id)
            );
        }
        script += &format!(
            "SELECT hex(json_array({},'',name,content,type)) FROM function WHERE id='mios_agent' AND (is_active OR is_global);\n",
            columns(FUNCTION)
        );
        let mut plan = Plan::default();
        let unread = |_| wrong("workspace database cannot be read");
        for digits in first(&self.database().read(&script).map_err(unread)?) {
            let Json::List(row) =
                Json::parse(&unhex(&digits)?).map_err(|_| wrong("a legacy row cannot be read"))?
            else {
                return Err(wrong("a legacy row cannot be read"));
            };
            let [Json::Str(was), Json::Str(id), name, base, last] = &row[..] else {
                return Err(wrong("a legacy row cannot be read"));
            };
            let named = name.as_str() == Some(&self.legacy_id);
            if id.is_empty() {
                let content = base.as_str().unwrap_or_default();
                let digest = format!("{:x}", Sha256::digest(content));
                let shipped =
                    content == read(&self.pipe)? || self.shipped.contains(&digest.as_str());
                ensure(
                    named && shipped && last.as_str() == Some("pipe"),
                    "active legacy pipe has unreviewed customization",
                )?;
                plan.function = Some(was.clone());
                continue;
            }
            let meta = last.as_str().filter(|meta| !meta.is_empty());
            let meta = Json::parse(meta.unwrap_or("{}")).ok();
            let meta = meta
                .filter(|meta| matches!(meta, Json::Dict(_)))
                .ok_or_else(|| wrong("invalid legacy model metadata"))?;
            let (base, about) = (base.as_str(), text(&meta, "description"));
            let current = base == Some(&self.model_id);
            let owned = named
                && ((*id == self.legacy_id
                    && (current || base.is_none_or(|base| base == self.legacy_id))
                    && about == DESCRIPTION)
                    || (ALIASES.contains(&id.as_str())
                        && (current || base == Some(ALIASES[1]))
                        && about == "local-first Agent for MiOS systems"));
            if !owned {
                plan.unmanaged.push(id.clone());
            } else if !current || (hide && meta.get("hidden") != Some(&Json::Bool(true))) {
                plan.aliases.push((id.clone(), was.clone()));
            }
        }
        Ok(plan)
    }

    /// Reroutes the planned aliases and retires the pipe in one transaction, or changes nothing when any row is no
    /// longer as planned.
    fn apply(&self, plan: &Plan, hide: bool) -> Res<()> {
        let model = literal(&self.model_id);
        let active = if hide { " AND is_active" } else { "" };
        let mut rows: Vec<_> = plan
            .aliases
            .iter()
            .map(|(id, was)| ("model", MODEL, id.as_str(), was))
            .collect();
        rows.extend(
            plan.function
                .iter()
                .map(|was| ("function", FUNCTION, "mios_agent", was)),
        );
        let mut script = format!(
            "BEGIN IMMEDIATE;\n{}",
            guard(&format!(
                "FROM model WHERE id={model} AND base_model_id IS NULL{active}"
            ))
        );
        for (table, names, id, was) in rows {
            let (id, row, was) = (literal(id), columns(names), literal(was));
            script += &guard(&format!("FROM {table} WHERE id={id} AND {row}={was}"));
        }
        let hidden = "json_set(coalesce(nullif(meta,''),'{}'),'$.hidden',json('true'))";
        let meta = if hide { hidden } else { "meta" };
        for (id, _) in &plan.aliases {
            script += &format!(
                "UPDATE model SET base_model_id={model},meta={meta} WHERE id={};\n",
                literal(id)
            );
        }
        if plan.function.is_some() {
            script += "UPDATE function SET is_active=0,is_global=0 WHERE id='mios_agent';\n";
        }
        let done = self.database().write(&(script + "COMMIT;\n"));
        done.map(drop)
            .map_err(|_| wrong("legacy identities changed concurrently or cannot be written"))
    }

    fn database(&self) -> Sqlite<'_> {
        Sqlite {
            path: &self.db,
            wait: Duration::from_secs(5),
            limit: None,
        }
    }
}

/// An SQL expression for the exact values of a row's columns, as one text.
fn columns(names: &str) -> String {
    let quoted: Vec<_> = names.split(',').map(|c| format!("quote({c})")).collect();
    quoted.join("||' '||")
}

/// A text for SQL.
fn literal(value: &str) -> String {
    format!("'{}'", value.replace('\'', "''"))
}

/// The JSON text of SQL's hex(), which gives the bytes in the encoding of the database; the first is "[" and shows
/// which that is. A text that is not valid in it is refused here; read as it is, it would be taken for another one.
fn unhex(digits: &str) -> Res<String> {
    let byte = |at| u8::from_str_radix(digits.get(at..at + 2)?, 16).ok();
    let bytes: Option<Vec<_>> = (0..digits.len()).step_by(2).map(byte).collect();
    let text = bytes.and_then(|bytes| {
        let wide = |unit: fn([u8; 2]) -> u16| {
            let units: Vec<_> = bytes.as_chunks().0.iter().map(|b| unit(*b)).collect();
            String::from_utf16(&units).ok()
        };
        match bytes[..] {
            [b'[', 0, ..] => wide(u16::from_le_bytes),
            [0, b'[', ..] => wide(u16::from_be_bytes),
            _ => String::from_utf8(bytes).ok(),
        }
    });
    text.ok_or_else(|| wrong("workspace database cannot be read"))
}

/// A statement that fails, and with it the transaction, when `rows` (FROM …) has no row.
fn guard(rows: &str) -> String {
    format!("SELECT json(CASE WHEN EXISTS(SELECT 1 {rows}) THEN '1' ELSE 'x' END);\n")
}

const NAME: &str = "mios-owui-apply-system-prompt";

fn tool_visibility(args: &[&str]) -> i32 {
    let usage = format!("usage: {NAME} --tool-visibility-only [-h] [--dry-run]");
    if args.iter().any(|arg| ["-h", "--help"].contains(arg)) {
        println!("{usage}\n\nApply the explicit native tool visibility policy\n\n  --dry-run  read and report the exact config delta without applying it");
        return 0;
    }
    if let Some(other) = args.iter().find(|arg| **arg != "--dry-run") {
        eprintln!("{usage}\n{NAME}: error: unrecognized arguments: {other}");
        return 2;
    }
    let apply = || -> Res<String> {
        let ssot = config().map_err(|_| wrong("mios.toml cannot be read"))?;
        apply_policy(&ssot, || OpenWebUi::sign_in(false), !args.is_empty())
    };
    match apply() {
        Ok(done) => println!("{done}"),
        Err(why) => {
            eprintln!("[{NAME}:tool-visibility] configuration failed ({why})");
            return 1;
        }
    }
    0
}

/// Signs in only for a policy that is valid and managed.
fn apply_policy(
    ssot: &toml::Value,
    sign_in: impl FnOnce() -> Res<OpenWebUi>,
    dry_run: bool,
) -> Res<String> {
    match Policy::from(ssot)? {
        None => Ok(format!(
            "[{NAME}:tool-visibility] policy unmanaged; existing settings preserved"
        )),
        Some(policy) => policy.apply(&sign_in()?, dry_run),
    }
}

/// [owui.tool_search], with the names the MiOS tool catalogue adds to those that stay loaded.
#[derive(Debug)]
struct Policy {
    enabled: bool,
    native_tools_direct: bool,
    defer_builtin_tools: bool,
    defer_threshold: i64,
    always_loaded: Vec<String>,
}

impl Policy {
    fn from(ssot: &toml::Value) -> Res<Option<Self>> {
        let empty = toml::Value::Table(toml::Table::new());
        let table = at(ssot, "owui.tool_search").unwrap_or(&empty);
        ensure(table.is_table(), "invalid tool visibility policy")?;
        let switch = |key: &str, default| match table.get(key) {
            None => Ok(default),
            Some(value) => value
                .as_bool()
                .ok_or_else(|| wrong("tool visibility switches must be booleans")),
        };
        if !switch("managed", false)? {
            return Ok(None);
        }
        let threshold = table.get("defer_threshold");
        let threshold = threshold.map_or(Some(400), toml::Value::as_integer);
        let mut always_loaded = names(table.get("always_loaded"))
            .ok_or_else(|| wrong("always_loaded must contain nonempty tool-name patterns"))?;
        // Open WebUI's own tools that serve a category of the catalogue.
        always_loaded.extend(
            names(at(ssot, "owui.verbs_tool.owned_elsewhere"))
                .ok_or_else(|| wrong("owned_elsewhere must contain nonempty tool names"))?,
        );
        if at(ssot, "owui.native_mcp.enabled").and_then(toml::Value::as_bool) == Some(true) {
            let id = at(ssot, "owui.native_mcp.id").and_then(toml::Value::as_str);
            let safe = |id: &&str| {
                id.len() <= 24
                    && id.starts_with(|c: char| c.is_ascii_lowercase())
                    && id
                        .bytes()
                        .all(|b| matches!(b, b'a'..=b'z' | b'0'..=b'9' | b'_'))
            };
            let id = id
                .filter(safe)
                .ok_or_else(|| wrong("native MCP ID must be a short provider-safe identifier"))?;
            let list = |value: Option<&toml::Value>| {
                let rows = value.and_then(toml::Value::as_array);
                let rows = rows.into_iter().flatten().filter_map(toml::Value::as_str);
                rows.map(|row| row.trim().to_owned()).collect::<Vec<_>>()
            };
            let catalogue = at(ssot, "ai.tool_catalogue").unwrap_or(&empty);
            for category in list(catalogue.get("categories")) {
                let tools = catalogue.get(&category).and_then(|c| c.get("mcp_tools"));
                let tools = list(tools).into_iter().filter(|tool| !tool.is_empty());
                always_loaded.extend(tools.map(|tool| format!("{id}_{tool}")));
            }
        }
        Ok(Some(Policy {
            enabled: switch("enabled", true)?,
            native_tools_direct: switch("native_tools_direct", true)?,
            defer_builtin_tools: switch("defer_builtin_tools", true)?,
            defer_threshold: threshold
                .filter(|size| *size >= 0)
                .ok_or_else(|| wrong("tool deferral threshold must be a nonnegative integer"))?,
            always_loaded,
        }))
    }

    /// Imports the settings that differ, and only those: the namespace also holds the operator's own.
    fn apply(self, ui: &OpenWebUi, dry_run: bool) -> Res<String> {
        let chat = "/api/v1/configs/namespace/chat";
        let before = match ui.request(chat, None)? {
            Json::Dict(rows) if rows.iter().all(|row| row.0.starts_with("chat.")) => rows,
            _ => return Err(wrong("unsupported chat configuration response")),
        };
        let mut loaded: Vec<Json> = Vec::new();
        let mut keep = |name: &str| {
            let name = string(name);
            if !loaded.contains(&name) {
                loaded.push(name);
            }
        };
        self.always_loaded.iter().for_each(|name| keep(name));
        if self.native_tools_direct {
            let tool = ui.request("/api/v1/tools/id/mios_verbs", None)?;
            let Some(Json::List(specs)) =
                tool.get("specs").filter(|s| **s != Json::List(Vec::new()))
            else {
                return Err(wrong("installed native tool definitions unavailable"));
            };
            for spec in specs {
                let name = text(spec, "name");
                ensure(
                    !name.is_empty() && name == name.trim(),
                    "invalid installed native tool name",
                )?;
                keep(name);
            }
        }
        let mut wanted = before.clone();
        let mut changes = Vec::new();
        for (key, value) in [
            ("enable", Json::Bool(self.enabled)),
            ("defer_builtin_tools", Json::Bool(self.defer_builtin_tools)),
            ("defer_threshold", Json::Int(self.defer_threshold)),
            ("always_loaded", Json::List(loaded)),
        ] {
            let key = format!("chat.tool_search.{key}");
            match wanted.iter_mut().find(|row| row.0 == key) {
                Some(row) if same(&row.1, &value) => continue,
                Some(row) => row.1 = value.clone(),
                None => wanted.push((key.clone(), value.clone())),
            }
            changes.push((key, value));
        }
        let changed = !changes.is_empty();
        let changes = Json::Dict(changes);
        if changed && !dry_run {
            let patch = dict([("config", changes.clone())]);
            ui.request("/api/v1/configs/import", Some(&patch))?;
            ensure(
                same(&ui.request(chat, None)?, &Json::Dict(wanted)),
                "tool visibility update verification failed",
            )?;
        }
        Ok(dict([("dry_run", Json::Bool(dry_run)), ("changes", changes)]).dumps(false, true))
    }
}

fn dict<const N: usize>(rows: [(&str, Json); N]) -> Json {
    Json::Dict(rows.map(|(key, value)| (key.into(), value)).into())
}

fn string(value: &str) -> Json {
    Json::Str(value.into())
}

/// The text at `key`; empty when there is none.
fn text<'a>(row: &'a Json, key: &str) -> &'a str {
    row.get(key).and_then(Json::as_str).unwrap_or_default()
}

/// The place of `key` in an object, made when it is not there.
fn entry<'a>(object: &'a mut Json, key: &str) -> Res<&'a mut Json> {
    let Json::Dict(rows) = object else {
        return Err(wrong("the workspace has fields of another shape"));
    };
    let index = rows.iter().position(|row| row.0 == key);
    let index = index.unwrap_or_else(|| {
        rows.push((key.into(), Json::Null));
        rows.len() - 1
    });
    Ok(&mut rows[index].1)
}

/// The trimmed names of a list, which may be left out. None when it is no list of nonempty texts.
fn names(value: Option<&toml::Value>) -> Option<Vec<String>> {
    let Some(value) = value else {
        return Some(Vec::new());
    };
    let name = |row: &toml::Value| Some(row.as_str()?.trim().to_owned()).filter(|n| !n.is_empty());
    value.as_array()?.iter().map(name).collect()
}

/// Equal whatever the order of an object's keys, as Open WebUI may give them back in another one.
fn same(a: &Json, b: &Json) -> bool {
    match (a, b) {
        (Json::Dict(x), Json::Dict(y)) => {
            let there = |(key, value): &(String, Json)| b.get(key).is_some_and(|w| same(value, w));
            x.len() == y.len() && x.iter().all(there)
        }
        (Json::List(x), Json::List(y)) => {
            x.len() == y.len() && x.iter().zip(y).all(|(v, w)| same(v, w))
        }
        (Json::Int(x), Json::Float(y)) | (Json::Float(y), Json::Int(x)) => *x as f64 == *y,
        _ => a == b,
    }
}

fn query_text(value: &str) -> String {
    let code = |byte: u8| match byte {
        b'0'..=b'9' | b'a'..=b'z' | b'A'..=b'Z' | b'_' | b'.' | b'-' | b'~' => {
            char::from(byte).into()
        }
        _ => format!("%{byte:02X}"),
    };
    value.bytes().map(code).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{Arc, Mutex, MutexGuard};

    /// Open WebUI's model rows, its settings, and the paths that were posted to.
    #[derive(Default)]
    struct State {
        models: Vec<(String, Json)>,
        chat: Vec<(String, Json)>,
        images: bool,
        posts: Vec<String>,
    }

    const TABLES: &str = "CREATE TABLE model(id TEXT PRIMARY KEY,name TEXT,base_model_id TEXT,meta JSON,params TEXT,is_active INTEGER);
    CREATE TABLE function(id TEXT,name TEXT,content TEXT,type TEXT,is_active INTEGER,is_global INTEGER);";

    fn json(text: &str) -> Json {
        Json::parse(text).unwrap()
    }

    fn put(rows: &mut Vec<(String, Json)>, key: &str, value: Json) {
        rows.retain(|row| row.0 != key);
        rows.push((key.into(), value));
    }

    fn answer(state: &mut State, url: &str, body: &str) -> (u16, Json) {
        let empty = Json::Dict(Vec::new());
        if !body.is_empty() {
            state.posts.push(url.into());
        }
        let id = url.strip_prefix("/api/v1/models/model?id=");
        if let Some(id) = id.map(|id| id.replace("%20", " ")) {
            let row = state.models.iter().find(|row| row.0 == id);
            return row.map_or((404, empty), |row| (200, row.1.clone()));
        }
        let reply = match url {
            "/openai/config" => {
                json(r#"{"OPENAI_API_BASE_URLS": ["http://host.containers.internal:9/v1"]}"#)
            }
            "/openai/models" => json(r#"{"data": [{"id": "mios-ai", "urlIdx": 0}]}"#),
            "/api/v1/images/config" => {
                dict([("ENABLE_IMAGE_GENERATION", Json::Bool(state.images))])
            }
            "/api/v1/models/create" | "/api/v1/models/model/update" => {
                put(&mut state.models, "mios-ai", json(body));
                empty
            }
            "/api/models?refresh=true" => empty,
            "/api/v1/configs/namespace/chat" => Json::Dict(state.chat.clone()),
            "/api/v1/tools/id/mios_verbs" => {
                json(r#"{"specs": [{"name": "a"}, {"name": "read_file"}]}"#)
            }
            "/api/v1/configs/import" => {
                let Some(Json::Dict(rows)) = json(body).get("config").cloned() else {
                    return (422, empty);
                };
                rows.into_iter()
                    .for_each(|(k, v)| put(&mut state.chat, &k, v));
                empty
            }
            _ => return (403, string("private-canary")),
        };
        (200, reply)
    }

    #[test]
    fn provider_addresses_and_policies_are_checked() {
        for (url, expected) in [
            ("http://LOCALHOST:80/v1/", Some(("http", 80))),
            ("http://[::1]/v1", Some(("http", 80))),
            ("http://localhost/v1", Some(("http", 80))),
            ("https://localhost/v1", Some(("https", 443))),
            ("http://u@h/v1", None),
            ("http://h/v2", None),
            ("http://h/v1?a=b", None),
            ("http://h/v1#a", None),
            ("ftp://h/v1", None),
            ("", None),
        ] {
            let expected =
                expected.map(|(scheme, port)| (scheme.to_owned(), "loopback".to_owned(), port));
            assert_eq!(provider(url), expected, "{url}");
        }

        let policy = |text: &str| Policy::from(&toml::from_str(text).unwrap());
        assert!(policy("").unwrap().is_none());
        for bad in [
            "managed='true'",
            "managed=true\ndefer_threshold=-1",
            "managed=true\nenabled=1",
            "managed=true\nalways_loaded=['']",
        ] {
            let text = format!("[owui.tool_search]\n{bad}");
            assert!(policy(&text).is_err(), "{bad}");
        }
    }

    #[test]
    fn the_workspace_its_aliases_and_the_policy_are_applied_to_open_webui() {
        let server = tiny_http::Server::http("127.0.0.1:0").unwrap();
        let ui = OpenWebUi {
            base: format!("http://{}/", server.server_addr()),
            token: "t".into(),
        };
        let state = Arc::new(Mutex::new(State::default()));
        let shared = Arc::clone(&state);
        std::thread::spawn(move || {
            for mut request in server.incoming_requests() {
                let mut body = String::new();
                request.as_reader().read_to_string(&mut body).unwrap();
                let url = request.url().to_owned();
                let (code, reply) = answer(&mut shared.lock().unwrap(), &url, &body);
                let reply = tiny_http::Response::from_string(reply.dumps(false, true));
                let _ = request.respond(reply.with_status_code(code));
            }
        });
        let dir = tempfile::tempdir().unwrap();
        let file = |name: &str, content: &str| {
            let path = dir.path().join(name);
            fs::write(&path, content).unwrap();
            path
        };
        let wanted = Workspace {
            model_id: "mios-ai".into(),
            display: "MiOS AI".into(),
            legacy_id: "MiOS AI".into(),
            endpoint: "http://localhost:9/v1".into(),
            prompt: file("prompt.md", "MiOS-managed\r\nprompt"),
            db: file("webui.db", ""),
            pipe: file("pipe.py", "# the pipe"),
            shipped: &[],
        };
        let state = || state.lock().unwrap();
        let seed = |write| wanted.seed(&ui, write).map_err(|why| why.0);
        let sql = |script: &str| wanted.database().create(script).map(drop).unwrap();
        sql(TABLES);
        let rows = || {
            let all = "SELECT json_array(id,base_model_id,meta,params) FROM model ORDER BY id;\nSELECT is_active||is_global FROM function;\n";
            first(&wanted.database().read(all).unwrap())
        };
        let row = |id: &str, base: &str, meta: &str| {
            let meta = literal(meta);
            sql(&format!(
                "INSERT INTO model VALUES('{id}','MiOS AI',{base},{meta},'{{\"t\": 1}}',1);\n"
            ));
        };
        // Starts over with only the rows that earlier releases made.
        let legacy = || {
            *state() = State::default();
            sql("DELETE FROM model;\nDELETE FROM function;\n");
            let about = format!(r#"{{"description": "{DESCRIPTION}", "x": "é"}}"#);
            row("MiOS AI", "NULL", &about);
            let about = r#"{"description": "local-first Agent for MiOS systems"}"#;
            row("mios-agent", "'mios_agent.mios-agent'", about);
            row("mios_agent.mios-agent", "'private'", "{}");
        };

        // The policy imports only what differs.
        let ssot = r#"
            [owui]
            tool_search = { managed = true, always_loaded = ["m_* ", "a", "m_*"], defer_threshold = 0 }
            verbs_tool = { owned_elsewhere = ["read_file"] }
            native_mcp = { enabled = true, id = "nat" }
            [ai.tool_catalogue]
            categories = ["term", "absent"]
            term = { mcp_tools = ["open", ""] }"#;
        let ssot = toml::from_str(ssot).unwrap();
        let apply = |dry| {
            let policy = Policy::from(&ssot).unwrap().unwrap();
            policy.apply(&ui, dry).unwrap()
        };
        let on = "chat.tool_search.enable";
        put(&mut state().chat, on, Json::Bool(true));
        put(&mut state().chat, "chat.other", string("kept"));
        let changes = r#""changes": {"chat.tool_search.defer_builtin_tools": true, "chat.tool_search.defer_threshold": 0, "chat.tool_search.always_loaded": ["m_*", "a", "read_file", "nat_open"]}}"#;
        assert_eq!(apply(true), format!(r#"{{"dry_run": true, {changes}"#));
        assert!(state().posts.is_empty());
        assert_eq!(apply(false), format!(r#"{{"dry_run": false, {changes}"#));
        assert_eq!(apply(false), r#"{"dry_run": false, "changes": {}}"#);
        assert_eq!(state().chat[0].1, Json::Bool(true));

        // An update keeps the operator's fields.
        let old = r#"{"id": "mios-ai", "name": "Mine", "base_model_id": "MiOS AI", "is_active": true, "access_grants": [1],
            "params": {"system": "MiOS-managed old", "t": 0.25}, "meta": {"hidden": true, "toolIds": ["x"], "defaultFeatureIds": ["image_generation", "y"]}}"#;
        put(&mut state().models, "mios-ai", json(old));
        assert_eq!(seed(true), Ok("workspace model updated".into()));
        let now = state().models[0].1.clone();
        let updated = format!(
            r#"{{"id": "mios-ai", "name": "Mine", "base_model_id": null, "is_active": true, "access_grants": [1],
            "params": {{"system": "MiOS-managed\nprompt", "t": 0.25}}, "meta": {{"hidden": false, "toolIds": ["x"], "defaultFeatureIds": ["y"], "description": "{DESCRIPTION}", "capabilities": {{"image_generation": false}}}}}}"#
        );
        assert!(same(&now, &json(&updated)), "{now:?}");
        state().models[0].1 = json(r#"{"id": "mios-ai", "base_model_id": "private"}"#);
        let why = "canonical workspace belongs to another preset route";
        assert_eq!(seed(true), Err(why.into()));
        let why = ui.request("/private", None).unwrap_err().0;
        assert_eq!(why, "HTTP 403");

        // A first run makes the workspace and reroutes only MiOS's own aliases.
        legacy();
        sql("INSERT INTO function VALUES('mios_agent','MiOS AI','# the pipe','pipe',1,1);\n");
        let before = rows();
        // The Python's own line for these rows.
        let line = r#"{"model_id": "mios-ai", "canonical_update": true, "aliases": ["MiOS AI", "mios-agent"], "retire_legacy_pipe": true, "unmanaged_presets": ["mios_agent.mios-agent"], "verified": false}"#;
        assert_eq!(seed(false), Ok(line.into()));
        assert!(state().posts.is_empty());
        assert_eq!(rows(), before);
        // The stub keeps the workspace outside the database, so its row is made here.
        row("mios-ai", "NULL", "{}");
        let done = "workspace model created; legacy row preserved";
        assert_eq!(seed(true), Ok(done.into()));
        let after = rows();
        let Json::List(first) = json(&after[0]) else {
            panic!()
        };
        assert_eq!(first[1], string("mios-ai"));
        let meta = json(first[2].as_str().unwrap());
        assert_eq!(text(&meta, "x"), "é");
        assert_eq!(meta.get("hidden"), Some(&Json::Bool(true)));
        assert_eq!(first[3], string(r#"{"t": 1}"#));
        assert_eq!((&after[3], after[4].as_str()), (&before[2], "00"));
        assert_eq!(seed(true), Ok("workspace model already configured".into()));
        assert_eq!(state().posts, ["/api/v1/models/create"]);

        // A row changed since it was planned, or a customized pipe, changes nothing.
        legacy();
        row("mios-ai", "NULL", "{}");
        // More than the longest statement SQLite takes.
        sql("UPDATE model SET params=printf('%.*c',1100000,'y')||'é' WHERE id='MiOS AI';\n");
        let plan = wanted.plan(true).unwrap();
        sql("UPDATE model SET params='{}' WHERE id='mios-agent';\n");
        let before = rows();
        assert!(wanted.apply(&plan, true).is_err());
        assert_eq!(rows(), before);
        wanted.apply(&wanted.plan(true).unwrap(), true).unwrap();
        assert!(wanted.plan(true).unwrap().aliases.is_empty());
        sql("INSERT INTO function VALUES('mios_agent','MiOS AI','changed','pipe',1,0);\n");
        let why = "active legacy pipe has unreviewed customization";
        assert_eq!(seed(true), Err(why.into()));
        assert!(state().posts.is_empty());

        // A disabled workspace reroutes its aliases but leaves them visible.
        legacy();
        row("mios-ai", "NULL", "{}");
        sql("UPDATE model SET is_active=0 WHERE id='mios-ai';\n");
        let plan = wanted.plan(false).unwrap();
        assert!(wanted.apply(&plan, true).is_err());
        wanted.apply(&plan, false).unwrap();
        assert!(!rows().concat().contains("hidden"));
        assert!(wanted.plan(false).unwrap().aliases.is_empty());
    }

    struct Fake {
        dir: tempfile::TempDir,
        state: Arc<Mutex<State>>,
        ui: OpenWebUi,
        wanted: Workspace,
    }

    impl Fake {
        fn new() -> Self {
            let server = tiny_http::Server::http("127.0.0.1:0").unwrap();
            let base = format!("http://{}/", server.server_addr());
            let state = Arc::new(Mutex::new(State::default()));
            let shared = Arc::clone(&state);
            std::thread::spawn(move || {
                for mut request in server.incoming_requests() {
                    let mut body = String::new();
                    request.as_reader().read_to_string(&mut body).unwrap();
                    let url = request.url().to_owned();
                    let (code, reply) = answer(&mut shared.lock().unwrap(), &url, &body);
                    let reply = tiny_http::Response::from_string(reply.dumps(false, true));
                    let _ = request.respond(reply.with_status_code(code));
                }
            });
            let dir = tempfile::tempdir().unwrap();
            let file = |name: &str| dir.path().join(name);
            fs::write(file("prompt.md"), "MiOS-managed\r\nprompt").unwrap();
            fs::write(file("pipe.py"), "# the pipe").unwrap();
            fs::write(file("webui.db"), "").unwrap();
            let wanted = Workspace {
                model_id: "mios-ai".into(),
                display: "MiOS AI".into(),
                legacy_id: "MiOS AI".into(),
                endpoint: "http://localhost:9/v1".into(),
                prompt: file("prompt.md"),
                db: file("webui.db"),
                pipe: file("pipe.py"),
                // Of "an earlier release".
                shipped: &["1f7c3fac0652a12b659186f5652709d16b8c3f60c59cf773aaba6a1bf5669e05"],
            };
            wanted.database().create(TABLES).unwrap();
            let token = "t".into();
            let ui = OpenWebUi { base, token };
            Fake {
                dir,
                state,
                ui,
                wanted,
            }
        }

        fn state(&self) -> MutexGuard<'_, State> {
            self.state.lock().unwrap()
        }

        fn row(&self, id: &str, base: &str, meta: &str) {
            let meta = literal(meta);
            let row = format!(
                "INSERT INTO model VALUES('{id}','MiOS AI',{base},{meta},'{{\"t\": 1}}',1);\n"
            );
            self.wanted.database().write(&row).unwrap();
        }

        fn rows(&self) -> Vec<String> {
            let all = "SELECT json_array(id,base_model_id,meta,params) FROM model ORDER BY id;\nSELECT is_active||is_global FROM function;\n";
            first(&self.wanted.database().read(all).unwrap())
        }

        fn legacy(&self) {
            self.row(
                "MiOS AI",
                "NULL",
                &format!(r#"{{"description": "{DESCRIPTION}", "x": "é"}}"#),
            );
            self.row(
                "mios-agent",
                "'mios_agent.mios-agent'",
                r#"{"description": "local-first Agent for MiOS systems"}"#,
            );
            self.row("mios_agent.mios-agent", "'private'", "{}");
        }
    }

    #[test]
    fn a_pipe_of_an_earlier_release_is_retired_and_no_other_function() {
        let fake = Fake::new();
        fake.row("mios-ai", "NULL", "{}");
        let functions = "INSERT INTO function VALUES('mios_agent','MiOS AI','an earlier release','pipe',1,1), ('operator_filter','Mine','x','filter',1,1);\n";
        fake.wanted.database().write(functions).unwrap();
        fake.wanted.seed(&fake.ui, true).unwrap();
        assert_eq!(fake.rows()[1..], ["00", "11"]);
    }

    /// Gives these replies in turn, then only errors, and keeps every request's path and body. A request without the
    /// session, or a sign-in with one, is refused.
    fn scripted(replies: &[(u16, &str)]) -> (OpenWebUi, Arc<Mutex<Vec<String>>>) {
        let server = tiny_http::Server::http("127.0.0.1:0").unwrap();
        let base = format!("http://{}", server.server_addr());
        let log = Arc::new(Mutex::new(Vec::new()));
        let kept = Arc::clone(&log);
        let replies: Vec<_> = replies.iter().map(|r| (r.0, r.1.to_owned())).collect();
        std::thread::spawn(move || {
            let mut replies = replies.into_iter();
            for mut request in server.incoming_requests() {
                let mut body = String::new();
                request.as_reader().read_to_string(&mut body).unwrap();
                let seen = format!("{} {body}", request.url());
                kept.lock().unwrap().push(seen.trim_end().into());
                let bearer =
                    |h: &tiny_http::Header| h.field.equiv("Authorization") && h.value == "Bearer t";
                let signed = request.headers().iter().any(bearer);
                let (code, text) = replies
                    .next()
                    .filter(|_| signed != request.url().ends_with("/signin"))
                    .unwrap_or((500, "private body".into()));
                let reply = tiny_http::Response::from_string(text).with_status_code(code);
                let _ = request.respond(reply);
            }
        });
        let token = "t".into();
        (OpenWebUi { base, token }, log)
    }

    const CHAT: &str = "/api/v1/configs/namespace/chat";

    #[test]
    fn from_test_owui_tool_visibility() {
        let read = |text: &str| toml::from_str::<toml::Value>(text).unwrap();
        let policy = |rows: &str| read(&format!("[owui.tool_search]\nmanaged = true\n{rows}"));
        let nobody = || panic!("it signed in");
        let done = apply_policy(&read(""), nobody, false).unwrap();
        assert!(done.contains("policy unmanaged"), "{done}");
        for managed in ["'false'", "0", "[]"] {
            let ssot = read(&format!("[owui.tool_search]\nmanaged = {managed}"));
            assert!(apply_policy(&ssot, nobody, false).is_err(), "{managed}");
        }
        for bad in [
            "enabled = 'false'",
            "native_tools_direct = 'false'",
            "defer_builtin_tools = 'false'",
            "always_loaded = '*'",
            "always_loaded = [false]",
            "defer_threshold = true",
            "defer_threshold = '0'",
            "defer_threshold = 1.5",
            "[owui.verbs_tool]\nowned_elsewhere = 'read_file'",
            "[owui.verbs_tool]\nowned_elsewhere = ['']",
            "[owui.verbs_tool]\nowned_elsewhere = [1]",
        ] {
            assert!(apply_policy(&policy(bad), nobody, false).is_err(), "{bad}");
        }

        let names = r#"{"specs": [{"name": "native_future"}, {"name": "status"}]}"#;
        let dry = |rows: &str, replies: &[(u16, &str)]| {
            let (ui, log) = scripted(replies);
            let done = apply_policy(&policy(rows), || Ok(ui), true).unwrap();
            let changes = json(&done).get("changes").unwrap().dumps(false, true);
            let log = log.lock().unwrap().clone();
            (changes.replace("chat.tool_search.", ""), log)
        };
        assert_eq!(
            dry(
                "defer_builtin_tools = false\nalways_loaded = ['memory_*', 'native_future', 'memory_*']",
                &[(200, "{}"), (200, names)]
            ),
            (
                r#"{"enable": true, "defer_builtin_tools": false, "defer_threshold": 400, "always_loaded": ["memory_*", "native_future", "status"]}"#.into(),
                vec![CHAT.into(), "/api/v1/tools/id/mios_verbs".into()]
            )
        );
        assert_eq!(
            dry(
                "native_tools_direct = false\nenabled = false\nalways_loaded = ['list_memories']",
                &[(200, "{}")]
            ),
            (
                r#"{"enable": false, "defer_builtin_tools": true, "defer_threshold": 400, "always_loaded": ["list_memories"]}"#.into(),
                vec![CHAT.into()]
            )
        );
        // An answer of an unknown shape stops it before the import, and other drift is reported after it.
        let on = r#"{"chat.tool_permissions.enable": true}"#;
        let off = r#"{"chat.tool_permissions.enable": false}"#;
        for replies in [
            &[(200, "[]")][..],
            &[(200, r#"{"private_key": "x"}"#)],
            &[(200, "{}"), (200, "{}")],
            &[(200, "{}"), (200, r#"{"specs": []}"#)],
            &[(200, "{}"), (200, r#"{"specs": [{}]}"#)],
            &[(200, on), (200, names), (200, "{}"), (200, off)],
        ] {
            let (ui, log) = scripted(replies);
            assert!(apply_policy(&policy(""), || Ok(ui), false).is_err());
            let log = log.lock().unwrap();
            assert_eq!(log.len(), replies.len(), "{log:?}");
            let imports = log.iter().filter(|asked| asked.contains("/import"));
            assert_eq!(imports.count(), replies.len() / 4);
        }

        let (ui, log) = scripted(&[(200, r#"{"token": "t"}"#), (401, "private body")]);
        let login = |password: &str| {
            let data = format!("identity = {{ email = 'me@x', default_password = '{password}' }}");
            password_session(ui.base.clone(), &read(&data)).map_err(|why| why.to_string())
        };
        assert_eq!(text(&login("own").unwrap().1, "token"), "t");
        assert_eq!(login("own").unwrap_err(), "HTTP 401");
        assert!(login(RANDOM_OPT_IN).is_err());
        let sent = r#"/api/v1/auths/signin {"email": "me@x", "password": "own"}"#;
        assert_eq!(*log.lock().unwrap(), [sent, sent]);

        // The shipped settings keep loaded what a host's own list once had to name.
        let shipped = |path: &str| {
            let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../..");
            fs::read_to_string(root.join(path)).unwrap()
        };
        let mut vendor = read(&shipped("usr/share/mios/mios.toml"));
        let source = shipped("usr/share/mios/owui/tools/mios_verbs.py");
        let specs = crate::port::mios_owui_install_tools::derive_specs(&vendor, &source).0;
        let specs = dict([("specs", Json::List(specs))]).dumps(false, true);
        for connected in [true, false] {
            vendor["owui"]["native_mcp"]["enabled"] = connected.into();
            let (ui, _) = scripted(&[(200, "{}"), (200, &specs)]);
            let done = json(&apply_policy(&vendor, || Ok(ui), true).unwrap());
            let Some(Json::Dict(changes)) = done.get("changes") else {
                panic!("{done:?}")
            };
            let values: Vec<_> = changes.iter().map(|row| &row.1).collect();
            let [Json::Bool(true), Json::Bool(true), Json::Int(0), Json::List(loaded)] = values[..]
            else {
                panic!("{changes:?}")
            };
            let loaded: Vec<_> = loaded.iter().filter_map(Json::as_str).collect();
            let unique: std::collections::HashSet<_> = loaded.iter().collect();
            assert_eq!(unique.len(), loaded.len());
            #[rustfmt::skip]
            let wanted = [
                "search_memories", "list_memory_paths", "read_memory_path", "list_memories", "update_memory",
                "add_memory", "replace_memory_content", "delete_memory", "run_command", "list_files", "read_file",
                "write_file", "cu_window_list", "cu_screenshot", "cu_type", "windows_desktop_type_text",
                "windows_desktop_press_key", "open_app", "create_file", "mios_native_mios_tmux_session_open",
                "mios_native_mios_tmux_execute_command", "mios_native_mios_tmux_session_close",
                "mios_native_mios_tmux_capture_pane",
            ];
            for name in wanted {
                let native = name.starts_with("mios_native_");
                assert_eq!(loaded.contains(&name), connected || !native, "{name}");
            }
            let native = loaded.iter().any(|name| name.starts_with("mios_native_"));
            assert_eq!(native, connected);
        }

        let mut fake = Fake::new();
        for done in [
            "workspace model created; legacy row preserved",
            "workspace model already configured",
        ] {
            assert_eq!(fake.wanted.seed(&fake.ui, true).unwrap(), done);
        }
        let made = fake.state().models[0].1.clone();
        assert_eq!(made.get("base_model_id"), Some(&Json::Null));
        let can = made.get("meta").and_then(|meta| meta.get("capabilities"));
        for name in CAPABILITIES {
            assert_eq!(can.unwrap().get(name), Some(&Json::Bool(true)), "{name}");
        }
        fake.legacy();
        let before = fake.rows();
        let theirs = json(r#"{"id": "mios-ai", "base_model_id": "private-model"}"#);
        put(&mut fake.state().models, "mios-ai", theirs);
        let why = fake.wanted.seed(&fake.ui, true).unwrap_err().0;
        assert_eq!(why, "canonical workspace belongs to another preset route");
        fake.wanted.endpoint = "https://other.example/v1".into();
        let why = fake.wanted.seed(&fake.ui, true).unwrap_err().0;
        assert_eq!(why, "canonical model belongs to another provider");
        assert_eq!((fake.state().posts.len(), fake.rows()), (1, before));
    }

    #[test]
    fn from_test_mios_owui_websearch() {
        let named = |_: &str| Ok("invalid id".into());
        let why = Workspace::from(named, PathBuf::new())
            .map(drop)
            .unwrap_err();
        assert_eq!(why.0, "workspace model ID contains whitespace");

        let model = |id: &str, base: &str, active: bool| {
            json(&format!(
                r#"{{"id": "{id}", "name": "MiOS AI", "base_model_id": {base}, "is_active": {active}, "access_grants": [{{"principal_id": "owner"}}],
                "params": {{"system": "Private prompt", "temperature": 0.25}}, "meta": {{"custom": 17, "description": "{DESCRIPTION}", "hidden": true, "toolIds": ["custom-tool"],
                "knowledge": [{{"id": "private-collection"}}], "capabilities": {{"vision": false, "image_generation": true}}, "defaultFeatureIds": ["custom-feature", "image_generation"]}}}}"#
            ))
        };
        // The workspace takes over the legacy row's fields, or keeps its own, and is visible; the legacy row hides
        // only behind an active workspace.
        for (id, base, active) in [
            ("MiOS AI", "null", true),
            ("MiOS AI", "null", false),
            ("mios-ai", "\"MiOS AI\"", false),
        ] {
            let fake = Fake::new();
            fake.legacy();
            fake.row("mios-ai", "NULL", "{}");
            let stamp = "ALTER TABLE model ADD COLUMN updated_at DEFAULT 123;\n";
            fake.wanted.database().write(stamp).unwrap();
            put(&mut fake.state().models, id, model(id, base, active));
            fake.wanted.seed(&fake.ui, true).unwrap();
            let mut wanted = model("mios-ai", "null", active);
            let meta = entry(&mut wanted, "meta").unwrap();
            *entry(meta, "hidden").unwrap() = Json::Bool(false);
            *entry(meta, "capabilities").unwrap() =
                json(r#"{"vision": false, "image_generation": false}"#);
            *entry(meta, "defaultFeatureIds").unwrap() = json(r#"["custom-feature"]"#);
            let made = fake.state().models.last().unwrap().1.clone();
            assert!(same(&made, &wanted), "{made:?}");
            let legacy = "SELECT json_array(base_model_id,params,is_active,updated_at,coalesce(json_extract(meta,'$.hidden'),0)) FROM model WHERE id='MiOS AI';\n";
            let hidden = u8::from(active);
            assert_eq!(
                first(&fake.wanted.database().read(legacy).unwrap()),
                [format!(r#"["mios-ai","{{\"t\": 1}}",1,123,{hidden}]"#)]
            );
            // Switched off for this workspace, it stays off when images become available.
            fake.state().images = true;
            let done = fake.wanted.seed(&fake.ui, true).unwrap();
            assert_eq!(done, "workspace model already configured");
        }

        let provider = r#"{"OPENAI_API_BASE_URLS": ["http://localhost:9/v1"]}"#;
        let served = r#"{"data": [{"id": "mios-ai", "urlIdx": 0}]}"#;
        let none = (404, "");
        let start = [(200, provider), (200, served)];
        let create = [none, none, (200, "{}"), none];
        for (replies, why) in [
            (&[(403, "private body")][..], "HTTP 403"),
            (
                &[&create[..], &[(403, "private body")]].concat(),
                "HTTP 403",
            ),
            (
                &[&create[..], &[(200, "{}"), none]].concat(),
                "workspace model update verification failed",
            ),
        ] {
            let fake = Fake::new();
            fake.legacy();
            let before = fake.rows();
            let (ui, log) = scripted(&[&start[..], replies].concat());
            assert_eq!(fake.wanted.seed(&ui, true).unwrap_err().0, why);
            assert_eq!(log.lock().unwrap().len(), 2 + replies.len());
            assert_eq!(fake.rows(), before, "the legacy rows stay visible");
        }
    }

    #[test]
    fn a_database_that_cannot_be_used_changes_nothing() {
        let fake = Fake::new();
        fake.legacy();
        fake.row("mios-ai", "NULL", "{}");
        let write = |script: &str| fake.wanted.database().write(script).unwrap();
        let read = || fake.wanted.plan(true).map_err(|why| why.0);
        let unread = "workspace database cannot be read";

        // Open WebUI works on it, and has rows only its log holds.
        write("PRAGMA journal_mode=WAL;");
        let other = rusqlite::Connection::open(&fake.wanted.db).unwrap();
        other
            .execute_batch("UPDATE model SET params='{}'; BEGIN IMMEDIATE;")
            .unwrap();
        let (plan, before) = (read().unwrap(), fake.rows());
        assert_eq!(plan.aliases.len(), 2);
        assert_eq!(
            fake.wanted.apply(&plan, true).unwrap_err().0,
            "legacy identities changed concurrently or cannot be written"
        );
        assert_eq!(fake.rows(), before);
        other.execute_batch("COMMIT;").unwrap();
        fake.wanted.apply(&plan, true).unwrap();
        drop(other);

        // Neither a text that is not UTF-8 nor a blob passes for another value.
        for value in ["CAST(X'61ff' AS TEXT)", "X'61'"] {
            write(&format!("UPDATE model SET name={value};"));
            assert_eq!(read().unwrap_err(), unread, "{value}");
        }
        // SQLite does not wait here, and a program that another test starts holds the last read's lock until it runs.
        let to_delete = || fake.wanted.database().write("PRAGMA journal_mode=DELETE;");
        let end = std::time::Instant::now() + std::time::Duration::from_secs(10);
        while to_delete().is_err() {
            assert!(std::time::Instant::now() < end, "the log stays");
        }
        let other = rusqlite::Connection::open(&fake.wanted.db).unwrap();
        other.execute_batch("BEGIN EXCLUSIVE;").unwrap();
        assert_eq!(read().unwrap_err(), unread);
        drop(other);
        fs::write(&fake.wanted.db, "no database at all, only text").unwrap();
        assert_eq!(read().unwrap_err(), unread);
        fs::remove_file(&fake.wanted.db).unwrap();
        assert_eq!(read().unwrap_err(), "workspace database unavailable");
        assert!(!fake.wanted.db.exists());
    }

    #[test]
    fn a_database_in_utf_16_is_read_too() {
        for encoding in ["UTF-16le", "UTF-16be"] {
            let mut fake = Fake::new();
            fake.wanted.db = fake.dir.path().join("wide.db");
            let tables = format!("PRAGMA encoding='{encoding}'; {TABLES}");
            fake.wanted.database().create(&tables).unwrap();
            fake.legacy();
            fake.row("mios-ai", "NULL", "{}");
            let plan = fake.wanted.plan(true).unwrap();
            assert_eq!(plan.aliases.len(), 2, "{encoding}");
            assert!(plan.aliases[0].1.contains('é'), "{encoding}");
            fake.wanted.apply(&plan, true).unwrap();
            assert!(fake.wanted.plan(true).unwrap().aliases.is_empty());
        }
    }
}
