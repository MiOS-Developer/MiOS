// AI-hint: Verify the exact reviewed RomM release's Sigstore evidence offline.
// AI-related: tools/native/mios-gen/src/k3s.rs, usr/share/mios/mios.toml
//
// This is an immutable release trust lock. Caller TOML, stdin, the environment and
// cached verification reports cannot supply keys, evidence paths or verdicts.
// Attestations bind the release index to Linux amd64. This is an audit,
// never a check of a running service or the active writer. bind_runtime compares a
// caller's record of the running database with the signed image: a claim, never a verification.
// Upstream sources and verification instructions are in evidence/README.md. It grants
// no authority to deploy, fetch images, mount a Vault or access credentials.
use serde_json::{json, Value};
use sha2::{Digest, Sha256};

const IMAGE: &str = "ghcr.io/rommapp/romm";
const REPO: &str = "rommapp/romm";
const URL: &str = "https://github.com/rommapp/romm";
const TAG: &str = "refs/tags/5.5.2";
const COMMIT: &str = "5c58486bfbf647878f23812c6e1919d7b63fe6ed";
const BUILDER: &str = "https://github.com/rommapp/romm/.github/workflows/build.yml@refs/tags/5.5.2";
const ISSUER: &str = "https://token.actions.githubusercontent.com";
const PREDICATE: &str = "https://slsa.dev/provenance/v1";
const INDEX: &str = "2a25d29b01e74189b6d64565a9a71ca4c5bd578a2acf45abdc13477599da7076";
const AMD64: &str = "c24812bfffcf0bb44448cd4501b4b8de6e6a45f896faf44e39bc989de701ba67";
const ROOT: &str = "b751601b8a079b8cbacff365715fa4f4dd769f90aed105cf517debc3903fcd91";
const BUNDLE: &str = "301b0ae3c73a7924ba1da7e870f95270816a9afdd5df8a75a00ecc55c82395ce";
const CONFIG: &str = "sha256:6403190f8eceb0ad0e2b6f8f67db0cd257b366517a19e6a606d90ca6652acb51";
const RAW_INDEX: &[u8] = include_bytes!("evidence/index.json");
const RAW_CHILD: &[u8] = include_bytes!("evidence/amd64.json");
const RAW_ROOT: &[u8] = include_bytes!("evidence/trusted-root.jsonl");
const RAW_BUNDLE: &[u8] = include_bytes!("evidence/attestation.jsonl");

fn check(ok: bool, what: &str) -> Result<(), String> {
    if ok {
        Ok(())
    } else {
        Err(format!("RomM provenance rejected: {what}"))
    }
}

fn pinned(bytes: &[u8], expected: &str) -> Result<(), String> {
    check(
        format!("{:x}", Sha256::digest(bytes)) == expected,
        "release evidence hash mismatch",
    )
}

fn decode(bytes: &[u8]) -> Result<Value, String> {
    serde_json::from_slice(bytes).map_err(|_| "RomM provenance: malformed JSON".to_owned())
}

fn manifests(index: &Value, child: &Value, size: usize) -> Result<(), String> {
    let a = &index["annotations"];
    check(
        index["schemaVersion"] == 2
            && index["mediaType"] == "application/vnd.oci.image.index.v1+json"
            && a["org.opencontainers.image.source"] == URL
            && a["org.opencontainers.image.licenses"] == "AGPL-3.0-only"
            && a["org.opencontainers.image.version"] == "5.5.2"
            && a["org.opencontainers.image.revision"] == COMMIT,
        "OCI release",
    )?;
    let mut exact = index["manifests"]
        .as_array()
        .ok_or("RomM: missing manifests")?
        .iter()
        .filter(|x| x["platform"]["os"] == "linux" && x["platform"]["architecture"] == "amd64");
    let row = exact.next().ok_or("RomM: missing linux/amd64")?;
    check(
        exact.next().is_none()
            && row["mediaType"] == "application/vnd.oci.image.manifest.v1+json"
            && row["digest"] == format!("sha256:{AMD64}")
            && row["size"].as_u64() == Some(size as u64)
            && child["mediaType"] == row["mediaType"]
            && child["schemaVersion"] == 2
            && child["config"]["mediaType"] == "application/vnd.oci.image.config.v1+json"
            && child["config"]["digest"] == CONFIG,
        "ambiguous or mismatched Linux amd64 manifest",
    )
}

fn inspect(results: &Value) -> Result<(), String> {
    check(
        results.as_array().is_some_and(|a| a.len() == 1),
        "expected one verified statement",
    )?;
    let r = &results[0]["verificationResult"];
    let c = &r["signature"]["certificate"];
    let s = &r["statement"];
    let p = &s["predicate"];
    let d = &p["buildDefinition"];
    let g = &d["internalParameters"]["github"];
    check(
        c["issuer"] == ISSUER
            && c["subjectAlternativeName"] == BUILDER
            && c["sourceRepositoryURI"] == URL
            && c["sourceRepositoryRef"] == TAG
            && c["sourceRepositoryDigest"] == COMMIT
            && c["buildSignerURI"] == BUILDER
            && c["buildSignerDigest"] == COMMIT
            && c["buildConfigDigest"] == COMMIT
            && c["buildConfigURI"] == BUILDER
            && c["buildTrigger"] == "release"
            && c["sourceRepositoryIdentifier"] == "611338935"
            && c["sourceRepositoryOwnerIdentifier"] == "164058018"
            && c["runnerEnvironment"] == "github-hosted",
        "certificate identity or runner",
    )?;
    check(
        r["verifiedTimestamps"].as_array().is_some_and(|rows| {
            rows.iter().any(|t| {
                t["type"] == "Tlog"
                    && t["uri"] == "https://rekor.sigstore.dev"
                    && t["timestamp"].as_str().is_some_and(|v| !v.is_empty())
            })
        }),
        "missing transparency verification",
    )?;
    check(
        s["_type"] == "https://in-toto.io/Statement/v1"
            && s["predicateType"] == PREDICATE
            && s["subject"] == json!([{"name": IMAGE, "digest":{"sha256": INDEX}}])
            && d["buildType"] == "https://actions.github.io/buildtypes/workflow/v1"
            && d["externalParameters"]["workflow"]
                == json!({
                    "path": ".github/workflows/build.yml", "ref": TAG, "repository": URL
                })
            && d["resolvedDependencies"]
                == json!([{
                    "digest": {"gitCommit": COMMIT}, "uri": format!("git+{URL}@{TAG}")
                }])
            && g["repository_id"] == "611338935"
            && g["repository_owner_id"] == "164058018"
            && g["event_name"] == "release"
            && g["runner_environment"] == "github-hosted"
            && p["runDetails"]["builder"]["id"] == BUILDER,
        "signed SLSA identity or subject",
    )
}

// Public publisher evidence supplied at build time. Only the reviewed
// Bookworm variant is eligible, and only by its verified amd64 digest.
const PG_TAG: &str = "ghcr.io/cloudnative-pg/postgresql:18.7-minimal-bookworm";
const PG_IMAGE: &str = "ghcr.io/cloudnative-pg/postgresql";
const PG_REPO: &str = "cloudnative-pg/postgres-containers";
const PG_URL: &str = "https://github.com/cloudnative-pg/postgres-containers";
const PG_REF: &str = "refs/heads/main";
const PG_WORKFLOW: &str = "https://github.com/cloudnative-pg/postgres-containers/.github/workflows/bake_targets.yml@refs/heads/main";
const PG_CONFIG_URI: &str = "https://github.com/cloudnative-pg/postgres-containers/.github/workflows/bake.yml@refs/heads/main";
const PG_PREDICATE: &str = "https://sigstore.dev/cosign/sign/v1";
const PG_COMMIT: &str = "e3de366a7cc26f33ea7c9db2a06e3f9e12d8b759";
const PG_INDEX_SHA: &str = "0c2ef2cbcbf0562592ad42783db9dec906008a602ff80633c5d102b608c8929a";
const PG_CHILD_SHA: &str = "f0948381dca3fc139d70fe722877186f17e9d7ecca849badc1a9eb989ae04803";
const PG_CONFIG_SHA: &str = "7b5ac4733fc7c1c805a3fa3d91cd003c1afb052cbe4128bb542950a1144c914e";
const PG_BUNDLE_SHA: &str = "1307486b68ea80bf3674753a5a58b9384ccd2ac9e47f97155e09d506c4b2a3b2";
const PG_INDEX: &[u8] = include_bytes!("evidence/postgres/index.json");
const PG_CHILD: &[u8] = include_bytes!("evidence/postgres/amd64.json");
const PG_CONFIG: &[u8] = include_bytes!("evidence/postgres/config.json");
const PG_BUNDLE: &[u8] = include_bytes!("evidence/postgres/bundle.jsonl");

struct Evidence {
    index: &'static [u8],
    bundle: &'static [u8],
    repo: &'static str,
    signer: &'static str,
    revision: &'static str,
    git_ref: &'static str,
    predicate: &'static str,
}

fn digest(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}

fn pg_statement(results: &Value) -> Result<(), String> {
    check(
        results.as_array().is_some_and(|a| a.len() == 1),
        "single PostgreSQL statement",
    )?;
    let r = &results[0]["verificationResult"];
    let c = &r["signature"]["certificate"];
    check(
        c["issuer"] == ISSUER
            && c["subjectAlternativeName"] == PG_WORKFLOW
            && c["buildSignerURI"] == PG_WORKFLOW
            && c["buildConfigURI"] == PG_CONFIG_URI
            && c["sourceRepositoryURI"] == PG_URL
            && c["sourceRepositoryIdentifier"] == "470518393"
            && c["sourceRepositoryOwnerIdentifier"] == "100373852"
            && c["sourceRepositoryRef"] == PG_REF
            && c["sourceRepositoryDigest"] == PG_COMMIT
            && c["buildConfigDigest"] == PG_COMMIT
            && c["buildSignerDigest"] == PG_COMMIT
            && c["buildTrigger"] == "schedule"
            && c["runnerEnvironment"] == "github-hosted",
        "PostgreSQL publisher identity",
    )?;
    check(
        r["verifiedTimestamps"].as_array().is_some_and(|times| {
            times.iter().any(|t| {
                t["type"] == "Tlog"
                    && t["uri"] == "https://rekor.sigstore.dev"
                    && t["timestamp"].as_str().is_some_and(|s| !s.is_empty())
            })
        }),
        "PostgreSQL transparency entry",
    )?;
    // Cosign v3 signs the index digest. There is no repository name or
    // build provenance predicate in this statement. Bind those separately.
    let s = &r["statement"];
    check(
        s["_type"] == "https://in-toto.io/Statement/v1"
            && s["predicateType"] == PG_PREDICATE
            && s["subject"] == json!([{"digest":{"sha256":digest(PG_INDEX)},"annotations":{}}])
            && s["predicate"] == json!({}),
        "PostgreSQL signed subject",
    )
}

fn pg_manifests(index: &Value, child: &Value, config: &Value) -> Result<(), String> {
    check(
        index["schemaVersion"] == 2
            && index["mediaType"] == "application/vnd.oci.image.index.v1+json"
            && config["architecture"] == "amd64"
            && config["os"] == "linux"
            && config["config"]["User"] == "26",
        "PostgreSQL platform and runtime user",
    )?;
    for labels in [&index["annotations"], &config["config"]["Labels"]] {
        check(
            labels["org.opencontainers.image.source"] == PG_URL
                && labels["org.opencontainers.image.revision"] == PG_COMMIT
                && labels["org.opencontainers.image.version"] == "18.7"
                && labels["org.opencontainers.image.title"]
                    == "CloudNativePG PostgreSQL 18.7 minimal"
                && labels["org.opencontainers.image.base.name"]
                    == "docker.io/library/debian:bookworm-slim",
            "PostgreSQL base or build source",
        )?;
    }
    let mut matches = index["manifests"]
        .as_array()
        .ok_or("PostgreSQL manifest list")?
        .iter()
        .filter(|m| m["platform"]["os"] == "linux" && m["platform"]["architecture"] == "amd64");
    let row = matches.next().ok_or("PostgreSQL missing linux/amd64")?;
    check(
        matches.next().is_none()
            && row["mediaType"] == "application/vnd.oci.image.manifest.v1+json"
            && row["digest"] == format!("sha256:{}", digest(PG_CHILD))
            && row["size"].as_u64() == Some(PG_CHILD.len() as u64)
            && child["schemaVersion"] == 2
            && child["mediaType"] == row["mediaType"]
            && child["config"]["mediaType"] == "application/vnd.oci.image.config.v1+json"
            && child["config"]["size"].as_u64() == Some(PG_CONFIG.len() as u64)
            && child["config"]["digest"] == format!("sha256:{}", digest(PG_CONFIG)),
        "PostgreSQL index, child or config mismatch",
    )
}

fn verify_database(intent: &str) -> Result<Value, String> {
    check(
        intent == PG_TAG
            || intent == format!("{PG_IMAGE}@sha256:{PG_INDEX_SHA}")
            || intent == format!("{PG_IMAGE}@sha256:{PG_CHILD_SHA}"),
        "unreviewed PostgreSQL repository, digest or variant",
    )?;
    for (raw, sha) in [
        (RAW_ROOT, ROOT),
        (PG_INDEX, PG_INDEX_SHA),
        (PG_CHILD, PG_CHILD_SHA),
        (PG_CONFIG, PG_CONFIG_SHA),
        (PG_BUNDLE, PG_BUNDLE_SHA),
    ] {
        pinned(raw, sha)?;
    }
    pg_manifests(&decode(PG_INDEX)?, &decode(PG_CHILD)?, &decode(PG_CONFIG)?)?;
    let result = offline_statement(&Evidence {
        index: PG_INDEX,
        bundle: PG_BUNDLE,
        repo: PG_REPO,
        signer: PG_WORKFLOW,
        revision: PG_COMMIT,
        git_ref: PG_REF,
        predicate: PG_PREDICATE,
    })?;
    pg_statement(&result)?;
    Ok(json!({
      "intent":intent, "publisher_signature_verified":true, "predicate":PG_PREDICATE,
      "source_revision":PG_COMMIT, "workflow":PG_WORKFLOW, "issuer":ISSUER,
      "trust_root_sha256":ROOT, "signature_sha256":digest(PG_BUNDLE),
      "index":format!("{PG_IMAGE}@sha256:{}",digest(PG_INDEX)),
      "linux_amd64":format!("{PG_IMAGE}@sha256:{}",digest(PG_CHILD)),
      "config_descriptor":format!("sha256:{}",digest(PG_CONFIG)),
      "runtime_identity_verified":false, "live_deploy_allowed":false
    }))
}
/// Compare a verified database report with a record of the container that runs
/// it (`podman inspect` of the running database container: `ImageDigest`,
/// `Image`, `Config.User`). The record is caller data, so a match is only a claim:
/// it sets `runtime_record_matches`, never `runtime_identity_verified`, which needs
/// evidence mios-gen gathers itself. A mismatch refuses; `live_deploy_allowed`
/// stays false either way.
fn bind_runtime(report: &Value, observed: &Value) -> Result<Value, String> {
    check(
        report["publisher_signature_verified"] == json!(true)
            && report["linux_amd64"] == json!(format!("{PG_IMAGE}@sha256:{PG_CHILD_SHA}"))
            && report["config_descriptor"] == json!(format!("sha256:{PG_CONFIG_SHA}")),
        "database report is not the verified PostgreSQL publisher evidence",
    )?;
    let field = |key: &str| observed.get(key).and_then(Value::as_str).unwrap_or("");
    let manifest = field("image_digest");
    check(
        manifest == format!("sha256:{PG_CHILD_SHA}")
            || manifest == format!("sha256:{PG_INDEX_SHA}"),
        "running database manifest is not the signed PostgreSQL index or child",
    )?;
    let image_id = field("image_id");
    check(
        image_id.strip_prefix("sha256:").unwrap_or(image_id) == PG_CONFIG_SHA,
        "running database image configuration is not the signed child's",
    )?;
    let pinned_user = decode(PG_CONFIG)?["config"]["User"].clone();
    check(
        !field("user").is_empty() && json!(field("user")) == pinned_user,
        "running database user is not the signed image's user",
    )?;
    let mut bound = report.clone();
    bound["runtime_record_matches"] = json!(true);
    bound["runtime_image_id"] = json!(format!("sha256:{PG_CONFIG_SHA}"));
    bound["runtime_identity_verified"] = json!(false);
    bound["live_deploy_allowed"] = json!(false);
    Ok(bound)
}

fn offline_statement(spec: &Evidence) -> Result<Value, String> {
    check(
        !spec.index.is_empty() && !spec.bundle.is_empty(),
        "missing upstream evidence",
    )?;
    run_verifier(spec)
}

#[cfg(target_os = "linux")]
fn run_verifier(spec: &Evidence) -> Result<Value, String> {
    use std::fs;
    use std::os::unix::fs::{MetadataExt, PermissionsExt};
    use std::process::{Command, Stdio};

    let gh = "/usr/bin/gh";
    let meta = fs::symlink_metadata(gh).map_err(|_| "RomM: missing offline verifier")?;
    check(
        meta.is_file() && meta.uid() == 0 && meta.mode() & 0o022 == 0,
        "untrusted verifier path",
    )?;
    let scratch = tempfile::Builder::new()
        .prefix("mios-romm-")
        .permissions(fs::Permissions::from_mode(0o700))
        .tempdir_in("/tmp")
        .map_err(|_| "RomM: could not create private verification directory")?;
    for (name, bytes) in [
        ("index.json", spec.index),
        ("attestation.jsonl", spec.bundle),
        ("trusted-root.jsonl", RAW_ROOT),
    ] {
        fs::write(scratch.path().join(name), bytes)
            .map_err(|_| "RomM: cannot stage immutable evidence")?;
    }
    let output = Command::new(gh)
        .current_dir(scratch.path())
        .env_clear()
        .env("HOME", scratch.path())
        .env("PATH", "/usr/bin")
        .env("GH_NO_UPDATE_NOTIFIER", "1")
        .env("GH_NO_EXTENSION_UPDATE_NOTIFIER", "1")
        .env("GH_PROMPT_DISABLED", "1")
        .stdin(Stdio::null())
        .args([
            "attestation",
            "verify",
            "index.json",
            "--repo",
            spec.repo,
            "--bundle",
            "attestation.jsonl",
            "--custom-trusted-root",
            "trusted-root.jsonl",
            "--cert-identity",
            spec.signer,
            "--cert-oidc-issuer",
            ISSUER,
            "--deny-self-hosted-runners",
            "--source-digest",
            spec.revision,
            "--signer-digest",
            spec.revision,
            "--source-ref",
            spec.git_ref,
            "--predicate-type",
            spec.predicate,
            "--format",
            "json",
        ])
        .output()
        .map_err(|_| "RomM: offline signature verifier unavailable")?;
    check(
        output.status.success() && output.stdout.len() <= 262144,
        "offline signature verification failed",
    )?;
    decode(&output.stdout)
}

#[cfg(not(target_os = "linux"))]
fn run_verifier(_spec: &Evidence) -> Result<Value, String> {
    Err("RomM: image verifier requires the trusted Linux build environment".to_string())
}

fn release() -> Evidence {
    Evidence {
        index: RAW_INDEX,
        bundle: RAW_BUNDLE,
        repo: REPO,
        signer: BUILDER,
        revision: COMMIT,
        git_ref: TAG,
        predicate: PREDICATE,
    }
}

/// Caller data selects a published artifact. It cannot supply a trust anchor,
/// verifier, evidence path, pass bit, or approval to run a database migration.
pub(super) fn verify_release(tbl: &toml::Table) -> Result<Value, String> {
    if tbl.get("license").and_then(toml::Value::as_str) != Some("AGPL-3.0-only") {
        return Err("RomM license does not match the verified release".into());
    }
    let image = tbl
        .get("image")
        .and_then(toml::Value::as_str)
        .ok_or("missing RomM image")?;
    let mut report = verify(image)?;
    let child = format!("{IMAGE}@sha256:{AMD64}");
    let mut database = tbl.get("database");
    if let Some(value) = tbl.get("canary") {
        let host = value.as_table().ok_or("invalid RomM canary")?;
        if let Some(pin) = host.get("linux_amd64") {
            check(
                pin.as_str() == Some(child.as_str()),
                "unverified RomM runtime manifest",
            )?;
        }
        if let Some(pin) = host.get("database") {
            // A declared host must already name the immutable approved child.
            check(
                pin.as_str()
                    .is_some_and(|s| s == format!("{PG_IMAGE}@sha256:{PG_CHILD_SHA}")),
                "unverified RomM canary database",
            )?;
            database = database.or(Some(pin));
        }
    }
    if let Some(pin) = database {
        let mut db = verify_database(pin.as_str().ok_or("invalid RomM database pin")?)?;
        // Optional caller record of the running database container: a mismatch
        // refuses, a match is reported as a claim and never as verification.
        if let Some(observed) = tbl.get("database_runtime") {
            let observed = serde_json::to_value(observed).map_err(|e| e.to_string())?;
            db = bind_runtime(&db, &observed)?;
        }
        report["database"] = db;
    } else if tbl.contains_key("database_runtime") {
        return Err("RomM database runtime evidence without a database pin".into());
    }
    Ok(report)
}

fn verify(image: &str) -> Result<Value, String> {
    check(
        image == format!("{IMAGE}@sha256:{INDEX}"),
        "unverified image or repository",
    )?;
    for (raw, sha) in [
        (RAW_INDEX, INDEX),
        (RAW_CHILD, AMD64),
        (RAW_ROOT, ROOT),
        (RAW_BUNDLE, BUNDLE),
    ] {
        pinned(raw, sha)?;
    }
    manifests(&decode(RAW_INDEX)?, &decode(RAW_CHILD)?, RAW_CHILD.len())?;
    inspect(&offline_statement(&release())?)?;
    Ok(json!({
        "image": image, "image_digest_verified": true,
        "linux_amd64_manifest": format!("sha256:{AMD64}"), "config_descriptor": CONFIG,
        "source_revision": COMMIT, "workflow": BUILDER, "issuer": ISSUER,
        "trust_root_sha256": ROOT, "attestation_sha256": BUNDLE,
        "runtime_identity_verified": false, "dependencies_verified": false,
        "authority_fenced": false, "live_deploy_allowed": false
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn refuses_absent_evidence() {
        for record in [
            Evidence {
                bundle: &[],
                ..release()
            },
            Evidence {
                index: &[],
                ..release()
            },
        ] {
            let reason = offline_statement(&record).unwrap_err();
            assert!(reason.contains("missing upstream evidence"), "{reason}");
        }
    }

    #[test]
    fn refuses_mismatched_release_digest() {
        let error = verify(&format!("{IMAGE}@sha256:{PG_INDEX_SHA}")).unwrap_err();
        assert!(error.contains("unverified image"), "{error}");
        for (raw, sha) in [
            (PG_INDEX, PG_INDEX_SHA),
            (PG_CHILD, PG_CHILD_SHA),
            (PG_CONFIG, PG_CONFIG_SHA),
            (PG_BUNDLE, PG_BUNDLE_SHA),
        ] {
            pinned(raw, sha).unwrap();
            assert!(pinned(&raw[1..], sha).is_err());
        }
    }

    #[test]
    #[cfg(target_os = "linux")]
    #[ignore = "requires the packaged gh verifier and public release evidence"]
    fn refuses_another_signer_or_another_artifact() {
        // First require a valid control, so a missing binary cannot pass the test.
        let mut genuine = offline_statement(&release()).unwrap();
        inspect(&genuine).unwrap();
        genuine[0]["verificationResult"]["signature"]["certificate"]["subjectAlternativeName"] =
            json!(PG_WORKFLOW);
        assert!(inspect(&genuine)
            .unwrap_err()
            .contains("certificate identity"));
        for spec in [
            Evidence {
                signer: PG_WORKFLOW,
                ..release()
            },
            Evidence {
                index: RAW_CHILD,
                ..release()
            },
            Evidence {
                bundle: PG_BUNDLE,
                ..release()
            },
            Evidence {
                revision: PG_COMMIT,
                ..release()
            },
            Evidence {
                git_ref: PG_REF,
                ..release()
            },
        ] {
            let reason = offline_statement(&spec).unwrap_err();
            assert!(
                reason.contains("offline signature verification failed"),
                "{reason}"
            );
        }
    }

    #[test]
    fn database_binds_signed_child_and_configuration() {
        for bad in [
            "",
            "docker.io/library/postgres:latest",
            "ghcr.io/cloudnative-pg/postgresql:18.7-standard-bookworm",
        ] {
            assert!(verify_database(bad).is_err());
        }
        let index = decode(PG_INDEX).unwrap();
        let mut child = decode(PG_CHILD).unwrap();
        let mut config = decode(PG_CONFIG).unwrap();
        pg_manifests(&index, &child, &config).unwrap();
        let mut duplicate = index.clone();
        let extra = index["manifests"]
            .as_array()
            .unwrap()
            .iter()
            .find(|m| m["platform"]["architecture"] == "amd64")
            .unwrap()
            .clone();
        duplicate["manifests"].as_array_mut().unwrap().push(extra);
        assert!(pg_manifests(&duplicate, &child, &config).is_err());
        config["config"]["User"] = json!("0");
        assert!(pg_manifests(&index, &child, &config).is_err());
        child["config"]["digest"] = json!(CONFIG);
        assert!(pg_manifests(&index, &child, &decode(PG_CONFIG).unwrap()).is_err());
        assert!(pg_statement(&json!([{"publisher_signature_verified":true}])).is_err());
    }
    fn signed_db_report() -> Value {
        json!({
            "publisher_signature_verified": true,
            "linux_amd64": format!("{PG_IMAGE}@sha256:{PG_CHILD_SHA}"),
            "config_descriptor": format!("sha256:{PG_CONFIG_SHA}"),
            "runtime_identity_verified": false,
            "live_deploy_allowed": false
        })
    }

    #[test]
    fn runtime_binds_only_the_signed_running_child() {
        let ok = json!({"image_digest": format!("sha256:{PG_CHILD_SHA}"),
                        "image_id": PG_CONFIG_SHA, "user": "26"});
        let bound = bind_runtime(&signed_db_report(), &ok).unwrap();
        assert_eq!(bound["runtime_record_matches"], true);
        // Typed-in evidence is a claim: it must never verify the running identity.
        assert_eq!(bound["runtime_identity_verified"], false);
        assert_eq!(bound["live_deploy_allowed"], false);
        // Pulled by tag, podman records the signed index digest: still the same image.
        let by_index = json!({"image_digest": format!("sha256:{PG_INDEX_SHA}"),
                              "image_id": format!("sha256:{PG_CONFIG_SHA}"), "user": "26"});
        assert!(bind_runtime(&signed_db_report(), &by_index).is_ok());
    }

    #[test]
    fn runtime_refuses_the_unsigned_live_pgvector_and_partial_evidence() {
        // The live pgvector child 4bdc16048580..., config 6bc26b783199..., UID 999.
        let pgvector = json!({"image_digest": "sha256:4bdc16048580", "image_id": "6bc26b783199", "user": "999"});
        let good = |k: &str, v: &str| {
            let mut o = json!({"image_digest": format!("sha256:{PG_CHILD_SHA}"),
                               "image_id": PG_CONFIG_SHA, "user": "26"});
            o[k] = json!(v);
            o
        };
        for observed in [
            pgvector,
            json!({}),
            json!({"image_digest": format!("sha256:{PG_CHILD_SHA}")}),
            good("image_id", "6bc26b783199"),
            good("user", "999"),
            good("user", ""),
            good("image_digest", "sha256:4bdc16048580"),
        ] {
            let err = bind_runtime(&signed_db_report(), &observed).unwrap_err();
            assert!(err.starts_with("RomM provenance rejected"), "{err}");
        }
        // A report that was never signature-verified cannot be bound at all.
        let mut unsigned = signed_db_report();
        unsigned["publisher_signature_verified"] = json!(false);
        assert!(bind_runtime(&unsigned, &good("user", "26")).is_err());
    }

    #[test]
    fn runtime_evidence_needs_a_database_pin() {
        let mut cfg = toml::Table::new();
        cfg.insert(
            "image".into(),
            toml::Value::String(format!("{IMAGE}@sha256:{INDEX}")),
        );
        cfg.insert(
            "license".into(),
            toml::Value::String("AGPL-3.0-only".into()),
        );
        cfg.insert(
            "database_runtime".into(),
            toml::Value::Table(toml::Table::new()),
        );
        // Without the offline verifier this stops earlier; either way it must refuse.
        assert!(verify_release(&cfg).is_err());
    }

    #[test]
    #[cfg(target_os = "linux")]
    #[ignore = "requires the approved offline verifier and the pinned Sigstore trust root"]
    fn official_postgres_publisher() {
        let report = verify_database(PG_TAG).unwrap();
        assert_eq!(report["publisher_signature_verified"], true);
        assert_eq!(report["live_deploy_allowed"], false);
        let mut cfg = toml::Table::new();
        cfg.insert(
            "image".into(),
            toml::Value::String(format!("{IMAGE}@sha256:{INDEX}")),
        );
        cfg.insert(
            "license".into(),
            toml::Value::String("AGPL-3.0-only".into()),
        );
        cfg.insert("database".into(), toml::Value::String(PG_TAG.into()));
        let mut canary = toml::Table::new();
        canary.insert(
            "linux_amd64".into(),
            toml::Value::String(format!("{IMAGE}@sha256:{AMD64}")),
        );
        canary.insert(
            "database".into(),
            toml::Value::String(format!("{PG_IMAGE}@sha256:{PG_CHILD_SHA}")),
        );
        cfg.insert("canary".into(), toml::Value::Table(canary));
        let audit = verify_release(&cfg).unwrap();
        assert_eq!(audit["database"], report);
        assert_eq!(audit["dependencies_verified"], false);
        assert_eq!(audit["live_deploy_allowed"], false);
        cfg.get_mut("canary").unwrap()["database"] = toml::Value::String(PG_TAG.into());
        assert!(verify_release(&cfg)
            .unwrap_err()
            .contains("canary database"));
        cfg.get_mut("canary").unwrap()["linux_amd64"] = toml::Value::String(IMAGE.into());
        assert!(verify_release(&cfg)
            .unwrap_err()
            .contains("runtime manifest"));
    }

    #[test]
    fn binds_product_and_child() {
        assert!(verify(&format!("other/repo@sha256:{INDEX}")).is_err());
        assert!(verify(&format!("{IMAGE}@sha256:{AMD64}")).is_err());
        for (raw, sha) in [
            (RAW_INDEX, INDEX),
            (RAW_CHILD, AMD64),
            (RAW_ROOT, ROOT),
            (RAW_BUNDLE, BUNDLE),
        ] {
            pinned(raw, sha).unwrap();
            assert!(pinned(&raw[1..], sha).is_err());
        }
        let mut index = decode(RAW_INDEX).unwrap();
        let child = decode(RAW_CHILD).unwrap();
        manifests(&index, &child, RAW_CHILD.len()).unwrap();
        let extra = index["manifests"][0].clone();
        index["manifests"].as_array_mut().unwrap().push(extra);
        assert!(manifests(&index, &child, RAW_CHILD.len()).is_err());
        assert!(inspect(&json!([{"verified": true}])).is_err());
    }

    #[cfg(target_os = "linux")]
    #[test]
    #[ignore = "requires approved system gh and the pinned offline trust package"]
    fn official_offline_release() {
        let proof = verify(&format!("{IMAGE}@sha256:{INDEX}")).unwrap();
        assert_eq!(proof["image_digest_verified"], true);
        assert_eq!(proof["live_deploy_allowed"], false);
    }
}
