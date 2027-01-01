// AI-hint: Fills the configuration tables of the MiOS database from the vendor mios.toml, in one transaction and without any credential.
// AI-related: usr/libexec/mios/seed-db-config.py, usr/libexec/mios/materialize-config-toml.py, usr/share/mios/postgres/schema-init.sql, src/mios-rs/miosd/src/drift/db.rs, usr/libexec/mios/mios-ai-firstboot
use crate::{
    shared::mios_db_login::{login, sign_in},
    support::{run as run_command, Outcome},
};
use postgres::{types::ToSql, Statement};
use serde_json::{json, Map, Value as Json};
use std::{
    collections::{BTreeSet, HashMap},
    io::Write,
    path::{Path, PathBuf},
    time::Duration,
};
use toml::{Table, Value};

pub const TOOLS: &[crate::Tool] = &[("seed-db-config.py", main)];

/// The sections kept in config_kv. A gate holds this list equal to the sections of mios.toml, so a new
/// section is a decision here. [verbs] has its own rows.
pub const SECTIONS: &str = "\
    a2a accounts aci adguard admission agent_cli agent_passport agent_pipe agents agntcy ai ai_tag \
    aihints aliases android appearance apps artifacts atlas audit auth autounattend blade blades \
    boot boot_trust bootc_install bootstrap branding browser browser_ai budget build cat ci \
    cli_contract cockpit code_mode colors compliance computer_use consensus containers converge cost \
    council daemon database dci debt deploy deployment desktop determinism devcontainer diff_accrual \
    dispatch docs dotfiles drift drift_monitor edge editions enhanced_session env env_alias_guard \
    eval field finetune firewall flatpak frontier fs_watcher gaming gateway generation generator \
    git_pre_commit gitconfig gossip gpu graphics greenboot guacamole hardware headscale hermes hitl \
    host hostshim hwcaps ide identity image images install install_phases k3s kargs keybindings \
    knowledge lanes langx laws layers legibility llamacpp locale logging lsfs management_mesh \
    materialize mcp memory messages meta metal migration mios mios-find monitor mons mons_install \
    mons_persistence mons_verify namespace_bijection namespace_census nanokvm network networks node \
    nodes observability offline open_terminal orchestration os_control owui packages passport paths \
    pgvector pipeline pkg planner pods polish portal ports power powershell preflight presets \
    profiles projector_coverage ps5 psi quadlets rde recipes refactor refine reflect registry \
    reliability remote repos repro_gate resolver routing run_template rust sandbox sbom sched \
    scheduler schema scripts search security security_enroll selfimprove selinux services \
    settings_page shared_login shell shell_session skills slo smoke_tests snapshots spec ssh \
    ssot_consumers ssot_tables storage streaming supply_chain system tailscale tasks \
    template_exclude template_gate template_registry template_script_rules template_validation \
    templates templates_parity terminal testing testlib tests theme tools ttyd tune typing uki \
    unit_bases unit_projection unit_templates units updates urls user user_units variants \
    verify_snapshot verity versions vfio virt vm web_research windows worker_tools workspace wsl2";

/// The sections also kept in system_config, one row per key.
const SYSTEM_SECTIONS: [&str; 11] = [
    "ports",
    "ai",
    "routing",
    "pgvector",
    "a2a",
    "mcp",
    "observability",
    "sandbox",
    "security",
    "agent_passport",
    "agent_pipe",
];

/// The installer's lists for Windows, seen from the root of this repository.
pub const WINDOWS_LISTS: &str = "../mios-bootstrap/field/autounattend";

const SIGN_IN_LIMIT: Duration = Duration::from_secs(5);

/// One value of a statement.
pub enum Param {
    Text(Option<String>),
    Json(Option<Json>),
    Flag(bool),
    Whole(Option<i32>),
}

impl Param {
    fn bind(&self) -> &(dyn ToSql + Sync) {
        match self {
            Param::Text(text) => text,
            Param::Json(value) => value,
            Param::Flag(on) => on,
            Param::Whole(number) => number,
        }
    }
}

impl From<&str> for Param {
    fn from(text: &str) -> Self {
        Param::Text(Some(text.into()))
    }
}

impl From<Json> for Param {
    fn from(value: Json) -> Self {
        Param::Json(Some(value))
    }
}

/// Runs one statement. The drift check of this program puts tables in memory behind it.
pub type Execute<'a> = &'a mut dyn FnMut(&str, &[Param]) -> Outcome<()>;
/// Takes a level and a text.
pub type Log<'a> = &'a mut dyn FnMut(&str, &str);

fn log(level: &str, text: impl std::fmt::Display) {
    let _ = writeln!(std::io::stderr(), "[seed-db-config] {level}: {text}");
}

/// `seed-db-config.py [--sections]`: fill the tables, or only name the sections that get rows.
fn main(args: &[String]) -> i32 {
    if args.first().is_some_and(|arg| arg == "--sections") {
        let names = SECTIONS.split(' ').chain(["packages", "verbs"]);
        let text = names.fold(String::new(), |text, name| text + name + "\n");
        return i32::from(std::io::stdout().write_all(text.as_bytes()).is_err());
    }
    match seed() {
        Ok(()) => 0,
        Err(error) => {
            log("ERROR", error);
            1
        }
    }
}

fn seed() -> Outcome<()> {
    let path = std::env::var("MIOS_TOML").unwrap_or_else(|_| "/usr/share/mios/mios.toml".into());
    if !Path::new(&path).is_file() {
        return Err(format!("mios.toml not found at {path}").into());
    }
    let data = load(&path).map_err(|e| format!("Failed to parse mios.toml: {e}"))?;
    let phases =
        build_phases(&path).map_err(|e| format!("Build phase catalog unavailable: {e}"))?;
    let server = login()?.config();
    let done = || -> Outcome<()> {
        let mut client = sign_in(server, SIGN_IN_LIMIT)?;
        let mut db = client.transaction()?;
        log("INFO", "Connected to database. Starting seeding...");
        // The program is <root>/usr/libexec/mios/miosd.
        let program = std::env::current_exe()?;
        let root = program.ancestors().nth(4).unwrap_or(Path::new("/"));
        let mut prepared: HashMap<String, Statement> = HashMap::new();
        let mut execute = |sql: &str, values: &[Param]| -> Outcome<()> {
            let statement = match prepared.get(sql) {
                Some(known) => known.clone(),
                None => {
                    let new = db.prepare(sql)?;
                    prepared.insert(sql.into(), new.clone());
                    new
                }
            };
            let values: Vec<_> = values.iter().map(Param::bind).collect();
            db.execute(&statement, &values)?;
            Ok(())
        };
        fill(&mut execute, &data, &phases, root, &mut |level, text| {
            log(level, text)
        })?;
        db.commit()?;
        log("INFO", "Seeding completed successfully.");
        Ok(())
    };
    done().map_err(|error| {
        let mut text = format!("DEGRADED: database seeding failed (pgvector unavailable): {error}");
        let mut cause = error.source();
        while let Some(error) = cause {
            text.push_str(&format!(": {error}"));
            cause = error.source();
        }
        text.into()
    })
}

/// Writes every table. `root` is the repository: its scripts of the first boot become rows, and so do
/// the installer's lists beside it.
pub fn fill(db: Execute, data: &Table, phases: &[Phase], root: &Path, log: Log) -> Outcome<()> {
    configuration(db, data)?;
    log("INFO", "System configuration and config_kv seeded.");
    verbs(db, data)?;
    log("INFO", "Verbs seeded.");
    domains(db, data)?;
    log("INFO", "Domain verb mappings seeded.");
    packages(db, data)?;
    log("INFO", "package_set seeded.");
    phases_of(db, phases, root, log)?;
    log("INFO", "build_phase seeded.");
    debloat(db, &root.join(WINDOWS_LISTS), log)?;
    log("INFO", "Debloat and Xbox features/profiles seeded.");
    db(
        "UPDATE account SET home_dir = COALESCE(home_dir, '/home/' || name), \
         shell = COALESCE(shell, '/bin/bash') WHERE home_dir IS NULL OR shell IS NULL",
        &[],
    )?;
    log("INFO", "Account defaults backfilled.");
    Ok(())
}

/// The file without the credentials that [security.secret_keys] names: none may become a row.
/// A parse error names the file only, because its text can quote a credential.
pub fn load(path: &str) -> Outcome<Table> {
    let text = std::fs::read_to_string(path).map_err(|e| format!("{path}: {e}"))?;
    let table: Table = text
        .parse()
        .map_err(|_| format!("{path}: does not parse as TOML"))?;
    let mut data = Value::Table(table);
    mios_resolver::merge::normalize_mons_layer(&mut data);
    check_secret_list(&data).map_err(|e| format!("{path}: {e}"))?;
    let secret = mios_resolver::names::secret_paths(&data);
    let Value::Table(mut data) = data else {
        return Err(format!("{path}: not a table").into());
    };
    withhold(&mut data, "", &secret);
    Ok(data)
}

/// The resolver takes a malformed list for an empty or shorter one, which would store the credentials.
fn check_secret_list(data: &Value) -> Outcome<()> {
    let list = data.get("security").and_then(Value::as_table);
    let sound = match list.and_then(|table| given(table, "secret_keys")) {
        None => true,
        Some(Value::Table(list)) => ["keys", "paths"].iter().all(|of| {
            list.get(*of).is_none_or(|names| {
                names
                    .as_array()
                    .is_some_and(|names| names.iter().all(Value::is_str))
            })
        }),
        Some(_) => false,
    };
    sound
        .then_some(())
        .ok_or_else(|| "[security.secret_keys].keys or .paths is not a list of names".into())
}

fn withhold(table: &mut Table, prefix: &str, secret: &BTreeSet<String>) {
    table.retain(|key, value| {
        let path = format!("{prefix}{key}");
        if let Value::Table(inner) = value {
            withhold(inner, &format!("{path}."), secret);
        }
        !secret.contains(&path)
    });
}

#[derive(serde::Deserialize)]
pub struct Phase {
    ordinal: i32,
    script: String,
    deps: Json,
}

/// The catalog of build phases, which miosd (this program, unless MIOS_MIOSD_BIN names one) prints.
fn build_phases(path: &str) -> Outcome<Vec<Phase>> {
    let miosd = match std::env::var("MIOS_MIOSD_BIN") {
        Ok(named) => named,
        Err(_) => std::env::current_exe()?.to_string_lossy().into_owned(),
    };
    let done = run_command(
        &[&miosd, "build-phase-catalog", "--toml", path],
        None,
        Some(Duration::from_secs(30)),
    )
    .map_err(|e| format!("miosd {miosd:?}: {e}"))?;
    if done.timed_out || done.code != 0 {
        return Err(format!("{miosd} build-phase-catalog ended with {}", done.code).into());
    }
    let phases: Vec<Phase> = serde_json::from_slice(&done.stdout)?;
    if phases.is_empty() {
        return Err("native build phase catalog returned no logical phases".into());
    }
    Ok(phases)
}

/// `value` as a jsonb parameter. JSON has no date, infinity or NaN, so these are refused, without
/// quoting them.
fn json(value: &Value) -> Outcome<Json> {
    Ok(match value {
        Value::Float(number) if !number.is_finite() => {
            return Err("infinity and NaN have no JSON form".into())
        }
        Value::Datetime(_) => return Err("a date has no JSON form".into()),
        Value::Array(rows) => Json::Array(rows.iter().map(json).collect::<Outcome<_>>()?),
        Value::Table(rows) => Json::Object(
            rows.iter()
                .map(|(key, value)| Ok((key.clone(), json(value)?)))
                .collect::<Outcome<_>>()?,
        ),
        scalar => serde_json::to_value(scalar)?,
    })
}

/// `key` of `table`, unless it is empty, zero or false.
fn given<'a>(table: &'a Table, key: &str) -> Option<&'a Value> {
    table.get(key).filter(|value| match value {
        Value::String(text) => !text.is_empty(),
        Value::Integer(number) => *number != 0,
        Value::Float(number) => *number != 0.0,
        Value::Boolean(on) => *on,
        Value::Array(rows) => !rows.is_empty(),
        Value::Table(rows) => !rows.is_empty(),
        Value::Datetime(_) => true,
    })
}

fn section(table: &Table, key: &str) -> Outcome<Table> {
    match given(table, key) {
        None => Ok(Table::new()),
        Some(Value::Table(found)) => Ok(found.clone()),
        Some(_) => Err(format!("{key} is not a table").into()),
    }
}

fn text(value: &Value) -> String {
    value
        .as_str()
        .map_or_else(|| value.to_string(), str::to_owned)
}

fn whole(value: Option<&Value>) -> Outcome<i32> {
    let digits = match value {
        None => return Ok(0),
        Some(Value::Boolean(on)) => return Ok((*on).into()),
        Some(Value::Float(number)) => format!("{:.0}", number.trunc()),
        Some(value) => text(value),
    };
    let number = digits.trim().parse();
    number.map_err(|e| format!("not a whole number: {e}").into())
}

/// (scope, key, value) of every config_kv row but the defaults of the verbs. The verb table has no
/// column for some fields and domain_verb no order, so both are kept here as written.
fn rows(data: &Table) -> Outcome<Vec<(&str, &str, Json)>> {
    let mut rows = Vec::new();
    for (scope, table) in data {
        let verbs = scope == "verbs";
        if !verbs && !SECTIONS.split(' ').any(|name| name == scope) {
            continue;
        }
        for (key, value) in table.as_table().into_iter().flatten() {
            if !verbs || (key != "_defaults" && value.is_table()) {
                let value = json(value).map_err(|e| format!("{scope}.{key}: {e}"))?;
                rows.push((scope.as_str(), key.as_str(), value));
            }
        }
    }
    Ok(rows)
}

fn configuration(db: Execute, data: &Table) -> Outcome<()> {
    let add = "INSERT INTO system_config (key, value, description) VALUES ($1, $2, $3) \
               ON CONFLICT (key) DO UPDATE SET value = EXCLUDED.value";
    for name in SYSTEM_SECTIONS {
        for (key, value) in data
            .get(name)
            .and_then(Value::as_table)
            .into_iter()
            .flatten()
        {
            if name == "routing" && matches!(key.as_str(), "domains" | "nohc_allowlist") {
                continue;
            }
            let key = format!("{name}.{key}");
            let description = format!("Default configuration for {key}");
            let value = json(value).map_err(|e| format!("{key}: {e}"))?;
            db(
                add,
                &[
                    key.as_str().into(),
                    value.into(),
                    description.as_str().into(),
                ],
            )?;
        }
    }

    let add = "INSERT INTO config_kv (scope, key, value, layer, description) \
               VALUES ($1, $2, $3, 0, $4) \
               ON CONFLICT (scope, key, layer) DO UPDATE SET value = EXCLUDED.value";
    let defaults = Value::Table(section(&section(data, "verbs")?, "_defaults")?);
    let defaults = json(&defaults).map_err(|e| format!("verbs._defaults: {e}"))?;
    db(
        add,
        &[
            "verbs".into(),
            "_defaults".into(),
            defaults.into(),
            "Verbs defaults".into(),
        ],
    )?;
    for (scope, key, value) in rows(data)? {
        let description = format!("Vendor default for {scope}.{key}");
        db(
            add,
            &[
                scope.into(),
                key.into(),
                value.into(),
                description.as_str().into(),
            ],
        )?;
    }
    Ok(())
}

fn verbs(db: Execute, data: &Table) -> Outcome<()> {
    let verbs = section(data, "verbs")?;
    let defaults = section(&verbs, "_defaults")?;
    let add =
        "INSERT INTO verb (name, sig, desc_default, tier, permission, cmd, params, section, examples, \
         model_name, hidden, aliases, conflict_group, parallel_limit, max_result_chars) \
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13, $14, $15) \
         ON CONFLICT (name) DO UPDATE SET sig = EXCLUDED.sig, desc_default = EXCLUDED.desc_default, \
         tier = EXCLUDED.tier, permission = EXCLUDED.permission, cmd = EXCLUDED.cmd, \
         params = EXCLUDED.params, section = EXCLUDED.section, examples = EXCLUDED.examples, \
         model_name = EXCLUDED.model_name, hidden = EXCLUDED.hidden, aliases = EXCLUDED.aliases, \
         conflict_group = EXCLUDED.conflict_group, parallel_limit = EXCLUDED.parallel_limit, \
         max_result_chars = EXCLUDED.max_result_chars";
    for (name, verb) in &verbs {
        let (Some(own), true) = (verb.as_table(), name != "_defaults") else {
            continue;
        };
        let mut verb = defaults.clone();
        verb.extend(own.clone());
        let word = |key: &str| verb.get(key).map(text);
        let or = |key: &str, default: &str| Param::Text(word(key).or(Some(default.into())));
        let limit = |key: &str| -> Outcome<Param> {
            let number = whole(verb.get(key)).map_err(|e| format!("verbs.{name}.{key}: {e}"))?;
            Ok(Param::Whole(Some(number)))
        };
        let params = given(&verb, "params").map_or(Ok(json!({})), json)?;
        let aliases = given(&verb, "hidden_aliases").or_else(|| verb.get("aliases"));
        db(
            add,
            &[
                name.as_str().into(),
                or("sig", ""),
                or("desc", ""),
                or("tier", "common"),
                or("permission", "read"),
                Param::Text(word("cmd")),
                params.into(),
                Param::Text(word("section")),
                Param::Json(verb.get("examples").map(json).transpose()?),
                Param::Text(word("model_name")),
                Param::Flag(given(&verb, "hidden").is_some()),
                Param::Json(aliases.map(json).transpose()?),
                Param::Text(word("conflict_group")),
                limit("parallel_limit")?,
                limit("max_result_chars")?,
            ],
        )?;
    }
    Ok(())
}

fn domains(db: Execute, data: &Table) -> Outcome<()> {
    db("TRUNCATE TABLE domain_verb", &[])?;
    // A name that is no verb gets no row.
    let add = "INSERT INTO domain_verb (domain, verb_name, description) \
               SELECT $1, name, $3 FROM verb WHERE name = $2 \
               ON CONFLICT (domain, verb_name) DO UPDATE SET description = EXCLUDED.description";
    for (domain, config) in &section(&section(data, "routing")?, "domains")? {
        let Some(config) = config.as_table() else {
            continue;
        };
        let description = given(config, "desc").map(text).unwrap_or_default();
        for verb in config
            .get("verbs")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
        {
            db(
                add,
                &[
                    domain.as_str().into(),
                    Param::Text(Some(text(verb))),
                    description.as_str().into(),
                ],
            )?;
        }
    }
    Ok(())
}

fn packages(db: Execute, data: &Table) -> Outcome<()> {
    let add = "INSERT INTO package_set (name, section, pkgs, enable, layer, base_image_ref) \
               VALUES ($1, $2, $3, $4, $5, $6) ON CONFLICT (name) DO UPDATE SET \
               section = EXCLUDED.section, pkgs = EXCLUDED.pkgs, enable = EXCLUDED.enable, \
               layer = EXCLUDED.layer, base_image_ref = EXCLUDED.base_image_ref";
    for (name, set) in &section(data, "packages")? {
        let Some(set) = set.as_table().filter(|set| set.contains_key("pkgs")) else {
            continue;
        };
        let or = |key: &str, default: &str| {
            Param::Text(Some(set.get(key).map_or_else(|| default.into(), text)))
        };
        let layer = whole(set.get("layer")).map_err(|e| format!("packages.{name}.layer: {e}"))?;
        db(
            add,
            &[
                name.as_str().into(),
                or("section", "Misc"),
                given(set, "pkgs").map_or(Ok(json!([])), json)?.into(),
                Param::Flag(!set.contains_key("enable") || given(set, "enable").is_some()),
                Param::Whole(Some(layer)),
                or("base_image_ref", ""),
            ],
        )?;
    }
    Ok(())
}

fn phases_of(db: Execute, phases: &[Phase], root: &Path, log: Log) -> Outcome<()> {
    let add = "INSERT INTO build_phase (ordinal, script, stage, deps) VALUES ($1, $2, $3, $4) \
               ON CONFLICT (script) DO UPDATE SET ordinal = EXCLUDED.ordinal, \
               stage = EXCLUDED.stage, deps = EXCLUDED.deps";
    for phase in phases {
        db(
            add,
            &[
                Param::Whole(Some(phase.ordinal)),
                phase.script.as_str().into(),
                "container".into(),
                phase.deps.clone().into(),
            ],
        )?;
    }
    let scripts = [root.join("automation"), "/ctx/automation".into()]
        .into_iter()
        .find(|folder| folder.is_dir())
        .unwrap_or_else(|| PathBuf::from("/usr/share/mios/automation"));
    let scanned = scripts.display();
    log(
        "INFO",
        &format!("Scanning first-boot automation directory: {scanned}"),
    );
    let first_boot = scripts.join("firstboot");
    if first_boot.is_dir() {
        for entry in std::fs::read_dir(first_boot)? {
            let name = entry?.file_name().to_string_lossy().into_owned();
            if name.ends_with(".sh") {
                let script = format!("firstboot/{name}");
                db(
                    add,
                    &[
                        Param::Whole(None),
                        script.as_str().into(),
                        "firstboot".into(),
                        json!([]).into(),
                    ],
                )?;
            }
        }
    }
    Ok(())
}

/// The installer's lists for Windows in `folder`. A list that is absent or broken counts as empty.
fn debloat(db: Execute, folder: &Path, log: Log) -> Outcome<()> {
    let read = |name: &str| -> Outcome<Option<String>> {
        let path = folder.join(name);
        Ok(path
            .is_file()
            .then(|| std::fs::read_to_string(path))
            .transpose()?)
    };
    let mut failed = |name: &str, error| {
        log("WARNING", &format!("Failed to parse {name}: {error}"));
    };
    let policies = read("mios-debloat.json")
        .and_then(|text| Ok(text.map(|t| serde_json::from_str(&t)).transpose()?))
        .unwrap_or_else(|error| {
            failed("mios-debloat.json", error);
            None
        });
    let features = read("mios-xbox-features.txt").unwrap_or_else(|error| {
        failed("mios-xbox-features.txt", error);
        None
    });
    let add = "INSERT INTO debloat_policy (name, policy_type, rules) VALUES ($1, $2, $3) \
               ON CONFLICT (name) DO UPDATE SET policy_type = EXCLUDED.policy_type, \
               rules = EXCLUDED.rules";
    for (name, rules) in policies.unwrap_or_else(Map::new) {
        if name != "_comment" && rules.is_array() {
            let kind = match name.as_str() {
                "system_services" => "service",
                _ => "registry",
            };
            db(add, &[name.as_str().into(), kind.into(), rules.into()])?;
        }
    }
    db(
        "INSERT INTO debloat_profile (name, description) VALUES ('default', 'Default debloat profile') \
         ON CONFLICT (name) DO UPDATE SET description = EXCLUDED.description",
        &[],
    )?;
    let features: Vec<_> = features
        .iter()
        .flat_map(|text| text.lines().map(str::trim))
        .filter(|line| !line.is_empty() && !line.starts_with('#'))
        .collect();
    db(
        "INSERT INTO preset (name, description, features, debloat_profile_name) \
         VALUES ('default', 'Default preset', $1, 'default') ON CONFLICT (name) DO UPDATE SET \
         description = EXCLUDED.description, features = EXCLUDED.features, \
         debloat_profile_name = EXCLUDED.debloat_profile_name",
        &[json!(features).into()],
    )?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_file_becomes_rows_without_credentials() {
        let file = tempfile::NamedTempFile::new().unwrap();
        let loaded = |text: &str| {
            std::fs::write(file.path(), text).unwrap();
            load(&file.path().to_string_lossy())
        };
        let data = loaded(
            r#"
            stray = 1
            [unlisted]
            a = 1
            [security.secret_keys]
            keys = ["MIOS_PORTAL_PASSWORD", "MIOS_VERBS_LOGIN_TOKEN"]
            paths = ["portal.secret"]
            [portal]
            secret = "hunter2"
            password = "hunter2"
            title = "Portal"
            [routing.domains.files]
            verbs = ["b", "a"]
            [tamagotchi]
            zoom = 1.0
            [verbs]
            not_a_table = 3
            _defaults = { tier = "common" }
            login = { sig = "login", token = "hunter2", sandbox_profile = "ro" }
            "#,
        )
        .unwrap();
        let mut found = rows(&data).unwrap();
        found.sort_by_key(|row| (row.0, row.1));
        // What config_kv_rows() and verb_kv_rows() of the Python return for this file.
        let secret_keys = json!({"keys": ["MIOS_PORTAL_PASSWORD", "MIOS_VERBS_LOGIN_TOKEN"],
            "paths": ["portal.secret"]});
        assert_eq!(
            found,
            [
                ("mons", "zoom", json!(1.0)),
                ("portal", "title", json!("Portal")),
                (
                    "routing",
                    "domains",
                    json!({"files": {"verbs": ["b", "a"]}})
                ),
                ("security", "secret_keys", secret_keys),
                (
                    "verbs",
                    "login",
                    json!({"sig": "login", "sandbox_profile": "ro"})
                ),
            ]
        );

        // A refusal never quotes the file.
        let list = "is not a list of names";
        for (text, refusal) in [
            (
                "[portal]\npassword = \"hunter2\n",
                ": does not parse as TOML",
            ),
            (
                "ai.key = 'hunter2'\nsecurity.secret_keys.keys = 'MIOS_AI_KEY'",
                list,
            ),
            (
                "ai.key = 'hunter2'\nsecurity.secret_keys.keys = ['MIOS_AI_KEY', 5]",
                list,
            ),
            ("ai.key = 'hunter2'\nsecurity.secret_keys.keys = {}", list),
            ("security.secret_keys = ['MIOS_AI_KEY']", list),
            (
                "ai.key = 'hunter2'\nsecurity.secret_keys.paths = 'ai.key'",
                list,
            ),
        ] {
            let error = loaded(text).unwrap_err().to_string();
            assert!(error.ends_with(refusal), "{text}: {error}");
            assert!(!error.contains("hunter2"), "{text}: {error}");
        }
        for text in ["", "security = 3", "[security.secret_keys]"] {
            assert!(loaded(text).is_ok(), "{text}");
        }
        for text in ["[ai]\nx = nan", "[ai]\nx = [2020-01-01]"] {
            assert!(rows(&loaded(text).unwrap()).is_err(), "{text}");
        }
        let data = loaded("verbs = 'x'\nrouting = ''").unwrap();
        assert!(section(&data, "verbs").is_err());
        assert!(section(&data, "routing").unwrap().is_empty());

        // Whole numbers are read as int() does.
        assert_eq!(whole(None).unwrap(), 0);
        for (value, expected) in [
            (Value::from(7), Some(7)),
            (Value::from(-2.9), Some(-2)),
            (Value::from(true), Some(1)),
            (Value::from(" 5 "), Some(5)),
            (Value::from("x"), None),
            (Value::from(f64::NAN), None),
            (Value::from(3_000_000_000_i64), None),
        ] {
            assert_eq!(whole(Some(&value)).ok(), expected, "{value}");
        }
    }

    #[test]
    fn package_sets_and_build_phases_become_the_rows_of_the_python() {
        let root = tempfile::tempdir().unwrap();
        let scripts = root.path().join("automation/firstboot");
        std::fs::create_dir_all(&scripts).unwrap();
        for name in ["10-a.sh", "note.txt"] {
            std::fs::write(scripts.join(name), "").unwrap();
        }
        let data: Table = r#"
            [packages]
            note = "x"
            desktop = { pkgs = ["b", "a"], section = "Desktop", enable = false, layer = "3", base_image_ref = "q" }
            plain = { pkgs = [] }
            switch = { enable = false }
            "#
        .parse()
        .unwrap();
        let phases: Vec<Phase> = serde_json::from_value(
            json!([{"ordinal": 5, "script": "05-x.sh", "deps": ["01-a.sh"]}]),
        )
        .unwrap();
        let mut written = Vec::new();
        let mut store = |sql: &str, values: &[Param]| {
            let (head, tail) = sql.split_once(" VALUES ").unwrap();
            let key = tail.split_once(" ON CONFLICT ").unwrap().1;
            let values = values.iter().map(|value| match value {
                Param::Text(text) => json!(text),
                Param::Json(value) => json!(value),
                Param::Flag(flag) => json!(flag),
                Param::Whole(number) => json!(number),
            });
            let key = key.split_once(" DO UPDATE SET ").unwrap().0;
            written.push((format!("{head} {key}"), Json::Array(values.collect())));
            Ok(())
        };
        packages(&mut store, &data).unwrap();
        phases_of(&mut store, &phases, root.path(), &mut |_, _| {}).unwrap();
        let sets =
            "INSERT INTO package_set (name, section, pkgs, enable, layer, base_image_ref) (name)";
        let steps = "INSERT INTO build_phase (ordinal, script, stage, deps) (script)";
        for (at, (label, statement, values)) in [
            (
                "a whole set",
                sets,
                json!(["desktop", "Desktop", ["b", "a"], false, 3, "q"]),
            ),
            (
                "a set with defaults",
                sets,
                json!(["plain", "Misc", [], true, 0, ""]),
            ),
            (
                "a build phase",
                steps,
                json!([5, "05-x.sh", "container", ["01-a.sh"]]),
            ),
            (
                "a first boot script",
                steps,
                json!([null, "firstboot/10-a.sh", "firstboot", []]),
            ),
        ]
        .into_iter()
        .enumerate()
        {
            assert_eq!(written[at], (statement.to_owned(), values), "{label}");
        }
        assert_eq!(written.len(), 4);
    }

    #[test]
    fn from_test_mios_firstboot_seeders() {
        let shipped = concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../../usr/share/mios/mios.toml"
        );
        let text = std::fs::read_to_string(shipped).unwrap();
        let mut whole: Table = text.parse().unwrap();
        let secret = mios_resolver::names::secret_paths(&Value::Table(whole.clone()));
        assert!(secret.contains("identity.default_password"));

        // Every section of the shipped file is stored whole, but for its credentials.
        for path in &secret {
            let (parents, leaf) = path.rsplit_once('.').unwrap();
            // The list also names credentials that only a machine's own file holds.
            let table = parents
                .split('.')
                .try_fold(&mut whole, |table, key| table.get_mut(key)?.as_table_mut());
            table.and_then(|table| table.remove(leaf));
        }
        let mut expected = Vec::new();
        for (scope, table) in &whole {
            for (key, value) in table.as_table().into_iter().flatten() {
                if scope != "verbs" || (key != "_defaults" && value.is_table()) {
                    expected.push((scope.as_str(), key.as_str(), json(value).unwrap()));
                }
            }
        }
        let data = load(shipped).unwrap();
        assert!(
            rows(&data).unwrap() == expected,
            "a shipped section is not stored whole"
        );

        // Without the list of credentials the password would be stored.
        let file = tempfile::NamedTempFile::new().unwrap();
        let list = whole["security"].as_table_mut().unwrap();
        list.insert("secret_keys".into(), Value::Table(Table::new()));
        let identity = whole["identity"].as_table_mut().unwrap();
        identity.insert("default_password".into(), "hunter2".into());
        std::fs::write(file.path(), whole.to_string()).unwrap();
        let data = load(&file.path().to_string_lossy()).unwrap();
        let password = ("identity", "default_password", json!("hunter2"));
        assert!(rows(&data).unwrap().contains(&password));
    }
}
