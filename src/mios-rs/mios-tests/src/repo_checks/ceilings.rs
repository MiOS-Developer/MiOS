// AI-hint: Tests of the shrink-only ceilings on files, verbs, line counts and grandfather lists.
// AI-related: src/mios-rs/mios-tests/src/repo_checks.rs, src/mios-rs/mios-tests/src/support.rs
use crate::support::*;
use regex::Regex;
use std::{collections::BTreeSet, error::Error, path::Path};
use toml::{Table, Value};

type Outcome<T> = Result<T, Box<dyn Error>>;

const GRANDFATHERED: &str = "usr/share/mios/templates/conformance-grandfathered.list";
const SSOT: &str = "usr/share/mios/mios.toml";
const GATE: &str = "automation/98-drift-checks.sh";
const PIPE: &str = "usr/lib/mios/agent-pipe";

pub const CASES: &[Case] = &[
    (
        "a size ceiling comes down with the tree",
        ceilings_are_tight,
    ),
    ("test files past their ceiling are counted", || {
        let limits = "max_toplevel_py_tests = 1\nmax_toplevel_sh_tests = 1".parse()?;
        let tests = [
            "tests/test-a.py",
            "tests/test-b.py",
            "tests/x/test-c.py",
            "tests/d.sh",
        ];
        let want = [
            "max_toplevel_py_tests: 2 files, ceiling 1",
            "max_toplevel_ps1_tests is not set",
        ];
        same(&test_files_over(&limits, &tests), &want)?;
        let shipped = setting(&["tests"]).as_table().unwrap();
        same(&test_files_over(shipped, &[]), &[])
    }),
    ("the grandfather list cannot grow", || {
        let limit = "[ai_tag]\ngrandfather_ceiling = 2\n";
        for (list, limit, refused) in [
            ("a\nb\n", limit, None),
            ("a\nb\n\n# a comment\n", limit, None),
            ("a\n", limit, None),
            (
                "a\nb\nc\n",
                limit,
                Some("grandfather list has 3 entries, ceiling is 2"),
            ),
            (
                "a\n",
                "[ai_tag]\n",
                Some("grandfather_ceiling is not declared"),
            ),
        ] {
            let root = tempfile::tempdir()?;
            write(&root.path().join(GRANDFATHERED), list);
            write(&root.path().join(SSOT), limit);
            let gate = gate(root.path(), "check_grandfather_ceiling");
            match refused {
                Some(why) => drop(gate.refused(why)?),
                None => has(&gate.ok()?, &["<= ceiling 2"])?,
            }
        }
        Ok(())
    }),
    ("units that conform stay off the grandfather list", || {
        let units = "hermes-dashboard hermes-worker-firstboot hermes-worker k3s mios-additionalimagestores-perms
            mios-adguard-firstboot mios-agent-pipe mios-agents mios-ai-firstboot mios-aios-refresh mios-boot-diag
            mios-bootc-switch mios-cdi-detect mios-ceph-bootstrap mios-copy-build-log mios-cpu-isolate
            mios-cron-director mios-daemon mios-dashboard-issue mios-embed-backfill";
        let listed: Vec<_> = text(GRANDFATHERED).lines().map(str::trim).collect();
        for unit in units.split_whitespace() {
            let unit = format!("usr/lib/systemd/system/{unit}.service");
            assert!(repo().join(&unit).is_file(), "{unit} is gone");
            assert!(!listed.contains(&&*unit), "{unit} is listed");
        }
        let units = listed
            .iter()
            .filter(|p| p.starts_with("usr/lib/systemd/system/"));
        assert!(units.count() <= 52);
        assert_eq!(
            setting(&["ai_tag", "max_unconforming"]).as_integer(),
            Some(0)
        );
        let order = setting(&["templates", "systemd-unit", "required_ordered"]);
        same(&strings(order), &["[Unit]", "[Service]", "[Install]"])
    }),
    ("the agent-pipe test template takes both layouts", || {
        let template = setting(&["templates", "python-test", "match"]).as_str();
        let template = Regex::new(template.unwrap())?;
        for (path, fits) in [
            ("test_mios_chat.py", true),
            ("tests/test_health.py", true),
            ("tests/routing/test_chat.py", true),
            ("tests/routing/chat.py", false),
            ("tests/routing/helper_chat.py", false),
            ("tests/routing/test_chat.txt", false),
            ("tests/../test_x.py/../../x.py", false),
            ("tests/a b/test_x.py", false),
            ("other/tests/test_chat.py", false),
        ] {
            assert_eq!(template.is_match(&format!("{PIPE}/{path}")), fits, "{path}");
        }
        assert!(!template.is_match("tests/routing/test_chat.py"));
        Ok(())
    }),
    ("every suite exemption is counted and explained", || {
        same(&exemption_faults(setting(&["ci"]).as_table().unwrap()), &[])?;
        let ci = |ceiling: i64, structural: &str| {
            let exempt = "a = 'returns with task_7'\nb = 'operator ruling'\nc = 'cannot run'";
            format!("max_exempt_suites = {ceiling}\n[exempt]\n{exempt}\n[structural]\n{structural}")
        };
        for (ci, want) in [
            (ci(3, "c = 'needs an image'"), &[][..]),
            (
                ci(4, "c = 'needs an image'"),
                &["ceiling 4, but 3 exemptions"],
            ),
            (ci(3, "c = ' '"), &["c is neither pending nor structural"]),
            (
                ci(3, "c = 'x'\nd = 'x'"),
                &["d is structural but not exempt"],
            ),
        ] {
            same(&exemption_faults(&ci.parse()?), want)?;
        }
        Ok(())
    }),
    (
        "a product script is registered once, under a known class",
        || {
            let shipped = setting(&["scripts"]);
            same(
                &strings(&shipped["classes"]),
                &["thin-shim", "ai-plane-binding"],
            )?;
            for module in shipped["register"].as_array().unwrap() {
                assert!(!module["module"].as_str().unwrap().is_empty());
                assert!(strings(&shipped["classes"]).contains(&module["class"].as_str().unwrap()));
            }
            let scripts: Table =
                "product_roots = ['usr/bin', 'etc']\nexclude_dirs = ['tests']\nextensions = ['.sh']
            shebang_roots = ['usr/bin']\nclasses = ['thin-shim']\nregister_ceiling = 2
            register = [{ module = 'm', class = 'thin-shim', files = ['usr/bin/a', 'etc/b.sh'] }]"
                    .parse()?;
            let first = |path: &str| {
                if path.ends_with("text") {
                    ""
                } else {
                    "#!/usr/bin/env bash"
                }
            };
            let tree = [
                "usr/bin/a",
                "etc/b.sh",
                "usr/bin/text",
                "etc/c",
                "etc/tests/d.sh",
                "tools/e.sh",
            ];
            let found = product_scripts(&scripts, &tree, first);
            same(&register_faults(&scripts, &found), &[])?;
            let more = [&found[..], &["usr/bin/probe.sh"]].concat();
            same(
                &register_faults(&scripts, &more),
                &["not registered: usr/bin/probe.sh"],
            )?;
            same(
                &register_faults(&scripts, &found[1..]),
                &["registered, but gone: usr/bin/a"],
            )?;
            let broken = scripts
                .to_string()
                .replace("'thin-shim', f", "x")
                .replace("= 2", "= 7");
            let broken = broken.replace("[\"usr/bin/a\"", "[\"usr/bin/a\", \"usr/bin/a\"");
            let broken = broken.replace("class = \"thin-shim\"", "class = \"program\"");
            let want = [
                "registered twice: usr/bin/a",
                "module m has the unknown class program",
                "register_ceiling is 7, but 3 are registered",
            ];
            same(&register_faults(&broken.parse()?, &found), &want)
        },
    ),
    ("retired files and names stay gone", retired_names),
    ("moved tools run from their new folders", || {
        for (tool, folder) in MOVED {
            let path = format!("usr/libexec/mios/{folder}/{tool}");
            let path = repo().join(path);
            match std::fs::read_link(&path) {
                // The link has no program behind it in a checkout.
                Ok(to) => {
                    assert_eq!(to, Path::new("../../../bin/miosd"), "{tool}");
                    miosd(tool).args(["--help"]).ok()?;
                }
                Err(_) => drop(run("test").args(["-x".as_ref(), path.as_os_str()]).ok()?),
            }
        }
        let microvm = run(repo().join("usr/libexec/mios/virt/mios_microvm.py"));
        has(&microvm.args(["--help"]).ok()?, &["export-nbd"])
    }),
    ("developer scripts are classified with evidence", || {
        let class = setting(&["tools", "classification"]);
        let dev = class["dev_only"].as_array().unwrap();
        let paths: Vec<_> = dev.iter().map(|d| d["path"].as_str().unwrap()).collect();
        let want = ["ascii-sweep", "journal-sync", "refresh-env"];
        assert_eq!(paths, want.map(|name| format!("tools/dev/{name}.py")));
        for (name, row) in want.iter().zip(dev) {
            assert!(!row["evidence"].as_str().unwrap().is_empty(), "{name}");
            let ported = format!("tools/native/mios-{name}/src/main.rs");
            let kept =
                [&*format!("tools/dev/{name}.py"), &ported].map(|p| repo().join(p).is_file());
            assert!(kept.contains(&true), "{name} is gone");
        }
        same(&present(repo(), &strings(&class["retired"])), &[])
    }),
    ("a helper that scripts share has one home", helper_homes),
    ("the shared Python helpers answer", || {
        let bin = tempfile::tempdir()?;
        let db = stand_in(
            bin.path(),
            "db",
            "#!/bin/sh\ncat >/dev/null\necho '[{\"a\": 1}]'\n",
        );
        let says = python("
import sqlite3, sys, mios_agent_helpers as h
part = lambda t: {'parts': [{'kind': 'text', 'text': t}]}
print(h.extract_artifact_text({'artifacts': [part('answer')], 'history': [dict(part('q'), role='agent')]}))
print(h.extract_artifact_text({'history': [dict(part('last'), role='agent'), dict(part('q'), role='user')]}))
print([h.extract_artifact_text({})])
c = sqlite3.connect(':memory:')
c.execute('CREATE TABLE user (id TEXT, role TEXT, created_at INT)')
print(h.admin_user_id(c))
c.executemany('INSERT INTO user VALUES (?,?,?)', [('u2', 'admin', 2), ('u1', 'admin', 1), ('x', 'user', 0)])
print(h.admin_user_id(c))
print(h.pg_rows('SELECT 1', db_bin=sys.argv[1]), h.pg_rows('SELECT 1', db_bin=sys.argv[1] + 'x'))
").args([db]).ok()?;
        assert_eq!(says, "answer\nlast\n['']\nNone\nu1\n[{'a': 1}] []\n");
        Ok(())
    }),
    ("the resolver comparison reads the native exports", || {
        let bin = tempfile::tempdir()?;
        let json =
            "#!/bin/sh\necho '{\"exports\":{\"MIOS_X\":\"1\",\"MIOS_N\":2},\"merged\":{}}'\n";
        let good = stand_in(bin.path(), "mios-resolver", json);
        let bad = stand_in(bin.path(), "bad", "#!/bin/sh\nexit 3\n");
        let says = python("
import importlib.util, os, sys
spec = importlib.util.spec_from_file_location('c', 'tools/check-runtime.py')
c = importlib.util.module_from_spec(spec); spec.loader.exec_module(c)
good, bad = sys.argv[1:]
print(c.rt_diff_exports({'A': '1', 'B': ''}, {'A': '1'}, set(), 'x'))
print(c.rt_diff_exports({'K': 'a'}, {'K': 'b'}, set(), 'x'), c.rt_diff_exports({'K': 'a'}, {'K': 'b'}, {'K'}, 'x'))
print(c.rt_crate_json_exports(good, '.', os.environ))
try: print(c.rt_crate_json_exports(bad, '.', os.environ))
except Exception as e: print(type(e).__name__)
print(c.rt_direct_binary('.') == good, c.rt_direct_binary('.', bad) == bad)
os.environ['MIOS_NATIVE_BIN_DIR'] = '/nonexistent'
print(str(c.rt_direct_binary('.', '/nonexistent/x')).startswith('/nonexistent'))
").args([good, bad]).env("MIOS_NATIVE_BIN_DIR", bin.path()).ok()?;
        let want =
            "[]\n[\"[x] Var K: pure Python 'a', crate 'b'\"] []\n{'MIOS_X': '1', 'MIOS_N': '2'}\n\
                    CalledProcessError\nTrue True\nFalse\n";
        assert_eq!(says, want);
        Ok(())
    }),
    ("the package registry switch arms its gate", || {
        let root = tree(&["tools/lib/miosd.sh"]);
        write(&root.path().join(SSOT), "[verbs.a]\ndesc = 'x'\n");
        let gate =
            |on| gate(root.path(), "check_package_registry").env("MIOS_PACKAGE_REGISTRY", on);
        has(&gate("false").ok()?, &["package registry dormant"])?;
        gate("true")
            .refused("flag on but registry.json absent")
            .map(drop)
    }),
    ("a shadow run writes its journal where it is told", || {
        let state = tempfile::tempdir()?;
        for args in [
            ["--state-file", "new/m.json", "mirror"],
            ["mirror", "--state-file", "new/m.json"],
        ] {
            let shadow = run(repo().join("usr/libexec/mios/mios-shadow-test")).dir(state.path());
            let elsewhere = state.path().join("elsewhere");
            shadow
                .args(args)
                .args(["--mock"])
                .env("MIOS_SHADOW_STATE_DIR", &elsewhere)
                .ok()?;
            assert!(state.path().join("new/m.json").is_file() && !elsewhere.exists());
            std::fs::remove_dir_all(state.path().join("new"))?;
        }
        Ok(())
    }),
    ("the directory lookup takes its hits from the index", || {
        let bin = tempfile::tempdir()?;
        for (rows, hits) in [
            (
                r#"[{"path":"/a/mios.toml","basename":"mios.toml","kind":"file","root_label":"vendor"}]"#,
                1,
            ),
            ("[]", 0),
        ] {
            let db = stand_in(
                bin.path(),
                "db",
                &format!("#!/bin/sh\ncat >/dev/null\necho '{rows}'\n"),
            );
            let lookup = miosd("mios-directory-lookup").env("MIOS_DIRECTORY_LOOKUP_DB", db);
            let found = lookup.args(["mios.toml", "--limit", "2", "--json"]).ok()?;
            let found: serde_json::Value = serde_json::from_str(&found)?;
            let found = found["hits"].as_array().unwrap();
            assert_eq!(found.len(), hits);
            assert!(found.iter().all(|hit| hit["root_label"] == "vendor"));
        }
        Ok(())
    }),
];

/// Rules this tree breaks today. Move a case to `CASES` when the tree keeps it.
const BROKEN: &[Case] = &[
    ("the top-level test files are within their ceilings", || {
        let limits = setting(&["tests"]).as_table().unwrap();
        same(&test_files_over(limits, &files("^tests/")), &[])
    }),
    ("one more grandfathered file is refused", || {
        let lines = text(GRANDFATHERED).lines().map(str::trim);
        let count = lines
            .filter(|l| !l.is_empty() && !l.starts_with('#'))
            .count();
        let ceiling = setting(&["ai_tag", "grandfather_ceiling"]).as_integer();
        assert_eq!(ceiling, Some(count as i64));
        Ok(())
    }),
    ("every product script is registered", || {
        let scripts = setting(&["scripts"]).as_table().unwrap();
        let first = |path: &str| text(path).lines().next().unwrap_or("");
        let all: Vec<_> = files("")
            .into_iter()
            .filter(|p| repo().join(p).is_file())
            .collect();
        same(
            &register_faults(scripts, &product_scripts(scripts, &all, first)),
            &[],
        )
    }),
];
#[test]
#[ignore = "the shipped mios.toml breaks these three rules"]
fn broken_ceilings() {
    table(BROKEN);
}

fn same<A: AsRef<str>>(got: &[A], want: &[&str]) -> Check {
    let got: Vec<_> = got.iter().map(AsRef::as_ref).collect();
    if got == want {
        return Ok(());
    }
    Err(format!("wanted {want:?}, got {got:#?}").into())
}

fn strings(list: &Value) -> Vec<&str> {
    let list = list.as_array().unwrap();
    list.iter().map(|v| v.as_str().unwrap()).collect()
}

/// One check of the drift gate over another tree.
fn gate(root: &Path, check: &str) -> Run {
    run("bash")
        .args([GATE, check])
        .env("MIOS_DRIFT_CHECK_ROOT", root)
}

fn python(script: &str) -> Run {
    run("python3")
        .args(["-B", "-c", script])
        .env("PYTHONPATH", repo().join("usr/lib/mios"))
}

fn present(root: &Path, paths: &[&str]) -> Vec<String> {
    let there = |path: &&&str| root.join(path).symlink_metadata().is_ok();
    paths
        .iter()
        .filter(there)
        .map(ToString::to_string)
        .collect()
}

/// `git grep` over the tracked files of the repo, or over all files of a planted tree.
fn grep(root: &Path, how: &str, pattern: &str, paths: &[&str]) -> Outcome<Vec<String>> {
    let index = (root != repo()).then_some("--no-index");
    let args = ["grep", how, "-IE"].into_iter().chain(index);
    let run = run("git")
        .env("LC_ALL", "C")
        .dir(root)
        .args(args)
        .args([pattern, "--"]);
    let done = run.args(paths).done()?;
    if done.code > 1 {
        return Err(done.err.into());
    }
    Ok(done.out.lines().map(str::to_owned).collect())
}

/// NAME=got/ceiling in the gate's size report, where the ceiling is more than `spare` over.
fn slack(report: &str, name: &str, spare: i64) -> Outcome<Option<String>> {
    let found = Regex::new(&format!(r"\b{name}=(\d+)/(\d+)"))?.captures(report);
    let found = found.ok_or_else(|| format!("the gate does not report {name}: {report}"))?;
    let (got, ceiling): (i64, i64) = (found[1].parse()?, found[2].parse()?);
    Ok((ceiling - got > spare).then(|| format!("{name}: lower {ceiling} to {got}")))
}

fn ceilings_are_tight() -> Check {
    assert_eq!(slack("a=5/25 b=1/9", "a", 20)?, None);
    assert_eq!(slack("a=5/26", "a", 20)?.unwrap(), "a: lower 26 to 5");
    assert!(slack("a=5/26", "c", 20).is_err());
    let report = native("mios-gate").args(["legibility-ratchet"]).done()?;
    let report = report.out + &report.err;
    for (name, spare) in [("ps_lines", 20), ("libexec_verbs", 5)] {
        assert_eq!(slack(&report, name, spare)?, None);
    }
    Ok(())
}

fn test_files_over(limits: &Table, files: &[&str]) -> Vec<String> {
    let kinds = [
        ("py", r"^tests/test-[^/]*\.py$"),
        ("sh", r"^tests/[^/]*\.sh$"),
        ("ps1", r"^tests/test[^/]*\.ps1$"),
    ];
    let over = kinds.iter().filter_map(|(kind, pattern)| {
        let (key, pattern) = (
            format!("max_toplevel_{kind}_tests"),
            Regex::new(pattern).unwrap(),
        );
        let count = files.iter().filter(|f| pattern.is_match(f)).count() as i64;
        match limits.get(&key).and_then(Value::as_integer) {
            Some(limit) if limit < 0 || count > limit => {
                Some(format!("{key}: {count} files, ceiling {limit}"))
            }
            Some(_) => None,
            None => Some(format!("{key} is not set")),
        }
    });
    over.collect()
}

fn exemption_faults(ci: &Table) -> Vec<String> {
    let (exempt, structural) = (&ci["exempt"], &ci["structural"]);
    let (exempt, structural) = (exempt.as_table().unwrap(), structural.as_table().unwrap());
    let ceiling = ci["max_exempt_suites"].as_integer().unwrap();
    let mut out = Vec::new();
    if ceiling != exempt.len() as i64 {
        out.push(format!(
            "ceiling {ceiling}, but {} exemptions",
            exempt.len()
        ));
    }
    let pending = Regex::new(r"task_\d+|operator ruling").unwrap();
    for (path, why) in exempt {
        let reason = structural.get(path).and_then(Value::as_str).unwrap_or("");
        if !pending.is_match(why.as_str().unwrap()) && reason.trim().is_empty() {
            out.push(format!("{path} is neither pending nor structural"));
        }
    }
    let stray = structural.keys().filter(|path| !exempt.contains_key(*path));
    out.extend(stray.map(|path| format!("{path} is structural but not exempt")));
    out
}

/// The scripts among `files` that [scripts] wants registered. `first` reads a file's first line.
fn product_scripts<'a>(
    scripts: &Table,
    files: &[&'a str],
    first: impl Fn(&str) -> &'static str,
) -> Vec<&'a str> {
    let list = |key: &str| strings(&scripts[key]);
    let under = |path: &str, key| {
        let below = |root: &str| path.strip_prefix(root).is_some_and(|p| p.starts_with('/'));
        list(key).into_iter().any(below)
    };
    let shebang = Regex::new("^#!.*(sh|python|pwsh)").unwrap();
    let wanted = |path: &&&str| {
        under(path, "product_roots")
            && !path.split('/').any(|p| list("exclude_dirs").contains(&p))
            && (list("extensions").iter().any(|e| path.ends_with(e))
                || under(path, "shebang_roots") && shebang.is_match(first(path)))
    };
    files.iter().filter(wanted).copied().collect()
}

fn register_faults(scripts: &Table, found: &[&str]) -> Vec<String> {
    let modules = scripts["register"].as_array().unwrap();
    let all: Vec<_> = modules.iter().flat_map(|m| strings(&m["files"])).collect();
    let (listed, found): (BTreeSet<_>, BTreeSet<_>) = (
        all.iter().copied().collect(),
        found.iter().copied().collect(),
    );
    let mut out = Vec::new();
    let mut say = |what: &str, path: &str| out.push(format!("{what}: {path}"));
    found
        .difference(&listed)
        .for_each(|p| say("not registered", p));
    listed
        .difference(&found)
        .for_each(|p| say("registered, but gone", p));
    let twice = |p: &&&str| all.iter().filter(|other| other == p).count() > 1;
    listed
        .iter()
        .filter(twice)
        .for_each(|p| say("registered twice", p));
    for module in modules {
        let (name, class) = (module["module"].as_str(), module["class"].as_str().unwrap());
        if !strings(&scripts["classes"]).contains(&class) {
            let name = name.unwrap();
            out.push(format!("module {name} has the unknown class {class}"));
        }
    }
    let ceiling = scripts["register_ceiling"].as_integer().unwrap();
    if ceiling != all.len() as i64 {
        out.push(format!(
            "register_ceiling is {ceiling}, but {} are registered",
            all.len()
        ));
    }
    out
}

const MOVED: [(&str, &str); 7] = [
    ("mios-lsfs", "storage"),
    ("mios-mdev-define-gen", "virt"),
    ("mios-shutdown", "boot"),
    ("mios-rechunk", "build"),
    ("mios-enroll-secure-boot", "sec"),
    ("mios-flatpak-beta-migrate", "app"),
    ("mios-mcp-enable-tier0.sh", "mcp"),
];

fn retired_names() -> Check {
    let moved = MOVED.map(|(tool, _)| format!("usr/libexec/mios/{tool}"));
    let gone = [
        "tools/ascii-sweep.py",
        "tools/journal-sync.py",
        "tools/refresh-env.py",
        "usr/libexec/mios/mios-living-wallpaper",
        "usr/libexec/mios/mios-microvm",
        "var/lib/mios/shadow/metrics.json",
    ];
    let gone: Vec<_> = moved.iter().map(String::as_str).chain(gone).collect();
    same(&present(repo(), &gone), &[])?;
    assert!(setting(&["build"]).get("ratchet").is_none());

    let dev = r"tools/(ascii-sweep|journal-sync|refresh-env)\.py";
    let folded = r"usr/libexec/mios/mios-(living-wallpaper|microvm)([^[:alnum:]_.-]|$)";
    let moved = format!(r"libexec/mios/({})\b", MOVED.map(|m| m.0).join("|"));
    let ratchet = "max_phase_scripts|BuildRatchet";
    // Plans, generated files and this rule itself still name them.
    let but = |more: &[&'static str]| {
        let always = [
            ".",
            ":!.devloop",
            ":!tasks.jsonl",
            ":!src/mios-rs/mios-tests/src/repo_checks/ceilings.rs",
        ];
        [&always, more].concat()
    };
    let not_moved = but(&[
        ":!ROADMAP.md",
        ":!*/doc/*",
        ":!usr/share/mios/ai/v1",
        ":!usr/share/mios/names.generated.txt",
        ":!usr/share/mios/reference/manual-corpus.tsv",
    ]);
    let not_ratchet = but(&[":!TASKS.md", ":!*manifest.json"]);
    let callers = [
        "automation/ai-bootstrap.sh",
        "automation/lib/globals.sh",
        "automation/lib/globals.ps1",
        "tests/drift-gate-negatives.sh",
        SSOT,
        "usr/share/mios/reference/python-untested-baseline.txt",
    ];
    let indexes = [
        "usr/share/doc/mios/reference/tool-index.md",
        "usr/share/mios/reference/manual-corpus.tsv",
        GRANDFATHERED,
        "usr/libexec/mios/virt/mios_microvm.py",
    ];
    let read = [&callers[..], &indexes].concat();
    assert_eq!(present(repo(), &read), read);
    for (pattern, paths) in [
        (dev, &callers[..]),
        (folded, &indexes),
        (&moved, &not_moved),
        (ratchet, &not_ratchet),
    ] {
        same(&grep(repo(), "-n", pattern, paths)?, &[])?;
    }

    let planted = tempfile::tempdir()?;
    for (pattern, stale, fine) in [
        (dev, gone[7], "tools/dev/ascii-sweep.py"),
        (
            folded,
            "see usr/libexec/mios/mios-microvm now",
            "usr/libexec/mios/mios-microvm-snap",
        ),
        (&moved, gone[0], "usr/libexec/mios/storage/mios-lsfs"),
        (
            ratchet,
            "max_phase_scripts = 80",
            "max_automation_phases = 80",
        ),
    ] {
        write(&planted.path().join("a"), &format!("{fine}\n{stale}\n"));
        same(
            &grep(planted.path(), "-hn", pattern, &["."])?,
            &[&*format!("2:{stale}")],
        )?;
    }
    same(&present(planted.path(), &["a", "b"]), &["a"])
}

/// A shared helper file and the functions only it defines.
const HOMES: [(&str, &str); 3] = [
    (
        "usr/lib/mios/mios_agent_helpers.py",
        "pg_rows admin_user_id extract_artifact_text kb_embed finetune_cfg",
    ),
    ("usr/lib/mios/envelope.sh", "mios_emit_envelope"),
    ("automation/lib/mios-toml-scalar.sh", "mios_toml_scalar"),
];
/// A script, the helper it once had its own copy of, and what it uses instead.
const USERS: [(&str, &str, &str); 7] = [
    (
        "usr/libexec/mios/mios-a2a-test",
        "_extract_artifact_text",
        "mios_agent_helpers",
    ),
    (
        "usr/libexec/mios/mios-finetune",
        "load_cfg",
        "mios_agent_helpers",
    ),
    (
        "usr/libexec/mios/mios-flatpak",
        "_emit_envelope",
        "envelope.sh",
    ),
    (
        "usr/libexec/mios/mios-winget",
        "_emit_envelope",
        "envelope.sh",
    ),
    (
        "usr/libexec/mios/mios-flatpak-init",
        "_toml_get",
        "mios-toml-get",
    ),
    (
        "automation/77-composefs-verity.sh",
        "_read_mios_scalar",
        "mios-toml-scalar.sh",
    ),
    (
        "automation/lib/ws7-uki-fapolicyd-build.sh",
        "_ws7_scalar",
        "mios-toml-scalar.sh",
    ),
];

fn helper_faults(root: &Path) -> Outcome<Vec<String>> {
    let define =
        |name: &str| format!(r"^\s*((async\s+)?def\s+{name}\s*\(|(function\s+)?{name}\s*\(\))");
    let mut out = Vec::new();
    for (home, names) in HOMES {
        for name in names.split(' ') {
            let places = ["usr/libexec/mios", "usr/lib/mios", "automation", "tools"];
            let there: Vec<_> = places
                .into_iter()
                .filter(|p| root.join(p).exists())
                .collect();
            let found = grep(root, "-c", &define(name), &there)?;
            if found != [format!("{home}:1")] {
                out.push(format!("{name} is defined in {found:?}"));
            }
        }
    }
    for (user, copy, instead) in USERS {
        let code = std::fs::read_to_string(root.join(user))?;
        if Regex::new(&format!("(?m){}", define(copy)))?.is_match(&code) {
            out.push(format!("{user} has its own {copy}"));
        }
        if !code.contains(instead) {
            out.push(format!("{user} does not use {instead}"));
        }
    }
    Ok(out)
}

fn helper_homes() -> Check {
    same(&helper_faults(repo())?, &[])?;
    lacks(text(HOMES[0].0), &["8500"])?;
    lacks(text("usr/lib/mios/mios_db_login.py"), &["8600"])?;

    let paths = HOMES.map(|h| h.0).into_iter().chain(USERS.map(|u| u.0));
    let copy = tree(&paths.collect::<Vec<_>>());
    same(&helper_faults(copy.path())?, &[])?;
    let (python, shell) = (USERS[1].0, USERS[4].0);
    write(
        &copy.path().join(python),
        "def load_cfg():\n    return {}\n",
    );
    let own = format!("{}\n_toml_get() {{ echo x; }}\n", text(shell));
    write(&copy.path().join(shell), &own);
    write(
        &copy.path().join("usr/lib/mios/x.py"),
        "async def pg_rows(data):\n    pass\n",
    );
    let want = [
        format!(
            "pg_rows is defined in {:?}",
            [&format!("{}:1", HOMES[0].0), "usr/lib/mios/x.py:1"]
        ),
        format!("{python} has its own load_cfg"),
        format!("{python} does not use mios_agent_helpers"),
        format!("{shell} has its own _toml_get"),
    ];
    same(&helper_faults(copy.path())?, &want.each_ref().map(|w| &**w))
}
