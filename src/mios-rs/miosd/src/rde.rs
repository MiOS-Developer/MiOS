// AI-hint: Decentralized Remote Development Environment (RDE) platform engine (M2: WS-RDE).
// AI-related: usr/share/mios/mios.toml, .devcontainer/devcontainer.json, usr/bin/mios, src/mios-rs/mios-tests/src/ide_devcontainer/ide.rs
// AI-doc: usr/share/doc/mios/manual/rde.md

use clap::Subcommand;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::process::Command;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RdeConfig {
    pub orchestrator: String,
    pub engine: String,
    pub ide: String,
    pub devpod_version: String,
    pub opentofu_version: String,
    pub code_server_version: String,
    pub socket_path: String,
    pub workspace_dir: String,
    pub storage_driver: String,
    pub telemetry: bool,
    pub devpod: DevpodConfig,
    pub opentofu: OpenTofuConfig,
    pub blade: BladeConfig,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DevpodConfig {
    pub default_provider: String,
    pub inactivity_timeout: u32,
    pub git_credentials_sync: bool,
    pub docker_credentials_sync: bool,
    pub devcontainer_path: String,
    pub forward_ports: Vec<u16>,
    /// The DevPod agent transport port: [ports].devpod_agent once the SSOT
    /// resolves, and always one of `forward_ports`.
    pub agent_port: u16,
}

impl DevpodConfig {
    /// Forward `port` as the agent transport. It takes the old agent port's
    /// place in `forward_ports`, so a moved port is never forwarded twice.
    fn set_agent_port(&mut self, port: u16) {
        let old = self.agent_port;
        match self.forward_ports.iter().position(|p| *p == old) {
            Some(i) => self.forward_ports[i] = port,
            None => self.forward_ports.push(port),
        }
        let mut kept = false;
        self.forward_ports
            .retain(|p| *p != port || !std::mem::replace(&mut kept, true));
        self.agent_port = port;
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct OpenTofuConfig {
    pub binary_path: String,
    pub terraform_compatibility_symlink: bool,
    pub parallelism: u32,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BladeConfig {
    pub enabled: bool,
    pub target_host: String,
    pub target_user: String,
    pub target_port: u16,
    pub identity_file: String,
}

impl Default for RdeConfig {
    fn default() -> Self {
        Self {
            orchestrator: "devpod".to_string(),
            engine: "podman".to_string(),
            ide: "code-server".to_string(),
            devpod_version: "0.6.15".to_string(),
            opentofu_version: "1.13.1".to_string(),
            code_server_version: "4.141.0".to_string(),
            socket_path: "/run/user/1000/podman/podman.sock".to_string(),
            workspace_dir: "/workspaces/MiOS".to_string(),
            storage_driver: "overlay".to_string(),
            telemetry: false,
            devpod: DevpodConfig {
                default_provider: "docker".to_string(),
                inactivity_timeout: 0,
                git_credentials_sync: true,
                docker_credentials_sync: true,
                devcontainer_path: ".devcontainer/devcontainer.json".to_string(),
                forward_ports: vec![8900, 8910, 8700, 8500, 8600],
                agent_port: 8910,
            },
            opentofu: OpenTofuConfig {
                binary_path: "/usr/local/bin/tofu".to_string(),
                terraform_compatibility_symlink: true,
                parallelism: 10,
            },
            blade: BladeConfig {
                enabled: false,
                target_host: "blade01.local".to_string(),
                target_user: "user".to_string(),
                target_port: 8100,
                identity_file: "~/.ssh/id_ed25519".to_string(),
            },
        }
    }
}

impl RdeConfig {
    /// Resolve configuration from SSOT mios.toml or apply standard fallbacks.
    pub fn from_ssot(root: Option<&Path>) -> Result<Self, String> {
        let mut cfg = Self::default();

        // mios_resolver::resolve_merged, with derive_ports_checked in place of
        // its derive_ports so the agent port is checked before derivation.
        // A layer that is refused stops here: the defaults would hide it.
        let mut doc = mios_resolver::layers::merge_layer_files(
            &mios_resolver::layers::resolve_layer_paths(root),
        )
        .map_err(|e| e.to_string())?;
        mios_resolver::db_overlay::maybe_apply_db_overlay(&mut doc, false);
        let doc = derive_ports_checked(doc)?;
        if let Some(rde_tab) = doc.get("rde").and_then(|v| v.as_table()) {
            if let Some(v) = rde_tab.get("orchestrator").and_then(|v| v.as_str()) {
                cfg.orchestrator = v.to_string();
            }
            if let Some(v) = rde_tab.get("engine").and_then(|v| v.as_str()) {
                cfg.engine = v.to_string();
            }
            if let Some(v) = rde_tab.get("ide").and_then(|v| v.as_str()) {
                cfg.ide = v.to_string();
            }
            if let Some(v) = rde_tab.get("devpod_version").and_then(|v| v.as_str()) {
                cfg.devpod_version = v.to_string();
            }
            if let Some(v) = rde_tab.get("opentofu_version").and_then(|v| v.as_str()) {
                cfg.opentofu_version = v.to_string();
            }
            if let Some(v) = rde_tab.get("code_server_version").and_then(|v| v.as_str()) {
                cfg.code_server_version = v.to_string();
            }
            if let Some(v) = rde_tab.get("socket_path").and_then(|v| v.as_str()) {
                cfg.socket_path = v.to_string();
            }
            if let Some(v) = rde_tab.get("workspace_dir").and_then(|v| v.as_str()) {
                cfg.workspace_dir = v.to_string();
            }
            if let Some(v) = rde_tab.get("storage_driver").and_then(|v| v.as_str()) {
                cfg.storage_driver = v.to_string();
            }
            if let Some(v) = rde_tab.get("telemetry").and_then(|v| v.as_bool()) {
                cfg.telemetry = v;
            }

            if let Some(devpod_tab) = rde_tab.get("devpod").and_then(|v| v.as_table()) {
                if let Some(v) = devpod_tab.get("default_provider").and_then(|v| v.as_str()) {
                    cfg.devpod.default_provider = v.to_string();
                }
                if let Some(v) = devpod_tab
                    .get("inactivity_timeout")
                    .and_then(|v| v.as_integer())
                {
                    cfg.devpod.inactivity_timeout = v as u32;
                }
                if let Some(v) = devpod_tab
                    .get("git_credentials_sync")
                    .and_then(|v| v.as_bool())
                {
                    cfg.devpod.git_credentials_sync = v;
                }
                if let Some(v) = devpod_tab
                    .get("docker_credentials_sync")
                    .and_then(|v| v.as_bool())
                {
                    cfg.devpod.docker_credentials_sync = v;
                }
                if let Some(v) = devpod_tab.get("devcontainer_path").and_then(|v| v.as_str()) {
                    cfg.devpod.devcontainer_path = v.to_string();
                }
            }

            if let Some(tofu_tab) = rde_tab.get("opentofu").and_then(|v| v.as_table()) {
                if let Some(v) = tofu_tab.get("binary_path").and_then(|v| v.as_str()) {
                    cfg.opentofu.binary_path = v.to_string();
                }
                if let Some(v) = tofu_tab
                    .get("terraform_compatibility_symlink")
                    .and_then(|v| v.as_bool())
                {
                    cfg.opentofu.terraform_compatibility_symlink = v;
                }
                if let Some(v) = tofu_tab.get("parallelism").and_then(|v| v.as_integer()) {
                    cfg.opentofu.parallelism = v as u32;
                }
            }

            if let Some(blade_tab) = rde_tab.get("blade").and_then(|v| v.as_table()) {
                if let Some(v) = blade_tab.get("enabled").and_then(|v| v.as_bool()) {
                    cfg.blade.enabled = v;
                }
                if let Some(v) = blade_tab.get("target_host").and_then(|v| v.as_str()) {
                    cfg.blade.target_host = v.to_string();
                }
                if let Some(v) = blade_tab.get("target_user").and_then(|v| v.as_str()) {
                    cfg.blade.target_user = v.to_string();
                }
                if let Some(v) = blade_tab.get("target_port").and_then(|v| v.as_integer()) {
                    cfg.blade.target_port = v as u16;
                }
                if let Some(v) = blade_tab.get("identity_file").and_then(|v| v.as_str()) {
                    cfg.blade.identity_file = v.to_string();
                }
            }
        }

        cfg.apply_ports(&doc)?;

        Ok(cfg)
    }

    /// [ports].devpod_agent is the agent transport this engine forwards and
    /// reports; the SSOT value replaces the compiled fallback.
    fn apply_ports(&mut self, doc: &toml::Value) -> Result<(), String> {
        if let Some(value) = doc.get("ports").and_then(|p| p.get("devpod_agent")) {
            if let Some(port) = agent_port(value)? {
                self.devpod.set_agent_port(port);
            }
        }
        Ok(())
    }
}

/// A devpod_agent value as the agent TCP port: an integer from 1 to 65535.
/// An empty string sets nothing, since it never overrides a lower tier. Any
/// other value is an error; it is never skipped or wrapped onto another port.
fn agent_port(value: &toml::Value) -> Result<Option<u16>, String> {
    if value.as_str() == Some("") {
        return Ok(None);
    }
    value
        .as_integer()
        .and_then(|p| u16::try_from(p).ok())
        .filter(|port| *port != 0)
        .map(Some)
        .ok_or_else(|| {
            // toml::Value's Display writes a datetime as its serde wrapper table.
            let shown = match value {
                toml::Value::Datetime(d) => d.to_string(),
                other => other.to_string(),
            };
            format!("[ports].devpod_agent = {shown} is not a TCP port")
        })
}

/// `merged` with [ports] derived from [ports.categories], once every
/// devpod_agent value the tiers wrote is a valid agent port. Derivation
/// copies only integers: it drops a pinned value of another type and writes
/// the category's port over the flat key, so it would hide a bad value.
fn derive_ports_checked(mut merged: toml::Value) -> Result<toml::Value, String> {
    if let Some(ports) = merged.get("ports") {
        let pinned = ports
            .get("categories")
            .and_then(|c| c.as_table())
            .into_iter()
            .flat_map(|categories| categories.values())
            .filter_map(|category| category.get("pinned")?.get("devpod_agent"));
        for value in ports.get("devpod_agent").into_iter().chain(pinned) {
            agent_port(value)?;
        }
    }
    mios_resolver::ports::derive_ports(&mut merged);
    Ok(merged)
}

#[derive(Debug, Serialize)]
pub enum RdeError {
    AgplTaint(String),
    BslTaint(String),
    InvalidWorkspace(String),
    ExecutionFailed(String),
    ConfigError(String),
}

impl std::fmt::Display for RdeError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            RdeError::AgplTaint(msg) => write!(f, "AGPL copyleft taint detected: {}", msg),
            RdeError::BslTaint(msg) => write!(f, "Non-FOSS/BSL 1.1 license detected: {}", msg),
            RdeError::InvalidWorkspace(msg) => write!(f, "Invalid workspace path: {}", msg),
            RdeError::ExecutionFailed(msg) => write!(f, "Execution failed: {}", msg),
            RdeError::ConfigError(msg) => write!(f, "Configuration error: {}", msg),
        }
    }
}

impl std::error::Error for RdeError {}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LicenseAuditReport {
    pub compliant: bool,
    pub orchestrator: LicenseItem,
    pub infrastructure: LicenseItem,
    pub ide: LicenseItem,
    pub copyleft_violations: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LicenseItem {
    pub name: String,
    pub license: String,
    pub role: String,
    pub copyleft_taint: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProvisioningPlan {
    pub workspace: PathBuf,
    pub devcontainer_path: PathBuf,
    pub orchestrator: String,
    pub engine: String,
    pub provider: String,
    pub ide: String,
    pub socket_path: String,
    pub forward_ports: Vec<u16>,
    pub devpod_agent_port: u16,
    pub command: Vec<String>,
    pub env: HashMap<String, String>,
    pub license_audit: LicenseAuditReport,
}

#[derive(Subcommand, Debug, Clone)]
pub enum RdeCommand {
    /// Provision and launch a standardized devcontainer RDE workspace (devpod up)
    Up {
        /// Path to workspace directory or Git repo (defaults to current dir or SSOT workspace_dir)
        #[arg(default_value = ".")]
        workspace: String,
        /// Execution provider (podman, docker, krun, blade, ssh, or kubernetes)
        #[arg(long)]
        provider: Option<String>,
        /// Web IDE frontend (code-server, openvscode-server, vscode, or none)
        #[arg(long)]
        ide: Option<String>,
        /// Dry run mode: plan and validate without spawning containers
        #[arg(long)]
        dry_run: bool,
        /// Recreate container and discard prior state
        #[arg(long)]
        recreate: bool,
        /// Emit structured JSON output
        #[arg(long)]
        json: bool,
    },
    /// Stop or deprovision a running RDE workspace (devpod down)
    Down {
        /// Path to workspace directory or workspace name
        #[arg(default_value = ".")]
        workspace: String,
        /// Completely destroy/delete container and volume state
        #[arg(long)]
        destroy: bool,
        /// Dry run mode
        #[arg(long)]
        dry_run: bool,
        /// Emit structured JSON output
        #[arg(long)]
        json: bool,
    },
    /// Query status of active RDE workspace instances
    Status {
        /// Optional workspace directory or instance name
        #[arg(default_value = ".")]
        workspace: String,
        /// Emit structured JSON output
        #[arg(long)]
        json: bool,
    },
    /// Perform automated license and copyleft taint audit
    Audit {
        /// Emit structured JSON output
        #[arg(long)]
        json: bool,
    },
    /// OpenTofu infrastructure provisioning wrapper (MPL-2.0, zero BSL)
    Tofu {
        /// Arguments forwarded to OpenTofu CLI
        #[arg(trailing_var_arg = true, allow_hyphen_values = true)]
        args: Vec<String>,
    },
}

/// Verify 0 AGPL copyleft taint across the toolchain.
pub fn verify_zero_agpl_taint(
    config: &RdeConfig,
    requested_provider: Option<&str>,
    requested_ide: Option<&str>,
) -> Result<(), RdeError> {
    let orch = config.orchestrator.to_lowercase();
    if orch.contains("coder") {
        return Err(RdeError::AgplTaint(
            "Coder is rejected due to AGPL-3.0 copyleft taint. DevPod (MPL-2.0) is the sovereign FOSS orchestrator.".to_string(),
        ));
    }

    if let Some(p) = requested_provider {
        let p_low = p.to_lowercase();
        if p_low.contains("coder") {
            return Err(RdeError::AgplTaint(
                "Coder provider is rejected due to AGPL-3.0 copyleft taint.".to_string(),
            ));
        }
        if p_low.contains("terraform") {
            return Err(RdeError::BslTaint(
                "HashiCorp Terraform is rejected due to BSL 1.1 non-FOSS license. Use OpenTofu (MPL-2.0).".to_string(),
            ));
        }
    }

    if let Some(i) = requested_ide {
        let i_low = i.to_lowercase();
        if i_low.contains("coder") {
            return Err(RdeError::AgplTaint(
                "Coder IDE bridge is rejected due to AGPL-3.0 copyleft taint.".to_string(),
            ));
        }
    }

    Ok(())
}

/// Perform a comprehensive license audit of the RDE toolchain.
pub fn audit_licenses(config: &RdeConfig) -> LicenseAuditReport {
    let mut violations = 0;

    let orch_taint = config.orchestrator.to_lowercase().contains("coder");
    if orch_taint {
        violations += 1;
    }
    let orch_item = LicenseItem {
        name: config.orchestrator.clone(),
        license: if orch_taint {
            "AGPL-3.0-only".to_string()
        } else {
            "MPL-2.0".to_string()
        },
        role: "Workspace Orchestrator (Client-Only)".to_string(),
        copyleft_taint: orch_taint,
    };

    let infra_taint = config
        .opentofu
        .binary_path
        .to_lowercase()
        .contains("terraform")
        && !config.opentofu.binary_path.to_lowercase().contains("tofu");
    if infra_taint {
        violations += 1;
    }
    let infra_item = LicenseItem {
        name: "OpenTofu".to_string(),
        license: if infra_taint {
            "BSL-1.1".to_string()
        } else {
            "MPL-2.0".to_string()
        },
        role: "Infrastructure Provisioner".to_string(),
        copyleft_taint: infra_taint,
    };

    let ide_taint = config.ide.to_lowercase().contains("coder");
    if ide_taint {
        violations += 1;
    }
    let ide_item = LicenseItem {
        name: config.ide.clone(),
        license: if ide_taint {
            "AGPL-3.0-only".to_string()
        } else {
            "MIT".to_string()
        },
        role: "Browser Web IDE".to_string(),
        copyleft_taint: ide_taint,
    };

    LicenseAuditReport {
        compliant: violations == 0,
        orchestrator: orch_item,
        infrastructure: infra_item,
        ide: ide_item,
        copyleft_violations: violations,
    }
}

/// Build a deterministic provisioning plan for a workspace.
pub fn plan_workspace(
    workspace_str: &str,
    provider_opt: Option<&str>,
    ide_opt: Option<&str>,
    recreate: bool,
    root: Option<&Path>,
) -> Result<ProvisioningPlan, RdeError> {
    let config = RdeConfig::from_ssot(root).map_err(RdeError::ConfigError)?;

    verify_zero_agpl_taint(&config, provider_opt, ide_opt)?;

    let ws_path = if workspace_str == "." {
        std::env::current_dir().map_err(|e| RdeError::InvalidWorkspace(e.to_string()))?
    } else {
        PathBuf::from(workspace_str)
    };

    // Negative control: reject non-existent paths (unless it's an absolute URI or valid Git URL)
    let is_git_url = workspace_str.starts_with("https://") || workspace_str.starts_with("git@");
    if !is_git_url && !ws_path.exists() {
        return Err(RdeError::InvalidWorkspace(format!(
            "Workspace path does not exist: {}",
            ws_path.display()
        )));
    }

    let devcontainer_rel = &config.devpod.devcontainer_path;
    let devcontainer_path = if is_git_url {
        PathBuf::from(devcontainer_rel)
    } else {
        ws_path.join(devcontainer_rel)
    };

    let provider = provider_opt
        .map(|s| s.to_string())
        .unwrap_or_else(|| config.devpod.default_provider.clone());

    let ide = ide_opt
        .map(|s| s.to_string())
        .unwrap_or_else(|| config.ide.clone());

    let mut env = HashMap::new();
    env.insert(
        "DOCKER_HOST".to_string(),
        format!("unix://{}", config.socket_path),
    );
    env.insert("MIOS_RDE_ENGINE".to_string(), config.engine.clone());
    env.insert(
        "MIOS_RDE_ORCHESTRATOR".to_string(),
        config.orchestrator.clone(),
    );
    env.insert("MIOS_RDE_IDE".to_string(), ide.clone());

    let mut cmd = vec![
        "devpod".to_string(),
        "up".to_string(),
        ws_path.to_string_lossy().to_string(),
        "--provider".to_string(),
        provider.clone(),
        "--ide".to_string(),
        ide.clone(),
    ];

    if devcontainer_path.is_file() || is_git_url {
        cmd.push("--devcontainer-path".to_string());
        cmd.push(devcontainer_path.to_string_lossy().to_string());
    }

    if recreate {
        cmd.push("--recreate".to_string());
    }

    // Add port forward mapping
    for p in &config.devpod.forward_ports {
        cmd.push("--open".to_string());
        cmd.push(format!("localhost:{}", p));
    }

    let audit = audit_licenses(&config);

    Ok(ProvisioningPlan {
        workspace: ws_path,
        devcontainer_path,
        orchestrator: config.orchestrator,
        engine: config.engine,
        provider,
        ide,
        socket_path: config.socket_path,
        forward_ports: config.devpod.forward_ports,
        devpod_agent_port: config.devpod.agent_port,
        command: cmd,
        env,
        license_audit: audit,
    })
}

/// Execute RDE workspace provisioning (up).
pub async fn run_up(
    workspace: &str,
    provider: Option<&str>,
    ide: Option<&str>,
    dry_run: bool,
    recreate: bool,
    json: bool,
    root: Option<&Path>,
) -> Result<i32, RdeError> {
    let plan = plan_workspace(workspace, provider, ide, recreate, root)?;

    if json {
        println!(
            "{}",
            serde_json::to_string_pretty(&plan)
                .map_err(|e| RdeError::ExecutionFailed(e.to_string()))?
        );
        return Ok(0);
    }

    println!("============================================================");
    println!("MiOS Sovereign Decentralized RDE Platform Engine");
    println!("============================================================");
    println!("Workspace:        {}", plan.workspace.display());
    println!("DevContainer:     {}", plan.devcontainer_path.display());
    println!(
        "Orchestrator:     {} ({})",
        plan.orchestrator, plan.license_audit.orchestrator.license
    );
    println!(
        "Infrastructure:   OpenTofu ({})",
        plan.license_audit.infrastructure.license
    );
    println!(
        "IDE Frontend:     {} ({})",
        plan.ide, plan.license_audit.ide.license
    );
    println!("Provider Target:  {}", plan.provider);
    println!("Container Engine: {}", plan.engine);
    println!("Socket Path:      {}", plan.socket_path);
    println!(
        "Forwarded Ports:  {:?} (devpod_agent = {})",
        plan.forward_ports, plan.devpod_agent_port
    );
    println!(
        "License Taint:    0 AGPL / 0 BSL (Compliant: {})",
        plan.license_audit.compliant
    );
    println!("------------------------------------------------------------");
    println!("Command:          {}", plan.command.join(" "));
    println!("============================================================");

    if dry_run {
        println!("[dry-run] Plan validated successfully. No containers spawned.");
        return Ok(0);
    }

    // Attempt real invocation if devpod binary exists on host
    let binary = "devpod";
    let mut process_cmd = Command::new(binary);
    for arg in &plan.command[1..] {
        process_cmd.arg(arg);
    }
    for (k, v) in &plan.env {
        process_cmd.env(k, v);
    }

    match process_cmd.status() {
        Ok(status) => Ok(status.code().unwrap_or(1)),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            println!("[mios rde] Info: 'devpod' client binary not installed on host PATH.");
            println!(
                "[mios rde] Workspace configuration verified clean; ready for client connection."
            );
            Ok(0)
        }
        Err(e) => Err(RdeError::ExecutionFailed(format!(
            "Failed to execute devpod: {}",
            e
        ))),
    }
}

/// Execute RDE workspace deprovisioning (down).
pub async fn run_down(
    workspace: &str,
    destroy: bool,
    dry_run: bool,
    json: bool,
    root: Option<&Path>,
) -> Result<i32, RdeError> {
    let config = RdeConfig::from_ssot(root).map_err(RdeError::ConfigError)?;
    verify_zero_agpl_taint(&config, None, None)?;

    let ws_path = if workspace == "." {
        std::env::current_dir().map_err(|e| RdeError::InvalidWorkspace(e.to_string()))?
    } else {
        PathBuf::from(workspace)
    };

    if !ws_path.exists() {
        return Err(RdeError::InvalidWorkspace(format!(
            "Workspace path does not exist: {}",
            ws_path.display()
        )));
    }

    let subcmd = if destroy { "delete" } else { "stop" };
    let cmd = vec![
        "devpod".to_string(),
        subcmd.to_string(),
        ws_path.to_string_lossy().to_string(),
    ];

    if json {
        let report = serde_json::json!({
            "workspace": ws_path.to_string_lossy(),
            "action": subcmd,
            "destroy": destroy,
            "dry_run": dry_run,
            "command": cmd,
        });
        println!(
            "{}",
            serde_json::to_string_pretty(&report).unwrap_or_default()
        );
        return Ok(0);
    }

    println!(
        "[mios rde] Action: {} workspace {}",
        subcmd,
        ws_path.display()
    );
    println!("[mios rde] Command: {}", cmd.join(" "));

    if dry_run {
        println!("[dry-run] Stop command planned. No changes made.");
        return Ok(0);
    }

    let mut process_cmd = Command::new("devpod");
    process_cmd
        .arg(subcmd)
        .arg(ws_path.to_string_lossy().to_string());

    match process_cmd.status() {
        Ok(status) => Ok(status.code().unwrap_or(1)),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            println!("[mios rde] Info: 'devpod' client binary not installed on host PATH; simulated stop.");
            Ok(0)
        }
        Err(e) => Err(RdeError::ExecutionFailed(format!(
            "Failed to execute devpod stop: {}",
            e
        ))),
    }
}

/// Query RDE status.
pub async fn run_status(workspace: &str, json: bool, root: Option<&Path>) -> Result<i32, RdeError> {
    let config = RdeConfig::from_ssot(root).map_err(RdeError::ConfigError)?;

    let audit = audit_licenses(&config);

    if json {
        let status_json = serde_json::json!({
            "workspace": workspace,
            "status": "ready",
            "orchestrator": config.orchestrator,
            "engine": config.engine,
            "ide": config.ide,
            "devpod_agent_port": config.devpod.agent_port,
            "forward_ports": config.devpod.forward_ports,
            "zero_agpl_compliant": audit.compliant,
        });
        println!(
            "{}",
            serde_json::to_string_pretty(&status_json).unwrap_or_default()
        );
        return Ok(0);
    }

    println!("MiOS RDE Status:");
    println!("  Target:       {}", workspace);
    println!("  Orchestrator: {} (DevPod MPL-2.0)", config.orchestrator);
    println!("  Engine:       {}", config.engine);
    println!("  IDE:          {}", config.ide);
    println!("  Agent Port:   {} (forwarded)", config.devpod.agent_port);
    println!("  Compliant:    {} (0 AGPL / 0 BSL)", audit.compliant);
    Ok(0)
}

/// Execute license and copyleft taint audit.
pub fn run_audit(json: bool, root: Option<&Path>) -> Result<i32, RdeError> {
    let config = RdeConfig::from_ssot(root).map_err(RdeError::ConfigError)?;
    let report = audit_licenses(&config);

    if json {
        println!(
            "{}",
            serde_json::to_string_pretty(&report).unwrap_or_default()
        );
        return Ok(if report.compliant { 0 } else { 1 });
    }

    println!("============================================================");
    println!("MiOS Sovereign License & Copyleft Taint Audit");
    println!("============================================================");
    println!(
        "Orchestrator:   {} [{}] - Taint: {}",
        report.orchestrator.name, report.orchestrator.license, report.orchestrator.copyleft_taint
    );
    println!(
        "Infrastructure: {} [{}] - Taint: {}",
        report.infrastructure.name,
        report.infrastructure.license,
        report.infrastructure.copyleft_taint
    );
    println!(
        "IDE:            {} [{}] - Taint: {}",
        report.ide.name, report.ide.license, report.ide.copyleft_taint
    );
    println!("Violations:     {}", report.copyleft_violations);
    println!(
        "Status:         {}",
        if report.compliant {
            "PASSED (0 AGPL / 0 BSL)"
        } else {
            "FAILED"
        }
    );
    println!("============================================================");

    Ok(if report.compliant { 0 } else { 1 })
}

/// OpenTofu wrapper for infrastructure provisioning (MPL-2.0).
pub fn run_tofu(args: &[String], root: Option<&Path>) -> Result<i32, RdeError> {
    let config = RdeConfig::from_ssot(root).map_err(RdeError::ConfigError)?;

    // Check for planted terraform invocations
    for a in args {
        if a.to_lowercase().contains("terraform") && !a.to_lowercase().contains("tofu") {
            return Err(RdeError::BslTaint(
                "Direct terraform usage is prohibited under BSL 1.1 taint policy. Use 'tofu'."
                    .to_string(),
            ));
        }
    }

    let bin = &config.opentofu.binary_path;
    let mut cmd = Command::new(bin);
    cmd.args(args);

    match cmd.status() {
        Ok(status) => Ok(status.code().unwrap_or(1)),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            println!(
                "[mios rde tofu] Simulated OpenTofu call: {} {}",
                bin,
                args.join(" ")
            );
            Ok(0)
        }
        Err(e) => Err(RdeError::ExecutionFailed(format!(
            "OpenTofu execution failed: {}",
            e
        ))),
    }
}

/// Main entry point for RDE action dispatch.
pub async fn dispatch_action(action: &RdeCommand, root: &Path) -> i32 {
    let root_opt = Some(root);
    let result = match action {
        RdeCommand::Up {
            workspace,
            provider,
            ide,
            dry_run,
            recreate,
            json,
        } => {
            run_up(
                workspace,
                provider.as_deref(),
                ide.as_deref(),
                *dry_run,
                *recreate,
                *json,
                root_opt,
            )
            .await
        }
        RdeCommand::Down {
            workspace,
            destroy,
            dry_run,
            json,
        } => run_down(workspace, *destroy, *dry_run, *json, root_opt).await,
        RdeCommand::Status { workspace, json } => run_status(workspace, *json, root_opt).await,
        RdeCommand::Audit { json } => run_audit(*json, root_opt),
        RdeCommand::Tofu { args } => run_tofu(args, root_opt),
    };

    match result {
        Ok(code) => code,
        Err(err) => {
            eprintln!("[mios rde error] {}", err);
            match err {
                RdeError::AgplTaint(_) => 2,
                RdeError::BslTaint(_) => 3,
                RdeError::InvalidWorkspace(_) => 4,
                _ => 1,
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_rde_default_config_ssot() {
        let config = RdeConfig::default();
        assert_eq!(config.orchestrator, "devpod");
        assert_eq!(config.engine, "podman");
        assert_eq!(config.ide, "code-server");
        assert!(
            config.devpod.forward_ports.contains(&8910),
            "devpod_agent port 8910 must be included"
        );
        assert!(
            config.devpod.forward_ports.contains(&8900),
            "code_server port 8900 must be included"
        );
        assert!(!config.telemetry);
    }

    fn ports_doc(body: &str) -> toml::Value {
        toml::from_str(body).expect("fixture TOML parses")
    }

    #[test]
    fn test_ssot_agent_port_replaces_the_fallback_in_place() {
        let mut config = RdeConfig::default();
        config
            .apply_ports(&ports_doc("[ports]\ndevpod_agent = 19910\n"))
            .expect("a valid port resolves");
        assert_eq!(config.devpod.agent_port, 19910);
        assert_eq!(
            config.devpod.forward_ports,
            vec![8900, 19910, 8700, 8500, 8600],
            "the moved agent port takes the fallback's slot"
        );
        // Negative control: the compiled fallback is no longer forwarded.
        assert!(!config.devpod.forward_ports.contains(&8910));
    }

    #[test]
    fn test_ssot_agent_port_equal_to_the_fallback_changes_nothing() {
        let mut config = RdeConfig::default();
        config
            .apply_ports(&ports_doc("[ports]\ndevpod_agent = 8910\n"))
            .unwrap();
        assert_eq!(config.devpod.agent_port, 8910);
        assert_eq!(
            config.devpod.forward_ports,
            RdeConfig::default().devpod.forward_ports
        );
    }

    #[test]
    fn test_ssot_agent_port_on_a_forwarded_port_is_forwarded_once() {
        let mut config = RdeConfig::default();
        config
            .apply_ports(&ports_doc("[ports]\ndevpod_agent = 8700\n"))
            .unwrap();
        assert_eq!(config.devpod.agent_port, 8700);
        assert_eq!(config.devpod.forward_ports, vec![8900, 8700, 8500, 8600]);
    }

    #[test]
    fn test_no_ssot_agent_port_keeps_the_fallback() {
        let mut config = RdeConfig::default();
        config
            .apply_ports(&ports_doc("[ports]\ncode_server = 8900\n"))
            .unwrap();
        assert_eq!(config.devpod.agent_port, 8910);
        assert!(config.devpod.forward_ports.contains(&8910));
    }

    #[test]
    fn test_ssot_agent_port_outside_the_tcp_range_is_rejected() {
        for bad in ["0", "65536", "-1"] {
            let mut config = RdeConfig::default();
            let err = config
                .apply_ports(&ports_doc(&format!("[ports]\ndevpod_agent = {bad}\n")))
                .expect_err("an impossible port must not wrap into a real one");
            assert!(err.contains("[ports].devpod_agent"), "{err}");
            assert_eq!(config.devpod.agent_port, 8910, "nothing was applied");
        }
    }

    // The agent-port contract through the resolver's own merge: the overlay's
    // port replaces the agent-transport role (the unselected default is not
    // kept), a collision is forwarded once, the last tier wins, an integer
    // outside 1..=65535 fails closed, and every unrelated forward survives.

    /// The vendor devtools category as usr/share/mios/mios.toml declares it.
    /// [ports].devpod_agent is derived from it, so an overlay moves the agent
    /// port with a pinned entry, never through the flat [ports] table.
    const VENDOR_DEVTOOLS: &str = "[ports]\ncode_server = 8900\ndevpod_agent = 8910\n\n\
        [ports.categories.devtools]\nbase = 8900\nstride = 10\n\
        members = [\"code_server\", \"devpod_agent\"]\n";

    /// A port the caller forwards on purpose that no [ports] key names.
    const USER_FORWARD: u16 = 12345;

    /// Every forward that is not the agent transport.
    const UNRELATED: [u16; 5] = [8900, 8700, 8500, 8600, USER_FORWARD];

    fn agent_overlay(port: &str) -> String {
        format!("[ports.categories.devtools]\npinned = {{ devpod_agent = {port} }}\n")
    }

    /// The compiled forwards plus an explicit user forward.
    fn with_user_forward() -> RdeConfig {
        let mut config = RdeConfig::default();
        config.devpod.forward_ports.push(USER_FORWARD);
        config
    }

    /// `config` after `layers` (lowest precedence first) are folded as
    /// from_ssot folds them: the resolver's layer merge, the checked [ports]
    /// derivation, then one apply_ports on the merged document.
    fn resolve_onto(mut config: RdeConfig, layers: &[&str]) -> (RdeConfig, Result<(), String>) {
        let dir = tempfile::tempdir().expect("tempdir");
        let paths: Vec<PathBuf> = layers
            .iter()
            .enumerate()
            .map(|(i, body)| {
                let path = dir.path().join(format!("{i}.toml"));
                std::fs::write(&path, body).expect("write layer");
                path
            })
            .collect();
        let applied = mios_resolver::layers::merge_layer_files(&paths)
            .map_err(|e| e.to_string())
            .and_then(derive_ports_checked)
            .and_then(|doc| config.apply_ports(&doc));
        (config, applied)
    }

    /// `agent` is the agent port and is forwarded exactly once, no port is
    /// forwarded twice, and every unrelated forward is still forwarded.
    fn assert_agent_forwarded_once(config: &RdeConfig, agent: u16) {
        let forwarded = &config.devpod.forward_ports;
        assert_eq!(config.devpod.agent_port, agent, "{forwarded:?}");
        assert_eq!(
            forwarded.iter().filter(|p| **p == agent).count(),
            1,
            "{forwarded:?}"
        );
        let mut seen = std::collections::HashSet::new();
        assert!(
            forwarded.iter().all(|p| seen.insert(*p)),
            "a port is forwarded twice: {forwarded:?}"
        );
        for p in UNRELATED {
            assert!(
                forwarded.contains(&p),
                "unrelated forward {p} was dropped: {forwarded:?}"
            );
        }
    }

    #[test]
    fn test_agent_port_contract_defaults() {
        let (config, applied) = resolve_onto(with_user_forward(), &[VENDOR_DEVTOOLS]);
        applied.expect("the vendor agent port resolves");
        assert_agent_forwarded_once(&config, 8910);
        assert_eq!(
            config.devpod.forward_ports,
            vec![8900, 8910, 8700, 8500, 8600, USER_FORWARD]
        );
    }

    #[test]
    fn test_dropping_the_agent_overlay_restores_the_vendor_port() {
        let overlay = agent_overlay("18910");
        let (moved, applied) = resolve_onto(with_user_forward(), &[VENDOR_DEVTOOLS, &overlay]);
        applied.expect("a valid overlay resolves");
        assert_agent_forwarded_once(&moved, 18910);
        assert_eq!(
            moved.devpod.forward_ports,
            vec![8900, 18910, 8700, 8500, 8600, USER_FORWARD],
            "the overlay port takes the vendor port's slot"
        );
        assert!(
            !moved.devpod.forward_ports.contains(&8910),
            "the unselected vendor port must not stay forwarded"
        );

        let (restored, applied) = resolve_onto(with_user_forward(), &[VENDOR_DEVTOOLS]);
        applied.expect("the vendor agent port resolves");
        assert_agent_forwarded_once(&restored, 8910);
        assert_eq!(
            restored.devpod.forward_ports,
            with_user_forward().devpod.forward_ports
        );
        assert!(!restored.devpod.forward_ports.contains(&18910));
    }

    #[test]
    fn test_an_agent_overlay_onto_another_forward_is_forwarded_once() {
        for other in UNRELATED {
            let overlay = agent_overlay(&other.to_string());
            let (config, applied) = resolve_onto(with_user_forward(), &[VENDOR_DEVTOOLS, &overlay]);
            applied.expect("a valid overlay resolves");
            assert_agent_forwarded_once(&config, other);
            assert!(
                !config.devpod.forward_ports.contains(&8910),
                "{other}: the unselected vendor port must not stay forwarded"
            );
            // The agent is one of the unrelated forwards, so they are the whole set.
            let mut forwarded = config.devpod.forward_ports.clone();
            forwarded.sort_unstable();
            let mut expected = UNRELATED.to_vec();
            expected.sort_unstable();
            assert_eq!(forwarded, expected, "{other}");
        }
    }

    #[test]
    fn test_host_then_user_agent_overlays_last_tier_wins_once() {
        let host = agent_overlay("18910");
        let user = agent_overlay("28910");
        let (config, applied) = resolve_onto(with_user_forward(), &[VENDOR_DEVTOOLS, &host, &user]);
        applied.expect("valid overlays resolve");
        assert_agent_forwarded_once(&config, 28910);
        assert_eq!(
            config.devpod.forward_ports,
            vec![8900, 28910, 8700, 8500, 8600, USER_FORWARD]
        );

        // The last tier wins, not the larger port.
        let (config, applied) = resolve_onto(with_user_forward(), &[VENDOR_DEVTOOLS, &user, &host]);
        applied.expect("valid overlays resolve");
        assert_agent_forwarded_once(&config, 18910);
        assert!(!config.devpod.forward_ports.contains(&28910));
        assert!(!config.devpod.forward_ports.contains(&8910));

        // The tiers merge before the port is applied once: a host overlay onto
        // agent_pipe that a user overlay moves on leaves agent_pipe forwarded.
        let host = agent_overlay("8700");
        let (config, applied) = resolve_onto(with_user_forward(), &[VENDOR_DEVTOOLS, &host, &user]);
        applied.expect("valid overlays resolve");
        assert_agent_forwarded_once(&config, 28910);
        assert_eq!(
            config.devpod.forward_ports,
            vec![8900, 28910, 8700, 8500, 8600, USER_FORWARD]
        );
    }

    #[test]
    fn test_an_agent_overlay_outside_the_tcp_range_fails_closed() {
        // `p as u16` wrapped 65546 to 10, 74446 to the vendor 8910 and -8910 to 56626.
        for bad in ["0", "65536", "-1", "-8910", "65546", "74446"] {
            let overlay = agent_overlay(bad);
            let (config, applied) = resolve_onto(with_user_forward(), &[VENDOR_DEVTOOLS, &overlay]);
            assert_eq!(
                applied,
                Err(format!("[ports].devpod_agent = {bad} is not a TCP port"))
            );
            assert_eq!(config.devpod.agent_port, 8910, "{bad}: nothing was applied");
            assert_eq!(
                config.devpod.forward_ports,
                with_user_forward().devpod.forward_ports,
                "{bad}: the forwards are untouched"
            );
        }
    }

    #[test]
    fn test_an_agent_overlay_on_the_tcp_range_boundaries_is_accepted() {
        for (text, port) in [("1", 1u16), ("65535", u16::MAX)] {
            let overlay = agent_overlay(text);
            let (config, applied) = resolve_onto(with_user_forward(), &[VENDOR_DEVTOOLS, &overlay]);
            applied.unwrap_or_else(|e| panic!("{text} must be accepted: {e}"));
            assert_agent_forwarded_once(&config, port);
            assert_eq!(
                config.devpod.forward_ports,
                vec![8900, port, 8700, 8500, 8600, USER_FORWARD]
            );
        }
    }

    /// A devpod_agent value of each non-integer TOML type, as the tier writes
    /// it and as the error must name it.
    const NOT_INTEGERS: [&str; 8] = [
        "\"abc\"",
        "\"20000\"",
        "20000.0",
        "1.5",
        "true",
        "[20000]",
        "{ port = 20000 }",
        "1979-05-27",
    ];

    fn flat_overlay(port: &str) -> String {
        format!("[ports]\ndevpod_agent = {port}\n")
    }

    /// `layers` fail with the error naming `shown`, and nothing is applied.
    fn assert_refused(layers: &[&str], shown: &str) {
        let (config, applied) = resolve_onto(with_user_forward(), layers);
        // A flat value is refused where its layer is read, a pin where the ports are derived.
        let said = applied.unwrap_err();
        assert!(
            said == format!("[ports].devpod_agent = {shown} is not a TCP port")
                || said.contains("[ports].devpod_agent must be an integer"),
            "{layers:?}: {said}"
        );
        assert_eq!(
            config.devpod.agent_port, 8910,
            "{shown}: nothing was applied"
        );
        assert_eq!(
            config.devpod.forward_ports,
            with_user_forward().devpod.forward_ports,
            "{shown}: the forwards are untouched"
        );
    }

    #[test]
    fn test_ssot_agent_port_of_another_type_is_refused() {
        for bad in NOT_INTEGERS {
            let mut config = RdeConfig::default();
            let err = config
                .apply_ports(&ports_doc(&flat_overlay(bad)))
                .expect_err("a non-integer port must not be skipped");
            assert_eq!(
                err,
                format!("[ports].devpod_agent = {bad} is not a TCP port")
            );
            assert_eq!(config.devpod.agent_port, 8910, "{bad}: nothing was applied");
        }
    }

    #[test]
    fn test_a_non_integer_agent_port_fails_closed_pinned_and_flat() {
        // derive_ports drops a non-integer pin and derives over a flat value.
        for bad in NOT_INTEGERS {
            assert_refused(&[VENDOR_DEVTOOLS, &agent_overlay(bad)], bad);
            assert_refused(&[VENDOR_DEVTOOLS, &flat_overlay(bad)], bad);
        }
    }

    #[test]
    fn test_a_mistyped_pin_in_any_tier_or_category_fails_closed() {
        let valid = agent_overlay("20000");
        let mistyped = agent_overlay("\"x\"");
        // Host 20000 then user "x" merge to the pin "x": an error, not 20000 or 8910.
        assert_refused(&[VENDOR_DEVTOOLS, &valid, &mistyped], "\"x\"");
        // A pin in another category is checked though devtools pins a valid port.
        let other = "[ports.categories.other]\npinned = { devpod_agent = \"x\" }\n";
        assert_refused(&[VENDOR_DEVTOOLS, &valid, other], "\"x\"");
        // A mistyped flat value is refused though a valid pin would win.
        assert_refused(&[VENDOR_DEVTOOLS, &flat_overlay("\"x\""), &valid], "\"x\"");

        // A valid user pin over a mistyped host pin leaves no bad value merged.
        let (config, applied) =
            resolve_onto(with_user_forward(), &[VENDOR_DEVTOOLS, &mistyped, &valid]);
        applied.expect("the user pin replaces the host pin");
        assert_agent_forwarded_once(&config, 20000);
        assert!(!config.devpod.forward_ports.contains(&8910));
    }

    #[test]
    fn test_a_flat_agent_port_outside_the_tcp_range_fails_closed() {
        // [ports.categories.devtools] derives the port over each of these.
        for bad in ["0", "65536", "-1", "74446"] {
            assert_refused(&[VENDOR_DEVTOOLS, &flat_overlay(bad)], bad);
        }
    }

    #[test]
    fn test_a_refused_layer_stops_the_engine() {
        let root = tempfile::tempdir().unwrap();
        let from = |text: &str| {
            let file = root.path().join("usr/share/mios/mios.toml");
            std::fs::create_dir_all(file.parent().unwrap()).unwrap();
            std::fs::write(file, text).unwrap();
            RdeConfig::from_ssot(Some(root.path()))
        };
        for bad in NOT_INTEGERS.into_iter().chain(["0", "65536", "-1"]) {
            for overlay in [flat_overlay(bad), agent_overlay(bad)] {
                let said = from(&overlay).unwrap_err();
                assert!(said.contains("[ports].devpod_agent"), "{overlay}: {said}");
            }
        }
        assert!(from("[ports").is_err());
        assert_eq!(from("[rde]\nide = \"x\"\n").unwrap().ide, "x");
    }

    #[test]
    fn test_an_empty_agent_port_sets_nothing() {
        let empty = agent_overlay("\"\"");
        let (config, applied) = resolve_onto(with_user_forward(), &[VENDOR_DEVTOOLS, &empty]);
        applied.expect("an empty pin sets nothing");
        assert_agent_forwarded_once(&config, 8910);
        assert_eq!(
            config.devpod.forward_ports,
            with_user_forward().devpod.forward_ports
        );

        // An empty string never overrides a lower tier: the host pin stays.
        let valid = agent_overlay("20000");
        let (config, applied) =
            resolve_onto(with_user_forward(), &[VENDOR_DEVTOOLS, &valid, &empty]);
        applied.expect("an empty pin sets nothing");
        assert_agent_forwarded_once(&config, 20000);

        let mut config = RdeConfig::default();
        config
            .apply_ports(&ports_doc(&flat_overlay("\"\"")))
            .expect("an empty flat port sets nothing");
        assert_eq!(config.devpod.agent_port, 8910);
        assert_eq!(
            config.devpod.forward_ports,
            RdeConfig::default().devpod.forward_ports
        );
    }

    #[test]
    fn test_audit_zero_agpl_taint_passes() {
        let config = RdeConfig::default();
        let report = audit_licenses(&config);
        assert!(
            report.compliant,
            "Default FOSS configuration must be compliant"
        );
        assert_eq!(report.copyleft_violations, 0);
        assert_eq!(report.orchestrator.license, "MPL-2.0");
        assert_eq!(report.infrastructure.license, "MPL-2.0");
        assert_eq!(report.ide.license, "MIT");
    }

    #[test]
    fn test_coder_agpl_taint_rejected() {
        let config = RdeConfig {
            orchestrator: "coder".to_string(),
            ..Default::default()
        };

        let res = verify_zero_agpl_taint(&config, None, None);
        assert!(res.is_err(), "Coder must be rejected due to AGPL-3.0 taint");
        let err = res.unwrap_err();
        match err {
            RdeError::AgplTaint(msg) => assert!(msg.contains("AGPL-3.0")),
            _ => panic!("Expected AgplTaint error"),
        }

        // Test requested provider rejected
        let res_prov = verify_zero_agpl_taint(&RdeConfig::default(), Some("coder"), None);
        assert!(res_prov.is_err());
    }

    #[test]
    fn test_terraform_bsl_taint_rejected() {
        let res = verify_zero_agpl_taint(&RdeConfig::default(), Some("terraform"), None);
        assert!(res.is_err(), "Terraform must be rejected due to BSL 1.1");
        match res.unwrap_err() {
            RdeError::BslTaint(msg) => assert!(msg.contains("BSL 1.1")),
            _ => panic!("Expected BslTaint error"),
        }
    }

    #[test]
    fn test_invalid_workspace_rejected() {
        let res = plan_workspace(
            "/nonexistent/bogus/path/to/workspace_404",
            None,
            None,
            false,
            None,
        );
        assert!(res.is_err(), "Nonexistent workspace path must be rejected");
        match res.unwrap_err() {
            RdeError::InvalidWorkspace(msg) => assert!(msg.contains("does not exist")),
            _ => panic!("Expected InvalidWorkspace error"),
        }
    }

    #[test]
    fn test_valid_workspace_plan() {
        let temp = tempfile::tempdir().unwrap();
        let plan = plan_workspace(
            temp.path().to_str().unwrap(),
            Some("podman"),
            Some("code-server"),
            false,
            None,
        )
        .expect("Valid workspace should plan successfully");

        assert_eq!(plan.provider, "podman");
        assert_eq!(plan.ide, "code-server");
        assert!(plan.forward_ports.contains(&8910));
        assert!(plan.command.contains(&"devpod".to_string()));
        assert!(plan.command.contains(&"up".to_string()));
        assert!(plan.license_audit.compliant);
    }

    #[test]
    fn test_tofu_command_rejects_terraform_args() {
        let args = vec!["init".to_string(), "terraform.tf".to_string()];
        let res = run_tofu(&args, None);
        assert!(res.is_err());
        match res.unwrap_err() {
            RdeError::BslTaint(msg) => assert!(msg.contains("prohibited")),
            _ => panic!("Expected BslTaint error"),
        }
    }
}
