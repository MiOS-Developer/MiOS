// AI-hint: RBAC tiers, CLI SQL safety, and the round trip of mios.toml through the database: the seeder and both materializers run against tables in memory, and what comes back must equal the source.
// AI-related: src/mios-rs/mios-runtime/src/port/seed_db_config.rs, src/mios-rs/mios-runtime/src/port/materialize_config_toml.rs, src/mios-rs/mios-runtime/src/port/check_template_registry.rs, usr/share/mios/mios.toml, usr/libexec/mios

use super::audit;
use super::{Check, DriftCtx, Verdict};
use regex::Regex;
use std::collections::BTreeSet;
use toml::Value;

const SSOT: &str = "usr/share/mios/mios.toml";
const LIBEXEC: &str = "usr/libexec/mios";

/// The SSOT as written and as parsed. Its text can hold a credential, so a parse error names the place only.
fn source(ctx: &DriftCtx) -> Result<(String, Value), String> {
    let text = audit::read(&ctx.root, SSOT)?;
    // The parser here skips a byte-order mark; the other TOML readers of the file refuse one.
    if text.starts_with('\u{feff}') {
        return Err(format!(
            "{SSOT}:1: starts with a byte-order mark, which other TOML readers refuse"
        ));
    }
    let doc = text.parse().map_err(|e: toml::de::Error| {
        let place = e
            .span()
            .map_or_else(String::new, |at| format!(" at byte range {at:?}"));
        format!("{SSOT}: invalid TOML{place} (values withheld)")
    })?;
    Ok((text, doc))
}

pub struct DBSeedCoverageCheck;
impl Check for DBSeedCoverageCheck {
    fn id(&self) -> &'static str {
        "check_db_seed_coverage"
    }
    fn describe(&self) -> &'static str {
        "Assert the DB seeder stores every SSOT section and lists no section the SSOT lacks"
    }
    fn run(&self, ctx: &DriftCtx) -> Verdict {
        audit::verdict(round_trip::seed_coverage(ctx))
    }
}

pub struct DriftProjectionCheck;
impl Check for DriftProjectionCheck {
    fn id(&self) -> &'static str {
        "check_drift_projection"
    }
    fn describe(&self) -> &'static str {
        "Assert DB to TOML materialization round-trip is lossless"
    }
    fn run(&self, ctx: &DriftCtx) -> Verdict {
        audit::verdict(round_trip::projection(ctx))
    }
}

pub struct DriftBuildCatalogCheck;
impl Check for DriftBuildCatalogCheck {
    fn id(&self) -> &'static str {
        "check_drift_build_catalog"
    }
    fn describe(&self) -> &'static str {
        "Assert package sets, build phases and debloat lists survive the DB to build context round-trip"
    }
    fn run(&self, ctx: &DriftCtx) -> Verdict {
        audit::verdict(round_trip::build_catalog(ctx))
    }
}

/// The programs are part of the Unix build only.
#[cfg(not(unix))]
mod round_trip {
    use super::{audit::Audit, DriftCtx};

    fn absent() -> Audit {
        Err("the DB seeder and materializers are built for Unix only; run this check there".into())
    }
    pub fn seed_coverage(_: &DriftCtx) -> Audit {
        absent()
    }
    pub fn projection(_: &DriftCtx) -> Audit {
        absent()
    }
    pub fn build_catalog(_: &DriftCtx) -> Audit {
        absent()
    }
}

/// The seeder and the materializers run against tables in memory. Their findings name keys and kinds,
/// never a value of the SSOT, which can be a credential.
#[cfg(unix)]
mod round_trip {
    use super::{audit, source, DriftCtx, LIBEXEC, SSOT};
    use mios_runtime::{
        port::{
            check_template_registry::{materialize, Query},
            materialize_config_toml::{apply, from_database, project, Table},
            seed_db_config::{fill, load, Execute, Log, Param, Phase, SECTIONS, WINDOWS_LISTS},
        },
        support::Outcome,
    };
    use regex::{Captures, Regex};
    use serde_json::{json, Value as Json};
    use std::{
        cmp::Ordering,
        collections::{BTreeMap, BTreeSet, HashMap},
        fs,
        os::unix::fs::{MetadataExt, PermissionsExt},
        path::{Path, PathBuf},
        rc::Rc,
    };
    use toml::Value;

    const SEED: &str = "seed-db-config.py";
    const TO_TOML: &str = "materialize-config-toml.py";
    const TO_BUILD: &str = "materialize-build-ctx.py";
    const SEED_SOURCE: &str = "src/mios-rs/mios-runtime/src/port/seed_db_config.rs";

    type Printer = fn(Query, Option<i64>, (Vec<String>, Table)) -> Outcome<String>;

    /// What the checks run. A test puts a broken program in.
    #[derive(Clone, Copy)]
    pub(super) struct Programs {
        pub seed: fn(Execute, &toml::Table, &[Phase], &Path, Log) -> Outcome<()>,
        pub apply: fn(Query, Option<i64>, &Path, bool, Log) -> Outcome<i32>,
        pub project: Printer,
        pub materialize: fn(Query, &Path, Option<&Path>, Log) -> Outcome<()>,
    }

    pub(super) const PROGRAMS: Programs = Programs {
        seed: fill,
        apply,
        project,
        materialize,
    };

    pub fn seed_coverage(ctx: &DriftCtx) -> audit::Audit {
        seed_coverage_of(ctx, PROGRAMS, SECTIONS)
    }

    pub fn projection(ctx: &DriftCtx) -> audit::Audit {
        projection_of(ctx, PROGRAMS)
    }

    pub fn build_catalog(ctx: &DriftCtx) -> audit::Audit {
        build_catalog_of(ctx, PROGRAMS)
    }

    // ---- the tables ----

    /// Where a column of a new row comes from.
    enum Origin {
        Value(usize),
        Fixed(Json),
        /// The name of the verb that parameter 2 names.
        Verb,
    }

    /// An INSERT ... ON CONFLICT ... DO UPDATE.
    struct Insert {
        table: String,
        columns: Vec<(String, Origin)>,
        key: Vec<String>,
        update: Vec<String>,
    }

    /// The tables, each a row per unique key. It runs the statements themselves, by their own column
    /// lists, so that a column written to or read from the wrong place shows as a changed value.
    pub(super) struct Store {
        pub tables: BTreeMap<String, BTreeMap<String, Table>>,
        /// The table that cannot be read; an empty name stands for all of them.
        pub refused: Option<&'static str>,
        pub read: BTreeSet<String>,
        known: HashMap<String, Rc<Insert>>,
        insert: Regex,
        select: Regex,
        column: Regex,
        number: Regex,
    }

    impl Store {
        pub fn new() -> Outcome<Self> {
            Ok(Self {
                tables: BTreeMap::new(),
                refused: None,
                read: BTreeSet::new(),
                known: HashMap::new(),
                insert: Regex::new(
                    r"^INSERT INTO (\w+) \(([^)]*)\) (?:VALUES \(([^)]*)\)|SELECT ([^)]*) FROM verb WHERE name = \$2) ON CONFLICT \(([^)]*)\) DO UPDATE SET (.+)$",
                )?,
                select: Regex::new(
                    r"^SELECT (.+) FROM (\w+)(?: WHERE layer = (-?\d+))? ORDER BY (.+)$",
                )?,
                column: Regex::new(
                    r#"(?:coalesce\((\w+), ([^)]*)\)|(\w+))(?: AS "?(\w+)"?)?(?:, |$)"#,
                )?,
                number: Regex::new(r#""(?:[^"\\]|\\.)*"|-?[0-9.]+e[-+]?[0-9]+"#)?,
            })
        }

        fn parse_insert(&self, sql: &str) -> Outcome<Insert> {
            let found = self.insert.captures(sql);
            let found = found.ok_or_else(|| format!("a statement this check cannot run: {sql}"))?;
            let list = |group: usize| {
                let text = found.get(group).map_or("", |text| text.as_str());
                text.split(", ").map(str::to_owned).collect::<Vec<_>>()
            };
            let verb = found.get(4).is_some();
            let origins = list(if verb { 4 } else { 3 });
            let columns = list(2);
            if origins.len() != columns.len() {
                return Err(format!("columns and values do not match: {sql}").into());
            }
            let origins = origins.into_iter().map(|text| {
                Ok(match text.strip_prefix('$') {
                    Some(place) => Origin::Value(place.parse::<usize>()?.saturating_sub(1)),
                    None if verb && text == "name" => Origin::Verb,
                    None => Origin::Fixed(literal(&text)?),
                })
            });
            let update = list(6)
                .into_iter()
                .map(|set| match set.split_once(" = EXCLUDED.") {
                    Some((column, same)) if column == same => Ok(set[..column.len()].to_owned()),
                    _ => Err(format!("an update this check cannot run: {set}").into()),
                });
            Ok(Insert {
                table: found[1].to_owned(),
                columns: columns
                    .into_iter()
                    .zip(origins.collect::<Outcome<Vec<_>>>()?)
                    .collect(),
                key: list(5),
                update: update.collect::<Outcome<_>>()?,
            })
        }

        pub fn execute(&mut self, sql: &str, values: &[Param]) -> Outcome<()> {
            if let Some(table) = sql.strip_prefix("TRUNCATE TABLE ") {
                self.tables.remove(table);
                return Ok(());
            }
            // The accounts are no part of the configuration.
            if sql.starts_with("UPDATE account ") {
                return Ok(());
            }
            let insert = match self.known.get(sql) {
                Some(insert) => insert.clone(),
                None => {
                    let insert = Rc::new(self.parse_insert(sql)?);
                    self.known.insert(sql.into(), insert.clone());
                    insert
                }
            };
            let given = |place: usize| -> Outcome<Json> {
                Ok(
                    match values.get(place).ok_or("a statement lacks a value")? {
                        Param::Text(text) => json!(text),
                        Param::Json(value) => json!(value),
                        Param::Flag(on) => json!(on),
                        Param::Whole(number) => json!(number),
                    },
                )
            };
            let mut row = Table::new();
            for (column, origin) in &insert.columns {
                let value = match origin {
                    Origin::Value(place) => given(*place)?,
                    Origin::Fixed(value) => value.clone(),
                    Origin::Verb => {
                        let name = given(1)?;
                        let verbs = self.tables.get("verb");
                        if !verbs.is_some_and(|rows| rows.contains_key(&json!([name]).to_string()))
                        {
                            return Ok(());
                        }
                        name
                    }
                };
                row.insert(column.clone(), value);
            }
            if row.values().any(has_nul) {
                return Err("the server stores no NUL character".into());
            }
            let key: Vec<_> = insert.key.iter().map(|column| row.get(column)).collect();
            let rows = self.tables.entry(insert.table.clone()).or_default();
            match rows.get_mut(&json!(key).to_string()) {
                None => {
                    rows.insert(json!(key).to_string(), row);
                }
                Some(held) => {
                    for column in &insert.update {
                        held.insert(column.clone(), row.remove(column).unwrap_or_default());
                    }
                }
            }
            Ok(())
        }

        /// The rows as the server's row_to_json writes them.
        pub fn query(&mut self, sql: &str) -> Outcome<Vec<String>> {
            let found = self.select.captures(sql);
            let found = found.ok_or_else(|| format!("a query this check cannot run: {sql}"))?;
            let table = &found[2];
            if self
                .refused
                .is_some_and(|name| name.is_empty() || name == table)
            {
                return Err("refused by the check".into());
            }
            self.read.insert(table.to_owned());
            let layer = found
                .get(3)
                .map(|rank| rank.as_str().parse::<i64>())
                .transpose()?;
            let empty = BTreeMap::new();
            let held = self.tables.get(table).unwrap_or(&empty);
            let mut rows: Vec<&Table> = held
                .values()
                .filter(|row| layer.is_none_or(|rank| row.get("layer") == Some(&json!(rank))))
                .collect();
            let cell = |row: &Table, column: &str| {
                let value = row.get(column).cloned();
                value.ok_or_else(|| format!("{table} has no column {column} that was seeded"))
            };
            // By default the server puts NULL last too.
            let order: Vec<&str> = found[4]
                .split(", ")
                .map(|column| column.trim_end_matches(" NULLS LAST"))
                .collect();
            rows.sort_by(|a, b| {
                order
                    .iter()
                    .map(|column| compare(a.get(*column), b.get(*column)))
                    .find(|order| order.is_ne())
                    .unwrap_or(Ordering::Equal)
            });
            let columns: Vec<_> = self.column.captures_iter(&found[1]).collect();
            if columns.iter().map(|column| column[0].len()).sum::<usize>() != found[1].len() {
                return Err(format!("columns this check cannot read: {sql}").into());
            }
            let mut texts = Vec::new();
            for row in rows {
                let mut out = Table::new();
                for column in &columns {
                    let part = |group: usize| column.get(group).map(|text| text.as_str());
                    let name = part(1).or(part(3)).unwrap_or_default();
                    let mut value = cell(row, name)?;
                    if let (Json::Null, Some(usual)) = (&value, part(2)) {
                        value = literal(usual)?;
                    }
                    out.insert(part(4).unwrap_or(name).to_owned(), value);
                }
                // jsonb holds a number by its digits, without an exponent.
                let text = json!(out).to_string();
                let text = self.number.replace_all(&text, |found: &Captures| {
                    let float = found[0].parse::<f64>();
                    float.map_or_else(|_| found[0].to_owned(), |float| float.to_string())
                });
                texts.push(text.into_owned());
            }
            Ok(texts)
        }
    }

    fn has_nul(value: &Json) -> bool {
        match value {
            Json::String(text) => text.contains('\0'),
            Json::Array(rows) => rows.iter().any(has_nul),
            Json::Object(rows) => rows
                .iter()
                .any(|(key, value)| key.contains('\0') || has_nul(value)),
            _ => false,
        }
    }

    /// A constant of a statement: 'text', a number or false.
    fn literal(text: &str) -> Outcome<Json> {
        let quoted = text
            .strip_prefix('\'')
            .and_then(|rest| rest.strip_suffix('\''));
        Ok(match quoted {
            Some(text) => text.into(),
            None => serde_json::from_str(text)?,
        })
    }

    fn compare(a: Option<&Json>, b: Option<&Json>) -> Ordering {
        let null = |value: Option<&Json>| value.is_none_or(Json::is_null);
        null(a).cmp(&null(b)).then_with(|| {
            let number = |value: Option<&Json>| value.and_then(Json::as_i64);
            let text = |value: Option<&Json>| value.and_then(Json::as_str).map(str::to_owned);
            (number(a), text(a)).cmp(&(number(b), text(b)))
        })
    }

    // ---- shared by the three checks ----

    /// The name in the image must start this program: anything else there is not what is checked here.
    fn linked(ctx: &DriftCtx, name: &str) -> Result<(), String> {
        let rel = format!("{LIBEXEC}/{name}");
        let target = fs::read_link(ctx.root.join(&rel)).map_err(|e| {
            format!("{rel}: no link to miosd, so what runs there is not what this check runs: {e}")
        })?;
        match target.file_name() {
            Some(program) if program == "miosd" => Ok(()),
            _ => Err(format!(
                "{rel}: links to {}, not to miosd",
                target.display()
            )),
        }
    }

    /// The tables as the seeder fills them from the SSOT, and its warnings.
    pub(super) fn seeded(
        ctx: &DriftCtx,
        programs: Programs,
        phases: &[Phase],
    ) -> Result<(Store, Vec<String>), String> {
        linked(ctx, SEED)?;
        let mut warnings = Vec::new();
        let mut run = || -> Outcome<Store> {
            let data = load(&ctx.root.join(SSOT).to_string_lossy())?;
            let mut store = Store::new()?;
            (programs.seed)(
                &mut |sql, values| store.execute(sql, values),
                &data,
                phases,
                &ctx.root,
                &mut |level, text| {
                    if level != "INFO" {
                        warnings.push(format!("{SEED}: {text}"));
                    }
                },
            )?;
            Ok(store)
        };
        let store = run().map_err(|e| format!("{SEED}: seeding the tables failed: {e}"))?;
        Ok((store, warnings))
    }

    /// [materialize.projectors] must give the program the tables it reads.
    fn registered(doc: &Value, program: &str, store: &Store) -> Option<String> {
        let script = format!("{LIBEXEC}/{program}");
        let rows = audit::at(doc, "materialize.projectors").ok();
        let mut rows = rows.and_then(Value::as_table).into_iter().flatten();
        let row = rows.find(|row| row.1.get("script").and_then(Value::as_str) == Some(&script));
        let Some((name, row)) = row else {
            return Some(format!(
                "{SSOT}: no [materialize.projectors.*] has script = {script}"
            ));
        };
        let listed: BTreeSet<String> = match audit::strings(row, "db_tables") {
            Ok(listed) => listed.into_iter().collect(),
            Err(error) => return Some(format!("[materialize.projectors.{name}]: {error}")),
        };
        (listed != store.read).then(|| {
            format!(
                "{SSOT}: [materialize.projectors.{name}].db_tables is {listed:?}, but {program} reads {:?}",
                store.read
            )
        })
    }

    /// `mios.toml:LINE` of the first table header for a dotted SSOT path, so a
    /// violation names where to edit. Each segment may be quoted in the header.
    fn locate(text: &str, dotted: &str) -> String {
        let segments: Vec<String> = dotted
            .split('.')
            .map(|s| format!("\"?{}\"?", regex::escape(s)))
            .collect();
        Regex::new(&format!(
            r"^\s*\[\[?\s*{}\s*[\].]",
            segments.join(r"\s*\.\s*")
        ))
        .ok()
        .and_then(|re| text.lines().position(|line| re.is_match(line)))
        .map_or_else(|| SSOT.to_owned(), |index| format!("{SSOT}:{}", index + 1))
    }

    /// (path, kind of `want`, kind of `got`) for every place two documents differ,
    /// type-strictly and with list order; values are never returned.
    fn differences(
        want: &Value,
        got: &Value,
        path: &str,
        out: &mut Vec<(String, &'static str, &'static str)>,
    ) {
        let (Value::Table(w), Value::Table(g)) = (want, got) else {
            if want != got {
                out.push((path.to_owned(), want.type_str(), got.type_str()));
            }
            return;
        };
        for key in w.keys().chain(g.keys()).collect::<BTreeSet<_>>() {
            let at = if path.is_empty() {
                key.clone()
            } else {
                format!("{path}.{key}")
            };
            match (w.get(key), g.get(key)) {
                (Some(w), Some(g)) => differences(w, g, &at, out),
                (w, g) => out.push((
                    at,
                    w.map_or("absent", Value::type_str),
                    g.map_or("absent", Value::type_str),
                )),
            }
        }
    }

    /// A private scratch directory that is removed on drop.
    struct Scratch(PathBuf);
    impl Scratch {
        fn new() -> Result<Self, String> {
            static NEXT: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
            let nanos = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(0, |d| d.as_nanos());
            let next = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            let path = std::env::temp_dir().join(format!(
                "mios-drift-db-{}-{nanos}-{next}",
                std::process::id()
            ));
            std::fs::create_dir(&path).map_err(|e| format!("{}: {e}", path.display()))?;
            Ok(Self(path))
        }
    }
    impl Drop for Scratch {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    /// Every difference as a finding at the closest table header; `into` names the other document.
    fn drift(text: &str, want: &Value, got: &Value, into: &str) -> Vec<String> {
        const SHOWN: usize = 40;
        let mut lost = Vec::new();
        differences(want, got, "", &mut lost);
        let mut errors: Vec<_> = lost
            .iter()
            .take(SHOWN)
            .map(|(path, want, got)| {
                let hint = if path.starts_with("routing.domains.") {
                    " (a domain keeps only the verbs that [verbs] has)"
                } else {
                    ""
                };
                let place =
                    std::iter::successors(Some(path.as_str()), |p| Some(p.rsplit_once('.')?.0))
                        .map(|table| locate(text, table))
                        .find(|at| at != SSOT)
                        .unwrap_or_else(|| SSOT.to_owned());
                format!("{place}: drift in {into} at {path}: SSOT {want} -> {got}{hint}")
            })
            .collect();
        if lost.len() > SHOWN {
            errors.push(format!("{SSOT}: {} path(s) differ in {into}", lost.len()));
        }
        errors
    }

    // ---- check_db_seed_coverage ----

    /// Every section of the SSOT must reach the database, and `listed`, the seeder's own list, is held
    /// to the SSOT the other way too: a name the SSOT no longer has is left over from a dropped table.
    pub(super) fn seed_coverage_of(
        ctx: &DriftCtx,
        programs: Programs,
        listed: &str,
    ) -> audit::Audit {
        let (text, doc) = source(ctx)?;
        let sections = doc.as_table().ok_or("mios.toml is not a table")?;
        let listed: BTreeSet<&str> = listed.split_whitespace().collect();
        if listed.is_empty() {
            return Err(format!(
                "{SEED_SOURCE}: SECTIONS is empty, so it would prove nothing"
            ));
        }
        let (store, _) = seeded(ctx, programs, &[])?;
        let rows = |table: &str| {
            store
                .tables
                .get(table)
                .into_iter()
                .flat_map(BTreeMap::values)
        };
        let scopes: BTreeSet<&str> = rows("config_kv")
            .filter_map(|row| row.get("scope")?.as_str())
            .collect();
        let secret = mios_resolver::names::secret_paths(&doc);
        let mut errors = Vec::new();
        for (name, section) in sections {
            let place = locate(&text, name);
            // [verbs] has a table of its own, and [packages] has one beside its rows in config_kv.
            if name != "verbs" && !listed.contains(name.as_str()) {
                errors.push(format!("{place}: section [{name}] is not handled by {SEED}: add it to SECTIONS in {SEED_SOURCE} or delete the dead section"));
                continue;
            }
            let has = |wanted: &dyn Fn(&str, &Value) -> bool| match section.as_table() {
                Some(table) => table.iter().any(|(key, value)| wanted(key, value)),
                None => true,
            };
            let missing = match name.as_str() {
                "verbs" => {
                    has(&|key, verb| key != "_defaults" && verb.is_table())
                        && rows("verb").next().is_none()
                }
                "packages" if has(&|_, set| set.get("pkgs").is_some()) => {
                    !scopes.contains("packages") || rows("package_set").next().is_none()
                }
                _ => {
                    has(&|key, _| !secret.contains(&format!("{name}.{key}")))
                        && !scopes.contains(name.as_str())
                }
            };
            if missing {
                errors.push(format!("{place}: section [{name}] is one {SEED} knows, but no row of it reaches the database"));
            }
        }
        for name in listed.iter().filter(|name| !sections.contains_key(**name)) {
            errors.push(format!("{SEED_SOURCE}: '{name}' is listed in SECTIONS but {SSOT} no longer has it; drop the rotted entry"));
        }
        let label = format!("SSOT sections stored by {SEED} ({} listed)", listed.len());
        audit::finish(sections.len(), errors, &label)
    }

    // ---- check_drift_projection ----

    /// The database alone must give mios.toml back, whether it is printed or replaces a file, and no
    /// credential may be in it.
    pub(super) fn projection_of(ctx: &DriftCtx, programs: Programs) -> audit::Audit {
        let (text, doc) = source(ctx)?;
        let (mut store, _) = seeded(ctx, programs, &[])?;
        linked(ctx, TO_TOML)?;
        let failed = |what: &str, error: &dyn std::fmt::Display| {
            format!("{TO_TOML}: {what} failed: {error}")
        };
        let secret = mios_resolver::names::secret_paths(&doc);
        let held = from_database(&mut |sql| store.query(sql), None, None)
            .map_err(|e| failed("reading the seeded tables", &e))?;
        let held = Json::Object(held);
        let mut errors: Vec<_> = registered(&doc, TO_TOML, &store).into_iter().collect();
        for path in &secret {
            if holds(&held, &path.split('.').collect::<Vec<_>>()) {
                errors.push(format!(
                    "{SEED}: the credential {path} reaches the database"
                ));
            }
        }

        // Printed, the document may take what the database lacks from the file: a credential, for one.
        let shipped = serde_json::to_value(&doc)
            .and_then(serde_json::from_value)
            .map_err(|e| failed("reading the SSOT", &e))?;
        let printed = (programs.project)(&mut |sql| store.query(sql), None, (Vec::new(), shipped))
            .map_err(|e| failed("printing", &e))?;
        let mut printed = parse(&printed).ok_or_else(|| failed("printing", &"no valid TOML"))?;
        let mut want = doc.clone();
        mios_resolver::names::withhold(&mut want, "", &secret);
        mios_resolver::names::withhold(&mut printed, "", &secret);
        errors.extend(drift(&text, &want, &printed, "the printed document"));

        let scratch = Scratch::new()?;
        let file = scratch.0.join("mios.toml");
        let mut replaced = replaced(programs, &mut store, &text, &doc, &file)
            .map_err(|e| failed("the run on a copy of mios.toml", &e))?;
        errors.append(&mut replaced);
        let count = |table: &str| store.tables.get(table).map_or(0, BTreeMap::len);
        let (settings, verbs) = (count("config_kv"), count("verb"));
        let label =
            format!("mios.toml through the database and back ({settings} settings, {verbs} verbs)");
        audit::finish(settings, errors, &label)
    }

    fn parse(text: &str) -> Option<Value> {
        text.parse().ok()
    }

    /// Whether `value` has something at `keys`, in any table of a list on the way.
    fn holds(value: &Json, keys: &[&str]) -> bool {
        match (value, keys) {
            (_, []) => true,
            (Json::Array(rows), _) => rows.iter().any(|row| holds(row, keys)),
            (_, [key, rest @ ..]) => value.get(key).is_some_and(|value| holds(value, rest)),
        }
    }

    /// --output must replace a copy of the SSOT by the same document, in one step and only when something
    /// changed; a database that cannot be read must never touch it; and --check must be red for exactly
    /// the setting that was changed.
    fn replaced(
        programs: Programs,
        store: &mut Store,
        text: &str,
        doc: &Value,
        file: &Path,
    ) -> Outcome<Vec<String>> {
        const MODE: u32 = 0o640;
        fs::write(file, text)?;
        fs::set_permissions(file, fs::Permissions::from_mode(MODE))?;
        let folder = file.parent().ok_or("the copy has no folder")?;
        let left = || -> Outcome<Vec<String>> {
            let mut names = Vec::new();
            for entry in fs::read_dir(folder)? {
                names.push(entry?.file_name().to_string_lossy().into_owned());
            }
            names.sort();
            Ok(names)
        };
        // The exit status, an error counting as the program's status for it, and what the program said.
        let run = |store: &mut Store, replace: bool| {
            let mut said = Vec::new();
            let mut query = |sql: &str| store.query(sql);
            let status = (programs.apply)(&mut query, None, file, replace, &mut |_, text| {
                said.push(text.to_owned());
            });
            let status = status.unwrap_or_else(|error| {
                said.push(error.to_string());
                1
            });
            (status, said)
        };
        let mut errors = Vec::new();
        let mut say = |bad: bool, what: String| {
            if bad {
                errors.push(format!("{TO_TOML}: {what}"));
            }
        };

        let (status, said) = run(store, true);
        if status != 0 {
            let said = said.join("; ");
            say(
                true,
                format!("--output ended with {status} against a seeded database: {said}"),
            );
            return Ok(errors);
        }
        let pristine = fs::read(file)?;
        let Some(first) = parse(&String::from_utf8_lossy(&pristine)) else {
            say(
                true,
                "the materialized artifact is not valid TOML (values withheld)".into(),
            );
            return Ok(errors);
        };
        let now = fs::metadata(file)?;
        say(
            now.mode() & 0o7777 != MODE,
            "atomic replace changed the artifact's mode".into(),
        );
        let names = left()?;
        say(
            names != ["mios.toml"],
            format!("atomic replace left a temporary file beside the artifact: {names:?}"),
        );
        let (again, _) = run(store, true);
        say(
            again != 0 || fs::metadata(file)?.ino() != now.ino(),
            "--output rewrote an artifact that already matched the database".into(),
        );
        say(
            run(store, false).0 != 0,
            "--check is red on an artifact just materialized from the same database".into(),
        );

        for (table, what) in [
            ("config_kv", "with config_kv unreadable"),
            ("package_set", "with package_set unreadable"),
            ("domain_verb", "with domain_verb unreadable"),
            ("verb", "with verb unreadable"),
            ("", "with no reachable database"),
        ] {
            store.refused = Some(table);
            let (output, check) = (run(store, true).0, run(store, false).0);
            store.refused = None;
            say(output == 0, format!("--output reports success {what}"));
            say(check == 0, format!("--check passes {what}"));
            say(
                fs::read(file)? != pristine || left()? != names,
                format!("a materialization {what} modified the artifact or left a temporary file"),
            );
        }

        let settings = store.tables.get_mut("config_kv").into_iter().flatten();
        let mut settings = settings.filter_map(|(_, row)| {
            let name = |column: &str| row.get(column)?.as_str().map(str::to_owned);
            let (scope, key) = (name("scope")?, name("key")?);
            let value = row.get_mut("value").filter(|value| value.is_i64())?;
            (scope != "verbs").then_some((scope, key, value))
        });
        let Some((scope, key, value)) = settings.next() else {
            say(
                true,
                "no whole number in config_kv to change, so drift detection could not be tried"
                    .into(),
            );
            return Ok(errors);
        };
        let changed = value.as_i64().unwrap_or_default().saturating_add(1);
        *value = changed.into();
        let row = format!("{scope}.{key}");
        let (status, said) = run(store, false);
        let named: Vec<_> = said
            .iter()
            .filter_map(|line| line.strip_prefix("drift: ")?.split(" (").next())
            .collect();
        say(
            status == 0 || named != [row.as_str()],
            format!("--check must be red for {row} alone after that row is changed; it ended with {status} and named {named:?}"),
        );
        say(
            fs::read(file)? != pristine,
            "--check modified the artifact".into(),
        );
        let (status, _) = run(store, true);
        let after = parse(&fs::read_to_string(file)?);
        let mut paths = Vec::new();
        if let Some(after) = &after {
            differences(&first, after, "", &mut paths);
        }
        let paths: Vec<_> = paths.into_iter().map(|(path, ..)| path).collect();
        let value = after
            .as_ref()
            .and_then(|doc| doc.get(&scope)?.get(&key)?.as_integer());
        say(
            status != 0 || paths != [row.as_str()] || value != Some(changed),
            format!("a database edit of {row} materialized as a change at {paths:?}, --output ending with {status}"),
        );
        say(
            run(store, false).0 != 0,
            "--check is red after re-materializing the edited database".into(),
        );
        // Last, because a document that is wrong here can be the reason for much of the above.
        let mut found = drift(text, doc, &first, "the materialized artifact");
        found.append(&mut errors);
        Ok(found)
    }

    // ---- check_drift_build_catalog ----

    /// Package sets, build phases and the installer's lists must come out of the database as they are in
    /// their sources.
    pub(super) fn build_catalog_of(ctx: &DriftCtx, programs: Programs) -> audit::Audit {
        let (_, doc) = source(ctx)?;
        let phases = mios_build::PhaseRegistry::load_from_toml(&ctx.root.join(SSOT))
            .map_err(|e| e.to_string())
            .and_then(|registry| registry.catalog())
            .and_then(|rows| serde_json::to_value(rows).map_err(|e| e.to_string()))
            .and_then(|rows| serde_json::from_value::<Vec<Phase>>(rows).map_err(|e| e.to_string()))
            .map_err(|e| format!("build phase catalog: {e}"))?;
        // Without this folder the seeder takes the scripts of the machine it runs on.
        let first_boot = scripts(&ctx.root)?;
        let (mut store, mut errors) = seeded(ctx, programs, &phases)?;
        linked(ctx, TO_BUILD)?;

        let scratch = Scratch::new()?;
        let out = scratch.0.join("ctx");
        let beside = scratch.0.join("share/mios.toml");
        fs::create_dir(&out).map_err(|e| format!("{}: {e}", out.display()))?;
        let mut query = |sql: &str| store.query(sql);
        (programs.materialize)(&mut query, &out, Some(&beside), &mut |level, text| {
            if level != "INFO" {
                errors.push(format!("{TO_BUILD}: {text}"));
            }
        })
        .map_err(|e| format!("{TO_BUILD}: writing the build context failed: {e}"))?;
        errors.extend(registered(&doc, TO_BUILD, &store));

        let sets = package_sets(&doc, &json_file(&out, "package_sets.json")?, &mut errors)?;
        let stored = json_file(&out, "build_phases.json")?;
        let phases = build_phases(&doc, &stored, &first_boot, &mut errors)?;
        if json_file(&scratch.0.join("share"), "build_phases.json")? != stored {
            errors.push(
                "Drift: the build phases beside mios.toml differ from the build context's".into(),
            );
        }
        let lists = debloat(
            &ctx.root,
            &json_file(&out, "debloat_profiles.json")?,
            &mut errors,
        )?;
        let label = format!("build catalog through the database and back ({sets} package sets, {phases} build phases, {} first-boot scripts, {lists})", first_boot.len());
        if sets == 0 {
            errors.push(format!(
                "{SSOT}: no [packages.*] has pkgs, so no package set was compared"
            ));
        }
        audit::finish(sets + phases, errors, &label)
    }

    fn scripts(root: &Path) -> Result<BTreeSet<String>, String> {
        let folder = root.join("automation");
        if !folder.is_dir() {
            return Err("automation: missing, so the first-boot scripts are unknown".into());
        }
        let folder = folder.join("firstboot");
        if !folder.is_dir() {
            return Ok(BTreeSet::new());
        }
        let mut names = BTreeSet::new();
        for entry in fs::read_dir(&folder).map_err(|e| format!("automation/firstboot: {e}"))? {
            let entry = entry.map_err(|e| format!("automation/firstboot: {e}"))?;
            let name = entry.file_name().to_string_lossy().into_owned();
            if name.ends_with(".sh") {
                names.insert(format!("firstboot/{name}"));
            }
        }
        Ok(names)
    }

    fn json_file(folder: &Path, name: &str) -> Result<Json, String> {
        let text = fs::read_to_string(folder.join(name));
        let text = text.map_err(|e| format!("{TO_BUILD}: {name}: {e}"))?;
        serde_json::from_str(&text).map_err(|e| format!("{TO_BUILD}: {name}: {e}"))
    }

    fn find<'a>(rows: &'a Json, key: &str, value: &str) -> Option<&'a Json> {
        rows.as_array()?.iter().find(|row| row[key] == value)
    }

    fn package_sets(doc: &Value, stored: &Json, errors: &mut Vec<String>) -> Result<usize, String> {
        let packages = audit::at(doc, "packages")?
            .as_table()
            .ok_or("[packages] is not a table")?;
        // A flag may be written as a number, and a whole number as a float.
        let same = |a: &Json, b: &Json| {
            let number = |v: &Json| v.as_bool().map(f64::from).or_else(|| v.as_f64());
            a == b || number(a).is_some_and(|a| Some(a) == number(b))
        };
        let mut compared = 0;
        for (name, set) in packages {
            if name == "sections" || set.get("pkgs").is_none() {
                continue;
            }
            compared += 1;
            let want = serde_json::to_value(set).map_err(|e| format!("[packages.{name}]: {e}"))?;
            let Some(got) = find(stored, "name", name) else {
                errors.push(format!(
                    "Drift: Package set '{name}' missing in materialized output"
                ));
                continue;
            };
            for (key, usual) in [
                ("pkgs", Json::Null),
                ("enable", true.into()),
                ("layer", 0.into()),
                ("base_image_ref", "".into()),
                ("section", "Misc".into()),
            ] {
                let (want, got) = (want.get(key).unwrap_or(&usual), &got[key]);
                if !same(want, got) {
                    errors.push(format!(
                        "Drift in package set '{name}': {key} is {want}, got {got}"
                    ));
                }
            }
        }
        Ok(compared)
    }

    fn build_phases(
        doc: &Value,
        stored: &Json,
        first_boot: &BTreeSet<String>,
        errors: &mut Vec<String>,
    ) -> Result<usize, String> {
        let scripts: Vec<&str> = audit::at(doc, "build.phases.list")?
            .as_array()
            .and_then(|list| list.iter().map(|p| p.get("script")?.as_str()).collect())
            .ok_or("[build.phases].list does not name a script for every phase")?;
        let of_stage = |stage: &str| -> Vec<&str> {
            let rows = stored.as_array().into_iter().flatten();
            rows.filter(|row| row["stage"] == stage)
                .map(|row| row["script"].as_str().unwrap_or_default())
                .collect()
        };
        let sorted = |mut names: Vec<&str>| {
            names.sort_unstable();
            names.join(" ")
        };
        if sorted(of_stage("container")) != sorted(scripts.clone()) {
            errors.push(
                "Drift: materialized logical phase membership differs from the SSOT registry"
                    .into(),
            );
        }
        if of_stage("firstboot") != first_boot.iter().collect::<Vec<_>>() {
            errors.push(
                "Drift: materialized first-boot scripts differ from automation/firstboot".into(),
            );
        }
        let mut before = None;
        for script in &scripts {
            let ordinal: i64 = script
                .split('-')
                .next()
                .and_then(|number| number.parse().ok())
                .ok_or_else(|| format!("build phase '{script}' does not start with a number"))?;
            let want = json!({"ordinal": ordinal, "script": script, "stage": "container",
                "deps": before.into_iter().collect::<Vec<_>>()});
            match find(stored, "script", script) {
                None => errors.push(format!("Drift: Build phase script '{script}' missing in materialized output")),
                Some(got) if *got != want => errors.push(format!("Drift in build phase script '{script}':\n  Expected: {want}\n  Got:      {got}")),
                Some(_) => {}
            }
            before = Some(script);
        }
        Ok(scripts.len())
    }

    /// The installer's lists come from its own repository. One that is there must hold both of them.
    fn debloat(
        root: &Path,
        stored: &Json,
        errors: &mut Vec<String>,
    ) -> Result<&'static str, String> {
        let mut say = |bad: bool, what: String| {
            if bad {
                errors.push(what);
            }
        };
        let profile = find(&stored["profiles"], "name", "default");
        say(
            profile.is_none_or(|row| row["description"] != "Default debloat profile"),
            "Drift: Default debloat profile missing in materialized output or its description does not match".into(),
        );
        let preset = find(&stored["presets"], "name", "default").unwrap_or(&Json::Null);
        say(
            preset["debloat_profile_name"] != "default",
            "Drift: Default preset missing in materialized output or its debloat_profile_name is not 'default'".into(),
        );
        let installer = Path::new(WINDOWS_LISTS).ancestors().nth(2);
        if !installer.is_some_and(|folder| root.join(folder).is_dir()) {
            return Ok("no installer checkout beside this one, so its lists were not compared");
        }
        let read = |name: &str| {
            let text = fs::read_to_string(root.join(WINDOWS_LISTS).join(name));
            text.map_err(|e| format!("{WINDOWS_LISTS}/{name}: {e}"))
        };
        let policies: Table = serde_json::from_str(&read("mios-debloat.json")?)
            .map_err(|e| format!("{WINDOWS_LISTS}/mios-debloat.json: {e}"))?;
        for (name, rules) in &policies {
            if name == "_comment" || !rules.is_array() {
                continue;
            }
            match find(&stored["policies"], "name", name) {
                None => say(
                    true,
                    format!("Drift: Debloat policy '{name}' missing in materialized output"),
                ),
                Some(got) => say(
                    got["rules"] != *rules,
                    format!("Drift in debloat policy '{name}'"),
                ),
            }
        }
        let features = read("mios-xbox-features.txt")?;
        let features: Vec<_> = features
            .lines()
            .map(str::trim)
            .filter(|line| !line.is_empty() && !line.starts_with('#'))
            .collect();
        say(
            preset["features"] != json!(features),
            "Drift in preset features".into(),
        );
        Ok("the installer's lists")
    }
}

pub struct RBACTiersCheck;
impl Check for RBACTiersCheck {
    fn id(&self) -> &'static str {
        "check_rbac_tiers"
    }
    fn describe(&self) -> &'static str {
        "Assert RBAC permission tiers are valid and PDP fails closed"
    }
    fn run(&self, ctx: &DriftCtx) -> Verdict {
        audit::verdict(rbac(ctx))
    }
}

/// Every [agents.*]/[users.*] principal's max_permission ceiling must name a
/// tier from the SSOT catalog [ai].permission_tiers. An absent [agents] or [users]
/// table means no such principals, and an absent or empty max_permission is the
/// documented "no ceiling" ([agents._defaults]); each principal table is examined
/// either way. A present section that is not a table fails, and so does a missing
/// or empty catalog.
fn rbac(ctx: &DriftCtx) -> audit::Audit {
    let (_, doc) = source(ctx)?;
    let tiers: BTreeSet<_> = audit::strings(&doc, "ai.permission_tiers")?
        .into_iter()
        .map(|v| v.trim().to_lowercase())
        .collect();
    if tiers.is_empty() || tiers.contains("") {
        return Err("Permission tier catalog is empty or contains an empty identity".into());
    }
    let mut count = 0;
    let mut errors = Vec::new();
    for section in ["agents", "users"] {
        let Some(members) = doc.get(section) else {
            continue;
        };
        let members = members
            .as_table()
            .ok_or_else(|| format!("Invalid SSOT {section}: must be a table of principals"))?;
        for (name, value) in members.iter().filter(|(_, value)| value.is_table()) {
            count += 1;
            if let Some(tier) = value.get("max_permission") {
                match tier.as_str().map(|t| t.trim().to_lowercase()) {
                    Some(t) if t.is_empty() || tiers.contains(&t) => {}
                    _ => errors.push(format!(
                        "{SSOT}: {section}.{name}.max_permission {tier} not in SSOT permission tiers {tiers:?} -- name a catalog tier, or \"\" for no ceiling"
                    )),
                }
            }
        }
    }
    audit::finish(count, errors, "RBAC tier identities")
}

pub struct CLISQLSafetyCheck;
impl Check for CLISQLSafetyCheck {
    fn id(&self) -> &'static str {
        "check_cli_sql_safety"
    }
    fn describe(&self) -> &'static str {
        "Assert no dynamic SQL query string concatenation exists in CLI verbs"
    }
    fn run(&self, ctx: &DriftCtx) -> Verdict {
        audit::verdict(sql_safety(ctx))
    }
}

/// The retired legacy DB transport (post_sql/_sql/:8000/sql, surreal-ns) and
/// hand-rolled SQL escaping (_pgesc/_pgq) must not reappear in a libexec CLI.
/// The corpus is the regular files directly in the directory (a symlink is not
/// followed), minus test_* and *.pyc, with comment-only lines dropped before matching.
fn sql_safety(ctx: &DriftCtx) -> audit::Audit {
    let dir = ctx.root.join(LIBEXEC);
    if !dir.is_dir() {
        return Err(format!("{LIBEXEC}: libexec dir absent -- a tracked deliverable is missing, so this check cannot run"));
    }
    let pattern = Regex::new(r#"(_pgesc\(|_pgq\(|post_sql\(|def _sql\(|/sql"|surreal-ns)"#)
        .map_err(|e| e.to_string())?;
    let mut entries = std::fs::read_dir(&dir)
        .and_then(|entries| entries.collect::<Result<Vec<_>, _>>())
        .map_err(|e| format!("{LIBEXEC}: {e}"))?;
    entries.sort_by_key(|entry| entry.file_name());
    let (mut subjects, mut errors) = (0, Vec::new());
    for entry in entries {
        if !entry
            .file_type()
            .map_err(|e| format!("{LIBEXEC}: {e}"))?
            .is_file()
        {
            continue;
        }
        let name = entry.file_name().to_string_lossy().into_owned();
        if name.starts_with("test_") || name.ends_with(".pyc") {
            continue;
        }
        let bytes = std::fs::read(entry.path()).map_err(|e| format!("{LIBEXEC}/{name}: {e}"))?;
        // A zero-byte CLI holds nothing to scan: not a subject.
        if bytes.is_empty() {
            continue;
        }
        subjects += 1;
        for (index, line) in String::from_utf8_lossy(&bytes).lines().enumerate() {
            // is_ascii_whitespace leaves out the vertical tab.
            if line
                .trim_start_matches(|c: char| c.is_ascii_whitespace() || c == '\x0b')
                .starts_with('#')
            {
                continue;
            }
            if let Some(hit) = pattern.find(line) {
                errors.push(format!("{LIBEXEC}/{name}:{}: `{}` is the retired legacy DB transport or hand-rolled SQL escaping -- use parameterized pg via mios-pg-query --exec-json / mios-db --pg-json", index + 1, hit.as_str()));
            }
        }
    }
    audit::finish(
        subjects,
        errors,
        "libexec CLIs free of legacy DB transport and hand-rolled SQL escaping",
    )
}

#[cfg(all(test, unix))]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::{round_trip::*, *};
    use mios_runtime::port::{
        check_template_registry::materialize,
        materialize_config_toml::{apply, from_database, project},
        seed_db_config::fill,
    };
    use serde_json::{json, Value as Json};
    use std::{
        fs,
        path::{Path, PathBuf},
    };

    const CATALOG: &str = "[ai]\npermission_tiers = ['observe', 'operator']\n";
    /// What a value can hold that a trip through SQL, JSON and TOML can change, in small.
    const SOURCE: &str = r#"
[ai]
permission_tiers = ["observe", "operator"]
[agents.example]
max_permission = "observe"
[a2a]
web = 8080
ratio = 0.5
one = 1.0
tiny = 1e-7
huge = 1e20
exact = 0.9145319892667425
minus = -42
on = true
words = ["1.0", "42", "true", "null", '{"nested":true}', "[1,2]", "", 'quoted "text"']
control = "tab\t bell\u0007 del\u007f line\r\n caf\u00e9 \\ \\u0000 it's 1.5e7 \U0001f680 \u65e5\u2764"
rows = [{ a = 1, b = [true, 2.5, "x"] }, {}, [3, ["four", [5]]]]
nothing = []
"dotted.key" = 1
"we \"ird\" \\ key/:" = { deep = 1, "" = 2, 123 = 3, a-b_C = 4, "a b" = 5 }
[a2a.empty]
[portal]
password = "hunter2"
title = "Portal"
[routing]
mode = "council"
[routing.domains.web]
desc = "Web"
verbs = ["fetch", "echo"]
[verbs._defaults]
tier = "common"
parallel_limit = 2
[verbs.echo]
sig = "echo(text)"
aliases = ["say"]
hidden = true
[verbs.fetch]
sig = "fetch(url)"
desc = "Fetch a page"
cmd = "run it"
hidden_aliases = ["get"]
hint = "no column"
params = { url = { type = "string" } }
examples = ["fetch x"]
token = "hunter2"
[packages]
sections = ["base"]
[packages.dev_overlay]
sections = ["base"]
[packages.base]
pkgs = ["a", "b"]
requires_sections = ["x"]
[packages.off]
pkgs = []
enable = false
layer = 1
base_image_ref = "ref"
section = "Extra"
[build.phases]
list = [
    { ordinal = "01", name = "x", script = "01-x.sh", fatal = true, apply_class = "containerfile" },
    { ordinal = "02", name = "y", script = "02-y.sh", fatal = true, apply_class = "containerfile", native = "chrony" },
]
[security.secret_keys]
keys = ["MIOS_PORTAL_PASSWORD", "MIOS_VERBS_FETCH_TOKEN"]
[materialize.projectors.config-toml]
script = "usr/libexec/mios/materialize-config-toml.py"
db_tables = ["config_kv", "package_set", "verb", "domain_verb"]
[materialize.projectors.build-ctx]
script = "usr/libexec/mios/materialize-build-ctx.py"
db_tables = ["package_set", "build_phase", "debloat_policy", "debloat_profile", "preset"]
"#;
    const LISTED: &str = "a2a agents ai build materialize packages portal routing security";
    const LISTS: &str = "../mios-bootstrap/field/autounattend";

    fn put(root: &Path, rel: &str, body: &str) {
        let path = root.join(rel);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, body).unwrap();
    }

    fn drop_file(root: &Path, rel: &str) {
        fs::remove_file(root.join(rel)).unwrap();
    }

    /// The fixture with `from` replaced in its mios.toml.
    fn swap(root: &Path, from: &str, to: &str) {
        assert!(SOURCE.contains(from), "{from}");
        put(root, SSOT, &SOURCE.replace(from, to));
    }

    /// The fixture with two people, each with a password.
    fn people() -> String {
        let rows = "title = \"Portal\"\npeople = [{ name = \"a\", password = \"hunter2\" }, { name = \"b\", password = \"x\" }]\n";
        let text = SOURCE.replace("title = \"Portal\"\n", rows);
        text.replace(
            "[security.secret_keys]\n",
            "[security.secret_keys]\npaths = [\"portal.people.password\"]\n",
        )
    }

    fn add(root: &Path, more: &str) {
        put(root, SSOT, &format!("{SOURCE}{more}"));
    }

    /// A checkout with the installer's beside it.
    fn tree() -> (tempfile::TempDir, PathBuf) {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("MiOS");
        put(&root, SSOT, SOURCE);
        put(&root, "automation/firstboot/10-a.sh", "");
        put(&root, "automation/firstboot/README.md", "");
        put(
            &root,
            &format!("{LIBEXEC}/mios-db"),
            "#!/bin/sh\n  # post_sql( in a comment is history\nmios-pg-query --exec-json \"$1\"\n",
        );
        for name in [
            "seed-db-config.py",
            "materialize-config-toml.py",
            "materialize-build-ctx.py",
        ] {
            std::os::unix::fs::symlink("../../bin/miosd", root.join(LIBEXEC).join(name)).unwrap();
        }
        put(
            temp.path(),
            "mios-bootstrap/field/autounattend/mios-debloat.json",
            r#"{"_comment": ["-"], "text": "-", "apps": ["x"], "system_services": ["y"]}"#,
        );
        put(
            temp.path(),
            "mios-bootstrap/field/autounattend/mios-xbox-features.txt",
            "# c\r\n\n f \ng",
        );
        (temp, root)
    }

    /// `apply`, then the file it wrote with `edit` made to it in place.
    fn applied(query: Q, path: &Path, replace: bool, log: L, edit: fn(String) -> String) -> O<i32> {
        let status = apply(query, None, path, replace, log)?;
        if replace {
            fs::write(path, edit(fs::read_to_string(path)?))?;
        }
        Ok(status)
    }
    type Q<'a> = mios_runtime::port::check_template_registry::Query<'a>;
    type L<'a> = mios_runtime::port::seed_db_config::Log<'a>;
    type O<T> = mios_runtime::support::Outcome<T>;

    /// The seeder with `edit` made to the parameters of every statement that starts with `sql`.
    macro_rules! seeder {
        ($start:expr, $edit:expr) => {
            |db, data, phases, root, log| {
                let mut broken =
                    |sql: &str, values: &[mios_runtime::port::seed_db_config::Param]| {
                        if sql.starts_with($start) && $edit(values) {
                            return Ok(());
                        }
                        db(sql, values)
                    };
                fill(&mut broken, data, phases, root, log)
            }
        };
    }

    /// A materializer that finishes, then changes one of its files.
    macro_rules! builder {
        ($file:expr, $edit:expr) => {
            |query, out, beside, log| {
                materialize(query, out, beside, log)?;
                let path = match $file {
                    "beside" => beside.ok_or("no path")?.with_file_name("build_phases.json"),
                    name => out.join(name),
                };
                let mut value: Json = serde_json::from_str(&fs::read_to_string(&path)?)?;
                let edit: fn(&mut Json) = $edit;
                edit(&mut value);
                Ok(fs::write(path, value.to_string())?)
            }
        };
    }

    fn is_text(value: &mios_runtime::port::seed_db_config::Param, want: &str) -> bool {
        matches!(value, mios_runtime::port::seed_db_config::Param::Text(Some(text)) if text == want)
    }

    fn rows(value: &mut Json) -> &mut Vec<Json> {
        value.as_array_mut().unwrap()
    }

    type Plant = fn(&Path, &mut Programs);
    type Run = fn(&DriftCtx, Programs) -> audit::Audit;

    fn row<'a>(
        name: &'a str,
        run: Run,
        plant: Plant,
        want: Result<&'a str, &'a str>,
    ) -> (&'a str, Run, Plant, Result<&'a str, &'a str>) {
        (name, run, plant, want)
    }

    /// One case each: its name, the check, what is planted, and the outcome.
    macro_rules! rows {
        ($($name:literal, $run:expr, $plant:expr, $want:expr;)*) => {
            [$(row($name, $run, $plant, $want)),*]
        };
    }

    /// A list of tuples, one to a line.
    macro_rules! cases {
        ($($case:expr,)*) => { vec![$($case),*] };
    }

    /// Fails with every row that failed.
    fn report(failed: Vec<String>) {
        assert!(
            failed.is_empty(),
            "{} row(s) failed:\n{}",
            failed.len(),
            failed.join("\n")
        );
    }

    /// The same root as seen from the working directory, as `--root .` gives it.
    fn relative(ctx: &DriftCtx) -> DriftCtx {
        let here = std::env::current_dir().unwrap();
        let up: PathBuf = here.components().skip(1).map(|_| "..").collect();
        DriftCtx::new(up.join(ctx.root.strip_prefix("/").unwrap()), false)
    }

    const TIERS: Run = |ctx, _| rbac(ctx);
    const SQL: Run = |ctx, _| sql_safety(ctx);
    const COVERAGE: Run = |ctx, programs| seed_coverage_of(ctx, programs, LISTED);
    const TOML: Run = projection_of;
    const BUILD: Run = build_catalog_of;

    #[test]
    fn each_planted_fault_is_named_and_nothing_else() {
        let table = rows! {
            // RBAC tiers
            "a ceiling in any case, a blank one, none, no users", TIERS, |r, _| put(r, SSOT, &format!("{CATALOG}[agents._defaults]\nmax_permission=''\n[agents.edge]\nmax_permission=' '\n[agents.example]\nmax_permission='OPERATOR'\n[agents.inherits]\nlane='gpu'\n")), Ok("RBAC tier identities: 4 subject(s) examined");
            "users count as principals, and may be none", TIERS, |r, _| put(r, SSOT, &format!("{CATALOG}[agents.a]\nmax_permission='observe'\n[users.op]\nmax_permission=''\n")), Ok("RBAC tier identities: 2 subject(s) examined");
            "an unknown tier", TIERS, |r, _| put(r, SSOT, &format!("{CATALOG}[agents.a]\nmax_permission='root'\n[users]\n")), Err("usr/share/mios/mios.toml: agents.a.max_permission \"root\" not in SSOT permission tiers {\"observe\", \"operator\"} -- name a catalog tier, or \"\" for no ceiling");
            "a tier that is no text", TIERS, |r, _| put(r, SSOT, &format!("{CATALOG}[users.a]\nmax_permission=1\n")), Err("usr/share/mios/mios.toml: users.a.max_permission 1 not in SSOT permission tiers {\"observe\", \"operator\"} -- name a catalog tier, or \"\" for no ceiling");
            "users that are no table", TIERS, |r, _| put(r, SSOT, &format!("users='alice'\n{CATALOG}[agents.a]\nmax_permission='observe'\n")), Err("Invalid SSOT users: must be a table of principals");
            "no principal at all", TIERS, |r, _| put(r, SSOT, &format!("{CATALOG}[agents]\nnot_a_principal='x'\n")), Err("RBAC tier identities: no subjects examined");
            "an empty catalog", TIERS, |r, _| put(r, SSOT, "[ai]\npermission_tiers=[]\n[agents]\n[users]\n"), Err("Permission tier catalog is empty or contains an empty identity");
            "a blank tier", TIERS, |r, _| put(r, SSOT, "[ai]\npermission_tiers=['a', ' ']\n[agents.a]\n"), Err("Permission tier catalog is empty or contains an empty identity");
            "no catalog", TIERS, |r, _| put(r, SSOT, "[agents]\n[users]\n"), Err("SSOT ai.permission_tiers is missing");
            "a byte-order mark", TIERS, |r, _| put(r, SSOT, &format!("\u{feff}{SOURCE}")), Err("usr/share/mios/mios.toml:1: starts with a byte-order mark, which other TOML readers refuse");
            // SQL safety of the CLIs
            "comments, tests, byte code, folders, links and empty files", SQL, |r, _| {
                put(r, &format!("{LIBEXEC}/test_x.py"), "post_sql(\"x\")\n");
                put(r, &format!("{LIBEXEC}/stale.pyc"), "_pgesc(\n");
                put(r, &format!("{LIBEXEC}/nested/legacy"), "post_sql(\"x\")\n");
                put(r, &format!("{LIBEXEC}/empty"), "");
            }, Ok("libexec CLIs free of legacy DB transport and hand-rolled SQL escaping: 1 subject(s) examined");
            "hand-rolled escaping", SQL, |r, _| put(r, &format!("{LIBEXEC}/mios-kv"), "#!/bin/sh\nimport json\nq = _pgq(name)  # hand-rolled\n"), Err("usr/libexec/mios/mios-kv:3: `_pgq(` is the retired legacy DB transport or hand-rolled SQL escaping -- use parameterized pg via mios-pg-query --exec-json / mios-db --pg-json");
            "the old address", SQL, |r, _| put(r, &format!("{LIBEXEC}/mios-kv"), "curl -s http://127.0.0.1:8000/sql\" -H surreal-ns: mios\n"), Err("usr/libexec/mios/mios-kv:1: `/sql\"` is the retired legacy DB transport or hand-rolled SQL escaping -- use parameterized pg via mios-pg-query --exec-json / mios-db --pg-json");
            "the old call", SQL, |r, _| put(r, &format!("{LIBEXEC}/mios-kv"), "import x\nx.post_sql(\"SELECT 1\")\n"), Err("usr/libexec/mios/mios-kv:2: `post_sql(` is the retired legacy DB transport or hand-rolled SQL escaping -- use parameterized pg via mios-pg-query --exec-json / mios-db --pg-json");
            "an empty file is no subject", SQL, |r, _| put(r, &format!("{LIBEXEC}/mios-db"), ""), Err("libexec CLIs free of legacy DB transport and hand-rolled SQL escaping: no subjects examined");
            "no file", SQL, |r, _| drop_file(r, &format!("{LIBEXEC}/mios-db")), Err("libexec CLIs free of legacy DB transport and hand-rolled SQL escaping: no subjects examined");
            "no folder", SQL, |r, _| fs::remove_dir_all(r.join(LIBEXEC)).unwrap(), Err("usr/libexec/mios: libexec dir absent -- a tracked deliverable is missing, so this check cannot run");
            // Coverage by the seeder, both ways
            "every section", COVERAGE, |_, _| {}, Ok("SSOT sections stored by seed-db-config.py (9 listed): 10 subject(s) examined");
            "every section, from a relative root", |ctx, programs| seed_coverage_of(&relative(ctx), programs, LISTED), |_, _| {}, Ok("SSOT sections stored by seed-db-config.py (9 listed): 10 subject(s) examined");
            "a section with nothing but a credential, and one without a key", COVERAGE, |r, _| swap(r, "title = \"Portal\"\n", ""), Ok("SSOT sections stored by seed-db-config.py (9 listed): 10 subject(s) examined");
            "a section the seeder does not list", COVERAGE, |r, _| add(r, "[orphan]\nx = 1\n"), Err("usr/share/mios/mios.toml:72: section [orphan] is not handled by seed-db-config.py: add it to SECTIONS in src/mios-rs/mios-runtime/src/port/seed_db_config.rs or delete the dead section");
            "a value outside every section", COVERAGE, |r, _| put(r, SSOT, &format!("stray = 1\n{SOURCE}")), Err("usr/share/mios/mios.toml: section [stray] is not handled by seed-db-config.py: add it to SECTIONS in src/mios-rs/mios-runtime/src/port/seed_db_config.rs or delete the dead section");
            "a listed name that is no section", COVERAGE, |r, _| put(r, SSOT, &SOURCE.replace("[portal]", "[verbs.x]")), Err("src/mios-rs/mios-runtime/src/port/seed_db_config.rs: 'portal' is listed in SECTIONS but usr/share/mios/mios.toml no longer has it; drop the rotted entry");
            "a listed section that is a plain value", COVERAGE, |r, _| put(r, SSOT, &format!("portal = 1\n{}", SOURCE.replace("[portal]", "[verbs.x]"))), Err("usr/share/mios/mios.toml: section [portal] is one seed-db-config.py knows, but no row of it reaches the database");
            "a seeder that skips a listed section", COVERAGE, |_, p| p.seed = seeder!("INSERT INTO config_kv", |v: &[_]| is_text(&v[0], "a2a")), Err("usr/share/mios/mios.toml:6: section [a2a] is one seed-db-config.py knows, but no row of it reaches the database");
            "a seeder without verbs", COVERAGE, |_, p| p.seed = seeder!("INSERT INTO verb ", |_: &[_]| true), Err("usr/share/mios/mios.toml:30: section [verbs] is one seed-db-config.py knows, but no row of it reaches the database");
            "a seeder without package sets", COVERAGE, |_, p| p.seed = seeder!("INSERT INTO package_set", |_: &[_]| true), Err("usr/share/mios/mios.toml:46: section [packages] is one seed-db-config.py knows, but no row of it reaches the database");
            "an empty list", |ctx, programs| seed_coverage_of(ctx, programs, " "), |_, _| {}, Err("src/mios-rs/mios-runtime/src/port/seed_db_config.rs: SECTIONS is empty, so it would prove nothing");
            "a seeder that fails", COVERAGE, |_, p| p.seed = |_, _, _, _, _| Err("no".into()), Err("seed-db-config.py: seeding the tables failed: no");
            "a statement of an unknown form", COVERAGE, |_, p| p.seed = |db, _, _, _, _| db("DELETE FROM verb", &[]), Err("seed-db-config.py: seeding the tables failed: a statement this check cannot run: DELETE FROM verb");
            "a program in the seeder's place", COVERAGE, |r, _| {
                drop_file(r, "usr/libexec/mios/seed-db-config.py");
                put(r, "usr/libexec/mios/seed-db-config.py", "print()");
            }, Err("usr/libexec/mios/seed-db-config.py: no link to miosd, so what runs there is not what this check runs: Invalid argument (os error 22)");
            "no seeder", COVERAGE, |r, _| drop_file(r, "usr/libexec/mios/seed-db-config.py"), Err("usr/libexec/mios/seed-db-config.py: no link to miosd, so what runs there is not what this check runs: No such file or directory (os error 2)");
            "a link to something else", COVERAGE, |r, _| {
                drop_file(r, "usr/libexec/mios/seed-db-config.py");
                std::os::unix::fs::symlink("/bin/true", r.join("usr/libexec/mios/seed-db-config.py")).unwrap();
            }, Err("usr/libexec/mios/seed-db-config.py: links to /bin/true, not to miosd");
            "no mios.toml", COVERAGE, |r, _| drop_file(r, SSOT), Err("usr/share/mios/mios.toml: No such file or directory (os error 2)");
            "a mios.toml that does not parse is not quoted", COVERAGE, |r, _| put(r, SSOT, "[portal]\npassword = hunter2\n"), Err("usr/share/mios/mios.toml: invalid TOML at byte range 20..21 (values withheld)");
            "a mios.toml without a section", COVERAGE, |r, _| put(r, SSOT, ""), Err("SSOT sections stored by seed-db-config.py (9 listed): no subjects examined");
            // mios.toml through the database and back
            "nothing is lost", TOML, |_, _| {}, Ok("mios.toml through the database and back (30 settings, 2 verbs): 30 subject(s) examined");
            "nothing is lost from a relative root", |ctx, programs| projection_of(&relative(ctx), programs), |_, _| {}, Ok("mios.toml through the database and back (30 settings, 2 verbs): 30 subject(s) examined");
            "a section the seeder does not know", TOML, |r, _| add(r, "[orphan]\nx = 1\n"), Err("usr/share/mios/mios.toml:72: drift in the materialized artifact at orphan: SSOT table -> absent");
            "a section without a key", TOML, |r, _| add(r, "[agent_cli]\n"), Err("usr/share/mios/mios.toml:72: drift in the materialized artifact at agent_cli: SSOT table -> absent");
            "a whole number written with an exponent", TOML, |r, _| add(r, "[apps]\nx = 1e16\n"), Err("usr/share/mios/mios.toml:72: drift in the printed document at apps.x: SSOT float -> integer\nusr/share/mios/mios.toml:72: drift in the materialized artifact at apps.x: SSOT float -> integer");
            "a domain verb that is no verb, and a domain of such only", TOML, |r, _| swap(r, "verbs = [\"fetch\", \"echo\"]", "verbs = [\"fetch\", \"ghost\", \"echo\"]\n[routing.domains.none]\nverbs = [\"ghost\"]"), Err("usr/share/mios/mios.toml:30: drift in the printed document at routing.domains.none: SSOT table -> absent (a domain keeps only the verbs that [verbs] has)\nusr/share/mios/mios.toml:27: drift in the printed document at routing.domains.web.verbs: SSOT array -> array (a domain keeps only the verbs that [verbs] has)\nusr/share/mios/mios.toml:30: drift in the materialized artifact at routing.domains.none: SSOT table -> absent (a domain keeps only the verbs that [verbs] has)\nusr/share/mios/mios.toml:27: drift in the materialized artifact at routing.domains.web.verbs: SSOT array -> array (a domain keeps only the verbs that [verbs] has)");
            "a date", TOML, |r, _| add(r, "[apps]\nx = 2020-01-01\n"), Err("seed-db-config.py: seeding the tables failed: apps.x: a date has no JSON form");
            "infinity", TOML, |r, _| add(r, "[apps]\nx = inf\n"), Err("seed-db-config.py: seeding the tables failed: apps.x: infinity and NaN have no JSON form");
            "a limit that is no number", TOML, |r, _| swap(r, "hint = \"no column\"", "parallel_limit = \"hunter2\""), Err("seed-db-config.py: seeding the tables failed: verbs.fetch.parallel_limit: not a whole number: invalid digit found in string");
            "a NUL character", TOML, |r, _| add(r, "[apps]\nx = \"\\u0000\"\n"), Err("seed-db-config.py: seeding the tables failed: the server stores no NUL character");
            "a list of credentials that is none", TOML, |r, _| swap(r, "keys = [\"MIOS_PORTAL_PASSWORD\", \"MIOS_VERBS_FETCH_TOKEN\"]", "keys = \"MIOS_PORTAL_PASSWORD\""), Err("seed-db-config.py: seeding the tables failed: ROOT/usr/share/mios/mios.toml: [security.secret_keys].keys or .paths is not a list of names");
            "a mios.toml that does not parse is not quoted here either", TOML, |r, _| put(r, SSOT, "[portal]\npassword = hunter2\n"), Err("usr/share/mios/mios.toml: invalid TOML at byte range 20..21 (values withheld)");
            "a seeder that skips a section", TOML, |_, p| p.seed = seeder!("INSERT INTO config_kv", |v: &[_]| is_text(&v[0], "agents")), Err("usr/share/mios/mios.toml:4: drift in the materialized artifact at agents: SSOT table -> absent");
            "a seeder that skips a key", TOML, |_, p| p.seed = seeder!("INSERT INTO config_kv", |v: &[_]| v.len() > 1 && is_text(&v[1], "ratio")), Err("usr/share/mios/mios.toml:6: drift in the printed document at a2a.ratio: SSOT float -> absent\nusr/share/mios/mios.toml:6: drift in the materialized artifact at a2a.ratio: SSOT float -> absent");
            "a seeder that writes no verb as written", TOML, |_, p| p.seed = seeder!("INSERT INTO config_kv", |v: &[_]| is_text(&v[0], "verbs") && !is_text(&v[1], "_defaults")), Err("usr/share/mios/mios.toml:33: drift in the printed document at verbs.echo.aliases: SSOT array -> absent\nusr/share/mios/mios.toml:33: drift in the printed document at verbs.echo.hidden_aliases: SSOT absent -> array\nusr/share/mios/mios.toml:37: drift in the printed document at verbs.fetch.hint: SSOT string -> absent\nusr/share/mios/mios.toml:33: drift in the materialized artifact at verbs.echo.aliases: SSOT array -> absent\nusr/share/mios/mios.toml:33: drift in the materialized artifact at verbs.echo.hidden_aliases: SSOT absent -> array\nusr/share/mios/mios.toml:37: drift in the materialized artifact at verbs.fetch.hint: SSOT string -> absent");
            "a seeder that stores a credential", TOML, |_, p| p.seed = |db, data, phases, root, log| {
                fill(db, data, phases, root, log)?;
                db("INSERT INTO config_kv (scope, key, value, layer) VALUES ($1, $2, $3, 0) ON CONFLICT (scope, key, layer) DO UPDATE SET value = EXCLUDED.value", &["portal".into(), "password".into(), json!("hunter2").into()])
            }, Err("seed-db-config.py: the credential portal.password reaches the database");
            "a credential in the rows of a list", TOML, |r, _| put(r, SSOT, &people()), Ok("mios.toml through the database and back (31 settings, 2 verbs): 31 subject(s) examined");
            "a seeder that stores the credential of a row", TOML, |r, p| {
                put(r, SSOT, &people());
                p.seed = |db, data, phases, root, log| {
                    fill(db, data, phases, root, log)?;
                    db("INSERT INTO config_kv (scope, key, value, layer) VALUES ($1, $2, $3, 0) ON CONFLICT (scope, key, layer) DO UPDATE SET value = EXCLUDED.value", &["portal".into(), "people".into(), json!([{"name": "a"}, {"name": "b", "password": "hunter2"}]).into()])
                };
            }, Err("seed-db-config.py: the credential portal.people.password reaches the database");
            "a seeder that stores nothing", TOML, |_, p| p.seed = |_, _, _, _, _| Ok(()), Err("mios.toml through the database and back (0 settings, 0 verbs): no subjects examined");
            "a materializer that reads a column that is not there", TOML, |_, p| p.project = |query, _, _| Ok(query("SELECT nme FROM verb ORDER BY name")?.concat()), Err("materialize-config-toml.py: printing failed: verb has no column nme that was seeded");
            "a materializer that prints a verb without its command", TOML, |_, p| p.project = |query, layer, file| Ok(project(query, layer, file)?.replace("cmd = \"run it\"\n", "")), Err("usr/share/mios/mios.toml:37: drift in the printed document at verbs.fetch.cmd: SSOT string -> absent");
            "a materializer that prints no TOML", TOML, |_, p| p.project = |_, _, _| Ok("= hunter2".into()), Err("materialize-config-toml.py: printing failed: no valid TOML");
            "a materializer that prints nothing", TOML, |_, p| p.project = |_, _, _| Err("no".into()), Err("materialize-config-toml.py: printing failed: no");
            "a table that cannot be read is let pass", TOML, |_, p| p.apply = |q, l, path, r, log| Ok(apply(q, l, path, r, log).unwrap_or(0)), Err("materialize-config-toml.py: --output reports success with config_kv unreadable\nmaterialize-config-toml.py: --check passes with config_kv unreadable\nmaterialize-config-toml.py: --output reports success with package_set unreadable\nmaterialize-config-toml.py: --check passes with package_set unreadable\nmaterialize-config-toml.py: --output reports success with domain_verb unreadable\nmaterialize-config-toml.py: --check passes with domain_verb unreadable\nmaterialize-config-toml.py: --output reports success with verb unreadable\nmaterialize-config-toml.py: --check passes with verb unreadable\nmaterialize-config-toml.py: --output reports success with no reachable database\nmaterialize-config-toml.py: --check passes with no reachable database");
            "a failure that empties the file", TOML, |_, p| p.apply = |q, l, path, r, log| apply(q, l, path, r, log).inspect_err(|_| fs::write(path, "").unwrap()), Err("materialize-config-toml.py: a materialization with config_kv unreadable modified the artifact or left a temporary file\nmaterialize-config-toml.py: a materialization with package_set unreadable modified the artifact or left a temporary file\nmaterialize-config-toml.py: a materialization with domain_verb unreadable modified the artifact or left a temporary file\nmaterialize-config-toml.py: a materialization with verb unreadable modified the artifact or left a temporary file\nmaterialize-config-toml.py: a materialization with no reachable database modified the artifact or left a temporary file\nmaterialize-config-toml.py: --check must be red for a2a.dotted.key alone after that row is changed; it ended with 1 and named [\"a2a\", \"agents\", \"ai\", \"build\", \"materialize\", \"packages\", \"portal\", \"routing\", \"security\", \"verbs\"]\nmaterialize-config-toml.py: --check modified the artifact\nmaterialize-config-toml.py: a database edit of a2a.dotted.key materialized as a change at [\"a2a.dotted.key\", \"portal.password\", \"verbs.fetch.token\"], --output ending with 0");
            "a file left beside the artifact", TOML, |_, p| p.apply = |q, l, path, r, log| {
                fs::write(path.with_file_name(".mios.toml.x.tmp"), "")?;
                apply(q, l, path, r, log)
            }, Err("materialize-config-toml.py: atomic replace left a temporary file beside the artifact: [\".mios.toml.x.tmp\", \"mios.toml\"]");
            "a changed mode", TOML, |_, p| p.apply = |q, l, path, r, log| {
                let status = apply(q, l, path, r, log)?;
                fs::set_permissions(path, std::os::unix::fs::PermissionsExt::from_mode(0o644))?;
                Ok(status)
            }, Err("materialize-config-toml.py: atomic replace changed the artifact's mode");
            "a file written without need", TOML, |_, p| p.apply = |q, l, path, r, log| {
                let status = apply(q, l, path, r, log)?;
                if r {
                    let new = path.with_file_name("new");
                    fs::copy(path, &new)?;
                    fs::rename(new, path)?;
                }
                Ok(status)
            }, Err("materialize-config-toml.py: --output rewrote an artifact that already matched the database");
            "a check that is always green", TOML, |_, p| p.apply = |q, l, path, r, log| if r { apply(q, l, path, r, log) } else { Ok(0) }, Err("materialize-config-toml.py: --check passes with config_kv unreadable\nmaterialize-config-toml.py: --check passes with package_set unreadable\nmaterialize-config-toml.py: --check passes with domain_verb unreadable\nmaterialize-config-toml.py: --check passes with verb unreadable\nmaterialize-config-toml.py: --check passes with no reachable database\nmaterialize-config-toml.py: --check must be red for a2a.dotted.key alone after that row is changed; it ended with 0 and named []");
            "a check that is always red", TOML, |_, p| p.apply = |q, l, path, r, log| if r { apply(q, l, path, r, log) } else { Ok(1) }, Err("materialize-config-toml.py: --check is red on an artifact just materialized from the same database\nmaterialize-config-toml.py: --check must be red for a2a.dotted.key alone after that row is changed; it ended with 1 and named []\nmaterialize-config-toml.py: --check is red after re-materializing the edited database");
            "a check that names another key too", TOML, |_, p| p.apply = |q, l, path, r, log| {
                let status = apply(q, l, path, r, log)?;
                if status != 0 {
                    log("ERROR", "drift: ai.x (file absent -> database string)");
                }
                Ok(status)
            }, Err("materialize-config-toml.py: --check must be red for a2a.dotted.key alone after that row is changed; it ended with 1 and named [\"a2a.dotted.key\", \"ai.x\"]");
            "a check that writes", TOML, |_, p| p.apply = |q, l, path, r, log| {
                let status = apply(q, l, path, r, log)?;
                if status != 0 {
                    fs::write(path, "")?;
                }
                Ok(status)
            }, Err("materialize-config-toml.py: --check modified the artifact\nmaterialize-config-toml.py: a database edit of a2a.dotted.key materialized as a change at [\"a2a.dotted.key\", \"portal.password\", \"verbs.fetch.token\"], --output ending with 0");
            "an edit that does not arrive", TOML, |_, p| p.apply = |q, _, path, r, log| applied(q, path, r, log, |text| text.replace("\"dotted.key\" = 2", "\"dotted.key\" = 1")), Err("materialize-config-toml.py: a database edit of a2a.dotted.key materialized as a change at [], --output ending with 0\nmaterialize-config-toml.py: --check is red after re-materializing the edited database");
            "a float that becomes a whole number", TOML, |_, p| p.apply = |q, _, path, r, log| applied(q, path, r, log, |text| text.replace("one = 1.0", "one = 1")), Err("usr/share/mios/mios.toml:6: drift in the materialized artifact at a2a.one: SSOT float -> integer\nmaterialize-config-toml.py: --output rewrote an artifact that already matched the database\nmaterialize-config-toml.py: --check is red on an artifact just materialized from the same database\nmaterialize-config-toml.py: --check must be red for a2a.dotted.key alone after that row is changed; it ended with 1 and named [\"a2a.dotted.key\", \"a2a.one\"]\nmaterialize-config-toml.py: --check is red after re-materializing the edited database");
            "an artifact that is no TOML", TOML, |_, p| p.apply = |q, _, path, r, log| applied(q, path, r, log, |text| text + "= hunter2"), Err("materialize-config-toml.py: the materialized artifact is not valid TOML (values withheld)");
            "a materializer that refuses", TOML, |_, p| p.apply = |_, _, _, _, log| { log("ERROR", "why"); Ok(3) }, Err("materialize-config-toml.py: --output ended with 3 against a seeded database: why");
            "no whole number to change", TOML, |r, _| put(r, SSOT, &["web = 8080\n", "minus = -42\n", "\"dotted.key\" = 1\n"].iter().fold(SOURCE.to_owned(), |text, line| text.replace(line, ""))), Err("materialize-config-toml.py: no whole number in config_kv to change, so drift detection could not be tried");
            "tables that are registered wrongly, and a program that is not", TOML, |r, _| swap(r, "\"verb\", \"domain_verb\"]", "\"verb\"]"), Err("usr/share/mios/mios.toml: [materialize.projectors.config-toml].db_tables is {\"config_kv\", \"package_set\", \"verb\"}, but materialize-config-toml.py reads {\"config_kv\", \"domain_verb\", \"package_set\", \"verb\"}");
            "a program that is not registered", TOML, |r, _| swap(r, "materialize-config-toml.py", "x"), Err("usr/share/mios/mios.toml: no [materialize.projectors.*] has script = usr/libexec/mios/materialize-config-toml.py");
            "no materializer", TOML, |r, _| drop_file(r, "usr/libexec/mios/materialize-config-toml.py"), Err("usr/libexec/mios/materialize-config-toml.py: no link to miosd, so what runs there is not what this check runs: No such file or directory (os error 2)");
            // The build catalog
            "nothing is lost of the catalog", BUILD, |_, _| {}, Ok("build catalog through the database and back (2 package sets, 2 build phases, 1 first-boot scripts, the installer's lists): 4 subject(s) examined");
            "nothing is lost of the catalog from a relative root", |ctx, programs| build_catalog_of(&relative(ctx), programs), |_, _| {}, Ok("build catalog through the database and back (2 package sets, 2 build phases, 1 first-boot scripts, the installer's lists): 4 subject(s) examined");
            "no installer beside the checkout", BUILD, |r, _| fs::remove_dir_all(r.join("../mios-bootstrap")).unwrap(), Ok("build catalog through the database and back (2 package sets, 2 build phases, 1 first-boot scripts, no installer checkout beside this one, so its lists were not compared): 4 subject(s) examined");
            "an installer without its lists", BUILD, |r, _| drop_file(r, &format!("{LISTS}/mios-debloat.json")), Err("../mios-bootstrap/field/autounattend/mios-debloat.json: No such file or directory (os error 2)");
            "an installer without the features", BUILD, |r, _| drop_file(r, &format!("{LISTS}/mios-xbox-features.txt")), Err("../mios-bootstrap/field/autounattend/mios-xbox-features.txt: No such file or directory (os error 2)");
            "a broken list", BUILD, |r, _| put(r, &format!("{LISTS}/mios-debloat.json"), "["), Err("../mios-bootstrap/field/autounattend/mios-debloat.json: invalid type: sequence, expected a map at line 1 column 0");
            "a flag as a number and a layer as a float", BUILD, |r, _| swap(r, "enable = false\nlayer = 1\n", "enable = 0\nlayer = 1.0\n"), Ok("build catalog through the database and back (2 package sets, 2 build phases, 1 first-boot scripts, the installer's lists): 4 subject(s) examined");
            "a lost package", BUILD, |_, p| p.materialize = builder!("package_sets.json", |v| { rows(&mut v[0]["pkgs"]).pop(); }), Err("Drift in package set 'base': pkgs is [\"a\",\"b\"], got [\"a\"]");
            "a lost and a changed detail", BUILD, |_, p| p.materialize = builder!("package_sets.json", |v| { v[1]["section"].take(); v[1]["layer"] = json!(2); v[1]["enable"] = json!(true); v[1]["base_image_ref"] = json!(""); }), Err("Drift in package set 'off': enable is false, got true\nDrift in package set 'off': layer is 1, got 2\nDrift in package set 'off': base_image_ref is \"ref\", got \"\"\nDrift in package set 'off': section is \"Extra\", got null");
            "a lost package set", BUILD, |_, p| p.materialize = builder!("package_sets.json", |v| { rows(v).pop(); }), Err("Drift: Package set 'off' missing in materialized output");
            "lost dependencies", BUILD, |_, p| p.materialize = builder!("build_phases.json", |v| v[1]["deps"] = json!([])), Err("Drift in build phase script '02-y.sh':\n  Expected: {\"ordinal\":2,\"script\":\"02-y.sh\",\"stage\":\"container\",\"deps\":[\"01-x.sh\"]}\n  Got:      {\"ordinal\":2,\"script\":\"02-y.sh\",\"stage\":\"container\",\"deps\":[]}\nDrift: the build phases beside mios.toml differ from the build context's");
            "a changed number and stage", BUILD, |_, p| p.materialize = builder!("build_phases.json", |v| { v[0]["ordinal"] = json!(3); v[1]["stage"] = json!("late"); }), Err("Drift: materialized logical phase membership differs from the SSOT registry\nDrift in build phase script '01-x.sh':\n  Expected: {\"ordinal\":1,\"script\":\"01-x.sh\",\"stage\":\"container\",\"deps\":[]}\n  Got:      {\"ordinal\":3,\"script\":\"01-x.sh\",\"stage\":\"container\",\"deps\":[]}\nDrift in build phase script '02-y.sh':\n  Expected: {\"ordinal\":2,\"script\":\"02-y.sh\",\"stage\":\"container\",\"deps\":[\"01-x.sh\"]}\n  Got:      {\"ordinal\":2,\"script\":\"02-y.sh\",\"stage\":\"late\",\"deps\":[\"01-x.sh\"]}\nDrift: the build phases beside mios.toml differ from the build context's");
            "a lost phase", BUILD, |_, p| p.materialize = builder!("build_phases.json", |v| { rows(v).remove(0); }), Err("Drift: materialized logical phase membership differs from the SSOT registry\nDrift: Build phase script '01-x.sh' missing in materialized output\nDrift: the build phases beside mios.toml differ from the build context's");
            "a phase twice", BUILD, |_, p| p.materialize = builder!("build_phases.json", |v| { let first = v[0].clone(); rows(v).push(first); }), Err("Drift: materialized logical phase membership differs from the SSOT registry\nDrift: the build phases beside mios.toml differ from the build context's");
            "a lost first-boot script", BUILD, |_, p| p.materialize = builder!("build_phases.json", |v| { rows(v).pop(); }), Err("Drift: materialized first-boot scripts differ from automation/firstboot\nDrift: the build phases beside mios.toml differ from the build context's");
            "another copy beside mios.toml", BUILD, |_, p| p.materialize = builder!("beside", |v| { rows(v).pop(); }), Err("Drift: the build phases beside mios.toml differ from the build context's");
            "lost policies", BUILD, |_, p| p.materialize = builder!("debloat_profiles.json", |v| { rows(&mut v["policies"]).remove(0); v["policies"][0]["rules"] = json!([]); }), Err("Drift: Debloat policy 'apps' missing in materialized output\nDrift in debloat policy 'system_services'");
            "lost features", BUILD, |_, p| p.materialize = builder!("debloat_profiles.json", |v| v["presets"][0]["features"] = json!(["f"])), Err("Drift in preset features");
            "another profile", BUILD, |_, p| p.materialize = builder!("debloat_profiles.json", |v| { v["presets"][0]["debloat_profile_name"] = json!("x"); v["profiles"][0]["description"] = json!("x"); }), Err("Drift: Default debloat profile missing in materialized output or its description does not match\nDrift: Default preset missing in materialized output or its debloat_profile_name is not 'default'");
            "no preset and no profile", BUILD, |_, p| p.materialize = builder!("debloat_profiles.json", |v| { v["presets"] = json!([]); v["profiles"] = json!([]); }), Err("Drift: Default debloat profile missing in materialized output or its description does not match\nDrift: Default preset missing in materialized output or its debloat_profile_name is not 'default'\nDrift in preset features");
            "a materializer that fails", BUILD, |_, p| p.materialize = |_, _, _, _| Err("no".into()), Err("materialize-build-ctx.py: writing the build context failed: no");
            "a materializer that writes nothing", BUILD, |_, p| p.materialize = |_, _, _, _| Ok(()), Err("materialize-build-ctx.py: package_sets.json: No such file or directory (os error 2)");
            "a materializer that reads one table less", BUILD, |r, _| swap(r, "\"debloat_profile\", ", ""), Err("usr/share/mios/mios.toml: [materialize.projectors.build-ctx].db_tables is {\"build_phase\", \"debloat_policy\", \"package_set\", \"preset\"}, but materialize-build-ctx.py reads {\"build_phase\", \"debloat_policy\", \"debloat_profile\", \"package_set\", \"preset\"}");
            "a seeder that stores no phase", BUILD, |_, p| p.seed = seeder!("INSERT INTO build_phase", |_: &[_]| true), Err("Drift: materialized logical phase membership differs from the SSOT registry\nDrift: materialized first-boot scripts differ from automation/firstboot\nDrift: Build phase script '01-x.sh' missing in materialized output\nDrift: Build phase script '02-y.sh' missing in materialized output");
            "a phase of an unknown native program", BUILD, |r, _| swap(r, "\"chrony\"", "\"unknown\""), Err("build phase catalog: cannot parse ROOT/usr/share/mios/mios.toml as TOML: TOML parse error at line 62, column 109\n   |\n62 |     { ordinal = \"02\", name = \"y\", script = \"02-y.sh\", fatal = true, apply_class = \"containerfile\", native = \"unknown\" },\n   |                                                                                                             ^^^^^^^^^\nunknown variant `unknown`, expected one of `chrony`, `nut`, `enable-wants`\n");
            "no phases", BUILD, |r, _| put(r, SSOT, "[packages.base]\npkgs = []\n"), Err("build phase catalog: ROOT/usr/share/mios/mios.toml declares no [build.phases].list -- the phase order is SSOT-owned and there is no default to fall back to");
            "no package set", BUILD, |r, _| put(r, SSOT, &SOURCE.replace("pkgs = ", "names = ")), Err("usr/share/mios/mios.toml: no [packages.*] has pkgs, so no package set was compared");
            "no folder of scripts", BUILD, |r, _| fs::remove_dir_all(r.join("automation")).unwrap(), Err("automation: missing, so the first-boot scripts are unknown");
            "no builder", BUILD, |r, _| drop_file(r, "usr/libexec/mios/materialize-build-ctx.py"), Err("usr/libexec/mios/materialize-build-ctx.py: no link to miosd, so what runs there is not what this check runs: No such file or directory (os error 2)");
        };
        let mut failed = Vec::new();
        for (name, run, plant, want) in table {
            let (_temp, root) = tree();
            let mut programs = PROGRAMS;
            plant(&root, &mut programs);
            // Every value called this is a credential, or stands where one can be.
            let got = run(&DriftCtx::new(root.clone(), false), programs);
            let short = |text: String| text.replace(root.to_str().unwrap(), "ROOT");
            let got = got.map(short).map_err(short);
            let same = match (&got, want) {
                (Ok(got), Ok(want)) | (Err(got), Err(want)) => got == want,
                _ => false,
            };
            if !same || format!("{got:?}").contains("hunter2") {
                failed.push(format!("--- {name}\n{got:?}\n    instead of {want:?}"));
            }
        }
        report(failed);
    }

    /// What the materializer makes of rows that another program changed.
    #[test]
    fn the_database_decides_over_the_written_tables() {
        type Tables<'a> = &'a mut std::collections::BTreeMap<
            String,
            std::collections::BTreeMap<String, serde_json::Map<String, Json>>,
        >;
        /// Changes one column.
        fn set(tables: Tables, table: &str, key: Json, column: &str, value: Json) {
            let row = tables.get_mut(table).unwrap().get_mut(&key.to_string());
            row.unwrap().insert(column.into(), value);
        }
        fn layer(tables: Tables, scope: &str, key: &str, value: Json) {
            let row = json!({"scope": scope, "key": key, "value": value, "layer": 1});
            let rows = tables.get_mut("config_kv").unwrap();
            rows.insert(
                json!([scope, key, 1]).to_string(),
                row.as_object().unwrap().clone(),
            );
        }
        fn remove(tables: Tables, table: &str, key: Json) {
            tables
                .get_mut(table)
                .unwrap()
                .remove(&key.to_string())
                .unwrap();
        }
        // (case, change, layer asked for, [path, value there now])
        type Row<'a> = (&'a str, fn(Tables), Option<i64>, Vec<(&'a str, Json)>);
        let table: Vec<Row> = cases! {
            ("a higher layer wins, but not with an empty text", |t| { layer(t, "a2a", "web", json!(9090)); layer(t, "portal", "title", json!("")); }, None, vec![("a2a.web", json!(9090)), ("portal.title", json!("Portal"))]),
            ("the lowest layer alone", |t| layer(t, "a2a", "web", json!(9090)), Some(0), vec![("a2a.web", json!(8080))]),
            ("a higher layer alone", |t| layer(t, "a2a", "web", json!(9090)), Some(1), vec![("a2a", json!({"web": 9090})), ("packages.off.enable", json!(false)), ("packages.base", Json::Null)]),
            ("defaults held as text", |t| set(t, "config_kv", json!(["verbs", "_defaults", 0]), "value", json!("{}")), None, vec![("verbs._defaults", Json::Null), ("verbs.fetch.sig", json!("fetch(url)"))]),
            ("a verb with no written table", |t| {
                remove(t, "config_kv", json!(["verbs", "fetch", 0]));
                for (column, value) in [("section", json!("net")), ("model_name", json!("m")), ("conflict_group", json!("g")), ("parallel_limit", json!(3)), ("max_result_chars", json!(9))] {
                    set(t, "verb", json!(["fetch"]), column, value);
                }
            }, None, vec![("verbs.fetch", json!({"section": "net", "model_name": "m", "conflict_group": "g", "parallel_limit": 3, "max_result_chars": 9, "sig": "fetch(url)", "desc": "Fetch a page", "cmd": "run it", "params": {"url": {"type": "string"}}, "examples": ["fetch x"], "hidden_aliases": ["get"]}))]),
            ("edited columns of a verb", |t| { set(t, "verb", json!(["fetch"]), "tier", json!("rare")); set(t, "verb", json!(["fetch"]), "cmd", Json::Null); }, None, vec![("verbs.fetch.tier", json!("rare")), ("verbs.fetch.cmd", Json::Null), ("verbs.fetch.hint", json!("no column"))]),
            ("a deleted verb", |t| remove(t, "verb", json!(["fetch"])), None, vec![("verbs.fetch", Json::Null), ("verbs.echo.aliases", json!(["say"]))]),
            ("a new verb in a domain, after the written ones", |t| { let row = json!({"domain": "web", "verb_name": "dig", "description": "Net"}); t.get_mut("domain_verb").unwrap().insert("x".into(), row.as_object().unwrap().clone()); }, None, vec![("routing.domains.web.verbs", json!(["fetch", "echo", "dig"])), ("routing.mode", json!("council"))]),
            ("no domain", |t| { t.remove("domain_verb"); }, None, vec![("routing", json!({"mode": "council"}))]),
            ("an edited package set keeps what has no column", |t| { set(t, "package_set", json!(["base"]), "pkgs", json!("[\"c\"]")); set(t, "package_set", json!(["off"]), "base_image_ref", Json::Null); }, None, vec![("packages.base", json!({"pkgs": ["c"], "requires_sections": ["x"]})), ("packages.off.base_image_ref", Json::Null), ("packages.sections", json!(["base"]))]),
            ("the packages of dev_overlay are its sections", |t| {
                let row = json!({"name": "dev_overlay", "pkgs": ["off"], "enable": true, "base_image_ref": "", "layer": 0});
                t.get_mut("package_set").unwrap().insert("x".into(), row.as_object().unwrap().clone());
            }, None, vec![("packages.dev_overlay", json!({"sections": ["off"]}))]),
            ("no packages of dev_overlay leave its written sections", |t| {
                let row = json!({"name": "dev_overlay", "pkgs": [], "enable": true, "base_image_ref": "", "layer": 0});
                t.get_mut("package_set").unwrap().insert("x".into(), row.as_object().unwrap().clone());
            }, None, vec![("packages.dev_overlay", json!({"sections": ["base"]}))]),
            ("a flag that became a number", |t| set(t, "config_kv", json!(["a2a", "on", 0]), "value", json!(1)), None, vec![("a2a.on", json!(1))]),
            ("a null has no key", |t| set(t, "config_kv", json!(["a2a", "on", 0]), "value", Json::Null), None, vec![("a2a.on", Json::Null)]),
        };
        let (_temp, root) = tree();
        let ctx = DriftCtx::new(root.clone(), false);
        let file = root.join("made.toml");
        let mut failed = Vec::new();
        for (name, change, layer, want) in table {
            let (mut store, _) = seeded(&ctx, PROGRAMS, &[]).unwrap();
            change(&mut store.tables);
            let held = from_database(&mut |sql| store.query(sql), layer, None).unwrap();
            let held = Json::from(held);
            for (path, want) in want {
                let got = path.split('.').try_fold(&held, |at, key| at.get(key));
                if got.unwrap_or(&Json::Null) != &want {
                    failed.push(format!("{name}: {path} is {got:?}, not {want}"));
                }
            }
        }

        // (case, change, --output or --check, the file before, the status, what is said, the file after)
        type Run<'a> = (
            &'a str,
            fn(&mut Store),
            bool,
            Option<&'a str>,
            i32,
            &'a str,
            Option<&'a str>,
        );
        const HELD: &str = "[portal]\npassword = \"hunter2\"\ntitle = \"old\"\n";
        const NEW: &str = "[portal]\npassword = \"hunter2\"\ntitle = \"Portal\"\n\n[security.secret_keys]\nkeys = [\"MIOS_PORTAL_PASSWORD\"]\n";
        let runs: Vec<Run> = cases! {
            ("a credential stays in the file", |_| {}, true, Some(HELD), 0, "1 credential(s) kept from FILE (never stored in the database)|FILE replaced atomically from the database (2 tables)", Some(NEW)),
            ("a file that is not there is made", |_| {}, true, None, 0, "FILE replaced atomically from the database (2 tables)", Some("[portal]\ntitle = \"Portal\"\n\n[security.secret_keys]\nkeys = [\"MIOS_PORTAL_PASSWORD\"]\n")),
            ("a file that is not there is drift", |_| {}, false, None, 1, "drift: FILE does not exist", None),
            ("drift names keys and kinds only", |s| set(&mut s.tables, "config_kv", json!(["portal", "title", 0]), "value", json!(9191)), false, Some(NEW), 1, "1 credential(s) kept from FILE (never stored in the database)|drift: portal.title (file string -> database integer)|FILE differs from the database at 1 path(s); run with --output to re-materialize", Some(NEW)),
            ("an empty database empties no file", |s| s.tables.clear(), true, Some(HELD), 1, "the database holds no configuration; FILE left untouched", Some(HELD)),
            ("a table that cannot be read", |s| s.refused = Some("verb"), true, Some(HELD), -1, "refused by the check", Some(HELD)),
        };
        put(&root, SSOT, NEW);
        for (name, change, replace, before, status, words, after) in runs {
            let (mut store, _) = seeded(&ctx, PROGRAMS, &[]).unwrap();
            change(&mut store);
            let _ = fs::remove_file(&file);
            if let Some(text) = before {
                fs::write(&file, text).unwrap();
            }
            let mut said = Vec::new();
            let got = apply(
                &mut |sql| store.query(sql),
                None,
                &file,
                replace,
                &mut |_, text| said.push(text.replace(file.to_str().unwrap(), "FILE")),
            );
            let got = got.unwrap_or_else(|error| {
                said.push(error.to_string());
                -1
            });
            let now = fs::read_to_string(&file).ok();
            if (got, said.join("|").as_str(), now.as_deref()) != (status, words, after) {
                failed.push(format!("{name}: {got} {said:?} {now:?}"));
            }
            // Only for reading is a table that is refused passed over.
            if store.refused.is_some() {
                let printed = project(&mut |sql| store.query(sql), None, Default::default());
                if !printed.is_ok_and(|text| text.contains("[portal]\ntitle = \"Portal\"\n")) {
                    failed.push(format!("{name}: not printed"));
                }
            }
        }
        report(failed);
    }

    /// The registered checks on this repository.
    #[test]
    fn the_shipped_tree_passes() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../..");
        let ctx = DriftCtx::new(root.clone(), false);
        let checks: [&dyn Check; 5] = [
            &RBACTiersCheck,
            &CLISQLSafetyCheck,
            &DBSeedCoverageCheck,
            &DriftProjectionCheck,
            &DriftBuildCatalogCheck,
        ];
        let mut failed: Vec<_> = checks
            .iter()
            .filter_map(|check| match check.run(&ctx) {
                Verdict::Pass(_) => None,
                verdict => Some(format!("{}: {verdict}", check.id())),
            })
            .collect();
        // Without these the tests above would prove nothing about the real file.
        let (_, doc) = source(&ctx).unwrap();
        if !mios_resolver::names::secret_projection(&doc)
            .0
            .contains("identity.default_password")
        {
            failed.push("identity.default_password is no credential of the SSOT".into());
        }
        let phases = audit::at(&doc, "build.phases.list")
            .unwrap()
            .as_array()
            .unwrap();
        if !phases.iter().any(|phase| phase.get("native").is_some()) {
            failed.push("no build phase is a native program".into());
        }
        report(failed);
    }
}
