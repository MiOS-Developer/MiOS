// AI-hint: The spec coverage gate: records which SSOT keys the Xbox image pipeline reads and refuses an applicable key it never reads unless [spec.coverage] declares it not applicable or pending; also checks [spec.parity].
// AI-related: usr/libexec/mios/win/xbox/spec_coverage.py, usr/share/mios/mios.toml, tools/native/mios-install/src/xbox/value.rs
use super::{
    answer::{render_answer_file, render_registry, PayloadError},
    base,
    items::{self, items_from_spec},
    resolve::{load_config, ResolveError},
    setup_script::render_setupcomplete_cmd,
    spec,
    value::{Dict, Trace, Value},
};
use crate::dict;
use mios_runtime::support::{quiet_pipe, Outcome};
use std::{
    collections::BTreeSet,
    path::{Path, PathBuf},
    sync::Arc,
};

pub const TOOLS: &[mios_runtime::Tool] = &[("spec_coverage.py", main)];

/// The one image whose pipeline can be traced.
const TRACED: &str = "mios-xbox";
/// Stands in for the operator's key, which the gate never reads.
const TRACE_SSH_KEY: &str = "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIMiOSSpecCoverageTraceOnlyNotARealKey00000 trace@mios-spec";

fn table(value: &Value) -> impl Iterator<Item = &(String, Value)> {
    value.as_dict().into_iter().flat_map(Dict::items)
}

fn within(path: &str, prefix: &str) -> bool {
    path.strip_prefix(prefix)
        .is_some_and(|rest| rest.is_empty() || rest.starts_with('.'))
}

/// Every scalar or array key under a table.
fn leaves(node: &Value, path: String, out: &mut Vec<String>) {
    if node.as_dict().is_none() {
        out.push(path);
        return;
    }
    for (key, value) in table(node) {
        leaves(value, format!("{path}.{key}"), out);
    }
}

/// The SSOT paths the pipeline reads, from the render to SetupComplete. Credentials are placeholders and the
/// operator's home is a path that holds nothing.
fn trace(merged: &Value, layers: &[PathBuf], root: &Path) -> Outcome<BTreeSet<String>> {
    let mut tree = merged.clone();
    let password = format!("Trace-{}", base::one_off_password()?);
    for (section, key, value) in [
        ("identity", "default_password", password.as_str()),
        ("auth", "existing_ssh_key", TRACE_SSH_KEY),
    ] {
        if let Some(tree) = tree.as_dict_mut() {
            if !tree.contains(section) {
                tree.insert(section, Value::dict());
            }
            if let Some(section) = tree.get_mut(section).and_then(Value::as_dict_mut) {
                section.insert(key, value);
            }
        }
    }
    let trace = Arc::new(Trace::default());
    let tree = tree.traced("", &trace);
    load_config(&tree, TRACED)?;
    let doc = spec::render(&tree, layers, root, Path::new("/dev/null"), Some(&trace))?;
    items_from_spec(&doc, Some(root))?;
    render_answer_file(&doc)?;
    render_registry(&doc)?;
    render_setupcomplete_cmd(&doc)?;
    // The credential rules give an enabled service this password. `accounts` checks the rules without looking it up.
    let service = &tree["autounattend"]["service"];
    let enable = &service["enable"];
    let text = enable.to_string();
    let on = ["true", "1", "yes", "on"].contains(&text.trim().to_lowercase().as_str());
    if on || text.is_empty() || *enable == Value::Null {
        let _ = &service["svc_password"];
    }
    Ok(trace.read())
}

fn covered(path: &str, reads: &BTreeSet<String>) -> bool {
    let below = format!("{path}.");
    let next = reads.range(below.clone()..).next();
    reads.contains(path) || next.is_some_and(|read| read.starts_with(&below))
}

/// [spec.coverage], checked.
struct Plan<'a> {
    coverage: &'a Value,
    images: BTreeSet<&'a str>,
    /// Each mapped section with the images it applies to.
    sections: Vec<(&'a str, BTreeSet<&'a str>)>,
    gated: Vec<&'a str>,
}

/// Check [spec.coverage] itself. None when it names no images.
fn plan<'a>(merged: &'a Value, bad: &mut Vec<String>) -> Option<Plan<'a>> {
    let coverage = &merged["spec"]["coverage"];
    let is_table = |path: &str| merged.at(path).is_some_and(|node| node.as_dict().is_some());
    let images = merged.at(coverage["images_ref"].text());
    let images = images.into_iter().flat_map(table);
    let images: BTreeSet<_> = images.map(|row| row.0.as_str()).collect();
    if images.is_empty() {
        bad.push("[spec.coverage].images_ref names no image table".into());
        return None;
    }
    let mut sections = Vec::new();
    for (path, spec) in table(&coverage["sections"]) {
        let names = &spec["images"];
        let known = if names.text() == "all" {
            images.clone()
        } else if names.rows().is_empty() {
            bad.push(format!(
                r#"[spec.coverage.sections].{path}: images must be "all" or a non-empty list"#
            ));
            continue;
        } else {
            let (known, mut unknown): (Vec<_>, Vec<_>) =
                (names.rows().iter()).partition(|name| images.contains(name.text()));
            unknown.sort_by_key(|name| name.to_string());
            unknown.dedup();
            if !unknown.is_empty() {
                let unknown = Value::List(unknown.into_iter().cloned().collect()).repr();
                bad.push(format!(
                    "[spec.coverage.sections].{path}: unknown image(s) {unknown}"
                ));
            }
            known.into_iter().map(Value::text).collect()
        };
        if !is_table(path) {
            bad.push(format!(
                "[spec.coverage.sections].{path}: not an SSOT table"
            ));
        }
        sections.push((path.as_str(), known));
    }
    let mapped = |path: &str| sections.iter().any(|section| section.0 == path);
    for (root, unit) in table(&coverage["roots"]) {
        if !["key", "section"].contains(&unit.text()) {
            bad.push(format!(
                "[spec.coverage.roots].{root}: granularity must be one of ('key', 'section')"
            ));
        }
        if !is_table(root) {
            bad.push(format!("[spec.coverage.roots].{root}: not an SSOT table"));
            continue;
        }
        if !mapped(root) {
            bad.push(format!(
                "spec section [{root}] has no [spec.coverage.sections] entry"
            ));
        }
        if unit.text() == "key" {
            for (key, value) in merged.at(root).into_iter().flat_map(table) {
                let path = format!("{root}.{key}");
                if value.as_dict().is_some() && !mapped(&path) {
                    bad.push(format!("spec section [{path}] has no [spec.coverage.sections] entry (map it to its images)"));
                }
            }
        }
    }
    for kind in ["not_applicable", "pending"] {
        for (image, entries) in table(&coverage[kind]) {
            if !images.contains(image.as_str()) {
                bad.push(format!("[spec.coverage.{kind}].{image}: not an image"));
                continue;
            }
            for (path, why) in table(entries) {
                let entry = format!(r#"[spec.coverage.{kind}.{image}]."{path}""#);
                if why.text().trim().chars().count() < 12 {
                    bad.push(format!("{entry}: needs a reason"));
                }
                if merged.at(path).is_none() {
                    bad.push(format!("{entry}: no such SSOT key"));
                }
            }
        }
    }
    let mut gated: Vec<_> = coverage["gated"].rows().iter().map(Value::text).collect();
    if gated.is_empty() || gated.contains(&"") {
        bad.push("[spec.coverage].gated must be a non-empty list of image names".into());
        gated.clear();
    }
    for image in &gated {
        if !images.contains(image) {
            bad.push(format!("[spec.coverage].gated: {image} is not an image"));
        }
        if *image != TRACED {
            bad.push(format!(
                "[spec.coverage].gated: no pipeline tracer for {image}"
            ));
        }
    }
    Some(Plan {
        coverage,
        images,
        sections,
        gated,
    })
}

/// One image's counts: every applicable unit is read or declared. A declaration the pipeline contradicts, because it
/// reads the key, is a violation too.
fn evaluate(
    merged: &Value,
    plan: &Plan,
    image: &str,
    reads: &BTreeSet<String>,
    bad: &mut Vec<String>,
) -> Value {
    let applies = |path: &str| {
        let sections = plan.sections.iter().filter(|s| within(path, s.0));
        let nearest = sections.max_by_key(|section| section.0.len());
        nearest.is_some_and(|section| section.1.contains(image))
    };
    let mut units = Vec::new();
    for (root, unit) in table(&plan.coverage["roots"]) {
        let Some(node) = merged.at(root).filter(|node| node.as_dict().is_some()) else {
            continue;
        };
        if unit.text() == "key" {
            let mut found = Vec::new();
            leaves(node, root.clone(), &mut found);
            units.extend(found.into_iter().filter(|path| applies(path)));
        } else if (plan.sections.iter()).any(|s| s.0 == root && s.1.contains(image)) {
            // Each subtable is one unit, and so is each of the root's own scalars.
            units.extend(table(node).map(|(key, _)| format!("{root}.{key}")));
        }
    }
    if units.is_empty() {
        bad.push(format!(
            "{image}: no applicable coverage units are mapped to this gated image"
        ));
    }
    let declared = |kind: &str| -> Vec<&str> {
        let entries = &plan.coverage[kind][image];
        let known = plan.images.contains(image);
        let entries = table(entries).filter(|_| known);
        entries.map(|row| row.0.as_str()).collect()
    };
    let (not_applicable, mut pending) = (declared("not_applicable"), declared("pending"));
    let under = |unit: &str, paths: &[&str]| paths.iter().any(|path| within(unit, path));
    let mut counts = [0i64; 3];
    for unit in &units {
        if covered(unit, reads) {
            counts[0] += 1;
        } else if under(unit, &not_applicable) {
            counts[1] += 1;
        } else if under(unit, &pending) {
            counts[2] += 1;
        } else {
            bad.push(format!("{image}: {unit} applies to {image} but its pipeline never reads it -- render it, or declare it under [spec.coverage.not_applicable.{image}] / [spec.coverage.pending.{image}] with a reason"));
        }
    }
    for (kind, paths) in [("not_applicable", &not_applicable), ("pending", &pending)] {
        for path in paths {
            let entry = format!(r#"{image}: [spec.coverage.{kind}.{image}]."{path}""#);
            let mut below = units.iter().filter(|unit| within(unit, path)).peekable();
            if below.peek().is_none() {
                bad.push(format!(
                    "{entry} declares a key that does not apply to {image}"
                ));
            } else if below.any(|unit| covered(unit, reads)) {
                bad.push(format!(
                    "{entry} is stale -- the {image} pipeline reads it; remove the declaration"
                ));
            }
        }
    }
    pending.sort_unstable();
    dict! {
        "covered" => counts[0],
        "not_applicable" => counts[1],
        "pending" => counts[2],
        "units" => units.len() as i64,
        "pending_keys" => pending,
    }
}

/// [spec.parity].equal: the identity values the Windows and Linux images must share. The text names keys, no value.
fn parity(merged: &Value, bad: &mut Vec<String>) {
    for pair in merged["spec"]["parity"]["equal"].rows() {
        let (a, b) = match pair.rows() {
            [a, b] if [a, b].iter().all(|key| !key.text().trim().is_empty()) => {
                (a.text(), b.text())
            }
            _ => {
                bad.push("[spec.parity].equal: entry is not a pair of SSOT keys (exactly two non-empty string key paths required)".into());
                continue;
            }
        };
        let (left, right) = (merged.at(a), merged.at(b));
        if left.is_none() || right.is_none() {
            let missing = if left.is_none() { a } else { b };
            bad.push(format!("[spec.parity]: {missing} is not an SSOT key"));
        } else if left != right {
            bad.push(format!(
                "parity: {a} differs from {b} (Windows and Linux images must match)"
            ));
        }
    }
}

/// The report and the violations: the map itself, every gated image and the parity pairs. `required` must be gated
/// whatever the layers say. Declared pending keys are in the report: they are still not implemented.
pub fn check(
    merged: &Value,
    layers: &[PathBuf],
    root: &Path,
    required: Option<&str>,
) -> Outcome<(Value, Vec<String>)> {
    let mut bad = Vec::new();
    let mut images = Dict::new();
    let Some(plan) = plan(merged, &mut bad) else {
        return Ok((dict! {"images" => images}, bad));
    };
    if let Some(image) = required.filter(|image| !plan.gated.contains(image)) {
        bad.push(format!(
            "{image}: this pipeline requires its image in [spec.coverage].gated"
        ));
    }
    for image in &plan.gated {
        if *image != TRACED {
            bad.push(format!(
                "{image}: configured pipeline tracer is unavailable"
            ));
            continue;
        }
        match trace(merged, layers, root) {
            Ok(reads) => images.insert(*image, evaluate(merged, &plan, image, &reads, &mut bad)),
            Err(e)
                if e.is::<base::SpecError>()
                    || e.is::<ResolveError>()
                    || e.is::<PayloadError>()
                    || e.is::<items::SpecError>() =>
            {
                bad.push(format!(
                    "{image}: its pipeline does not render from this SSOT ({e})"
                ));
            }
            Err(e) => return Err(e),
        }
    }
    let rest = plan.images.iter().filter(|name| !plan.gated.contains(name));
    let rest: Vec<_> = rest.copied().collect();
    parity(merged, &mut bad);
    Ok((dict! {"images" => images, "not_gated" => rest}, bad))
}

const USAGE: &str = "\
usage: spec_coverage.py [-h] --check [--layer LAYER]
                        [--require-image REQUIRE_IMAGE]";
const HELP: &str = "\
Check that the image pipeline reads every SSOT key that applies to it. Exit 0 covered, 1 violations.

options:
  -h, --help            show this help message and exit
  --check
  --layer LAYER         SSOT layer (default: the tree's vendor mios.toml)
  --require-image REQUIRE_IMAGE
                        the caller's image must be gated, even if a layer
                        changes the gated list";

fn parse(args: &[String]) -> Result<(Vec<PathBuf>, Option<&str>), String> {
    let (mut asked, mut layers, mut required) = (false, Vec::new(), None);
    let mut unknown = Vec::new();
    let mut rest = args.iter().map(String::as_str).peekable();
    while let Some(arg) = rest.next() {
        let (name, given) = match arg.split_once('=') {
            Some((name, value)) => (name, Some(value)),
            None => (arg, None),
        };
        let mut value = || {
            given
                .or_else(|| rest.next_if(|next| *next == "-" || !next.starts_with('-')))
                .ok_or_else(|| format!("argument {name}: expected one argument"))
        };
        match name {
            "--check" if given.is_none() => asked = true,
            "--layer" => layers.push(value()?.into()),
            "--require-image" => required = Some(value()?),
            _ => unknown.push(arg),
        }
    }
    if !asked {
        return Err("the following arguments are required: --check".into());
    }
    if !unknown.is_empty() {
        return Err(format!("unrecognized arguments: {}", unknown.join(" ")));
    }
    Ok((layers, required))
}

fn main(args: &[String]) -> i32 {
    quiet_pipe();
    if args.iter().any(|arg| arg == "-h" || arg == "--help") {
        println!("{USAGE}\n\n{HELP}");
        return 0;
    }
    let (mut layers, required) = match parse(args) {
        Ok(parsed) => parsed,
        Err(why) => {
            eprintln!("{USAGE}\nspec_coverage.py: error: {why}");
            return 2;
        }
    };
    let root = base::tree();
    if layers.is_empty() {
        layers.push(root.join("usr/share/mios/mios.toml"));
    }
    let checked = base::load_merged(Some(&layers))
        .and_then(|merged| check(&merged, &layers, &root, required));
    let (report, bad) = match checked {
        Ok(checked) => checked,
        Err(e) => {
            eprintln!("spec_coverage: {e}");
            return 1;
        }
    };
    for (image, r) in table(&report["images"]) {
        println!(
            "[spec-coverage] {image}: {} covered, {} not applicable, {} pending of {} applicable",
            r["covered"], r["not_applicable"], r["pending"], r["units"]
        );
    }
    let rest: Vec<_> = report["not_gated"].rows().iter().map(Value::text).collect();
    if !rest.is_empty() {
        println!(
            "[spec-coverage] not traced yet (UNRUN): {}",
            rest.join(", ")
        );
    }
    for violation in &bad {
        eprintln!("[spec-coverage] VIOLATION {violation}");
    }
    i32::from(!bad.is_empty())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::xbox::testing::{declared, merged, repo, set};

    const SSOT: &str = r#"
[images.mios-xbox]
[images.mios]
[colors]
bg = 1
fg = 2.5
list = [1]
[theme]
name = "a"
[theme.edge]
w = 1
[theme.term]
size = { x = 1, y = 2 }
[win]
on = true
[win.a]
z = 1
[win.b]
z = 1
[spec.coverage]
images_ref = "images"
gated = ["mios-xbox", "ps5"]
roots = { colors = "key", theme = "key", win = "section", "no.root" = "leaf" }
[spec.coverage.sections]
colors = { images = "all" }
theme = { images = ["mios-xbox", "it's", "b", "b"] }
"theme.edge" = { images = ["mios"] }
win = { images = ["mios-xbox"] }
gone = { images = "some" }
[spec.coverage.pending.mios-xbox]
"colors.fg" = "drawn by nothing so far"
"theme.edge" = "belongs to the other image"
"colors.no" = "short"
[spec.coverage.not_applicable.mios-xbox]
"win.a" = "the pipeline reads this one"
"theme.name" = "a name nothing renders"
[spec.coverage.pending.ps5]
x = "an image nobody has"
[spec.parity]
equal = [["colors.bg", "theme.edge.w"], ["colors.bg", "colors.fg"], ["colors.bg", "no.key"], ["colors.bg", " "], 3,
         ["colors.bg", "colors.bg", "no.key"], ["colors.bg", 3], ["", "colors.bg"], ["colors.bg"]]
"#;
    /// What the Python reports for SSOT.
    const VIOLATIONS: &str = r#"[spec.coverage.sections].theme: unknown image(s) ['b', "it's"]
[spec.coverage.sections].gone: images must be "all" or a non-empty list
spec section [theme.term] has no [spec.coverage.sections] entry (map it to its images)
[spec.coverage.roots].no.root: granularity must be one of ('key', 'section')
[spec.coverage.roots].no.root: not an SSOT table
[spec.coverage.pending.mios-xbox]."colors.no": needs a reason
[spec.coverage.pending.mios-xbox]."colors.no": no such SSOT key
[spec.coverage.pending].ps5: not an image
[spec.coverage].gated: ps5 is not an image
[spec.coverage].gated: no pipeline tracer for ps5
mios-xbox: colors.list applies to mios-xbox but its pipeline never reads it -- render it, or declare it under [spec.coverage.not_applicable.mios-xbox] / [spec.coverage.pending.mios-xbox] with a reason
mios-xbox: theme.term.size.x applies to mios-xbox but its pipeline never reads it -- render it, or declare it under [spec.coverage.not_applicable.mios-xbox] / [spec.coverage.pending.mios-xbox] with a reason
mios-xbox: theme.term.size.y applies to mios-xbox but its pipeline never reads it -- render it, or declare it under [spec.coverage.not_applicable.mios-xbox] / [spec.coverage.pending.mios-xbox] with a reason
mios-xbox: win.on applies to mios-xbox but its pipeline never reads it -- render it, or declare it under [spec.coverage.not_applicable.mios-xbox] / [spec.coverage.pending.mios-xbox] with a reason
mios-xbox: win.b applies to mios-xbox but its pipeline never reads it -- render it, or declare it under [spec.coverage.not_applicable.mios-xbox] / [spec.coverage.pending.mios-xbox] with a reason
mios-xbox: [spec.coverage.not_applicable.mios-xbox]."win.a" is stale -- the mios-xbox pipeline reads it; remove the declaration
mios-xbox: [spec.coverage.pending.mios-xbox]."theme.edge" declares a key that does not apply to mios-xbox
mios-xbox: [spec.coverage.pending.mios-xbox]."colors.no" declares a key that does not apply to mios-xbox
parity: colors.bg differs from colors.fg (Windows and Linux images must match)
[spec.parity]: no.key is not an SSOT key
[spec.parity].equal: entry is not a pair of SSOT keys (exactly two non-empty string key paths required)
[spec.parity].equal: entry is not a pair of SSOT keys (exactly two non-empty string key paths required)
[spec.parity].equal: entry is not a pair of SSOT keys (exactly two non-empty string key paths required)
[spec.parity].equal: entry is not a pair of SSOT keys (exactly two non-empty string key paths required)
[spec.parity].equal: entry is not a pair of SSOT keys (exactly two non-empty string key paths required)
[spec.parity].equal: entry is not a pair of SSOT keys (exactly two non-empty string key paths required)
"#;

    #[test]
    fn every_fault_in_the_map_and_the_coverage_is_named() {
        let merged = Value::from(SSOT.parse::<toml::Value>().unwrap());
        let reads = ["colors.bg", "colors.bg-x", "win.a.z", "theme.term.size"];
        let reads = reads.into_iter().map(str::to_owned).collect();
        let mut bad = Vec::new();
        let plan = plan(&merged, &mut bad).unwrap();
        let counts = evaluate(&merged, &plan, TRACED, &reads, &mut bad);
        parity(&merged, &mut bad);
        assert_eq!(bad.join("\n") + "\n", VIOLATIONS);
        assert_eq!(counts.repr(), "{'covered': 2, 'not_applicable': 1, 'pending': 1, 'units': 9, 'pending_keys': ['colors.fg', 'colors.no', 'theme.edge']}");
    }

    #[test]
    fn a_map_without_images_or_a_gated_list_is_refused() {
        let none = check(&Value::dict(), &[], Path::new("/"), Some(TRACED)).unwrap();
        assert_eq!(none.0.repr(), "{'images': {}}");
        assert_eq!(none.1, ["[spec.coverage].images_ref names no image table"]);
        let mut merged = dict! {
            "images" => dict! {"mios" => 1},
            "spec" => dict! {"coverage" => dict! {"images_ref" => "images"}},
        };
        let (report, bad) = check(&merged, &[], Path::new("/"), Some(TRACED)).unwrap();
        assert_eq!(report.repr(), "{'images': {}, 'not_gated': ['mios']}");
        assert_eq!(
            bad,
            [
                "[spec.coverage].gated must be a non-empty list of image names",
                "mios-xbox: this pipeline requires its image in [spec.coverage].gated"
            ]
        );
        // Another image cannot stand in for it, and one without a tracer is never taken as passed.
        set(&mut merged, "spec.coverage.gated", vec!["mios"]);
        let (_, bad) = check(&merged, &[], Path::new("/"), Some(TRACED)).unwrap();
        assert_eq!(
            bad,
            [
                "[spec.coverage].gated: no pipeline tracer for mios",
                "mios-xbox: this pipeline requires its image in [spec.coverage].gated",
                "mios: configured pipeline tracer is unavailable"
            ]
        );
        // A map without roots covers nothing.
        let mut bad = Vec::new();
        let plan = plan(&merged, &mut bad).unwrap();
        bad.clear();
        evaluate(&merged, &plan, TRACED, &BTreeSet::new(), &mut bad);
        let none = "mios-xbox: no applicable coverage units are mapped to this gated image";
        assert_eq!(bad, [none]);
    }

    #[test]
    fn the_repository_pipeline_is_traced() {
        let root = repo();
        let mut merged = merged(&declared());
        let reads = trace(&merged, &[], &root).unwrap();
        assert!(reads.contains("autounattend.service.svc_password"));
        assert!(!reads.contains("autounattend.c_partition_gb"));

        let grade = |merged: &Value| check(merged, &[], &root, Some(TRACED)).unwrap();
        let (report, bad) = grade(&merged);
        assert_eq!(bad, [""; 0]);
        let counts = &report["images"][TRACED];
        let [covered, not_applicable, pending, units] =
            ["covered", "not_applicable", "pending", "units"].map(|k| counts[k].as_int().unwrap());
        assert_eq!(units, covered + not_applicable + pending);
        assert!(covered > 0 && pending > 0);
        let coverage = &merged["spec"]["coverage"];
        let mut keys: Vec<_> = table(&coverage["pending"][TRACED])
            .map(|row| row.0.as_str())
            .collect();
        keys.sort_unstable();
        assert_eq!(counts["pending_keys"], Value::from(keys));
        assert!(report["not_gated"].rows().contains(&"mios".into()));

        // [theme.edge] belongs to other images; [theme.terminal] to this one too.
        set(&mut merged, "colors.spec_probe", "#010203");
        set(&mut merged, "theme.edge.spec_probe", 1);
        set(&mut merged, "theme.terminal.spec_probe", 1);
        let unread: Vec<_> = (grade(&merged).1.iter())
            .map(|why| {
                why.split_once(" applies to mios-xbox but its pipeline never reads it")
                    .unwrap()
                    .0
                    .to_owned()
            })
            .collect();
        let want = ["colors.spec_probe", "theme.terminal.spec_probe"];
        assert_eq!(unread, want.map(|key| format!("mios-xbox: {key}")));

        set(&mut merged, "windows.xbox.source.language_ref", "no.such");
        let (report, bad) = grade(&merged);
        assert!(report["images"].get(TRACED).is_none());
        let broken = "mios-xbox: its pipeline does not render from this SSOT (";
        assert!(
            bad.len() == 1 && bad[0].starts_with(broken) && bad[0].contains("uup_lang"),
            "{bad:?}"
        );
    }
}
