// AI-hint: Asserts usr/lib/containers/policy.json is the byte-exact, sound projection of [security.sigstore] and that every MiOS trust anchor it names ships under usr/share/pki/containers.
// AI-related: usr/share/mios/mios.toml, usr/lib/containers/policy.json, tools/native/mios-resolver/src/sigstore.rs, tools/native/mios-gen/src/main.rs, automation/49-cosign-policy.sh

use crate::Report;
use mios_resolver::sigstore;
use std::path::Path;

const CHECK: &str = "signature-policy";

fn cannot_run(why: impl Into<String>) -> Report {
    Report {
        check: CHECK.to_string(),
        ok: false,
        could_not_run: Some(why.into()),
        summary: String::new(),
        findings: Vec::new(),
    }
}

fn violation(findings: Vec<String>) -> Report {
    Report {
        check: CHECK.to_string(),
        ok: false,
        could_not_run: None,
        summary: String::new(),
        findings,
    }
}

pub fn check(root: &Path) -> Report {
    let artifact = sigstore::ARTIFACT;
    let ssot = root.join("usr/share/mios/mios.toml");
    if !ssot.is_file() {
        return cannot_run(format!("{} is missing", ssot.display()));
    }
    let resolved = match mios_resolver::resolve_vendor_projection(root) {
        Ok(v) => v,
        Err(e) => return cannot_run(format!("the vendor SSOT did not resolve: {e}")),
    };
    if resolved
        .get("security")
        .and_then(|s| s.get("sigstore"))
        .and_then(|s| s.as_table())
        .is_none()
    {
        return cannot_run("mios.toml declares no [security.sigstore] table");
    }

    // Absent is a violation, not a skip: the artifact is tracked, and a policy
    // that is not there is not a permissive policy -- it is an unknown one.
    let artifact_path = root.join(artifact);
    if !artifact_path.is_file() {
        return violation(vec![format!(
            "{artifact} is tracked but missing -- regenerate it: mios-gen cosign-policy"
        )]);
    }

    // An SSOT the renderer refuses is a finding, not a skip: it is exactly the
    // policy (invalid type, or a MiOS image accepted unsigned) this gate exists for.
    let policy = match sigstore::render(&resolved) {
        Ok(p) => p,
        Err(e) => {
            return violation(vec![format!(
                "[security.sigstore] does not project to a sound policy: {e}"
            )])
        }
    };

    let Ok(current) = std::fs::read_to_string(&artifact_path) else {
        return cannot_run(format!("{artifact} could not be read"));
    };
    let mut findings = Vec::new();
    // Bytes, not parsed JSON: a compact or reordered file that means the same
    // thing is still a hand edit the writer would not produce (Law 8).
    if current != policy.json {
        findings.push(format!(
            "{artifact} is not what [security.sigstore] projects -- regenerate it: mios-gen cosign-policy"
        ));
    }
    // The bake installs these from the tree and refuses a missing one; failing
    // here keeps that from first surfacing an hour into an image build.
    for anchor in &policy.anchors {
        let rel = anchor.trim_start_matches('/');
        let p = root.join(rel);
        let regular = std::fs::symlink_metadata(&p)
            .map(|m| m.file_type().is_file() && m.len() > 0)
            .unwrap_or(false);
        if !regular {
            findings.push(format!(
                "MiOS trust anchor {anchor} is named by {artifact} for {} but the tree ships no {rel} \
                 -- the MiOS signing key is an operator secret (task_3536): create it with \
                 `cosign generate-key-pair`, keep the private key as a publisher secret, and commit \
                 only the public key at {rel}",
                policy.mios_namespace
            ));
        }
    }

    let ok = findings.is_empty();
    Report {
        check: CHECK.to_string(),
        ok,
        could_not_run: None,
        summary: format!(
            "{artifact} matches [security.sigstore]; {} is sigstoreSigned by {} MiOS anchor(s), all shipped",
            policy.mios_namespace,
            policy.anchors.len()
        ),
        findings,
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;
    use std::fs;

    const SSOT: &str = "[image]\nname = \"ghcr.io/mios-dev/mios\"\n[security.sigstore]\npolicy_mode = \"insecureAcceptAnything\"\n\
        [[security.sigstore.scopes]]\ntransport = \"docker\"\nscope = \"ghcr.io/mios-dev\"\ntype = \"sigstoreSigned\"\n\
        key_paths = [\"/usr/share/pki/containers/mios-cosign.pub\"]\n";
    const TOML: &str = "usr/share/mios/mios.toml";
    const ANCHOR: &str = "usr/share/pki/containers/mios-cosign.pub";

    fn write(root: &Path, rel: &str, text: &str) {
        fs::create_dir_all(root.join(rel).parent().unwrap()).unwrap();
        fs::write(root.join(rel), text).unwrap();
    }

    /// A sound tree, one change to it, and every finding (by a phrase of it) that must follow.
    #[test]
    fn the_shipped_policy_is_the_sound_projection_of_the_ssot() {
        type Plant = fn(&Path);
        type Row = (
            &'static str,
            Plant,
            Result<&'static [&'static str], &'static str>,
        );
        const STALE: &str = "is not what [security.sigstore] projects";
        const UNSHIPPED: &str = "the tree ships no usr/share/pki/containers/mios-cosign.pub";
        let rows: &[Row] = &[
            (
                "a sound projection with its anchor shipped",
                |_| (),
                Ok(&[]),
            ),
            (
                "a missing anchor",
                |r| fs::remove_file(r.join(ANCHOR)).unwrap(),
                Ok(&[UNSHIPPED]),
            ),
            (
                "an empty anchor",
                |r| write(r, ANCHOR, ""),
                Ok(&[UNSHIPPED]),
            ),
            (
                "a symlinked anchor is not shipped",
                |r| {
                    fs::remove_file(r.join(ANCHOR)).unwrap();
                    // A link to a file that exists, so only its being a link fails it.
                    std::os::unix::fs::symlink(r.join(TOML), r.join(ANCHOR)).unwrap();
                },
                Ok(&[UNSHIPPED]),
            ),
            (
                "an insecure SSOT is a finding, not a skip",
                |r| {
                    write(
                        r,
                        TOML,
                        &SSOT
                            .replace("\"sigstoreSigned\"", "\"insecureAcceptAnything\"")
                            .replace(
                                "key_paths = [\"/usr/share/pki/containers/mios-cosign.pub\"]\n",
                                "",
                            ),
                    );
                },
                Ok(&["MiOS-owned"]),
            ),
            (
                "a policy type that does not exist",
                |r| {
                    write(
                        r,
                        TOML,
                        &SSOT.replace("insecureAcceptAnything", "insecureAcceptEverything"),
                    )
                },
                Ok(&["insecureAcceptEverything"]),
            ),
            (
                "the same meaning in other bytes",
                |r| {
                    let text = fs::read_to_string(r.join(sigstore::ARTIFACT)).unwrap();
                    let compact: serde_json::Value = serde_json::from_str(&text).unwrap();
                    write(r, sigstore::ARTIFACT, &compact.to_string());
                },
                Ok(&[STALE]),
            ),
            (
                "a hand-edited policy",
                |r| {
                    write(
                        r,
                        sigstore::ARTIFACT,
                        "{\"default\":[{\"type\":\"reject\"}]}\n",
                    )
                },
                Ok(&[STALE]),
            ),
            (
                "the SSOT moved and the policy did not",
                |r| write(r, TOML, &SSOT.replace("insecureAcceptAnything", "reject")),
                Ok(&[STALE]),
            ),
            (
                "a missing policy is a finding, not a skip",
                |r| fs::remove_file(r.join(sigstore::ARTIFACT)).unwrap(),
                Ok(&["is tracked but missing"]),
            ),
            (
                "no [security.sigstore]",
                |r| write(r, TOML, "[image]\nname = \"x\"\n"),
                Err("declares no [security.sigstore] table"),
            ),
            (
                "an SSOT that does not parse",
                |r| write(r, TOML, "[image\n"),
                Err("the vendor SSOT did not resolve"),
            ),
            (
                "no SSOT",
                |r| fs::remove_file(r.join(TOML)).unwrap(),
                Err("mios.toml is missing"),
            ),
            (
                "a policy that is not text",
                |r| fs::write(r.join(sigstore::ARTIFACT), b"\xff\xfe").unwrap(),
                Err("could not be read"),
            ),
        ];
        let mut failed = Vec::new();
        for (name, plant, want) in rows {
            let d = tempfile::tempdir().unwrap();
            write(d.path(), TOML, SSOT);
            write(
                d.path(),
                sigstore::ARTIFACT,
                &sigstore::render(&SSOT.parse().unwrap()).unwrap().json,
            );
            write(d.path(), ANCHOR, "-----BEGIN PUBLIC KEY-----\n");
            plant(d.path());
            let r = check(d.path());
            let good = match want {
                Ok(says) => {
                    r.could_not_run.is_none()
                        && r.ok == says.is_empty()
                        && r.findings.len() == says.len()
                        && r.findings.iter().zip(*says).all(|(f, s)| f.contains(s))
                }
                Err(why) => !r.ok && r.could_not_run.as_ref().is_some_and(|w| w.contains(why)),
            };
            if !good {
                failed.push(format!(
                    "{name}: want {want:?}, got {:?} {:?}",
                    r.could_not_run, r.findings
                ));
            }
        }
        assert!(failed.is_empty(), "\n{}", failed.join("\n"));
    }
}
