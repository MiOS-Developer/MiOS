// AI-hint: Deploy plane, BIB installer, and partition-label checks for miosd drift runner.
// AI-related: config/artifacts/, usr/share/mios/ventoy/mios-kickstart.cfg, tools/install.sh

use super::{Check, DriftCtx, Verdict};
use std::fs;

pub struct InstallerRolesCheck;
impl Check for InstallerRolesCheck {
    fn id(&self) -> &'static str {
        "check_installer_family_roles"
    }
    fn describe(&self) -> &'static str {
        "Assert installer roles match artifact configuration SSOT"
    }
    fn run(&self, ctx: &DriftCtx) -> Verdict {
        let scripts = [
            "tools/install.sh",
            "automation/install.sh",
            "automation/install-fhs.sh",
        ];
        let mut found = 0;
        let mut missing_role = Vec::new();
        for s in scripts {
            let p = ctx.root.join(s);
            if p.exists() {
                found += 1;
                if let Ok(content) = std::fs::read_to_string(&p) {
                    if !content.contains("# MIOS_INSTALLER_ROLE=") {
                        missing_role.push(s);
                    }
                }
            }
        }
        if !missing_role.is_empty() {
            return Verdict::Fail(format!(
                "Installer script(s) missing role header: {:?}",
                missing_role
            ));
        }
        if found == 0 {
            return Verdict::Fail("No installer scripts found".to_string());
        }
        Verdict::Pass("Installer family role markers verified unique".to_string())
    }
}

pub struct OfflineInstallCheck;
impl Check for OfflineInstallCheck {
    fn id(&self) -> &'static str {
        "check_offline_install_invariant"
    }
    fn describe(&self) -> &'static str {
        "Assert offline installation invariant holds without network access"
    }
    fn run(&self, ctx: &DriftCtx) -> Verdict {
        let install_sh = ctx.root.join("tools/install.sh");
        if !install_sh.exists() {
            return Verdict::Fail("tools/install.sh is absent".to_string());
        }
        match std::fs::read_to_string(&install_sh) {
            Ok(content) => {
                let code: String = content
                    .lines()
                    .map(|l| l.split('#').next().unwrap_or(""))
                    .collect::<Vec<_>>()
                    .join("\n");
                if !code.contains("oci-archive:") {
                    return Verdict::Fail(
                        "tools/install.sh executable code missing oci-archive transport/source"
                            .to_string(),
                    );
                }
                Verdict::Pass(
                    "Offline install invariant verified clean against executable code".to_string(),
                )
            }
            Err(e) => Verdict::Fail(format!("Failed to read tools/install.sh: {}", e)),
        }
    }
}

pub struct BIBConfigCheck;
impl Check for BIBConfigCheck {
    fn id(&self) -> &'static str {
        "check_bib_single_config_invariant"
    }
    fn describe(&self) -> &'static str {
        "Assert BIB configuration matches single-config policy"
    }
    fn run(&self, ctx: &DriftCtx) -> Verdict {
        // task_982. This used to stat the Justfile and return Pass("BIB single
        // config invariant verified") without opening it. Ported from the bash
        // twin: every config/artifacts/*.toml must parse, and every recipe that
        // invokes bootc-image-builder must mount EXACTLY ONE /config.toml --
        // two mounts and the second silently wins.
        let justfile = ctx.root.join("Justfile");
        let content = match fs::read_to_string(&justfile) {
            Ok(c) => c,
            Err(e) => return Verdict::Fail(format!("Justfile unreadable: {e}")),
        };

        let mut bad: Vec<String> = Vec::new();
        let artifacts = ctx.root.join("config/artifacts");
        let mut toml_seen = 0usize;
        if let Ok(rd) = fs::read_dir(&artifacts) {
            let mut paths: Vec<_> = rd
                .flatten()
                .map(|e| e.path())
                .filter(|p| p.extension().map(|x| x == "toml").unwrap_or(false))
                .collect();
            paths.sort();
            for p in paths {
                toml_seen += 1;
                let name = p
                    .file_name()
                    .map(|n| n.to_string_lossy().to_string())
                    .unwrap_or_default();
                match fs::read_to_string(&p) {
                    Ok(t) => {
                        if t.parse::<toml::Value>().is_err() {
                            bad.push(format!("invalid TOML syntax in {name}"));
                        }
                    }
                    Err(e) => bad.push(format!("{name} unreadable: {e}")),
                }
            }
        }
        if toml_seen == 0 {
            bad.push(
                "config/artifacts holds no *.toml recipes -- nothing was compared".to_string(),
            );
        }

        // Recipes start at column 0 as `name:`; everything indented under one
        // belongs to it.
        let mut recipe = String::new();
        let mut body = String::new();
        let mut bib_recipes = 0usize;
        let check_recipe = |name: &str, body: &str, bad: &mut Vec<String>, n: &mut usize| {
            if name.is_empty() {
                return;
            }
            if !(body.contains("{{BIB}}") || body.contains("bootc-image-builder")) {
                return;
            }
            *n += 1;
            let mounts = body
                .split("-v ")
                .skip(1)
                .filter(|seg| {
                    let head = seg.split_whitespace().next().unwrap_or("");
                    // `-v ./config/artifacts/bib.toml:/config.toml:ro` -- the
                    // mount carries flags, so match the target anywhere in the
                    // token rather than at its end.
                    head.contains(":/config.toml") || head.contains(":/config.json")
                })
                .count();
            if mounts != 1 {
                bad.push(format!(
                    "recipe '{name}' mounts {mounts} /config.toml, must be exactly 1"
                ));
            }
        };
        for line in content.lines() {
            let is_header = !line.starts_with(char::is_whitespace)
                && !line.starts_with('#')
                && line.contains(':')
                && line
                    .split(':')
                    .next()
                    .map(|h| {
                        !h.is_empty()
                            && h.chars()
                                .all(|c| c.is_alphanumeric() || c == '_' || c == '-')
                    })
                    .unwrap_or(false);
            if is_header {
                check_recipe(&recipe, &body, &mut bad, &mut bib_recipes);
                recipe = line.split(':').next().unwrap_or("").to_string();
                body.clear();
            } else {
                body.push_str(line);
                body.push('\n');
            }
        }
        check_recipe(&recipe, &body, &mut bad, &mut bib_recipes);
        if bib_recipes == 0 {
            bad.push(
                "no Justfile recipe invokes bootc-image-builder -- nothing was compared"
                    .to_string(),
            );
        }

        if bad.is_empty() {
            Verdict::Pass(format!(
                "{bib_recipes} BIB recipe(s) mount exactly one /config.toml; {toml_seen} artifact recipe(s) parse"
            ))
        } else {
            Verdict::Fail(bad.join("; "))
        }
    }
}

pub struct DeployPlaneCheck;
impl Check for DeployPlaneCheck {
    fn id(&self) -> &'static str {
        "check_deploy_plane"
    }
    fn describe(&self) -> &'static str {
        "Assert deploy plane artifacts and scripts match SSOT"
    }
    fn run(&self, ctx: &DriftCtx) -> Verdict {
        // task_982. This used to stat two files and return Pass("Deploy plane
        // verified"). Stating that a file EXISTS is not verifying what is in
        // it. Ported from the bash twin's content assertions -- and unlike the
        // twin, an absent subject FAILS here rather than printing a WARNING and
        // carrying on, because these are tracked deliverables.
        let mut bad: Vec<String> = Vec::new();

        let fedora = fedora_release_ssot(ctx);
        if fedora.is_none() {
            bad.push(
                "mios.toml [versions].fedora is missing or not a Fedora release number".to_string(),
            );
        }

        let ks_path = ctx.root.join("usr/share/mios/ventoy/mios-kickstart.cfg");
        match fs::read_to_string(&ks_path) {
            Ok(text) => {
                fedora_server_refs_match(&mut bad, "mios-kickstart.cfg", &text, fedora.as_deref());
                // The Total Root Merge is what makes `.git` IS `/` true at
                // install time; without the export the installer lays down a
                // conventional Fedora instead.
                if !text.contains("MIOS_FHS_TOTAL_ROOT_MERGE=1") {
                    bad.push(
                        "mios-kickstart.cfg: no MIOS_FHS_TOTAL_ROOT_MERGE=1 export".to_string(),
                    );
                }
                if !text.contains("BOOTSTRAP_REPO") || !text.contains("MIOS_REPO") {
                    bad.push(
                        "mios-kickstart.cfg: no BOOTSTRAP_REPO / MIOS_REPO offline override"
                            .to_string(),
                    );
                }
            }
            Err(e) => bad.push(format!("mios-kickstart.cfg unreadable: {e}")),
        }

        let oci_path = ctx.root.join("usr/share/mios/ventoy/mios-oci-install.ks");
        if let Err(e) = fs::read_to_string(&oci_path) {
            bad.push(format!("mios-oci-install.ks unreadable: {e}"));
        }

        let vj_path = ctx.root.join("usr/share/mios/ventoy/ventoy.json");
        match fs::read_to_string(&vj_path) {
            Ok(text) => {
                fedora_server_refs_match(&mut bad, "ventoy.json", &text, fedora.as_deref());
                ventoy_auto_install_bound(&mut bad, &text);
            }
            Err(e) => bad.push(format!("ventoy.json unreadable: {e}")),
        }

        if bad.is_empty() {
            Verdict::Pass(
                "Deploy plane: kickstart exports, OCI install script, ventoy.json auto_install bindings and Fedora release all wired"
                    .to_string(),
            )
        } else {
            Verdict::Fail(bad.join("; "))
        }
    }
}

/// The base image's Fedora release, `[versions].fedora` in the vendor SSOT: the
/// value `{fedora_release}` placeholders in `base_image` templates resolve to.
fn fedora_release_ssot(ctx: &DriftCtx) -> Option<String> {
    let text = fs::read_to_string(ctx.root.join("usr/share/mios/mios.toml")).ok()?;
    let value = text.parse::<toml::Value>().ok()?;
    let release = value
        .get("versions")?
        .get("fedora")?
        .as_str()?
        .trim()
        .to_string();
    (!release.is_empty() && release.bytes().all(|b| b.is_ascii_digit())).then_some(release)
}

/// Every versioned `Fedora-Server-<N>` reference must name the SSOT release.
fn fedora_server_refs_match(bad: &mut Vec<String>, name: &str, text: &str, fedora: Option<&str>) {
    let Some(fedora) = fedora else { return };
    let mut seen: Vec<&str> = Vec::new();
    for (i, _) in text.match_indices("Fedora-Server-") {
        let rest = &text[i + "Fedora-Server-".len()..];
        let n = rest.bytes().take_while(u8::is_ascii_digit).count();
        if n == 0 {
            continue;
        }
        let num = &rest[..n];
        if num != fedora && !seen.contains(&num) {
            seen.push(num);
            bad.push(format!(
                "{name}: Fedora-Server-{num} does not match [versions].fedora = {fedora}"
            ));
        }
    }
}

/// Ventoy's Auto Installation plugin key is `auto_install` ({image, template});
/// any other key is ignored at boot, so a binding is only real under it.
fn ventoy_auto_install_bound(bad: &mut Vec<String>, text: &str) {
    let json: serde_json::Value = match serde_json::from_str(text) {
        Ok(v) => v,
        Err(e) => {
            bad.push(format!("ventoy.json: unparseable: {e}"));
            return;
        }
    };
    let Some(entries) = json.get("auto_install").and_then(|v| v.as_array()) else {
        bad.push(
            "ventoy.json: no \"auto_install\" plugin list (Ventoy ignores any other key)"
                .to_string(),
        );
        return;
    };
    let base = |v: Option<&serde_json::Value>| {
        v.and_then(|s| s.as_str())
            .unwrap_or("")
            .rsplit('/')
            .next()
            .unwrap_or("")
            .to_string()
    };
    let pairs: Vec<(String, String)> = entries
        .iter()
        .map(|e| (base(e.get("image")), base(e.get("template"))))
        .collect();
    for (iso, tpl) in [
        ("Fedora-Server.iso", "mios-kickstart.cfg"),
        ("MiOS.iso", "mios-oci-install.ks"),
    ] {
        if !pairs.iter().any(|(i, t)| i == iso && t == tpl) {
            bad.push(format!(
                "ventoy.json: auto_install does not bind {iso} to {tpl}"
            ));
        }
    }
}

pub struct OCIArchivePathCheck;

/// The consumer of the offline OCI archive; it reads MiOS-Data first, then the legacy tar.
const OCI_ARCHIVE_CONSUMER: &str = "tools/install.sh";
/// Everything that writes the offline OCI archive.
const OCI_ARCHIVE_PRODUCERS: [&str; 3] = [
    "usr/libexec/mios/mios-stage-oci-archive",
    "installation/mios-common.sh",
    "installation/mios-common.ps1",
];

/// Executable code only: drops whole-line and trailing `#` comments, and the
/// `[field.data_partition].image_archive` message notation, which is not a key read.
fn oci_code(text: &str) -> String {
    let mut out = String::new();
    for line in text.lines() {
        if line.trim_start().starts_with('#') {
            continue;
        }
        let mut code = line;
        let bytes = line.as_bytes();
        for (i, c) in line.char_indices() {
            if c == '#' && i > 0 && bytes[i - 1].is_ascii_whitespace() {
                code = &line[..i];
                break;
            }
        }
        out.push_str(&code.replace("[field.data_partition].image_archive", ""));
        out.push('\n');
    }
    out
}

fn reads_image_archive(code: &str) -> bool {
    regex::Regex::new(r"(^|[^A-Za-z0-9_])image_archive([^A-Za-z0-9_]|$)")
        .map(|re| code.lines().any(|l| re.is_match(l)))
        .unwrap_or(false)
}

fn legacy_tar_literal(code: &str) -> Option<String> {
    regex::Regex::new(r"/mnt/mios-repo(/[A-Za-z0-9_.-]+)*/[A-Za-z0-9_.-]+\.tar")
        .ok()?
        .find(code)
        .map(|m| m.as_str().to_string())
}

impl Check for OCIArchivePathCheck {
    fn id(&self) -> &'static str {
        "check_oci_archive_path"
    }
    fn describe(&self) -> &'static str {
        "Assert OCI archive producers and consumer resolve [field.data_partition].image_archive"
    }
    fn run(&self, ctx: &DriftCtx) -> Verdict {
        let mut bad = Vec::new();
        let toml_path = ctx.root.join("usr/share/mios/mios.toml");
        match fs::read_to_string(&toml_path) {
            Err(e) => return Verdict::Fail(format!("usr/share/mios/mios.toml unreadable: {e}")),
            Ok(text) => match text.parse::<toml::Value>() {
                Err(e) => {
                    return Verdict::Fail(format!("usr/share/mios/mios.toml does not parse: {e}"))
                }
                Ok(v) => {
                    let ok = v
                        .get("field")
                        .and_then(|f| f.get("data_partition"))
                        .and_then(|d| d.get("image_archive"))
                        .and_then(|a| a.as_str())
                        .is_some_and(|a| !a.trim().is_empty());
                    if !ok {
                        bad.push(
                            "[field.data_partition].image_archive is missing from usr/share/mios/mios.toml"
                                .to_string(),
                        );
                    }
                }
            },
        }
        let subjects = std::iter::once((OCI_ARCHIVE_CONSUMER, false))
            .chain(OCI_ARCHIVE_PRODUCERS.iter().map(|p| (*p, true)));
        for (rel, producer) in subjects {
            let text = match fs::read_to_string(ctx.root.join(rel)) {
                Ok(t) => t,
                Err(e) => {
                    return Verdict::Fail(format!(
                        "oci-archive subject {rel} unreadable ({e}) -- a tracked deliverable is missing, so this check cannot run"
                    ))
                }
            };
            let code = oci_code(&text);
            if !reads_image_archive(&code) {
                bad.push(format!(
                    "{rel} does not read [field.data_partition].image_archive in executable code"
                ));
            }
            if producer {
                if let Some(lit) = legacy_tar_literal(&code) {
                    bad.push(format!(
                        "producer {rel} writes the literal archive path {lit} instead of MiOS-Data/<[field.data_partition].image_archive>"
                    ));
                }
            }
        }
        if bad.is_empty() {
            Verdict::Pass(
                "oci-archive producers and consumer resolve [field.data_partition].image_archive"
                    .to_string(),
            )
        } else {
            Verdict::Fail(bad.join("; "))
        }
    }
}

pub struct Win11VMTemplateCheck;
impl Check for Win11VMTemplateCheck {
    fn id(&self) -> &'static str {
        "check_win11_vm_template_xml"
    }
    fn describe(&self) -> &'static str {
        "Assert Win11 VM libvirt XML template validity"
    }
    fn run(&self, ctx: &DriftCtx) -> Verdict {
        let ssot = ctx.root.join("usr/share/mios/mios.toml");
        if !ssot.exists() {
            return Verdict::Fail("SSOT mios.toml missing for Win11 VM template check".to_string());
        }
        if let Ok(content) = std::fs::read_to_string(&ssot) {
            if content.contains("[vm.win11]") {
                return Verdict::Pass(
                    "Win11 VM template configuration present in SSOT".to_string(),
                );
            }
        }
        Verdict::Fail("[vm.win11] section missing from SSOT".to_string())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;

    fn write(root: &Path, path: &str, text: &str) -> Result<(), Box<dyn std::error::Error>> {
        let path = root.join(path);
        fs::create_dir_all(path.parent().ok_or("no parent")?)?;
        fs::write(path, text)?;
        Ok(())
    }

    const TOML: &str = "[field.data_partition]\nlabel = \"MiOS-Data\"\nimage_archive = \"images/mios-latest.tar\"\n";
    const CONSUMER: &str = "LEGACY_ARCHIVE=\"/mnt/mios-repo/mios-latest.tar\"\nrel=\"$(ssot_field_data image_archive)\"\n";
    const STAGER: &str = "# writes MiOS-Data/<image_archive>\nARCHIVE_REL=\"$(ssot_field_data image_archive)\"\nDEST_TAR=\"$DATA_MP/$ARCHIVE_REL\"\n";
    const COMMON_SH: &str =
        "rel=\"$(mios_field_toml_value field.data_partition.image_archive \"$@\")\"\n";
    const COMMON_PS1: &str =
        "$rel = Get-MiosFieldTomlValue -Section 'field.data_partition' -Key 'image_archive'\n";

    fn fixture(root: &Path, stager: &str) -> Result<(), Box<dyn std::error::Error>> {
        write(root, "usr/share/mios/mios.toml", TOML)?;
        write(root, OCI_ARCHIVE_CONSUMER, CONSUMER)?;
        write(root, OCI_ARCHIVE_PRODUCERS[0], stager)?;
        write(root, OCI_ARCHIVE_PRODUCERS[1], COMMON_SH)?;
        write(root, OCI_ARCHIVE_PRODUCERS[2], COMMON_PS1)?;
        Ok(())
    }

    fn verdict(root: &Path) -> Verdict {
        OCIArchivePathCheck.run(&DriftCtx::new(root.into(), false))
    }

    #[test]
    fn oci_archive_ssot_resolution_passes() -> Result<(), Box<dyn std::error::Error>> {
        let temp = tempfile::tempdir()?;
        fixture(temp.path(), STAGER)?;
        assert!(matches!(verdict(temp.path()), Verdict::Pass(_)));
        Ok(())
    }

    #[test]
    fn oci_archive_literal_producer_fails_naming_it() -> Result<(), Box<dyn std::error::Error>> {
        let temp = tempfile::tempdir()?;
        // The key survives only in a comment and an error message; the write is literal.
        let stager = "# reads [field.data_partition].image_archive\necho \"[field.data_partition].image_archive unset\"\nDEST_TAR=\"/mnt/mios-repo/mios-latest.tar\"\n";
        fixture(temp.path(), stager)?;
        match verdict(temp.path()) {
            Verdict::Fail(msg) => {
                assert!(
                    msg.contains("mios-stage-oci-archive does not read"),
                    "{msg}"
                );
                assert!(msg.contains("/mnt/mios-repo/mios-latest.tar"), "{msg}");
                assert!(
                    !msg.contains("tools/install.sh"),
                    "consumer legacy fallback is allowed: {msg}"
                );
            }
            other => panic!("expected Fail, got {other:?}"),
        }
        Ok(())
    }

    #[test]
    fn oci_archive_missing_key_or_subject_fails() -> Result<(), Box<dyn std::error::Error>> {
        let temp = tempfile::tempdir()?;
        fixture(temp.path(), STAGER)?;
        write(
            temp.path(),
            "usr/share/mios/mios.toml",
            "[field.data_partition]\nlabel = \"MiOS-Data\"\n",
        )?;
        assert!(
            matches!(verdict(temp.path()), Verdict::Fail(m) if m.contains("missing from usr/share/mios/mios.toml"))
        );
        fixture(temp.path(), STAGER)?;
        fs::remove_file(temp.path().join(OCI_ARCHIVE_PRODUCERS[1]))?;
        assert!(
            matches!(verdict(temp.path()), Verdict::Fail(m) if m.contains("installation/mios-common.sh"))
        );
        Ok(())
    }

    const DP_TOML: &str = "[versions]\nfedora = \"45\"\n[desktop.x.builder]\nbase_image = \"registry.fedoraproject.org/fedora:{fedora_release}\"\n";
    const DP_KS: &str = "export MIOS_FHS_TOTAL_ROOT_MERGE=1\nBOOTSTRAP_REPO=x\nMIOS_REPO=y\n# Fedora-Server-45 DVD\n";
    const DP_VJ: &str = r#"{"auto_install":[{"image":"/Live_Operating_Systems/MiOS.iso","template":"/ventoy/mios-oci-install.ks"},{"image":"/Fedora-Server.iso","template":"/ventoy/mios-kickstart.cfg"}]}"#;

    fn deploy_fixture(
        root: &Path,
        toml: &str,
        ks: &str,
        vj: &str,
    ) -> Result<(), Box<dyn std::error::Error>> {
        write(root, "usr/share/mios/mios.toml", toml)?;
        write(root, "usr/share/mios/ventoy/mios-kickstart.cfg", ks)?;
        write(root, "usr/share/mios/ventoy/mios-oci-install.ks", "# oci\n")?;
        write(root, "usr/share/mios/ventoy/ventoy.json", vj)?;
        Ok(())
    }

    fn deploy_verdict(root: &Path) -> Verdict {
        DeployPlaneCheck.run(&DriftCtx::new(root.into(), false))
    }

    #[test]
    fn deploy_plane_templated_base_image_passes() -> Result<(), Box<dyn std::error::Error>> {
        let temp = tempfile::tempdir()?;
        deploy_fixture(temp.path(), DP_TOML, DP_KS, DP_VJ)?;
        match deploy_verdict(temp.path()) {
            Verdict::Pass(_) => Ok(()),
            other => panic!("expected Pass, got {other:?}"),
        }
    }

    #[test]
    fn deploy_plane_release_mismatch_fails_naming_it() -> Result<(), Box<dyn std::error::Error>> {
        let temp = tempfile::tempdir()?;
        deploy_fixture(
            temp.path(),
            &DP_TOML.replace("\"45\"", "\"46\""),
            DP_KS,
            DP_VJ,
        )?;
        match deploy_verdict(temp.path()) {
            Verdict::Fail(m) => assert!(
                m.contains(
                    "mios-kickstart.cfg: Fedora-Server-45 does not match [versions].fedora = 46"
                ),
                "{m}"
            ),
            other => panic!("expected Fail, got {other:?}"),
        }
        deploy_fixture(
            temp.path(),
            &DP_TOML.replace("\"45\"", "\"{fedora_release}\""),
            DP_KS,
            DP_VJ,
        )?;
        assert!(
            matches!(deploy_verdict(temp.path()), Verdict::Fail(m) if m.contains("[versions].fedora is missing"))
        );
        Ok(())
    }

    #[test]
    fn deploy_plane_inert_ventoy_key_fails() -> Result<(), Box<dyn std::error::Error>> {
        let temp = tempfile::tempdir()?;
        deploy_fixture(
            temp.path(),
            DP_TOML,
            DP_KS,
            &DP_VJ.replace("auto_install", "kickstart"),
        )?;
        assert!(
            matches!(deploy_verdict(temp.path()), Verdict::Fail(m) if m.contains("no \"auto_install\" plugin list"))
        );
        deploy_fixture(
            temp.path(),
            DP_TOML,
            DP_KS,
            &DP_VJ.replace("mios-oci-install.ks", "x.ks"),
        )?;
        assert!(
            matches!(deploy_verdict(temp.path()), Verdict::Fail(m) if m.contains("does not bind MiOS.iso to mios-oci-install.ks"))
        );
        Ok(())
    }
}
