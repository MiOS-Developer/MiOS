// AI-hint: Tests of the one core image: [profiles] puts each package section and build phase in one image, every devcontainer runs the core image, and an image records and proves the profile it was built as.
// AI-related: usr/share/mios/mios.toml, Containerfile, .devcontainer/Containerfile, automation/88-finalize.sh, automation/99-postcheck.sh, automation/lib/common.sh, tests/bake-smoke.sh
use super::{
    formats::{both_ways, strings},
    machines::in_order,
};
use crate::support::*;
use regex::Regex;
use serde_json::Value as Json;
use std::{collections::BTreeMap, fs};
use toml::{Table, Value};

const FULL: &str = "full";
const CORE: &str = "core";

fn at<'a>(from: &'a Value, path: &str) -> Option<&'a Value> {
    path.split('.').try_fold(from, |value, key| value.get(key))
}
fn names<'a>(from: &'a Value, path: &str) -> Vec<&'a str> {
    at(from, path).map(strings).unwrap_or_default()
}
fn word<'a>(from: &'a Value, path: &str) -> &'a str {
    at(from, path).and_then(Value::as_str).unwrap_or_default()
}
/// The tables below `path`.
fn tables<'a>(from: &'a Value, path: &str) -> Vec<(&'a str, &'a Value)> {
    let table = at(from, path).and_then(Value::as_table);
    let all = table.into_iter().flatten().filter(|(_, v)| v.is_table());
    all.map(|(name, value)| (name.as_str(), value)).collect()
}

/// Each way the full image stops being the core image plus the declared additions.
fn image_faults(all: &Value) -> Vec<String> {
    let mut out = Vec::new();
    let profiles = tables(all, "profiles");
    let floor = |p: &Value| p.get("floor").and_then(Value::as_bool) == Some(true);
    let floors = profiles.iter().filter(|(_, p)| floor(p)).map(|(n, _)| *n);
    if floors.collect::<Vec<_>>() != [CORE] || word(all, "profiles.default") != FULL {
        return vec!["core must be the one floor and full the default".into()];
    }
    let adds = format!("profiles.{FULL}.adds");
    let kinds = names(all, &format!("{adds}.kinds"));
    if kinds.is_empty() {
        out.push("no declared kind of addition".into());
    }
    for (name, _) in tables(all, &adds) {
        if !kinds.contains(&name) {
            out.push(format!("{name} is not a declared kind of addition"));
        }
    }
    let sections = tables(all, "packages").into_iter().map(|(name, _)| name);
    let phases = at(all, "build.phases.list").and_then(Value::as_array);
    let phases = phases.into_iter().flatten().map(|p| word(p, "name"));
    for (what, key, known, outside) in [
        (
            "sections",
            "package_sections",
            sections.collect::<Vec<_>>(),
            &["extras_sections", "non_image_sections"][..],
        ),
        ("phases", "phases", phases.collect(), &["extras_phases"]),
    ] {
        let mut owners: BTreeMap<&str, Vec<String>> = BTreeMap::new();
        let selected = names(all, &format!("profiles.{FULL}.{key}"));
        let mut added = Vec::new();
        let mut own = |path: String| {
            if at(all, &path).is_none() {
                out.push(format!("[{path}] is missing"));
            }
            for name in names(all, &path) {
                owners.entry(name).or_default().push(path.clone());
            }
            names(all, &path)
        };
        own(format!("profiles.{CORE}.{key}"));
        for kind in &kinds {
            added.extend(own(format!("{adds}.{kind}.{what}")));
        }
        for list in outside {
            own(format!("profiles.{list}"));
        }
        for name in selected.iter().filter(|name| !added.contains(name)) {
            out.push(format!("full selects {name}, no declared addition"));
        }
        for name in added.iter().filter(|name| !selected.contains(name)) {
            out.push(format!("full would be built without {name}"));
        }
        for (name, lists) in &owners {
            if !known.contains(name) {
                out.push(format!("{name} is no known name of {what}"));
            }
            if lists.len() > 1 {
                out.push(format!("{name} is claimed more than once: {lists:?}"));
            }
        }
        for name in known.iter().filter(|name| !owners.contains_key(*name)) {
            out.push(format!("{name} is in no group"));
        }
    }
    let core = names(all, &format!("profiles.{CORE}.package_sections"));
    for name in &core {
        for needed in names(all, &format!("packages.{name}.requires_sections")) {
            if !core.contains(&needed) {
                out.push(format!("core's {name} needs {needed}, which core lacks"));
            }
        }
    }
    for (name, profile) in &profiles {
        if profile.get("all").is_some() {
            out.push(format!("{name}: no image is everything"));
        }
        let selects = |key: &&str| !names(profile, key).is_empty();
        let selects = ["package_sections", "phases", "targets"]
            .iter()
            .any(selects);
        let extends = names(profile, "extends");
        if *name != CORE && (extends != [CORE] || *name != FULL && selects) {
            out.push(format!("{name} must only extend core"));
        }
    }
    let targets = |name: &str| names(all, &format!("profiles.{name}.targets"));
    for target in targets(FULL) {
        if targets(CORE).contains(&target) {
            out.push(format!("{target} is a target of both images"));
        }
    }
    for (name, image) in tables(all, "build.images") {
        if at(image, "build_args.MIOS_IMAGE_REF").is_some() && !targets(CORE).contains(&name) {
            out.push(format!("{name} must be a target of core"));
        }
    }
    let baked = names(all, "build.bake.core");
    for image in names(all, &format!("profiles.{CORE}.bake_images")) {
        if !baked.contains(&image) {
            out.push(format!("nothing builds or pulls {image} for core"));
        }
    }
    if names(all, "build.toolchain.profiles") != [CORE] {
        out.push("the toolchain belongs to core alone".into());
    }
    for (name, _) in tables(all, "testing.smoke_components.profiles") {
        if !profiles.iter().any(|(profile, _)| *profile == name) {
            out.push(format!("smoke_components names the unknown profile {name}"));
        }
    }
    out
}

const RECIPE: &str = ".devcontainer/Containerfile";
/// The devcontainer files: those that build on an image, and those that run one unchanged.
fn surfaces(all: &Value) -> [Vec<&str>; 2] {
    let mut built = names(all, "dotfiles.vscode.client_portable_surfaces");
    built.retain(|path| path.ends_with("/devcontainer.json"));
    [built, names(all, "dotfiles.devcontainer.image_surfaces")]
}

/// Each way a devcontainer stops running the core image that the settings name; `read` gives a file's text.
fn surface_faults(all: &Value, read: &dyn Fn(&str) -> String) -> Vec<String> {
    let mut out = Vec::new();
    let (key, local) = (
        word(all, "ide.base_ref_key"),
        word(all, "ide.base_local_key"),
    );
    let (core, name) = (word(all, key), word(all, "image.name"));
    if core.is_empty() || word(all, local).is_empty() {
        return vec!["the core image has no name".into()];
    }
    if core == word(all, "image.ref") || !core.starts_with(&format!("{name}:")) {
        out.push(format!("{core} must be a tag of {name} that only core has"));
    }
    let arg = "build.images.devcontainer.build_args.MIOS_IMAGE_REF";
    if word(all, "dotfiles.devcontainer.image_key") != key || word(all, arg) != local {
        out.push("a devcontainer setting names another image".into());
    }
    assert_eq!(word(all, "build.images.devcontainer.containerfile"), RECIPE);
    let recipe = read(RECIPE);
    let lines = recipe.lines().map(str::trim);
    let lines: Vec<&str> = lines
        .filter(|l| !l.is_empty() && !l.starts_with('#'))
        .collect();
    let starting = |with: &str| -> Vec<&str> {
        let found = lines.iter().filter(|line| line.starts_with(with));
        found.copied().collect()
    };
    if starting("FROM") != ["FROM ${MIOS_IMAGE_REF}"]
        || starting("ARG MIOS_IMAGE_REF") != ["ARG MIOS_IMAGE_REF"]
    {
        out.push(format!("{RECIPE} must take its one base from the caller"));
    }
    if lines
        .iter()
        .any(|line| line.contains("@sha256:") || line.contains(name))
    {
        out.push(format!("{RECIPE} names an image itself"));
    }
    let [built, image] = surfaces(all);
    assert!(!built.is_empty() && !image.is_empty());
    for (paths, base, other) in [
        (built, "/build/args/MIOS_IMAGE_REF", "image"),
        (image, "/image", "build"),
    ] {
        for path in paths {
            let file: Json = serde_json::from_str(&read(path)).unwrap_or_default();
            if file.pointer(base).and_then(Json::as_str) != Some(core) || file.get(other).is_some()
            {
                out.push(format!("{path} does not run the core image alone"));
            }
        }
    }
    out
}

/// What the plant changes: takes the list at a path, as text.
fn list<'a>(all: &'a mut Value, path: &str) -> &'a mut Vec<Value> {
    let found = path.split('.').fold(all, |value, key| &mut value[key]);
    found.as_array_mut().unwrap()
}

fn one_core() -> Check {
    let all = Value::Table(settings().clone());
    let found = image_faults(&all);
    assert!(found.is_empty(), "{}", found.join("\n"));
    type Plant = (&'static str, fn(&mut Value));
    let plants: [Plant; 14] = [
        ("full selects ai, no declared addition", |all| {
            list(all, "profiles.core.package_sections").retain(|name| name.as_str() != Some("ai"));
            list(all, "profiles.full.package_sections").push("ai".into());
        }),
        ("planted is not a declared kind of addition", |all| {
            all["profiles"]["full"]["adds"]
                .as_table_mut()
                .unwrap()
                .insert("planted".into(), Table::new().into());
        }),
        ("ai is in no group", |all| {
            list(all, "profiles.core.package_sections").retain(|name| name.as_str() != Some("ai"));
        }),
        ("full selects gnome, no declared addition", |all| {
            list(all, "profiles.full.package_sections").push("gnome".into());
        }),
        ("ai is claimed more than once", |all| {
            list(all, "profiles.full.adds.apps.sections").push("ai".into());
        }),
        ("planted is no known name of phases", |all| {
            list(all, "profiles.core.phases").push("planted".into());
        }),
        ("full: no image is everything", |all| {
            all["profiles"]["full"]
                .as_table_mut()
                .unwrap()
                .insert("all".into(), true.into());
        }),
        ("full would be built without", |all| {
            list(all, "profiles.full.phases").pop();
        }),
        ("nothing builds or pulls registry.invalid/planted", |all| {
            list(all, "profiles.core.bake_images").push("registry.invalid/planted".into());
        }),
        ("planted must only extend core", |all| {
            let alias: Table = "extends = ['core']\npackage_sections = ['ai']"
                .parse()
                .unwrap();
            all["profiles"]
                .as_table_mut()
                .unwrap()
                .insert("planted".into(), alias.into());
        }),
        ("full must only extend core", |all| {
            list(all, "profiles.full.extends").clear();
        }),
        ("oci is a target of both images", |all| {
            list(all, "profiles.core.targets").push("oci".into());
        }),
        ("devcontainer must be a target of core", |all| {
            list(all, "profiles.core.targets").retain(|name| name.as_str() != Some("devcontainer"));
        }),
        ("the toolchain belongs to core alone", |all| {
            list(all, "build.toolchain.profiles").push(FULL.into());
        }),
    ];
    for (why, plant) in plants {
        let mut planted = all.clone();
        plant(&mut planted);
        has(&image_faults(&planted).join("\n"), &[why])?;
    }
    let mut needy = all;
    let ai = needy["packages"]["ai"].as_table_mut().unwrap();
    ai.insert("requires_sections".into(), vec!["hyprland"].into());
    has(
        &image_faults(&needy).join("\n"),
        &["core's ai needs hyprland"],
    )
}

fn devcontainers() -> Check {
    let all = Value::Table(settings().clone());
    let found = surface_faults(&all, &|path| text(path).into());
    assert!(found.is_empty(), "{}", found.join("\n"));
    let [built, image] = surfaces(&all);
    let (core, full) = (word(&all, "image.core_ref"), word(&all, "image.ref"));
    let pinned = format!(
        "{}-base@sha256:{}",
        word(&all, "image.name"),
        "0".repeat(64)
    );
    for (file, from, to, why) in [
        (built[0], core, full, "does not run the core image alone"),
        (image[0], core, &pinned, "does not run the core image alone"),
        (
            RECIPE,
            "ARG MIOS_IMAGE_REF",
            &format!("ARG MIOS_IMAGE_REF={full}"),
            "must take its one base from the caller",
        ),
        (
            RECIPE,
            "FROM ${MIOS_IMAGE_REF}",
            &format!("FROM {core}"),
            "names an image itself",
        ),
    ] {
        let changed = text(file).replace(from, to);
        assert_ne!(changed, text(file), "{file}");
        let read = |path: &str| {
            if path == file {
                changed.clone()
            } else {
                text(path).into()
            }
        };
        has(
            &surface_faults(&all, &read).join("\n"),
            &[&format!("{file} {why}")],
        )?;
    }
    Ok(())
}

const SERVICES: [&str; 6] = [
    "agent-pipe",
    "prefilter",
    "arbiter",
    "mcp",
    "opencode-gateway",
    "daemon-agent",
];
/// Each service of the shared image that could not start from it.
fn service_faults(images: &Value) -> Vec<String> {
    let mut out = Vec::new();
    let services = tables(images, "services");
    for name in SERVICES {
        if !services.iter().any(|(own, _)| *own == name) {
            out.push(format!("{name}: no image"));
        }
    }
    let mut required = names(images, "required_services");
    required.sort_unstable();
    let mut wanted = SERVICES;
    wanted.sort_unstable();
    if required != wanted {
        out.push("unexpected required services".into());
    }
    let image = word(images, "image");
    let (registry, tag) = (word(images, "registry"), word(images, "tag"));
    if !image.starts_with(&format!("{registry}/")) || !image.ends_with(&format!(":{tag}")) {
        out.push("no shared image".into());
    }
    let units = files(r"^usr/lib/systemd/system/[^/]+$");
    for (name, service) in services {
        let own = at(service, "image").map_or(image, |_| word(service, "image"));
        if own != image {
            out.push(format!("{name}: another image"));
        }
        if setting(&["ports"]).get(word(service, "port_key")).is_none() {
            out.push(format!("{name}: no such port"));
        }
        let unit = format!("usr/lib/systemd/system/{}", word(service, "unit"));
        if !units.contains(&unit.as_str()) {
            out.push(format!("{name}: no such unit"));
        }
        if names(service, "exec").is_empty() {
            out.push(format!("{name}: no command"));
        }
    }
    out
}

/// Runs a function of a script that only defines its functions when it is read.
fn function(script: &str, call: &str, args: &[&str]) -> Run {
    let code = format!("source \"{script}\"\n{call} \"$@\"");
    run("bash").args(["-c", &code, "_"]).args(args)
}

/// tests/bake-smoke.sh, with a podman that answers as the variables in `odd` say, and the calls it got.
fn smoke(args: &str, odd: &str) -> Result<(Done, String), Box<dyn std::error::Error>> {
    const PODMAN: &str = r#"#!/bin/sh
echo "$*" >> "$DIR/calls"
case "$*" in
    "image inspect"*) echo "${INSPECT:-PATH=/usr/bin}" ;;
    *"mios-gate image-equivalence"*) echo "${GATE-{\"status\":\"clean\"\}}"; exit "${GATE_CODE:-0}" ;;
    *mios-gate-probe*) [ -n "$IN_IMAGE" ] && echo "$IN_IMAGE" ;;
    *SMOKE_RUN_PASS*) [ -z "$BROKEN" ] && echo SMOKE_RUN_PASS ;;
    *MIOS_PROFILES_DEFAULT*) echo "${RECORDED-core}" ;;
esac
"#;
    let dir = tempfile::tempdir()?;
    stand_in(dir.path(), "podman", PODMAN);
    stand_in(dir.path(), "sudo", "#!/bin/sh\nexec \"$@\"\n");
    let gate = stand_in(dir.path(), "host-gate", "#!/bin/sh\n");
    let code = format!(
        "export BAKE_SMOKE_GATE_BIN=$GATE_HERE\n{odd}\nexec bash tests/bake-smoke.sh {args}"
    );
    let run = run("bash").args(["-c", &code]).path_first(dir.path());
    let done = run.env("DIR", dir.path()).env("GATE_HERE", gate).done()?;
    let calls = fs::read_to_string(dir.path().join("calls"))?;
    Ok((done, calls))
}

/// Exit code | arguments | what is odd | what is said | what podman is asked, or never with "no"
const SMOKES: &str = r#"
0 | img:test full | | PASS: image-equivalence clean for profile full | :/run/mios-gate:ro & :/run/mios.toml:ro & --profile full & --format json
0 | img:test | | PASS: image-equivalence clean for profile core | --profile core & SMOKE_RUN_PASS
0 | img core | unset BAKE_SMOKE_GATE_BIN; export BAKE_SMOKE_GATE_SEARCH=/none IN_IMAGE=/usr/bin/mios-gate | PASS | img /usr/bin/mios-gate image-equivalence & no /run/mios-gate
0 | img cloud | | PASS | --profile core
1 | img core | export GATE='{"status":"violations"}' GATE_CODE=1 | exited 1 (status=violations) |
2 | img zz | export GATE='{"status":"could_not_run"}' GATE_CODE=2 | exited 2 (status=could_not_run) | --profile zz
2 | img core | export GATE='{"status":"violations"}' | expected 'clean' |
2 | img core | export GATE=not-json | expected 'clean' |
1 | img core | export INSPECT=SOURCE_DATE_EPOCH=1700000000 | SOURCE_DATE_EPOCH | no mios-gate
2 | img core | export BAKE_SMOKE_GATE_BIN=/none | mios-gate binary not found |
2 | img core | unset BAKE_SMOKE_GATE_BIN; export BAKE_SMOKE_GATE_SEARCH=/none | mios-gate binary not found |
1 | img core | export BROKEN=1 | runtime probes |
2 | img | export RECORDED= | MIOS_PROFILES_DEFAULT not recorded |
"#;

/// The repo paths that the Rust stage of a recipe copies in, each to the same place under /build.
fn rust_stage_sources(recipe: &str) -> Vec<&str> {
    let lines = recipe
        .lines()
        .skip_while(|l| !(l.starts_with("FROM ") && l.ends_with(" AS rust-builder")))
        .skip(1)
        .take_while(|l| !l.starts_with("FROM "));
    let copied = lines.filter_map(|l| l.strip_prefix("COPY ")?.split_once(" /build/"));
    copied
        .map(|(from, to)| {
            assert_eq!(from, to, "copied to another place than the repo's");
            from
        })
        .collect()
}

/// Every file outside its crate's tests that a Rust program takes in when it is compiled: (source, file).
fn embedded() -> Result<Vec<(&'static str, String)>, Box<dyn std::error::Error>> {
    // The test module at the end of a file, and any other item only for tests to the line that ends it.
    let tests = Regex::new(
        r"(?ms)^#\[cfg\(test\)\]\n(?:(?:#\[[^\n]*\n)*(?:pub\S* )?mod \w+ \{.*|.*?^(?:\}|[^\s#/][^\n]*;)$)",
    )?;
    let embed = Regex::new(
        r#"include_(?:str|bytes)!\(\s*(concat!\(\s*env!\("CARGO_MANIFEST_DIR"\),\s*)?"([^"]+)""#,
    )?;
    let mut found = Vec::new();
    for source in files(r"^(src/mios-rs|tools/native)/.*\.rs$") {
        if ["/tests/", "/benches/", "/examples/"]
            .iter()
            .any(|part| source.contains(part))
        {
            continue;
        }
        let shipped = tests.replace_all(text(source), "");
        for embed in embed.captures_iter(&shipped) {
            // Both forms name the file from a folder of the crate.
            let crate_root = embed.get(1).is_some();
            let folder = if crate_root {
                source.split("/src/").next()
            } else {
                source.rsplit_once('/').map(|at| at.0)
            };
            let mut path: Vec<_> = folder.unwrap().split('/').collect();
            for part in embed[2].split('/') {
                match part {
                    "" | "." => {}
                    ".." => drop(path.pop()),
                    part => path.push(part),
                }
            }
            found.push((source, path.join("/")));
        }
    }
    Ok(found)
}

fn embeds_are_copied() -> Check {
    let missing = |recipe: &str, embedded: &[(&str, String)]| -> Vec<String> {
        let sources = rust_stage_sources(recipe);
        let copied = |file: &str| {
            let mut inside = sources.iter().filter_map(|from| file.strip_prefix(from));
            inside.any(|rest| rest.is_empty() || rest.starts_with('/'))
        };
        let missing = embedded.iter().filter(|(_, file)| !copied(file));
        missing.map(|(by, file)| format!("{file} ({by})")).collect()
    };
    let (recipe, all) = (text("Containerfile"), embedded()?);
    assert_eq!(
        missing(recipe, &all),
        Vec::<String>::new(),
        "the Rust stage lacks these"
    );
    // The scan sees the files whose missing COPY once stopped every build, and a stage without one is refused.
    for file in [
        "usr/share/mios/templates/k3s-manifest",
        "usr/share/mios/pki/mios-local-fleet-rpm.asc",
        "usr/share/mios/reference/alias-derivation.tsv",
        "usr/share/mios/mios.toml",
    ] {
        let lines = recipe
            .lines()
            .filter(|l| !(l.starts_with("COPY") && l.contains(file)));
        let without = lines.collect::<Vec<_>>().join("\n");
        let lacks = missing(&without, &all);
        assert!(
            !lacks.is_empty() && lacks.iter().all(|l| l.starts_with(file)),
            "{file}: {lacks:?}"
        );
    }
    // A folder covers what is in it, and no folder whose name only begins the same.
    let of = |file: &str| [("a.rs", file.to_owned())];
    assert!(missing(recipe, &of("tools/native/x/y.txt")).is_empty());
    assert_eq!(missing(recipe, &of("tools/nativex/y.txt")).len(), 1);
    Ok(())
}

pub const CASES: &[Case] = &[
    ("full is core plus the declared additions", one_core),
    ("every devcontainer runs the core image", devcontainers),
    ("the shared image can start all six services", || {
        let images = setting(&["k3s", "venv_images"]);
        assert_eq!(word(images, "check_path"), "/v1/models");
        both_ways(
            images,
            service_faults,
            &[
                (&["services", "mcp"], None, "mcp: no image"),
                (
                    &["services", "arbiter", "port_key"],
                    Some("nope".into()),
                    "arbiter: no such port",
                ),
                (
                    &["services", "mcp", "unit"],
                    Some("nope.service".into()),
                    "mcp: no such unit",
                ),
                (&["services", "mcp", "exec"], None, "mcp: no command"),
                (
                    &["services", "mcp", "image"],
                    Some("other".into()),
                    "mcp: another image",
                ),
                (&["required_services"], None, "unexpected required services"),
                (&["tag"], Some("other".into()), "no shared image"),
            ],
        )
    }),
    (
        "the shared image check knows the programs the core image carries",
        || {
            let check = |root: &str| miosd("mios-venv-images").args(["check", "--root", root]);
            has(&check(".").ok()?, &["check OK: 5 service(s), one image"])?;
            // The same two places under a name that no [build.native.categories] table has.
            let known = "/usr/libexec/mios/mios-agent-relay";
            let copy = tree(&[
                "usr/share/mios/mios.toml",
                "usr/share/mios/k3s/venv-services/Containerfile",
                "usr/lib/mios/opencode-gateway/server.py",
                "usr/libexec/mios/mios-policy-arbiter",
                "usr/libexec/mios/mios-mcp-server",
                "usr/libexec/mios/mios-model-router",
            ]);
            let root = copy.path().to_str().unwrap();
            let settings =
                text("usr/share/mios/mios.toml").replace(known, "/usr/libexec/mios/negprobe");
            write(&copy.path().join("usr/share/mios/mios.toml"), &settings);
            let done = check(root).done()?;
            assert_ne!(done.code, 0);
            has(
                &done.err,
                &["missing or non-executable source runtime command /usr/libexec/mios/negprobe"],
            )
        },
    ),
    (
        "the Rust stage gets every file the programs embed",
        embeds_are_copied,
    ),
    ("the image build picks its Rust target by the host", || {
        let recipe = text("Containerfile").replace("\\\n", " ");
        let phase = "bash /build/automation/55-native-build.sh";
        let line = recipe
            .lines()
            .find(|l| l.starts_with("RUN ") && l.contains(phase));
        let line =
            Regex::new(r"^RUN\s+(?:--mount=\S+\s+)*")?.replace(line.ok_or("no such RUN")?, "");
        let steps = line.split(phase).next().unwrap();
        let stubs = r#"rustc() { [ "$1" = -vV ] || return 2; printf '%s\n' "$VERSION"; return "$STATUS"; }
rustup() { echo "rustup $*"; }
cargo() { echo "cargo $*"; }
bash() { echo "phase $* $MIOS_NATIVE_BOOTSTRAP_TARGET $MIOS_NATIVE_INSTALL_ROOT"; }
"#;
        let probe = |version: &str, status: &str| {
            let run = run("sh").args(["-uc", &format!("{stubs}{steps}{phase}")]);
            run.env("VERSION", version).env("STATUS", status)
        };
        for (arch, target) in setting(&["build", "native", "linux", "targets"])
            .as_table()
            .unwrap()
        {
            let target = target.as_str().unwrap();
            for libc in ["gnu", "musl"] {
                let version = format!("rustc 1\nhost: {arch}-unknown-linux-{libc}\nrelease: 1");
                let fetch = |place: &str, graph: &str| {
                    format!("cargo fetch --locked --target {graph} --manifest-path /build/{place}/Cargo.toml")
                };
                let wanted = [
                    format!("rustup target add {target}"),
                    fetch("src/mios-rs", "host-tuple"),
                    fetch("src/mios-rs", target),
                    fetch("tools/native", "host-tuple"),
                    fetch("tools/native", target),
                    "cargo install --locked cargo-auditable".into(),
                    format!("phase /build/automation/55-native-build.sh {target} /out"),
                ];
                assert_eq!(
                    probe(&version, "0").ok()?.lines().collect::<Vec<_>>(),
                    wanted
                );
            }
        }
        // A broken compiler or a host nobody builds for stops before anything is downloaded.
        for (version, status) in [
            ("host: aarch64-unknown-linux-gnu", "1"),
            ("no host", "0"),
            ("host: riscv64gc-unknown-linux-gnu", "0"),
            ("host: x86_64-pc-windows-msvc", "0"),
            (
                "host: aarch64-unknown-linux-gnu\nhost: x86_64-unknown-linux-gnu",
                "0",
            ),
        ] {
            let done = probe(version, status).done()?;
            assert!(done.code != 0 && done.out.is_empty(), "{version}: {done:?}");
        }
        Ok(())
    }),
    ("a phase runs its native program only if asked", || {
        let common = "automation/lib/common.sh";
        let named = function(common, "mios_native_phase_var", &["99-postcheck"]);
        assert_eq!(named.ok()?, "MIOS_NATIVE_99_POSTCHECK");
        // For all phases | for this phase | another phase asks | it runs
        for (all, own, phase, on) in [
            ("", "", "99-postcheck", false),
            ("1", "", "99-postcheck", true),
            ("1", "0", "99-postcheck", false),
            ("1", "0", "34-render-quadlets", true),
            ("0", "1", "99-postcheck", true),
            ("0", "1", "34-render-quadlets", false),
            ("1", "", "", false),
        ] {
            let asked = function(common, "mios_native_enabled", &[phase]);
            let asked = asked
                .env("MIOS_NATIVE", all)
                .env("MIOS_NATIVE_99_POSTCHECK", own);
            assert_eq!(asked.done()?.code == 0, on, "{all}, {own}, {phase:?}");
        }
        let start = |program: &str| {
            let args = ["99-postcheck", program, "a", "b c"];
            function(common, "mios_native_exec", &args)
                .env("MIOS_NATIVE", "1")
                .done()
        };
        let dir = tempfile::tempdir()?;
        let program = stand_in(dir.path(), "native", "#!/bin/sh\necho \"native:$#:$*\"\n");
        assert_eq!(start(program.to_str().unwrap())?.out, "native:2:a b c\n");
        assert_eq!(start("/none")?.code, 127);
        Ok(())
    }),
    ("an image records the profile it was built as", || {
        let source = text("automation/88-finalize.sh");
        has(
            source,
            &[
                "MIOS_PROFILES_DEFAULT=${_resolved_profile}",
                "mios_finalize_record_profile \"$OSR\" \"$_resolved_profile\"",
            ],
        )?;
        // The program that finishes os-release knows no such option.
        lacks(source, &["--profile"])?;
        let dir = tempfile::tempdir()?;
        let file = dir.path().join("os-release");
        let record = |file: &std::path::Path, profile: &str| {
            let args = [file.to_str().unwrap(), profile];
            function(
                "automation/88-finalize.sh",
                "mios_finalize_record_profile",
                &args,
            )
        };
        write(&file, "ID=mios\nVERSION=\"1\"\n");
        for profile in ["core", "full"] {
            record(&file, profile).ok()?;
            let wanted = format!("ID=mios\nVERSION=\"1\"\nMIOS_PROFILES_DEFAULT={profile}\n");
            assert_eq!(fs::read_to_string(&file)?, wanted);
        }
        let before = fs::read_to_string(&file)?;
        record(&file, "full|x").refused("invalid profile name")?;
        assert_eq!(fs::read_to_string(&file)?, before);
        record(&dir.path().join("absent"), CORE).refused("is missing")?;
        Ok(())
    }),
    ("the last build step proves the recorded profile", || {
        const POSTCHECK: &str = "automation/99-postcheck.sh";
        let call = Regex::new(r"(?m)^mios_postcheck_image_equivalence /$")?;
        let source = text(POSTCHECK);
        assert_eq!(call.find_iter(source).count(), 1);
        in_order(
            source,
            &[
                "mios_postcheck_image_equivalence() {",
                "[[ \"${BASH_SOURCE[0]}\" == \"$0\" ]] || return 0",
                "\nmios_postcheck_image_equivalence /\n",
            ],
        )?;
        let dir = tempfile::tempdir()?;
        let root = dir.path().join("root");
        let gate = "#!/bin/sh\necho \"called: $*\"\nexit \"${CODE:-0}\"\n";
        let gate = stand_in(dir.path(), "gate", gate);
        let root = root.to_str().unwrap();
        let check = || {
            let run = function(POSTCHECK, "mios_postcheck_image_equivalence", &[root]);
            run.env("POSTCHECK_GATE_BIN", &gate)
        };
        for (file, content, profile) in [
            (
                "version",
                "MIOS_VERSION=0.3.1\nMIOS_PROFILES_DEFAULT=core\n",
                CORE,
            ),
            (
                "../os-release",
                "ID=mios\nMIOS_PROFILES_DEFAULT=\"full\"\n",
                FULL,
            ),
        ] {
            let file = dir.path().join("root/usr/lib/mios").join(file);
            fs::create_dir_all(dir.path().join("root/usr/lib/mios"))?;
            write(&file, content);
            let wanted = format!(
                "called: image-equivalence --root {root} --profile {profile} --allow-tree-only\n"
            );
            has(&check().ok()?, &[&wanted])?;
            check()
                .env("CODE", "1")
                .refused("Image equivalence gate failed")?;
            let absent = check().env("POSTCHECK_GATE_BIN", "/none");
            absent.refused("mios-gate binary is missing")?;
            fs::remove_file(file)?;
        }
        // The environment cannot stand in for the record.
        let run = check()
            .env("BUILD_PROFILE", CORE)
            .env("MIOS_PROFILES_DEFAULT", FULL);
        run.refused("MIOS_PROFILES_DEFAULT is not recorded")?;
        Ok(())
    }),
    ("the smoke test proves the image's profile", || {
        for row in SMOKES.lines().filter(|row| !row.is_empty()) {
            let [code, args, odd, says, asks] =
                row.split('|').map(str::trim).collect::<Vec<_>>()[..]
            else {
                panic!("{row}");
            };
            let (done, calls) = smoke(args, odd)?;
            assert_eq!(done.code.to_string(), code, "{row}: {done:?}");
            has(&(done.out + &done.err), &[says])?;
            for ask in asks.split(" & ") {
                match ask.strip_prefix("no ") {
                    Some(never) => lacks(&calls, &[never])?,
                    None => has(&calls, &[ask])?,
                }
            }
        }
        Ok(())
    }),
];
