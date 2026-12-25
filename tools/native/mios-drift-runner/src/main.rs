// AI-hint: High-performance native Rust drift check runner for MiOS — dispatches drift gates cleanly with timing metrics.
// AI-related: automation/98-drift-checks.sh, src/mios-rs/miosd
use std::env;
use std::process::Command;
use std::time::Instant;

fn run_resolver_check(surface: &str) -> bool {
    let root = env::var("MIOS_ROOT").unwrap_or_else(|_| ".".to_string());
    let bin = format!("{}/tools/native/target/debug/mios-resolver", root);
    let mut cmd = Command::new(&bin);
    cmd.arg(format!("--emit={}", surface));
    println!(
        "[mios-drift-runner] Running resolver equivalence check for surface: {}",
        surface
    );
    match cmd.status() {
        Ok(status) => status.success(),
        Err(_) => false,
    }
}

fn parse_surface(cmd_name: &str) -> Option<&str> {
    if cmd_name.starts_with("check_resolver_") || cmd_name.starts_with("--resolver-") {
        Some(
            cmd_name
                .trim_start_matches("--resolver-")
                .trim_start_matches("check_resolver_"),
        )
    } else {
        None
    }
}

/// One `[laws].laws` row: id, slug and the native check ids behind it.
#[derive(Debug, PartialEq)]
struct Law {
    id: u32,
    slug: String,
    checks: Vec<String>,
}

fn quoted_field(row: &str, key: &str) -> Option<String> {
    let at = row.find(&format!("{} = \"", key))? + key.len() + 4;
    let end = row[at..].find('"')?;
    Some(row[at..at + end].to_string())
}

/// Read the `[laws]` registry from mios.toml text. A row's `enforced_by` is
/// `<gate>:<check>[,<check>...]`; only `check_*` ids are native drift checks
/// (the single definition lives in miosd's drift registry).
fn parse_laws(toml: &str) -> Vec<Law> {
    let mut laws = Vec::new();
    let mut in_laws = false;
    for line in toml.lines() {
        let t = line.trim();
        if t.starts_with('[') && !t.starts_with("[laws]") {
            in_laws = false;
        }
        if t == "[laws]" {
            in_laws = true;
            continue;
        }
        if !in_laws || !t.starts_with("{ id =") {
            continue;
        }
        let id = t["{ id =".len()..]
            .trim_start()
            .split(|c: char| !c.is_ascii_digit())
            .next()
            .and_then(|n| n.parse().ok());
        let (Some(id), Some(slug), Some(by)) =
            (id, quoted_field(t, "slug"), quoted_field(t, "enforced_by"))
        else {
            continue;
        };
        let checks = by
            .split_once(':')
            .map(|(_, c)| c)
            .unwrap_or("")
            .split(',')
            .map(str::trim)
            .filter(|c| c.starts_with("check_"))
            .map(String::from)
            .collect();
        laws.push(Law { id, slug, checks });
    }
    laws
}

fn find_law<'a>(laws: &'a [Law], sel: &str) -> Option<&'a Law> {
    laws.iter()
        .find(|l| l.slug.eq_ignore_ascii_case(sel) || l.id.to_string() == sel)
}

fn law_map(laws: &[Law]) -> String {
    laws.iter()
        .map(|l| format!("{}\t{}\t{}\n", l.id, l.slug, l.checks.join(",")))
        .collect()
}

/// `--law <id|slug>`: run every native check that enforces the Law, through
/// the one miosd registry, so gates that ask "does the tree obey Law N?" get
/// the same answer. `--law-map` prints the registry as `id<TAB>slug<TAB>checks`.
fn run_law(root: &str, args: &[String]) -> i32 {
    let toml =
        std::fs::read_to_string(format!("{}/usr/share/mios/mios.toml", root)).unwrap_or_default();
    let laws = parse_laws(&toml);
    if args[0] == "--law-map" {
        print!("{}", law_map(&laws));
        return if laws.is_empty() { 1 } else { 0 };
    }
    let Some(law) = args.get(1).and_then(|s| find_law(&laws, s)) else {
        eprintln!("[mios-drift-runner] unknown Law selector (see --law-map)");
        return 2;
    };
    if law.checks.is_empty() {
        eprintln!(
            "[mios-drift-runner] Law {} {} has no native check",
            law.id, law.slug
        );
        return 3;
    }
    let miosd = env::var("MIOSD_BIN")
        .unwrap_or_else(|_| format!("{}/src/mios-rs/target/debug/miosd", root));
    for c in &law.checks {
        let ok = Command::new(&miosd)
            .args(["drift-check", "--root", root, "--only", c])
            .status()
            .map(|s| s.success())
            .unwrap_or(false);
        if !ok {
            eprintln!(
                "[mios-drift-runner] Law {} {} FAILED in {}",
                law.id, law.slug, c
            );
            return 1;
        }
    }
    println!("[mios-drift-runner] Law {} {} PASSED", law.id, law.slug);
    0
}

pub fn main() {
    let args: Vec<String> = env::args().skip(1).collect();
    let root = env::var("MIOS_ROOT").unwrap_or_else(|_| ".".to_string());

    if matches!(
        args.first().map(String::as_str),
        Some("--law" | "--law-map")
    ) {
        std::process::exit(run_law(&root, &args));
    }

    if let Some(cmd_name) = args.first() {
        if let Some(surface) = parse_surface(cmd_name) {
            let ok = run_resolver_check(surface);
            if ok {
                println!("[mios-drift-runner] Resolver check {} PASSED", surface);
                std::process::exit(0);
            } else {
                eprintln!("[mios-drift-runner] Resolver check {} FAILED", surface);
                std::process::exit(1);
            }
        }
    }

    let use_legacy = env::var("MIOS_DRIFT_LEGACY")
        .map(|v| v == "1" || v == "true")
        .unwrap_or(false);

    if !use_legacy {
        println!("[mios-drift-runner] Dispatching to native miosd drift-check...");
        let start = Instant::now();
        let miosd_bin = format!("{}/src/mios-rs/target/debug/miosd", root);
        let mut cmd = Command::new(&miosd_bin);
        cmd.arg("drift-check");
        cmd.arg("--root").arg(&root);
        for arg in &args {
            cmd.arg(arg);
        }

        if let Ok(status) = cmd.status() {
            if status.success() {
                println!(
                    "[mios-drift-runner] All native miosd drift checks PASSED in {:.2?}",
                    start.elapsed()
                );
                std::process::exit(0);
            }
        }
    }

    let script = format!("{}/automation/98-drift-checks.sh", root);
    println!("[mios-drift-runner] Fallback bash drift check running...");
    let start = Instant::now();

    let mut cmd = Command::new("bash");
    cmd.arg(&script);
    for arg in &args {
        cmd.arg(arg);
    }

    match cmd.status() {
        Ok(status) => {
            let duration = start.elapsed();
            if status.success() {
                println!(
                    "[mios-drift-runner] All drift checks PASSED in {:.2?}",
                    duration
                );
                std::process::exit(0);
            } else {
                eprintln!(
                    "[mios-drift-runner] Drift checks FAILED in {:.2?} (code {})",
                    duration,
                    status.code().unwrap_or(1)
                );
                std::process::exit(status.code().unwrap_or(1));
            }
        }
        Err(e) => {
            eprintln!("[mios-drift-runner] Failed to execute {}: {}", script, e);
            std::process::exit(1);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_parse_surface() {
        assert_eq!(parse_surface("check_resolver_shell"), Some("shell"));
        assert_eq!(parse_surface("--resolver-python"), Some("python"));
        assert_eq!(parse_surface("other_cmd"), None);
    }

    #[test]
    fn test_parse_laws() {
        let t = "[laws]\nlaws = [\n  { id = 6, slug = \"UNPRIVILEGED-QUADLETS\", enforced_by = \"98-drift-checks.sh:check_quadlet_privilege\" },\n  { id = 3, slug = \"BOUND-IMAGES\", enforced_by = \"99-postcheck.sh:BOUND-IMAGES\" },\n]\n[other]\n  { id = 9, slug = \"X\", enforced_by = \"a:check_x\" },\n";
        let l = parse_laws(t);
        assert_eq!(l.len(), 2);
        assert_eq!(l[0].checks, vec!["check_quadlet_privilege"]);
        assert!(l[1].checks.is_empty());
        assert!(find_law(&l, "unprivileged-quadlets").is_some());
    }

    #[cfg(unix)]
    #[test]
    fn a_law_runs_every_check_behind_it_and_fails_with_one() {
        use std::{fs, os::unix::fs::PermissionsExt};
        let root = env::temp_dir().join(format!("mios-laws-{}", std::process::id()));
        let miosd = root.join("src/mios-rs/target/debug/miosd");
        let calls = root.join("calls");
        fs::create_dir_all(root.join("usr/share/mios")).unwrap();
        fs::create_dir_all(miosd.parent().unwrap()).unwrap();
        // It logs the check it is asked for and refuses check_bad.
        let stub = "#!/bin/sh\necho \"$5\" >>\"$3/calls\"\n[ \"$1 $4 $5\" = \"drift-check --only $5\" ] && [ \"$5\" != check_bad ]\n";
        fs::write(&miosd, stub).unwrap();
        fs::set_permissions(&miosd, fs::Permissions::from_mode(0o755)).unwrap();
        let toml = "[laws]\nlaws = [\n  { id = 12, slug = \"BAKE-NOT-FETCH\", enforced_by = \"98-drift-checks.sh:check_a,check_b\" },\n  { id = 3, slug = \"BOUND-IMAGES\", enforced_by = \"99-postcheck.sh:BOUND-IMAGES\" },\n  { id = 5, slug = \"BAD\", enforced_by = \"98-drift-checks.sh:check_bad,check_c\" },\n]\n";
        fs::write(root.join("usr/share/mios/mios.toml"), toml).unwrap();
        assert_eq!(
            law_map(&parse_laws(toml)),
            "12\tBAKE-NOT-FETCH\tcheck_a,check_b\n3\tBOUND-IMAGES\t\n5\tBAD\tcheck_bad,check_c\n"
        );
        let rows: &[(&[&str], i32, &str)] = &[
            (&["--law", "12"], 0, "check_a\ncheck_b\n"),
            (&["--law", "bake-not-fetch"], 0, "check_a\ncheck_b\n"),
            (&["--law", "5"], 1, "check_bad\n"),
            (&["--law", "3"], 3, ""),
            (&["--law", "99"], 2, ""),
            (&["--law"], 2, ""),
            (&["--law-map"], 0, ""),
        ];
        for (args, code, asked) in rows {
            fs::remove_file(&calls).ok();
            let args: Vec<String> = args.iter().map(|arg| arg.to_string()).collect();
            assert_eq!(run_law(root.to_str().unwrap(), &args), *code, "{args:?}");
            assert_eq!(fs::read_to_string(&calls).unwrap_or_default(), *asked);
        }
        fs::remove_dir_all(&root).unwrap();
    }
}
