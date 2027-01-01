// AI-hint: The optional private image of graphical agent apps: which apps are admitted, its build, its dock catalog, its store and its launch gate.
// AI-doc: usr/share/doc/mios/guides/agent-apps.md
use mios_runtime::support;
use serde_json::{json, Value as Json};
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, BTreeSet},
    env,
    ffi::CString,
    fmt::Display,
    fs,
    path::{Path, PathBuf},
};
use toml::Value;
mod broker;
mod build;
mod icons;
mod storage;
mod transport;

/// The graphical operator every MiOS host has.
const OWNER: u32 = 1000;

#[derive(clap::Subcommand, Debug)]
pub enum AgentAppsCommand {
    /// Show what a build of the selected apps would hold and what blocks it, from one settings file.
    Plan {
        #[arg(long, default_value = "/usr/share/mios/mios.toml")]
        config: PathBuf,
        /// none, all, or comma-separated native app IDs/aliases
        #[arg(long, default_value = "none")]
        select: String,
        #[arg(long, default_value_t = env::consts::ARCH.to_string())]
        arch: String,
        /// Fail if any selected package or base is not admitted.
        #[arg(long)]
        require_ready: bool,
    },
    /// Build the private image from admitted local packages, or without --apply name the build.
    Build(build::BuildArgs),
    /// Resolve all, none, or comma-separated desktop IDs/aliases from SSOT.
    Catalog {
        #[arg(long, default_value = "/")]
        root: String,
        #[arg(long, default_value = "all")]
        select: String,
        #[arg(long, default_value_t = env::consts::ARCH.to_string())]
        arch: String,
    },
    /// Explicitly initialize only the configured owner-private session runroot.
    InitRuntime {
        #[arg(long)]
        storage_config: PathBuf,
    },
    /// Plan the move of the private image store to a local XFS mount; it copies and creates nothing.
    StoragePlan {
        #[arg(long)]
        base: PathBuf,
        #[arg(long)]
        source_config: PathBuf,
        #[arg(long)]
        image_id: String,
        #[arg(long)]
        image_digest: String,
    },
    /// Dock projection for an exact locally built private image.
    DockCatalog {
        #[arg(long, default_value = "/")]
        root: String,
        #[arg(long)]
        image_id: String,
        #[arg(long)]
        storage_config: PathBuf,
        /// Take the official PNG icons named by the settings out of the image.
        #[arg(long)]
        vendor_icons: bool,
        /// Write the catalog, and new icons, to the session runtime for the dock.
        #[arg(long)]
        write_runtime: bool,
    },
    /// Describe the gated isolated GUI broker contract without opening a display.
    BrokerPlan {
        #[arg(long, default_value = "/")]
        root: String,
        #[arg(long)]
        app: String,
        #[arg(long)]
        image_id: String,
    },
    /// Disposable, no-network, no-credentials graphical proof; not normal application activation.
    Canary(broker::LaunchArgs),
    /// Start a reviewed app with its own kept home. None is reviewed yet, so this always refuses.
    Launch(broker::LaunchArgs),
    /// Developer proof that a connected descriptor reaches the rootless container.
    TransportCanary(transport::CanaryArgs),
}

/// An exit code and the reason for it.
struct Fail(i32, String);
impl<T: Into<String>> From<T> for Fail {
    fn from(why: T) -> Self {
        Self(1, why.into())
    }
}
fn usage(why: &str) -> Fail {
    Fail(2, why.into())
}

fn err(e: impl Display) -> String {
    e.to_string()
}
fn uid() -> u32 {
    // SAFETY: geteuid takes nothing and cannot fail.
    unsafe { libc::geteuid() }
}
fn sha256(data: &[u8]) -> String {
    format!("{:x}", Sha256::digest(data))
}
fn python(value: &Json) -> Result<support::Json, String> {
    support::Json::parse(&value.to_string()).map_err(err)
}
fn pretty(value: &Json) -> Result<String, String> {
    Ok(python(value)?.pretty(2, false, true))
}

/// A new owner-private directory, removed again at the end.
struct Temp(PathBuf);
impl Temp {
    fn new(parent: &Path, prefix: &str) -> Result<Self, String> {
        let path = parent.join(format!("{prefix}XXXXXX"));
        let name = CString::new(path.as_os_str().as_encoded_bytes()).map_err(err)?;
        let mut raw = name.into_bytes_with_nul();
        // SAFETY: the template is NUL-terminated and writable.
        if unsafe { libc::mkdtemp(raw.as_mut_ptr().cast()) }.is_null() {
            return Err(err(std::io::Error::last_os_error()));
        }
        raw.pop();
        Ok(Self(String::from_utf8(raw).map_err(err)?.into()))
    }
}
impl Drop for Temp {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn field<'a>(v: &'a Value, key: &str) -> Result<&'a Value, String> {
    v.get(key).ok_or_else(|| format!("missing {key}"))
}
fn string<'a>(v: &'a Value, key: &str) -> Result<&'a str, String> {
    let text = field(v, key)?.as_str();
    text.ok_or_else(|| format!("invalid {key}"))
}
fn array<'a>(v: &'a Value, key: &str) -> Result<Vec<&'a str>, String> {
    let rows = field(v, key)?.as_array();
    rows.and_then(|rows| rows.iter().map(Value::as_str).collect())
        .ok_or_else(|| format!("invalid array {key}"))
}
/// A string that is there and not empty.
fn given<'a>(v: &'a Value, key: &str) -> Option<&'a str> {
    v.get(key)
        .and_then(Value::as_str)
        .filter(|text| !text.is_empty())
}
fn id_ok(s: &str) -> bool {
    s.as_bytes().first().is_some_and(u8::is_ascii_lowercase)
        && s.bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
}
fn lower_hex(s: &str, n: usize) -> bool {
    s.len() == n
        && s.bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}
/// An immutable image ID or digest.
fn image_ok(image: &str) -> bool {
    image
        .strip_prefix("sha256:")
        .is_some_and(|hex| lower_hex(hex, 64))
}
/// Letters, digits, `_`, `.` and `-` before `extension`.
fn file_ok(name: &str, extension: &str) -> bool {
    name.strip_suffix(extension).is_some_and(|stem| {
        !stem.is_empty()
            && stem
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"_.-".contains(&b))
    })
}
fn arch_name(arch: &str) -> Result<&'static str, String> {
    match arch {
        "x86_64" | "amd64" => Ok("amd64"),
        "aarch64" | "arm64" => Ok("arm64"),
        _ => Err(format!("unsupported architecture: {arch}")),
    }
}
fn config(root: &Value) -> Result<&Value, String> {
    field(field(root, "agent_cli")?, "desktop_apps")
}

/// Why this app's package may not be installed, or None. Everything it needs must be pinned in the settings.
fn refusal(app: &Value, asset: &Value, status: &str, format: &str) -> Option<String> {
    let hex = |key, n| given(asset, key).is_some_and(|x| lower_hex(x, n));
    let sized = || asset.get("size").and_then(Value::as_integer) > Some(0);
    let file = |extension| given(asset, "filename").is_some_and(|x| file_ok(x, extension));
    let whole = match format {
        "deb" => given(app, "package").is_some() && hex("sha256", 64) && file(".deb"),
        "appimage" => {
            given(app, "entrypoint").is_some() && hex("sha512", 128) && sized() && file(".AppImage")
        }
        "tar" => given(app, "archive_root").is_some() && hex("sha256", 64) && file(".tar.gz"),
        _ => false,
    };
    let signed = status == "vendor-signed-repository-pinned";
    if !(signed || status == "vendor-checksum-pinned")
        || !whole
        || given(asset, "version").or(given(app, "version")).is_none()
        || given(app, "license").is_none()
        || !given(asset, "url").is_some_and(|url| url.starts_with("https://"))
    {
        return Some(format!("{status}; package admission incomplete"));
    }
    let fingerprint = given(asset, "signing_fingerprint").is_some_and(|x| {
        x.len() == 40 && x.bytes().all(|b| matches!(b, b'0'..=b'9' | b'A'..=b'F'))
    });
    let signature = matches!(given(asset, "signature"), Some("InRelease" | "detached"));
    (signed && !(fingerprint && signature && hex("index_sha256", 64) && sized()))
        .then(|| "signed repository receipt incomplete".into())
}

/// What a build of `selection` holds. Its fields name the build, see `build::recipe_hash`.
fn plan(v: &Value, selection: &str, arch: &str) -> Result<Json, String> {
    let cfg = config(v)?;
    let apps = field(cfg, "apps")?.as_table().ok_or("invalid apps table")?;
    let mut aliases = BTreeMap::new();
    for (id, app) in apps {
        let more = app.get("aliases").map(|_| array(app, "aliases"));
        for alias in std::iter::once(id.as_str()).chain(more.transpose()?.unwrap_or_default()) {
            if !id_ok(alias) || aliases.insert(alias, id.as_str()).is_some() {
                return Err(format!("invalid or duplicate app alias: {alias}"));
            }
        }
    }
    if selection.is_empty() || selection == "none" {
        return Ok(json!({"selected":false,"apps":[],"blocked":[],"auto_start":false}));
    }
    let arch = arch_name(arch)?;
    let requested = match selection {
        "all" => array(cfg, "default_apps")?,
        _ => selection.split(',').collect(),
    };
    let other = |name: &&str| {
        let why = cfg.get("non_native").and_then(|x| x.get(*name)?.as_str());
        format!("{name}: {}", why.unwrap_or("unknown app"))
    };
    let unknown = requested.iter().filter(|x| !aliases.contains_key(**x));
    let unknown: Vec<String> = unknown.map(other).collect();
    if requested.is_empty() || !unknown.is_empty() {
        let unknown = unknown.join("; ");
        return Err(format!("not a native app selection: {unknown}"));
    }
    let digest = given(field(cfg, "base_digests")?, arch).filter(|x| lower_hex(x, 64));
    let repository = string(cfg, "base_repository")?;
    let mut blocked = Vec::new();
    if digest.is_none() {
        blocked.push("base: verified Debian trixie-slim digest missing".to_string());
    }
    let (mut seen, mut entries) = (BTreeSet::new(), Vec::new());
    for id in requested.iter().map(|name| aliases[name]) {
        if !seen.insert(id) {
            continue;
        }
        let app = &apps[id];
        let format = string(app, "format")?;
        let mut entry = json!({"id":id,"label":string(app, "label")?,"format":format,
            "vendor":string(app, "vendor")?});
        let none = Value::Table(Default::default());
        let asset = app.get("assets").and_then(|x| x.get(arch));
        let asset = asset.unwrap_or(&none);
        let refused = match array(app, "architectures")?.contains(&arch) {
            false => Some(format!("unsupported architecture {arch}")),
            true => refusal(app, asset, string(app, "status")?, format),
        };
        if let Some(why) = refused {
            blocked.push(format!("{id}: {why}"));
        } else {
            entry["asset"] = json!(asset);
            entry["version"] = json!(given(asset, "version").or(given(app, "version")));
            entry["license"] = json!(given(app, "license"));
            entry["architecture"] = json!(arch);
            let own = match format {
                "deb" => "package",
                "appimage" => "entrypoint",
                _ => "archive_root",
            };
            entry[own] = json!(given(app, own));
            if format != "deb" {
                let needs = app.get("debian_dependencies");
                entry["debian_dependencies"] = needs.map_or(json!([]), |x| json!(x));
            }
        }
        entries.push(entry);
    }
    Ok(
        json!({"selected":true,"architecture":arch,"base":digest.map(|d|format!("{repository}@sha256:{d}")),
        "image":string(cfg,"image")?,"distribution":"local-private-only","auto_start":false,
        "apps":entries,"blocked":blocked}),
    )
}

/// The plan as the desktop reads it: stable desktop IDs and whether each payload is admitted.
fn catalog(v: &Value, selection: &str, arch: &str) -> Result<Json, String> {
    let plan = plan(v, selection, arch)?;
    if plan["selected"] != true {
        return Ok(plan);
    }
    let specs = field(config(v)?, "apps")?;
    let mut entries = Vec::new();
    for entry in plan["apps"].as_array().ok_or("invalid plan")? {
        let id = entry["id"].as_str().ok_or("invalid app id")?;
        let spec = field(specs, id)?;
        entries.push(json!({"id":id,
            "desktop_id":format!("mios-agent-apps.{id}.desktop"),
            "label":entry["label"],"format":entry["format"],"vendor":entry["vendor"],
            "payload_admitted":entry.get("asset").is_some(),"status":string(spec,"status")?,
            "runtime":"canary-review-required","entrypoint":given(spec,"entrypoint")}));
    }
    Ok(
        json!({"selected":true,"architecture":plan["architecture"],"base":plan["base"],
        "image":plan["image"],"apps":entries,"blocked":plan["blocked"],
        "distribution":"local-private-only","auto_start":false}),
    )
}

fn dock_projection(v: &Value, image_id: &str, arch: &str, metadata: &Json) -> Result<Json, String> {
    let hex = image_id
        .strip_prefix("sha256:")
        .filter(|s| lower_hex(s, 64))
        .ok_or("immutable private image ID required")?;
    let observed = metadata["Id"].as_str().ok_or("missing image ID")?;
    if observed.strip_prefix("sha256:").unwrap_or(observed) != hex
        || metadata["Architecture"].as_str() != Some(arch_name(arch)?)
        || metadata["Labels"]["io.mios.agent-apps.distribution"] != "local-private-only"
        || !metadata["Labels"]["io.mios.agent-apps.recipe"]
            .as_str()
            .is_some_and(|x| lower_hex(x, 64))
    {
        return Err("invalid private image identity, architecture or recipe".into());
    }
    let digest = metadata["Digest"]
        .as_str()
        .filter(|s| s.strip_prefix("sha256:").is_some_and(|x| lower_hex(x, 64)))
        .ok_or("invalid image digest")?;
    let members = metadata["Labels"]["io.mios.agent-apps.members"]
        .as_str()
        .ok_or("missing image members")?;
    let mut ids = BTreeSet::new();
    if !members.split(',').all(|x| id_ok(x) && ids.insert(x)) || ids.is_empty() {
        return Err("invalid or duplicate image members".into());
    }
    let plan = catalog(v, members, arch)?;
    if !plan["blocked"].as_array().is_some_and(Vec::is_empty) {
        return Err("private image contains unadmitted payload".into());
    }
    let apps = field(config(v)?, "apps")?;
    let mut out = Vec::new();
    for entry in plan["apps"].as_array().ok_or("invalid admitted entries")? {
        let id = entry["id"].as_str().ok_or("invalid member ID")?;
        if !ids.contains(id) || entry["payload_admitted"] != true {
            return Err("image member must be canonical admitted ID".into());
        }
        let spec = field(apps, id)?;
        let icon = spec
            .get("dock_icon")
            .and_then(Value::as_str)
            .unwrap_or("application-x-executable-symbolic");
        if icon.is_empty()
            || !icon
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"_.-".contains(&b))
        {
            return Err("invalid dock icon name".into());
        }
        let aliases = if spec.get("native_aliases").is_some() {
            array(spec, "native_aliases")?
        } else {
            Vec::new()
        };
        if aliases.iter().any(|a| {
            !a.ends_with(".desktop")
                || !a
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"_.-".contains(&b))
        }) {
            return Err("invalid native desktop ID alias".into());
        }
        out.push(
            json!({"id":id,"desktop_id":entry["desktop_id"],"title":entry["label"],
            "icon":icon,"native_aliases":aliases,"payload_present":true,"launch_admitted":false,
            "reason":"Built private image; graphical broker admission pending"}),
        );
    }
    if out.len() != ids.len() {
        return Err("missing image member".into());
    }
    Ok(json!({"schema_version":1,"image_id":image_id,"image_digest":digest,"apps":out}))
}

fn broker_plan(v: &Value, app: &str, image_id: &str, arch: &str) -> Result<Json, String> {
    if !image_ok(image_id) {
        return Err("immutable local image ID required".into());
    }
    let plan = catalog(v, app, arch)?;
    let entries = plan["apps"].as_array().ok_or("missing app selection")?;
    let entry = entries
        .first()
        .filter(|_| entries.len() == 1)
        .ok_or("one app required")?;
    if !plan["blocked"].as_array().is_some_and(Vec::is_empty) {
        return Err("selected app is not admitted for private build".into());
    }
    let id = entry["id"].as_str().ok_or("invalid app id")?;
    let spec = field(field(config(v)?, "apps")?, id)?;
    let entrypoint = string(spec, "entrypoint")?;
    if !entrypoint.starts_with("/") || entrypoint.contains("..") {
        return Err("entrypoint not absolute and canonical".into());
    }
    let flags = match spec.get("launch_flags") {
        Some(_) => array(spec, "launch_flags")?,
        None => Vec::new(),
    };
    if flags.iter().any(|flag| *flag != "--ozone-platform=wayland") {
        return Err("unreviewed launch flag".into());
    }
    let appearance = field(v, "appearance")?;
    let theme = string(appearance, "cursor_theme")?;
    let size = field(appearance, "cursor_size")?
        .as_integer()
        .ok_or("invalid cursor size")?;
    if theme.is_empty()
        || !theme
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"_.-".contains(&b))
        || !matches!(size, 8..=128)
    {
        return Err("invalid cursor projection".into());
    }
    Ok(json!({"app":id,"image_id":image_id,"entrypoint":entrypoint,
        "launch_flags":flags,
        "desktop_id":entry["desktop_id"],"activation":"blocked-pending-native-broker-review",
        "canary_contract":{"rootless":true,"uid":1000,"network":"none","cap_drop":"all",
          "no_new_privileges":true,"read_only_rootfs":true,"selinux":true,
          "display":"verified-private-cage-connected-fd","preserve_fds":1,"wayland_socket":3,
          "cursor":{"theme":theme,"logical_size":size},"mounts":["temporary-private-home","temporary-private-runtime","verified-cursor-assets-read-only"],
          "no_raw_host_display":true,"no_host_home":true,"no_credentials":true}}))
}

/// One settings file as it is, with no other layer over it.
fn read_config(path: &Path) -> Result<Value, String> {
    toml::from_str(&fs::read_to_string(path).map_err(err)?).map_err(err)
}
fn resolved(root: &str) -> Result<Value, String> {
    mios_resolver::resolve_merged(Some(Path::new(root)), false).map_err(err)
}

fn answer(action: &AgentAppsCommand) -> Result<Option<Json>, Fail> {
    Ok(Some(match action {
        AgentAppsCommand::Plan {
            config,
            select,
            arch,
            require_ready,
        } => {
            let plan = read_config(config)
                .and_then(|cfg| plan(&cfg, select, arch))
                .map_err(|why| Fail(2, why))?;
            if *require_ready && plan["blocked"] != json!([]) {
                println!("{}", pretty(&plan)?);
                return Err(Fail(3, String::new()));
            }
            plan
        }
        AgentAppsCommand::Build(args) => read_config(&args.config)
            .and_then(|cfg| build::build(&cfg, args, uid(), "podman"))
            .map_err(|why| Fail(3, why))?,
        AgentAppsCommand::Catalog { root, select, arch } => {
            catalog(&resolved(root)?, select, arch)?
        }
        AgentAppsCommand::InitRuntime { storage_config } => {
            if uid() != OWNER {
                return Err(usage("runtime setup requires MiOS operator UID1000"));
            }
            storage::initialize_runtime(storage_config, &storage::Host::real())?
        }
        AgentAppsCommand::StoragePlan {
            base,
            source_config,
            image_id,
            image_digest,
        } => {
            if uid() != OWNER {
                return Err(usage("rootless operator UID1000 required"));
            }
            storage::plan_move(base, source_config, image_id, image_digest)?
        }
        AgentAppsCommand::DockCatalog {
            root,
            image_id,
            storage_config,
            vendor_icons,
            write_runtime,
        } => {
            let cfg = resolved(root)?;
            let metadata = broker::dock_metadata(storage_config, image_id)?;
            let mut catalog = dock_projection(&cfg, image_id, env::consts::ARCH, &metadata)?;
            if *vendor_icons {
                icons::vendor(&cfg, &mut catalog, storage_config, image_id, *write_runtime)?;
            } else {
                icons::preserve_verified_icons(&mut catalog);
            }
            if *write_runtime {
                let text = pretty(&catalog)? + "\n";
                icons::write_catalog(&broker::session()?, &text)?;
            }
            catalog
        }
        AgentAppsCommand::Canary(args) => {
            broker::launch(&resolved(args.root())?, args, true)?;
            return Ok(None);
        }
        AgentAppsCommand::Launch(args) => {
            let started = resolved(args.root()).and_then(|cfg| broker::launch(&cfg, args, false));
            return started.map(|()| None).map_err(|why| {
                eprintln!("agent-apps launch: {why}");
                Fail(3, String::new())
            });
        }
        AgentAppsCommand::TransportCanary(args) => {
            transport::canary(args)?;
            return Ok(None);
        }
        AgentAppsCommand::BrokerPlan {
            root,
            app,
            image_id,
        } => broker_plan(&resolved(root)?, app, image_id, env::consts::ARCH)?,
    }))
}

pub fn run(action: &AgentAppsCommand) -> i32 {
    let shown = answer(action).and_then(|got| Ok(got.map(|x| pretty(&x)).transpose()?));
    match shown {
        Ok(text) => {
            text.iter().for_each(|text| println!("{text}"));
            0
        }
        Err(Fail(code, why)) => {
            if !why.is_empty() {
                eprintln!("agent-apps: {why}");
            }
            code
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const REPO: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../../..");
    /// The apps whose packages are admitted; vibe and zcode are not.
    pub(super) const ADMITTED: [&str; 9] = [
        "chatgpt",
        "claude",
        "antigravity-app",
        "antigravity-ide",
        "grok-build",
        "grok-bot",
        "copilot",
        "opencode",
        "hermes",
    ];

    /// The settings of this checkout.
    pub(super) fn real() -> Value {
        read_config(&Path::new(REPO).join("usr/share/mios/mios.toml")).unwrap()
    }
    /// The real settings with the value at `path` replaced, or removed for None.
    pub(super) fn changed(path: &[&str], value: Option<Value>) -> Value {
        let mut cfg = real();
        let (last, tables) = path.split_last().unwrap();
        let mut at = &mut cfg["agent_cli"]["desktop_apps"];
        for table in tables {
            at = &mut at[*table];
        }
        let table = at.as_table_mut().unwrap();
        match value {
            Some(value) => table.insert((*last).into(), value),
            None => table.remove(*last),
        };
        cfg
    }
    fn names(plan: &Json) -> Vec<&str> {
        let apps = plan["apps"].as_array().unwrap();
        apps.iter().map(|app| app["id"].as_str().unwrap()).collect()
    }

    #[test]
    fn only_pinned_native_apps_are_planned_and_none_by_default() {
        let cfg = real();
        for nothing in ["none", ""] {
            assert_eq!(plan(&cfg, nothing, "riscv64").unwrap()["selected"], false);
        }
        let justfile = fs::read_to_string(Path::new(REPO).join("Justfile")).unwrap();
        let build = justfile.split("\nbuild: preflight flight-status").nth(1);
        let build = build.unwrap().split("\nbuild-core:").next().unwrap();
        assert!(!build.contains("agent-apps"), "an ordinary build needs it");

        for (arch, vibe) in [
            ("x86_64", "vibe: quarantined-publisher-updater-provenance-pending; package admission incomplete"),
            ("aarch64", "vibe: unsupported architecture arm64"),
        ] {
            let all = plan(&cfg, "all", arch).unwrap();
            assert_eq!(names(&all).len(), 11);
            let blocked = all["blocked"].as_array().unwrap();
            assert_eq!(blocked.len(), 2, "{blocked:?}");
            assert_eq!(blocked[0], vibe);
            assert!(blocked[1].as_str().unwrap().starts_with("zcode: "));
            assert_eq!(all["auto_start"], false);
            assert_eq!(all["distribution"], "local-private-only");
            assert_eq!(catalog(&cfg, "all", arch).unwrap()["blocked"], all["blocked"]);
            for app in ADMITTED {
                let one = plan(&cfg, app, arch).unwrap();
                assert_eq!((names(&one), &one["blocked"]), (vec![app], &json!([])), "{arch}");
            }
        }

        let twice = "cursor,grok,grok-build,copilot,gh-agent-task,codex,codex-cloud";
        let twice = plan(&cfg, twice, "amd64").unwrap();
        assert_eq!(names(&twice), ["grok-build", "copilot", "chatgpt"]);
        for (selection, arch, why) in [
            ("aider", "amd64", "not a native app selection: aider: "),
            ("gemini", "amd64", "not a native app selection: gemini: "),
            ("agy", "amd64", "not a native app selection: agy: "),
            ("jules", "amd64", "not a native app selection: jules: "),
            (
                "x,opencode,y",
                "amd64",
                "not a native app selection: x: unknown app; y: unknown app",
            ),
            (
                "opencode,",
                "amd64",
                "not a native app selection: : unknown app",
            ),
            ("opencode", "riscv64", "unsupported architecture: riscv64"),
        ] {
            let got = plan(&cfg, selection, arch).unwrap_err();
            assert!(got.starts_with(why), "{selection}: {got}");
        }

        let version = |app, arch| plan(&cfg, app, arch).unwrap()["apps"][0]["version"].clone();
        assert_ne!(version("cursor", "amd64"), version("cursor", "arm64"));
        let opencode = plan(&cfg, "opencode", "amd64").unwrap();
        let digest = opencode["base"]
            .as_str()
            .unwrap()
            .split_once('@')
            .unwrap()
            .1;
        assert!(image_ok(digest));
        let row = &opencode["apps"][0];
        assert_eq!(
            (&row["package"], &row["license"]),
            (&json!("opencode"), &json!("MIT"))
        );
    }

    #[test]
    fn a_missing_or_malformed_pin_blocks_its_app() {
        let text = |x: &str| Some(Value::String(x.into()));
        let whole = "opencode: vendor-checksum-pinned; package admission incomplete";
        let signed = "grok-build: signed repository receipt incomplete";
        let apps = |app: &'static str| ["apps", app, "assets", "amd64"];
        for (path, key, value, why) in [
            (apps("opencode"), "sha256", text("latest"), whole),
            (apps("opencode"), "filename", text("../x.deb"), whole),
            (apps("opencode"), "filename", text("x.rpm"), whole),
            (
                apps("opencode"),
                "url",
                text("http://example.com/x.deb"),
                whole,
            ),
            (apps("grok-build"), "signing_fingerprint", None, signed),
            (apps("grok-build"), "signature", text("none"), signed),
            (apps("grok-build"), "size", Some(Value::Integer(0)), signed),
            (
                apps("hermes"),
                "size",
                Some(Value::Integer(0)),
                "hermes: vendor-checksum-pinned; package admission incomplete",
            ),
        ] {
            let path = [&path[..], &[key]].concat();
            let cfg = changed(&path, value);
            let got = plan(&cfg, path[1], "amd64").unwrap();
            assert_eq!(got["blocked"], json!([why]), "{path:?}");
            assert!(got["apps"][0].get("asset").is_none());
        }
        let cfg = changed(&["base_digests", "amd64"], text(""));
        let got = plan(&cfg, "opencode", "amd64").unwrap();
        let why = "base: verified Debian trixie-slim digest missing";
        assert_eq!(
            (&got["base"], &got["blocked"]),
            (&Json::Null, &json!([why]))
        );
        let taken = Value::Array(vec![Value::String("cursor".into())]);
        let cfg = changed(&["apps", "opencode", "aliases"], Some(taken));
        assert!(plan(&cfg, "opencode", "amd64")
            .unwrap_err()
            .contains("duplicate app alias"));

        // The locks no plan reads: other architectures, and the candidates that wait in quarantine.
        let cfg = real();
        let cfg = config(&cfg).unwrap();
        for (arch, digest) in cfg["base_digests"].as_table().unwrap() {
            assert!(["amd64", "arm64"].contains(&arch.as_str()));
            assert!(lower_hex(digest.as_str().unwrap(), 64), "{arch}");
        }
        for (id, app) in cfg["apps"].as_table().unwrap() {
            let assets = app.get("assets").and_then(Value::as_table);
            assert_eq!(assets.is_some(), ADMITTED.contains(&id.as_str()), "{id}");
            for arch in assets.into_iter().flat_map(|x| x.keys()) {
                assert!(array(app, "architectures")
                    .unwrap()
                    .contains(&arch.as_str()));
            }
        }
        for (app, key, digits) in [
            ("vibe", "candidate_sha512", 128),
            ("zcode", "candidate_sha256", 64),
        ] {
            let held = cfg["apps"][app]["quarantine"]["amd64"][key]
                .as_str()
                .unwrap();
            assert!(lower_hex(held, digits), "{app}");
        }
    }

    fn test_config() -> Value {
        toml::from_str(
            r#"
[appearance]
cursor_theme = "Bibata-Modern-Classic"
cursor_size = 24
[agent_cli.desktop_apps]
image = "localhost/mios-agent-apps"
base_repository = "docker.io/library/debian"
base_digests = { amd64 = "110eb7328fd5fe79e6ffe98b9049db1d444f645f6978f5b3575aefdf998d4dea" }
default_apps = ["one", "two"]
[agent_cli.desktop_apps.apps.one]
label = "One"
aliases = ["alias"]
architectures = ["amd64"]
format = "deb"
package = "one"
vendor = "https://example.com"
status = "vendor-checksum-pinned"
version = "1"
license = "MIT"
entrypoint = "/usr/bin/one"
[agent_cli.desktop_apps.apps.one.assets.amd64]
sha256 = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"
url = "https://example.com/one.deb"
filename = "one.deb"
[agent_cli.desktop_apps.apps.two]
label = "Two"
aliases = []
architectures = ["amd64"]
format = "deb"
vendor = "https://example.com"
status = "quarantined"
"#,
        )
        .expect("fixture")
    }
    #[test]
    fn deduplicate_and_block_quarantine() {
        let v = test_config();
        let a = catalog(&v, "one,alias,two", "x86_64").expect("catalog");
        assert_eq!(a["apps"].as_array().map(Vec::len), Some(2));
        assert_eq!(a["apps"][0]["payload_admitted"], true);
        assert_eq!(a["apps"][1]["payload_admitted"], false);
        assert_eq!(a["blocked"].as_array().map(Vec::len), Some(1));
        assert_eq!(
            catalog(&v, "none", "amd64").expect("none")["selected"],
            false
        );
    }
    #[test]
    fn dock_projection_has_no_launch_authority() {
        let v = test_config();
        let id = format!("sha256:{}", "a".repeat(64));
        let mut meta = json!({"Id":"a".repeat(64),"Digest":format!("sha256:{}","b".repeat(64)),
            "Architecture":"amd64","Labels":{"io.mios.agent-apps.distribution":"local-private-only",
            "io.mios.agent-apps.recipe":"c".repeat(64),"io.mios.agent-apps.members":"one"}});
        let result = dock_projection(&v, &id, "amd64", &meta).expect("dock projection");
        assert_eq!(
            result["apps"][0]["desktop_id"],
            "mios-agent-apps.one.desktop"
        );
        assert_eq!(result["apps"][0]["launch_admitted"], false);
        assert_eq!(result["apps"][0]["payload_present"], true);
        assert!(result["apps"][0].get("entrypoint").is_none());
        for invalid in ["one,two", "one,one", "alias", "../bad"] {
            meta["Labels"]["io.mios.agent-apps.members"] = json!(invalid);
            assert!(dock_projection(&v, &id, "amd64", &meta).is_err());
        }
        meta["Labels"]["io.mios.agent-apps.members"] = json!("chatgpt,grok-build");
        let real = dock_projection(&real(), &id, "amd64", &meta).expect("real apps");
        assert_eq!(real["apps"][1]["native_aliases"], json!(["cursor.desktop"]));
    }

    #[test]
    fn broker_plan_does_not_activate() {
        let v = test_config();
        let id = format!("sha256:{}", "a".repeat(64));
        let plan = broker_plan(&v, "alias", &id, "amd64").expect("broker");
        assert_eq!(plan["activation"], "blocked-pending-native-broker-review");
        assert_eq!(plan["canary_contract"]["cursor"]["logical_size"], 24);
        assert_eq!(plan["canary_contract"]["no_raw_host_display"], true);
        assert!(broker_plan(&v, "two", &id, "amd64").is_err());
        assert!(broker_plan(&v, "one", "latest", "amd64").is_err());
        let flags = toml::Value::Array(vec!["--no-sandbox".into()]);
        let loose = changed(&["apps", "chatgpt", "launch_flags"], Some(flags));
        let why = broker_plan(&loose, "chatgpt", &id, "amd64").unwrap_err();
        assert_eq!(why, "unreviewed launch flag");
    }
}
