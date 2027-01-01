// AI-hint: Tests of the installer on a Linux host, as one table of cases.
// AI-related: src/mios-rs/mios-tests/src/support.rs, installation/mios-install.sh, usr/share/mios/mios.toml
use crate::support::*;
use regex::Regex;
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    os::unix::fs::{chown, symlink, MetadataExt, PermissionsExt},
    path::{Path, PathBuf},
};

type Got<T> = Result<T, Box<dyn std::error::Error>>;
const INSTALLER: &str = "installation/mios-install.sh";
const LOG: &str = r#"set -euo pipefail
_BOLD= _RESET=
log_phase() { :; }
log_info() { echo "[INFO] $*"; }
log_ok() { echo "[ OK ] $*"; }
log_warn() { echo "[WARN] $*" >&2; }
log_err() { echo "[FAIL] $*" >&2; }
die() { log_err "$*"; exit 1; }
"#;

/// These shell functions of a script, whole; names are separated by spaces.
fn functions(script: &str, names: &str) -> String {
    let one = |name: &str| {
        let whole = Regex::new(&format!(r"(?ms)^{name}\(\) \{{.*?^\}}\n")).unwrap();
        let found = whole.find(script);
        found
            .unwrap_or_else(|| panic!("no function {name}"))
            .as_str()
    };
    names.split(' ').map(one).collect()
}
fn installer(names: &str) -> String {
    functions(text(INSTALLER), names)
}
/// Replaces every `from`, which has to be there.
fn swap(whole: &str, from: &str, to: &str) -> String {
    assert!(whole.contains(from), "not there any more: {from}");
    whole.replace(from, to)
}
/// Runs shell text after the log functions, stopping at the first failure as the installer does.
fn sh(script: &str) -> Run {
    run("bash").args(["-c", &format!("{LOG}{script}")])
}
/// The exit code and every text between bars have to be right.
fn ended(done: &Done, code: i32, wanted: &str) -> Check {
    let wanted: Vec<&str> = wanted.split('|').collect();
    if done.code != code || has(&said(done), &wanted).is_err() {
        return Err(format!("expected exit {code} with {wanted:?}: {done:?}").into());
    }
    Ok(())
}
fn ends(run: Run, code: i32, wanted: &str) -> Got<Done> {
    let done = run.done()?;
    ended(&done, code, wanted).map(|()| done)
}
fn said(done: &Done) -> String {
    format!("{}{}", done.out, done.err)
}
fn temp() -> (tempfile::TempDir, PathBuf) {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().to_owned();
    (dir, path)
}
fn mode(path: &Path) -> u32 {
    fs::symlink_metadata(path).unwrap().mode() & 0o777
}
fn chmod(path: &Path, mode: u32) {
    fs::set_permissions(path, fs::Permissions::from_mode(mode)).unwrap();
}
fn is_root() -> bool {
    fs::metadata("/proc/self").unwrap().uid() == 0
}
fn words(value: &toml::Value) -> Vec<&str> {
    let list = value.as_array().unwrap().iter();
    list.map(|word| word.as_str().unwrap()).collect()
}
/// Path, kind, mode, owner, group, inode and content of everything below a folder.
fn snapshot(root: &Path) -> BTreeMap<PathBuf, String> {
    let mut seen = BTreeMap::new();
    for entry in fs::read_dir(root).unwrap() {
        let path = entry.unwrap().path();
        let meta = fs::symlink_metadata(&path).unwrap();
        let content = if meta.is_dir() {
            seen.extend(snapshot(&path));
            String::new()
        } else if meta.is_symlink() {
            format!("{:?}", fs::read_link(&path).unwrap())
        } else if meta.is_file() {
            format!("{} {:?}", meta.ino(), fs::read(&path).unwrap())
        } else {
            String::new()
        };
        seen.insert(
            path,
            format!("{:o} {} {} {content}", meta.mode(), meta.uid(), meta.gid()),
        );
    }
    seen
}

/// getent names a temporary home for the account; sudo runs the command as the caller and reports a password it can see.
const ACCOUNT: &str = r#"
LINUX_USER=operator
getent() { [[ "$1 $2" == "passwd operator" ]] && printf 'operator:x:%s:%s::%s:/bin/bash\n' "$(id -u)" "$(id -g)" "$FIXTURE_HOME"; }
sudo() {
    [[ "$1 $2" == "-u operator" ]] || return 97
    shift 2
    [[ -z "${USER_PASSWORD:-}" || "$*$(env)" != *"$USER_PASSWORD"* ]] || echo LEAKED >&2
    "$@"
}
"#;
const READ_PASSWORD: &str = "IFS= read -r -d '' USER_PASSWORD || :\n";
const SECRET: &str = "Fixture \"pw\" \\ it's \u{e9} \u{732b}-7f3a";
const TIER: &str = "home/.config/mios/mios.toml";

/// (name, files, "written", "unchanged" or what the refusal says)
/// A file below home/.config/mios is named without that path; "->x" is a link, "=" a hard link, "|" a pipe, "/" a folder.
type Pair = (&'static str, &'static str);
type Card = (&'static str, &'static [Pair], &'static [&'static str]);
#[rustfmt::skip]
const CARDS: &[Card] = &[
    ("no file", &[], &["written"]),
    ("empty", &[("mios.toml", "")], &["written"]),
    ("no identity", &[("mios.toml", "title = \"x\" # c\r\n[ai]\r\nmodel = \"m\"   ")], &["written"]),
    ("spaced header", &[("mios.toml", "# operator\n[ identity ] # keep\nusername = \"op\"\n\n[ai]\nmodel = \"m\"\n")], &["written"]),
    ("quoted header", &[("mios.toml", "[ \"identity\" ] # quoted\nusername = \"op\"\n")], &["written"]),
    ("quoted key", &[("mios.toml", "[ \"identity\" ]\n\"default_password\"=\"old\" # keep\n[other]\nkeep=3\n")], &["written"]),
    ("replace", &[("mios.toml", "[identity]\nusername = \"op\"\ndefault_password = 'old' # rotated\n\n[ai]\nkeep = 17\n")], &["written"]),
    ("replace multiline", &[("mios.toml", "[identity]\ndefault_password = \"\"\"old\n  value\"\"\"\nusername = \"op\"\n")], &["written"]),
    ("decoys", &[("mios.toml", "[forge]\nnote = '''\n[identity]\ndefault_password = \"decoy\"\n'''\n\n[ identity ]\nusername = \"op\"\nmotd = \"\"\"\ndefault_password = \"decoy2\"\n\"\"\"\ndefault_password = \"old\"\n")], &["written"]),
    ("decoy after", &[("mios.toml", "[identity]\nfullname=\"x\"\n[notes]\ntext=\"\"\"\n[identity]\ndefault_password=\"decoy\"\n\"\"\"\n")], &["written"]),
    ("shipped template", &[("mios.toml", "{SKEL}")], &["written"]),
    ("loose mode", &[("mios.toml", "[identity]\ndefault_password = {PW}\n")], &["written"]),
    ("loose mode inline", &[("mios.toml", "identity = { default_password = {PW} }\n")], &["written"]),
    ("nan", &[("mios.toml", "[identity]\nusername=\"op\"\n[other]\nnumber=nan\nnested=[nan, 1.0, true]\n")], &["written"]),
    ("fragments that agree or say nothing", &[("mios.toml", "[identity]\nusername = \"op\"\n"), ("mios.d/10-a.toml", "[identity]\ndefault_password = {PW}\n"), ("mios.d/20-b.toml", "[identity]\ndefault_password = \"\"\n"), ("mios.d/.hidden.toml", "[identity]\ndefault_password = \"hidden\"\n"), ("mios.d/x.conf", "[identity]\ndefault_password = \"conf\"\n")], &["written"]),
    ("current", &[("mios.toml", "[identity]\ndefault_password = {PW}\n")], &["unchanged"]),
    ("current inline", &[("mios.toml", "identity = { username = \"op\", default_password = {PW} }\n")], &["unchanged"]),
    ("current dotted", &[("mios.toml", "identity.default_password = {PW}\nidentity.username = \"op\"\n")], &["unchanged"]),
    ("inline", &[("mios.toml", "identity = { username = \"op\" }\n")], &["not a plain header table"]),
    ("inline with a password", &[("mios.toml", "identity = { default_password=\"old\" }\n")], &["not a plain header table"]),
    ("dotted", &[("mios.toml", "identity.username = \"op\"\n")], &["not a plain header table"]),
    ("dotted with a password", &[("mios.toml", "identity.default_password=\"old\"\n[other]\nkeep=1\n")], &["not a plain header table"]),
    ("too large", &[("mios.toml", "note=\"{BIG}\"\n")], &["grow past"]),
    ("another fragment wins", &[("mios.toml", "[identity]\nusername = \"op\"\ndefault_password = \"older\"\n"), ("mios.d/50-x.toml", "[identity]\ndefault_password = \"other\"\n")], &["shadows identity.default_password", "mios.d/50-x.toml", "update that fragment"]),
    ("fragment without a table", &[("mios.d/90-x.toml", "identity=\"scalar\"\n")], &["mios.d/90-x.toml"]),
    // From here on, root refuses to read the files too.
    ("unparsable", &[("mios.toml", "[identity\nusername = \"op\"\n")], &["does not parse as TOML (at line"]),
    ("unterminated", &[("mios.toml", "[identity]\ndefault_password=\"open\n")], &["does not parse as TOML"]),
    ("linked file", &[("outside/real.toml", "[identity]\n"), ("mios.toml", "->../../../outside/real.toml")], &["mios.toml", "symlink"]),
    ("linked mios", &[("outside/mios.toml", "[identity]\n"), ("home/.config/mios", "->../../outside")], &["mios", "symlinked"]),
    ("linked .config", &[("outside/mios/mios.toml", "[identity]\n"), ("home/.config", "->../outside")], &[".config", "symlinked"]),
    ("linked mios.d", &[("outside/x.toml", "[ai]\n"), ("mios.d", "->../../../outside")], &["mios.d", "symlinked"]),
    ("linked fragment", &[("outside/x.toml", "[ai]\n"), ("mios.d/30-x.toml", "->../../../../outside/x.toml")], &["mios.d/30-x.toml", "symlink"]),
    ("hard link", &[("mios.toml", "[identity]\n"), ("outside/alias.toml", "=")], &["singly linked file"]),
    ("pipe", &[("mios.toml", "|")], &["singly linked file"]),
    ("folder", &[("mios.toml", "/")], &["mios.toml", "NOT recorded"]),
    ("pipe as fragment", &[("mios.d/40-x.toml", "|")], &["mios.d/40-x.toml", "singly linked file"]),
    ("unparsable fragment", &[("mios.d/20-x.toml", "[identity\n")], &["mios.d/20-x.toml", "does not parse as TOML"]),
];
/// (card, edits that take one guard out of the writer): the card has to notice.
type Planted = (&'static str, &'static [Pair]);
#[rustfmt::skip]
const PLANTED: &[Planted] = &[
    ("no file", &[("os.fchmod(stream.fileno(), 0o600)", "os.fchmod(stream.fileno(), 0o644)")]),
    ("no file", &[(r#"python3 -I -c "$code" "$home"; then"#, r#"python3 -I -c "$code" "$home" "$USER_PASSWORD"; then"#)]),
    ("no file", &[(r#"    if ! printf '%s' "$USER_PASSWORD" | sudo"#, "    export X=\"$USER_PASSWORD\"\n    if ! printf '%s' \"$USER_PASSWORD\" | sudo")]),
    ("no file", &[(r#"log_ok "Operator credential recorded:"#, r#"log_ok "Operator credential recorded: ${USER_PASSWORD}"#)]),
    ("no identity", &[("yield text + sep + \"[identity]\"", "yield text.rstrip() + nl + nl + \"[identity]\"")]),
    ("decoys", &[(r#"return ("table", tuple(sorted((k, canon(v)) for k, v in value.items())))"#, "return ('table',)")]),
    ("replace", &[(r#"if isinstance(ident, dict) and "default_password" in ident:"#, "if False:")]),
    ("current", &[("if original and candidate == raw and stat.S_IMODE(original[1][4]) == 0o600:", "if False:")]),
    ("another fragment wins", &[("    if password_of(effective) != password:\n        raise Refusal(", "    if False:\n        raise Refusal(")]),
    ("fragments that agree or say nothing", &[("elif isinstance(value, str) and value == '' and left.get(key) not in (None, ''):", "elif False:")]),
    ("fragments that agree or say nothing", &[("if n.endswith('.toml') and not n.startswith('.')", "if True")]),
    ("linked mios", &[("os.O_DIRECTORY | os.O_NOFOLLOW", "os.O_DIRECTORY")]),
    ("nan", &[("if isinstance(value, float) and math.isnan(value):", "if False:")]),
    ("too large", &[("if len(candidate) > limit:", "if False:")]),
    ("control characters", &[(r#" || "${USER_PASSWORD}" =~ [[:cntrl:]] ]]; then"#, " ]]; then"), (" or any(ord(c) < 32 or ord(c) == 127 for c in password)", "")]),
];

fn record(writer: &str, home: &Path, secret: &str) -> Got<Done> {
    let call = "write_operator_credential operator";
    let run = sh(&format!("{ACCOUNT}{READ_PASSWORD}{writer}{call}"));
    let done = run.env("FIXTURE_HOME", home).input(secret).done()?;
    lacks(&said(&done), &["LEAKED"])?;
    if !secret.is_empty() {
        lacks(&said(&done), &[secret])?;
    }
    Ok(done)
}
fn not_recorded(done: &Done) -> Check {
    if done.code == 0 || !done.err.to_lowercase().contains("not recorded") {
        return Err(format!("not refused: {done:?}").into());
    }
    lacks(&done.out, &["[ OK ]"])
}
/// Whether the program that sets the login's password takes this one from the operator's file; None when it refuses the file.
fn root_takes(tree: &Path, secret: &str) -> Got<Option<bool>> {
    let (_keep, tools) = temp();
    let entry = format!("operator:x:0:0::{}/home:/bin/sh", tree.display());
    stand_in(&tools, "getent", &format!("#!/bin/sh\necho '{entry}'\n"));
    // The shipped settings hold much more and are slow to read thirty times.
    let mut settings: toml::Table = "security = {}\nidentity.username = \"operator\"".parse()?;
    let tier = setting(&["security", "operator_tier"]).clone();
    settings["security"]
        .as_table_mut()
        .unwrap()
        .insert("operator_tier".into(), tier);
    write(&tools.join("mios.toml"), &toml::to_string(&settings)?);
    let done = miosd("mios-credential")
        .args(["bake-hash"])
        .path_first(&tools)
        .env("MIOS_VENDOR_TOML", tools.join("mios.toml"))
        .env("MIOS_HOST_TOML", tools.join("none"))
        .done()?;
    if done.code == 3 {
        return Ok(None);
    }
    let salt = done.out.split('$').nth(2).ok_or(format!("{done:?}"))?;
    let hash = run("openssl").args(["passwd", "-6", "-salt", salt, "-stdin"]);
    Ok(Some(hash.input(secret).ok()? == done.out))
}
/// A table as text with its keys in order. As text, because nan is not equal to itself.
fn ordered(table: &toml::Table) -> String {
    let value = |value: &toml::Value| match value {
        toml::Value::Table(inner) => ordered(inner),
        other => format!("{other:?}"),
    };
    let rows: BTreeMap<&String, String> = table.iter().map(|(k, v)| (k, value(v))).collect();
    format!("{rows:?}")
}
/// Runs the writer over one card and says what it did wrong.
fn records(writer: &str, card: &Card, consumer: bool) -> Check {
    let (name, files, want) = card;
    let (_keep, tree) = temp();
    let (home, tier) = (tree.join("home"), tree.join(TIER));
    fs::create_dir(&home)?;
    let quoted = format!("\"{}\"", SECRET.replace('\\', "\\\\").replace('"', "\\\""));
    for (path, content) in *files {
        let below = path.starts_with("mios").then_some("home/.config/mios");
        let path = tree.join(below.unwrap_or_default()).join(path);
        fs::create_dir_all(path.parent().unwrap())?;
        match (*content, content.strip_prefix("->")) {
            (_, Some(target)) => symlink(target, path)?,
            ("=", _) => fs::hard_link(&tier, path)?,
            ("|", _) => drop(run("mkfifo").args([path]).ok()?),
            ("/", _) => fs::create_dir(path)?,
            _ => {
                let content = content.replace("{PW}", &quoted);
                let content = content.replace("{BIG}", &"x".repeat((1 << 20) - 20));
                let skel = text("etc/skel/.config/mios/mios.toml");
                write(&path, &content.replace("{SKEL}", skel));
                chmod(&path, if want[0] == "unchanged" { 0o600 } else { 0o644 });
            }
        }
    }
    let is = |good: bool, why: &str| if good { Ok(()) } else { Err(why.to_owned()) };
    let before = snapshot(&tree);
    let old = tier.is_file().then(|| fs::read_to_string(&tier));
    let old = old.transpose()?.unwrap_or_default();
    let done = record(writer, &home, SECRET)?;
    let after = snapshot(&tree);
    if !["written", "unchanged"].contains(&want[0]) {
        not_recorded(&done)?;
        has(&done.err, want)?;
        is(after == before, "a refusal changed the files")?;
        let at = |name: &str| CARDS.iter().position(|card| card.0 == name);
        if consumer && at(name) >= at("unparsable") {
            is(root_takes(&tree, SECRET)?.is_none(), "root reads it")?;
        }
        if consumer && *name == "another fragment wins" {
            let other = root_takes(&tree, "other")?;
            is(other == Some(true), "root takes another one")?;
        }
        return Ok(());
    }
    is(done.code == 0, &format!("{done:?}"))?;
    has(&done.out, &["[ OK ] Operator credential recorded"])?;
    let same = after == before;
    is(want[0] == "written" || same, "written again")?;
    let new = fs::read_to_string(&tier)?;
    let mut expected: toml::Table = old.parse()?;
    let empty = toml::Table::new().into();
    let identity = expected.entry("identity").or_insert(empty);
    let identity = identity.as_table_mut().unwrap();
    identity.insert("default_password".into(), SECRET.into());
    let got = ordered(&new.parse::<toml::Table>()?);
    is(got == ordered(&expected), "other values changed")?;
    let notes = old
        .lines()
        .filter_map(|line| line.find("# ").map(|at| &line[at..]));
    has(&new, &notes.collect::<Vec<_>>())?;
    let kept = old.contains("identity") || new.starts_with(&old);
    is(kept, "the old text was not kept")?;
    is(mode(&tier) == 0o600, "the file is not private")?;
    let ours = [&home.join(".config"), &home.join(".config/mios"), &tier];
    let others = |seen: &BTreeMap<PathBuf, String>| {
        let mut seen = seen.clone();
        seen.retain(|path, _| !ours.contains(&path));
        seen
    };
    is(others(&before) == others(&after), "another file changed")?;
    let again = record(writer, &home, SECRET)?;
    is(again.code == 0, "the second run failed")?;
    is(snapshot(&tree) == after, "a second run changed the files")?;
    if consumer {
        let read = root_takes(&tree, SECRET)?;
        is(read == Some(true), "root does not read it")?;
    }
    Ok(())
}
fn refuses_control_characters(writer: &str) -> Check {
    for secret in ["", "fixture\nline", "tab\there-7f3a", "fixture\u{7f}x"] {
        let (_keep, home) = temp();
        let done = record(writer, &home, secret)?;
        not_recorded(&done)?;
        has(&done.err, &["control character"])?;
        assert!(snapshot(&home).is_empty(), "{secret:?}");
    }
    Ok(())
}
fn credential() -> Check {
    let writer = installer("write_operator_credential");
    // Only root reads the operator's file the way the credential program does on a host.
    let consumer = is_root() && miosd("mios-credential").args(["--help"]).done()?.code != 127;
    for card in CARDS {
        records(&writer, card, consumer).map_err(|e| format!("{}: {e}", card.0))?;
    }
    refuses_control_characters(&writer)?;
    if !consumer {
        return skip("reading the credential back needs root and miosd");
    }
    Ok(())
}
fn credential_guards() -> Check {
    let whole = installer("write_operator_credential");
    for (name, edits) in PLANTED {
        let writer = edits.iter().fold(whole.clone(), |writer, (from, to)| {
            assert_eq!(writer.matches(from).count(), 1, "{from}");
            writer.replace(from, to)
        });
        let noticed = match CARDS.iter().find(|card| card.0 == *name) {
            Some(card) => records(&writer, card, false),
            None => refuses_control_characters(&writer),
        };
        assert!(noticed.is_err(), "{name} passes with {}", edits[0].1);
    }
    Ok(())
}
fn credential_twin() -> Check {
    let other = bootstrap()?;
    let name = "write_operator_credential";
    let other = functions(&fs::read_to_string(other.join(INSTALLER))?, name);
    assert!(other == installer(name), "the two writers differ");
    Ok(())
}
/// Every step of do_install_core before the credential is recorded, doing nothing.
const CORE: &str = r#"
for step in initialize_dynamic_branding require_root check_network install_prerequisites load_profile_defaults \
    launch_configurator gather_user_choices print_summary trigger_mios_install deploy_system_prompt \
    seed_user_skel_for_all_accounts install sleep; do eval "$step() { :; }"; done
apply_user_profile() { echo PROFILE-APPLIED; }
detect_host_kind() { echo fhs-fedora; }
prompt_yesno() { echo "PROMPT $2"; }
systemctl() { echo "SYSTEMCTL $*"; }
"#;

fn credential_failure() -> Check {
    let whole = installer(
        "write_operator_credential stage_user_profile_artifacts reboot_prompt do_install_core",
    );
    let install = |functions: &str, scene: &str| -> Got<Done> {
        let (_keep, dir) = temp();
        let home = dir.join("home");
        if scene != "no home" {
            fs::create_dir(&home)?;
        }
        if scene == "refused" {
            let fragment = home.join(".config/mios/mios.d/50-x.toml");
            write(&fragment, "[identity]\ndefault_password=\"other\"\n");
        }
        let set = "USER_PASSWORD=fixture-7f3a";
        let script = format!("{set}{ACCOUNT}{CORE}{functions}do_install_core fhs");
        let run = sh(&script);
        let done = run.env("FIXTURE_HOME", &home).done()?;
        lacks(&said(&done), &["fixture-7f3a"]).map(|()| done)
    };
    let good = install(&whole, "good")?;
    let all = "[ OK ] Operator credential recorded|PROMPT y|SYSTEMCTL reboot";
    ended(&good, 0, all)?;
    lacks(&good.err, &["NOT recorded"])?;
    let stops = |done: &Done| {
        let why = "Installation incomplete: operator credential NOT recorded";
        ended(done, 1, &format!("PROFILE-APPLIED|mios.html|{why}"))?;
        lacks(&done.out, &["[ OK ] Operator", "SYSTEMCTL", "PROMPT"])
    };
    stops(&install(&whole, "no home")?)?;
    let refused = install(&whole, "refused")?;
    has(&refused.err, &["The Linux login password was set"])?;
    stops(&refused)?;
    // A caller that ignores either failure is noticed.
    let write = "if ! write_operator_credential \"${LINUX_USER}\"; then";
    let ignored = "if ! { write_operator_credential \"${LINUX_USER}\" || true; }; then";
    let stage = "if ! stage_user_profile_artifacts; then";
    let unchecked = "if ! { stage_user_profile_artifacts || true; }; then";
    for planted in [swap(&whole, write, ignored), swap(&whole, stage, unchecked)] {
        let done = install(&planted, "refused")?;
        assert!(stops(&done).is_err(), "a planted caller passes");
    }
    Ok(())
}

/// The function with /etc/skel/.config and /etc/passwd below `root`, for one account with this home.
fn seeding(names: &str, root: &Path, home: &Path) -> String {
    let entry = format!("operator:x:1000:1000::{}:/bin/bash\n", home.display());
    write(&root.join("passwd"), &entry);
    let root = root.display();
    let whole = swap(
        &installer(names),
        "/etc/skel/.config",
        &format!("{root}/skel"),
    );
    whole.replace("/etc/passwd", &format!("{root}/passwd"))
}
fn operator_files() -> Check {
    let (_keep, root) = temp();
    let (home, fresh) = (root.join("home"), root.join("fresh"));
    let own = home.join(".config/mios");
    let card = "[identity]\ndefault_password=\"fixture\"\n[theme]\nname=\"custom\"\n";
    write(&own.join("mios.toml"), card);
    write(&own.join("mios.d/90-x.toml"), "[theme]\nmode=\"dark\"\n");
    for dir in [&home.join(".config"), &own, &own.join("mios.d")] {
        chmod(dir, 0o700);
    }
    fs::create_dir(&fresh)?;
    write(&root.join("skel/mios/mios.toml"), "[theme]\nname=\"x\"\n");
    let all = "seed_user_skel_for_all_accounts";
    let one = "stage_user_profile_artifacts";
    let whole = seeding(&format!("{all} {one}"), &root, &home);
    let before = snapshot(&home);
    for (home, call, writer, code, says) in [
        (&home, all, 37, 0, "Existing operator tier retained"),
        (&home, one, 0, 0, ""),
        (&home, one, 0, 0, ""),
        (&home, one, 37, 1, "NOT recorded|mios.html"),
        (&fresh, one, 0, 0, ""),
    ] {
        let writer = format!("write_operator_credential() {{ return {writer}; }}");
        let run = sh(&format!("{ACCOUNT}{writer}\n{whole}{call}"));
        ends(run.env("FIXTURE_HOME", home), code, says)?;
    }
    assert!(snapshot(&home) == before, "the operator's files changed");
    let copy = fs::read(fresh.join(".config/mios/mios.toml"))?;
    assert_eq!(copy, fs::read(root.join("skel/mios/mios.toml"))?);
    let modes = [".config", ".config/mios"].map(|dir| mode(&fresh.join(dir)));
    assert_eq!(modes, [0o700, 0o700]);
    Ok(())
}
const RACE: &str = r#"
as_user() { setpriv --reuid 1000 --regid 1000 --clear-groups "$@"; }
swap='[[ " $* " == *" -d "* ]] || { mv "$TIER" "$TIER.before"; ln -s "$OUTSIDE" "$TIER"; }; exec "$@"'
getent() { echo "operator:x:1000:1000::$FIXTURE_HOME:/bin/bash"; }
sudo() { shift 2; as_user env TIER="$TIER" OUTSIDE="$OUTSIDE" bash -c "$swap" _ "$@"; }
install() { bash -c "$swap" _ install "$@"; }
write_operator_credential() { :; }
LINUX_USER=operator
"#;
fn swapped_folder() -> Check {
    if !is_root() || !installed("setpriv") {
        return skip("dropping to another uid needs root and setpriv");
    }
    // The second pass of the staging is the other row's.
    let quiet = "seed_user_skel_for_all_accounts() { :; }\n";
    for (call, user, other) in [
        ("stage_user_profile_artifacts", "${LINUX_USER}", quiet),
        ("seed_user_skel_for_all_accounts", "$u", ""),
    ] {
        for by_root in [false, true] {
            let (_keep, root) = temp();
            let (home, outside) = (root.join("home"), root.join("outside"));
            let tier = home.join(".config/mios");
            fs::create_dir_all(&tier)?;
            chmod(&root, 0o755);
            for dir in [&home, &home.join(".config"), &tier] {
                chown(dir, Some(1000), Some(1000))?;
                chmod(dir, 0o700);
            }
            write(&outside.join("prompt.md"), "root's own");
            chmod(&outside, 0o700);
            chmod(&outside.join("prompt.md"), 0o600);
            write(&root.join("skel/mios/prompt.md"), "public default");
            let mut body = seeding(call, &root, &home);
            let copy = format!("sudo -u \"{user}\" install -m 0644");
            if by_root {
                body = swap(&body, &copy, "install -o 1000 -g 1000 -m 0644");
            }
            let before = snapshot(&outside);
            let run = sh(&format!("{RACE}{other}{body}{call}")).env("FIXTURE_HOME", &home);
            let done = run.env("TIER", &tier).env("OUTSIDE", &outside).done()?;
            assert!(tier.is_symlink(), "not swapped: {done:?}");
            assert_eq!(done.code == 0, by_root, "{call}: {done:?}");
            assert_eq!(snapshot(&outside) != before, by_root, "{call}: {done:?}");
        }
    }
    Ok(())
}
fn empty_overlay() -> Check {
    let tree = tree(&["automation/install-fhs.sh"]);
    let why = ["must run as root", "No overlay directories"][usize::from(is_root())];
    let script = tree.path().join("automation/install-fhs.sh");
    run("bash").args([script]).refused(why).map(drop)
}
fn package_lists() -> Check {
    let (_keep, dir) = temp();
    let host = "packages.gaming.enable = false\npackages.utils.pkgs = [\"jq\", \"fzf\"]\n";
    write(&dir.join("host"), host);
    let vendor = r#"[packages]
sections = ["utils"]
repos.pkgs = ["repo-release"]
windows.pkgs = ["Git.Git"]
gaming.pkgs = ["steam"]
utils.pkgs = ["jq"]
[packages.build-toolchain]
pkgs = [
  "rust",  # stage 55, the native build, needs it
  "cargo",
]
"#;
    write(&dir.join("vendor"), vendor);
    let lists = "_packages_matching get_packages_from_toml get_all_packages_except";
    let layers = format!("MIOS_TOML_LAYERS={0}/host:{0}/vendor", dir.display());
    for (call, want) in [
        ("get_all_packages_except", "cargo fzf jq rust"),
        ("get_packages_from_toml repos", "repo-release"),
        ("get_packages_from_toml absent", ""),
    ] {
        let done = sh(&format!("{layers}\n{}{call}", installer(lists))).done()?;
        let got: BTreeSet<&str> = done.out.split_whitespace().collect();
        assert_eq!(got, want.split_whitespace().collect(), "{call}: {done:?}");
        assert_eq!(done.code == 0, !want.is_empty(), "{call}");
    }
    Ok(())
}
fn core_dispatch() -> Check {
    let plan = |kind| run("bash").args([INSTALLER, "_install_core", "--type", kind, "--dry-run"]);
    for kind in ["fhs", "bootc"] {
        let says = format!("do_install_core {kind}|INSTALL_MODE={kind}");
        ends(plan(kind), 0, &says)?;
    }
    plan("invalid").refused("must be fhs or bootc")?;

    let (_keep, dir) = temp();
    let common = text("installation/mios-common.sh");
    let elevate = functions(common, "mios_self_elevate");
    let common = swap(common, &elevate, "mios_self_elevate() { :; }\n");
    write(&dir.join("mios-common.sh"), &common);
    let core = "do_install_core() { echo \"core=$1 mode=$INSTALL_MODE\"; return 37; }\n";
    let fixture = swap(text(INSTALLER), &installer("do_install_core"), core);
    let script = dir.join("mios-install.sh");
    write(&script, &fixture);
    let planned = run("bash")
        .args([&script])
        .args(["fedora", "--dry-run"])
        .ok()?;
    let command = planned.split_once("Command:").unwrap().1.trim();
    assert!(command.ends_with("_install_core fhs"), "{command}");
    ends(run("bash").args(["-c", command]), 37, "core=fhs mode=fhs")?;
    let call = "_install_core) resolve_install_core ";
    let missing = swap(&fixture, call, "_install_core) missing_core ");
    write(&script, &missing);
    let broken = ends(run("bash").args(["-c", command]), 127, "missing_core")?;
    lacks(&broken.out, &["core=fhs"])
}
fn no_dead_names() -> Check {
    let dangling = |text: &str, root: &Path| {
        ["build-mios.sh", "install.sh"].into_iter().any(|name| {
            let cited = Regex::new(&format!(r"(^|[^\w.-]){}", regex::escape(name))).unwrap();
            cited.is_match(text) && !root.join(name).exists()
        })
    };
    assert!(!dangling(text(INSTALLER), repo()));
    let (_keep, dir) = temp();
    assert!(dangling("see build-mios.sh", &dir) && !dangling("see mios-install.sh", &dir));
    write(&dir.join("build-mios.sh"), "");
    assert!(!dangling("see build-mios.sh", &dir));
    let help = run("bash").args([INSTALLER, "--help"]);
    ends(help, 0, "unified MiOS provisioning dispatcher").map(drop)
}
fn password_prompt() -> Check {
    let prompt = format!("MIOS_PROMPT_TIMEOUT=1\n{}", installer("prompt_password"));
    let ask = |call: &str, input: &str, code: i32, want: &str| -> Check {
        let done = sh(&format!("{prompt}{call}")).input(input).done()?;
        let got = (done.code, &*done.out);
        assert_eq!(got, (code, want), "{call} {input:?}: {done:?}");
        match want.trim_end_matches('\n') {
            "" => Ok(()),
            word => lacks(&done.err, &[word]),
        }
    };
    let set = "IFS= read -r -d '' MIOS_PASSWORD || :\nprompt_password Password";
    for word in ["-n", "-e", "-E", " -n ", "fixture\\literal"] {
        let line = format!("{word}\n");
        ask(set, word, 0, &line)?;
        ask("prompt_password Password", &line.repeat(2), 0, &line)?;
    }
    for (input, want) in [("\n", "first\n"), ("", "first\n"), ("own\nown\n", "own\n")] {
        ask("prompt_password Password first", input, 0, want)?;
    }
    ask("prompt_password Password", "", 1, "")
}
fn fedora_host() -> Check {
    has(text("Containerfile"), &["mios-mcp-server --install-native"])?;
    let trigger = installer("trigger_mios_install");
    let at = |what| trigger.find(what).unwrap();
    assert!(at("prepare_fedora_host || return 1") < at("if ! systemd-sysusers"));

    // Nothing is built yet when the login is named, so a bare copy of the shipped program must do it alone.
    const LOGIN: &str = "usr/libexec/mios/user/uid_enforce.py";
    let program = fs::symlink_metadata(repo().join(LOGIN))?;
    assert!(program.is_file() && program.mode() & 0o111 != 0);
    let checkout = tree(&[LOGIN]);
    let (_keep, dir) = temp();
    let (passwd, group) = (dir.join("etc/passwd"), dir.join("etc/group"));
    let accounts = "root:x:0:0::/root:/bin/bash\nanna:x:1000:1000::/home/anna:/bin/bash\n";
    write(&passwd, accounts);
    write(&group, "wheel:x:10:anna\nanna:x:1000:\n");
    let python = run("python3")
        .args(["-c", "import sys; print(sys.executable)"])
        .ok()?;
    fs::create_dir(dir.join("bin"))?;
    symlink(python.trim(), dir.join("bin/python3"))?;
    let claim = installer("claim_login");
    let here = "\"${LINUX_USER}\" --root \"$MACHINE\" &&";
    let here = swap(&claim, "\"${LINUX_USER}\" &&", here);
    run("/bin/bash")
        .args(["-c", &format!("{LOG}LINUX_USER=person\n{here}claim_login")])
        .env("PATH", dir.join("bin"))
        .env("ROOT", checkout.path())
        .env("MACHINE", &dir)
        .ok()?;
    let entry = "\nperson:x:1000:1000::/home/anna:/bin/bash\n";
    has(&fs::read_to_string(passwd)?, &[entry])?;
    let group = fs::read_to_string(group)?;
    assert_eq!(group, "wheel:x:10:person\nperson:x:1000:\n");

    const BUILD: &str = "automation/55-native-build.sh";
    const SERVER: &str = "usr/libexec/mios/mios-mcp-server";
    const RUNNER: &str = "automation/mios-apply";
    assert!(repo().join(BUILD).is_file());
    let body = claim.replace("${ROOT}/", "/") + &installer("prepare_fedora_host");
    let ours = Regex::new(r"(^|[\s!\x22])/(usr|automation)/").unwrap();
    assert_eq!(ours.find_iter(&body).count(), 4, "{body}");
    #[rustfmt::skip]
    let steps = [
        ("identity", "identity person"),
        ("uid_enforce.py", "login person"),
        ("55-native-build.sh", "build"),
        ("mios-mcp-server", "mcp person --install-native --source-root /"),
        ("", ""),
    ];
    // A machine whose programs know the stage runner does not build them; one with older programs does.
    for steps in [steps.to_vec(), [&steps[..2], &steps[3..]].concat()] {
        for (last, (failing, _)) in steps.iter().enumerate() {
            let (_keep, root) = temp();
            let program = |path: &str, does: &str| {
                let end = "[[ \"$FAIL\" != \"${0##*/}\" ]]";
                stand_in(&root, path, &format!("#!/bin/bash\necho {does}\n{end}\n"));
            };
            let knows = if steps.len() == 5 {
                "exit 2"
            } else {
                "[ $* = --list-stages ]"
            };
            stand_in(&root, RUNNER, &format!("#!/bin/bash\n{knows}\n"));
            program(SERVER, "mcp $MIOS_IDENTITY_USERNAME $*");
            program(LOGIN, "login $*");
            program(BUILD, "build");
            // Every program is a stand-in: the real ones would rename the login of this machine.
            let body = ours.replace_all(&body, format!("${{1}}{}/$2/", root.display()));
            let set = format!("FAIL='{failing}' LINUX_USER=person; export FAIL");
            let host = "write_host_identity() { echo \"identity $1\"; [[ $FAIL != identity ]]; }";
            let done = sh(&format!("{set}\n{host}\n{body}prepare_fedora_host")).done()?;
            let want: String = steps[..=last]
                .iter()
                .map(|step| format!("{}\n", step.1))
                .collect();
            assert_eq!(done.out.trim_end(), want.trim_end(), "{failing}: {done:?}");
            assert_eq!(done.code == 0, failing.is_empty(), "{failing}: {done:?}");
        }
    }
    Ok(())
}
fn prompt_defaults() -> Check {
    let body = installer(
        "toml_get toml_get_array_csv resolve_profile_layers toml_get_layered pick_ai_model_by_ram load_profile_defaults",
    );
    let body = swap(&body, "/usr/share/mios/mios.toml", "/nonexistent");
    let (_keep, root) = temp();
    let card = "[identity]\nusername = \"a\"\nhostname = \"b\"\ndefault_password = \"c\"\n";
    write(&root.join("mios.toml"), card);
    let set = "MIOS_REPO= BOOTSTRAP_REPO= DEFAULT_PASSWORD= PROFILE_CARD=/nonexistent";
    let show =
        "load_profile_defaults >/dev/null; echo $DEFAULT_USER $DEFAULT_HOST $DEFAULT_PASSWORD";
    let out = sh(&format!("{set}\n{body}{show}"))
        .env("ROOT", &root)
        .ok()?;
    assert_eq!(out, "a b c\n");
    Ok(())
}
fn host_name() -> Check {
    let default = Regex::new(r#""\$CURRENT" == "([^"]+)""#).unwrap();
    let known = default.captures_iter(text("usr/libexec/mios/role-apply"));
    let known: Vec<&str> = known.map(|found| found.get(1).unwrap().as_str()).collect();
    let host = setting(&["identity", "hostname"]).as_str().unwrap();
    assert!(known.contains(&host), "{host} is not among {known:?}");
    Ok(())
}
fn elevation() -> Check {
    let mut lines = text(INSTALLER).lines();
    let call = lines
        .find(|line| line.starts_with("    mios_self_elevate "))
        .unwrap();
    let (_keep, dir) = temp();
    let script = dir.join("mios-install.sh");
    write(&script, "echo \"root: $*\"\n");
    chmod(&script, 0o644);
    let set = "set -e; mios_self_elevate() { \"$@\"; }; ORIG_ARGS=(fedora --unattended)";
    let run = run("bash").args(["-c", &format!("{set}\n{call}")]);
    assert_eq!(run.args([&script]).ok()?, "root: fedora --unattended\n");
    Ok(())
}
const PROFILE: &str = r#"
hostnamectl() { :; }; chpasswd() { cat >/dev/null; }; log_info() { :; }; log_ok() { :; }
write_host_identity() { mkdir -p "$PROFILE_DIR/mios.d"; }
claim_login() { echo "claim $LINUX_USER"; }
getent() { if [[ "$1" == group ]]; then [[ "$2" == wheel || "$2" == kvm ]]; else echo "x:x:1000:1000::$PROFILE_DIR:/bin/bash"; fi; }
id() { [[ -n "$EXISTS" ]]; }
useradd() { echo "useradd $*"; }; usermod() { echo "usermod $*"; }
PROFILE_FILE="$PROFILE_DIR/install.env" PROFILE_CARD=/nonexistent LINUX_USER=person HOSTNAME_VAL=mios USER_FULLNAME=Person
DEFAULT_USER_GROUPS=wheel,libvirt,kvm,docker DEFAULT_USER_SHELL=/bin/bash SSH_KEY_PATH= GH_TOKEN= TAILSCALE_KEY=fixture-key
INSTALL_MODE=bootc IMAGE_TAG= AI_MODEL_VAL=m AI_EMBED_VAL=e USER_PASSWORD=fixture
"#;
fn login_and_tailnet() -> Check {
    let body = installer("write_tailscale_key apply_user_profile");
    let body = body.split_once("log_ok \"Profile env written").unwrap().0;
    for (exists, want) in [
        (
            "",
            "useradd -u 1000 -m -G wheel,kvm -s /bin/bash -c Person person",
        ),
        ("1", "usermod -aG wheel,kvm person"),
    ] {
        let (_keep, dir) = temp();
        let script = format!("EXISTS={exists}{PROFILE}{body}\n}}\napply_user_profile");
        let run = sh(&script);
        let done = ends(run.env("PROFILE_DIR", &dir), 0, "")?;
        let want = format!("claim person\n{want}\n");
        assert!(done.out.starts_with(&want), "{done:?}");
        lacks(&said(&done), &["fixture-key"])?;
        let key = dir.join("tailscale-auth-key");
        assert_eq!(fs::read_to_string(&key)?, "fixture-key\n");
        assert_eq!(mode(&key), 0o600);
        let card = fs::read_to_string(dir.join("mios.d/11-tailscale-key.toml"))?;
        let want = format!("tailscale.auth_key_file = {key:?}");
        assert_eq!(card.parse::<toml::Table>()?, want.parse()?);
    }
    // Nothing joins the tailnet while its daemon is off.
    let preset = text("usr/lib/systemd/system-preset/90-mios.preset");
    has(preset, &["\nenable tailscaled.service\n"])?;
    lacks(preset, &["\ndisable tailscaled.service\n"])
}
fn bootc_profile() -> Check {
    let (_keep, dir) = temp();
    stand_in(&dir, "bootc", "#!/bin/bash\necho '{\"booted\": {}}'\n");
    let plan = run("bash").args([INSTALLER, "bootc", "--dry-run"]);
    has(&plan.path_first(&dir).ok()?, &["_install_core bootc"])
}
fn first_packages() -> Check {
    let first = words(setting(&["packages", "repos", "pkgs"]));
    let offered = first.iter().all(|name| !name.starts_with("rpmfusion"));
    assert!(offered && !first.is_empty(), "{first:?}");
    Ok(())
}
fn malformed_password() -> Check {
    let body = installer("apply_user_profile");
    let stub = "log_phase() { echo CHANGING; exit 88; }\n";
    let apply = |password: &str, code: i32, says: &str| {
        let run = sh(&format!("{stub}{READ_PASSWORD}{body}apply_user_profile"));
        ends(run.input(password), code, says)
    };
    for password in [
        "",
        "fixture\nroot:fixture",
        "fixture\rcontrol",
        "fixture\tcontrol",
    ] {
        let done = apply(password, 1, "before changing the Linux account")?;
        lacks(&done.out, &["CHANGING"])?;
        assert!(password.is_empty() || !done.err.contains(password));
    }
    apply("-n", 88, "CHANGING").map(drop)
}
const TRIGGER: &str = r#"
step() { echo "$*" >> "$TRACE"; [[ "$FAIL" != "$1" ]]; }
spin_start() { :; }; spin_stop() { :; }; prepare_fedora_host() { :; }
git() { [[ "$*" != *ls-files* ]] || step ls-files; }
mios_root_merge() { step merge "$@"; }
mios_apply_unit_presets() { step presets "$@"; }
cp() { step copy "$@" && command cp "$1" "$2" "$FIXTURE$3"; }
dnf5() {
    local what=makecache
    [[ "$*" != *fixture-repo* ]] || what=repos
    [[ "$*" != *fixture-system* ]] || what=packages
    step $what dnf "$@"
}
rpm() { echo "no package provides fixture-system"; return 1; }
systemd-sysusers() { step sysusers; }
systemd-tmpfiles() { step tmpfiles; }
systemctl() { [[ "$1" != daemon-reload ]] || step reload; }
chmod() { step MUTATION; }; find() { step MUTATION; }
_resolve_mios_toml() { echo "$FIXTURE/mios.toml"; }
get_packages_from_toml() { [[ "$FAIL" != no-repos ]] && echo fixture-repo; }
get_all_packages_except() { [[ "$FAIL" != no-packages ]] || return 48; [[ "$FAIL" == empty ]] || echo fixture-system; }
INSTALL_MODE=fhs MIOS_REPO=fixture-repository BOOTSTRAP_REPO="$FIXTURE/bootstrap" DEFAULT_BRANCH=main MIOS_FHS_TOTAL_ROOT_MERGE=1
"#;
#[rustfmt::skip]
const FAILURES: &[Pair] = &[
    ("merge", "Failed to merge mios.git"),
    ("ls-files", "does not track the SSOT"),
    ("copy", "Failed to apply bootstrap overlay"),
    ("no-repos", "Failed to resolve repository packages"),
    ("repos", "Repository package installation failed"),
    ("makecache", "Repository metadata refresh failed"),
    ("no-packages", "Failed to resolve system packages"),
    ("empty", "No system packages resolved"),
    ("packages", "System package installation failed"),
    ("system-sync-env.sh", "Environment synchronization failed"),
    ("sysusers", "System user provisioning failed"),
    ("tmpfiles", "Persistent directory provisioning failed"),
    ("refused", "install stages could not be run"),
    ("miosd", "Native runtime catalog is incomplete"),
    ("presets", "MiOS unit enablement failed"),
    ("reload", "Systemd daemon reload failed"),
    ("stages", "Some MiOS stages failed"),
];
fn step_failures() -> Check {
    let mut body = installer("trigger_mios_install");
    for path in [
        "/usr/libexec/mios/system-sync-env.sh",
        "/usr/libexec/mios/miosd",
        "/automation/mios-apply --apply ||",
    ] {
        body = swap(&body, path, &format!("$FIXTURE{path}"));
    }
    let (_keep, root) = temp();
    let (libexec, trace) = (root.join("usr/libexec/mios"), root.join("trace"));
    fs::create_dir_all(root.join("etc"))?;
    fs::create_dir_all(root.join("bootstrap/etc"))?;
    let step = "echo \"${0##*/} $*\" >> \"$TRACE\"; [[ \"$FAIL\" != \"${0##*/}\" ]]";
    for tool in ["system-sync-env.sh", "miosd"] {
        stand_in(&libexec, tool, &format!("#!/bin/bash\n{step}\n"));
    }
    let runner = "#!/bin/bash\n[[ \"$FAIL\" != refused ]] || exit 1\necho \"stages $*\" >> \"$TRACE\"; [[ \"$FAIL\" != stages ]] || exit 3\n";
    stand_in(&root, "automation/mios-apply", runner);
    let shipped = [("config.toml", 0o644), ("tool", 0o755)];
    for (name, bits) in shipped {
        let file = root.join("bootstrap/usr/libexec/mios").join(name);
        write(&file, "fixture\n");
        chmod(&file, bits);
    }
    let go = |fail: &str, code: i32, says: &str| -> Got<(Done, String)> {
        write(&trace, "");
        let run = sh(&format!("{TRIGGER}{body}trigger_mios_install")).env("FIXTURE", &root);
        let done = ends(run.env("TRACE", &trace).env("FAIL", fail), code, says)?;
        let steps = fs::read_to_string(&trace)?;
        lacks(&steps, &["MUTATION"])?;
        Ok((done, steps))
    };
    let all = "FHS system init complete|No repository offers: fixture-system";
    let (_, steps) = go("", 0, all)?;
    let order = [
        "merge / fixture-repository main",
        "copy -a",
        "repos dnf install -y fixture-repo",
        "makecache dnf makecache --refresh",
        "packages dnf install -y --best --skip-unavailable fixture-system",
        "system-sync-env.sh",
        "sysusers",
        "tmpfiles",
        "stages --apply",
        "miosd native-runtime-check --root /",
        "presets /",
        "reload",
    ];
    has(&steps, &order)?;
    assert!(order.map(|step| steps.find(step)).is_sorted(), "{steps}");
    for (name, bits) in shipped {
        assert_eq!(mode(&libexec.join(name)), bits, "{name}");
    }
    for (fail, why) in FAILURES {
        let (done, steps) = go(fail, if *fail == "stages" { 3 } else { 1 }, why)?;
        // A failed stage does not keep the installed units disabled.
        assert!(*fail != "stages" || steps.contains("presets /"));
        lacks(&done.out, &["FHS system init complete"])?;
    }
    Ok(())
}
/// The check that ends an installation. Every other shape it refuses: mios-build, verification.rs.
fn native_check() -> Check {
    let root = tree(&["usr/share/mios/mios.toml"]);
    let check = || {
        let check = native("miosd").args(["native-runtime-check", "--root"]);
        check.args([root.path()])
    };
    if check().done()?.code == 127 {
        return skip("no built miosd");
    }
    let missing = check().refused("installed native")?;
    let program = Regex::new(r"artifact (\S+): No such file")?;
    let program = program.captures(&missing).ok_or(missing.clone())?;
    let program = Path::new(program.get(1).unwrap().as_str());
    fs::create_dir_all(program.parent().unwrap())?;
    fs::copy("/bin/ls", program)?;
    check().refused("PT_INTERP").map(drop)
}

/// What the preset files say about each unit; the first line about it counts.
fn roster(scope: &str) -> BTreeMap<&'static str, bool> {
    let mut units = BTreeMap::new();
    let mut presets = files(&format!(
        r"^usr/lib/systemd/{scope}-preset/[^/]*mios[^/]*\.preset$"
    ));
    presets.sort_unstable();
    for line in presets.iter().flat_map(|file| text(file).lines()) {
        let words: Vec<&str> = line.split_whitespace().collect();
        if let [what @ ("enable" | "disable"), unit, ..] = words[..] {
            units.entry(unit).or_insert(what == "enable");
        }
    }
    units
}
/// How often a unit is preset, moved units and refused settings: port::mios_unit_presets in miosd.
fn unit_presets() -> Check {
    let hold = words(setting(&["security", "preset_hold", "units"]));
    let system = roster("system");
    let known = hold.iter().all(|unit| system.contains_key(unit));
    assert!(known, "held units without a preset");
    // The role engine picks the role target: one the presets enable would conflict with it at every boot.
    for (unit, on) in &system {
        if *on && unit.ends_with(".target") {
            let target = fs::read_to_string(repo().join("usr/lib/systemd/system").join(unit))?;
            lacks(&target, &["Conflicts=mios-"]).map_err(|e| format!("{unit}: {e}"))?;
        }
    }
    let tool = "/usr/libexec/mios/mios-unit-presets";
    for (script, call) in [
        (INSTALLER, format!("{tool} --root")),
        ("usr/libexec/mios/role-apply", format!("{tool} ||")),
        (
            "usr/bin/mios-pull",
            "/usr/libexec/mios/role-apply --no-start".into(),
        ),
    ] {
        has(text(script), &[&call])?;
    }

    if !installed("systemctl") || miosd("mios-unit-presets").args(["--help"]).done()?.code == 127 {
        return skip("the roster needs systemctl and miosd");
    }
    let (_keep, root) = temp();
    let lib = root.join("usr/lib/systemd");
    fs::create_dir_all(&lib)?;
    fs::create_dir(root.join("etc"))?;
    let parts = ["system", "user", "system-preset", "user-preset"];
    let parts = parts.map(|part| repo().join("usr/lib/systemd").join(part));
    run("cp").args(["-a"]).args(parts).args([&lib]).ok()?;
    let systemctl = |args: &[&str]| {
        let here = format!("--root={}", root.display());
        run("systemctl").args([here]).args(args).limit(120)
    };
    let states = |scope: &str, units: &[&'static str]| -> Got<BTreeMap<&'static str, String>> {
        let done = systemctl(&[&[scope, "is-enabled", "--"], units].concat()).done()?;
        let states = done.out.lines().map(str::to_owned);
        Ok(units.iter().copied().zip(states).collect())
    };
    let apply = |root: &Path| {
        miosd("mios-unit-presets")
            .args(["--root".as_ref(), root.as_os_str()])
            .env("MIOS_VENDOR_TOML", repo().join("usr/share/mios/mios.toml"))
            .env("MIOS_HOST_TOML", "/nonexistent/mios.toml")
            .env("MIOS_HOST_TOML_D", "/nonexistent/mios.d")
            .limit(300)
    };
    let mut checked = Vec::new();
    for (scope, flag) in [("system", "--system"), ("user", "--global")] {
        let mut on = roster(scope);
        on.retain(|unit, _| lib.join(scope).join(unit).exists());
        let before = states(flag, &on.keys().copied().collect::<Vec<_>>())?;
        let none = !before.values().any(|state| state == "enabled");
        assert!(none, "{before:?}");
        // A template without DefaultInstance= has nothing to enable.
        on.retain(|unit, _| before[unit] == "disabled" && !unit.contains("@."));
        for (unit, on) in on.iter_mut() {
            *on &= !hold.contains(unit);
        }
        assert!(on.values().any(|on| *on));
        checked.push((flag, on));
    }
    // A unit the host itself turned on stays on: it may be the only way in.
    let host = lib.join("system/tailscaled.service");
    let unit = "[Service]\nExecStart=/bin/true\n[Install]\nWantedBy=multi-user.target\n";
    write(&host, unit);
    systemctl(&["enable", "tailscaled.service"]).ok()?;
    let mut held = hold.clone();
    held.retain(|unit| checked[0].1.contains_key(unit));
    assert!(!held.is_empty());
    ends(apply(&root), 0, &held.join("|"))?;
    for (flag, on) in &checked {
        for (unit, state) in states(flag, &on.keys().copied().collect::<Vec<_>>())? {
            assert_eq!(state == "enabled", on[unit], "{unit}: {state}");
        }
    }
    // Switched off by the owner, it stays off, also when an update moves it to another target.
    systemctl(&["disable", "mios-role.service"]).ok()?;
    let role = lib.join("system/mios-role.service");
    let moved = fs::read_to_string(&role)? + "\n[Install]\nWantedBy=getty-pre.target\n";
    write(&role, &moved);
    ends(apply(&root), 0, "")?;
    let after = states("--system", &["mios-role.service", "tailscaled.service"])?;
    let after: Vec<String> = after.into_values().collect();
    assert_eq!(after, ["disabled", "enabled"]);
    // A root without any of these units is an error, not a success with nothing to do.
    let (_keep, empty) = temp();
    let absent = "enable mios-absent.service\n";
    let preset = "usr/lib/systemd/system-preset/90-mios.preset";
    write(&empty.join(preset), absent);
    ends(apply(&empty), 1, "no MiOS preset roster unit").map(drop)
}
const TRUST: &str = r#"
trusted=0 NS=run
warn() { echo "WARN $*"; }
sleep() { trusted=$((trusted + 1)); }
run() {
    case "$*" in
        "systemctl -q is-active fapolicyd.service") [[ "$ACTIVE" == 1 ]] ;;
        */mios-unit-presets*) (( trusted > 2 )) && echo "presets can run" >&2 ;;
        *) echo "$*" >&2; [[ "$*" != "$FAILS"* ]] ;;
    esac
}
"#;
fn trust_refresh() -> Check {
    let pull = text("usr/bin/mios-pull");
    let at = |what| pull.find(what).unwrap();
    assert!(at("\n    trust_new_programs") < at("/usr/libexec/mios/role-apply --no-start"));
    let body = functions(pull, "trust_new_programs");
    let refresh = "/usr/libexec/mios/miosd harden --refresh-trust-only\n";
    let both = &format!("{refresh}fapolicyd-cli --update\n");
    for (active, fails, want) in [(0, "none", ""), (1, "none", both), (1, "/usr", refresh)] {
        let set = format!("ACTIVE={active} FAILS={fails}");
        let run = sh(&format!("{set}{TRUST}{body}trust_new_programs; echo done"));
        let done = ends(run, 0, "done")?;
        assert_eq!(done.err, want);
        assert_eq!(done.out.contains("WARN"), fails != "none");
    }
    Ok(())
}
fn prerequisites() -> Check {
    let body = installer("resolve_target_prereqs");
    let stubs = r#"
rpm() { [[ " $MISSING " != *" $2 "* ]]; }
dnf() { echo "dnf $*"; [[ "$DNF" == works ]]; }
id() { echo 0; }
"#;
    #[rustfmt::skip]
    let hosts = [
        ("bootc", true, "", "", "works", 0, "RAN"),
        ("bootc", true, "git", "", "works", 1, "image-mode host lacks git|layer them into the image"),
        ("fedora", false, "git", "", "works", 0, "dnf install -y git cargo rust\n|RAN"),
        ("fedora", false, "podman", "cargo() { :; }", "works", 0, "dnf install -y podman\n|RAN"),
        ("fedora", false, "podman", "cargo() { :; }", "fails", 1, "Failed to install prerequisites for target 'fedora': podman"),
    ];
    for (target, image, missing, compiler, dnf, code, says) in hosts {
        let marker = if image { "/" } else { "/dev/null/none" };
        let set = format!("MISSING={missing} DNF={dnf} MIOS_OSTREE_BOOTED_MARKER={marker}");
        let call = format!("resolve_target_prereqs {target}; echo RAN");
        let script = format!("{LOG}{set}{stubs}{compiler}\n{body}{call}");
        // No program of this machine is on PATH.
        let run = run("/bin/bash")
            .args(["-c", &script])
            .env("PATH", "/nonexistent");
        let done = ends(run, code, says)?;
        assert_eq!(done.out.contains("RAN"), code == 0, "{done:?}");
        assert_eq!(done.out.contains("dnf "), !image, "{done:?}");
        assert!(!image || !said(&done).contains("cargo"), "{done:?}");
    }
    Ok(())
}
fn os_release() -> Check {
    let body = installer("detect_host_kind mios_os_release_kind do_install_core");
    assert_eq!(body.matches("/etc/os-release").count(), 1);
    let body = body.replace("/etc/os-release", "\"$OS_RELEASE\"");
    let stubs = r#"
for step in check_network install_prerequisites load_profile_defaults launch_configurator gather_user_choices print_summary \
    trigger_mios_install deploy_system_prompt apply_user_profile stage_user_profile_artifacts reboot_prompt dnf dnf5 git; do
    eval "$step() { echo 'CHANGE $step'; exit 44; }"
done
initialize_dynamic_branding() { :; }; require_root() { :; }; bootc() { return 1; }
"#;
    let yes = "Detected host: fhs-fedora|CHANGE check_network";
    let no = "Host is not Fedora";
    #[rustfmt::skip]
    let hosts = [
        ("ID=fedora\nVERSION_ID=44\nPLATFORM_ID=\"platform:f44\"\n", yes),
        ("ID=fedora\nVERSION_ID=45\n", yes),
        ("ID=mios\nID_LIKE=\"fedora coreos\"\nPLATFORM_ID=\"platform:f44\"\n", yes),
        ("ID=ubuntu\nID_LIKE=debian\nVERSION_ID=\"24.04\"\n", no),
        ("ID=\"rhel\"\nID_LIKE=\"fedora\"\nPLATFORM_ID=\"platform:el9\"\n", no),
        ("ID=notfedora\nPLATFORM_ID=\"platform:f44\"\n", no),
        ("ID=fedora\n", no),
        ("", no),
        ("missing", no),
    ];
    for (release, says) in hosts {
        let (_keep, dir) = temp();
        let file = dir.join("os-release");
        if release != "missing" {
            write(&file, release);
        }
        let run = sh(&format!("{stubs}{body}do_install_core fhs")).env("OS_RELEASE", &file);
        let done = ends(run, if says == yes { 44 } else { 1 }, says)?;
        assert_eq!(done.out.contains("CHANGE"), says == yes, "{done:?}");
    }
    Ok(())
}

/// The mios-bootstrap checkout: MIOS_BOOTSTRAP_ROOT, or the folder beside this one. Without it the case is skipped.
fn bootstrap() -> Got<PathBuf> {
    let named = std::env::var_os("MIOS_BOOTSTRAP_ROOT").map(PathBuf::from);
    for place in [named, Some(repo().join("../mios-bootstrap"))]
        .into_iter()
        .flatten()
    {
        if place.join("field/MiOS-Field.sh").is_file() {
            return Ok(place);
        }
    }
    Err(skip("no mios-bootstrap checkout (MIOS_BOOTSTRAP_ROOT)").unwrap_err())
}
/// Programs that stop a loop and every download, and scripts nothing may run.
#[rustfmt::skip]
const SHIMS: &[Pair] = &[
    ("shims/git", "case \"$*\" in *https://*|*ssh://*) exit 23;; esac\nexec /usr/bin/git \"$@\""),
    ("shims/bash", "export DEPTH=$(( ${DEPTH:-0} + 1 ))\n[ $DEPTH -le 8 ] || exit 99\nexec /usr/bin/bash \"$@\""),
    ("shims/curl", "[[ \"$*\" == *raw.githubusercontent.com/mios-developer/mios-bootstrap/main/install.sh* ]] || exit 22\ncat \"$SERVED\""),
    ("shims/bootc", "exit 1"),
    ("elsewhere/install.sh", "echo SHADOW; exit 88"),
    ("elsewhere/field/MiOS-Field.sh", "echo SHADOW; exit 88"),
    ("outside", "echo SHADOW; exit 88"),
];
/// A copy of mios-bootstrap whose installer only reports.
struct Launch(tempfile::TempDir);
impl Launch {
    fn new() -> Got<Launch> {
        let from = bootstrap()?;
        let here = Launch(tempfile::tempdir()?);
        fs::create_dir(here.at("tree"))?;
        let copy = "cp -a bootstrap.sh install.sh build-mios.sh field installation";
        let copy = format!("{copy} '{}'", here.at("tree"));
        run("sh").args(["-c", &copy]).dir(&from).ok()?;
        here.publish("echo \"INSTALLER target=$1\"; shift; printf 'ARG:%s\\n' \"$@\"; exit 37\n")?;
        for (name, script) in SHIMS {
            stand_in(here.0.path(), name, &format!("#!/usr/bin/bash\n{script}\n"));
        }
        Ok(here)
    }
    fn uri(&self) -> String {
        format!("file://{}", self.at("tree"))
    }
    fn at(&self, path: &str) -> String {
        format!("{}/{path}", self.0.path().display())
    }
    fn publish(&self, script: &str) -> Check {
        let tree = self.0.path().join("tree");
        write(&tree.join("installation/mios-install.sh"), script);
        let user = "git -c user.name=x -c user.email=x@example.invalid";
        let commit = format!("git init -qb main && git add -A && {user} commit -qm x");
        run("sh").args(["-c", &commit]).dir(&tree).ok().map(drop)
    }
    /// Starts an entry in a folder with other scripts: piped, as the text of bash -c, or as a file with
    /// arguments. `repo` and `clone` are the repository and the folder for its clone.
    fn start(&self, entry: &str, how: &[&str], repo: &str, clone: &str) -> Got<Done> {
        let path = self.at(&format!("tree/{entry}"));
        let mut run = run("bash").path_first(Path::new(&self.at("shims")));
        run = run
            .dir(Path::new(&self.at("elsewhere")))
            .env("SERVED", self.at("tree/install.sh"));
        if !repo.is_empty() {
            run = run
                .env("MIOS_BOOTSTRAP_REPO", repo)
                .env("MIOS_BOOTSTRAP_ROOT", self.at(clone));
        }
        run = match how {
            ["piped"] => run.input(&fs::read_to_string(path)?),
            ["-c"] => run.args(["-c", &fs::read_to_string(path)?]),
            args => run.args([&*path]).args(args),
        };
        let done = run.done()?;
        assert!(!done.out.contains("SHADOW"), "{entry} {how:?}: {done:?}");
        Ok(done)
    }
    fn reaches(&self, entry: &str, how: &[&str], repo: &str, clone: &str) -> Check {
        let done = self.start(entry, how, repo, clone)?;
        ended(&done, 37, "INSTALLER target=fedora")
    }
    fn stops(&self, entry: &str, how: &[&str], repo: &str, clone: &str) -> Check {
        let done = self.start(entry, how, repo, clone)?;
        if [0, 37, 88, 99].contains(&done.code) || done.out.contains("INSTALLER") {
            return Err(format!("{entry} did not stop: {done:?}").into());
        }
        Ok(())
    }
}
fn bootstrap_entries() -> Check {
    let here = Launch::new()?;
    let uri = here.uri();
    for entry in ["bootstrap.sh", "install.sh"] {
        here.reaches(entry, &[], "", "")?;
        here.reaches(entry, &["piped"], &here.at("tree"), "none")?;
        here.stops(entry, &["piped"], &here.at("missing"), "none")?;
        here.stops(entry, &["piped"], "https://example.invalid/x", "none")?;
        // A clone is made, used again, and refused once it belongs to another repository.
        here.reaches(entry, &["piped"], &uri, entry)?;
        here.reaches(entry, &["piped"], &uri, entry)?;
        let config = here.at(&format!("{entry}/.git/config"));
        run("git")
            .args([
                "config",
                "-f",
                &config,
                "remote.origin.url",
                "file:///other",
            ])
            .ok()?;
        here.stops(entry, &["piped"], &uri, entry)?;
        // An entry on its own borrows nothing from the folder it is started in.
        let alone = here.at(&format!("orphan/{entry}"));
        write(
            Path::new(&alone),
            &fs::read_to_string(here.at(&format!("tree/{entry}")))?,
        );
        here.stops(&format!("../orphan/{entry}"), &[], "", "")?;
    }
    here.reaches("install.sh", &["-c"], &uri, "c")?;
    here.reaches("build-mios.sh", &[], "", "")?;
    let script = PathBuf::from(here.at("tree/installation/mios-install.sh"));
    for entry in ["bootstrap.sh", "install.sh"] {
        let script = here.at(&format!("tree/{entry}"));
        let run = run("bash").args([&*script, "--fixture", "two words"]);
        let run = run
            .env("INSTALL_MODE", "bootc")
            .path_first(Path::new(&here.at("shims")));
        let all = "INSTALLER target=bootc\nARG:--fixture\nARG:two words\n";
        ends(run, 37, all)?;
    }
    // Without its installer, or with a link out of the checkout, every entry stops.
    let entries = [
        ("bootstrap.sh", &[][..]),
        ("install.sh", &[]),
        ("field/MiOS-Field.sh", &["install"]),
    ];
    for (entry, args) in entries {
        for link in [false, true] {
            fs::remove_file(&script).ok();
            if link {
                symlink(here.at("outside"), &script)?;
            }
            here.stops(entry, args, "", "")?;
        }
    }
    Ok(())
}
fn build_mios_command() -> Check {
    let here = Launch::new()?;
    here.reaches("build-mios.sh", &["-c"], &here.uri(), "c")
}
fn older_clone() -> Check {
    let here = Launch::new()?;
    let uri = here.uri();
    here.reaches("install.sh", &["-c"], &uri, "c")?;
    here.publish("echo NEWER-INSTALLER\n")?;
    let done = here.start("install.sh", &["-c"], &uri, "c")?;
    has(&done.out, &["NEWER-INSTALLER"])
}
const UPDATER: &str = r#"
source "$PHASE"
install_packages() { :; }; systemctl() { :; }
install() { [[ "$FAIL" != folder || "$*" != *"-d "*libexec* ]] || return 61; command install "$@"; }
cp() { [[ "$FAIL" != copy ]] || return 62; command cp "$@"; [[ "$FAIL" != corrupt ]] || echo corrupt >> "${@: -1}"; }
chmod() { [[ "$FAIL" != mode ]] || return 63; command chmod "$@"; }
ln() {
    [[ "$FAIL" != link ]] || return 64
    if [[ "$FAIL" == wrong ]]; then command ln -sf /other "${@: -1}"; else command ln "$@"; fi
}
install_uupd_subsystem
"#;
fn offline_updater() -> Check {
    if native("mios-resolver").args(["--help"]).done()?.code == 127 || !installed("jq") {
        return skip("the updater's settings need mios-resolver and jq");
    }
    const PHASE: &str = "automation/50-uupd-installer.sh";
    let body = functions(text(PHASE), "install_uupd_subsystem");
    let system = Regex::new(r#"(["\s])/usr/"#).unwrap();
    #[rustfmt::skip]
    let failures = [
        ("", ""),
        ("folder", "Cannot prepare offline updater runtime directories"),
        ("copy", "Cannot install offline updater executable"),
        ("mode", "Cannot make offline updater executable"),
        ("link", "Cannot install offline updater compatibility link"),
        ("corrupt", "Offline updater runtime artifact verification failed"),
        ("wrong", "Offline updater runtime artifact verification failed"),
    ];
    for (fail, why) in failures {
        let (_keep, dir) = temp();
        let stage = dir.join("stage");
        fs::create_dir_all(stage.join("usr/lib/systemd/system"))?;
        // The phase writes below the stage and not into this machine.
        let staged = system.replace_all(&body, format!("${{1}}{}/usr/", stage.display()));
        assert!(!system.is_match(&staged));
        let phase = dir.join("repo").join(PHASE);
        write(&phase, &swap(text(PHASE), &body, &staged));
        for shared in ["automation/lib", "usr"] {
            symlink(repo().join(shared), dir.join("repo").join(shared))?;
        }
        // The real resolver takes a while; the failures come after it.
        let resolver = if fail.is_empty() {
            format!(
                "exec bash {}/tools/lib/native.sh mios-resolver \"$@\"",
                repo().display()
            )
        } else {
            "echo '{\"merged\": {\"updates\": {\"uupd\": {}}}}'".into()
        };
        let resolver = format!("#!/bin/bash\n{resolver}\n");
        stand_in(&stage, "usr/bin/mios-resolver", &resolver);
        let done = sh(UPDATER).env("PHASE", &phase).env("FAIL", fail).done()?;
        if !fail.is_empty() {
            assert_ne!(done.code, 0, "{fail}");
            has(&done.err, &[why]).map_err(|e| format!("{fail}: {e}\n{done:?}"))?;
            lacks(&said(&done), &["Installed "])?;
            continue;
        }
        ended(&done, 0, "Installed ")?;
        let binary = stage.join("usr/bin/mios-offline-upgrade");
        let settings = stage.join("usr/lib/uupd/config.json");
        assert_eq!(fs::read(&binary)?, fs::read(&phase)?);
        assert_eq!([mode(&binary), mode(&settings)], [0o755, 0o644]);
        let alias = stage.join("usr/libexec/mios/mios-offline-upgrade");
        assert_eq!(fs::read_link(alias)?, binary);
        let help = run("bash").args([&binary]).args(["--help"]).ok()?;
        has(&help, &["mios-offline-upgrade"])?;

        let written: serde_json::Value = serde_json::from_str(&fs::read_to_string(&settings)?)?;
        let shipped = serde_json::to_value(setting(&["updates", "uupd"]))?;
        assert_eq!(written, shipped);
    }
    let unit = text("usr/lib/systemd/system/mios-offline-upgrade.service");
    let start = ["/usr/bin/mios-offline-upgrade --reboot-mode auto"];
    assert_eq!(unit_values(unit, "Service", "ExecStart"), start);
    Ok(())
}
fn older_entries() -> Check {
    let entries = ["install-bootstrap.sh", "build-mios.sh", "bootstrap.sh"];
    let entries = entries.map(|name| format!("automation/{name}"));
    let from = tree(&entries.each_ref().map(|entry| &**entry));
    write(&from.path().join(INSTALLER), "echo \"installer $*\"\n");
    let (_keep, shims) = temp();
    let clone = format!("cp -a {}/. \"${{@: -1}}\"", from.path().display());
    stand_in(&shims, "git", &format!("#!/bin/bash\n{clone}\n"));
    // An installed bootc that did not boot this machine reports null.
    for (booted, target) in [("null", "fedora"), ("{}", "bootc")] {
        let status = format!("#!/bin/bash\necho '{{\"booted\": {booted}}}'\n");
        stand_in(&shims, "bootc", &status);
        let piped = run("bash").args(["-s", "--"]).input(text(&entries[0]));
        let files = entries
            .each_ref()
            .map(|entry| run("bash").args([from.path().join(entry)]));
        for start in files.into_iter().chain([piped]) {
            let out = start.args(["--unattended"]).path_first(&shims).ok()?;
            assert_eq!(out, format!("installer {target} --unattended\n"));
        }
    }
    Ok(())
}

#[rustfmt::skip]
const CASES: &[Case] = &[
    ("install-fhs.sh refuses a tree without an overlay", empty_overlay),
    ("package lists come from the settings, not from their comments", package_lists),
    ("the installer starts its own core, and a core failure is its failure", core_dispatch),
    ("the installer names no missing script and explains itself", no_dead_names),
    ("the password prompt keeps what was typed and takes the default", password_prompt),
    ("a Fedora host gets its login and the MCP runtime before the stages", fedora_host),
    ("the prompts offer the checkout's login, host name and password", prompt_defaults),
    ("the first boot replaces the shipped host name", host_name),
    ("a checkout's installer elevates through bash", elevation),
    ("the login gets uid 1000 and the groups the host has, the Tailscale key stays private", login_and_tailnet),
    ("a bootc host is switched by the installer core, which also sets up the login", bootc_profile),
    ("Fedora itself offers the first packages", first_packages),
    ("a malformed password is refused before the account changes", malformed_password),
    ("the operator credential is recorded or the files stay as they are", credential),
    ("a credential writer without one of its guards is noticed", credential_guards),
    ("mios-bootstrap has the same credential writer", credential_twin),
    ("a credential that was not recorded stops the installation before the reboot", credential_failure),
    ("the operator's files survive the default files", operator_files),
    ("a swapped folder never redirects a copy made by root", swapped_folder),
    ("every failed installation step is named and stops the installer", step_failures),
    ("the native check refuses a missing and a dynamically linked program", native_check),
    ("the unit presets enable the shipped roster once per unit", unit_presets),
    ("mios-pull lets fapolicyd learn the new programs before they run", trust_refresh),
    ("a missing prerequisite is installed, or stops the target", prerequisites),
    ("only Fedora is converted, and nothing runs before that is known", os_release),
    ("the bootstrap entries reach the installer or stop", bootstrap_entries),
    ("the README's build-mios.sh command reaches the installer", build_mios_command),
    ("an older mios-bootstrap clone is updated first", older_clone),
    ("the image build installs a working offline updater, or fails", offline_updater),
    ("install-bootstrap.sh and its older names start the one installer", older_entries),
];
#[test]
fn host_install() {
    table(CASES);
}
