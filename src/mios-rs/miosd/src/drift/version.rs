// AI-hint: Version SSOT drift checks using native mios-version-check.
// AI-related: tools/native/mios-version-check, usr/share/mios/mios.toml

use super::{Check, DriftCtx, Verdict};
use std::collections::BTreeMap;

pub struct VersionSSOTCheck;
impl Check for VersionSSOTCheck {
    fn id(&self) -> &'static str {
        "check_version_ssot"
    }
    fn describe(&self) -> &'static str {
        "Assert mios_version equality across all version-dupe files"
    }
    fn run(&self, ctx: &DriftCtx) -> Verdict {
        let result = (|| {
            let policy = super::audit::ssot(ctx)?;
            let expected = super::audit::at(&policy, "meta.mios_version")?
                .as_str()
                .filter(|s| !s.is_empty())
                .ok_or("empty meta.mios_version")?;
            let mut errors = Vec::new();
            let mut count = 1;
            if super::audit::read(&ctx.root, "VERSION")?.trim() != expected {
                errors.push("VERSION differs from meta.mios_version".into());
            }
            let paths = super::audit::files(&ctx.root, "")?;
            let pattern = regex::Regex::new(r#"^ARG\s+MIOS_VERSION\s*=\s*[\"']?([^\"'\s]+)"#)
                .map_err(|e| e.to_string())?;
            for path in paths.iter().filter(|path| {
                path.rsplit('/')
                    .next()
                    .is_some_and(|name| name.contains("Containerfile"))
            }) {
                for line in super::audit::read(&ctx.root, path)?.lines() {
                    if let Some(hit) = pattern.captures(line.trim()) {
                        count += 1;
                        if &hit[1] != expected {
                            errors.push(format!(
                                "{path}: ARG MIOS_VERSION differs from meta.mios_version"
                            ));
                        }
                    }
                }
            }
            for workspace in ["tools/native/", "src/mios-rs/"] {
                let own = format!("{workspace}Cargo.toml");
                // A member can lie in any folder below its workspace.
                let member = |path: &&String| {
                    path.strip_prefix(workspace)
                        .is_some_and(|rest| rest.ends_with("/Cargo.toml"))
                };
                for path in std::iter::once(&own).chain(paths.iter().filter(member)) {
                    let cargo: toml::Value = super::audit::read(&ctx.root, path)?
                        .parse()
                        .map_err(|e| format!("{path}: {e}"))?;
                    let (what, version) = if *path == own {
                        let version = super::audit::at(&cargo, "workspace.package.version")?;
                        ("workspace", Some(version))
                    } else {
                        // A member that inherits the workspace version holds a
                        // table here, and one that names none holds nothing.
                        let version = super::audit::at(&cargo, "package.version").ok();
                        ("package", version.filter(|v| !v.is_table()))
                    };
                    if let Some(version) = version {
                        count += 1;
                        if version.as_str() != Some(expected) {
                            errors.push(format!(
                                "{path}: {what} version differs from meta.mios_version"
                            ));
                        }
                    }
                }
            }
            let path = "usr/lib/os-release";
            let text = super::audit::read(&ctx.root, path)?;
            let fields: BTreeMap<_, _> = text
                .lines()
                .filter_map(|line| line.split_once('='))
                .map(|(key, value)| (key, value.trim().trim_matches('"')))
                .collect();
            // The release after its fixed lead-in; a field without the lead-in
            // is compared whole, so it differs.
            for (key, lead) in [
                ("VERSION", ""),
                ("BUILD_ID", ""),
                ("IMAGE_VERSION", ""),
                ("OSTREE_VERSION", ""),
                ("PRETTY_NAME", "MiOS "),
                ("CPE_NAME", ":mios:"),
            ] {
                let Some(value) = fields.get(key).filter(|value| !value.is_empty()) else {
                    continue;
                };
                count += 1;
                let release = match value.rsplit_once(lead) {
                    Some((_, release)) if !lead.is_empty() => release,
                    _ => *value,
                };
                if release != expected {
                    errors.push(format!("{path}: {key} differs from meta.mios_version"));
                }
            }
            // The base's upstream release, not MiOS's: bootc-image-builder parses
            // VERSION_ID as a Fedora version and rejects a dotted MiOS release, and
            // a booted host reads the Fedora release from PLATFORM_ID.
            let fedora = super::audit::at(&policy, "versions.fedora")?
                .as_str()
                .filter(|s| !s.is_empty())
                .ok_or("empty versions.fedora")?;
            count += 2;
            if fields.get("VERSION_ID") != Some(&fedora) {
                errors.push(format!(
                    "{path}: VERSION_ID differs from versions.fedora (too many dots if MiOS's release)"
                ));
            }
            if fields
                .get("PLATFORM_ID")
                .and_then(|id| id.strip_prefix("platform:f"))
                != Some(fedora)
            {
                errors.push(format!(
                    "{path}: PLATFORM_ID differs from platform:f + versions.fedora"
                ));
            }
            super::audit::finish(count, errors, "version projections")
        })();
        if let Err(message) = result {
            return Verdict::Fail(message);
        }
        super::audit::native(ctx, "mios-gate", &["version-literals-ssot"])
    }
}

pub struct RootTomlSubsetCheck;
impl Check for RootTomlSubsetCheck {
    fn id(&self) -> &'static str {
        "check_root_toml_subset"
    }
    fn describe(&self) -> &'static str {
        "Assert root mios.toml is a valid subset of canonical SSOT"
    }
    fn run(&self, ctx: &DriftCtx) -> Verdict {
        // Only a file that is not there is optional; one that cannot be read fails.
        if std::fs::symlink_metadata(ctx.root.join("mios.toml"))
            .is_err_and(|e| e.kind() == std::io::ErrorKind::NotFound)
        {
            return Verdict::Skip(
                "optional root mios.toml absent; no subset comparison applicable".into(),
            );
        }
        super::audit::verdict((|| {
            fn keys(
                value: &toml::Value,
                prefix: &str,
                out: &mut std::collections::BTreeSet<String>,
            ) {
                if let Some(table) = value.as_table() {
                    for (key, child) in table {
                        let path = if prefix.is_empty() {
                            key.to_owned()
                        } else {
                            format!("{prefix}.{key}")
                        };
                        out.insert(path.clone());
                        keys(child, &path, out);
                    }
                }
            }
            let canonical = super::audit::ssot(ctx)?;
            let text = super::audit::read(&ctx.root, "mios.toml")?;
            // The other readers of mios.toml refuse the mark, which this parser skips.
            if text.starts_with('\u{feff}') {
                return Err("root mios.toml: starts with a byte-order mark".into());
            }
            let root: toml::Value = text.parse().map_err(|e| format!("root mios.toml: {e}"))?;
            let mut expected = std::collections::BTreeSet::new();
            let mut actual = std::collections::BTreeSet::new();
            keys(&canonical, "", &mut expected);
            keys(&root, "", &mut actual);
            let exceptions = [
                "autounattend",
                "bootstrap",
                "medicat",
                "containers",
                "ports.lan_firewall",
                "quadlets",
                "smoke_tests",
                "terminal.startup",
                "branding.windows",
                "branding.cursor",
                "branding.oem_",
                "branding.wallpaper",
                "branding.lockscreen",
                "branding.ui_font",
                "branding.font_substitute",
                "ai.enable_",
                "branding.living_wallpaper",
                "terminal.gui_min",
                "theme.terminal.dev_profile_name",
                "theme.terminal.hub_target_profile",
                "theme.terminal.summon_keys",
                "theme.terminal.summon_window_name",
                "mios_app",
            ];
            let errors = actual
                .difference(&expected)
                .filter(|key| !exceptions.iter().any(|prefix| key.starts_with(prefix)))
                .map(|key| format!("root mios.toml: {key} absent from canonical schema"))
                .collect();
            super::audit::finish(actual.len(), errors, "root TOML schema subset")
        })())
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::super::regen::testkit::run_rows;
    use super::*;

    const TOML: &str = "usr/share/mios/mios.toml";

    #[test]
    fn every_copy_of_the_version_must_equal_the_ssot() {
        const SSOT: &str = "[meta]\nmios_version = \"1.2.3\"\n[versions]\nfedora = \"45\"\n";
        const OS: &str = "usr/lib/os-release";
        const FIELDS: &str = "NAME=\"MiOS\"\nVERSION=\"1.2.3\"\nVERSION_ID=\"45\"\nPLATFORM_ID=\"platform:f45\"\nPRETTY_NAME=\"MiOS 1.2.3\"\nCPE_NAME=\"cpe:/o:mios-dev:mios:1.2.3\"\nBUILD_ID=\"1.2.3\"\nIMAGE_VERSION=\"1.2.3\"\nOSTREE_VERSION=\"1.2.3\"\n";
        const WORKSPACE: &str = "[workspace.package]\nversion = \"1.2.3\"\n";
        const INHERITS: &str = "[package]\nname = \"a\"\nversion.workspace = true\n";
        const PASS: &str =
            "[PASS] native mios-gate [\"version-literals-ssot\"] exit 0: literals clean";
        const ID: &str = "[FAIL] usr/lib/os-release: VERSION_ID differs from versions.fedora (too many dots if MiOS's release)";
        const PLATFORM: &str =
            "[FAIL] usr/lib/os-release: PLATFORM_ID differs from platform:f + versions.fedora";
        let field = |from: &str, to: &str| FIELDS.replace(from, to);
        run_rows(
            &VersionSSOTCheck,
            &[
                (TOML, Some(SSOT)),
                ("VERSION", Some("1.2.3\n")),
                (OS, Some(FIELDS)),
                ("Containerfile", Some("ARG MIOS_VERSION=1.2.3\nFROM base\n")),
                ("usr/share/mios/web/Containerfile", Some("FROM base\nARG MIOS_VERSION=\"1.2.3\"\n")),
                ("tools/native/Cargo.toml", Some(WORKSPACE)),
                ("tools/native/a/Cargo.toml", Some(INHERITS)),
                ("src/mios-rs/Cargo.toml", Some(WORKSPACE)),
                ("src/mios-rs/b/Cargo.toml", Some("[package]\nversion = \"1.2.3\"\n")),
                ("stubs/mios-gate", Some("#!/bin/sh\n\
                    [ \"$1 $2 $3\" = \"version-literals-ssot --root $MIOS_ROOT\" ] || { echo \"unexpected arguments: $*\"; exit 64; }\n\
                    [ ! -e \"$3/literal-drifted\" ] || { echo 'tool.sh:1 hardcodes 9.9.9'; exit 1; }\n\
                    echo 'literals clean'\n")),
            ],
            &[
                ("every copy agrees", &[], PASS),
                ("VERSION file", &[("VERSION", Some("9.9.9\n"))], "[FAIL] VERSION differs from meta.mios_version"),
                ("VERSION file missing", &[("VERSION", None)], "[FAIL] VERSION: OS ERROR"),
                ("root build argument", &[("Containerfile", Some("ARG MIOS_VERSION=9.9.9\n"))],
                 "[FAIL] Containerfile: ARG MIOS_VERSION differs from meta.mios_version"),
                ("sidecar build argument", &[("usr/share/mios/web/Containerfile", Some("ARG MIOS_VERSION='9.9.9'\n"))],
                 "[FAIL] usr/share/mios/web/Containerfile: ARG MIOS_VERSION differs from meta.mios_version"),
                ("both workspaces, in one run",
                 &[("tools/native/Cargo.toml", Some("[workspace.package]\nversion = \"9.9.9\"\n")), ("src/mios-rs/Cargo.toml", Some("[workspace.package]\nversion = \"9.9.9\"\n"))],
                 "[FAIL] tools/native/Cargo.toml: workspace version differs from meta.mios_version\nsrc/mios-rs/Cargo.toml: workspace version differs from meta.mios_version"),
                ("workspace manifest missing", &[("src/mios-rs/Cargo.toml", None)], "[FAIL] src/mios-rs/Cargo.toml: OS ERROR"),
                ("member with its own version", &[("tools/native/a/Cargo.toml", Some("[package]\nversion = \"9.9.9\"\n"))],
                 "[FAIL] tools/native/a/Cargo.toml: package version differs from meta.mios_version"),
                ("members in folders of their own, whatever their dependencies name",
                 &[("tools/native/crates/new/port/Cargo.toml", Some("[package]\nversion = \"9.9.9\"\n")),
                   ("tools/native/a/Cargo.toml", Some("[package]\nversion.workspace = true\n[dependencies]\nx = { version = \"8.8.8\" }\n"))],
                 "[FAIL] tools/native/crates/new/port/Cargo.toml: package version differs from meta.mios_version"),
                ("MiOS release as VERSION_ID", &[(OS, Some(&field("VERSION_ID=\"45\"", "VERSION_ID=\"1.2.3\"")))], ID),
                ("VERSION_ID missing", &[(OS, Some(&field("VERSION_ID=\"45\"\n", "")))], ID),
                ("PLATFORM_ID off the base", &[(OS, Some(&field("platform:f45", "platform:f1")))], PLATFORM),
                ("PLATFORM_ID missing", &[(OS, Some(&field("PLATFORM_ID=\"platform:f45\"\n", "")))], PLATFORM),
                ("IMAGE_VERSION", &[(OS, Some(&field("IMAGE_VERSION=\"1.2.3\"", "IMAGE_VERSION=\"9.9.9\"")))],
                 "[FAIL] usr/lib/os-release: IMAGE_VERSION differs from meta.mios_version"),
                ("every other release field", &[(OS, Some(&field("1.2.3", "9.9.9")))],
                 "[FAIL] usr/lib/os-release: VERSION differs from meta.mios_version\n\
                  usr/lib/os-release: BUILD_ID differs from meta.mios_version\n\
                  usr/lib/os-release: IMAGE_VERSION differs from meta.mios_version\n\
                  usr/lib/os-release: OSTREE_VERSION differs from meta.mios_version\n\
                  usr/lib/os-release: PRETTY_NAME differs from meta.mios_version\n\
                  usr/lib/os-release: CPE_NAME differs from meta.mios_version"),
                ("os-release missing", &[(OS, None)], "[FAIL] usr/lib/os-release: OS ERROR"),
                ("SSOT version empty", &[(TOML, Some(&SSOT.replace("1.2.3", "")))], "[FAIL] empty meta.mios_version"),
                ("SSOT base release empty", &[(TOML, Some(&SSOT.replace("45", "")))], "[FAIL] empty versions.fedora"),
                ("literal found by the native scan", &[("literal-drifted", Some(""))],
                 "[FAIL] mios-gate [\"version-literals-ssot\"] exit status: 1: tool.sh:1 hardcodes 9.9.9\n"),
                ("native scan missing", &[("stubs/mios-gate", None)],
                 "[FAIL] required native mios-gate unavailable; install the SSOT release catalog"),
            ],
        );
    }

    #[test]
    fn a_root_mios_toml_may_only_hold_canonical_keys() {
        run_rows(
            &RootTomlSubsetCheck,
            &[
                (TOML, Some("[meta]\nmios_version = \"1.2.3\"\n[ports]\nhermes = 1\n")),
                ("mios.toml", Some("[ports]\nhermes = 2\n")),
            ],
            &[
                ("subset with its own value", &[], "[PASS] root TOML schema subset: 2 subject(s) examined"),
                ("unknown table and key", &[("mios.toml", Some("[meta.planted]\nkey = \"drift\"\n"))],
                 "[FAIL] root mios.toml: meta.planted absent from canonical schema\nroot mios.toml: meta.planted.key absent from canonical schema"),
                ("installer-only tables", &[("mios.toml", Some("[bootstrap]\nx = 1\n[ai]\nenable_x = true\n"))],
                 "[FAIL] root mios.toml: ai absent from canonical schema"),
                ("no root file", &[("mios.toml", None)],
                 "[SKIP] optional root mios.toml absent; no subset comparison applicable"),
                ("empty root file", &[("mios.toml", Some(""))], "[FAIL] root TOML schema subset: no subjects examined"),
                ("byte-order mark", &[("mios.toml", Some("\u{feff}[ports]\nhermes = 2\n"))],
                 "[FAIL] root mios.toml: starts with a byte-order mark"),
                ("root file unreadable", &[("mios.toml", None), ("mios.toml/x", Some(""))], "[FAIL] mios.toml: OS ERROR"),
                ("canonical SSOT missing", &[(TOML, None)], "[FAIL] usr/share/mios/mios.toml: OS ERROR"),
            ],
        );
    }
}
