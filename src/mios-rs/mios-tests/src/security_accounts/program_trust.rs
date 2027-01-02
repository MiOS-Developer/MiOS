// AI-hint: Tests of trusted programs, USB devices and policy scans, as one table of cases.
// AI-related: src/mios-rs/mios-tests/src/support.rs, src/mios-rs/mios-tests/src/security_accounts.rs
use crate::support::*;
use std::{
    fs,
    os::unix::fs::{symlink, PermissionsExt},
    path::Path,
};

/// Of four rules, one of each severity, all but the low one failed.
const REPORT: &str = r#"<?xml version="1.0" encoding="UTF-8"?>
<arf:asset-report-collection xmlns:arf="http://scap.nist.gov/schema/asset-reporting-format/1.1" xmlns:xccdf="http://checklists.nist.gov/xccdf/1.2">
<xccdf:Benchmark><xccdf:Rule id="crit" severity="critical"/><xccdf:Rule id="high" severity="high"/>
<xccdf:Rule id="med" severity="medium"/><xccdf:Rule id="low" severity="low"/></xccdf:Benchmark>
<xccdf:TestResult><xccdf:rule-result idref="crit"><xccdf:result>fail</xccdf:result></xccdf:rule-result>
<xccdf:rule-result idref="high"><xccdf:result>fail</xccdf:result></xccdf:rule-result>
<xccdf:rule-result idref="med"><xccdf:result>fail</xccdf:result></xccdf:rule-result>
<xccdf:rule-result idref="low"><xccdf:result>pass</xccdf:result></xccdf:rule-result></xccdf:TestResult>
</arf:asset-report-collection>
"#;

/// What `semanage import` gets from [selinux], in order.
const SELINUX: &str = r"boolean -m --on container_manage_cgroup
boolean -m --on container_use_cephfs
boolean -m --on daemons_dump_core
boolean -m --on domain_can_mmap_files
boolean -m --on virt_sandbox_use_all_caps
boolean -m --on virt_use_nfs
boolean -m --on virt_use_samba
boolean -m --on nis_enabled
fcontext -a -t boot_t '/boot/bootupd-state.json'
fcontext -a -t accountsd_var_lib_t '/usr/share/accountsservice/interfaces(/.*)?'
fcontext -a -t ceph_var_lib_t '/var/lib/ceph(/.*)?'
fcontext -a -t ceph_log_t '/var/log/ceph(/.*)?'
fcontext -a -t svirt_tmpfs_t '/dev/shm/looking-glass'
fcontext -a -t bin_t '/usr/lib/mios/agents/\.venv/bin(/.*)?'
fcontext -a -t container_ro_file_t '/var/lib/mios/llamacpp/models'
fcontext -a -t container_ro_file_t '/var/lib/mios/llamacpp/models/[^/]+\.gguf'
port -a -t websm_port_t -p tcp 8090
";

/// `miosd render-selinux` on a settings file, never on this machine's own settings.
fn selinux(settings: &str) -> Run {
    native("miosd").args(["render-selinux", "--toml", settings])
}
const SHIPPED: &str = "usr/share/mios/mios.toml";

fn list(path: &[&str]) -> impl Iterator<Item = &'static str> {
    let values = setting(path).as_array().unwrap().iter();
    values.map(|value| value.as_str().unwrap())
}

/// A scratch system root with two programs and a script, and stand-ins that refuse any other root.
struct Machine(tempfile::TempDir);
impl Machine {
    fn new() -> Machine {
        let dir = tempfile::tempdir().unwrap();
        let bin = dir.path().join("bin");
        let miosd = r#"#!/bin/bash
[ "$1" = resolve ] && exec bash "$REPO/tools/lib/native.sh" miosd "$@"
[ "$*" = "harden --root $ROOT --refresh-trust" ] || exit 97
mkdir -p "$ROOT/etc/fapolicyd/trust.d"
for f in "$ROOT"/usr/libexec/mios/*; do
  [ "${f##*/}" = "$SKIP" ] || [ "$(head -c4 "$f" | tail -c3)" != ELF ] ||
    echo "${f#"$ROOT"} $(stat -c %s "$f") $(sha256sum < "$f" | cut -d" " -f1)"
done > "$ROOT/etc/fapolicyd/trust.d/mios-native"
"#;
        stand_in(&bin, "miosd", miosd);
        stand_in(&bin, "fapolicyd-cli", "#!/bin/sh\nexit 97\n");
        let systemctl = "#!/bin/sh\necho \"$*\" >> \"$ROOT/units\"\necho $STATE\n";
        stand_in(&bin, "systemctl", systemctl);
        let machine = Machine(dir);
        machine.program("alpha", "");
        machine.program("beta", "");
        stand_in(&machine.root().join(PROGRAMS), "script.sh", "#!/bin/sh\n");
        for path in [SHIPPED, CHECKER] {
            let link = machine.root().join(path);
            fs::create_dir_all(link.parent().unwrap()).unwrap();
            symlink(repo().join(path), link).unwrap();
        }
        machine
    }
    fn root(&self) -> std::path::PathBuf {
        self.0.path().join("root")
    }
    fn program(&self, name: &str, body: &str) -> std::path::PathBuf {
        stand_in(&self.root().join(PROGRAMS), name, &format!("\x7fELF{body}"))
    }
    fn bash(&self, script: &str) -> Run {
        run("bash")
            .args([repo().join(script)])
            .path_first(&self.0.path().join("bin"))
            .env("REPO", repo())
            .env("ROOT", self.root())
            .env("MIOS_FAPOLICYD_ROOT", self.root())
            .env("MIOS_MIOSD_BIN", self.0.path().join("bin/miosd"))
            .limit(300)
    }
    fn stage(&self) -> Run {
        self.bash("automation/40-fapolicyd-trust.sh")
    }
    fn drift(&self) -> Run {
        self.bash("automation/98-drift-checks.sh")
            .args(["check_fapolicyd_native_trust"])
            .env("MIOS_DRIFT_CHECK_ROOT", self.root())
    }
}
const PROGRAMS: &str = "usr/libexec/mios";
const CHECKER: &str = "usr/lib/fapolicyd/mios-native-trust-check.sh";

/// One folder or file name against one part of a glob pattern.
fn part_matches(want: &[u8], name: &[u8]) -> bool {
    match want {
        [] => name.is_empty(),
        [b'[', ..] => panic!("teach part_matches about [...] patterns"),
        [b'*', rest @ ..] => (0..=name.len()).any(|skip| part_matches(rest, &name[skip..])),
        [one, rest @ ..] => {
            name.first().is_some_and(|c| *one == b'?' || one == c) && part_matches(rest, &name[1..])
        }
    }
}

/// What fapolicyd.rules(5) says about a program that fapolicyd does not know.
fn runs(program: &str, uid: u32) -> bool {
    // In a pattern, * stays in one folder and skips a name that starts with a dot.
    let glob = |pattern: &str| {
        pattern.split('/').count() == program.split('/').count()
            && pattern
                .split('/')
                .zip(program.split('/'))
                .all(|(want, name)| {
                    (want.starts_with('.') || !name.starts_with('.'))
                        && part_matches(want.as_bytes(), name.as_bytes())
                })
    };
    for rule in text("etc/fapolicyd/fapolicyd.rules").lines() {
        let Some((subject, target)) = rule.split_once(" : ") else {
            continue;
        };
        let mut words = subject.splitn(3, ' ');
        let (verdict, what) = (words.next().unwrap(), words.next().unwrap());
        let who = words.next().unwrap_or_default();
        let mine = who == "all" || who == format!("uid={uid}");
        if !mine || !["perm=any", "perm=execute"].contains(&what) {
            continue;
        }
        let applies = match target.split_once('=') {
            Some(("dir", dir)) => program.starts_with(dir),
            Some(("path", paths)) => {
                paths
                    .split(',')
                    .any(|path| match path.strip_prefix("glob:") {
                        Some(pattern) => glob(pattern),
                        None => path == program,
                    })
            }
            _ => target == "all",
        };
        if applies {
            return verdict == "allow";
        }
    }
    panic!("no rule decides about {program}")
}

const OWNER: u32 = 1000;
/// Root and another person.
const OTHERS: [u32; 2] = [0, 1001];

/// Rules that the USBGuard daemon refuses, which leaves it with no rules at all, or that can never match.
fn broken_usb_rules(rules: &str) -> Vec<String> {
    let quoted = regex::Regex::new(r#""[^"]*"|\{[^}]*\}"#).unwrap();
    let starred = regex::Regex::new(r#"\bname\s+"[^"]*\*"#).unwrap();
    let mut broken = Vec::new();
    for rule in rules
        .lines()
        .map(|line| line.split('#').next().unwrap().trim())
    {
        let bare = quoted.replace_all(rule, "_");
        let mut words: Vec<&str> = bare.split_whitespace().collect();
        if words.is_empty() {
            continue;
        }
        if !["allow", "block", "reject"].contains(&words[0]) {
            broken.push(format!("no such target: {rule}"));
        }
        if starred.is_match(rule) {
            broken.push(format!("a name is compared literally: {rule}"));
        }
        words.retain(|word| {
            "id hash parent-hash name serial via-port with-interface with-connect-type label if"
                .split(' ')
                .any(|attribute| attribute == *word)
        });
        words.sort_unstable();
        if words.windows(2).any(|pair| pair[0] == pair[1]) {
            broken.push(format!("attribute already defined: {rule}"));
        }
    }
    broken
}

const CASES: &[Case] = &[
    (
        "the compliance stage scans only when it is switched on",
        || {
            let dir = tempfile::tempdir()?;
            let settings = dir.path().join("mios.toml");
            let miosd = "#!/bin/sh\necho \"asked: $*\"\nexit $CODE\n";
            let miosd = stand_in(dir.path(), "miosd", miosd);
            let stage = |enabled: bool, miosd: &Path, code: &str| {
                write(&settings, &format!("[compliance]\nenabled = {enabled}\n"));
                run("bash")
                    .args(["automation/86-oscap-compliance.sh"])
                    .env("MIOS_TOML", &settings)
                    .env("MIOSD_BIN", miosd)
                    .env("CODE", code)
                    .limit(300)
            };
            let asked = format!("asked: compliance-gate --toml {}", settings.display());
            has(&stage(true, &miosd, "0").ok()?, &[&asked])?;
            for code in ["1", "2"] {
                stage(true, &miosd, code)
                    .refused(&format!("compliance gate FAILED (rc={code})"))?;
            }
            let none = Path::new("/no/miosd");
            stage(true, none, "0").refused("[compliance].enabled=true but 'miosd' not found")?;
            has(&stage(false, none, "0").ok()?, &["gate disabled"])
        },
    ),
    (
        "miosd compliance-gate prints its verdict and exits with it",
        || {
            let dir = tempfile::tempdir()?;
            let here = dir.path().display().to_string();
            let at = |name: &str| format!("{here}/{name}");
            let put = |name: &str, body: &str| write(&dir.path().join(name), body);
            let gate = |settings: &str, args: &[&str]| {
                put("mios.toml", settings);
                native("miosd")
                    .args(["compliance-gate", "--toml", &at("mios.toml")])
                    .args(args)
                    .done()
                    .map(|done| (done.code, done.out))
            };
            let printed = |code, line: &str| (code, format!("{line}\n"));
            let nothing = |code| (code, String::new());

            let result = |id, result| {
                format!("<rule-result idref='{id}'><result>{result}</result></rule-result>")
            };
            let report = |high| {
                let results = result("h", high) + &result("l", "fail") + &result("ok", "pass");
                format!(
                    "<r><Rule id='h' severity='high'/><Rule id='l' severity='low'/>{results}</r>"
                )
            };
            put("failing", &report("fail"));
            put("clean", &report("pass"));
            put("broken", "<a><b></a>");
            for (name, severity, want) in [
                ("failing", "high", printed(1, "1")),
                ("failing", "any", printed(1, "2")),
                ("clean", "medium", printed(0, "0")),
                ("broken", "high", nothing(2)),
                ("missing", "high", nothing(2)),
            ] {
                let seen = gate("", &["--arf", &at(name), "--severity", severity])?;
                assert_eq!(seen, want, "{name} {severity}");
            }
            // Without --severity the setting decides, and it is "high" unless set.
            for (settings, want) in [("", "1"), ("[compliance]\nseverity_gate = 'low'", "2")] {
                let seen = gate(settings, &["--arf", &at("failing")])?;
                assert_eq!(seen, printed(1, want), "{settings}");
            }

            let on = format!("[compliance]\nenabled = true\nreport_path = '{here}/report'\n");
            let no_scanner = ["--oscap", "/no/oscap"];
            assert_eq!(gate("", &no_scanner)?, nothing(0), "switched off");
            let missing = format!("{on}datastream = '{here}/missing.xml'");
            assert_eq!(gate(&missing, &[])?, nothing(2), "no datastream");

            put("os-release", "ID=\"fedora\"\n");
            put("ssg-fedora-ds.xml", "<x/>");
            let found = at("ssg-fedora-ds.xml");
            let rpm = format!("#!/bin/sh\necho /other/ssg-rhel-ds.xml\necho {found}\n");
            stand_in(dir.path(), "rpm", &rpm);
            let oscap = "#!/bin/sh\ncd \"${0%/*}\" && cp scanned report/oscap-results-arf.xml\n";
            stand_in(dir.path(), "oscap", oscap);
            let (rpm, os, oscap) = (at("rpm"), at("os-release"), at("oscap"));
            let system = ["--rpm", &rpm, "--os-release", &os, "--oscap", &oscap];
            let resolve = [&system[..], &["--resolve-only"]].concat();
            assert_eq!(gate(&on, &resolve)?, printed(0, &found));
            for (name, want) in [
                ("failing", printed(1, "1")),
                ("clean", printed(0, "0")),
                ("broken", nothing(2)),
            ] {
                fs::copy(at(name), at("scanned"))?;
                assert_eq!(gate(&on, &system)?, want, "scan: {name}");
            }
            Ok(())
        },
    ),
    (
        "the finished image is scanned as the settings say, and failed rules refuse it",
        || {
            let dir = tempfile::tempdir()?;
            let here = dir.path().display().to_string();
            let at = |name: &str| format!("{here}/{name}");
            let put = |name: &str, body: &str| write(&dir.path().join(name), body);
            let gate = |settings: &str, args: &[&str]| {
                put("mios.toml", settings);
                miosd("mios-build-step")
                    .args(["oscap-im-gate", "--root", &here, "--toml", &at("mios.toml")])
                    .args(args)
            };
            // The verdict alone: how many rules refuse, of how many failed, and how many the settings skip.
            put("report.xml", REPORT);
            let skip = |rules: &str| format!("[compliance]\noscap_skip_rules = [{rules}]\n");
            for (severity, skipped, gating, skips) in [
                ("high", "", 2, 0),
                ("critical", "", 2, 0),
                ("medium", "", 3, 0),
                ("any", "", 3, 0),
                ("high", "'high'", 1, 1),
                ("high", "'high', 'crit', 'high'", 0, 2),
            ] {
                let report = ["--arf", &at("report.xml"), "--severity", severity];
                let done = gate(&skip(skipped), &report).done()?;
                let told = format!("(total=3, skipped_by_ssot={skips})");
                has(&done.err, &[&told])?;
                let printed = (done.code, done.out);
                let wanted = (i32::from(gating > 0), format!("{gating}\n"));
                assert_eq!(printed, wanted, "{severity} {skipped}");
            }
            for (report, why) in [
                (
                    "<!DOCTYPE foo [<!ENTITY x 'y'>]><a/>",
                    "declarations are forbidden",
                ),
                ("<a><b></a>", "malformed XML report"),
                ("<a/><a/>", "malformed XML report"),
                ("<a>&unknown;</a>", "malformed XML report"),
                ("", "malformed XML report"),
            ] {
                put("bad.xml", report);
                let done = gate("", &["--arf", &at("bad.xml")]).done()?;
                assert_eq!((done.code, &*done.out), (2, ""), "{report}");
                has(&done.err, &[why])?;
            }
            for (settings, why) in [
                ("oscap_skip_rules = ['bad\"id']", "unsafe rule ID"),
                ("oscap_skip_rules = [1]", "unsafe rule ID"),
                ("oscap_skip_rules = 'high'", "must be an array"),
                ("profile = 'a b'", "invalid [compliance].profile: 'a b'"),
                (
                    "severity_gate = 'hihg'",
                    "invalid [compliance].severity_gate: 'hihg'",
                ),
                ("enabled = ", "cannot read SSOT"),
            ] {
                let settings = format!("[compliance]\n{settings}\n");
                assert_eq!(gate(&settings, &[]).done()?.code, 2, "{settings}");
                gate(&settings, &[]).refused(why)?;
            }

            // A scan. The stand-in notes its words and its tailoring, and gives the report and the exit status set here.
            let scanner = r#"#!/bin/sh
cd "${0%/*}"; printf '%s\n' "$@" >words; rm -f tailored
while [ $# -gt 0 ]; do case $1 in
--results-arf) [ ! -e scanned ] || cp scanned "$2" ;;
--tailoring-file) cp "$2" tailored ;;
esac; shift; done
exit "$(cat status)"
"#;
            let scanner = stand_in(dir.path(), "scanner", scanner);
            let scanner = ["--scanner-bin", scanner.to_str().unwrap()];
            put(
                "etc/os-release",
                "NAME=x\nID=mios\nID_LIKE=\"other fedora\"\n",
            );
            let rules = "usr/share/xml/scap/ssg/content/ssg-fedora-ds.xml";
            put(rules, "<ds/>");
            put("scanned", REPORT);
            put("status", "2");
            let on = "[compliance]\nenabled = true\nreport_path = '/out'\n";
            let skips = "oscap_skip_rules = ['crit', 'high']\n";
            let tailored = "xccdf_org.mios.tailored_profile_standard";
            let standard = "xccdf_org.ssgproject.content_profile_standard";
            for (more, code, before, profile) in [
                ("", 1, &["xccdf", "eval"][..], standard),
                (skips, 0, &["xccdf", "eval"], tailored),
                // oscap-im has no such subcommand.
                ("remediate = true\n", 1, &[], standard),
                (
                    "fetch_remote_resources = true\n",
                    1,
                    &["xccdf", "eval"],
                    standard,
                ),
            ] {
                let done = gate(&format!("{on}{more}"), &scanner).done()?;
                let wanted = (code, if code == 0 { "0\n" } else { "2\n" });
                assert_eq!((done.code, &*done.out), wanted, "{more}{}", done.err);
                let (arf, html, rules) = (
                    at("out/oscap-arf.xml"),
                    at("out/oscap-report.html"),
                    at(rules),
                );
                let words = fs::read_to_string(at("words"))?;
                let words: Vec<&str> = words.lines().collect();
                let first = [
                    before,
                    &[
                        "--profile",
                        profile,
                        "--results-arf",
                        &arf,
                        "--report",
                        &html,
                    ],
                ];
                assert!(words.starts_with(&first.concat()), "{words:?}");
                let rest = &words[first.concat().len()..];
                match rest {
                    [last] => {
                        assert!(*last == rules && !more.contains("skip") && !more.contains("fetch"))
                    }
                    ["--fetch-remote-resources", last] => {
                        assert!(*last == rules && more.contains("fetch"))
                    }
                    ["--tailoring-file", _, last] => assert!(*last == rules && more == skips),
                    _ => panic!("{words:?}"),
                }
            }
            gate(&format!("{on}{skips}"), &scanner).ok()?;
            has(
                &fs::read_to_string(at("tailored"))?,
                &[
                    &format!("<xccdf:Profile id=\"{tailored}\" extends=\"{standard}\">"),
                    "<xccdf:select idref=\"crit\" selected=\"false\"/>",
                    "<xccdf:select idref=\"high\" selected=\"false\"/>",
                ],
            )?;
            let error = |settings: &str, args: &[&str], why: &str| {
                assert_eq!(gate(settings, args).done()?.code, 2, "{why}");
                gate(settings, args).refused(why).map(drop)
            };
            // No answer of the scanner is a refusal too, also when an older report lies there.
            put("status", "4");
            error(on, &scanner, "scanner failed with exit status: 4")?;
            put("status", "0");
            fs::remove_file(at("scanned"))?;
            error(on, &scanner, "scanner produced no ARF")?;

            // Only a build without a network may go on without the scanner or its rules.
            let absent = ["--scanner-bin", "/nonexistent/oscap"];
            let elsewhere = format!("{on}datastream = 'missing-ds.xml'\n");
            for (settings, args, why) in [
                (on, absent, "scanner '/nonexistent/oscap' unavailable"),
                (&elsewhere, scanner, "SCAP datastream unavailable"),
            ] {
                error(settings, &args, why)?;
                let offline = [&args[..], &["--allow-missing-scap"]].concat();
                let done = gate(settings, &offline).done()?;
                assert_eq!((done.code, &*done.out), (0, ""), "{why}");
                has(&done.err, &[why, "scan deferred"])?;
            }
            let off = gate("[compliance]\nenabled = false\n", &absent).done()?;
            assert_eq!(off.code, 0);
            has(&off.err, &["scan inert"])?;

            // The step of the image build, as it stands there.
            let image = text("Containerfile");
            has(image, &["\nARG MIOS_COMPLIANCE_OFFLINE=1\n"])?;
            let steps = image.split("\nRUN ");
            let step = steps.filter(|step| step.contains(" oscap-im-gate "));
            let step = step.last().unwrap().split("\n\n").next().unwrap();
            let step = step.replace("/usr/bin/miosd run ", "tools/lib/miosd.sh ");
            let step = step.replace("/usr/share/mios/mios.toml", &at("mios.toml"));
            let step = step.replace("--root / ", &format!("--root {here} "));
            put("mios.toml", &elsewhere);
            let build = |offline| {
                let run = run("sh").args(["-c", &step]);
                run.env("MIOS_COMPLIANCE_OFFLINE", offline)
            };
            has(&build("1").done()?.err, &["scan deferred"])?;
            build("1").ok()?;
            build("0").refused("unavailable")?;
            // Which rules to skip is the settings' choice alone.
            lacks(image, &["content_rule_", "--skip-rule"])?;
            for name in ["enabled", "remediate", "fetch_remote_resources"] {
                assert_eq!(setting(&["compliance", name]).as_bool(), Some(false));
            }
            assert_eq!(
                setting(&["compliance", "severity_gate"]).as_str(),
                Some("high")
            );
            assert_eq!(list(&["compliance", "oscap_skip_rules"]).count(), 0);
            Ok(())
        },
    ),
    (
        "mios-oscap-gate runs the compiled program and nothing else",
        || {
            let tool = |programs: &Path| {
                run("python3")
                    .args(["usr/libexec/mios/mios-oscap-gate", "report.xml", "low"])
                    .env("MIOS_NATIVE_BIN_DIR", programs)
                    .env("MIOS_ROOT", "/nonexistent")
            };
            let dir = tempfile::tempdir()?;
            let program = "#!/bin/sh\necho \"$*\"\nexit 7\n";
            stand_in(dir.path(), "mios-oscap-gate", program);
            let done = tool(dir.path()).done()?;
            assert_eq!((done.code, &*done.out), (7, "report.xml low\n"));
            // Without the program a report never counts as clean.
            if !Path::new("/usr/bin/mios-oscap-gate").exists() {
                tool(Path::new("/nonexistent")).refused("compiled gate not found")?;
            }
            for listed in [
                &["categories", "cli", "binaries"][..],
                &["folded", "mios-gate"],
            ] {
                let path = [&["build", "native"], listed].concat();
                assert!(
                    list(&path).any(|name| name == "mios-oscap-gate"),
                    "{path:?}"
                );
            }
            Ok(())
        },
    ),
    (
        "the SELinux settings render to the policy they always gave",
        || {
            assert_eq!(selinux(SHIPPED).args(["--emit", "stream"]).ok()?, SELINUX);
            let roots = selinux(SHIPPED).args(["--emit", "roots"]).ok()?;
            assert_eq!(roots, "/boot\n/etc\n/usr\n/var\n");

            let dir = tempfile::tempdir()?;
            let out = dir.path().join("out");
            let modules = selinux(SHIPPED).args(["--emit", "modules", "--out"]);
            modules.args([&out]).ok()?;
            let required = fs::read_to_string(out.join("required.txt"))?;
            assert_eq!(required, "cockpit_proxy\ncoderun_broker\n");
            let modules = setting(&["selinux", "modules"]).as_table().unwrap();
            assert_eq!((modules.len(), fs::read_dir(&out)?.count()), (21, 22));
            for (name, module) in modules {
                let written = fs::read_to_string(out.join(format!("mios_{name}.te")))?;
                let source = module["te"].as_str().unwrap().trim_matches('\n');
                assert_eq!(written, format!("{source}\n"), "{name}");
                let declares = regex::Regex::new(&format!(r"(?m)^module mios_{name} \d+\.\d+;$"))?;
                assert!(declares.is_match(&written), "{name}");
                assert!(module["required"].is_bool(), "{name}");
            }

            let bad = dir.path().join("bad.toml");
            for (settings, why) in [
                (
                    "[selinux]\nbooleans = ['nis_enabled', 'a; b']",
                    "bad boolean",
                ),
                ("[other]", "[selinux] is missing"),
            ] {
                write(&bad, settings);
                selinux(bad.to_str().unwrap()).refused(why)?;
                assert_eq!(selinux(bad.to_str().unwrap()).done()?.out, "", "{why}");
            }
            selinux("/no/mios.toml").refused("/no/mios.toml").map(drop)
        },
    ),
    (
        "one SELinux entry the system refuses does not stop the others",
        || {
            let dir = tempfile::tempdir()?;
            // A PATH with only what finds miosd.
            for tool in ["bash", "dirname"] {
                symlink(Path::new("/usr/bin").join(tool), dir.path().join(tool))?;
            }
            let apply = || selinux(SHIPPED).args(["--apply"]).env("PATH", dir.path());
            let done = apply().done()?;
            assert_eq!((done.code, &*done.out), (0, "0\n"), "{}", done.err);
            has(&done.err, &["semanage not installed"])?;

            let log = dir.path().join("log");
            let semanage = "#!/bin/bash\n[ \"$*\" = import ] || exit 3\nread -r entry\n\
            printf '%s\\n' \"$entry\" >> \"${0%/*}/log\"\n[[ $entry != *ceph_var_lib* ]]\n";
            stand_in(dir.path(), "semanage", semanage);
            assert_eq!(apply().ok()?, "1\n");
            assert_eq!(fs::read_to_string(log)?, SELINUX);
            Ok(())
        },
    ),
    ("the trust stage records every program, or stops", || {
        let machine = Machine::new();
        machine.stage().env("STATE", "disabled").ok()?;
        let manifest = machine.root().join("etc/fapolicyd/trust.d/mios-native");
        // The digest of the four bytes an ELF program starts with.
        const ELF: &str = "3bdbb4fe8397cd2b842430b39ccff01a8663c751945ef5e9a09e267fb8b1d359";
        let names = format!("/usr/libexec/mios/alpha 4 {ELF}\n/usr/libexec/mios/beta 4 {ELF}\n");
        assert_eq!(fs::read_to_string(manifest)?, names);
        let units = || fs::read_to_string(machine.root().join("units")).unwrap();
        has(&units(), &["enable fapolicyd.service"])?;
        fs::remove_file(machine.root().join("units"))?;
        machine.stage().env("STATE", "masked").ok()?;
        lacks(&units(), &["enable fapolicyd.service"])?;
        let refused = machine.stage().env("SKIP", "beta");
        let said = refused.refused("missing from the fapolicyd trust manifest")?;
        has(&said, &["/usr/libexec/mios/beta"])?;
        lacks(&said, &["/usr/libexec/mios/alpha"])
    }),
    ("a program that is new or changed since is reported", || {
        let machine = Machine::new();
        machine.program("delta", "one");
        machine.stage().ok()?;
        machine.drift().ok()?;
        // Links and files that others can write are never trusted, so they are not missing either.
        symlink("alpha", machine.root().join(PROGRAMS).join("link"))?;
        let open = fs::Permissions::from_mode(0o777);
        fs::set_permissions(machine.program("open", ""), open)?;
        run(repo().join(CHECKER)).args([machine.root()]).ok()?;
        machine.program("gamma", "");
        machine.program("alpha", "grown");
        machine.program("delta", "two");
        let said = machine.drift().refused("not in the trust manifest")?;
        has(
            &said,
            &[
                "/usr/libexec/mios/alpha",
                "/usr/libexec/mios/delta",
                "/usr/libexec/mios/gamma",
            ],
        )?;
        lacks(
            &said,
            &[
                "/usr/libexec/mios/beta",
                "/usr/libexec/mios/open",
                "mios/link",
            ],
        )
    }),
    (
        "mios-pull refreshes only the trust list, then tells fapolicyd",
        || {
            let script = text("usr/bin/mios-pull");
            let start = script.find("\ntrust_new_programs() {").unwrap();
            let end = start + script[start..].find("\n}\n").unwrap() + 3;
            let dir = tempfile::tempdir()?;
            let here = dir.path().display().to_string();
            let function = script[start..end].replace("/usr/libexec/mios/", &format!("{here}/"));
            for name in ["systemctl", "miosd", "fapolicyd-cli", "mios-unit-presets"] {
                let program = "#!/bin/bash\nme=${0##*/}\necho \"$me $*\" >> \"${0%/*}/calls\"\n[ \"$me\" != \"$FAIL\" ]\n";
                stand_in(dir.path(), name, program);
            }
            let calls = [
                "systemctl -q is-active fapolicyd.service",
                "miosd harden --refresh-trust-only",
                "fapolicyd-cli --update",
                "mios-unit-presets --help",
            ];
            for (fail, made, warning) in [
                ("", 4, ""),
                ("systemctl", 1, ""),
                ("miosd", 2, "did not get the new trust list"),
                ("fapolicyd-cli", 3, "did not get the new trust list"),
            ] {
                let body =
                    format!("NS=\nwarn() {{ echo \"$*\"; }}\n{function}\ntrust_new_programs\n");
                let said = run("/bin/bash")
                    .args(["-c", &body])
                    .env("PATH", dir.path())
                    .env("FAIL", fail)
                    .ok()?;
                assert!(
                    said.contains(warning) && said.is_empty() == warning.is_empty(),
                    "{said}"
                );
                let log = dir.path().join("calls");
                let seen = fs::read_to_string(&log)?;
                assert_eq!(seen.lines().collect::<Vec<_>>(), calls[..made], "{fail}");
                fs::remove_file(log)?;
            }
            Ok(())
        },
    ),
    (
        "the owner alone runs programs from the build and agent folders",
        || {
            let folder = setting(&["paths", "build_dir"]).as_str().unwrap();
            let rules = text("etc/fapolicyd/fapolicyd.rules").lines();
            let about: Vec<_> = rules
                .filter(|rule| !rule.starts_with('#') && rule.contains(folder))
                .collect();
            let only = format!("allow perm=execute uid=1000 : dir={folder}/");
            assert_eq!(about, [only]);
            for program in [
                format!("{folder}/target/debug/x"),
                "/var/lib/mios/agent-cli/npm/bin/codex".into(),
            ] {
                assert!(runs(&program, OWNER), "{program}");
                assert!(OTHERS.iter().all(|uid| !runs(&program, *uid)), "{program}");
            }
            // Nobody else may write there.
            let made = format!("d {folder} 0755 1000 1000 -\n");
            has(text("usr/lib/tmpfiles.d/50-mios.conf"), &[&made])
        },
    ),
    (
        // Before the colon stands who starts a program: a folder there lets each program in it start any file.
        "no folder of programs may start everything",
        || {
            let wide: Vec<_> = text("etc/fapolicyd/fapolicyd.rules")
                .lines()
                .filter(|rule| {
                    ["allow perm=any ", "allow perm=execute "]
                        .iter()
                        .any(|start| rule.starts_with(start))
                })
                .filter_map(|rule| rule.split(" : ").next())
                .filter(|who| {
                    who.split(' ')
                        .any(|word| word.starts_with("dir=") || word.starts_with("path="))
                })
                .collect();
            assert_eq!(wide, [""; 0]);
            Ok(())
        },
    ),
    (
        "games and apps in the owner's home run, hidden files too",
        || {
            let mut programs: Vec<String> = [
            ".local/share/Steam/steam.sh",
            ".local/share/Steam/ubuntu12_32/reaper",
            ".local/share/Steam/steamapps/common/Proton - Experimental/files/bin/wine64",
            ".local/share/Steam/steamrt64/pv-runtime/r/pressure-vessel/libexec/steam-runtime-tools-0/srt-bwrap",
            ".local/share/lutris/runners/wine/ge/bin/wine",
            ".local/share/umu/steamrt3/umu",
            "Games/doom/doom",
            ".cache/protontricks/proton/Proton 11.0/bin/wine",
            "AppImages/app.appimage",
            ".local/share/mios/blender/blender-5/blender",
        ]
        .map(Into::into)
        .into();
            for folder in list(&["security", "fapolicyd_apps", "folders"]) {
                let hidden = [
                    ".x",
                    ".wine/drive_c/x.exe",
                    "a/b/.x",
                    "a/.b/c/d/x",
                    "a/b/c/d/e/f/g/h/i/j/k/.x",
                ];
                programs.extend(hidden.map(|program| format!("{folder}/{program}")));
            }
            for home in ["/home/anna", "/var/home/anna"] {
                for program in programs.iter().map(|program| format!("{home}/{program}")) {
                    assert!(runs(&program, OWNER), "{program}");
                    assert!(OTHERS.iter().all(|uid| !runs(&program, *uid)), "{program}");
                }
            }
            for program in [
                "/usr/share/code/code",
                "/usr/share/cockpit/issue/update-issue",
            ] {
                assert!(OTHERS.iter().all(|uid| runs(program, *uid)), "{program}");
            }
            Ok(())
        },
    ),
    ("programs anywhere else stay blocked", || {
        let home = [
            "x",
            ".x",
            "Downloads/x",
            "Downloads/.x",
            "Desktop/x",
            ".local/bin/x",
            ".config/x",
            "Downloads/AppImages/x",
            ".AppImages/x",
            ".Games/x",
            ".cache/x",
            ".cache/.x",
            ".local/.x",
            ".local/share/.x",
            ".local/share/x/.y",
            ".local/share/.Steam/x",
            ".ssh/x",
        ];
        let system = [
            "/tmp/x",
            "/var/tmp/x",
            "/run/media/anna/usb/x",
            "/usr/lib/containers/storage/overlay/0/diff/tmp/x",
            "/var/lib/mios/ai/x",
        ];
        for program in home
            .map(|name| format!("/home/anna/{name}"))
            .into_iter()
            .chain(system.map(Into::into))
        {
            assert!(!runs(&program, OWNER), "{program}");
        }
        Ok(())
    }),
    (
        "the trust list covers the scripts that services start",
        || {
            for script in [
                "/etc/tuned/profiles/p/hook.sh",
                "/etc/greenboot/check/required.d/x.sh",
                "/etc/grub.d/10_linux",
                "/etc/kernel/install.d/99-x.install",
                "/etc/smartmontools/smartd_warning.sh",
                "/usr/lib/systemd/system-sleep/ventulusd",
                "/usr/local/lib/steam/bin_steam.sh",
            ] {
                let mut roots = list(&["security", "fapolicyd_trust", "roots"]);
                assert!(
                    roots.any(|root| Path::new(script).starts_with(root)),
                    "{script}"
                );
            }
            Ok(())
        },
    ),
    ("fapolicyd accepts the program rules", || {
        if !installed("fapolicyd-cli") {
            return skip("fapolicyd is not installed");
        }
        let check = ["--check-rules", "etc/fapolicyd/fapolicyd.rules"];
        run("fapolicyd-cli").args(check).ok().map(drop)
    }),
    ("USBGuard can load its rules, and hubs work", || {
        let rules = text("etc/usbguard/rules.conf");
        assert_eq!(broken_usb_rules(rules), [""; 0]);
        has(rules, &["\nallow with-interface match-all { 09:*:* }\n"])?;
        for (rule, why) in [
            (
                "block with-interface equals { 03:*:* } with-interface equals { 08:*:* }",
                "already defined",
            ),
            ("allow name \"Probe*\"", "literally"),
            ("permit id 1:2", "no such target"),
        ] {
            let found = broken_usb_rules(rule);
            assert!(found.len() == 1 && found[0].contains(why), "{found:?}");
        }
        assert_eq!(
            broken_usb_rules("allow id 1:2 name \"id id\" # id"),
            [""; 0]
        );
        Ok(())
    }),
    ("a USB stick that is also a keyboard is blocked", || {
        let judge = |vendor, interfaces| {
            let device = [
                "--evaluate",
                "--vendor",
                vendor,
                "--product",
                "0407",
                "--json",
            ];
            miosd("mios-usbguard")
                .args(device)
                .args(["--interfaces", interfaces])
                .done()
        };
        for (vendor, interfaces, code, verdict, bad) in [
            ("046d", "03,08", 1, "block", "true"),
            ("1050", "03,0b", 0, "allow", "false"),
        ] {
            let done = judge(vendor, interfaces)?;
            assert_eq!(done.code, code, "{done:?}");
            let bad = format!("\"is_badusb\": {bad}");
            has(&done.out, &[&format!("\"verdict\": \"{verdict}\""), &bad])?;
        }
        let link = fs::read_link(repo().join("usr/libexec/mios/mios-usbguard"))?;
        assert_eq!(link, Path::new("../../bin/miosd"));
        Ok(())
    }),
    ("USB storage is mounted read-only and runs nothing", || {
        let options = text("etc/udisks2/mount_options.conf");
        for kind in ["defaults", "vfat", "exfat", "ntfs", "ext4"] {
            for key in ["defaults", "allow"] {
                let set = unit_values(options, kind, key);
                assert!(
                    set.len() == 1 && set[0].starts_with("ro,nosuid,nodev,noexec"),
                    "{kind} {key}: {set:?}"
                );
            }
        }
        Ok(())
    }),
];
#[test]
fn program_trust() {
    table(CASES);
}
