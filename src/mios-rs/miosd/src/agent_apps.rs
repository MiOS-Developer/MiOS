// AI-hint: Native read-only optional graphical agent application selection and broker admission projection.
// AI-doc: usr/share/doc/mios/guides/agent-apps.md
use serde_json::{json, Value as Json};
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
mod attach;
mod broker;
mod launch;
mod workspace;
use toml::Value;

#[derive(clap::Subcommand, Debug)]
pub enum AgentAppsCommand {
    /// Resolve all, none, or comma-separated desktop IDs/aliases from SSOT.
    Catalog {
        #[arg(long, default_value = "/")]
        root: String,
        #[arg(long, default_value = "all")]
        select: String,
        #[arg(long, default_value_t = std::env::consts::ARCH.to_string())]
        arch: String,
    },
    /// Explicitly initialize only the configured owner-private session runroot.
    InitRuntime {
        #[arg(long)]
        storage_config: PathBuf,
    },
    /// Read-only dock projection for an exact locally built private image.
    DockCatalog {
        #[arg(long, default_value = "/")]
        root: String,
        #[arg(long)]
        image_id: String,
        #[arg(long)]
        storage_config: PathBuf,
    },
    /// Mount the installed image for every account and publish its apps (root; mios-agent-apps.service).
    Attach {
        #[arg(long, default_value = "/")]
        root: String,
    },
    /// Take the mount, the catalog and the desktop entries back (root).
    Detach {
        #[arg(long, default_value = "/")]
        root: String,
    },
    /// Open one app of the installed image on this account's desktop.
    Launch {
        #[arg(long, default_value = "/")]
        root: String,
        app: String,
        /// Links the app handles itself, for example the end of a browser sign-in.
        #[arg(allow_hyphen_values = false)]
        links: Vec<String>,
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
    Canary {
        #[arg(long, default_value = "/")]
        root: String,
        #[arg(long)]
        app: String,
        #[arg(long)]
        image_id: String,
        #[arg(long)]
        storage_config: PathBuf,
        #[arg(long)]
        seccomp_profile: Option<PathBuf>,
        #[arg(long, hide = true)]
        nested_parent: Option<String>,
    },
}

fn field<'a>(v: &'a Value, key: &str) -> Result<&'a Value, String> {
    v.get(key)
        .ok_or_else(|| format!("agent-apps: missing {key}"))
}
fn string<'a>(v: &'a Value, key: &str) -> Result<&'a str, String> {
    field(v, key)?
        .as_str()
        .ok_or_else(|| format!("agent-apps: invalid {key}"))
}
fn array<'a>(v: &'a Value, key: &str) -> Result<Vec<&'a str>, String> {
    field(v, key)?
        .as_array()
        .ok_or_else(|| format!("agent-apps: invalid array {key}"))?
        .iter()
        .map(|item| {
            item.as_str()
                .ok_or_else(|| format!("agent-apps: invalid {key} entry"))
        })
        .collect()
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
fn arch_name(arch: &str) -> Result<&'static str, String> {
    match arch {
        "x86_64" | "amd64" => Ok("amd64"),
        "aarch64" | "arm64" => Ok("arm64"),
        _ => Err(format!("unsupported architecture {arch}")),
    }
}
fn config(root: &Value) -> Result<&Value, String> {
    field(field(root, "agent_cli")?, "desktop_apps")
}

fn catalog(v: &Value, selection: &str, arch: &str) -> Result<Json, String> {
    let cfg = config(v)?;
    let apps = field(cfg, "apps")?.as_table().ok_or("invalid apps table")?;
    let mut aliases = BTreeMap::new();
    for (id, app) in apps {
        for alias in std::iter::once(id.as_str()).chain(array(app, "aliases")?) {
            if !id_ok(alias) || aliases.insert(alias, id.as_str()).is_some() {
                return Err(format!("invalid or ambiguous app id {alias}"));
            }
        }
    }
    if selection.is_empty() || selection == "none" {
        return Ok(json!({"selected":false,"apps":[],"blocked":[],"auto_start":false}));
    }
    let arch = arch_name(arch)?;
    let requests = if selection == "all" {
        array(cfg, "default_apps")?
    } else {
        selection.split(',').collect()
    };
    let repository = string(cfg, "base_repository")?;
    let base = field(cfg, "base_digests")?
        .get(arch)
        .and_then(Value::as_str)
        .filter(|d| lower_hex(d, 64));
    let mut blocked = Vec::new();
    if base.is_none() {
        blocked.push("base: verified immutable digest missing".to_string());
    }
    let mut seen = BTreeSet::new();
    let mut entries = Vec::new();
    for request in requests {
        let id = aliases.get(request).copied().ok_or_else(|| {
            cfg.get("non_native")
                .and_then(|x| x.get(request))
                .and_then(Value::as_str)
                .map_or_else(
                    || format!("unknown native app {request}"),
                    |why| format!("{request}: {why}"),
                )
        })?;
        if !seen.insert(id) {
            continue;
        }
        let app = &apps[id];
        let supported = array(app, "architectures")?.contains(&arch);
        let status = string(app, "status")?;
        let format = string(app, "format")?;
        let asset = app.get("assets").and_then(|x| x.get(arch));
        let admitted = supported
            && matches!(
                status,
                "vendor-checksum-pinned" | "vendor-signed-repository-pinned"
            )
            && asset.is_some_and(|x| {
                let hash_ok = if format == "appimage" {
                    x.get("sha512")
                        .and_then(Value::as_str)
                        .is_some_and(|s| lower_hex(s, 128))
                } else {
                    x.get("sha256")
                        .and_then(Value::as_str)
                        .is_some_and(|s| lower_hex(s, 64))
                };
                let format_ok = match format {
                    "deb" => app.get("package").and_then(Value::as_str).is_some(),
                    "appimage" => {
                        app.get("entrypoint").and_then(Value::as_str).is_some()
                            && x.get("size")
                                .and_then(Value::as_integer)
                                .is_some_and(|n| n > 0)
                    }
                    "tar" => app.get("archive_root").and_then(Value::as_str).is_some(),
                    _ => false,
                };
                hash_ok
                    && format_ok
                    && x.get("url")
                        .and_then(Value::as_str)
                        .is_some_and(|url| url.starts_with("https://"))
                    && x.get("version")
                        .or_else(|| app.get("version"))
                        .and_then(Value::as_str)
                        .is_some()
                    && app.get("license").and_then(Value::as_str).is_some()
                    && (status != "vendor-signed-repository-pinned"
                        || (x
                            .get("signing_fingerprint")
                            .and_then(Value::as_str)
                            .is_some_and(|s| {
                                s.len() == 40 && s.bytes().all(|b| b.is_ascii_hexdigit())
                            })
                            && x.get("index_sha256")
                                .and_then(Value::as_str)
                                .is_some_and(|s| lower_hex(s, 64))
                            && matches!(
                                x.get("signature").and_then(Value::as_str),
                                Some("InRelease" | "detached")
                            )
                            && x.get("size")
                                .and_then(Value::as_integer)
                                .is_some_and(|n| n > 0)))
            });
        if !supported {
            blocked.push(format!("{id}: unsupported architecture {arch}"));
        } else if !admitted {
            blocked.push(format!("{id}: {status}; package admission incomplete"));
        }
        entries.push(json!({"id":id,
            "desktop_id":format!("mios-agent-apps.{id}.desktop"),
            "label":string(app,"label")?, "format":format, "vendor":string(app,"vendor")?,
            "payload_admitted":admitted,"status":status,"runtime":"canary-review-required",
            "entrypoint":app.get("entrypoint").and_then(Value::as_str)}));
    }
    Ok(
        json!({"selected":true,"architecture":arch,"base":base.map(|d|format!("{repository}@sha256:{d}")),
        "image":string(cfg,"image")?,"apps":entries,"blocked":blocked,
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
    if !image_id
        .strip_prefix("sha256:")
        .is_some_and(|h| lower_hex(h, 64))
    {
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
        "launch_flags":spec.get("launch_flags").cloned().unwrap_or(Value::Array(Vec::new())),
        "desktop_id":entry["desktop_id"],"activation":"blocked-pending-native-broker-review",
        "canary_contract":{"rootless":true,"uid":1000,"network":"none","cap_drop":"all",
          "no_new_privileges":true,"read_only_rootfs":true,"selinux":true,
          "display":"verified-private-cage-connected-fd","preserve_fds":1,"wayland_socket":3,
          "cursor":{"theme":theme,"logical_size":size},"mounts":["temporary-private-home","temporary-private-runtime","verified-cursor-assets-read-only"],
          "no_raw_host_display":true,"no_host_home":true,"no_credentials":true}}))
}

fn merged(root: &str) -> Result<Value, String> {
    mios_resolver::resolve_merged(Some(Path::new(root)), false).map_err(|e| e.to_string())
}

pub fn run(action: &AgentAppsCommand) -> Result<(), String> {
    let result = match action {
        AgentAppsCommand::Attach { root } => attach::attach(&merged(root)?)?,
        AgentAppsCommand::Detach { root } => attach::detach(&merged(root)?)?,
        AgentAppsCommand::Launch { root, app, links } => {
            let done = merged(root).and_then(|cfg| launch::launch(&cfg, app, links));
            match done {
                Ok(0) => return Ok(()),
                Ok(code) => return Err(format!("{app} ended with code {code}")),
                Err(reason) => {
                    launch::notify_failure(app, &reason);
                    return Err(reason);
                }
            }
        }
        AgentAppsCommand::Catalog { root, select, arch } => {
            let cfg = mios_resolver::resolve_merged(Some(Path::new(root)), false)
                .map_err(|e| e.to_string())?;
            catalog(&cfg, select, arch)?
        }
        AgentAppsCommand::InitRuntime { storage_config } => {
            broker::initialize_runtime(storage_config)?
        }
        AgentAppsCommand::DockCatalog {
            root,
            image_id,
            storage_config,
        } => {
            let cfg = mios_resolver::resolve_merged(Some(Path::new(root)), false)
                .map_err(|e| e.to_string())?;
            let metadata = broker::dock_metadata(storage_config, image_id)?;
            let mut catalog = dock_projection(&cfg, image_id, std::env::consts::ARCH, &metadata)?;
            broker::preserve_verified_icons(&mut catalog);
            catalog
        }
        AgentAppsCommand::Canary {
            root,
            app,
            image_id,
            storage_config,
            seccomp_profile,
            nested_parent,
        } => {
            let cfg = mios_resolver::resolve_merged(Some(Path::new(root)), false)
                .map_err(|e| e.to_string())?;
            broker::canary(
                &cfg,
                root,
                app,
                image_id,
                storage_config,
                seccomp_profile.as_deref(),
                nested_parent.as_deref(),
            )?;
            return Ok(());
        }
        AgentAppsCommand::BrokerPlan {
            root,
            app,
            image_id,
        } => {
            let cfg = mios_resolver::resolve_merged(Some(Path::new(root)), false)
                .map_err(|e| e.to_string())?;
            broker_plan(&cfg, app, image_id, std::env::consts::ARCH)?
        }
    };
    println!(
        "{}",
        serde_json::to_string_pretty(&result).map_err(|e| e.to_string())?
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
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
    fn canonical_catalog_all_architectures() {
        let v: Value = toml::from_str(include_str!("../../../../usr/share/mios/mios.toml"))
            .expect("canonical SSOT");
        let admitted = [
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
        for arch in ["amd64", "arm64"] {
            let selected = catalog(&v, &admitted.join(","), arch).expect("nine app selection");
            assert!(selected["blocked"].as_array().is_some_and(Vec::is_empty));
            assert_eq!(selected["apps"].as_array().map(Vec::len), Some(9));
            let all = catalog(&v, "all", arch).expect("all native apps");
            let blocked = all["blocked"].as_array().expect("blocked list");
            assert_eq!(blocked.len(), 2);
            assert!(blocked
                .iter()
                .any(|x| x.as_str().is_some_and(|s| s.starts_with("vibe:"))));
            assert!(blocked
                .iter()
                .any(|x| x.as_str().is_some_and(|s| s.starts_with("zcode:"))));
        }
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
    }
}
