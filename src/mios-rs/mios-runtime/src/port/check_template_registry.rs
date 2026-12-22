// AI-hint: Lints the [templates.*] registry of mios.toml against the templates directory, and writes the build catalog held in PostgreSQL as JSON files into the build context.
// AI-related: usr/share/mios/mios.toml [templates] [template_registry] [materialize.projectors], usr/share/mios/templates/, automation/02-materialize-build-ctx.sh, automation/98-drift-checks.sh, src/mios-rs/mios-runtime/src/shared/mios_db_login.rs
use crate::{
    shared::mios_db_login,
    support::{at, Json, Outcome},
};
use std::{
    collections::{BTreeMap, BTreeSet},
    ffi::OsString,
    fs,
    io::Write,
    path::{Path, PathBuf},
    time::Duration,
};

pub const TOOLS: &[crate::Tool] = &[
    ("check-template-registry", check),
    ("materialize-build-ctx.py", materialize_main),
];

const TEMPLATES: &str = "usr/share/mios/templates";
/// A [templates.<name>] sub-table that is not a template type.
const NON_TYPE: &str = "placeholders";

fn quoted(value: &toml::Value) -> String {
    value
        .as_str()
        .map_or_else(|| value.to_string(), |text| format!("'{text}'"))
}

/// Every alternative of `pattern` is ^...$; an unescaped `|` before `^` starts the next one.
fn anchored(pattern: &str) -> bool {
    pattern.starts_with('^')
        && pattern.ends_with('$')
        && pattern
            .match_indices("|^")
            .all(|(cut, _)| pattern[..cut].ends_with(['$', '\\']))
}

fn lint(root: &Path) -> Outcome<Vec<String>> {
    let path = root.join("usr/share/mios/mios.toml");
    let ssot: toml::Value = fs::read_to_string(&path)
        .map_err(|error| format!("{}: {error}", path.display()))?
        .parse::<toml::Table>()
        .map_err(|error| format!("{}: {error}", path.display()))?
        .into();
    let list = |key| at(&ssot, key).and_then(toml::Value::as_array);
    let Some(styles) = list("template_registry.comment_styles").filter(|list| !list.is_empty())
    else {
        return Ok(vec![
            "[template_registry].comment_styles missing or empty in mios.toml".into(),
        ]);
    };
    let ignored: Vec<_> = list("template_registry.non_template_entries")
        .into_iter()
        .flatten()
        .filter_map(toml::Value::as_str)
        .collect();
    let types: BTreeMap<_, _> = at(&ssot, "templates")
        .and_then(toml::Value::as_table)
        .into_iter()
        .flatten()
        .filter(|row| row.0 != NON_TYPE)
        .collect();

    let mut errors = Vec::new();
    for (name, spec) in &types {
        let mut wrong = |what: String| errors.push(format!("[templates.{name}] {what}"));
        if !spec.is_table() {
            wrong("is not a table".into());
            continue;
        }
        match spec.get("match").and_then(toml::Value::as_str) {
            None => wrong("match missing or not a string".into()),
            Some(pattern) => {
                if let Err(error) = regex::Regex::new(pattern) {
                    let text = error.to_string();
                    let reason = text.lines().last().unwrap_or_default();
                    wrong(format!("match does not compile: {reason}"));
                }
                if !anchored(pattern) {
                    wrong(format!("match is not anchored ^...$: {pattern}"));
                }
            }
        }
        if let Some(comment) = spec.get("comment").filter(|c| !styles.contains(c)) {
            let styles: Vec<_> = styles.iter().map(quoted).collect();
            let styles = styles.join(", ");
            wrong(format!("comment {} not in [{styles}]", quoted(comment)));
        }
        for key in ["required_markers", "required_ordered"] {
            let strings = |value: &toml::Value| {
                value
                    .as_array()
                    .is_some_and(|list| list.iter().all(toml::Value::is_str))
            };
            if spec.get(key).is_some_and(|value| !strings(value)) {
                wrong(format!("{key} must be a list of strings"));
            }
        }
    }

    let folder = root.join(TEMPLATES);
    let mut present = BTreeSet::new();
    if folder.is_dir() {
        for entry in fs::read_dir(&folder)? {
            present.insert(entry?.file_name().to_string_lossy().into_owned());
        }
    }
    for name in types.keys() {
        if !present.contains(*name) || !folder.join(name).exists() {
            errors.push(format!(
                "[templates.{name}] has no {TEMPLATES}/{name} entry"
            ));
        }
    }
    for entry in &present {
        if !types.contains_key(entry) && !ignored.contains(&entry.as_str()) {
            errors.push(format!(
                "{TEMPLATES}/{entry} has no [templates.{entry}] registry entry"
            ));
        }
    }
    Ok(errors)
}

/// `check-template-registry [--root DIR]`: 1 on any violation, 2 on a bad argument.
fn check(args: &[String]) -> i32 {
    const USAGE: &str = "usage: check-template-registry [-h] [--root ROOT]";
    let mut root = "/";
    let mut rest = args.iter().map(String::as_str);
    while let Some(arg) = rest.next() {
        let value = match arg {
            "-h" | "--help" => {
                let _ = writeln!(std::io::stdout(), "{USAGE}");
                return 0;
            }
            "--root" => rest.next().filter(|value| !value.starts_with('-')),
            _ => arg.strip_prefix("--root="),
        };
        let Some(value) = value else {
            let _ = writeln!(
                std::io::stderr(),
                "{USAGE}\ncheck-template-registry: error: bad argument: {arg}"
            );
            return 2;
        };
        root = value;
    }
    let errors = lint(Path::new(root)).unwrap_or_else(|error| vec![error.to_string()]);
    for error in &errors {
        let _ = writeln!(std::io::stderr(), "check-template-registry: {error}");
    }
    i32::from(!errors.is_empty())
}

fn log(level: &str, text: impl std::fmt::Display) {
    let _ = writeln!(std::io::stderr(), "[materialize-build-ctx] {level}: {text}");
}

/// The rows of a query, one JSON object per row in column order.
type Query<'a> = &'a mut dyn FnMut(&str) -> Outcome<Vec<String>>;

/// The rows of `sql`; a `column` that holds JSON text inside a JSON string is unwrapped.
fn rows(query: Query, sql: &str, column: &str) -> Outcome<Vec<Json>> {
    let mut found = Vec::new();
    for text in query(sql)? {
        let mut row = Json::parse(&text)?;
        if let Json::Dict(cells) = &mut row {
            for (_, value) in cells.iter_mut().filter(|cell| cell.0 == column) {
                if let Json::Str(inner) = value {
                    *value = Json::parse(inner)?;
                }
            }
        }
        found.push(row);
    }
    Ok(found)
}

/// Writes the catalog into `ctx`, and the build phases also beside the mios.toml at `ssot`.
fn materialize(query: Query, ctx: &Path, ssot: Option<&Path>) -> Outcome<()> {
    let save = |folder: &Path, name: &str, value: &Json| {
        fs::write(folder.join(name), value.pretty(2, false, true))
    };
    let sets = rows(
        query,
        "SELECT name, section, pkgs, enable, layer, base_image_ref FROM package_set ORDER BY name",
        "pkgs",
    )?;
    let count = sets.len();
    save(ctx, "package_sets.json", &Json::List(sets))?;
    log(
        "INFO",
        format_args!("Materialized package_sets.json ({count} sets)"),
    );

    let phases = rows(
        query,
        "SELECT ordinal, script, stage, deps FROM build_phase \
         ORDER BY stage, ordinal NULLS LAST, script",
        "deps",
    )?;
    let count = phases.len();
    let phases = Json::List(phases);
    save(ctx, "build_phases.json", &phases)?;
    log(
        "INFO",
        format_args!("Materialized build_phases.json ({count} phases)"),
    );
    if let Some(ssot) = ssot {
        let ssot = std::path::absolute(ssot)?;
        let folder = ssot.parent().unwrap_or(&ssot);
        if folder != Path::new("/ctx") && folder != std::path::absolute(ctx)? {
            let done = fs::create_dir_all(folder)
                .and_then(|()| save(folder, "build_phases.json", &phases));
            let folder = folder.display();
            match done {
                Ok(()) => log(
                    "INFO",
                    format_args!("Also materialized build_phases.json to {folder}"),
                ),
                Err(error) => log(
                    "WARNING",
                    format_args!("Could not write build_phases.json to {folder}: {error}"),
                ),
            }
        }
    }

    let mut debloat = Vec::new();
    for (key, sql, column) in [
        (
            "policies",
            "SELECT name, policy_type, rules FROM debloat_policy ORDER BY name",
            "rules",
        ),
        (
            "profiles",
            "SELECT name, description FROM debloat_profile ORDER BY name",
            "",
        ),
        (
            "presets",
            "SELECT name, description, features, debloat_profile_name FROM preset ORDER BY name",
            "features",
        ),
    ] {
        debloat.push((key.into(), Json::List(rows(query, sql, column)?)));
    }
    save(ctx, "debloat_profiles.json", &Json::Dict(debloat))?;
    log("INFO", "Materialized debloat_profiles.json");
    Ok(())
}

/// A client of the server at `url`, which gets `patience` per address and twice that in all: the
/// driver's own limit ends once the socket is open, so a server that accepts and stays silent would
/// hold the build for ever.
fn connect(url: &str, patience: Duration) -> Outcome<postgres::Client> {
    let mut config: postgres::Config = url.parse()?;
    config.connect_timeout(patience);
    let (send, answer) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let _ = send.send(config.connect(postgres::NoTls));
    });
    Ok(answer
        .recv_timeout(patience * 2)
        .map_err(|_| "the server gave no answer in time")??)
}

/// The mios.toml the environment names: TOML_PATH, else MIOS_TOML; an empty one names nothing.
fn named_ssot(env: impl Fn(&str) -> Option<OsString>) -> Option<OsString> {
    ["TOML_PATH", "MIOS_TOML"]
        .into_iter()
        .filter_map(env)
        .find(|path| !path.is_empty())
}

fn materialize_main(_: &[String]) -> i32 {
    let ctx = std::env::var_os("MIOS_BUILD_CTX").map_or_else(|| "/ctx".into(), PathBuf::from);
    let shown = ctx.display();
    let made = if ctx.as_os_str().is_empty() {
        Err(std::io::ErrorKind::NotFound.into())
    } else {
        fs::create_dir_all(&ctx)
    };
    if let Err(error) = made {
        log(
            "ERROR",
            format_args!("Failed to create context directory {shown}: {error}"),
        );
        return 1;
    }
    let ssot = named_ssot(|name| std::env::var_os(name)).or_else(|| {
        ["/etc/mios/mios.toml", "/usr/share/mios/mios.toml"]
            .iter()
            .find(|path| Path::new(path).is_file())
            .map(|path| (*path).into())
    });
    let done = || -> Outcome<()> {
        let url = mios_db_login::url(&mios_db_login::login()?);
        let mut client = connect(&url, Duration::from_secs(5))?;
        log(
            "INFO",
            format_args!(
                "Connected to database. Starting materialization of build context to {shown}..."
            ),
        );
        let mut query = |sql: &str| -> Outcome<Vec<String>> {
            let sql = format!("SELECT row_to_json(r)::text FROM ({sql}) r");
            let found = client.query(&sql, &[])?;
            Ok(found
                .iter()
                .map(|row| row.try_get(0))
                .collect::<Result<_, _>>()?)
        };
        materialize(&mut query, &ctx, ssot.as_deref().map(Path::new))
    };
    match done() {
        Ok(()) => 0,
        Err(error) => {
            // The driver says only "db error"; what the server said is its source.
            let cause = error
                .source()
                .map_or_else(String::new, |cause| format!(": {cause}"));
            log(
                "ERROR",
                format_args!("Database materialization failed: {error}{cause}"),
            );
            1
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tree(ssot: &str) -> tempfile::TempDir {
        let root = tempfile::tempdir().unwrap();
        let share = root.path().join("usr/share/mios");
        fs::create_dir_all(share.join("templates")).unwrap();
        fs::write(share.join("mios.toml"), ssot).unwrap();
        root
    }

    #[test]
    fn every_registry_fault_is_named_in_the_order_python_names_it() {
        let root = tree(
            r#"
[template_registry]
comment_styles = ["hash", "md"]
non_template_entries = ["skip"]
[templates]
scalar = 3
[templates.placeholders]
a = 1
[templates.ok]
match = '^a\|b$|^c$'
comment = "md"
required_markers = ["x"]
[templates.pam]
match = '^(open$'
comment = "semicolon"
required_ordered = "x"
[templates.gone]
match = 'x$|^y$'
[templates.dangling]
required_markers = [1]
"#,
        );
        let folder = root.path().join(TEMPLATES);
        for name in ["pam", "extra"] {
            fs::create_dir(folder.join(name)).unwrap();
        }
        for name in ["ok", "skip"] {
            fs::write(folder.join(name), "").unwrap();
        }
        std::os::unix::fs::symlink("nowhere", folder.join("dangling")).unwrap();
        assert_eq!(
            lint(root.path()).unwrap(),
            [
                "[templates.dangling] match missing or not a string",
                "[templates.dangling] required_markers must be a list of strings",
                "[templates.gone] match is not anchored ^...$: x$|^y$",
                "[templates.pam] match does not compile: error: unclosed group",
                "[templates.pam] comment 'semicolon' not in ['hash', 'md']",
                "[templates.pam] required_ordered must be a list of strings",
                "[templates.scalar] is not a table",
                "[templates.dangling] has no usr/share/mios/templates/dangling entry",
                "[templates.gone] has no usr/share/mios/templates/gone entry",
                "[templates.scalar] has no usr/share/mios/templates/scalar entry",
                "usr/share/mios/templates/extra has no [templates.extra] registry entry",
            ]
        );
    }

    #[test]
    fn a_registry_that_cannot_be_read_fails() {
        let status =
            |root: &Path, flag: &str| check(&[flag.to_owned(), root.to_str().unwrap().to_owned()]);
        let clean = tree("[template_registry]\ncomment_styles = ['hash']\n");
        assert_eq!(status(clean.path(), "--root"), 0);
        assert_eq!(status(clean.path(), "--bogus"), 2);
        assert_eq!(status(&clean.path().join("absent"), "--root"), 1);
        assert_eq!(status(tree("[templates]\n").path(), "--root"), 1);
        assert_eq!(status(tree("[templates\n").path(), "--root"), 1);
    }

    #[test]
    fn a_server_that_accepts_and_says_nothing_is_given_up() {
        let silent = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = silent.local_addr().unwrap().port();
        let url = format!("postgresql://a:b@127.0.0.1:{port}/mios");
        let error = connect(&url, Duration::from_millis(50)).err().unwrap();
        assert_eq!(error.to_string(), "the server gave no answer in time");
    }

    #[test]
    fn toml_path_names_the_ssot_before_mios_toml() {
        let named = |toml_path: Option<&str>, mios_toml: Option<&str>| {
            named_ssot(|name| {
                match name {
                    "TOML_PATH" => toml_path,
                    "MIOS_TOML" => mios_toml,
                    _ => None,
                }
                .map(Into::into)
            })
        };
        assert_eq!(named(Some("/a"), Some("/b")), Some("/a".into()));
        assert_eq!(named(Some(""), Some("/b")), Some("/b".into()));
        assert_eq!(named(None, Some("/b")), Some("/b".into()));
        assert_eq!(named(None, None), None);
    }

    fn answer(sql: &str) -> Outcome<Vec<String>> {
        let found: &[&str] = if sql.contains("FROM package_set") {
            &[
                r#"{"name":"alpha","section":"Café","pkgs":[],"enable":true}"#,
                r#"{"name":"twice","section":null,"pkgs":"[\"q\", 1.50]","enable":false}"#,
            ]
        } else if sql.contains("FROM build_phase") {
            &[r#"{"ordinal":null,"script":"[1]","stage":"container","deps":["a.sh"]}"#]
        } else if sql.contains("FROM preset") {
            return Err("no such table".into());
        } else {
            &[]
        };
        Ok(found.iter().map(|row| (*row).to_owned()).collect())
    }

    #[test]
    fn the_files_are_the_ones_python_writes() {
        let root = tempfile::tempdir().unwrap();
        let ctx = root.path().join("ctx");
        fs::create_dir(&ctx).unwrap();
        let ssot = root.path().join("made/for/it/mios.toml");
        let read = |path: &Path| fs::read_to_string(path).unwrap();

        // A query that fails leaves what was written before it, and no later file.
        assert!(materialize(&mut answer, &ctx, Some(&ssot)).is_err());
        assert!(!ctx.join("debloat_profiles.json").exists());
        assert_eq!(
            read(&ctx.join("package_sets.json")),
            "[\n  {\n    \"name\": \"alpha\",\n    \"section\": \"Caf\\u00e9\",\n    \"pkgs\": [],\n    \
             \"enable\": true\n  },\n  {\n    \"name\": \"twice\",\n    \"section\": null,\n    \
             \"pkgs\": [\n      \"q\",\n      1.5\n    ],\n    \"enable\": false\n  }\n]"
        );
        let phases = "[\n  {\n    \"ordinal\": null,\n    \"script\": \"[1]\",\n    \
                      \"stage\": \"container\",\n    \"deps\": [\n      \"a.sh\"\n    ]\n  }\n]";
        assert_eq!(read(&ctx.join("build_phases.json")), phases);
        assert_eq!(read(&ssot.with_file_name("build_phases.json")), phases);

        // A folder that cannot be made beside mios.toml is only a warning.
        let blocked = ctx.join("package_sets.json/mios.toml");
        let mut empty = |_: &str| Ok(Vec::new());
        materialize(&mut empty, &ctx, Some(&blocked)).unwrap();
        assert_eq!(
            read(&ctx.join("debloat_profiles.json")),
            "{\n  \"policies\": [],\n  \"profiles\": [],\n  \"presets\": []\n}"
        );
    }
}
