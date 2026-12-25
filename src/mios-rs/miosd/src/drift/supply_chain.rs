// AI-hint: Supply chain, digest, pin, and SBOM checks for miosd drift runner.
// AI-related: automation/98-drift-checks.sh, ADR-0003

use super::audit::{self, at, files, finish, read, ssot};
use super::security::{present, walk};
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
                let title = if name == "bound-images.tsv" {
                    "image"
                } else {
                    "name"
                };
                for (line, row) in body
                    .lines()
                    .enumerate()
                    .filter(|(_, row)| !row.trim().is_empty())
                {
                    let fields: Vec<_> = row.split('\t').collect();
                    // Only a header is not a subject: a table without one starts with data.
                    if line == 0 && fields[0] == title {
                        continue;
                    }
                    count += 1;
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
            let pattern = regex::Regex::new(r#"MIOS_BUILD_BAKE_REFS_([A-Z0-9_]+):-["']?([^}"']*)"#)
                .map_err(|e| e.to_string())?;
            let mut errors = Vec::new();
            let mut count = 0;
            for path in &files(&ctx.root, "automation")? {
                let bytes =
                    std::fs::read(ctx.root.join(path)).map_err(|e| format!("{path}: {e}"))?;
                // A zero-byte file holds no default: not a subject.
                if bytes.is_empty() {
                    continue;
                }
                count += 1;
                for (line, text) in String::from_utf8_lossy(&bytes)
                    .lines()
                    .enumerate()
                    .filter(|(_, s)| !s.trim_start().starts_with('#'))
                {
                    for hit in pattern.captures_iter(text) {
                        let key = hit[1].to_lowercase();
                        let literal = hit[2].trim();
                        let found = match refs.get(&key).and_then(toml::Value::as_str) {
                            _ if literal.is_empty() => {
                                format!("bake ref {key} has an empty default")
                            }
                            None => format!("undeclared bake ref {key}"),
                            Some(expected) if literal != expected.trim() => {
                                format!("bake ref {key} default differs from SSOT")
                            }
                            Some(_) => continue,
                        };
                        errors.push(format!("{path}:{}: {found}", line + 1));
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
                if !present(ctx, directory)? {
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
                        let active = text.trim_start();
                        if active.starts_with('#') || active.starts_with("//") {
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
mod tests {
    use super::super::security::fixture::*;
    use super::*;

    const TOML: &str = "usr/share/mios/mios.toml";
    const SBOM: &str = "usr/share/mios/artifacts/sbom";
    const BUNDLE: &str = "usr/share/mios/vendored/bin.tar";

    fn bundle(members: &[(&str, usize)]) -> Vec<u8> {
        let mut builder = tar::Builder::new(Vec::new());
        for (name, size) in members {
            let mut header = tar::Header::new_gnu();
            header.set_size(*size as u64);
            header.set_mode(0o644);
            header.set_cksum();
            builder
                .append_data(&mut header, name, &vec![b'x'; *size][..])
                .unwrap();
        }
        builder.into_inner().unwrap()
    }

    /// One tree on which all five checks pass.
    fn clean() -> Vec<Edit> {
        let mut tree: Vec<Edit> = (0..5)
            .map(|i| put(format!("d{i}/Containerfile"), "FROM scratch\n"))
            .collect();
        tree.extend([
            put(TOML, "[ai]\nendpoint = \"http://localhost:1/v1\"\n[build.bake_refs]\nshell = \"main\"\npanel = \"v2\"\n"),
            put("usr/share/mios/ai/config.json", "{\"endpoint\": \"http://localhost:1/v1\"}\n"),
            put(format!("{SBOM}/bound-images.tsv"), "image\tdigest\tgroup\nbase\tunpinned\tcore\n\n"),
            put(BUNDLE, bundle(&[("VERSIONS.txt", 5), ("k3s/k3s", 4096)])),
            put("automation/60-shell.sh", "ref=\"${MIOS_BUILD_BAKE_REFS_SHELL:-main}\"\n"),
        ]);
        tree
    }

    #[test]
    fn clone_and_sbom_and_vendored_checks_name_each_planted_defect() {
        let clones: &'static dyn Check = &ContainerfilePinnedClonesCheck;
        let bad = "FROM a\nRUN git clone https://e/x\n";
        let pinned = |n: usize| {
            pass(format!("Containerfile explicit clone refs (not immutable-commit certification): {n} subject(s) examined"))
        };
        let unpinned = |path: &str| {
            format!("{path}:2: git clone lacks a selected ref: RUN git clone https://e/x")
        };
        let mut rows = vec![
            row("clone-free Containerfiles", clones, vec![], pinned(5)),
            row(
                "every accepted way to select a ref, and a comment",
                clones,
                vec![put("ok/Containerfile", "# git clone https://e/x\nRUN git clone --branch v1 https://e/x\nRUN git clone -b v1 https://e/x\nRUN git clone --tag v1 https://e/x\nRUN git clone https://e/x@v1\n")],
                pinned(6),
            ),
            row(
                "bytes that are not UTF-8",
                clones,
                vec![put("ok/Containerfile.latin1", b"FROM a # \xff\n")],
                pinned(6),
            ),
            row(
                "nested checkouts are other repositories",
                clones,
                vec![
                    put("nested/.git", "gitdir: elsewhere"),
                    put("nested/Containerfile", bad),
                    put("clone/.git/HEAD", ""),
                    put("clone/sub/Containerfile", bad),
                ],
                pinned(5),
            ),
            row(
                "a directory the walk does not prune",
                clones,
                vec![put("venv/Containerfile.dev", bad), put("tools/active/Containerfile.bad", bad)],
                fail(format!("{}\n{}", unpinned("tools/active/Containerfile.bad"), unpinned("venv/Containerfile.dev"))),
            ),
            row(
                "a file git does not track",
                clones,
                vec![Edit::Git, put("Containerfile.untracked", bad)],
                fail(unpinned("Containerfile.untracked")),
            ),
            row(
                "a linked Containerfile",
                clones,
                vec![put("recipe", bad), link("Containerfile", "recipe")],
                fail(unpinned("Containerfile")),
            ),
        ];
        rows.extend(PRUNED.iter().map(|dir| {
            row(
                format!("pruned directory {dir}"),
                clones,
                vec![put(format!("{dir}/tool/Containerfile.bad"), bad)],
                pinned(5),
            )
        }));
        rows.extend((0..5).map(|full| {
            row(
                format!("{full} of five Containerfiles hold anything"),
                clones,
                (full..5).map(|i| put(format!("d{i}/Containerfile"), "")).collect(),
                fail(format!("Containerfile ref audit read only {full} non-empty of 5 files; expected at least five")),
            )
        }));

        let sbom: &'static dyn Check = &SBOMMetadataCheck;
        let models = || format!("{SBOM}/models.tsv");
        let binaries = || format!("{SBOM}/binaries.tsv");
        let images = || format!("{SBOM}/bound-images.tsv");
        let listed = |n: usize| {
            pass(format!("SBOM metadata structure (unknown hashes are not verified): {n} subject(s) examined"))
        };
        let sha = "Ab".repeat(32);
        rows.extend([
            row("only the committed table", sbom, vec![], listed(1)),
            row(
                "the tables a build writes",
                sbom,
                vec![
                    put(models(), format!("name\ttype\trepo\tfile\tsha256\nm\tgguf\tr\tf\t{sha}\nn\tgguf\tr\tf\tunknown\n")),
                    put(binaries(), format!("name\tversion\tsha256\nb\t1\t{sha}\n")),
                ],
                listed(4),
            ),
            row(
                "hashes that are not SHA-256",
                sbom,
                vec![
                    put(models(), format!("name\ttype\trepo\tfile\tsha256\nm\tgguf\tr\tf\tdeadbeef\nn\tgguf\tr\tf\t{}\n", "g".repeat(64))),
                    put(binaries(), "name\tversion\tsha256\nb\t1\tdeadbeef\n"),
                ],
                fail(format!("{0}:2: invalid SHA256\n{0}:3: invalid SHA256\n{1}:2: invalid SHA256", models(), binaries())),
            ),
            row(
                "a models table with the wrong columns",
                sbom,
                vec![put(models(), "name\tversion\tsha256\turl\nmodel1\t1.0\tdeadbeef\thttps://example.com\n")],
                fail(format!("{}:2: empty or missing metadata fields", models())),
            ),
            row(
                "an empty field in each table",
                sbom,
                vec![
                    put(models(), "name\ttype\trepo\tfile\tsha256\nm\tgguf\t\tf\tunknown\n"),
                    put(binaries(), "name\tversion\tsha256\nb\t \tunknown\n"),
                    put(images(), "image\tdigest\tgroup\nbase\tunpinned\t\n"),
                ],
                fail([models(), binaries(), images()].map(|t| format!("{t}:2: empty or missing metadata fields")).join("\n")),
            ),
            row(
                "tables without a header",
                sbom,
                vec![put(binaries(), "b\t1\tdeadbeef\n"), put(images(), "base\tunpinned\t\n")],
                fail(format!("{}:1: invalid SHA256\n{}:1: empty or missing metadata fields", binaries(), images())),
            ),
            row("the committed table absent", sbom, vec![gone(images())], fail(format!("{}: {ABSENT}", images()))),
            row(
                "a header and no rows",
                sbom,
                vec![put(images(), "image\tdigest\tgroup\n")],
                fail("SBOM metadata structure (unknown hashes are not verified): no subjects examined"),
            ),
        ]);

        let vendored: &'static dyn Check = &VendoredAssetsNonStubCheck;
        let label = "vendored asset and bundle-member minimum size; contents not certified";
        let sized = |n: usize| pass(format!("{label}: {n} subject(s) examined"));
        let stub = |subject: &str, size: u64| {
            format!("{subject}: vendored asset is only {size} bytes (<{VENDORED_STUB_BYTES} byte stub threshold)")
        };
        let loose = |name: &str| format!("{VENDORED_DIR}/{name}");
        rows.extend([
            // The bundle and its one non-exempt member.
            row("a bundle and its member", vendored, vec![], sized(2)),
            row(
                "a stub member",
                vendored,
                vec![put(BUNDLE, bundle(&[("VERSIONS.txt", 5), ("k3s/k3s", 5)]))],
                fail(stub(&format!("{BUNDLE}:k3s/k3s"), 5)),
            ),
            row(
                "loose files at and under the threshold",
                vendored,
                vec![
                    put(loose("fonts/ok.zip"), "x".repeat(100)),
                    put(loose("fonts/stub.zip"), "x".repeat(99)),
                    put(loose("empty"), ""),
                ],
                fail(format!(
                    "{}\n{}",
                    stub(&loose("empty"), 0),
                    stub(&loose("fonts/stub.zip"), 99)
                )),
            ),
            row(
                "exempt names, and an archive that is not a top-level bundle",
                vendored,
                vec![
                    put(loose("fonts/.keep"), ""),
                    put(loose("VERSIONS.txt"), "1"),
                    put(loose("sub/data.tar"), "not a tar ".repeat(60)),
                ],
                sized(3),
            ),
            row(
                "an unreadable bundle",
                vendored,
                vec![put(BUNDLE, "not a tar ".repeat(60))],
                Want::Says(vec!["usr/share/mios/vendored/bin.tar: unreadable bundle: "]),
            ),
            row(
                "nothing but a placeholder",
                vendored,
                vec![gone(BUNDLE), put(loose(".keep"), "")],
                fail(format!("{label}: no subjects examined")),
            ),
            row(
                "the directory absent",
                vendored,
                vec![gone(VENDORED_DIR)],
                fail(format!(
                    "required source directory {VENDORED_DIR} is missing"
                )),
            ),
        ]);
        judge(&clean(), &rows);
    }

    #[test]
    fn bake_ref_and_vendor_url_checks_name_each_planted_defect() {
        let refs: &'static dyn Check = &BakeRefDefaultsCheck;
        let script = "automation/60-shell.sh";
        let read = |n: usize| pass(format!("bake ref defaults: {n} subject(s) examined"));
        let mut rows = vec![
            row("default equals the SSOT", refs, vec![], read(1)),
            row("quoted default equals the SSOT", refs, vec![swap(script, ":-main}", ":-\"main\"}")], read(1)),
            row(
                "a comment, a blank file and a script without defaults",
                refs,
                vec![
                    put("automation/61-note.sh", "  # ${MIOS_BUILD_BAKE_REFS_SHELL:-old}\n"),
                    put("automation/62-blank.sh", ""),
                ],
                read(2),
            ),
            row(
                "default differs from the SSOT",
                refs,
                vec![swap(script, ":-main}", ":-planted}")],
                fail(format!("{script}:1: bake ref shell default differs from SSOT")),
            ),
            row(
                "default differs in a file that is not named .sh",
                refs,
                vec![put("automation/lib/refs", b"# \xff\nx=${MIOS_BUILD_BAKE_REFS_PANEL:-v1}\n")],
                fail("automation/lib/refs:2: bake ref panel default differs from SSOT"),
            ),
            row(
                "empty, quoted empty, undeclared and differing defaults, all reported",
                refs,
                vec![put(script, ": \"${MIOS_BUILD_BAKE_REFS_ZZZ:-}\"\n: ${MIOS_BUILD_BAKE_REFS_SHELL:-\"\"}\n: ${MIOS_BUILD_BAKE_REFS_ZZZ:-x} ${MIOS_BUILD_BAKE_REFS_PANEL:-v1}\n")],
                fail(format!("{script}:1: bake ref zzz has an empty default\n{script}:2: bake ref shell has an empty default\n{script}:3: undeclared bake ref zzz\n{script}:3: bake ref panel default differs from SSOT")),
            ),
            row("no [build.bake_refs]", refs, vec![put(TOML, "[build]\n")], fail("SSOT build.bake_refs is missing")),
            row("bake_refs is not a table", refs, vec![put(TOML, "[build]\nbake_refs = 1\n")], fail("build.bake_refs must be a table")),
            row("SSOT absent", refs, vec![gone(TOML)], fail(format!("{TOML}: {ABSENT}"))),
            row("no script holds anything", refs, vec![put(script, "")], fail("bake ref defaults: no subjects examined")),
            row(
                "automation absent",
                refs,
                vec![gone("automation")],
                fail("required source directory automation is missing"),
            ),
        ];

        let urls: &'static dyn Check = &VendorURLsCheck;
        let label = "AI configuration endpoint source audit; runtime routing unverified";
        let config = "usr/share/mios/ai/config.json";
        let audited = |n: usize| pass(format!("{label}: {n} subject(s) examined"));
        let cloud =
            |path: &str, line: usize| format!("{path}:{line}: hardcoded vendor cloud endpoint");
        let hosts = [
            "api.openai.com",
            "api.anthropic.com",
            "generativelanguage.googleapis.com",
            "api.cohere.ai",
            "api.mistral.ai",
            "api.cline.bot",
            "api.cursor.com",
            "api.githubcopilot.com",
        ];
        let calls = |scheme: &str| {
            hosts
                .map(|host| format!("url = {scheme}://{host}/v1\n"))
                .concat()
        };
        let placed = [
            "usr/share/containers/systemd/d.conf",
            "usr/lib/systemd/system/c.service",
            "usr/share/mios/ai/e.json",
            "usr/share/mios/ai/v1/f.yaml",
            "usr/share/mios/ai/v1/g.yml",
            "etc/containers/systemd/a.container",
            "etc/mios/ai/b.toml",
        ];
        rows.extend([
            row("local configuration", urls, vec![], audited(1)),
            row(
                "every known cloud host",
                urls,
                vec![put(config, calls("https"))],
                fail(
                    (1..=hosts.len())
                        .map(|n| cloud(config, n))
                        .collect::<Vec<_>>()
                        .join("\n"),
                ),
            ),
            row(
                "every scanned directory and file kind",
                urls,
                placed
                    .map(|path| put(path, format!("\nurl = http://{}/v1\n", hosts[0])))
                    .into(),
                fail(placed.map(|path| cloud(path, 2)).join("\n")),
            ),
            row(
                "comments, another file kind and another directory",
                urls,
                vec![
                    put(
                        "etc/mios/ai/b.toml",
                        format!("# https://{0}\n  // https://{0}\n", hosts[0]),
                    ),
                    put("etc/mios/ai/notes.md", calls("https")),
                    put("usr/share/doc/x.json", calls("https")),
                ],
                audited(2),
            ),
            row(
                "a line that starts with a path is not a comment",
                urls,
                vec![put(
                    "etc/mios/ai/b.conf",
                    format!("/v1 https://{}/v1\n", hosts[0]),
                )],
                fail(cloud("etc/mios/ai/b.conf", 1)),
            ),
            row(
                "a tracked configuration directory deleted",
                urls,
                vec![put("etc/mios/ai/b.toml", "x = 1\n"), Edit::Git, gone("etc")],
                fail("etc/mios/ai: tracked directory is missing from the tree; restore it"),
            ),
            row(
                "no configuration at all",
                urls,
                vec![gone("usr/share/mios/ai")],
                fail(format!("{label}: no subjects examined")),
            ),
            row(
                "endpoint absent",
                urls,
                vec![put(TOML, "[ai]\n")],
                fail("SSOT ai.endpoint is missing"),
            ),
            row(
                "endpoint is not text",
                urls,
                vec![put(TOML, "[ai]\nendpoint = 1\n")],
                fail("ai.endpoint must be a string"),
            ),
            row(
                "SSOT does not parse",
                urls,
                vec![put(TOML, "[ai")],
                Want::Says(vec!["mios.toml: "]),
            ),
        ]);
        for local in [
            "http://localhost/v1",
            "https://127.0.0.1:8/v1",
            "http://127.0.0.1",
            "http://[::1]:8/v1",
            "http://[::1]/",
        ] {
            rows.push(row(
                format!("endpoint {local}"),
                urls,
                vec![swap(TOML, "http://localhost:1/v1", local)],
                audited(1),
            ));
        }
        for remote in [
            "http://10.0.0.2:8/v1",
            "http://localhost.example/v1",
            "https://node.example/v1",
            "",
        ] {
            rows.push(row(
                format!("endpoint {remote:?}"),
                urls,
                vec![swap(TOML, "http://localhost:1/v1", remote)],
                fail("vendor ai.endpoint must name a loopback OpenAI-compatible surface; change remote routing only in a host override"),
            ));
        }
        judge(&clean(), &rows);
    }
}
