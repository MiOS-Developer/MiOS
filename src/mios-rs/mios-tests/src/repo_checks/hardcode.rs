// AI-hint: Tests of the hard-coded value and bare port lints.
// AI-related: src/mios-rs/mios-tests/src/repo_checks.rs, src/mios-rs/mios-tests/src/support.rs, tools/native/mios-hardcode-lint/src/main.rs, automation/35-render-ports.sh
use crate::support::*;
use regex::Regex;
use std::path::Path;

const SETTINGS: &str = "usr/share/mios/mios.toml";
/// Ends every exempt port, so that ":8283" does not hide ":82830".
const WHOLE: &str = "(?![0-9])";

fn allowed(key: &str) -> Vec<&'static str> {
    let list = setting(&["security", "nohc_allowlist", key]);
    let list = list.as_array().unwrap().iter();
    list.map(|entry| entry.as_str().unwrap()).collect()
}

fn lint(root: &Path) -> Run {
    native("mios-hardcode-lint").args([root])
}

/// Whether an allowlist entry covers more than one named file below the shipped programs or settings.
fn blanket(entry: &str) -> bool {
    let path = entry.replace('\\', "");
    ["usr/libexec", "usr/share/mios"]
        .iter()
        .any(|tree| path.contains(tree))
        && !Regex::new(r"\.\w+\$$").unwrap().is_match(entry)
}

pub const CASES: &[Case] = &[
    (
        "an internal port equal to its published one is refused",
        || {
            let root = tempfile::tempdir()?;
            let gate = |settings: &str| {
                write(&root.path().join(SETTINGS), settings);
                run("bash")
                    .args([
                        "automation/98-drift-checks.sh",
                        "check_internal_ports_distinct",
                    ])
                    .env("MIOS_DRIFT_CHECK_ROOT", root.path())
            };
            gate(text(SETTINGS)).ok()?;
            let port = Regex::new(r"(?m)^(firecrawl|searxng)_internal\s*=\s*\d+").unwrap();
            let same = port.replace_all(text(SETTINGS), |found: &regex::Captures| {
                format!(
                    "{}_internal = {}",
                    &found[1],
                    setting(&["ports", &found[1]])
                )
            });
            has(
                &gate(&same).refused("equals its published sibling")?,
                &["].firecrawl_internal", "].searxng_internal"],
            )?;
            let pairs =
                "[ports]\na = 1\na_internal = 2\n[ports.internal_pairs]\na_internal = \"a\"\n";
            gate(pairs).ok()?;
            gate(&format!("{pairs}absent_internal = \"a\"\n"))
                .refused("[ports].absent_internal (internal sibling of a) is not defined")?;
            for (from, to, why) in [
                ("= 2", "= 1", "a_internal = 1 equals"),
                ("\"a\"", "\"nope\"", "[ports].nope"),
                ("internal_pairs", "other", "internal_pairs] is missing"),
            ] {
                gate(&pairs.replace(from, to)).refused(why)?;
            }
            Ok(())
        },
    ),
    ("an exempt port exempts no longer number", || {
        let patterns = allowed("exempt_patterns");
        let whole = patterns.iter().map(|p| p.replace(WHOLE, "([^0-9]|$)"));
        let whole = regex::RegexSet::new(whole)?;
        let exempt = |line: &str| whole.is_match(line);
        for address in ["localhost:80", "localhost:443", "h:11435", "h:8283"] {
            assert!(exempt(&format!("http://{address}/api")), "{address}");
        }
        let port = Regex::new(r":\d").unwrap();
        let mut good = String::new();
        for pattern in patterns.iter().filter(|p| port.is_match(p)) {
            assert!(pattern.ends_with(WHOLE), "{pattern} has no end");
            let url = pattern.trim_end_matches(WHOLE).replace('\\', "");
            let url = if url.starts_with(':') {
                format!("h{url}")
            } else {
                url
            };
            assert!(exempt(&url) && exempt(&format!("http://{url}/x")), "{url}");
            assert!(!exempt(&format!("{url}0")), "{url}0");
            good += &format!("A = \"http://{url}/x\"\n");
        }
        // The program reads the same patterns, without look-ahead of its own.
        let list = setting(&["security", "nohc_allowlist", "exempt_patterns"]);
        let dir = tempfile::tempdir()?;
        let list = format!("[security.nohc_allowlist]\nexempt_patterns = {list}\n");
        write(&dir.path().join(SETTINGS), &list);
        write(&dir.path().join("good.py"), &good);
        lint(dir.path()).ok()?;
        for port in [8001, 8090, 4430] {
            let url = format!("URL = \"http://localhost:{port}/api\"\n");
            write(&dir.path().join("bad.py"), &url);
            lint(dir.path()).refused(&format!("bad.py:1: HARDCODED-PORT/IP: :{port}"))?;
        }
        Ok(())
    }),
    ("the allowlist names single files, not whole trees", || {
        for entry in allowed("exempt_files") {
            assert!(!blanket(entry), "{entry} hides a whole tree");
            if entry.contains("usr/libexec") || entry.contains("usr/share/mios") {
                assert_eq!(files(entry).len(), 1, "{entry}");
            }
        }
        for tree in ["usr/libexec", "usr/share/mios"] {
            assert!(blanket(&format!(".*/{tree}/.*")) && blanket(&format!("{tree}/x/*")));
        }
        assert!(!blanket(r"usr/libexec/mios/x\.py$"));
        Ok(())
    }),
    ("the shipped programs hold no port or address", || {
        let code = r"^usr/(libexec|share)/mios/.*\.(py|sh|bash|ps1|psm1|service|socket|container|timer|conf)$";
        let shipped: Vec<_> = files(code)
            .into_iter()
            .filter(|path| repo().join(path).is_file())
            .collect();
        let root = tree(&shipped);
        // Only what the program reads of the settings: their dated comments would fill its report.
        let list = setting(&["security", "nohc_allowlist"]);
        let host = setting(&["network", "win_tailscale_ip"]);
        let used = format!(
            "network = {{ win_tailscale_ip = {host} }}\nsecurity = {{ nohc_allowlist = {list} }}\n"
        );
        write(&root.path().join(SETTINGS), &used);
        let planted = root.path().join("usr/libexec/mios/planted.sh");
        let said = lint(root.path()).done()?;
        lacks(&said.err, &["HARDCODED-", "scanned 0", " more\n"])?;
        write(&planted, "curl http://198.51.100.9\nssh 100.64.1.9\n");
        let said = lint(root.path()).refused("planted.sh:1: HARDCODED-PORT/IP")?;
        has(&said, &["planted.sh:2: HARDCODED-TAILNET-IP"])
    }),
    ("the database client names no port", || {
        let dir = tempfile::tempdir()?;
        let client = dir.path().join("db.py");
        write(&client, text("usr/lib/mios/agent-pipe/mios_pipe/db.py"));
        lint(dir.path()).ok()?;
        write(&client, "DB_URL = 'http://localhost:8000'\n");
        lint(dir.path()).refused("HARDCODED-PORT/IP").map(drop)
    }),
    ("the exempt ports are written from [ports]", || {
        let ports = |mode: &str, settings: &Path| {
            run("bash")
                .args(["automation/35-render-ports.sh", &format!("--nohc-{mode}")])
                .args([settings])
        };
        ports("check", &repo().join(SETTINGS)).ok()?;
        for key in allowed("loopback_port_keys") {
            let entry = format!(":{}{WHOLE}", setting(&["ports", key]));
            assert!(allowed("exempt_patterns").contains(&&*entry), "{entry}");
        }
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("mios.toml");
        let hand = "    \":5(?![0-9])\"\n";
        let settings = |port: u16, block: &str| {
            format!("[ports]\ncdp = {port}\n[security.nohc_allowlist]\nloopback_port_keys = [\"cdp\"]\nexempt_patterns = [\n    # BEGIN GENERATED nohc-ports\n{block}    # END GENERATED nohc-ports\n{hand}]\n")
        };
        let (old, new) = ("    \":9222(?![0-9])\",\n", "    \":9333(?![0-9])\",\n");
        // An entry taken out by hand, then a port that moved.
        for (port, block, wanted) in [(9222, "", old), (9333, old, new)] {
            write(&path, &settings(port, block));
            ports("check", &path).refused("exempt_patterns drift")?;
            ports("write", &path).ok()?;
            assert_eq!(std::fs::read_to_string(&path)?, settings(port, wanted));
            ports("check", &path).ok()?;
        }
        write(
            &path,
            &settings(9333, new).replace("[\"cdp\"]", "[\"no_such_port\"]"),
        );
        ports("check", &path).refused("no_such_port").map(drop)
    }),
];
