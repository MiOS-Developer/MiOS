// AI-hint: Tests that every reader of the layered mios.toml resolves the same values: mios-resolver, mios_toml.py, userenv.sh, the environment snapshot and the PowerShell globals.
// AI-related: src/mios-rs/mios-tests/src/support.rs, usr/lib/mios/mios_toml.py, usr/lib/mios/userenv.sh, tools/native/mios-resolver/src/lib.rs, tools/native/mios-gen/src/env_snapshot.rs, usr/share/mios/mios.toml
use crate::support::*;
use serde_json::{json, Value};
use std::{
    collections::{BTreeMap, BTreeSet},
    error::Error,
    fs,
    path::Path,
};
use toml::{Table, Value as Toml};

type Outcome<T> = Result<T, Box<dyn Error>>;
type Vars = BTreeMap<String, String>;

const VENDOR: &str = "usr/share/mios/mios.toml";
const VENDOR_D: &str = "usr/lib/mios/mios.d";
const HOST: &str = "etc/mios/mios.toml";
const HOST_D: &str = "etc/mios/mios.d";
const USER: &str = "home/.config/mios/mios.toml";
const USER_D: &str = "home/.config/mios/mios.d";
const USERENV: &str = "usr/lib/mios/userenv.sh";

fn parsed(text: &str) -> Table {
    text.parse().unwrap_or_else(|e| panic!("{text}: {e}"))
}

/// One layered set of settings files, in the order they must apply; a decoy is a file that is no layer.
#[derive(Clone, Default)]
struct Layers {
    files: Vec<(String, Table)>,
    decoys: Vec<String>,
    env: Vec<(&'static str, &'static str)>,
}
impl Layers {
    fn of(files: &[(&str, &str)]) -> Layers {
        let files = files.iter();
        Layers {
            files: files
                .map(|(at, text)| (at.to_string(), parsed(text)))
                .collect(),
            ..Layers::default()
        }
    }
    /// What the layers must merge to: a later one wins, tables merge, an empty text never hides a value.
    fn merged(&self) -> Table {
        fn merge(into: &mut Table, from: &Table) {
            for (key, value) in from {
                match (into.get_mut(key), value) {
                    (Some(Toml::Table(old)), Toml::Table(new)) => merge(old, new),
                    (Some(old), Toml::String(new))
                        if new.is_empty() && old.as_str() != Some("") => {}
                    _ => drop(into.insert(key.clone(), value.clone())),
                }
            }
        }
        let mut all = Table::new();
        for (_, table) in &self.files {
            merge(&mut all, table);
        }
        all
    }
    fn on_disk(&self) -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        for (path, table) in &self.files {
            write(&dir.path().join(path), &toml::to_string(table).unwrap());
        }
        for path in &self.decoys {
            write(&dir.path().join(path), "[alpha]\nk1 = 'decoy'\n");
        }
        resolver_in(dir.path());
        dir
    }
    /// The settings paths of these files, and nothing of this machine.
    fn env(&self, dir: &Path) -> Vars {
        let at = |path: &str| dir.join(path).display().to_string();
        let mut env: Vars = [
            ("MIOS_VENDOR_TOML", at(VENDOR)),
            ("MIOS_VENDOR_TOML_D", at(VENDOR_D)),
            ("MIOS_HOST_TOML", at(HOST)),
            ("MIOS_HOST_TOML_D", at(HOST_D)),
            ("HOME", at("home")),
            ("XDG_CONFIG_HOME", at("home/.config")),
            ("PATH", format!("{}:/usr/bin:/bin", at("bin"))),
        ]
        .map(|(name, value)| (name.into(), value))
        .into();
        env.extend(self.env.iter().map(|(k, v)| (k.to_string(), v.to_string())));
        env
    }
}

/// Puts this checkout's mios-resolver in DIR/bin.
fn resolver_in(dir: &Path) {
    let tool = repo().join("tools/lib/native.sh");
    let script = format!("exec bash '{}' mios-resolver \"$@\"", tool.display());
    let script = format!("#!/bin/sh\n{script}\n");
    stand_in(&dir.join("bin"), "mios-resolver", &script);
}

/// mios_toml.py from the first folder that has it, over many sets of layers in one process.
const PYTHON: &str = r#"
import json, os, sys
sys.path[:0] = sys.argv[1:]
import mios_toml as m
out = []
for env in json.load(sys.stdin):
    os.environ.clear(); os.environ.update(env); m.clear_cache()
    merged = json.loads(json.dumps(m.load_merged(), default=str))
    one = {"merged": merged, "vendor": m.load_vendor(), "zoom": m.get("mons", "zoom_percent")}
    data = m.load_merged(); m.overlay_inputs(data)
    secret = m.secret_projection(data)[1]
    one["exports"] = {k: str(v) for k, v in m.emit_exports(data).items() if k not in secret}
    out.append(one)
print(json.dumps(out, default=str))
"#;
fn python(envs: &[Vars], libs: &[&Path]) -> Outcome<Vec<Value>> {
    let args = ["-B", "-c", PYTHON].iter().map(Path::new);
    let run = run("python3").args(args.chain(libs.iter().copied()));
    let out = run.input(&json!(envs).to_string()).limit(300).ok()?;
    Ok(serde_json::from_str(&out)?)
}
/// The same with mios_toml.py's own resolution, not the native one.
fn pure(mut env: Vars) -> Vars {
    env.insert("MIOS_RESOLVER_NATIVE".into(), "0".into());
    env
}
/// A command in exactly this settings environment.
fn within(run: Run, env: &Vars) -> Run {
    env.iter().fold(run, |run, (k, v)| run.env(k, v))
}
fn native_json(env: &Vars) -> Outcome<Value> {
    let mut env = env.clone();
    env.remove("PATH");
    let out = within(native("mios-resolver").args(["--emit=json"]), &env).ok()?;
    Ok(serde_json::from_str(&out)?)
}
/// The MIOS_* environment of a shell that sourced userenv.sh.
fn sourced(userenv: &str, env: &Vars) -> Outcome<Vars> {
    let run = run("bash").args(["-c", ". \"$1\" >/dev/null && env -0", "_", userenv]);
    let out = within(run, env).ok()?;
    let pairs = out.split('\0').filter_map(|pair| pair.split_once('='));
    Ok(variables(pairs.map(|(k, v)| (k.into(), v.into()))))
}
fn snapshot(root: &Path) -> Outcome<String> {
    let args = ["env-snapshot", "--root"].map(Path::new);
    native("mios-gen").args(args).args([root]).ok()
}
/// A snapshot's lines as variables, its two escapes undone.
fn unescaped(snapshot: &str) -> Vars {
    let pairs = snapshot.lines().filter_map(|line| line.split_once('='));
    let plain = pairs.map(|(name, value)| {
        let parts = value.split("\\\\").map(|part| part.replace("\\n", "\n"));
        (name.into(), parts.collect::<Vec<_>>().join("\\"))
    });
    variables(plain)
}
/// Drops what names the files read rather than a value in them; a shell strips carriage returns.
fn variables(pairs: impl Iterator<Item = (String, String)>) -> Vars {
    const INPUTS: &str = " MIOS_VENDOR_TOML MIOS_VENDOR_TOML_D MIOS_HOST_TOML MIOS_HOST_TOML_D MIOS_USER_TOML \
        MIOS_USER_TOML_D MIOS_ROOT MIOS_NATIVE_BIN_DIR MIOS_MIOSD_BIN MIOS_REPO_URL MIOS_REPO_ROOT MIOS_REPO_DIR \
        MIOS_RESOLVER_NATIVE MIOS_MIGRATION_USE_RUST_RESOLVER_SHELL MIOS_ENV_MIOS_MIGRATION_USE_RUST_RESOLVER_SHELL ";
    pairs
        .filter(|(k, _)| k.starts_with("MIOS_") && !INPUTS.contains(&format!(" {k} ")))
        .map(|(k, v)| (k, v.replace('\r', "")))
        .collect()
}
fn exports(reader: &Value) -> Vars {
    let all = reader.as_object().unwrap().iter();
    variables(all.map(|(k, v)| (k.clone(), v.as_str().unwrap().into())))
}

/// A merged tree's sections, as text.
fn sections(tree: &Value) -> Vars {
    let all = tree.as_object().unwrap().iter();
    all.map(|(k, v)| (k.clone(), v.to_string())).collect()
}
fn differences(what: &str, a: &Vars, b: &Vars) -> Vec<String> {
    let names: BTreeSet<_> = a.keys().chain(b.keys()).collect();
    let pairs = names.iter().map(|&name| (name, a.get(name), b.get(name)));
    let differ = pairs.filter(|(_, a, b)| a != b);
    differ
        .map(|(name, a, b)| format!("{what} {name}: {a:?} / {b:?}"))
        .collect()
}
fn agree(differ: &[String]) -> Check {
    match differ.len() {
        0 => Ok(()),
        n => Err(format!("{n} differ:\n{}", differ[..n.min(20)].join("\n")).into()),
    }
}

/// Where the readers disagree about a set of layers, given what mios_toml.py made of it.
fn compare(case: &Layers, dir: &Path, python: &Value) -> Outcome<Vec<String>> {
    let mut env = case.env(dir);
    let rule = sections(&serde_json::to_value(case.merged())?);
    let resolver = sections(&native_json(&env)?["merged"]);
    let mut shell = sourced(USERENV, &env)?;
    shell.remove("MIOS_PG_BIND_ADDR");
    let exports = exports(&python["exports"]);
    let mut found = differences("mios_toml.py", &rule, &sections(&python["merged"]));
    found.extend(differences("mios-resolver", &rule, &resolver));
    found.extend(differences("userenv.sh / mios_toml.py", &shell, &exports));
    // The snapshot reads the vendor files only: a deployed root's own /etc/mios must not reach it.
    if dir.join(VENDOR).is_file() {
        for tier in "MIOS_HOST_TOML MIOS_HOST_TOML_D HOME XDG_CONFIG_HOME".split(' ') {
            env.insert(tier.into(), "/nonexistent".into());
        }
        let (shell, native) = (sourced(USERENV, &env)?, unescaped(&snapshot(dir)?));
        found.extend(differences("userenv.sh / env-snapshot", &shell, &native));
    }
    Ok(found)
}
/// The same for many sets, with mios_toml.py taken from `lib`.
fn disagreements(cases: &[Layers], lib: &Path) -> Outcome<Vec<Vec<String>>> {
    let dirs: Vec<_> = cases.iter().map(Layers::on_disk).collect();
    let both = || cases.iter().zip(&dirs);
    let envs: Vec<_> = both()
        .map(|(case, dir)| pure(case.env(dir.path())))
        .collect();
    let read = python(&envs, &[lib])?;
    both()
        .zip(&read)
        .map(|((case, dir), read)| compare(case, dir.path(), read))
        .collect()
}
fn disagree(case: &Layers, lib: &Path) -> Outcome<Vec<String>> {
    Ok(disagreements(std::slice::from_ref(case), lib)?.remove(0))
}
/// The smallest set of layers, sections and keys whose readers still disagree.
fn shrunk(mut case: Layers, lib: &Path, rounds: usize) -> Outcome<Layers> {
    'round: for _ in 0..rounds {
        let mut smaller = Vec::new();
        for (i, (_, table)) in case.files.iter().enumerate() {
            let mut next = case.clone();
            next.files.remove(i);
            smaller.push(next);
            for (section, body) in table {
                let mut next = case.clone();
                next.files[i].1.remove(section);
                smaller.push(next);
                for key in body.as_table().into_iter().flat_map(Table::keys) {
                    let mut next = case.clone();
                    next.files[i].1[section].as_table_mut().unwrap().remove(key);
                    smaller.push(next);
                }
            }
        }
        for next in smaller {
            if !disagree(&next, lib)?.is_empty() {
                case = next;
                continue 'round;
            }
        }
        break;
    }
    Ok(case)
}

/// Repeatable random numbers (xorshift).
struct Random(u64);
impl Random {
    fn below(&mut self, n: usize) -> usize {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 >> 16) as usize % n
    }
    fn percent(&mut self, chance: usize) -> bool {
        self.below(100) < chance
    }
    fn of<'a, T>(&mut self, all: &'a [T]) -> &'a T {
        &all[self.below(all.len())]
    }
    fn value(&mut self, tag: &str) -> Toml {
        // Escapes, line ends, other scripts, references and shell syntax.
        const TEXTS: &str = "plain|back\\slash|two\nlines|cr\rhere|trailing\\|ümlaut ✓|😀 astral|${MIOS_ALPHA_K1:-dflt}/x|\
            ${MIOS_ALPHA_K2}|a=b=c|it's \"quoted\"|  spaced  |tab\there|$HOME|`echo no`|a,b|\\n";
        let texts: Vec<&str> = TEXTS.split('|').collect();
        match self.below(100) {
            0..20 => format!("{tag}-{}", self.below(100)).into(),
            20..45 => (*self.of(&texts)).into(),
            45..60 => "".into(),
            60..70 => (self.below(500) as i64).into(),
            70..74 => 0.into(),
            74..82 => self.percent(50).into(),
            82..90 => vec![format!("{tag}-l"); self.below(3)].into(),
            _ => parsed(&format!("leaf = '{tag}'\ndeep.x = 1")).into(),
        }
    }
    fn layer(&mut self, tag: &str) -> Table {
        // The last but one is malformed: every reader must take it the same way.
        const WALKS: &[&str] = &[
            "excluded_sections=['units','generation']\nmostly_dead_sections=['ai']\nemit_keep=['MIOS_AI_K1']",
            "emit_keep=['MIOS_AI_K2']",
            "emit_keep=[]",
            "excluded_sections=['beta']",
            "excluded_sections=[]",
            "excluded_sections='units'\nmostly_dead_sections=['ai',7,true]\nemit_keep=[['MIOS_AI_K1']]",
            "mostly_dead_sections=['ai','beta']\nemit_keep=['MIOS_BETA_K2']",
        ];
        const DATABASES: &[&str] = &[
            "pgvector.listen_loopback=false",
            "pgvector.listen_loopback='off'\npgvector.pass='own'",
            "pgvector={listen_loopback='no',pass='mios',default_passwords=['','mios']}\nnetwork.bind_all='0.0.0.0'",
            "pgvector={listen_loopback=false,offbox_require_password=false}\nnetwork.loopback='127.0.0.7'",
            "pgvector.listen_loopback='yes'\nnetwork.bind_all=''",
        ];
        let mut all = Table::new();
        if self.percent(30) {
            all.extend(parsed(self.of(DATABASES)));
        }
        for section in ["alpha", "beta", "ai", "units"] {
            if self.percent(60) {
                let mut body = Table::new();
                for key in ["k1", "k2", "k3"] {
                    if self.percent(60) {
                        body.insert(key.into(), self.value(tag));
                    }
                }
                if self.percent(30) {
                    let sub = Table::from_iter([("s1".into(), self.value(tag))]);
                    body.insert("sub".into(), sub.into());
                }
                all.insert(section.into(), body.into());
            }
        }
        if self.percent(40) {
            let vllm = format!(
                "gpu_util=0.{},v1_engine={}",
                self.below(1000),
                self.percent(50)
            );
            let vllm = format!("vllm={{{vllm},served_name='{}'}}", self.of(&["", "m"]));
            let ai = all.entry("ai").or_insert_with(|| Table::new().into());
            ai.as_table_mut().unwrap().extend(parsed(&vllm));
        }
        if self.percent(35) {
            let walk = format!("[generation.walk]\n{}", self.of(WALKS));
            all.extend(parsed(&walk));
        }
        all
    }
    fn layers(&mut self) -> Layers {
        let mut case = Layers::default();
        for (file, folder) in [(VENDOR, VENDOR_D), (HOST, HOST_D), (USER, USER_D)] {
            if self.percent(85) {
                case.files.push((file.into(), self.layer(file)));
            }
            // In the order they apply: by byte, so 10 before 9 and capitals before small letters.
            for name in ["00", "10-a", "50-z", "9-b", "99-last", "A", "_u", "a"] {
                if self.percent(25) {
                    let file = format!("{folder}/{name}.toml");
                    case.files.push((file, self.layer(name)));
                }
            }
            let decoys =
                ".hidden.toml .99-late.toml notes.txt x.toml.bak X.TOML folder.toml/in.toml";
            for name in decoys.split(' ') {
                if self.percent(20) {
                    case.decoys.push(format!("{folder}/{name}"));
                }
            }
        }
        case
    }
}
fn library() -> std::path::PathBuf {
    repo().join("usr/lib/mios")
}

const LISTED: &str = "install_phases btop messages";
/// Files that keep a copy of the settings' own list of sections left out of the environment.
fn walk_list_copies<'a>(files: impl Iterator<Item = (&'a str, &'a str)>) -> Vec<&'a str> {
    let constant =
        r"(?m)^\s*(pub const )?(EXCLUDED_SECTIONS|WALK_EMIT_KEEP|WALK_MOSTLY_DEAD)( =|:)";
    let constant = regex::Regex::new(constant).unwrap();
    let names: Vec<_> = LISTED
        .split(' ')
        .map(|name| format!("\"{name}\""))
        .collect();
    let listed = |line: &str| names.iter().all(|name| line.contains(name));
    let copy = |text: &str| constant.is_match(text) || text.lines().any(listed);
    let copies = files.filter(|(_, text)| copy(text));
    copies.map(|(path, _)| path).collect()
}

fn random_layers() -> Check {
    let knob = |name| {
        let knob = setting(&["drift", "resolver_parity", name]);
        knob.as_integer().unwrap() as usize
    };
    assert!(knob("cases") >= 100 && knob("shrink_rounds") > 0);
    let mut random = Random(knob("seed") as u64);
    let cases: Vec<_> = (0..knob("cases")).map(|_| random.layers()).collect();
    let found = disagreements(&cases, &library())?;
    let Some(i) = found.iter().position(|differ| !differ.is_empty()) else {
        return Ok(());
    };
    let least = shrunk(cases[i].clone(), &library(), knob("shrink_rounds"))?;
    let why = found[i].join("\n");
    Err(format!("case {i} shrinks to {:?}\n{why}", least.files).into())
}

fn planted_difference() -> Check {
    let table = "usr/share/mios/reference/alias-derivation.tsv";
    let old = tree(&["usr/lib/mios/mios_toml.py", table]);
    let lib = old.path().join("usr/lib/mios");
    let source = text("usr/lib/mios/mios_toml.py");
    let planted = source.replace("(\"MIOS_VLLM_{}\",)", "(\"MIOS_AI_VLLM_{}\",)");
    assert!(planted != source, "nothing was planted");
    write(&lib.join("mios_toml.py"), &planted);
    let user = "ai.vllm.gpu_util=0.5\nbeta.k3='z'";
    let case = Layers::of(&[(VENDOR, "alpha={k1='a',k2='b'}\nunits.k1=1"), (USER, user)]);
    agree(&disagree(&case, &library())?)?;
    has(&disagree(&case, &lib)?.join("\n"), &["MIOS_VLLM_GPU_UTIL"])?;
    let least = Layers::of(&[(USER, "ai.vllm.gpu_util=0.5")]);
    assert_eq!(shrunk(case, &lib, 50)?.files, least.files);
    Ok(())
}

fn real_settings() -> Check {
    let root = repo().canonicalize()?;
    let bin = tempfile::tempdir()?;
    resolver_in(bin.path());
    let env = |native: bool| {
        let mut env = Layers::default().env(bin.path());
        for (name, path) in [("VENDOR_TOML", VENDOR), ("VENDOR_TOML_D", VENDOR_D)] {
            env.insert(
                format!("MIOS_{name}"),
                root.join(path).display().to_string(),
            );
        }
        env.insert(
            "MIOS_MIGRATION_USE_RUST_RESOLVER_SHELL".into(),
            native.to_string(),
        );
        env
    };
    let whole = snapshot(&root)?;
    let lines: Vec<_> = whole.lines().collect();
    assert!(lines.len() > 1000 && lines.is_sorted());
    lacks(&whole, &[&root.display().to_string()])?;
    has(
        &whole,
        &["\nMIOS_IDENTITY_USERNAME=", "\nMIOS_PG_BIND_ADDR="],
    )?;
    let want = unescaped(&whole);
    agree(&differences(
        "native",
        &want,
        &sourced(USERENV, &env(true))?,
    ))?;
    // The image build sources this copy; without the native resolver it asks mios_toml.py.
    let python = sourced("tools/lib/userenv.sh", &pure(env(false)))?;
    agree(&differences("python", &want, &python))
}

fn left_out_sections() -> Check {
    let mut edited = settings().clone();
    let list = &mut edited["generation"]["walk"]["excluded_sections"];
    let list = list.as_array_mut().unwrap();
    list.retain(|name| name.as_str() != Some("containers"));
    for (table, exported) in [(settings().clone(), false), (edited, true)] {
        let mut case = Layers::default();
        case.files.push((VENDOR.into(), table));
        agree(&disagree(&case, &library())?)?;
        let dir = case.on_disk();
        let vars = sourced(USERENV, &case.env(dir.path()))?;
        let found = vars.keys().any(|name| name.starts_with("MIOS_CONTAINERS_"));
        assert_eq!(found, exported);
    }
    let sources = files(r"\.(py|rs|sh|ps1|psm1)$").into_iter();
    let sources = sources.filter(|path| repo().join(path).is_file());
    let copies = walk_list_copies(sources.map(|path| (path, text(path))));
    assert!(copies.is_empty(), "{copies:?}");
    let list = format!("x = [\"{}\"]", LISTED.replace(' ', "\", \""));
    let planted = [
        ("a", list.as_str()),
        ("b", "\n WALK_EMIT_KEEP = 1"),
        ("c", "\"btop\""),
    ];
    assert_eq!(walk_list_copies(planted.into_iter()), ["a", "b"]);
    Ok(())
}

/// Settings with old game names: `@` is the renamed word, `~` the old word where it is ordinary text.
const GAME: &str = r#"
label = "~"
@.state_directory = "mios/~"
rust.categories.@ = {binary="mios-@", scope=["tools/native/mios-~"], description="~"}
rust.categories.owners.lane = ["@", 7, "other"]
rust.categories.roles.apps = ["@"]
rust.categories.binaries = ["mios-@", "mios-~-extra"]
build.native.windows_shared = ["mios-@"]
build.native.categories.apps.binaries = ["mios-@"]
build.native.aliases.old = {binary="mios-@", command="mios-~"}
generation.walk.excluded_sections = ["units", "@"]
terminal.popups = {menu_width_source="@.popup_min_width", description="~.popup_min_width"}
terminal.custom.menu_width_source = "~.popup_min_width"
env.MIOS_TAMAGOTCHI = "untouched"
[keybindings.global.controller.nav.apps.mon]
exe = ["/usr/bin/mios-@", "/custom/mios-~", "usr/bin/mios-~"]
user_exe = ["/usr/bin/mios-~"]"#;

fn old_game_names() -> Check {
    let named = |word: &str| GAME.replace('~', "tamagotchi").replace('@', word);
    let (old, new) = (named("tamagotchi"), named("mons"));
    let vendor = (VENDOR, "mons={zoom_percent=100,renderer='ascii'}");
    let (host, user) = (
        (HOST, "tamagotchi.zoom_percent=125"),
        (USER, "mons.zoom_percent=150"),
    );
    let above = "tamagotchi={zoom_percent='',renderer='braille'}";
    let above = ("home/.config/mios/mios.d/10-old.toml", above);
    let first = ("usr/lib/mios/mios.d/10-old.toml", host.1);
    let second = ("usr/lib/mios/mios.d/20-new.toml", "mons.zoom_percent=175");
    let both = "tamagotchi={a=125,keep=7,list=['old']}\nmons={a=150,keep='',list=['new']}";
    let one = |text| vec![(VENDOR, text)];
    for (files, want) in [
        (
            vec![vendor, host],
            "mons={zoom_percent=125,renderer='ascii'}",
        ),
        (
            vec![vendor, host, user, above],
            "mons={zoom_percent=150,renderer='braille'}",
        ),
        (
            vec![vendor, first],
            "mons={zoom_percent=125,renderer='ascii'}",
        ),
        (
            vec![vendor, first, second],
            "mons={zoom_percent=175,renderer='ascii'}",
        ),
        (one(both), "mons={a=150,keep=7,list=['new']}"),
        (one("tamagotchi=false\nmons=''"), "mons=false"),
        (one("tamagotchi={}\nmons=false"), "mons=false"),
        (one("tamagotchi=false\nmons={}"), "mons={}"),
        (
            one("rust=false\nterminal=[]\nbuild='x'"),
            "rust=false\nterminal=[]\nbuild='x'",
        ),
        (one(&old), &new),
        (one(&new), &new),
    ] {
        let mut case = Layers::of(&files);
        case.decoys.push(format!("{VENDOR_D}/.99-hidden.toml"));
        let want = serde_json::to_value(want.parse::<Table>()?)?;
        let dir = case.on_disk();
        let env = pure(case.env(dir.path()));
        let read = python(std::slice::from_ref(&env), &[&library()])?.remove(0);
        assert_eq!(read["merged"], want, "mios_toml.py: {files:?}");
        let native = native_json(&env)?;
        assert_eq!(native["merged"], want, "mios-resolver: {files:?}");
        if files.iter().all(|(path, _)| path.starts_with("usr/")) {
            assert_eq!(read["vendor"], want, "vendor only: {files:?}");
        }
        for (path, table) in &case.files {
            let kept = fs::read_to_string(dir.path().join(path))?;
            assert_eq!(kept, toml::to_string(table)?);
        }
    }
    Ok(())
}

fn old_game_variable() -> Check {
    let vendor = "mons.zoom_percent=100\nrust.categories.mons.binary='mios-mons'\n\
                  generation.walk.excluded_sections=['mons','generation']";
    let old = ("MIOS_RUST_CATEGORIES_TAMAGOTCHI_BINARY", "old-name");
    let new = ("MIOS_RUST_CATEGORIES_MONS_BINARY", "new-name");
    for (given, want) in [(vec![old], old.1), (vec![old, new], new.1)] {
        let mut case = Layers::of(&[(VENDOR, vendor)]);
        case.env = given;
        let dir = case.on_disk();
        let env = pure(case.env(dir.path()));
        let python = python(std::slice::from_ref(&env), &[&library()])?.remove(0);
        for reader in [python, native_json(&env)?] {
            let exports = exports(&reader["exports"]);
            assert_eq!(exports[new.0], want);
            let hidden =
                |name: &String| name.contains("TAMAGOTCHI") || name.contains("ZOOM_PERCENT");
            assert!(!exports.keys().any(hidden), "{exports:?}");
        }
    }
    Ok(())
}

fn resolver_handshake() -> Check {
    const DATABASE: &str = "is_db_authoritative = lambda: True\nload_db_config = lambda: \
        {'tamagotchi': {'zoom_percent': 125, 'renderer': ''}, 'mons': {'zoom_percent': 150}}\n";
    const KNOWS: &str = "[ \"$1\" = --require-mons-layer-normalization ]";
    let stale =
        r#"{"merged": {"mons": {"zoom_percent": 100}, "tamagotchi": {"zoom_percent": 125}}}"#;
    let current = r#"{"merged": {"mons": {"zoom_percent": 175}}}"#;
    let vendor = (VENDOR, "mons={zoom_percent=100,renderer='ascii'}");
    let case = Layers::of(&[vendor, (HOST, "tamagotchi.zoom_percent=130")]);
    let from_files = json!({"zoom_percent": 130, "renderer": "ascii"});
    for (guard, answer, database, want) in [
        (format!("{KNOWS} && exit 2"), stale, "", from_files.clone()),
        ("true".into(), stale, "", from_files),
        (
            format!("{KNOWS} || exit 3"),
            current,
            "",
            json!({"zoom_percent": 175}),
        ),
        (
            "exit 2".into(),
            "",
            DATABASE,
            json!({"zoom_percent": 150, "renderer": "ascii"}),
        ),
    ] {
        let dir = case.on_disk();
        let (log, db) = (dir.path().join("log"), dir.path().join("db"));
        let script = format!(
            "echo \"$*\" >>'{}'\n{guard}\necho '{answer}'",
            log.display()
        );
        stand_in(
            &dir.path().join("bin"),
            "mios-resolver",
            &format!("#!/bin/sh\n{script}\n"),
        );
        let module = if database.is_empty() {
            "unused.py"
        } else {
            "mios_db_config.py"
        };
        write(&db.join(module), database);
        let read = python(&[case.env(dir.path())], &[&db, &library()])?.remove(0);
        assert_eq!(read["merged"], json!({ "mons": want }), "{guard}");
        assert_eq!(read["zoom"], want["zoom_percent"], "{guard}");
        let asked = "--require-mons-layer-normalization --emit=json\n";
        assert_eq!(fs::read_to_string(log)?, asked);
    }
    Ok(())
}

fn name_registry() -> Check {
    let dir = tree(&[VENDOR]);
    let root = dir.path();
    let registry = root.join("usr/share/mios/names.generated.txt");
    run("git").args(["init", "-q"]).dir(root).ok()?;
    run("git").args(["add", "-A"]).dir(root).ok()?;
    let project = native("mios-gen").args(["names-registry", "--root"]);
    project.args([root]).ok()?;
    fs::create_dir_all(root.join("usr/lib"))?;
    std::os::unix::fs::symlink(library().canonicalize()?, root.join("usr/lib/mios"))?;
    let check = || {
        let check = run("python3").args(["-B", "tools/check-alias-parity.py"]);
        check.args([root])
    };
    check().ok()?;
    let fresh = fs::read_to_string(&registry)?;
    let user = "\nidentity.username  MIOS_IDENTITY_USERNAME  MIOS_USER,MIOS_DEFAULT_USER\n";
    has(
        &fresh,
        &[user, ",MIOS_DEFAULT_TIMEZONE\n", "  MIOS_PUBLIC_HOST\n"],
    )?;
    for (from, to, named) in [
        ("  MIOS_USER,MIOS_DEFAULT_USER", "", "identity.username"),
        (
            "MIOS_USER,MIOS_DEFAULT_USER",
            "MIOS_USER,MIOS_BOGUS",
            "MIOS_BOGUS",
        ),
        (
            "\nlocale.timezone  ",
            "\nlocale.other  ",
            "locale.timezone: absent",
        ),
    ] {
        fs::write(&registry, fresh.replacen(from, to, 1))?;
        check().refused(named)?;
    }
    Ok(())
}

fn old_port_names() -> Check {
    let table = text("usr/share/mios/reference/alias-derivation.tsv");
    let rows = table.lines().filter(|line| !line.starts_with('#'));
    let listed: BTreeMap<_, _> = rows.filter_map(|row| row.split_once('\t')).collect();
    assert_eq!(listed["guacamole_web"], "GUACAMOLE");
    let mut unseen: BTreeSet<_> = listed.keys().copied().collect();
    let vars = unescaped(&snapshot(repo())?);
    let globals = text("automation/lib/globals.sh");
    let ports = setting(&["ports"]).as_table().unwrap().iter();
    for (port, _) in ports.filter(|(_, value)| value.is_integer()) {
        let new = format!("MIOS_PORTS_{}", port.to_uppercase());
        assert!(vars.contains_key(&new), "{port}");
        let Some(stem) = listed.get(port.as_str()) else {
            lacks(globals, &[&format!("_mios_input {new} MIOS_PORT_")])?;
            continue;
        };
        unseen.remove(port.as_str());
        let old = [format!("MIOS_PORT_{stem}"), format!("MIOS_{stem}_PORT")];
        has(globals, &[&format!("_mios_input {new} {}", old.join(" "))])?;
        assert!(old.iter().all(|name| vars[name] == vars[&new]), "{port}");
    }
    assert!(unseen.is_empty(), "no such port: {unseen:?}");
    let old = vars
        .keys()
        .filter_map(|name| name.strip_prefix("MIOS_PORT_"));
    let old: BTreeSet<_> = old.collect();
    assert_eq!(old, listed.values().copied().collect());
    lacks(globals, &["MIOS_PORT_VNC"])?;
    assert!(!vars.contains_key("MIOS_VNC_PORT"));
    Ok(())
}

fn container_ports() -> Check {
    let port = |name: &str| setting(&["ports", name]).as_integer().unwrap();
    let vars = unescaped(&snapshot(repo())?);
    let shell = text(USERENV);
    assert!(
        shell == text("tools/lib/userenv.sh"),
        "two different userenv.sh"
    );
    let known = shell.split_once("_ssot_lint_ports_dummy=(").unwrap().1;
    let known = known.split_once("\n)").unwrap().0;
    let own = "cockpit_internal=9090 searxng_internal=8888 crawl4ai_internal=11235 \
               firecrawl_internal=3002 igpu=11436 win_llm_light=11450";
    let own: Table = own.replace(' ', "\n").parse()?;
    for (name, number) in &own {
        assert_eq!(Some(port(name)), number.as_integer(), "{name}");
        let upper = name.to_uppercase();
        assert_eq!(vars[&format!("MIOS_PORTS_{upper}")], number.to_string());
        has(known, &[&format!("\"MIOS_PORT_{upper}\"")])?;
    }
    for published in ["searxng", "crawl4ai", "firecrawl", "llm_light"] {
        let same = own
            .values()
            .any(|own| own.as_integer() == Some(port(published)));
        assert!(!same, "{published}");
    }
    assert_eq!(port("forge_internal"), 3000);
    assert_ne!(port("forge_http"), 3000);
    let pinned = setting(&["ports", "categories", "forge", "pinned", "forge_internal"]);
    assert_eq!(pinned.as_integer(), Some(3000));
    let hidden = setting(&["urls", "non_addressable"]).as_array().unwrap();
    assert!(hidden.contains(&"forge_internal".into()));
    let literal = regex::Regex::new(r"(localhost|127\.0\.0\.1):3000")?;
    assert!(literal.is_match("http://localhost:3000/x") && literal.is_match("127.0.0.1:3000"));
    let unit = "usr/lib/systemd/system/mios-forge-firstboot.service";
    let users = r"/(mios-forge-firstboot\.service|mios-git-root-init\.service|git-root-init\.sh|forge-firstboot\.sh)$";
    let users = files(&format!("^usr/lib(exec/mios|/systemd/system){users}"));
    assert_eq!(users.len(), 4, "{users:?}");
    for path in users {
        assert!(!literal.is_match(text(path)), "{path}");
    }
    has(text(unit), &["${MIOS_PORT_FORGE_INTERNAL:-3000}"])
}

fn mios_env() -> Check {
    let (home, bin) = (tempfile::tempdir()?, tempfile::tempdir()?);
    let layer = "export MIOS_T_A=\"x y\"\nMIOS_T_B=plain\n";
    write(&home.path().join(".env.mios"), layer);
    let at_home = |run: Run, args: &[&str]| {
        let run = run.env("HOME", home.path()).env("MIOS_ROOT", home.path());
        run.env("MIOS_ENV_FORCE_LEGACY", "1").args(args).done()
    };
    let shell = |args: &[&str]| at_home(run("bash").args(["usr/libexec/mios/system-env.sh"]), args);
    let program = |args: &[&str]| at_home(native("miosd").args(["env"]), args);
    for (name, value) in [("MIOS_T_A", "x y\n"), ("MIOS_T_B", "plain\n")] {
        assert_eq!(shell(&[name])?.out, value);
        assert_eq!(program(&[name])?.out, value);
    }
    has(&program(&[])?.out, &["MIOS_T_A=x\\ y\n"])?;
    has(&program(&["--unset"])?.out, &["unset MIOS_T_B\n"])?;
    let (a, b) = (shell(&["bogus"])?, program(&["bogus"])?);
    assert_eq!((a.code, a.err), (2, b.err));
    assert_eq!(b.code, 2);
    has(
        &native("miosd").args(["summary", "--help"]).ok()?,
        &["Usage"],
    )?;
    // Each script hands over to the installed miosd; one without `env` leaves the script to answer.
    let script = |verb: &str| {
        let source = text(&format!("usr/libexec/mios/system-{verb}.sh"));
        let stand_in = format!("_miosd='{}/miosd'", bin.path().display());
        let script = source.replace("_miosd=/usr/libexec/mios/miosd", &stand_in);
        assert!(script != source, "nothing was replaced");
        let run = run("bash").args(["-s", "--", "MIOS_T_B"]);
        run.env("HOME", home.path()).input(&script).ok()
    };
    stand_in(bin.path(), "miosd", "#!/bin/sh\necho \"miosd $*\"\n");
    for verb in ["env", "summary"] {
        assert_eq!(script(verb)?, format!("miosd {verb} MIOS_T_B\n"));
    }
    stand_in(bin.path(), "miosd", "#!/bin/sh\nexit 2\n");
    assert_eq!(script("env")?, "plain\n");
    Ok(())
}

fn install_env_values() -> Check {
    let source = text("usr/libexec/mios/system-sync-env.sh");
    let pattern = regex::Regex::new("(?m)^_ENV_UNSAFE=.*$")?;
    let pattern = pattern.find(source).ok_or("no _ENV_UNSAFE")?.as_str();
    let body = regex::Regex::new(r"(?ms)^emit\(\)\s*\{$.*?^\}$")?;
    let body = body.find(source).ok_or("no emit()")?.as_str();
    let script = format!("{pattern}\n_NON_BARE_OK=',MIOS_T_OK,'\n{body}\nemit \"$K\" \"$V\"");
    let emit = |key: &str, value: &str| {
        let run = run("bash").args(["-uc", &script]);
        let done = run.env("K", key).env("V", value).done()?;
        Ok::<_, Box<dyn Error>>((done.code, done.out, done.err))
    };
    let bare = emit("MIOS_T", "http://localhost:8700/v1")?;
    assert_eq!(
        (bare.0, bare.1.as_str()),
        (0, "MIOS_T=http://localhost:8700/v1\n")
    );
    for value in [
        "two words",
        "a\tb",
        "a\"b",
        "a'b",
        "a${MIOS_X}/v1",
        "a`date`",
        "a#b",
    ] {
        // A declared name counts only as a whole; a declared value is left out, and said so.
        for (key, code) in [("MIOS_T", 1), ("MIOS_T_OK_2", 1), ("MIOS_T_OK", 0)] {
            let done = emit(key, value)?;
            assert_eq!((done.0, done.1.as_str()), (code, ""), "{key}={value}");
            has(&done.2, &[&format!("{key} ")])?;
        }
    }
    Ok(())
}

fn sync_environment() -> Check {
    let bin = tempfile::tempdir()?;
    stand_in(bin.path(), "mios-gen", "#!/bin/sh\necho GEN-RAN \"$@\"\n");
    let sync = |vars: &[&str]| {
        let run = run("env").args(["-u", "MIOS_MIOSD_BIN"]).args(vars);
        let run = run.args(["bash", "tools/sync-generated.sh"]);
        run.env("MIOS_NATIVE_BIN_DIR", bin.path())
            .env("MIOS_ROOT", repo())
    };
    has(&sync(&[]).ok()?, &["GEN-RAN"])?;
    lacks(
        &sync(&["MIOS_AI_MODEL=x"]).refused("MIOS_AI_MODEL")?,
        &["GEN-RAN"],
    )?;
    sync(&["MIOS_A_ONE=1", "MIOS_B_TWO=2"]).refused("MIOS_A_ONE MIOS_B_TWO")?;
    let forced = sync(&["MIOS_AI_MODEL=x", "MIOS_SYNC_ALLOW_ENV=1"]).done()?;
    assert_eq!(forced.code, 0);
    has(&(forced.out + &forced.err), &["GEN-RAN", "MIOS_AI_MODEL"])
}

fn powershell_settings() -> Check {
    let script = "usr/libexec/mios/mios-env-snapshot.ps1";
    let dir = tree(&[VENDOR, "VERSION", script]);
    let root = dir.path();
    let render = native("mios-gen").args(["render-globals", "--root"]);
    render.args([root]).ok()?;
    let baseline = snapshot(root)?;
    let reference = root.join("usr/share/mios/reference");
    write(&reference.join("env-baseline.txt"), &baseline);
    // A credential is left out of globals.ps1 on purpose; nothing else may differ.
    write(
        &reference.join("ps-env-parity-known-drift.txt"),
        "MIOS_FIELD_SYSRESCUE_WIPE_PASSPHRASE\n",
    );
    let gate = || {
        let gate = run("bash").args(["automation/98-drift-checks.sh", "check_ps_env_parity"]);
        gate.env("MIOS_DRIFT_CHECK_ROOT", root).limit(300)
    };
    // Without PowerShell the check says that it did not run; where the tools are required it fails.
    let bin = tempfile::tempdir()?;
    for tool in "bash env mktemp rm head python3 git cat grep dirname sed awk".split(' ') {
        let found = run("sh").args(["-c", &format!("command -v {tool}")]).ok()?;
        std::os::unix::fs::symlink(found.trim(), bin.path().join(tool))?;
    }
    let without = || gate().env("PATH", bin.path());
    has(&without().ok()?, &["pwsh absent, skipped"])?;
    let strict = without().env("MIOS_DRIFT_REQUIRE_TOOLS", "1");
    strict.refused("pwsh required")?;
    if !installed("pwsh") {
        return skip("pwsh is not installed");
    }
    has(&gate().ok()?, &["globals.ps1 matches env-baseline.txt"])?;
    let shown = run("pwsh").args(["-NoProfile", "-File"]);
    let shown = shown.args([root.join(script)]).limit(300).ok()?;
    let lines: Vec<_> = shown.lines().collect();
    assert!(shown.ends_with('\n') && lines.is_sorted());
    let line = regex::Regex::new("^MIOS_[A-Z0-9_]+=")?;
    assert!(lines.iter().all(|text| line.is_match(text)));
    assert!(lines.contains(&"MIOS_FORGE_UID=816"));
    let baseline = unescaped(&baseline);
    let names = unescaped(&shown).into_keys();
    assert!(names.filter(|name| baseline.contains_key(name)).count() > 1000);
    let globals = root.join("automation/lib/globals.ps1");
    let good = fs::read_to_string(&globals)?;
    let from = "} else { \"$($script:MIOS_SERVICES_FORGE_UID)\" }";
    let drifted = good.replace(from, "} else { '817' }");
    assert!(drifted != good, "nothing was planted");
    fs::write(&globals, drifted)?;
    let said = gate().refused("VIOLATION: globals.ps1 drifted")?;
    has(&said, &["MIOS_FORGE_UID: baseline='816' globals.ps1='817'"])
}

const CASES: &[Case] = &[
    ("random layers read the same everywhere", random_layers),
    (
        "a planted difference is found and shrunk",
        planted_difference,
    ),
    ("the real settings read the same everywhere", real_settings),
    ("only the settings leave sections out", left_out_sections),
    ("old game names keep their layer's rank", old_game_names),
    ("an old game variable is input only", old_game_variable),
    ("mios_toml.py rejects an old resolver", resolver_handshake),
    ("the name registry has the same old names", name_registry),
    ("only listed ports have old names", old_port_names),
    ("a container's own port stays its own", container_ports),
    ("mios env, with and without miosd", mios_env),
    ("install.env refuses unsafe values", install_env_values),
    ("generated files need a clean shell", sync_environment),
    ("PowerShell has the shell's settings", powershell_settings),
];
#[test]
fn resolver() {
    table(CASES);
}
