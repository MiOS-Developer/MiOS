// AI-hint: Table tests for mios-gate's profile-integrity check over fixture [profiles] tables.
// AI-related: src/mios-rs/mios-gate/src/profiles.rs, src/mios-rs/mios-build/src/lib.rs, usr/share/mios/mios.toml

use std::fs;
use std::path::Path;
use std::process::Command;

const SSOT: &str = "usr/share/mios/mios.toml";

fn put(dir: &Path, rel: &str, body: impl AsRef<[u8]>) {
    let path = dir.join(rel);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, body).unwrap();
}

/// Runs the check and returns its exit code, findings and summary; the tree's path reads ROOT.
fn gate(dir: &Path, check: &str) -> (i32, Vec<String>, String) {
    let out = Command::new(env!("CARGO_BIN_EXE_mios-gate"))
        .args([check, "--format", "json", "--root"])
        .arg(dir)
        .env_remove("MIOS_TOML")
        .output()
        .unwrap();
    let text = String::from_utf8_lossy(&out.stdout).replace(&*dir.to_string_lossy(), "ROOT");
    let report: serde_json::Value = serde_json::from_str(&text).unwrap_or_default();
    let code = out.status.code().unwrap_or(-1);
    let status = ["clean", "violations", "could_not_run"].get(code as usize);
    let listed = report["findings"].as_array().into_iter().flatten();
    let mut findings: Vec<String> = listed
        .map(|f| f.as_str().unwrap_or("not a string").to_string())
        .collect();
    if report["check"] != check || report["status"].as_str() != status.copied() {
        findings.push(format!("no {check} report for exit {code}: {text:?}"));
    }
    let summary = report["summary"].as_str().unwrap_or_default();
    (code, findings, summary.to_string())
}

/// Exit 1 wants exactly these findings; exit 0 and 2 want no finding and a summary holding each text.
fn judge(
    bad: &mut Vec<String>,
    name: &str,
    got: (i32, Vec<String>, String),
    code: i32,
    want: &[&str],
) {
    let as_wanted = got.0 == code
        && if code == 1 {
            got.1 == want
        } else {
            got.1.is_empty() && want.iter().all(|w| got.2.contains(w))
        };
    if !as_wanted {
        bad.push(format!("{name}: want exit {code} {want:?}, got {got:#?}"));
    }
}

const BASE: &str = r#"
[build.phases]
list = [
  { ordinal = "01", name = "a", script = "01-a.sh", fatal = true, apply_class = "universal" },
  { ordinal = "02", name = "b", script = "02-b.sh", fatal = true, apply_class = "universal" },
]
[packages.a]
pkgs = []
[packages.s]
pkgs = []
[packages.q]
pkgs = ["qq-dep-pkg"]
[packages.z]
enable = false
pkgs = ["zz-planted-pkg"]
[profiles]
default = "full"
[profiles.core]
floor = true
phases = ["a"]
package_sections = ["s"]
[profiles.full]
all = true
targets = ["oci"]
"#;

#[test]
fn the_profiles_are_closed_over_phases_sections_and_the_floor() {
    const DEV: &str = "[profiles.full]\nall = true";
    const SECTIONS: &str = "package_sections = [\"s\"]";
    const S: &str = "[packages.s]\npkgs = []";
    // Name, replacements in the table, exit code, findings or summary text.
    type Row = (
        &'static str,
        &'static [(&'static str, &'static str)],
        i32,
        &'static [&'static str],
    );
    let rows: &[Row] = &[
        ("a consistent table", &[], 0, &["2 profile(s) resolve"]),
        (
            "a phase typo under all",
            &[("all = true", "all = true\nphases = [\"zz-planted\"]")],
            1,
            &["profile \"full\" names phase(s) absent from [build.phases].list: zz-planted"],
        ),
        (
            "a section the SSOT does not declare",
            &[("all = true", "all = true\npackage_sections = [\"nope\"]")],
            1,
            &["profile \"full\" names package section \"nope\" absent from [packages]"],
        ),
        (
            "a section named like the floor's phase",
            &[(DEV, "[profiles.dev]\npackage_sections = [\"s\", \"a\"]\n[profiles.full]\nall = true")],
            1,
            &["profile \"dev\" does not contain the floor profile \"core\": missing a"],
        ),
        (
            "a profile without the floor's section",
            &[(DEV, "[profiles.dev]\nphases = [\"a\"]\n[profiles.full]\nall = true")],
            1,
            &["profile \"dev\" does not contain the floor profile \"core\": missing s"],
        ),
        ("a profile that extends the floor", &[(DEV, "[profiles.dev]\nextends = [\"core\"]\n[profiles.full]\nall = true")], 0, &["3 profile(s)"]),
        (
            "two floors",
            &[("all = true", "all = true\nfloor = true")],
            1,
            &["more than one profile declares floor = true: core, full"],
        ),
        ("no floor", &[("floor = true\n", "")], 1, &["no profile in [profiles] declares floor = true"]),
        (
            "a floor package the full image never installs",
            &[(SECTIONS, "package_sections = [\"s\", \"z\"]")],
            1,
            &["profile \"core\" declares package(s) the profile \"full\" image never installs: zz-planted-pkg (section z, enable = false)"],
        ),
        ("the same section enabled", &[(SECTIONS, "package_sections = [\"s\", \"z\"]"), ("enable = false\n", "")], 0, &[]),
        ("a required section counts for both images", &[(S, "[packages.s]\npkgs = []\nrequires_sections = [\"q\"]")], 0, &[]),
        ("sections that require each other", &[(S, "[packages.s]\npkgs = []\nrequires_sections = [\"a\"]"), ("[packages.a]\n", "[packages.a]\nrequires_sections = [\"s\"]\n")], 0, &[]),
        (
            "a required section that is disabled",
            &[(S, "[packages.s]\npkgs = []\nrequires_sections = [\"q\"]"), ("[packages.q]\n", "[packages.q]\nenable = false\n")],
            1,
            &["package section \"s\" requires disabled section \"q\" (enable = false): no image can install it"],
        ),
        (
            "a required section that is not declared",
            &[(S, "[packages.s]\npkgs = []\nrequires_sections = [\"nope\"]")],
            1,
            &["package section \"nope\" is absent from [packages]"],
        ),
        ("a package list that is no list", &[(S, "[packages.s]\npkgs = \"x\"")], 1, &["[packages.s].pkgs is not a list of strings"]),
        ("a package that is no text", &[(S, "[packages.s]\npkgs = [1]")], 1, &["[packages.s].pkgs is not a list of strings"]),
        ("a default that is not declared", &[("default = \"full\"", "default = \"nope\"")], 1, &["[profiles].default = \"nope\" is not a declared profile"]),
        ("no default", &[("default = \"full\"\n", "")], 1, &["[profiles].default is absent"]),
        ("a parent that is not declared", &[("all = true", "all = true\nextends = [\"nope\"]")], 1, &["no profile named \"nope\" in [profiles]"]),
        ("a profile that extends itself", &[("all = true", "all = true\nextends = [\"full\"]")], 1, &["[profiles] extends cycle: full -> full"]),
        ("targets that are no list", &[("targets = [\"oci\"]", "targets = \"oci\"")], 1, &["[profiles.full].targets is not a list"]),
        ("no profiles", &[("[profiles]", "[other]"), ("[profiles.core]", "[other.core]"), ("[profiles.full]", "[other.full]")], 2, &["mios.toml declares no [profiles] table"]),
        ("no phases", &[("[build.phases]", "[build.other]")], 2, &["phases"]),
        ("an SSOT that does not parse", &[("[build.phases]", "[[[")], 2, &["usr/share/mios/mios.toml did not parse"]),
    ];
    let mut bad = Vec::new();
    for (name, edits, code, want) in rows {
        let dir = tempfile::tempdir().unwrap();
        let mut table = BASE.to_string();
        for (from, to) in *edits {
            assert!(table.contains(from), "{name}: {from} is not in the table");
            table = table.replacen(from, to, 1);
        }
        put(dir.path(), SSOT, table);
        judge(
            &mut bad,
            name,
            gate(dir.path(), "profile-integrity"),
            *code,
            want,
        );
    }
    let dir = tempfile::tempdir().unwrap();
    let got = gate(dir.path(), "profile-integrity");
    judge(
        &mut bad,
        "no SSOT",
        got,
        2,
        &["ROOT/usr/share/mios/mios.toml could not be read"],
    );
    judge(
        &mut bad,
        "shipped tree",
        gate(
            Path::new(concat!(env!("CARGO_MANIFEST_DIR"), "/../../..")),
            "profile-integrity",
        ),
        0,
        &[],
    );
    assert!(bad.is_empty(), "{}", bad.join("\n"));
}
