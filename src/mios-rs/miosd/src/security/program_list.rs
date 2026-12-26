// AI-hint: Bake-time setup of the program allow-list (fapolicyd): leaves one rule set in /etc/fapolicyd and sets whether it blocks or only records ([security.fapolicyd_observe]).
// AI-related: automation/51-hardening.sh, etc/fapolicyd/fapolicyd.rules, usr/share/mios/mios.toml [security.fapolicyd_observe]

use std::path::Path;

const CONFS: [&str; 2] = [
    "usr/lib/fapolicyd/fapolicyd.conf",
    "etc/fapolicyd/fapolicyd.conf",
];

/// fapolicyd.rules is the MiOS policy. A base image that already had the package also has the
/// package's own rules.d and compiled.rules, and with both fapolicyd refuses every start.
pub fn setup(root: &Path, observe: bool) -> Result<(), String> {
    let dir = root.join("etc/fapolicyd");
    if dir.join("fapolicyd.rules").is_file() {
        let parts = std::fs::read_dir(dir.join("rules.d"))
            .into_iter()
            .flatten()
            .flatten()
            .map(|e| e.path())
            .filter(|p| p.extension().is_some_and(|x| x == "rules"));
        for old in parts.chain([dir.join("compiled.rules")]) {
            match std::fs::remove_file(&old) {
                Ok(()) => println!("[miosd] removed the package's {}", old.display()),
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                Err(e) => return Err(format!("cannot remove {}: {e}", old.display())),
            }
        }
    }
    let line = format!("permissive = {}", u8::from(observe));
    for conf in CONFS.map(|c| root.join(c)) {
        let Ok(text) = std::fs::read_to_string(&conf) else {
            continue;
        };
        let mut lines: Vec<&str> = text
            .lines()
            .filter(|l| l.split('=').next().map(str::trim) != Some("permissive"))
            .collect();
        lines.push(&line);
        std::fs::write(&conf, lines.join("\n") + "\n")
            .map_err(|e| format!("{}: {e}", conf.display()))?;
        println!("[miosd] {line} in {}", conf.display());
    }
    Ok(())
}

/// Does the installed configuration only record what it would refuse?
pub fn observing() -> bool {
    std::fs::read_to_string("/etc/fapolicyd/fapolicyd.conf").is_ok_and(|text| {
        text.lines().any(|l| {
            l.split_once('=')
                .is_some_and(|(k, v)| k.trim() == "permissive" && v.trim() == "1")
        })
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn one_rule_set_is_left_and_the_mode_is_written_once() {
        let tmp = tempfile::tempdir().unwrap();
        let etc = tmp.path().join("etc/fapolicyd");
        std::fs::create_dir_all(etc.join("rules.d")).unwrap();
        for f in ["rules.d/90-deny.rules", "rules.d/README", "compiled.rules"] {
            std::fs::write(etc.join(f), "x").unwrap();
        }
        std::fs::write(etc.join("fapolicyd.conf"), "permissive = 0\nq_size = 1\n").unwrap();

        // Without a MiOS policy the package's rules are the only ones: they stay.
        setup(tmp.path(), false).unwrap();
        assert!(etc.join("compiled.rules").exists() && etc.join("rules.d/90-deny.rules").exists());

        std::fs::write(etc.join("fapolicyd.rules"), "allow perm=open all : all\n").unwrap();
        setup(tmp.path(), true).unwrap();
        assert!(
            !etc.join("compiled.rules").exists() && !etc.join("rules.d/90-deny.rules").exists()
        );
        assert!(etc.join("rules.d/README").exists() && etc.join("fapolicyd.rules").exists());
        let conf = std::fs::read_to_string(etc.join("fapolicyd.conf")).unwrap();
        assert_eq!(conf, "q_size = 1\npermissive = 1\n");
    }
}
