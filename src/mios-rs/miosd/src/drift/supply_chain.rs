// AI-hint: Supply chain, digest, pin, and SBOM checks for miosd drift runner.
// AI-related: automation/98-drift-checks.sh, ADR-0003

use super::audit::{self, at, files, finish, read, ssot};
use super::security::walk;
use super::{Check, DriftCtx, Verdict};

pub struct ContainerfilePinnedClonesCheck;
impl Check for ContainerfilePinnedClonesCheck {
    fn id(&self) -> &'static str {
        "check_containerfile_pinned_clones"
    }
    fn describe(&self) -> &'static str {
        "Assert git clones in Containerfiles use explicit commit pins"
    }
    fn run(&self, ctx: &DriftCtx) -> Verdict {
        audit::verdict((|| {
            let paths: Vec<_> = walk(ctx, "", false)?
                .into_iter()
                .filter(|p| p.rsplit('/').next().unwrap_or("").contains("Containerfile"))
                .collect();
            let (mut examined, mut errors) = (0, Vec::new());
            for path in &paths {
                let bytes =
                    std::fs::read(ctx.root.join(path)).map_err(|e| format!("{path}: {e}"))?;
                let body = String::from_utf8_lossy(&bytes);
                // A zero-byte Containerfile has no clone to judge: not a subject.
                if body.is_empty() {
                    continue;
                }
                examined += 1;
                for (line, text) in body.lines().enumerate() {
                    if text.trim_start().starts_with('#') || !text.contains("git clone") {
                        continue;
                    }
                    if !["--branch", "--tag", "-b ", "@"]
                        .iter()
                        .any(|pin| text.contains(pin))
                    {
                        errors.push(format!(
                            "{path}:{}: git clone lacks a selected ref: {}",
                            line + 1,
                            text.trim()
                        ));
                    }
                }
            }
            if examined < 5 {
                return Err(format!(
                    "Containerfile ref audit read only {examined} non-empty of {} files; expected at least five",
                    paths.len()
                ));
            }
            finish(
                examined,
                errors,
                "Containerfile explicit clone refs (not immutable-commit certification)",
            )
        })())
    }
}

pub struct SBOMMetadataCheck;
impl Check for SBOMMetadataCheck {
    fn id(&self) -> &'static str {
        "check_sbom_metadata"
    }
    fn describe(&self) -> &'static str {
        "Assert SBOM metadata is valid and present"
    }
    fn run(&self, ctx: &DriftCtx) -> Verdict {
        // bound-images.tsv is committed; models.tsv and binaries.tsv are written
        // by the image build. A source tree or bake context validates what it
        // carries; only an installed image (root "/") must carry every table.
        let built = ctx.root == std::path::Path::new("/");
        audit::verdict((|| {
            let mut count = 0;
            let mut errors = Vec::new();
            for (name, columns, produced_by_build) in [
                ("models.tsv", 5, true),
                ("binaries.tsv", 3, true),
                ("bound-images.tsv", 3, false),
            ] {
                let path = format!("usr/share/mios/artifacts/sbom/{name}");
                if produced_by_build && !built && !ctx.root.join(&path).is_file() {
                    continue;
                }
                let body = read(&ctx.root, &path)?;
                for (line, row) in body
                    .lines()
                    .enumerate()
                    .skip(1)
                    .filter(|(_, row)| !row.trim().is_empty())
                {
                    count += 1;
                    let fields: Vec<_> = row.split('\t').collect();
                    if fields.len() < columns
                        || fields[..columns].iter().any(|v| v.trim().is_empty())
                    {
                        errors.push(format!(
                            "{path}:{}: empty or missing metadata fields",
                            line + 1
                        ));
                        continue;
                    }
                    let hash = if name == "models.tsv" {
                        fields[4]
                    } else {
                        fields[2]
                    };
                    if name != "bound-images.tsv"
                        && hash != "unknown"
                        && (hash.len() != 64 || !hash.bytes().all(|c| c.is_ascii_hexdigit()))
                    {
                        errors.push(format!("{path}:{}: invalid SHA256", line + 1));
                    }
                }
            }
            finish(
                count,
                errors,
                "SBOM metadata structure (unknown hashes are not verified)",
            )
        })())
    }
}

pub struct VendoredAssetsNonStubCheck;
impl Check for VendoredAssetsNonStubCheck {
    fn id(&self) -> &'static str {
        "check_vendored_assets_non_stub"
    }
    fn describe(&self) -> &'static str {
        "Assert vendored assets are complete non-stub implementations"
    }
    fn run(&self, ctx: &DriftCtx) -> Verdict {
        audit::verdict((|| {
            let paths = files(&ctx.root, VENDORED_DIR)?;
            let mut errors = Vec::new();
            let mut count = 0;
            for path in &paths {
                if vendored_size_exempt(path) {
                    continue;
                }
                count += 1;
                let size = std::fs::metadata(ctx.root.join(path))
                    .map_err(|e| format!("{path}: {e}"))?
                    .len();
                if size < VENDORED_STUB_BYTES {
                    errors.push(vendored_stub_error(path, size));
                }
                // A bundle directly under the vendored dir carries the assets
                // the image unpacks; size each regular member like a loose file.
                if is_vendored_bundle(path) {
                    for (member, size) in vendored_bundle_members(&ctx.root.join(path))
                        .map_err(|e| format!("{path}: unreadable bundle: {e}"))?
                    {
                        if vendored_size_exempt(&member) {
                            continue;
                        }
                        count += 1;
                        if size < VENDORED_STUB_BYTES {
                            errors.push(vendored_stub_error(&format!("{path}:{member}"), size));
                        }
                    }
                }
            }
            finish(
                count,
                errors,
                "vendored asset and bundle-member minimum size; contents not certified",
            )
        })())
    }
}

const VENDORED_DIR: &str = "usr/share/mios/vendored";
const VENDORED_STUB_BYTES: u64 = 100;

fn vendored_size_exempt(path: &str) -> bool {
    matches!(path.rsplit('/').next(), Some(".keep" | "VERSIONS.txt"))
}

fn vendored_stub_error(subject: &str, size: u64) -> String {
    format!(
        "{subject}: vendored asset is only {size} bytes (<{VENDORED_STUB_BYTES} byte stub threshold)"
    )
}

fn is_vendored_bundle(path: &str) -> bool {
    path.strip_prefix(VENDORED_DIR)
        .and_then(|rest| rest.strip_prefix('/'))
        .is_some_and(|name| !name.contains('/') && name.ends_with(".tar"))
}

/// (member path, size) of every regular-file member of an uncompressed tar.
fn vendored_bundle_members(bundle: &std::path::Path) -> std::io::Result<Vec<(String, u64)>> {
    let mut archive = tar::Archive::new(std::fs::File::open(bundle)?);
    let mut out = Vec::new();
    for entry in archive.entries()? {
        let entry = entry?;
        if entry.header().entry_type().is_file() {
            out.push((entry.path()?.to_string_lossy().into_owned(), entry.size()));
        }
    }
    Ok(out)
}

pub struct BakeRefDefaultsCheck;
impl Check for BakeRefDefaultsCheck {
    fn id(&self) -> &'static str {
        "check_bake_ref_defaults"
    }
    fn describe(&self) -> &'static str {
        "Assert bake ref defaults are valid"
    }
    fn run(&self, ctx: &DriftCtx) -> Verdict {
        audit::verdict((|| {
            let policy = ssot(ctx)?;
            let refs = at(&policy, "build.bake_refs")?
                .as_table()
                .ok_or("build.bake_refs must be a table")?;
            let pattern = regex::Regex::new(r#"MIOS_BUILD_BAKE_REFS_([A-Z0-9_]+):-([^}\"']+)"#)
                .map_err(|e| e.to_string())?;
            let paths = files(&ctx.root, "automation")?;
            let mut errors = Vec::new();
            let mut count = 0;
            for path in paths.iter().filter(|p| p.ends_with(".sh")) {
                count += 1;
                for (line, text) in read(&ctx.root, path)?
                    .lines()
                    .enumerate()
                    .filter(|(_, s)| !s.trim_start().starts_with('#'))
                {
                    for hit in pattern.captures_iter(text) {
                        let key = hit[1].to_lowercase();
                        let expected =
                            refs.get(&key)
                                .and_then(toml::Value::as_str)
                                .ok_or_else(|| {
                                    format!("{path}:{}: undeclared bake ref {key}", line + 1)
                                })?;
                        if hit[2].trim() != expected.trim() {
                            errors.push(format!(
                                "{path}:{}: bake ref {key} default differs from SSOT",
                                line + 1
                            ));
                        }
                    }
                }
            }
            finish(count, errors, "bake ref defaults")
        })())
    }
}

pub struct VendorURLsCheck;
impl Check for VendorURLsCheck {
    fn id(&self) -> &'static str {
        "check_vendor_urls"
    }
    fn describe(&self) -> &'static str {
        "Assert vendor URLs resolve and meet security policy"
    }
    fn run(&self, ctx: &DriftCtx) -> Verdict {
        audit::verdict((|| {
            let policy = ssot(ctx)?;
            let endpoint = at(&policy, "ai.endpoint")?
                .as_str()
                .ok_or("ai.endpoint must be a string")?;
            let authority = endpoint
                .split_once("://")
                .map(|(_, rest)| rest.split('/').next().unwrap_or(""))
                .unwrap_or("");
            let local = authority == "localhost"
                || authority.starts_with("localhost:")
                || authority == "127.0.0.1"
                || authority.starts_with("127.0.0.1:")
                || authority == "[::1]"
                || authority.starts_with("[::1]:");
            if !local {
                return Err("vendor ai.endpoint must name a loopback OpenAI-compatible surface; change remote routing only in a host override".into());
            }
            let forbidden = regex::Regex::new(r"https?://(?:api\.openai\.com|api\.anthropic\.com|generativelanguage\.googleapis\.com|api\.cohere\.|api\.mistral\.|api\.cline\.bot|api\.cursor\.com|api\.githubcopilot\.com)").map_err(|e| e.to_string())?;
            let mut count = 0;
            let mut errors = Vec::new();
            for directory in [
                "usr/share/containers/systemd",
                "usr/lib/systemd/system",
                "usr/share/mios/ai",
                "etc/containers/systemd",
                "etc/mios/ai",
            ] {
                if !ctx.root.join(directory).is_dir() {
                    continue;
                }
                for path in files(&ctx.root, directory)?.iter().filter(|p| {
                    [
                        ".container",
                        ".service",
                        ".json",
                        ".toml",
                        ".conf",
                        ".yaml",
                        ".yml",
                    ]
                    .iter()
                    .any(|ext| p.ends_with(ext))
                }) {
                    count += 1;
                    for (line, text) in read(&ctx.root, path)?.lines().enumerate() {
                        if text.trim_start().starts_with(['#', '/']) {
                            continue;
                        }
                        if forbidden.is_match(text) {
                            errors.push(format!(
                                "{path}:{}: hardcoded vendor cloud endpoint",
                                line + 1
                            ));
                        }
                    }
                }
            }
            finish(
                count,
                errors,
                "AI configuration endpoint source audit; runtime routing unverified",
            )
        })())
    }
}

#[cfg(test)]
mod empty_subject_tests {
    use super::*;
    use std::path::Path;

    fn put(root: &Path, rel: &str, body: &str) {
        let path = root.join(rel);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, body).unwrap();
    }

    fn passes(check: &dyn Check, root: &Path) -> bool {
        matches!(
            check.run(&DriftCtx::new(root.into(), false)),
            Verdict::Pass(_)
        )
    }

    #[test]
    fn zero_byte_containerfiles_do_not_meet_the_floor() {
        let temp = tempfile::tempdir().unwrap();
        for i in 0..5 {
            put(temp.path(), &format!("d{i}/Containerfile"), "");
        }
        assert!(!passes(&ContainerfilePinnedClonesCheck, temp.path()));
        for i in 0..5 {
            assert!(!passes(&ContainerfilePinnedClonesCheck, temp.path()));
            put(
                temp.path(),
                &format!("d{i}/Containerfile"),
                "FROM scratch\n",
            );
        }
        assert!(passes(&ContainerfilePinnedClonesCheck, temp.path()));
    }

    #[test]
    fn an_unpinned_clone_fails_wherever_the_walk_contract_reaches() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path();
        for i in 0..5 {
            put(root, &format!("d{i}/Containerfile"), "FROM scratch\n");
        }
        let bad = "FROM a\nRUN git clone https://e/x\n";
        put(root, "ok/Containerfile", "# git clone https://e/x\nRUN git clone --branch v1 https://e/x\nRUN git clone https://e/x@v1\n");
        std::fs::write(root.join("ok/Containerfile.latin1"), b"FROM a # \xff\n").unwrap();
        put(root, "vendored/Containerfile", bad);
        put(root, ".agents/Containerfile", bad);
        put(root, "nested/.git", "gitdir: elsewhere");
        put(root, "nested/Containerfile", bad);
        assert!(passes(&ContainerfilePinnedClonesCheck, root));
        put(root, "venv/Containerfile.dev", bad);
        let verdict = ContainerfilePinnedClonesCheck.run(&DriftCtx::new(root.into(), false));
        assert_eq!(
            verdict,
            Verdict::Fail(
                "venv/Containerfile.dev:2: git clone lacks a selected ref: RUN git clone https://e/x"
                    .into()
            )
        );
        #[cfg(unix)]
        {
            put(root, "venv/Containerfile.dev", "FROM a\n");
            put(root, "recipe", bad);
            std::os::unix::fs::symlink("recipe", root.join("Containerfile")).unwrap();
            assert!(!passes(&ContainerfilePinnedClonesCheck, root));
        }
    }

    fn bundle(root: &Path, rel: &str, members: &[(&str, usize)]) {
        let path = root.join(rel);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        let mut builder = tar::Builder::new(std::fs::File::create(path).unwrap());
        for (name, size) in members {
            let mut header = tar::Header::new_gnu();
            header.set_size(*size as u64);
            header.set_mode(0o644);
            header.set_cksum();
            builder
                .append_data(&mut header, name, &vec![b'x'; *size][..])
                .unwrap();
        }
        builder.finish().unwrap();
    }

    fn verdict_text(root: &Path) -> String {
        VendoredAssetsNonStubCheck
            .run(&DriftCtx::new(root.into(), false))
            .to_string()
    }

    #[test]
    fn a_stub_inside_a_vendored_bundle_fails_naming_bundle_and_member() {
        let temp = tempfile::tempdir().unwrap();
        let real = [("VERSIONS.txt", 5), ("k3s/k3s", 4096)];
        bundle(temp.path(), "usr/share/mios/vendored/bin.tar", &real);
        let text = verdict_text(temp.path());
        // The bundle and its one non-exempt member are both subjects.
        assert!(
            text.starts_with("[PASS]") && text.contains("2 subject"),
            "{text}"
        );

        let stub = [("VERSIONS.txt", 5), ("k3s/k3s", 5)];
        bundle(temp.path(), "usr/share/mios/vendored/bin.tar", &stub);
        let text = verdict_text(temp.path());
        assert!(text.starts_with("[FAIL]"), "{text}");
        assert!(
            text.contains(
                "usr/share/mios/vendored/bin.tar:k3s/k3s: vendored asset is only 5 bytes"
            ),
            "{text}"
        );
    }

    #[test]
    fn an_unreadable_vendored_bundle_fails() {
        let temp = tempfile::tempdir().unwrap();
        put(
            temp.path(),
            "usr/share/mios/vendored/bin.tar",
            &"not a tar ".repeat(60),
        );
        assert!(verdict_text(temp.path()).starts_with("[FAIL]"));
    }
}
