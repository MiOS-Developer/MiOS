// AI-hint: Deploy plane, BIB installer, and partition-label checks for miosd drift runner.
// AI-related: config/artifacts/, usr/share/mios/ventoy/mios-kickstart.cfg, tools/install.sh

use super::{audit, Check, DriftCtx, Verdict};
use regex::Regex;
use std::collections::BTreeMap;
use std::fs;
use std::io::ErrorKind;

pub struct InstallerRolesCheck;
impl Check for InstallerRolesCheck {
    fn id(&self) -> &'static str {
        "check_installer_family_roles"
    }
    fn describe(&self) -> &'static str {
        "Assert every installer script declares a unique role marker"
    }
    fn run(&self, ctx: &DriftCtx) -> Verdict {
        audit::verdict(installer_roles(ctx))
    }
}

const INSTALLER_FAMILY: [&str; 3] = [
    "tools/install.sh",
    "automation/install.sh",
    "automation/install-fhs.sh",
];

/// The subjects are the declared family plus every tracked script that already
/// carries the marker, so a new installer is covered the day it lands.
fn installer_roles(ctx: &DriftCtx) -> audit::Audit {
    let marker = Regex::new(r"(?m)^# MIOS_INSTALLER_ROLE=([A-Za-z0-9_-]+)")
        .map_err(|e| format!("installer role pattern: {e}"))?;
    let tracked = if ctx.root.join(".git").exists() {
        audit::tracked(ctx)?
    } else {
        Vec::new()
    };
    let others = tracked
        .iter()
        .map(String::as_str)
        .filter(|path| path.ends_with(".sh") && !INSTALLER_FAMILY.contains(path));
    let mut roles: BTreeMap<String, &str> = BTreeMap::new();
    let (mut subjects, mut errors) = (0, Vec::new());
    for path in INSTALLER_FAMILY.into_iter().chain(others) {
        let family = INSTALLER_FAMILY.contains(&path);
        let role = match fs::read(ctx.root.join(path)) {
            Ok(bytes) => marker
                .captures(&String::from_utf8_lossy(&bytes))
                .map(|found| found[1].to_owned()),
            Err(e) if e.kind() == ErrorKind::NotFound => {
                if family && tracked.iter().any(|name| name == path) {
                    subjects += 1;
                    errors.push(format!(
                        "{path}: tracked installer is absent from the worktree"
                    ));
                }
                continue;
            }
            Err(e) => {
                subjects += 1;
                errors.push(format!("{path}: {e}"));
                continue;
            }
        };
        if family || role.is_some() {
            subjects += 1;
        }
        match role {
            None if family => {
                errors.push(format!(
                    "{path}: missing # MIOS_INSTALLER_ROLE header marker"
                ));
            }
            None => {}
            Some(role) => {
                if let Some(first) = roles.get(&role) {
                    errors.push(format!(
                        "{path}: duplicate # MIOS_INSTALLER_ROLE={role}, already declared by {first}"
                    ));
                } else {
                    roles.insert(role, path);
                }
            }
        }
    }
    audit::finish(subjects, errors, "unique installer role markers")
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
        audit::verdict(offline_install(ctx))
    }
}

fn offline_install(ctx: &DriftCtx) -> audit::Audit {
    let network = Regex::new(r"https?://|git clone|podman pull|skopeo copy docker://")
        .map_err(|e| format!("network pull pattern: {e}"))?;
    let (mut subjects, mut errors) = (0, Vec::new());
    if ctx.root.join(OCI_ARCHIVE_CONSUMER).is_file() {
        let parsed = std::process::Command::new("bash")
            .arg("-n")
            .arg(ctx.root.join(OCI_ARCHIVE_CONSUMER))
            .output()
            .map_err(|e| format!("bash -n {OCI_ARCHIVE_CONSUMER}: {e}"))?;
        if !parsed.status.success() {
            errors.push(format!(
                "{OCI_ARCHIVE_CONSUMER}: bash -n syntax check failed ({})",
                parsed.status
            ));
        }
    }
    for path in [OCI_ARCHIVE_CONSUMER, OCI_KICKSTART] {
        let code = oci_code(&audit::read(&ctx.root, path)?);
        subjects += 1;
        if path == OCI_ARCHIVE_CONSUMER && !code.contains("oci-archive:") {
            errors.push(format!(
                "{path}: executable code names no oci-archive: install source"
            ));
        }
        for (index, line) in code.lines().enumerate() {
            if let Some(pull) = network.find(line) {
                errors.push(format!(
                    "{path}:{}: network pull in an offline installer: {}",
                    index + 1,
                    pull.as_str()
                ));
            }
        }
    }
    audit::finish(subjects, errors, "offline install without a network pull")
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
        audit::verdict(bib_config(ctx))
    }
}

/// Every config/artifacts/*.toml parses, and every recipe that invokes the image
/// builder mounts exactly one /config: with two, the second silently wins.
fn bib_config(ctx: &DriftCtx) -> audit::Audit {
    let config_mount = Regex::new(r"-v\s+\S+:/config\.(?:toml|json)")
        .map_err(|e| format!("config mount pattern: {e}"))?;
    let content = audit::read(&ctx.root, "Justfile")?;
    let mut bad: Vec<String> = Vec::new();

    let mut names = Vec::new();
    let listing = fs::read_dir(ctx.root.join("config/artifacts"))
        .map_err(|e| format!("config/artifacts: {e}"))?;
    for entry in listing {
        let entry = entry.map_err(|e| format!("config/artifacts: {e}"))?;
        let name = entry.file_name().to_string_lossy().into_owned();
        if name.ends_with(".toml") {
            names.push(name);
        }
    }
    names.sort();
    for name in &names {
        match fs::read_to_string(ctx.root.join("config/artifacts").join(name)) {
            Ok(text) => {
                if text.parse::<toml::Value>().is_err() {
                    bad.push(format!("invalid TOML syntax in {name}"));
                }
            }
            Err(e) => bad.push(format!("{name} unreadable: {e}")),
        }
    }
    if names.is_empty() {
        bad.push("config/artifacts holds no *.toml recipes -- nothing was compared".to_string());
    }

    // A recipe starts at column 0 as `name [parameters]:` and ends at the next
    // line there, whatever that is; an assignment (`:=`) is not one.
    let header = Regex::new(r"^@?([A-Za-z0-9_-]+)(?:\s[^:]*)?:(?:[^=]|$)")
        .map_err(|e| format!("recipe pattern: {e}"))?;
    let mut recipes: Vec<(String, String)> = Vec::new();
    let mut inside = false;
    for line in content.lines() {
        if let Some(found) = header.captures(line) {
            recipes.push((found[1].to_owned(), String::new()));
            inside = true;
        } else if line.starts_with(|c: char| !c.is_whitespace()) {
            inside = false;
        } else if let Some((_, body)) = recipes.last_mut().filter(|_| inside) {
            body.push_str(line);
            body.push('\n');
        }
    }
    if recipes.is_empty() {
        bad.push("Justfile holds no recipe -- nothing was compared".to_string());
    }
    let total = recipes.len();
    recipes.retain(|(_, body)| body.contains("{{BIB}}") || body.contains("bootc-image-builder"));
    for (name, body) in &recipes {
        let mounts = config_mount.find_iter(body).count();
        if mounts != 1 {
            bad.push(format!(
                "recipe '{name}' mounts {mounts} /config.toml, must be exactly 1"
            ));
        }
    }

    if bad.is_empty() {
        Ok(format!(
            "{} of {total} Justfile recipe(s) run the image builder, each with exactly one /config.toml; {} artifact recipe(s) parse",
            recipes.len(),
            names.len()
        ))
    } else {
        Err(bad.join("; "))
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
        // Every subject is a tracked deliverable, so an absent one fails.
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

        let oci_path = ctx.root.join(OCI_KICKSTART);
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
/// The kickstart that runs the consumer from the install medium.
const OCI_KICKSTART: &str = "usr/share/mios/ventoy/mios-oci-install.ks";
/// Everything that writes the offline OCI archive.
const OCI_ARCHIVE_PRODUCERS: [&str; 3] = [
    "usr/libexec/mios/mios-stage-oci-archive",
    "installation/mios-common.sh",
    "installation/mios-common.ps1",
];

/// Executable code only: drops whole-line and trailing `#` comments, and the
/// `[field.data_partition].image_archive` message notation, which is not a key read.
/// Line numbers are kept.
fn oci_code(text: &str) -> String {
    let mut out = String::new();
    for line in text.lines() {
        if line.trim_start().starts_with('#') {
            out.push('\n');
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
    Regex::new(r"(^|[^A-Za-z0-9_])image_archive([^A-Za-z0-9_]|$)")
        .map(|re| code.lines().any(|l| re.is_match(l)))
        .unwrap_or(false)
}

fn legacy_tar_literal(code: &str) -> Option<String> {
    Regex::new(r"/mnt/mios-repo(/[A-Za-z0-9_.-]+)*/[A-Za-z0-9_.-]+\.tar")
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
        audit::verdict(win11_template(ctx))
    }
}

const WIN11_TEMPLATE: &str = "tools/win11-secureboot-template.xml";

fn win11_template(ctx: &DriftCtx) -> audit::Audit {
    let doc = audit::ssot(ctx)?;
    let text = audit::read(&ctx.root, WIN11_TEMPLATE)?;
    let children = xml::root_children(&text)
        .map_err(|e| format!("{WIN11_TEMPLATE} is not well-formed XML: {e}"))?;
    let mut errors = Vec::new();
    for (element, label, key) in [
        ("memory", "Memory", "memory_kib"),
        ("vcpu", "vCPUs", "vcpus"),
    ] {
        let want = audit::at(&doc, &format!("vm.win11.{key}"))?;
        let want = match want.as_str() {
            Some(text) => text.to_owned(),
            None => want.to_string(),
        };
        match children.iter().find(|(name, _)| name == element) {
            Some((_, got)) if got.trim() == want => {}
            Some((_, got)) => errors.push(format!(
                "{label} in template ({}) does not match [vm.win11].{key} SSOT ({want})",
                got.trim()
            )),
            None => errors.push(format!(
                "{WIN11_TEMPLATE} has no <{element}>, so [vm.win11].{key} ({want}) is not projected"
            )),
        }
    }
    audit::finish(
        2,
        errors,
        "Win11 VM template values projected from [vm.win11]",
    )
}

/// Just enough XML 1.0 to say whether a DTD-free UTF-8 document is well-formed,
/// namespace prefixes included, and to read the text of the root's children.
mod xml {
    const SPACE: [char; 4] = [' ', '\t', '\r', '\n'];
    const XML_NS: &str = "http://www.w3.org/XML/1998/namespace";
    const XMLNS_NS: &str = "http://www.w3.org/2000/xmlns/";

    struct Cursor<'a> {
        text: &'a str,
        at: usize,
    }

    impl<'a> Cursor<'a> {
        fn rest(&self) -> &'a str {
            &self.text[self.at..]
        }
        fn eat(&mut self, token: &str) -> bool {
            let found = self.rest().starts_with(token);
            if found {
                self.at += token.len();
            }
            found
        }
        fn spaces(&mut self) -> bool {
            let rest = self.rest();
            let left = rest.trim_start_matches(SPACE);
            self.at += rest.len() - left.len();
            rest.len() != left.len()
        }
        /// Everything up to `token`, which is consumed too.
        fn until(&mut self, token: &str, what: &str) -> Result<&'a str, String> {
            let rest = self.rest();
            let end = rest
                .find(token)
                .ok_or_else(|| format!("unterminated {what}"))?;
            self.at += end + token.len();
            Ok(&rest[..end])
        }
        fn name(&mut self) -> Result<&'a str, String> {
            let rest = self.rest();
            let end = rest
                .find(|c: char| !(c.is_alphanumeric() || "_-.:\u{b7}".contains(c)))
                .unwrap_or(rest.len());
            let name = &rest[..end];
            let starts = |part: &str| part.starts_with(|c: char| c.is_alphabetic() || c == '_');
            if name.split(':').count() > 2 || !name.split(':').all(starts) {
                return Err(format!("invalid name '{name}'"));
            }
            self.at += end;
            Ok(name)
        }
    }

    fn decode(raw: &str) -> Result<String, String> {
        let mut out = String::new();
        let mut parts = raw.split('&');
        out.push_str(parts.next().unwrap_or_default());
        for part in parts {
            let (entity, tail) = part.split_once(';').ok_or("unterminated '&' reference")?;
            let digits = |text: &str, radix: u32| {
                Some(text)
                    .filter(|t| !t.is_empty() && t.chars().all(|c| c.is_digit(radix)))
                    .and_then(|t| u32::from_str_radix(t, radix).ok())
                    .and_then(char::from_u32)
                    .filter(|c| legal(*c))
            };
            let value = match entity {
                "lt" => Some('<'),
                "gt" => Some('>'),
                "amp" => Some('&'),
                "quot" => Some('"'),
                "apos" => Some('\''),
                _ => match entity.strip_prefix("#x") {
                    Some(hex) => digits(hex, 16),
                    None => entity.strip_prefix('#').and_then(|d| digits(d, 10)),
                },
            };
            out.push(value.ok_or_else(|| format!("undefined reference '&{entity};'"))?);
            out.push_str(tail);
        }
        Ok(out)
    }

    fn legal(c: char) -> bool {
        SPACE.contains(&c) || (c >= ' ' && c != '\u{fffe}' && c != '\u{ffff}')
    }

    /// Each child of the root element with the text before its own first child.
    pub fn root_children(text: &str) -> Result<Vec<(String, String)>, String> {
        let text = text.strip_prefix('\u{feff}').unwrap_or(text);
        let mut cursor = Cursor { text, at: 0 };
        parse(&mut cursor).map_err(|e| {
            let line = text[..cursor.at].matches('\n').count() + 1;
            format!("line {line}: {e}")
        })
    }

    fn parse(cur: &mut Cursor) -> Result<Vec<(String, String)>, String> {
        if let Some(at) = cur.text.find(|c| !legal(c)) {
            cur.at = at;
            return Err("illegal character".into());
        }
        let declaration = regex::Regex::new(
            r#"^<\?xml[ \t\r\n]+version[ \t\r\n]*=[ \t\r\n]*(?:"1\.[0-9]+"|'1\.[0-9]+')(?:[ \t\r\n]+encoding[ \t\r\n]*=[ \t\r\n]*(?i:"(?:utf-8|us-ascii)"|'(?:utf-8|us-ascii)'))?(?:[ \t\r\n]+standalone[ \t\r\n]*=[ \t\r\n]*(?:"(?:yes|no)"|'(?:yes|no)'))?[ \t\r\n]*\?>"#,
        )
        .map_err(|e| e.to_string())?;
        if let Some(found) = declaration.find(cur.text) {
            cur.at = found.end();
        }
        let mut children: Vec<(String, String)> = Vec::new();
        // Open elements, each with the number of namespace bindings in scope outside it.
        let mut open: Vec<(&str, usize)> = Vec::new();
        let mut scope: Vec<(&str, String)> = vec![("xml", XML_NS.into())];
        let (mut seen_root, mut capture) = (false, false);
        while !cur.rest().is_empty() {
            let mut chars = String::new();
            if cur.eat("<!--") {
                cur.until("--", "comment")?;
                if !cur.eat(">") {
                    return Err("'--' inside a comment".into());
                }
            } else if cur.eat("<?") {
                let target = cur.name()?;
                if target.contains(':') {
                    return Err(format!("':' in processing instruction {target}"));
                }
                if target.eq_ignore_ascii_case("xml") {
                    return Err("misplaced, malformed or non-UTF-8 XML declaration".into());
                }
                if !cur.eat("?>") {
                    if !cur.spaces() {
                        return Err("malformed processing instruction".into());
                    }
                    cur.until("?>", "processing instruction")?;
                }
            } else if !open.is_empty() && cur.eat("<![CDATA[") {
                chars.push_str(cur.until("]]>", "CDATA section")?);
            } else if cur.rest().starts_with("<!") {
                return Err("markup declarations (DOCTYPE) are not accepted here".into());
            } else if cur.eat("</") {
                let name = cur.name()?;
                cur.spaces();
                if !cur.eat(">") {
                    return Err(format!("malformed end tag </{name}"));
                }
                match open.pop() {
                    Some((start, outer)) if start == name => scope.truncate(outer),
                    Some((start, _)) => {
                        return Err(format!("mismatched tag: <{start}> closed by </{name}>"))
                    }
                    None => return Err(format!("</{name}> closes nothing")),
                }
                capture = false;
            } else if cur.eat("<") {
                if open.is_empty() && seen_root {
                    return Err("junk after the document element".into());
                }
                seen_root = true;
                let outer = scope.len();
                let (name, closed) = start_tag(cur, &mut scope)?;
                capture = open.len() == 1 && !closed;
                if open.len() == 1 {
                    children.push((name.to_owned(), String::new()));
                }
                if closed {
                    scope.truncate(outer);
                } else {
                    open.push((name, outer));
                }
            } else {
                let rest = cur.rest();
                let raw = &rest[..rest.find('<').unwrap_or(rest.len())];
                if raw.contains("]]>") {
                    return Err("']]>' in character data".into());
                }
                if open.is_empty() && !raw.trim_matches(SPACE).is_empty() {
                    return Err("text outside the document element".into());
                }
                chars = decode(raw)?;
                cur.at += raw.len();
            }
            if capture {
                if let Some((_, text)) = children.last_mut() {
                    text.push_str(&chars);
                }
            }
        }
        if let Some((name, _)) = open.last() {
            return Err(format!("<{name}> is never closed"));
        }
        if !seen_root {
            return Err("no element found".into());
        }
        Ok(children)
    }

    /// The rest of a start tag after '<': its name, and whether it was self-closing.
    fn start_tag<'a>(
        cur: &mut Cursor<'a>,
        scope: &mut Vec<(&'a str, String)>,
    ) -> Result<(&'a str, bool), String> {
        let element = cur.name()?;
        let mut attributes: Vec<&str> = Vec::new();
        let closed = loop {
            let spaced = cur.spaces();
            if cur.eat("/>") {
                break true;
            }
            if cur.eat(">") {
                break false;
            }
            if !spaced {
                return Err(format!("malformed start tag <{element}"));
            }
            let name = cur.name()?;
            cur.spaces();
            if !cur.eat("=") {
                return Err(format!("attribute {name} has no value"));
            }
            cur.spaces();
            let quote = if cur.eat("\"") {
                "\""
            } else if cur.eat("'") {
                "'"
            } else {
                return Err(format!("attribute {name} is not quoted"));
            };
            let raw = cur.until(quote, "attribute value")?;
            if raw.contains('<') {
                return Err(format!("'<' in attribute {name}"));
            }
            let value = decode(raw)?;
            if attributes.contains(&name) {
                return Err(format!("duplicate attribute {name}"));
            }
            attributes.push(name);
            if name == "xmlns" {
                if value == XML_NS || value == XMLNS_NS {
                    return Err("reserved namespace bound as the default".into());
                }
                scope.push(("", value));
            } else if let Some(prefix) = name.strip_prefix("xmlns:") {
                let reserved = (prefix == "xml") != (value == XML_NS) || value == XMLNS_NS;
                if value.is_empty() || prefix == "xmlns" || reserved {
                    return Err(format!("illegal namespace binding {name}"));
                }
                scope.push((prefix, value));
            }
        };
        let resolve = |name: &'a str| match name.split_once(':') {
            None => Ok((String::new(), name)),
            Some((prefix, local)) => match scope.iter().rev().find(|(p, _)| *p == prefix) {
                Some((_, uri)) => Ok((uri.clone(), local)),
                None => Err(format!("unbound prefix in {name}")),
            },
        };
        resolve(element)?;
        let mut expanded = Vec::new();
        for name in attributes.into_iter().filter(|n| !n.starts_with("xmlns:")) {
            let key = resolve(name)?;
            if expanded.contains(&key) {
                return Err(format!("duplicate attribute {name}"));
            }
            expanded.push(key);
        }
        Ok((element, closed))
    }
}

#[cfg(test)]
mod tests {
    use super::super::security::fixture::*;
    use super::*;

    const TOML: &str = "usr/share/mios/mios.toml";
    const KICKSTART: &str = "usr/share/mios/ventoy/mios-kickstart.cfg";
    const VENTOY: &str = "usr/share/mios/ventoy/ventoy.json";
    const STAGER: &str = OCI_ARCHIVE_PRODUCERS[0];
    const JUSTFILE: &str = "Justfile";
    const ISO: &str = "config/artifacts/iso.toml";

    /// One tree on which all six checks pass.
    fn clean() -> Vec<Edit> {
        vec![
            put(TOML, "[versions]\nfedora = \"45\"\n[desktop.x.builder]\nbase_image = \"registry.fedoraproject.org/fedora:{fedora_release}\"\n[field.data_partition]\nlabel = \"MiOS-Data\"\nimage_archive = \"images/mios-latest.tar\"\n[vm.win11]\nmemory_kib = 2048\nvcpus = 4\n"),
            // The consumer may still fall back to the legacy archive.
            put(OCI_ARCHIVE_CONSUMER, "#!/bin/bash\n# MIOS_INSTALLER_ROLE=disk\n# docs: https://example.org\nLEGACY_ARCHIVE=\"/mnt/mios-repo/mios-latest.tar\"\nrel=\"$(ssot_field_data image_archive)\"\nbootc install --source-imgref \"oci-archive:$rel\"\n"),
            put("automation/install.sh", "#!/bin/bash\n# MIOS_INSTALLER_ROLE=build\n"),
            put("automation/install-fhs.sh", "#!/bin/bash\n# MIOS_INSTALLER_ROLE=overlay\n"),
            put(STAGER, "# writes MiOS-Data/<image_archive>\nARCHIVE_REL=\"$(ssot_field_data image_archive)\"\nDEST_TAR=\"$DATA_MP/$ARCHIVE_REL\"\n"),
            put(OCI_ARCHIVE_PRODUCERS[1], "rel=\"$(mios_field_toml_value field.data_partition.image_archive \"$@\")\"\n"),
            put(OCI_ARCHIVE_PRODUCERS[2], "$rel = Get-MiosFieldTomlValue -Section 'field.data_partition' -Key 'image_archive'\n"),
            put(KICKSTART, "export MIOS_FHS_TOTAL_ROOT_MERGE=1\nBOOTSTRAP_REPO=x\nMIOS_REPO=y\n# Fedora-Server-45 DVD\n"),
            put(OCI_KICKSTART, "# oci\nbash /mnt/tools/install.sh\n"),
            put(VENTOY, r#"{"auto_install":[{"image":"/Live_Operating_Systems/MiOS.iso","template":"/ventoy/mios-oci-install.ks"},{"image":"/Fedora-Server.iso","template":"/ventoy/mios-kickstart.cfg"}]}"#),
            put(JUSTFILE, "iso: build\n    podman run -v ./config/artifacts/iso.toml:/config.toml:ro {{BIB}}\n\n# names bootc-image-builder\nBIB := \"quay.io/x/bootc-image-builder:latest\"\n\nbuild:\n    podman build .\n"),
            put(ISO, "[customizations]\n"),
            put(WIN11_TEMPLATE, "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<!-- t -->\n<domain type='kvm'>\n  <cpu><vcpu>9</vcpu></cpu>\n  <memory unit=\"KiB\"> 20<!-- c -->48 </memory>\n  <vcpu>&#52;</vcpu>\n</domain>\n"),
        ]
    }

    fn installer_rows() -> Vec<Row> {
        let check: &'static dyn Check = &InstallerRolesCheck;
        let unique = |n: usize| {
            pass(format!(
                "unique installer role markers: {n} subject(s) examined"
            ))
        };
        let fhs = "automation/install-fhs.sh";
        let (marker, plain) = ("# MIOS_INSTALLER_ROLE=overlay\n", "#!/bin/bash\n");
        let missing = format!("{fhs}: missing # MIOS_INSTALLER_ROLE header marker");
        vec![
            row("each role once", check, vec![], unique(3)),
            row("each role once in a checkout", check, vec![Edit::Git], unique(3)),
            row("marker missing", check, vec![put(fhs, plain)], fail(missing.clone())),
            row("marker only inside a line", check, vec![put(fhs, format!("echo {marker}"))], fail(missing.clone())),
            row("marker without a role", check, vec![swap(fhs, "=overlay", "=")], fail(missing)),
            row(
                "two installers claim one role",
                check,
                vec![swap(fhs, "=overlay", "=disk")],
                fail(format!("{fhs}: duplicate # MIOS_INSTALLER_ROLE=disk, already declared by tools/install.sh")),
            ),
            row(
                "a new tracked installer is a subject",
                check,
                vec![put("field/new.sh", format!("{plain}{marker}")), put("field/other.sh", plain), Edit::Git],
                fail(format!("field/new.sh: duplicate # MIOS_INSTALLER_ROLE=overlay, already declared by {fhs}")),
            ),
            row(
                "a new tracked installer with its own role",
                check,
                vec![put("field/new.sh", "# MIOS_INSTALLER_ROLE=new\n"), Edit::Git],
                unique(4),
            ),
            row(
                "a tracked installer deleted",
                check,
                vec![Edit::Git, gone(fhs)],
                fail(format!("{fhs}: tracked installer is absent from the worktree")),
            ),
            row(
                "every tracked installer deleted",
                check,
                vec![Edit::Git, gone("automation"), gone(OCI_ARCHIVE_CONSUMER)],
                fail(INSTALLER_FAMILY.map(|p| format!("{p}: tracked installer is absent from the worktree")).join("\n")),
            ),
            row("an installer this tree never had", check, vec![gone(fhs)], unique(2)),
            row(
                "an installer that cannot be read",
                check,
                vec![gone(fhs), put(format!("{fhs}/x"), "")],
                fail(format!("{fhs}: Is a directory (os error 21)")),
            ),
            row(
                "no installer at all",
                check,
                vec![gone("automation"), gone(OCI_ARCHIVE_CONSUMER)],
                fail("unique installer role markers: no subjects examined"),
            ),
        ]
    }

    fn offline_rows() -> Vec<Row> {
        let check: &'static dyn Check = &OfflineInstallCheck;
        let network = |path: &str, line: usize, pull: &str| {
            fail(format!(
                "{path}:{line}: network pull in an offline installer: {pull}"
            ))
        };
        let mut rows = vec![
            row(
                "archive install, and a URL in a comment",
                check,
                vec![],
                pass("offline install without a network pull: 2 subject(s) examined"),
            ),
            row(
                "archive source only in a comment",
                check,
                vec![swap(
                    OCI_ARCHIVE_CONSUMER,
                    "\"oci-archive:$rel\"",
                    "\"$rel\"  # oci-archive:",
                )],
                fail(format!(
                    "{OCI_ARCHIVE_CONSUMER}: executable code names no oci-archive: install source"
                )),
            ),
            row(
                "installer that does not parse",
                check,
                vec![swap(
                    OCI_ARCHIVE_CONSUMER,
                    "LEGACY_ARCHIVE=",
                    "if true\nLEGACY_ARCHIVE=",
                )],
                fail(format!(
                    "{OCI_ARCHIVE_CONSUMER}: bash -n syntax check failed (exit status: 2)"
                )),
            ),
            row(
                "installer absent",
                check,
                vec![gone(OCI_ARCHIVE_CONSUMER)],
                fail(format!("{OCI_ARCHIVE_CONSUMER}: {ABSENT}")),
            ),
            row(
                "kickstart absent",
                check,
                vec![gone(OCI_KICKSTART)],
                fail(format!("{OCI_KICKSTART}: {ABSENT}")),
            ),
        ];
        for pull in [
            "http://",
            "https://",
            "git clone",
            "podman pull",
            "skopeo copy docker://",
        ] {
            rows.push(row(
                format!("installer runs {pull}"),
                check,
                vec![swap(
                    OCI_ARCHIVE_CONSUMER,
                    "LEGACY_ARCHIVE=",
                    format!("{pull}x/y\nLEGACY_ARCHIVE="),
                )],
                network(OCI_ARCHIVE_CONSUMER, 4, pull),
            ));
            rows.push(row(
                format!("kickstart runs {pull}"),
                check,
                vec![swap(
                    OCI_KICKSTART,
                    "bash /mnt",
                    format!("{pull}x/y; bash /mnt"),
                )],
                network(OCI_KICKSTART, 2, pull),
            ));
        }
        rows
    }

    fn bib_rows() -> Vec<Row> {
        let check: &'static dyn Check = &BIBConfigCheck;
        let single = |bib: usize, total: usize, parsed: usize| {
            pass(format!("{bib} of {total} Justfile recipe(s) run the image builder, each with exactly one /config.toml; {parsed} artifact recipe(s) parse"))
        };
        let mounts = |name: &str, n: usize| {
            format!("recipe '{name}' mounts {n} /config.toml, must be exactly 1")
        };
        let recipe = |name: &str, flags: &str| {
            format!("{name}:\n    podman run {flags} bootc-image-builder\n")
        };
        vec![
            row("one mount", check, vec![], single(1, 2, 1)),
            row("a second mount wins silently", check, vec![swap(JUSTFILE, " {{BIB}}", " -v\t./c2.toml:/config.toml {{BIB}}")], fail(mounts("iso", 2))),
            row("a TOML and a JSON mount", check, vec![swap(JUSTFILE, " {{BIB}}", " -v ./c.json:/config.json:ro {{BIB}}")], fail(mounts("iso", 2))),
            row("one JSON mount", check, vec![swap(JUSTFILE, "/config.toml:ro", "/config.json:ro")], single(1, 2, 1)),
            row(
                "every bad recipe and every bad artifact is named",
                check,
                vec![
                    put(JUSTFILE, recipe("a", "-v x:/config.toml -v y:/config.toml") + &recipe("b", "-v x:/output")),
                    put("config/artifacts/bib.toml", "= broken"),
                    put("config/artifacts/raw.toml", b"\xff"),
                ],
                fail(format!("invalid TOML syntax in bib.toml; raw.toml unreadable: stream did not contain valid UTF-8; {}; {}", mounts("a", 2), mounts("b", 0))),
            ),
            row(
                "recipes with parameters are judged on their own",
                check,
                vec![put(JUSTFILE, recipe("a", "-v x:/config.toml") + &recipe("@b size='1'", "-v x:/config.toml") + &recipe("c size='1' *rest", ""))],
                fail(mounts("c", 0)),
            ),
            row(
                "a setting's indented lines belong to no recipe",
                check,
                vec![put(JUSTFILE, "build:\n    podman build .\n\nBIB := (\n    \"bootc-image-builder\"\n)\n")],
                single(0, 1, 1),
            ),
            row("no recipe runs the builder", check, vec![swap(JUSTFILE, "{{BIB}}", "x")], single(0, 2, 1)),
            row("a Justfile without recipes", check, vec![put(JUSTFILE, "")], fail("Justfile holds no recipe -- nothing was compared")),
            row("Justfile absent", check, vec![gone(JUSTFILE)], fail(format!("Justfile: {ABSENT}"))),
            row(
                "no artifact recipes",
                check,
                vec![gone(ISO), put("config/artifacts/README.md", "")],
                fail("config/artifacts holds no *.toml recipes -- nothing was compared"),
            ),
            row("artifact directory absent", check, vec![gone("config")], fail(format!("config/artifacts: {ABSENT}"))),
        ]
    }

    fn deploy_plane_rows() -> Vec<Row> {
        let check: &'static dyn Check = &DeployPlaneCheck;
        let wired = || {
            pass("Deploy plane: kickstart exports, OCI install script, ventoy.json auto_install bindings and Fedora release all wired")
        };
        let unversioned =
            || fail("mios.toml [versions].fedora is missing or not a Fedora release number");
        let no_plugin =
            || fail("ventoy.json: no \"auto_install\" plugin list (Ventoy ignores any other key)");
        let unbound = |iso: &str, template: &str| {
            fail(format!(
                "ventoy.json: auto_install does not bind {iso} to {template}"
            ))
        };
        let no_repo = || fail("mios-kickstart.cfg: no BOOTSTRAP_REPO / MIOS_REPO offline override");
        let entry = |image: &str, template: &str| {
            swap(
                VENTOY,
                "[{",
                format!("[{{\"image\":\"/{image}\",\"template\":\"/ventoy/{template}\"}},{{"),
            )
        };
        vec![
            row("a templated base image", check, vec![], wired()),
            row(
                "kickstart names another release",
                check,
                vec![swap(TOML, "\"45\"", "\"46\"")],
                fail("mios-kickstart.cfg: Fedora-Server-45 does not match [versions].fedora = 46"),
            ),
            row(
                "ventoy.json names another release twice",
                check,
                vec![entry("Fedora-Server-44.iso", "a.cfg"), entry("Fedora-Server-44-x.iso", "a.cfg")],
                fail("ventoy.json: Fedora-Server-44 does not match [versions].fedora = 45"),
            ),
            row("the release is itself a placeholder", check, vec![swap(TOML, "\"45\"", "\"{fedora_release}\"")], unversioned()),
            row("the release is absent", check, vec![swap(TOML, "fedora = \"45\"\n", "")], unversioned()),
            row("the SSOT is absent", check, vec![gone(TOML)], unversioned()),
            row("an inert plugin key", check, vec![swap(VENTOY, "auto_install", "kickstart")], no_plugin()),
            row("a misspelt plugin key", check, vec![swap(VENTOY, "auto_install", "autoinstall")], no_plugin()),
            row("ventoy.json is not an object", check, vec![put(VENTOY, "[]")], no_plugin()),
            row("the image installer's template is swapped", check, vec![swap(VENTOY, "mios-oci-install.ks", "x.ks")], unbound("MiOS.iso", "mios-oci-install.ks")),
            row("the server installer's template is swapped", check, vec![swap(VENTOY, "mios-kickstart.cfg", "other.cfg")], unbound("Fedora-Server.iso", "mios-kickstart.cfg")),
            row("one right binding among several is enough", check, vec![entry("Fedora-Server.iso", "other.cfg")], wired()),
            row("ventoy.json does not parse", check, vec![swap(VENTOY, "]}", "]}{")], Want::Says(vec!["ventoy.json: unparseable: "])),
            row(
                "no root merge export",
                check,
                vec![swap(KICKSTART, "MIOS_FHS_TOTAL_ROOT_MERGE=1", "")],
                fail("mios-kickstart.cfg: no MIOS_FHS_TOTAL_ROOT_MERGE=1 export"),
            ),
            row("no bootstrap repository override", check, vec![swap(KICKSTART, "BOOTSTRAP_REPO", "")], no_repo()),
            row("no system repository override", check, vec![swap(KICKSTART, "MIOS_REPO", "")], no_repo()),
            row(
                "every deploy file absent",
                check,
                vec![gone("usr/share/mios/ventoy")],
                fail(format!("mios-kickstart.cfg unreadable: {ABSENT}; mios-oci-install.ks unreadable: {ABSENT}; ventoy.json unreadable: {ABSENT}")),
            ),
        ]
    }

    fn oci_archive_rows() -> Vec<Row> {
        let check: &'static dyn Check = &OCIArchivePathCheck;
        let no_key = || {
            fail("[field.data_partition].image_archive is missing from usr/share/mios/mios.toml")
        };
        let unread = |path: &str| {
            format!("{path} does not read [field.data_partition].image_archive in executable code")
        };
        let mut rows = vec![
            row("resolved through the SSOT", check, vec![], pass("oci-archive producers and consumer resolve [field.data_partition].image_archive")),
            row(
                // The key survives only in a comment and an error message.
                "a producer writes the literal archive",
                check,
                vec![put(STAGER, "# reads [field.data_partition].image_archive\necho \"[field.data_partition].image_archive unset\"\nARCHIVE_REL=x  # was image_archive\nDEST_TAR=\"/mnt/mios-repo/mios-latest.tar\"\n")],
                fail(format!("{}; producer {STAGER} writes the literal archive path /mnt/mios-repo/mios-latest.tar instead of MiOS-Data/<[field.data_partition].image_archive>", unread(STAGER))),
            ),
            row(
                "the consumer reads another key",
                check,
                vec![swap(OCI_ARCHIVE_CONSUMER, "image_archive", "image_archives")],
                fail(unread(OCI_ARCHIVE_CONSUMER)),
            ),
            row("the key absent", check, vec![swap(TOML, "image_archive = \"images/mios-latest.tar\"\n", "")], no_key()),
            row("the key empty", check, vec![swap(TOML, "images/mios-latest.tar", " ")], no_key()),
            row("the SSOT absent", check, vec![gone(TOML)], fail(format!("{TOML} unreadable: {ABSENT}"))),
            row("the SSOT does not parse", check, vec![put(TOML, "[field")], Want::Says(vec!["usr/share/mios/mios.toml does not parse: "])),
        ];
        for path in OCI_ARCHIVE_PRODUCERS
            .into_iter()
            .chain([OCI_ARCHIVE_CONSUMER])
        {
            rows.push(row(
                format!("{path} absent"),
                check,
                vec![gone(path)],
                fail(format!("oci-archive subject {path} unreadable ({ABSENT}) -- a tracked deliverable is missing, so this check cannot run")),
            ));
        }
        rows
    }

    fn win11_rows() -> Vec<Row> {
        let check: &'static dyn Check = &Win11VMTemplateCheck;
        let projected =
            || pass("Win11 VM template values projected from [vm.win11]: 2 subject(s) examined");
        let malformed = |why: &str| fail(format!("{WIN11_TEMPLATE} is not well-formed XML: {why}"));
        vec![
            row("values match", check, vec![], projected()),
            row("a value the SSOT holds as text", check, vec![swap(TOML, "= 2048", "= \"2048\"")], projected()),
            row(
                "both values drift",
                check,
                vec![swap(TOML, "= 2048", "= 1"), swap(TOML, "vcpus = 4", "vcpus = 2")],
                fail("Memory in template (2048) does not match [vm.win11].memory_kib SSOT (1)\nvCPUs in template (4) does not match [vm.win11].vcpus SSOT (2)"),
            ),
            row("junk after the document", check, vec![swap(WIN11_TEMPLATE, "</domain>\n", "</domain>\n<x>unclosed")], malformed("line 8: junk after the document element")),
            row("an element never closed", check, vec![swap(WIN11_TEMPLATE, "</domain>\n", "")], malformed("line 7: <domain> is never closed")),
            row(
                "no vcpu element of its own",
                check,
                vec![swap(WIN11_TEMPLATE, "<vcpu>&#52;</vcpu>", "")],
                fail(format!("{WIN11_TEMPLATE} has no <vcpu>, so [vm.win11].vcpus (4) is not projected")),
            ),
            row(
                "an empty element",
                check,
                vec![swap(WIN11_TEMPLATE, "<vcpu>&#52;</vcpu>", "<vcpu/>")],
                fail("vCPUs in template () does not match [vm.win11].vcpus SSOT (4)"),
            ),
            row("an SSOT key absent", check, vec![swap(TOML, "memory_kib = 2048\n", "")], fail("SSOT vm.win11.memory_kib is missing")),
            row("the SSOT does not parse", check, vec![put(TOML, "[vm")], Want::Says(vec!["mios.toml: "])),
            row("the SSOT absent", check, vec![gone(TOML)], fail(format!("{TOML}: {ABSENT}"))),
            row("the template absent", check, vec![gone(WIN11_TEMPLATE)], fail(format!("{WIN11_TEMPLATE}: {ABSENT}"))),
        ]
    }

    #[test]
    fn deploy_checks_report_exactly_the_planted_drift() {
        let mut rows = installer_rows();
        rows.extend(offline_rows());
        rows.extend(bib_rows());
        rows.extend(deploy_plane_rows());
        rows.extend(oci_archive_rows());
        rows.extend(win11_rows());
        judge(&clean(), &rows);
    }

    #[test]
    fn xml_accepts_well_formed_and_refuses_each_kind_of_damage() {
        let good = [
            "<a/>",
            "\u{feff}<?xml version='1.0'?><?pi x?><a b='>' c=\"'\"><![CDATA[<&]]>&lt;&#x41;</a >\n<!-- end -->",
            "<p:a xmlns:p='u' p:b='1' b='2' xml:lang='en'><p:c/></p:a>",
        ];
        let bad = [
            "",
            "text",
            "<a>",
            "<a></b>",
            "</a>",
            "<a/><b/>",
            "<a/>x",
            "<a b=1/>",
            "<a b/>",
            "<a b='1'c='2'/>",
            "<a b='1' b='2'/>",
            "<a xmlns:p='u' xmlns:p='v'/>",
            "<a b='<'/>",
            "<a>&nbsp;</a>",
            "<a>& b</a>",
            "<a>&#0;</a>",
            "<a>]]></a>",
            "<a><!-- a -- b --></a>",
            "<a><![CDATA[</a>",
            "<1a/>",
            "<p:a/>",
            "<a p:b='1'/>",
            "<a xmlns:p=''/>",
            "<a xmlns='http://www.w3.org/2000/xmlns/'/>",
            "<a xmlns='http://www.w3.org/XML/1998/namespace'/>",
            "<?p:i x?><a/>",
            "<a xmlns:p='u' xmlns:q='u' p:b='1' q:b='2'/>",
            " <?xml version='1.0'?><a/>",
            "<?xml encoding='UTF-8'?><a/>",
            "<a>\u{1}</a>",
            "<!-- <a/>",
        ];
        let accepted = good
            .iter()
            .map(|text| (*text, xml::root_children(text).map(drop)));
        let refused = bad.iter().map(|text| {
            let result = match xml::root_children(text) {
                Ok(_) => Err("damaged, but accepted".to_owned()),
                Err(_) => Ok(()),
            };
            (*text, result)
        });
        report(accepted.chain(refused));
    }
}
