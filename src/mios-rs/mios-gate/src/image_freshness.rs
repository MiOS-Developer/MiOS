// AI-hint: Asserts every MiOS image pinned to the podman machine OS uses its newest STABLE tag, from registry facts fetched by tools/fetch-image-facts.sh; all three pins must agree, the container pin through [image].machine_os_mirror when one is set.
// AI-related: tools/fetch-image-facts.sh, usr/share/mios/mios.toml, .github/workflows/mios-ci.yml

use crate::Report;
use std::path::Path;

const CHECK: &str = "image-freshness";
const SSOT: &str = "usr/share/mios/mios.toml";
const FACTS: &str = ".artifacts/image-facts.json";

fn cannot_run(why: impl Into<String>) -> Report {
    Report {
        check: CHECK.to_string(),
        ok: false,
        could_not_run: Some(why.into()),
        summary: String::new(),
        findings: Vec::new(),
    }
}

/// "6.1" -> [6, 1]; tags that are not dotted numbers (next, 6.1-amd64) are not releases.
fn version(tag: &str) -> Option<Vec<u64>> {
    tag.split('.').map(|p| p.parse::<u64>().ok()).collect()
}

/// The highest release tag whose stream is "stable".
fn newest_stable(streams: &serde_json::Map<String, serde_json::Value>) -> Option<String> {
    streams
        .iter()
        .filter(|(_, s)| s.as_str() == Some("stable"))
        .filter_map(|(t, _)| version(t).map(|v| (v, t.clone())))
        .max()
        .map(|(_, t)| t)
}

fn str_at<'a>(v: &'a toml::Value, path: &[&str]) -> Option<&'a str> {
    path.iter().try_fold(v, |acc, k| acc.get(*k))?.as_str()
}

pub fn check(root: &Path) -> Report {
    let Ok(text) = std::fs::read_to_string(root.join(SSOT)) else {
        return cannot_run(format!("{SSOT} could not be read"));
    };
    let Ok(ssot) = text.parse::<toml::Value>() else {
        return cannot_run(format!("{SSOT} did not parse"));
    };
    let (Some(repo), Some(tag)) = (
        str_at(&ssot, &["image", "machine_os_repo"]),
        str_at(&ssot, &["image", "machine_os_tag"]),
    ) else {
        return cannot_run("[image].machine_os_repo/machine_os_tag are not set");
    };
    let Ok(raw) = std::fs::read_to_string(root.join(FACTS)) else {
        return cannot_run(format!(
            "{FACTS} is absent -- run tools/fetch-image-facts.sh; no registry facts is not a pass"
        ));
    };
    let Ok(facts) = serde_json::from_str::<serde_json::Value>(&raw) else {
        return cannot_run(format!("{FACTS} is not JSON"));
    };
    let Some(streams) = facts.get(repo).and_then(|v| v.as_object()) else {
        return cannot_run(format!("{FACTS} holds no tags for {repo}"));
    };
    let Some(want) = newest_stable(streams) else {
        return cannot_run(format!("{FACTS} lists no stable release of {repo}"));
    };
    // A newer release whose stream the registry did not say may be the stable one.
    if let Some((unknown, _)) = streams.iter().find(|(t, s)| {
        s.as_str().is_none_or(str::is_empty) && version(t).is_some_and(|v| Some(v) > version(&want))
    }) {
        return cannot_run(format!(
            "{FACTS} gives no stream for {repo}:{unknown}, which is newer than {want}"
        ));
    }

    let mut findings = Vec::new();
    if tag != want {
        findings.push(format!(
            "[image].machine_os_tag is {tag} but the newest stable {repo} is {want}"
        ));
    }
    let full = format!("{repo}:{want}");
    // MiOS-DEV boots the upstream index (it carries the disk images); the
    // container pin may name the container-only mirror of the same tag.
    let mirror = str_at(&ssot, &["image", "machine_os_mirror"])
        .map_or_else(|| full.clone(), |m| format!("{m}:{want}"));
    for (key, path, expect) in [
        (
            "[bootstrap.dev_vm].base_image",
            &["bootstrap", "dev_vm", "base_image"][..],
            &full,
        ),
        ("[ci.fedora].image", &["ci", "fedora", "image"][..], &mirror),
    ] {
        match str_at(&ssot, path) {
            Some(v) if v == expect => {}
            Some(v) => findings.push(format!("{key} is {v}, not {expect}")),
            None => findings.push(format!("{key} is not set")),
        }
    }

    Report {
        check: CHECK.to_string(),
        ok: findings.is_empty(),
        could_not_run: None,
        summary: format!("every machine-os pin is {want}, the newest stable release ({full}; container pin {mirror})"),
        findings,
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    const REPO: &str = "quay.io/podman/machine-os";
    const MIRROR: &str = "ghcr.io/mios-dev/machine-os";

    /// (case, pinned tag, mirror and the container pin beside it, facts file, wanted):
    /// Ok = clean, or every finding; Err = why the check could not run.
    type Row = (
        &'static str,
        &'static str,
        Option<&'static str>,
        Option<&'static str>,
        Result<&'static [&'static str], &'static str>,
    );

    #[test]
    fn pins_against_registry_facts() {
        const NEXT: Option<&str> = Some(
            r#"{"quay.io/podman/machine-os":{"6.0":"stable","6.1":"stable","6.2":"next","next":"next"}}"#,
        );
        let rows: &[Row] = &[
            ("a newer prerelease does not count", "6.1", None, NEXT, Ok(&[])),
            (
                "a newer stable release fails every pin",
                "6.1",
                None,
                Some(r#"{"quay.io/podman/machine-os":{"6.0":"stable","6.1":"stable","6.2":"stable"}}"#),
                Ok(&[
                    "[image].machine_os_tag is 6.1 but the newest stable quay.io/podman/machine-os is 6.2",
                    "[bootstrap.dev_vm].base_image is quay.io/podman/machine-os:6.1, not quay.io/podman/machine-os:6.2",
                    "[ci.fedora].image is quay.io/podman/machine-os:6.1, not quay.io/podman/machine-os:6.2",
                ]),
            ),
            (
                "releases compare as numbers",
                "6.9",
                None,
                Some(r#"{"quay.io/podman/machine-os":{"6.9":"stable","6.10":"stable"}}"#),
                Ok(&[
                    "[image].machine_os_tag is 6.9 but the newest stable quay.io/podman/machine-os is 6.10",
                    "[bootstrap.dev_vm].base_image is quay.io/podman/machine-os:6.9, not quay.io/podman/machine-os:6.10",
                    "[ci.fedora].image is quay.io/podman/machine-os:6.9, not quay.io/podman/machine-os:6.10",
                ]),
            ),
            ("the container pin names the mirror", "6.1", Some("ghcr.io/mios-dev/machine-os:6.1"), NEXT, Ok(&[])),
            (
                "with a mirror the upstream container pin fails",
                "6.1",
                Some("quay.io/podman/machine-os:6.1"),
                NEXT,
                Ok(&["[ci.fedora].image is quay.io/podman/machine-os:6.1, not ghcr.io/mios-dev/machine-os:6.1"]),
            ),
            (
                "a stale mirror tag",
                "6.1",
                Some("ghcr.io/mios-dev/machine-os:6.0"),
                NEXT,
                Ok(&["[ci.fedora].image is ghcr.io/mios-dev/machine-os:6.0, not ghcr.io/mios-dev/machine-os:6.1"]),
            ),
            (
                "no facts",
                "6.1",
                None,
                None,
                Err(".artifacts/image-facts.json is absent -- run tools/fetch-image-facts.sh; no registry facts is not a pass"),
            ),
            ("facts that are not JSON", "6.1", None, Some("<html>"), Err(".artifacts/image-facts.json is not JSON")),
            (
                "facts of another image",
                "6.1",
                None,
                Some(r#"{"other":{"6.1":"stable"}}"#),
                Err(".artifacts/image-facts.json holds no tags for quay.io/podman/machine-os"),
            ),
            (
                "no stable release listed",
                "6.1",
                None,
                Some(r#"{"quay.io/podman/machine-os":{"6.1":"next"}}"#),
                Err(".artifacts/image-facts.json lists no stable release of quay.io/podman/machine-os"),
            ),
            (
                "a newer release of unknown stream",
                "6.1",
                None,
                Some(r#"{"quay.io/podman/machine-os":{"5.0":"","6.1":"stable","6.2":""}}"#),
                Err(".artifacts/image-facts.json gives no stream for quay.io/podman/machine-os:6.2, which is newer than 6.1"),
            ),
            ("no pinned tag", "", None, NEXT, Err("[image].machine_os_repo/machine_os_tag are not set")),
        ];
        let mut failed = Vec::new();
        for (name, tag, mirrored, facts, want) in rows {
            let dir = tempfile::tempdir().unwrap();
            for sub in ["usr/share/mios", ".artifacts"] {
                std::fs::create_dir_all(dir.path().join(sub)).unwrap();
            }
            let pin = format!("{REPO}:{tag}");
            let mut ssot = format!("[image]\nmachine_os_repo = \"{REPO}\"\n");
            if !tag.is_empty() {
                ssot += &format!("machine_os_tag = \"{tag}\"\n");
            }
            if mirrored.is_some() {
                ssot += &format!("machine_os_mirror = \"{MIRROR}\"\n");
            }
            ssot += &format!(
                "[bootstrap.dev_vm]\nbase_image = \"{pin}\"\n[ci.fedora]\nimage = \"{}\"\n",
                mirrored.unwrap_or(&pin)
            );
            std::fs::write(dir.path().join(SSOT), ssot).unwrap();
            if let Some(facts) = facts {
                std::fs::write(dir.path().join(FACTS), facts).unwrap();
            }
            let report = check(dir.path());
            let met = match want {
                Ok(findings) => {
                    report.could_not_run.is_none()
                        && report.findings == *findings
                        && report.ok == findings.is_empty()
                }
                Err(why) => report.could_not_run.as_deref() == Some(*why),
            };
            if !met {
                failed.push(format!(
                    "{name}: {:?} {:#?}",
                    report.could_not_run, report.findings
                ));
            }
        }
        assert!(failed.is_empty(), "{}", failed.join("\n"));
    }
}
