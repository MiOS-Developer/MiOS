// AI-hint: Scaffolds a new MiOS file or crate from its canonical template, with name, number and destination from [templates.*].
// AI-related: usr/share/mios/templates/, usr/share/mios/mios.toml, usr/bin/mios
use crate::support::{self, Outcome};
use std::{
    collections::BTreeSet,
    env, fs,
    os::unix::fs::PermissionsExt,
    path::{Component, Path, PathBuf},
};
use toml::Value;

pub const TOOLS: &[crate::Tool] = &[("mios-new", main)];

const TEMPLATES: &str = "usr/share/mios/templates";
const VENDOR: &str = "usr/share/mios/mios.toml";

fn main(args: &[String]) -> i32 {
    support::quiet_pipe();
    start(args).unwrap_or_else(|error| {
        eprintln!("{error}");
        1
    })
}

fn start(args: &[String]) -> Outcome<i32> {
    let given = |name: &str| env::var(name).ok().filter(|value| !value.is_empty());
    let tree = tree();
    let located = ["MIOS_TOML_ROOT", "MIOS_VENDOR_TOML", "MIOS_TOML"];
    if located.iter().all(|name| given(name).is_none()) && tree.join(VENDOR).exists() {
        // A checkout uses its own file, also on an installed MiOS.
        env::set_var("MIOS_VENDOR_TOML", tree.join(VENDOR));
    }
    let templates = given("MIOS_TEMPLATES_DIR").map_or_else(|| tree.join(TEMPLATES), PathBuf::from);
    let root = given("MIOS_DRIFT_CHECK_ROOT").map_or(tree, PathBuf::from);
    let date = given("MIOS_NEW_DATE")
        .unwrap_or_else(|| chrono::Local::now().format("%Y-%m-%d").to_string());
    scaffold(args, &support::config()?, &root, &templates, &date)
}

/// The tree to work in: a checkout, or / once installed.
fn tree() -> PathBuf {
    let invoked = env::args_os().next().map(PathBuf::from);
    let shared = invoked.as_ref().is_some_and(|path| path.ends_with("miosd"));
    let invoked = invoked
        .filter(|path| path.components().count() > 1)
        .and_then(|path| std::path::absolute(path).ok());
    let running = env::current_exe().ok();
    let named = [("MIOS_MIOSD_BIN", ""), ("MIOS_NATIVE_BIN_DIR", "miosd")]
        .into_iter()
        .filter_map(|(name, file)| {
            let path = env::var_os(name).filter(|value| !value.is_empty())?;
            let path = PathBuf::from(path);
            let path = if file.is_empty() {
                path
            } else {
                path.join(file)
            };
            path.canonicalize().ok()
        })
        .any(|path| running.as_ref() == Some(&path));
    let here = env::current_dir().ok().filter(|_| shared);
    tree_of(here, &[invoked, running], named)
}

/// The checkout one of `programs` is in, else the one around `here`, which is given when miosd itself
/// was started. A miosd the environment `named` can serve any checkout, so there `here` goes first.
fn tree_of(here: Option<PathBuf>, programs: &[Option<PathBuf>], named: bool) -> PathBuf {
    let checkout = |path: &PathBuf| {
        path.ancestors()
            .find(|dir| dir.parent().is_some() && dir.join(TEMPLATES).is_dir())
            .map(PathBuf::from)
    };
    let around = here.as_ref().and_then(checkout);
    let own = programs.iter().flatten().find_map(checkout);
    let found = if named {
        around.or(own)
    } else {
        own.or(around)
    };
    found.unwrap_or_else(|| "/".into())
}

/// None for a positional; else the option's letter ('?' when unknown) and its attached value.
fn option(arg: &str) -> Option<(char, Option<&str>)> {
    let body = arg.strip_prefix('-').filter(|body| !body.is_empty())?;
    if let Some(long) = body.strip_prefix('-') {
        let (key, value) = long
            .split_once('=')
            .map_or((long, None), |(key, value)| (key, Some(value)));
        let known = ["list", "out", "description", "help"];
        if let Some(name) = known.iter().find(|n| !key.is_empty() && n.starts_with(key)) {
            return name.chars().next().map(|letter| (letter, value));
        }
    } else if let Some(letter) = body.chars().next().filter(|c| "odh".contains(*c)) {
        let value = Some(&body[1..]).filter(|value| !value.is_empty());
        return Some((letter, value.map(|v| v.strip_prefix('=').unwrap_or(v))));
    }
    // A plain negative number is a value; `-5e3` is not.
    let number = body.trim_start_matches(|c: char| c.is_ascii_digit());
    let number = number.is_empty()
        || number
            .strip_prefix('.')
            .is_some_and(|part| !part.is_empty() && part.chars().all(|c| c.is_ascii_digit()));
    (!body.contains(' ') && !number).then_some(('?', None))
}

pub(crate) fn scaffold(
    args: &[String],
    config: &Value,
    root: &Path,
    templates: &Path,
    date: &str,
) -> Outcome<i32> {
    let table = |key: &str| support::at(config, key).and_then(Value::as_table);
    let mut types: Vec<&str> = table("templates")
        .into_iter()
        .flat_map(|types| types.keys().map(String::as_str))
        .filter(|name| *name != "placeholders")
        .collect();
    types.sort_unstable();

    let (mut list, mut help, mut out, mut description) = (false, false, None, None);
    let mut names: Vec<&str> = Vec::new();
    let mut rest = args.iter().map(String::as_str);
    while let Some(arg) = rest.next() {
        match option(arg) {
            _ if arg == "--" => names.extend(rest.by_ref()),
            None => names.push(arg),
            Some(('l', _)) => list = true,
            Some(('h', _)) => help = true,
            Some((letter @ ('o' | 'd'), attached)) => {
                let value = attached.or_else(|| rest.next().filter(|next| option(next).is_none()));
                let Some(value) = value else {
                    let flag = if letter == 'o' {
                        "-o/--out"
                    } else {
                        "-d/--description"
                    };
                    eprintln!("mios-new: error: argument {flag}: expected one argument");
                    return Ok(2);
                };
                let slot = if letter == 'o' {
                    &mut out
                } else {
                    &mut description
                };
                *slot = Some(value).filter(|value| !value.is_empty());
            }
            Some(_) => {}
        }
    }
    if list {
        types.iter().for_each(|name| println!("{name}"));
        return Ok(0);
    }
    let (kind, name) = match names[..] {
        [kind, name, ..] if !help && !kind.is_empty() && !name.is_empty() => (kind, name),
        _ => {
            println!("Usage: mios-new <type> <name> [--out <path>] [--description <desc>]");
            println!("Types: {}", types.join(", "));
            return Ok(i32::from(!help));
        }
    };
    if !types.contains(&kind) {
        println!("Error: '{kind}' is not a registered template type");
        return Ok(1);
    }
    let template = templates.join(kind);
    if !template.exists() {
        println!(
            "Error: Template for '{kind}' not found at {}",
            template.display()
        );
        return Ok(1);
    }

    let entry = support::at(config, &format!("templates.{kind}"));
    let dest = out
        .map(PathBuf::from)
        .or_else(|| destination(name, entry?, root))
        .map(|path| abspath(&path));
    let declared = table("templates.placeholders");
    let render = |source: &Path, dest: Option<&Path>| -> Outcome<String> {
        let text = fs::read_to_string(source).map_err(at(source))?;
        let text = text.replace("\r\n", "\n").replace('\r', "\n");
        // These go in before the description, so its own {{date}} and {{path}} get declared defaults.
        let mut own = vec![("date", date.to_owned())];
        if let Some(path) = dest {
            let within = path
                .strip_prefix(abspath(root))
                .map(|rel| Path::new("/").join(rel));
            own.push((
                "path",
                within.as_deref().unwrap_or(path).display().to_string(),
            ));
        }
        let mut tokens = tokens(kind, name, description, dest, entry);
        tokens.splice(2..2, own); // after name and PascalName
        fill(text, &tokens, declared, kind)
    };

    if template.is_dir() {
        let dest = dest.unwrap_or_else(|| abspath(&root.join("tools/native").join(name)));
        let mut pending = vec![(template, dest.clone())];
        while let Some((from, to)) = pending.pop() {
            fs::create_dir_all(&to).map_err(at(&to))?;
            for item in fs::read_dir(&from).map_err(at(&from))? {
                let item = item?;
                let (source, target) = (item.path(), to.join(item.file_name()));
                if item.file_type()?.is_dir() {
                    pending.push((source, target));
                } else if !source.is_dir() {
                    if target.exists() && out.is_none() {
                        println!("Error: Target file already exists at {}", target.display());
                        return Ok(1);
                    }
                    fs::write(&target, render(&source, None)?).map_err(at(&target))?;
                }
            }
        }
        println!("Scaffolded new {kind} at: {}", dest.display());
        return Ok(0);
    }

    let rendered = render(&template, dest.as_deref())?;
    let Some(dest) = dest else {
        println!("{rendered}");
        return Ok(0);
    };
    if let Some(parent) = dest.parent() {
        fs::create_dir_all(parent).map_err(at(parent))?;
    }
    if dest.exists() && out.is_none() {
        println!("Error: Target file already exists at {}", dest.display());
        return Ok(1);
    }
    fs::write(&dest, &rendered).map_err(at(&dest))?;
    if rendered.starts_with("#!") {
        let _ = fs::set_permissions(&dest, fs::Permissions::from_mode(0o755));
    }
    println!("Scaffolded new {kind} at: {}", dest.display());
    Ok(0)
}

fn at(path: &Path) -> impl Fn(std::io::Error) -> String + '_ {
    move |error| format!("mios-new: {}: {error}", path.display())
}

/// Absolute, with `.` and `..` resolved by name and no symlink followed.
fn abspath(path: &Path) -> PathBuf {
    let full = std::path::absolute(path).unwrap_or_else(|_| path.into());
    let mut clean = PathBuf::new();
    for part in full.components() {
        if part == Component::ParentDir {
            clean.pop();
        } else {
            clean.push(part);
        }
    }
    clean
}

/// The digits `text` starts with.
fn number(text: &str) -> &str {
    &text[..text.len() - text.trim_start_matches(|c: char| c.is_ascii_digit()).len()]
}

/// The number of a `NNN-…` name.
fn ordinal(text: &str) -> Option<&str> {
    let digits = number(text);
    (!digits.is_empty() && text[digits.len()..].starts_with('-')).then_some(digits)
}

/// Where [templates.<type>] puts `name`; None prints the scaffold instead.
fn destination(name: &str, entry: &Value, root: &Path) -> Option<PathBuf> {
    let text = |key: &str| entry.get(key).and_then(Value::as_str);
    if entry.as_table()?.is_empty() || text("emit") == Some("stdout") {
        return None;
    }
    if let Some(fixed) = text("fixed_name") {
        return Some(root.join(fixed));
    }
    let dir = root.join(text("dest_dir").unwrap_or("."));
    if text("emit") == Some("directory") {
        return Some(dir.join(name));
    }
    let mut name = name.to_owned();
    let prefix = text("name_prefix").unwrap_or_default();
    // An all-digit prefix is a seed: it numbers a name the caller did not number.
    match ordinal(prefix).filter(|seed| seed.len() + 1 == prefix.len()) {
        Some(_) if ordinal(&name).is_some() => {}
        Some(seed) => {
            let width = seed.len();
            let next = entry.get("name_ordinal_next").and_then(Value::as_bool);
            name = if next == Some(true) {
                format!("{:0width$}-{name}", next_ordinal(&dir, width))
            } else {
                format!("{prefix}{name}")
            };
        }
        None if !name.starts_with(prefix) => name.insert_str(0, prefix),
        None => {}
    }
    let suffix = text("name_suffix").unwrap_or_default();
    if !name.ends_with(suffix) {
        name.push_str(suffix);
    }
    Some(dir.join(name))
}

/// The lowest number from 1 that no `width`-digit entry of `dir` has; an unreadable `dir` has none.
fn next_ordinal(dir: &Path, width: usize) -> u64 {
    let used = fs::read_dir(dir).into_iter().flatten().flatten();
    let used = used.filter_map(|entry| {
        let name = entry.file_name().into_string().ok()?;
        ordinal(&name)
            .filter(|digits| digits.len() == width)?
            .parse::<u64>()
            .ok()
    });
    let used: BTreeSet<u64> = used.collect();
    (1..).find(|number| !used.contains(number)).unwrap_or(1)
}

/// First letter upper, the rest lower.
fn capitalize(word: &str) -> String {
    let mut chars = word.chars();
    chars.next().map_or_else(String::new, |first| {
        first
            .to_uppercase()
            .chain(chars.as_str().to_lowercase().chars())
            .collect()
    })
}

fn tokens(
    kind: &str,
    name: &str,
    description: Option<&str>,
    dest: Option<&Path>,
    entry: Option<&Value>,
) -> Vec<(&'static str, String)> {
    let default = |key: &'static str, unset: &str| {
        let set = entry.and_then(|entry| entry.get("defaults")?.get(key));
        (key, set.map_or_else(|| unset.to_owned(), shown))
    };
    let mut tokens = vec![
        ("name", name.to_owned()),
        (
            "PascalName",
            name.split(['-', '_']).map(capitalize).collect(),
        ),
    ];
    let mut description = description.map(str::to_owned);
    match kind {
        "adr" => {
            let own = number(name);
            let file = dest
                .and_then(Path::file_name)
                .and_then(|file| file.to_str());
            let id = Some(own)
                .filter(|own| !own.is_empty())
                .or_else(|| ordinal(file?))
                .unwrap_or("0000");
            let title = name[own.len()..]
                .trim_matches(['-', '_', ' '])
                .replace(['-', '_'], " ");
            tokens.extend([
                ("id", id.to_owned()),
                ("title", capitalize(&title)),
                default("status", "accepted"),
            ]);
        }
        "drift-check" => {
            tokens.push(default("id", "99"));
            description.get_or_insert_with(|| format!("static check for {name}"));
        }
        "quadlet" => tokens.extend([
            ("image", format!("docker.io/library/{name}:latest")),
            ("uid", "1000".into()),
            ("gid", "1000".into()),
        ]),
        "roadmap-ws" => {
            tokens.extend([
                ("id", name.to_uppercase()),
                ("title", capitalize(&name.replace('-', " "))),
                default("theme", "OS-Image & Build"),
                default("status", "proposed"),
                default("priority", "P2"),
                ("task_title", format!("Task 1 for {name}")),
                default("task_id", "999"),
            ]);
            description.get_or_insert_with(|| format!("Description of {name}"));
        }
        _ => {}
    }
    tokens.extend(description.map(|text| ("description", text)));
    tokens
}

/// A setting as Python prints it.
fn shown(value: &Value) -> String {
    match value {
        Value::String(value) => value.clone(),
        Value::Boolean(value) => if *value { "True" } else { "False" }.into(),
        Value::Float(value) => support::float_repr(*value),
        value => value.to_string(),
    }
}

/// Put `tokens` in, then each still-open token's declared default; an undeclared token is refused.
fn fill(
    mut text: String,
    tokens: &[(&str, String)],
    declared: Option<&toml::Table>,
    kind: &str,
) -> Outcome<String> {
    for (token, value) in tokens {
        text = text.replace(&format!("{{{{{token}}}}}"), value);
    }
    let open = regex::Regex::new(r"\{\{([A-Za-z_][A-Za-z0-9_]*)\}\}")?;
    let mut unknown = BTreeSet::new();
    let filled = open.replace_all(&text, |found: &regex::Captures| {
        match declared.and_then(|declared| declared.get(&found[1])) {
            Some(value) => shown(value),
            None => {
                unknown.insert(found[0].to_owned());
                String::new()
            }
        }
    });
    if unknown.is_empty() {
        return Ok(filled.into_owned());
    }
    let unknown: Vec<_> = unknown.into_iter().collect();
    Err(format!(
        "Error: template '{kind}' uses undeclared placeholder(s) {}; declare them in [templates.placeholders]",
        unknown.join(", ")
    )
    .into())
}

#[cfg(test)]
mod tests {
    use super::*;

    const CONFIG: &str = r##"
[templates.placeholders]
uid = 1000
date = "mock"
on = true
title = "Mock Title"
[templates.adr]
dest_dir = "adr"
name_prefix = "0001-"
name_ordinal_next = true
name_suffix = ".md"
[templates.automation-step]
dest_dir = "automation"
name_prefix = "99-"
name_suffix = ".sh"
[templates.python-tool]
dest_dir = "bin"
name_prefix = "mios-"
name_suffix = ".py"
[templates.drift-check]
emit = "stdout"
defaults = { id = 7 }
[templates.rust-crate]
dest_dir = "native"
emit = "directory"
"##;

    #[test]
    fn a_new_file_or_crate_is_scaffolded_from_its_template() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let config: Value = toml::from_str(CONFIG).unwrap();
        let new = |args: &[&str]| {
            let args: Vec<String> = args.iter().map(|arg| arg.to_string()).collect();
            scaffold(&args, &config, root, &root.join("t"), "2026-01-02")
        };
        let template = |name: &str, text: &str| {
            let path = root.join("t").join(name);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, text).unwrap();
        };

        template("adr", "{{zz}} {{nope}} {{zz}}");
        assert_eq!(
            new(&["adr", "x"]).unwrap_err().to_string(),
            "Error: template 'adr' uses undeclared placeholder(s) {{nope}}, {{zz}}; declare them in [templates.placeholders]"
        );
        for (args, code) in [
            (&["adr"][..], 1),
            (&["--help"], 0),
            (&["placeholders", "x"], 1),
            (&["no-such-type", "x"], 1),
            // Registered, but without a template file.
            (&["python-tool", "x"], 1),
            (&["adr", "x", "-d", "-foo"], 2),
            (&["adr", "x", "-d", "-5e3"], 2),
            (&["adr", "x", "--out"], 2),
        ] {
            assert_eq!(new(args).unwrap(), code, "{args:?}");
        }
        assert_eq!(fs::read_dir(root).unwrap().count(), 1, "only t is there");

        for (name, text) in [
            (
                "adr",
                "{{id}}|{{title}}|{{status}}|{{date}}|{{path}}|{{uid}}\r\n",
            ),
            ("drift-check", "{{id}} {{date}} {{description}} {{on}}"),
            ("python-tool", "#!/x\n"),
            ("automation-step", "{{PascalName}}"),
            ("rust-crate/Cargo.toml", "{{name}}"),
            ("rust-crate/src/main.rs", "m"),
        ] {
            template(name, text);
        }
        let [plain, taken] =
            ["d", "x/../adr/0002-taken.md"].map(|name| root.join(name).display().to_string());
        // In order: an unnumbered adr takes the number after the highest the rows above it made.
        for (args, file, want) in [
            (
                &["adr", "0002-taken"][..],
                "adr/0002-taken.md",
                "0002|Taken|accepted|2026-01-02|/adr/0002-taken.md|1000\n",
            ),
            (
                &["adr", "My_New-thing"],
                "adr/0003-My_New-thing.md",
                "0003|My new thing|accepted|2026-01-02|/adr/0003-My_New-thing.md|1000\n",
            ),
            (
                &["adr", "--desc=q", "-z", "--", "-y"],
                "adr/0004--y.md",
                "0004|Y|accepted|2026-01-02|/adr/0004--y.md|1000\n",
            ),
            // --out may replace a file.
            (
                &["-o", &taken, "adr", "5-b"],
                "adr/0002-taken.md",
                "5|B|accepted|2026-01-02|/adr/0002-taken.md|1000\n",
            ),
            // A token inside the description gets its declared default, not this run's value.
            (
                &["drift-check", "x", "-d", "{{date}}", "-o", &plain],
                "d",
                "7 2026-01-02 mock True",
            ),
            (&["python-tool", "w"], "bin/mios-w.py", "#!/x\n"),
            (
                &["automation-step", "a_bC-d"],
                "automation/99-a_bC-d.sh",
                "ABcD",
            ),
            (&["automation-step", "45-m"], "automation/45-m.sh", "45M"),
            (&["rust-crate", "k"], "native/k/Cargo.toml", "k"),
        ] {
            assert_eq!(new(args).unwrap(), 0, "{args:?}");
            let text = fs::read_to_string(root.join(file)).unwrap();
            assert_eq!(text, want, "{args:?}");
        }
        assert!(root.join("native/k/src/main.rs").is_file());
        let script = fs::metadata(root.join("bin/mios-w.py")).unwrap();
        assert_eq!(script.permissions().mode() & 0o777, 0o755);
        for args in [["adr", "0002-taken"], ["rust-crate", "k"]] {
            assert_eq!(new(&args).unwrap(), 1, "{args:?} exists");
        }
    }

    #[test]
    fn a_kind_takes_its_defaults_from_the_settings() {
        let set: Value = toml::from_str(
            r#"defaults = { id = 7, status = "draft", theme = "T", priority = true, task_id = 1.5 }"#,
        )
        .unwrap();
        for (kind, keys, unset, wanted) in [
            ("adr", "status", "accepted", "draft"),
            ("drift-check", "id", "99", "7"),
            (
                "roadmap-ws",
                "theme status priority task_id",
                "OS-Image & Build|proposed|P2|999",
                "T|draft|True|1.5",
            ),
        ] {
            for (entry, wanted) in [(None, unset), (Some(&set), wanted)] {
                let all = tokens(kind, "x", None, None, entry);
                let value = |key| all.iter().find(|(name, _)| *name == key).unwrap().1.clone();
                let values: Vec<String> = keys.split(' ').map(value).collect();
                assert_eq!(values.join("|"), wanted, "{kind}");
            }
        }
    }

    #[test]
    fn the_tree_and_the_next_number_are_found() {
        let dir = tempfile::tempdir().unwrap();
        for (label, listing, width, want) in [
            ("empty", &[][..], 4, 1),
            ("no gap", &["0001-a.md", "0002-b.md", "0003-c.md"], 4, 4),
            ("a gap", &["0001-a.md", "0003-c.md"], 4, 2),
            ("a zero and a late start", &["0000-a.md", "0007-b.md"], 4, 1),
            ("no number", &["README.md", "0001-a.md"], 4, 2),
            ("another width", &["0001-a.md"], 2, 1),
        ] {
            let numbered = dir.path().join(label);
            fs::create_dir(&numbered).unwrap();
            for name in listing {
                fs::write(numbered.join(name), "").unwrap();
            }
            assert_eq!(next_ordinal(&numbered, width), want, "{label}");
        }
        assert_eq!(next_ordinal(&dir.path().join("absent"), 4), 1);

        let (a, b) = (dir.path().join("a"), dir.path().join("b"));
        for tree in [&a, &b] {
            fs::create_dir_all(tree.join(TEMPLATES)).unwrap();
        }
        let built = [None, Some(b.join("src/target/debug/miosd"))];
        let outside = [Some(dir.path().join("bin/miosd")), None];
        let (inside, elsewhere) = (Some(a.join("src")), Some(dir.path().to_path_buf()));
        for (here, programs, named, want) in [
            (&inside, &built, false, b.as_path()),
            (&inside, &built, true, &a),
            (&elsewhere, &built, true, &b),
            (&None, &built, false, &b),
            (&inside, &outside, false, &a),
            (&inside, &outside, true, &a),
            (&elsewhere, &outside, false, Path::new("/")),
        ] {
            assert_eq!(
                tree_of(here.clone(), programs, named),
                want,
                "{here:?} {programs:?} {named}"
            );
        }
    }

    fn checkout() -> (PathBuf, Value) {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../..");
        let config = fs::read_to_string(root.join(VENDOR)).unwrap();
        (root, config.parse().unwrap())
    }

    #[test]
    fn from_test_task_1919_enforce_shebang_lf_only() {
        let (checkout, config) = checkout();
        for (kind, path) in [
            ("python-tool", "/usr/libexec/mios/mios-demo.py"),
            ("bash-tool", "/usr/libexec/mios/mios-demo"),
            ("bash-verb", "/usr/libexec/mios/mios-demo.sh"),
            ("bash", ""),
            ("automation-step", "/automation/99-demo.sh"),
        ] {
            // The scaffolder turns CRLF into LF, so the shipped input is checked too.
            let template = fs::read(checkout.join(TEMPLATES).join(kind)).unwrap();
            assert!(!template.contains(&b'\r'), "{kind}");

            let dir = tempfile::tempdir().unwrap();
            let out = dir.path().join("made");
            let mut args = vec![kind.to_owned(), "demo".to_owned()];
            let file = if path.is_empty() {
                args.extend(["--out".into(), out.display().to_string()]);
                out
            } else {
                dir.path().join(&path[1..])
            };
            let templates = checkout.join(TEMPLATES);
            let code = scaffold(&args, &config, dir.path(), &templates, "2026-01-02").unwrap();
            assert_eq!(code, 0, "{kind}");
            let text = fs::read_to_string(&file).unwrap();
            let related = text
                .lines()
                .find_map(|line| line.strip_prefix("# AI-related: "))
                .unwrap();
            let own = if path.is_empty() { "/made" } else { path };
            assert_eq!(related.split(',').next(), Some(own), "{kind}");
            assert!(text.starts_with("#!") && !text.contains("{{"), "{kind}");
            let mode = fs::metadata(&file).unwrap().permissions().mode();
            assert_eq!(mode & 0o111, 0o111, "{kind}");
            if kind == "python-tool" {
                assert!(text.starts_with("#!/usr/bin/env python3\n"));
                assert_eq!(related, own);
            }
        }
    }

    /// A file's text, or every file of a folder under its own `== path` line.
    fn made(out: &Path) -> String {
        if out.is_file() {
            return fs::read_to_string(out).unwrap();
        }
        let (mut folders, mut found) = (vec![out.to_path_buf()], Vec::new());
        while let Some(folder) = folders.pop() {
            for entry in fs::read_dir(folder).unwrap() {
                let path = entry.unwrap().path();
                if path.is_dir() {
                    folders.push(path);
                } else {
                    let name = path.strip_prefix(out).unwrap().display().to_string();
                    found.push(format!("== {name}\n{}", fs::read_to_string(path).unwrap()));
                }
            }
        }
        found.sort();
        found.concat()
    }

    #[test]
    fn every_registered_template_matches_its_golden() {
        let (checkout, config) = checkout();
        let mut goldens = std::collections::BTreeMap::new();
        for file in ["golden.snap", "golden-extra.snap"] {
            let text = fs::read_to_string(checkout.join("tests/templates").join(file)).unwrap();
            let mut sections = text.split("--8<-- ");
            assert_eq!(sections.next(), Some(""), "{file}");
            for (kind, want) in sections.map(|s| s.split_once('\n').unwrap()) {
                let twice = goldens.insert(kind.to_owned(), want.to_owned());
                assert!(twice.is_none(), "{kind} has two sections");
            }
        }
        let templates = checkout.join(TEMPLATES);
        let mut kinds: Vec<_> = config["templates"].as_table().unwrap().keys().collect();
        kinds.retain(|kind| templates.join(kind).exists());
        // A template with scaffold = false is only filled in by its generator.
        kinds.retain(|kind| config["templates"][*kind].get("scaffold") != Some(&false.into()));
        kinds.sort_unstable();
        assert!(kinds.len() >= 30);
        assert_eq!(kinds, goldens.keys().collect::<Vec<_>>());
        let mut drifted = Vec::new();
        for (kind, want) in &goldens {
            let dir = tempfile::tempdir().unwrap();
            let out = dir.path().join("out").join(kind);
            let name = if kind == "adr" {
                "0012-sample-test"
            } else {
                "sample-test"
            };
            let args = [kind, name, "--out", out.to_str().unwrap()].map(String::from);
            let code = scaffold(&args, &config, dir.path(), &templates, "2026-07-17").unwrap();
            assert_eq!(code, 0, "{kind}");
            // The snapshot keeps {{path}} open: it depends on where the file is written.
            let want = want.replace("{{path}}", &format!("/out/{kind}"));
            if made(&out) != want {
                drifted.push(kind);
            }
        }
        assert!(drifted.is_empty(), "drifted from the golden: {drifted:?}");
    }
}
