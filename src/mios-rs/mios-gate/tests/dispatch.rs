// AI-hint: Table tests for mios-gate's build-tool-dispatch check over fixture trees, and for the command line every check shares.
// AI-related: src/mios-rs/mios-gate/src/dispatch.rs, src/mios-rs/mios-gate/src/main.rs, usr/share/mios/mios.toml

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

const DEAD: &str = "#!/usr/bin/env bash\nif command -v miosd >/dev/null 2>&1; then :; fi\n";
const A: &str = "automation/10-a.sh";
const B: &str = "automation/11-b.sh";
const SITE_A: &str = "  automation/10-a.sh:2 gates the miosd path on `command -v miosd`, but miosd ships only to /usr/libexec/mios";
const SITE_B: &str = "  automation/11-b.sh:2 gates the miosd path on `command -v miosd`, but miosd ships only to /usr/libexec/mios";
const A_UNLISTED: &str =
    "automation/10-a.sh has an unreachable dispatch gate and is not on the register";
const A_STALE: &str =
    "automation/10-a.sh is on the register but has no unreachable gate -- remove it and lower max_unreachable";
const OVER_0: &str = "1 unreachable dispatch gate(s) exceeds the ceiling of 0 -- give the binary a PATH location or dispatch by absolute path, do NOT raise the ceiling";
const ON_PATH: &str =
    "/usr/libexec/mios is on PATH at bake time now -- the unreachable register is stale, re-measure and shrink it";

/// One stage whose dispatch gate is dead, and a register that says so.
fn tree(dir: &Path, ceiling: i64, listed: &[&str]) {
    put(
        dir,
        "Containerfile",
        "FROM scratch AS rust-builder\nCOPY --from=rust-builder /out/* /usr/libexec/mios/\n",
    );
    put(
        dir,
        SSOT,
        format!("[build.tool_dispatch]\nmax_unreachable = {ceiling}\nunreachable = {listed:?}\n"),
    );
    put(dir, A, DEAD);
}

/// The builder's whole /usr is copied, and the SSOT says where miosd is in it.
fn whole_tree(dir: &Path, install_dir: &str, expose: bool) {
    put(
        dir,
        "Containerfile",
        "COPY --from=rust-builder /out/usr/ /usr/\n",
    );
    let register = fs::read_to_string(dir.join(SSOT)).unwrap();
    put(
        dir,
        SSOT,
        format!("{register}[build.native.categories.cli]\nbinaries = [\"miosd\"]\ninstall_dir = {install_dir:?}\nexpose_bin = {expose}\n"),
    );
}

#[test]
fn every_dead_dispatch_gate_is_on_the_exact_register() {
    // Name, ceiling, register, the change to the tree, exit code, findings or summary text.
    type Row = (
        &'static str,
        i64,
        &'static [&'static str],
        fn(&Path),
        i32,
        &'static [&'static str],
    );
    let rows: &[Row] = &[
        ("a registered gate at the ceiling", 1, &[A], |_| {}, 0, &["1 gate(s) unreachable, at the register ceiling of 1 across 1 file(s)"]),
        ("a commented lookup", 0, &[], |d| put(d, A, "#!/usr/bin/env bash\n# if command -v miosd >/dev/null 2>&1; then :; fi\ntrue\n"), 0, &[]),
        ("an indented commented lookup", 0, &[], |d| put(d, A, "#!/usr/bin/env bash\nif true; then\n    # command -v miosd\n    :\nfi\n"), 0, &[]),
        ("the same text as code", 0, &[], |_| {}, 1, &[OVER_0, A_UNLISTED, SITE_A]),
        (
            "a ceiling above the measurement",
            5,
            &[A],
            |_| {},
            1,
            &["the ceiling is 5 but only 1 gate(s) are unreachable -- lower max_unreachable to 1; a ceiling above the measurement is slack", SITE_A],
        ),
        ("a gate off the register", 1, &[], |_| {}, 1, &[A_UNLISTED, SITE_A]),
        (
            "a raised ceiling does not absorb it",
            999,
            &[],
            |_| {},
            1,
            &["the ceiling is 999 but only 1 gate(s) are unreachable -- lower max_unreachable to 1; a ceiling above the measurement is slack", A_UNLISTED, SITE_A],
        ),
        (
            "over the ceiling though registered",
            1,
            &[A, B],
            |d| put(d, B, DEAD),
            1,
            &["2 unreachable dispatch gate(s) exceeds the ceiling of 1 -- give the binary a PATH location or dispatch by absolute path, do NOT raise the ceiling", SITE_A, SITE_B],
        ),
        (
            "a binary that ships on PATH",
            1,
            &[A],
            |d| put(d, "usr/bin/miosd", ""),
            1,
            &["the ceiling is 1 but only 0 gate(s) are unreachable -- lower max_unreachable to 0; a ceiling above the measurement is slack", A_STALE],
        ),
        ("build.sh puts the install directory on PATH", 1, &[A], |d| put(d, "automation/build.sh", "export PATH=/usr/libexec/mios:$PATH\n"), 1, &[ON_PATH]),
        ("a library puts it on PATH", 1, &[A], |d| put(d, "automation/lib/env.sh", "PATH=/usr/libexec/mios:$PATH\n"), 1, &[ON_PATH]),
        ("it joins an optional PATH", 1, &[A], |d| put(d, "automation/build.sh", "export PATH=\"${PATH:+$PATH:}/usr/libexec/mios/\"\n"), 1, &[ON_PATH]),
        ("it is appended after a command", 1, &[A], |d| put(d, "automation/build.sh", "true&&PATH+=:/usr/libexec/mios\n"), 1, &[ON_PATH]),
        ("it follows a value with a space", 1, &[A], |d| put(d, "automation/build.sh", "PATH=\"$(dirname x):/usr/libexec/mios\"\n"), 1, &[ON_PATH]),
        ("a directory below it or beside it", 1, &[A], |d| put(d, "automation/build.sh", "PATH=/usr/libexec/mios/sub:/usr/libexec/mios-x:/opt/usr/libexec/mios:$PATH\n"), 0, &["1 gate(s) unreachable"]),
        (
            "a whole tree copied, a program the SSOT installs on PATH",
            0,
            &[],
            |d| whole_tree(d, "/usr/bin", false),
            0,
            &["0 gate(s) unreachable"],
        ),
        (
            "a whole tree copied, a program with a link on PATH",
            0,
            &[],
            |d| whole_tree(d, "/usr/libexec/mios", true),
            0,
            &["0 gate(s) unreachable"],
        ),
        (
            "a whole tree copied, a program off PATH",
            0,
            &[],
            |d| whole_tree(d, "/usr/libexec/mios", false),
            1,
            &[OVER_0, A_UNLISTED, SITE_A],
        ),
        (
            "a whole tree copied, its program directory on PATH",
            0,
            &[],
            |d| {
                whole_tree(d, "/usr/libexec/mios", false);
                put(d, "automation/build.sh", "export PATH=\"/usr/libexec/mios:$PATH\"\n");
            },
            1,
            &[ON_PATH],
        ),
        (
            "a comment, another variable or another value is not the bake's PATH",
            1,
            &[A],
            |d| {
                put(
                    d,
                    "automation/lib/env.sh",
                    "# PATH=/usr/libexec/mios\nX_PATH=/usr/libexec/mios\n: \"${UNIT:=PATH=/usr/libexec/mios:/usr/bin}\"\n",
                )
            },
            0,
            &["1 gate(s) unreachable"],
        ),
        ("no Containerfile", 1, &[], |d| fs::remove_file(d.join("Containerfile")).unwrap(), 2, &["ROOT/Containerfile is missing, so this check cannot run"]),
        ("a Containerfile without a builder copy", 1, &[A], |d| put(d, "Containerfile", "FROM scratch\n"), 2, &["the install directory is unknown"]),
        ("no SSOT", 1, &[A], |d| fs::remove_file(d.join(SSOT)).unwrap(), 2, &["ROOT/usr/share/mios/mios.toml is missing"]),
        ("an SSOT that does not parse", 1, &[], |d| put(d, SSOT, "[[[not toml"), 2, &["usr/share/mios/mios.toml did not parse"]),
        ("no register", 1, &[], |d| put(d, SSOT, "[other]\nk = 1\n"), 2, &["mios.toml is missing [build.tool_dispatch].max_unreachable"]),
        ("no automation directory", 0, &[], |d| fs::remove_dir_all(d.join("automation")).unwrap(), 2, &["automation/ could not be listed, so nothing was examined"]),
        ("no stage in it", 0, &[], |d| fs::remove_file(d.join(A)).unwrap(), 2, &["automation/ holds no shell stage, so nothing was examined"]),
        ("a stage that cannot be read", 0, &[], |d| put(d, A, b"command -v miosd \xff\n"), 2, &["automation/10-a.sh could not be read"]),
        ("a library that cannot be read", 1, &[A], |d| put(d, "automation/lib/env.sh", b"\xff\n"), 2, &["ROOT/automation/lib/env.sh could not be read"]),
    ];
    let mut bad = Vec::new();
    for (name, ceiling, listed, plant, code, want) in rows {
        let dir = tempfile::tempdir().unwrap();
        tree(dir.path(), *ceiling, listed);
        plant(dir.path());
        judge(
            &mut bad,
            name,
            gate(dir.path(), "build-tool-dispatch"),
            *code,
            want,
        );
    }
    judge(
        &mut bad,
        "shipped tree",
        gate(
            Path::new(concat!(env!("CARGO_MANIFEST_DIR"), "/../../..")),
            "build-tool-dispatch",
        ),
        0,
        &[],
    );
    assert!(bad.is_empty(), "{}", bad.join("\n"));
}

/// Arguments after the program name, with ROOT for a tree whose one gate is off the register.
#[test]
fn the_command_line_reports_as_text_and_refuses_what_it_does_not_know() {
    let dir = tempfile::tempdir().unwrap();
    tree(dir.path(), 1, &[]);
    let clean = tempfile::tempdir().unwrap();
    tree(clean.path(), 1, &[A]);
    // Name, arguments, exit code, text wanted on stdout, text wanted on stderr.
    let rows: &[(&str, &[&str], i32, &str, &str)] = &[
        (
            "a clean text report",
            &["build-tool-dispatch", "--root", "CLEAN"],
            0,
            "[build-tool-dispatch] 1 gate(s) unreachable",
            "",
        ),
        (
            "a text report of findings",
            &["build-tool-dispatch", "--root", "ROOT"],
            1,
            "",
            "    [build-tool-dispatch] automation/10-a.sh has an unreachable dispatch gate",
        ),
        (
            "a root that does not exist",
            &["build-tool-dispatch", "--root", "ROOT/none"],
            2,
            "",
            "is missing, so this check cannot run",
        ),
        (
            "an unknown check",
            &["no-such-check"],
            2,
            "",
            "no such check \"no-such-check\"",
        ),
        (
            "an argument nobody knows",
            &["--invalid-flag-abc"],
            2,
            "",
            "unrecognised argument \"--invalid-flag-abc\"",
        ),
        (
            "an unknown format",
            &["build-tool-dispatch", "--format", "yaml", "--root", "ROOT"],
            2,
            "",
            "--format takes text or json",
        ),
        (
            "the name single-layered-loader",
            &["single-layered-loader", "--root", "ROOT"],
            2,
            "",
            "[single-layered-loader] tools/ could not be read",
        ),
        (
            "the name doc-ssot-citations",
            &["doc-ssot-citations", "--root", "ROOT"],
            2,
            "",
            "[doc-ssot-citations] mios.toml has no [ports] table",
        ),
        (
            "the name shell-lint",
            &["shell-lint", "--root", "ROOT"],
            2,
            "",
            "[shell-lint] mios.toml has no [drift.lint]",
        ),
        (
            "the name powershell-parse",
            &["powershell-parse", "--root", "ROOT"],
            2,
            "",
            "[powershell-parse] Git source census failed",
        ),
        (
            "the name powershell-analyze",
            &["powershell-analyze", "--root", "ROOT"],
            2,
            "",
            "[powershell-analyze] Git source census failed",
        ),
        (
            "the name version-literals-ssot",
            &["version-literals-ssot", "--root", "ROOT"],
            2,
            "",
            "[version-literals-ssot] not a git checkout",
        ),
        ("no check", &[], 2, "", "no check named"),
    ];
    let mut bad = Vec::new();
    for (name, args, code, on_out, on_err) in rows {
        let args = args.iter().map(|a| {
            a.replace("ROOT", &dir.path().to_string_lossy())
                .replace("CLEAN", &clean.path().to_string_lossy())
        });
        let out = Command::new(env!("CARGO_BIN_EXE_mios-gate"))
            .args(args)
            .output()
            .unwrap();
        let (stdout, stderr) = (
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr),
        );
        let as_wanted = out.status.code() == Some(*code)
            && stdout.contains(on_out)
            && stderr.contains(on_err)
            && stdout.is_empty() == on_out.is_empty()
            && stderr.is_empty() == on_err.is_empty();
        if !as_wanted {
            bad.push(format!(
                "{name}: {:?}\n{stdout}\n{stderr}",
                out.status.code()
            ));
        }
    }
    assert!(bad.is_empty(), "{}", bad.join("\n"));
}
