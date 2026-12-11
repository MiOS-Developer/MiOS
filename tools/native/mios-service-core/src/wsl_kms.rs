// AI-hint: [wsl2].kms + [wsl2.kernel] shared by `mios-gen wsl-kernel` and the remote-session availability report: the validated SSOT table, the build manifest a staged vkms build carries, and -- probed read-only on the WSL guest itself -- whether it has the virtual KMS device (vkms) the MiOS (Hyprland) desktop needs, and if not, the one step that is missing (no build for this kernel, built but not installed, installed but not loaded, a load the kernel refused, no device alias).
// AI-related: usr/share/mios/mios.toml [wsl2] [wsl2.kernel], tools/native/mios-gen/src/wsl_kernel.rs, tools/native/mios-service-core/src/remote_avail.rs, usr/share/doc/mios/wsl-kms.md
// AI-functions: Config::from_ssot, Fragment::parse, Manifest, Status, status, missing, release, version_of, tag_for, vkms_card
//! A WSL guest's kernel (Microsoft's) has DRM with vgem only: a render node, no KMS. vkms is the
//! kernel's virtual KMS driver; with it Hyprland's own DRM backend runs as on a Blade. MiOS builds
//! it either as modules for the running Microsoft kernel (`mode = "modules"`) or into a whole
//! MiOS-built WSL kernel from the latest tag (`mode = "kernel"`, installed on the Windows host).

use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use toml::Value;

/// The build manifest beside every staged build.
pub const MANIFEST: &str = "manifest.json";
/// What the last `load` did, beside the staged modules it loaded.
pub const LOAD_RESULT: &str = "load.json";

fn at<'a>(data: &'a Value, dotted: &str) -> Option<&'a Value> {
    dotted.split('.').try_fold(data, |v, k| v.get(k))
}

fn s(t: &Value, key: &str) -> Result<String, String> {
    t.get(key)
        .and_then(Value::as_str)
        .map(str::to_owned)
        .ok_or_else(|| format!("[wsl2.kernel].{key} must be a string"))
}

fn strs(t: &Value, key: &str) -> Result<Vec<String>, String> {
    t.get(key)
        .and_then(Value::as_array)
        .ok_or_else(|| format!("[wsl2.kernel].{key} must be an array of strings"))?
        .iter()
        .map(|v| {
            v.as_str()
                .map(str::to_owned)
                .ok_or_else(|| format!("[wsl2.kernel].{key} entries must be strings"))
        })
        .collect()
}

fn int(t: &Value, key: &str, lo: i64, hi: i64) -> Result<i64, String> {
    t.get(key)
        .and_then(Value::as_integer)
        .filter(|n| (lo..=hi).contains(n))
        .ok_or_else(|| format!("[wsl2.kernel].{key} must be an integer {lo}..{hi}"))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Mode {
    /// vkms + helpers as modules for the running Microsoft kernel (its own tag, config, toolchain).
    Modules,
    /// A whole MiOS-built WSL kernel from the latest tag, vkms built in (Windows-side install).
    Kernel,
}

impl Mode {
    pub fn parse(v: &str) -> Result<Self, String> {
        match v {
            "modules" => Ok(Self::Modules),
            "kernel" => Ok(Self::Kernel),
            other => Err(format!("[wsl2.kernel].mode {other:?} (modules|kernel)")),
        }
    }
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Modules => "modules",
            Self::Kernel => "kernel",
        }
    }
}

/// One Kconfig assignment of a [wsl2.kernel] fragment: `CONFIG_X=y|m|n`, a number or a quoted string.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Fragment {
    pub symbol: String,
    pub value: String,
}

impl Fragment {
    pub fn parse(entry: &str) -> Result<Self, String> {
        let (sym, val) = entry
            .split_once('=')
            .ok_or_else(|| format!("{entry:?} is not CONFIG_<SYMBOL>=<value>"))?;
        let name_ok = sym.strip_prefix("CONFIG_").is_some_and(|n| {
            !n.is_empty()
                && n.bytes()
                    .all(|c| c.is_ascii_uppercase() || c.is_ascii_digit() || c == b'_')
        });
        let quoted = val.len() >= 2
            && val.starts_with('"')
            && val.ends_with('"')
            && !val[1..val.len() - 1].contains(['"', '\\', '\n']);
        let value_ok = matches!(val, "y" | "m" | "n")
            || quoted
            || (!val.is_empty() && val.bytes().all(|c| c.is_ascii_hexdigit() || c == b'x'));
        if !name_ok || !value_ok {
            return Err(format!(
                "{entry:?} is not CONFIG_<SYMBOL>=<y|m|n|number|\"string\">"
            ));
        }
        Ok(Self {
            symbol: sym.to_owned(),
            value: val.to_owned(),
        })
    }

    /// The .config line: "n" is written the way Kconfig writes an unset symbol.
    pub fn line(&self) -> String {
        if self.value == "n" {
            format!("# {} is not set", self.symbol)
        } else {
            format!("{}={}", self.symbol, self.value)
        }
    }
}

/// The validated [wsl2].kms switch and [wsl2.kernel] table.
#[derive(Debug, Clone, PartialEq)]
pub struct Config {
    /// [wsl2].kms: "vkms" (this table's build) or "none".
    pub kms: String,
    pub mode: Mode,
    pub repo: String,
    pub tag_prefix: String,
    pub series: String,
    pub modules_config: Vec<Fragment>,
    pub kernel_config: Vec<Fragment>,
    pub kernel_base_config: String,
    pub kernel_localversion: String,
    pub load: Vec<String>,
    pub module_params: BTreeMap<String, Vec<String>>,
    pub builder_image: String,
    pub builder_packages: Vec<String>,
    pub builder_install: String,
    pub builder_clean: String,
    pub work_dir: String,
    pub store_dir: String,
    pub build_lock: String,
    pub lock_retry_seconds: u64,
    pub jobs: u32,
    pub device_alias: String,
    pub udev_rule: String,
    pub load_unit: String,
    pub desktop_unit: String,
    pub operator_uid: u32,
    pub windows_dir: String,
}

/// A Linux module name: what /sys/module and modinfo name= carry.
pub fn module_name_ok(n: &str) -> bool {
    !n.is_empty()
        && n.len() <= 55
        && n.bytes()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == b'_')
}

fn abs_plain(p: &str) -> bool {
    p.starts_with('/')
        && Path::new(p)
            .components()
            .skip(1)
            .all(|c| matches!(c, std::path::Component::Normal(_)))
}

/// The SSOT key the vkms card's device alias is read from: the default hardware profile's device.
pub const DEVICE_ALIAS_KEY: &str = "desktop.hyprland.hardware_profiles.igpu.device";

impl Config {
    /// None when the SSOT declares no [wsl2.kernel] (nothing is known, nothing is claimed).
    pub fn from_ssot(data: &Value) -> Result<Option<Self>, String> {
        let Some(t) = at(data, "wsl2.kernel") else {
            return Ok(None);
        };
        let kms = at(data, "wsl2.kms")
            .and_then(Value::as_str)
            .ok_or("[wsl2].kms must be a string (\"vkms\" or \"none\")")?
            .to_owned();
        if !matches!(kms.as_str(), "vkms" | "none") {
            return Err(format!("[wsl2].kms {kms:?} (vkms|none)"));
        }
        let fragments = |key: &str| -> Result<Vec<Fragment>, String> {
            strs(t, key)?
                .iter()
                .map(|e| Fragment::parse(e).map_err(|err| format!("[wsl2.kernel].{key}: {err}")))
                .collect()
        };
        let mut module_params = BTreeMap::new();
        if let Some(p) = t.get("module_params") {
            let p = p
                .as_table()
                .ok_or("[wsl2.kernel.module_params] must be a table of module = [\"key=value\"]")?;
            for (name, v) in p {
                let list = v
                    .as_array()
                    .and_then(|a| {
                        a.iter()
                            .map(|x| x.as_str().map(str::to_owned))
                            .collect::<Option<Vec<_>>>()
                    })
                    .ok_or_else(|| {
                        format!("[wsl2.kernel.module_params].{name} must be an array of strings")
                    })?;
                if !module_name_ok(name)
                    || list.iter().any(|kv| {
                        !kv.split_once('=').is_some_and(|(k, v)| {
                            module_name_ok(k)
                                && !v.is_empty()
                                && v.bytes()
                                    .all(|c| c.is_ascii_alphanumeric() || b"_-.,".contains(&c))
                        })
                    })
                {
                    return Err(format!(
                        "[wsl2.kernel.module_params].{name}: a module name and plain key=value parameters"
                    ));
                }
                module_params.insert(name.clone(), list);
            }
        }
        let operator_uid = at(data, "remote.vnc.operator_uid")
            .and_then(Value::as_integer)
            .and_then(|u| u32::try_from(u).ok())
            .ok_or("[remote.vnc].operator_uid (the desktop operator) must be a uid")?;
        let c = Self {
            kms,
            mode: Mode::parse(&s(t, "mode")?)?,
            repo: s(t, "repo")?,
            tag_prefix: s(t, "tag_prefix")?,
            series: s(t, "series")?,
            modules_config: fragments("modules_config")?,
            kernel_config: fragments("kernel_config")?,
            kernel_base_config: s(t, "kernel_base_config")?,
            kernel_localversion: s(t, "kernel_localversion")?,
            load: strs(t, "load")?,
            module_params,
            builder_image: s(t, "builder_image")?,
            builder_packages: strs(t, "builder_packages")?,
            builder_install: s(t, "builder_install")?,
            builder_clean: s(t, "builder_clean")?,
            work_dir: s(t, "work_dir")?,
            store_dir: s(t, "store_dir")?,
            build_lock: s(t, "build_lock")?,
            lock_retry_seconds: int(t, "lock_retry_seconds", 5, 3600)? as u64,
            jobs: int(t, "jobs", 0, 1024)? as u32,
            // The name the card gets is the device the default hardware profile opens: one
            // declaration, [desktop.hyprland.hardware_profiles.igpu].device, not a copy here.
            device_alias: at(data, DEVICE_ALIAS_KEY)
                .and_then(Value::as_str)
                .map(str::to_owned)
                .ok_or_else(|| format!("[{DEVICE_ALIAS_KEY}] (the vkms card's name) must be a string"))?,
            udev_rule: s(t, "udev_rule")?,
            load_unit: s(t, "load_unit")?,
            desktop_unit: s(t, "desktop_unit")?,
            operator_uid,
            windows_dir: s(t, "windows_dir")?,
        };
        c.validate()?;
        Ok(Some(c))
    }

    fn validate(&self) -> Result<(), String> {
        let ctx = "wsl2.kernel";
        if !self.repo.starts_with("https://") || self.repo.contains(char::is_whitespace) {
            return Err(format!("[{ctx}].repo must be an https:// git URL"));
        }
        let plain = |v: &str| {
            !v.is_empty()
                && v.bytes()
                    .all(|c| c.is_ascii_alphanumeric() || b"-_.".contains(&c))
        };
        if !plain(&self.tag_prefix) {
            return Err(format!("[{ctx}].tag_prefix must be a plain tag prefix"));
        }
        if !self.series.is_empty() && !self.series.bytes().all(|c| c.is_ascii_digit() || c == b'.')
        {
            return Err(format!(
                "[{ctx}].series must be \"\" or a version prefix like \"6.18\""
            ));
        }
        // A module build loads into the RUNNING kernel: it may add modules, never change the built-in kernel.
        if let Some(f) = self
            .modules_config
            .iter()
            .find(|f| !matches!(f.value.as_str(), "m" | "n"))
        {
            return Err(format!(
                "[{ctx}].modules_config: {}={} -- a module build may only set =m or =n (a built-in change needs mode = \"kernel\")",
                f.symbol, f.value
            ));
        }
        if self.modules_config.is_empty() || self.kernel_config.is_empty() {
            return Err(format!(
                "[{ctx}].modules_config and kernel_config must not be empty"
            ));
        }
        if Path::new(&self.kernel_base_config).is_absolute()
            || !Path::new(&self.kernel_base_config)
                .components()
                .all(|c| matches!(c, std::path::Component::Normal(_)))
        {
            return Err(format!(
                "[{ctx}].kernel_base_config must be a path inside the kernel tree"
            ));
        }
        if !self.kernel_localversion.starts_with('-')
            || !self.kernel_localversion.contains("WSL")
            || !plain(&self.kernel_localversion)
        {
            // systemd-detect-virt (and so ConditionVirtualization=wsl) recognises WSL by "WSL" in the release.
            return Err(format!(
                "[{ctx}].kernel_localversion must start with '-' and keep \"WSL\" in the release"
            ));
        }
        if self.load.is_empty() || self.load.iter().any(|m| !module_name_ok(m)) {
            return Err(format!("[{ctx}].load must list module names"));
        }
        if self.builder_image.is_empty()
            || self.builder_image.contains(char::is_whitespace)
            || self.builder_packages.is_empty()
            || self.builder_packages.iter().any(|p| {
                !plain(p)
                    && !p
                        .bytes()
                        .all(|c| c.is_ascii_alphanumeric() || b"-_.+".contains(&c))
            })
            || self.builder_install.trim().is_empty()
            || self
                .builder_install
                .contains(['\n', ';', '&', '|', '`', '$'])
            || self.builder_clean.contains(['\n', ';', '&', '|', '`', '$'])
        {
            return Err(format!(
                "[{ctx}]: builder_image, builder_packages and a plain builder_install / builder_clean command are required"
            ));
        }
        for (k, v) in [
            ("work_dir", &self.work_dir),
            ("store_dir", &self.store_dir),
            ("udev_rule", &self.udev_rule),
            ("device_alias", &self.device_alias),
        ] {
            if !abs_plain(v) {
                let k = if k == "device_alias" { format!("[{DEVICE_ALIAS_KEY}]") } else { format!("[{ctx}].{k}") };
                return Err(format!("{k} {v:?} must be a plain absolute path"));
            }
        }
        if !self.device_alias.starts_with("/dev/dri/") || !self.udev_rule.ends_with(".rules") {
            return Err(format!(
                "[{DEVICE_ALIAS_KEY}] must sit under /dev/dri/ and [{ctx}].udev_rule must be a .rules file"
            ));
        }
        let lock_ok = self
            .build_lock
            .strip_prefix("~/")
            .map(|rest| abs_plain(&format!("/{rest}")))
            .unwrap_or_else(|| abs_plain(&self.build_lock));
        if !lock_ok {
            return Err(format!("[{ctx}].build_lock must be an absolute or ~/ path"));
        }
        for (k, v) in [
            ("load_unit", &self.load_unit),
            ("desktop_unit", &self.desktop_unit),
        ] {
            if !v.ends_with(".service") || !plain(v) {
                return Err(format!("[{ctx}].{k} must be a plain .service name"));
            }
        }
        if self.windows_dir.is_empty()
            || !self
                .windows_dir
                .split('/')
                .all(|p| plain(p) && p != "." && p != "..")
        {
            return Err(format!(
                "[{ctx}].windows_dir must be a relative path of plain names under %LOCALAPPDATA% ('/'-separated)"
            ));
        }
        Ok(())
    }

    /// <store_dir>/<mode>/<release> under `root`: where `install` stages a build and `load` reads it.
    pub fn store_for(&self, root: &Path, mode: Mode, release: &str) -> PathBuf {
        root.join(self.store_dir.trim_start_matches('/'))
            .join(mode.as_str())
            .join(release)
    }

    /// The alias's name below /dev, as a udev SYMLINK+= takes it ("dri/igpu").
    pub fn alias_symlink(&self) -> &str {
        self.device_alias.trim_start_matches("/dev/")
    }
}

// ------------------------------------------------------------------ release / tag

/// The running kernel release (/proc/sys/kernel/osrelease), "" when unreadable.
pub fn release(proc_: &Path) -> String {
    fs::read_to_string(proc_.join("sys/kernel/osrelease"))
        .map(|s| s.trim().to_owned())
        .unwrap_or_default()
}

/// The numeric version a WSL release starts with: "6.18.58.1-microsoft-standard-WSL2" -> "6.18.58.1".
pub fn version_of(release: &str) -> Option<&str> {
    let v = release.split('-').next()?;
    (!v.is_empty()
        && v.split('.').count() >= 3
        && v.split('.')
            .all(|p| !p.is_empty() && p.bytes().all(|c| c.is_ascii_digit())))
    .then_some(v)
}

/// The source tag of a version: <tag_prefix><version>.
pub fn tag_for(cfg: &Config, version: &str) -> String {
    format!("{}{version}", cfg.tag_prefix)
}

/// Numeric ordering of dotted versions ("6.18.64.1" > "6.18.58.1").
pub fn version_key(v: &str) -> Vec<u64> {
    v.split('.').map(|p| p.parse().unwrap_or(0)).collect()
}

/// The newest tag of `cfg`'s series among `tags` (refs/tags names, ^{} peels ignored).
pub fn latest_tag(cfg: &Config, tags: &[String]) -> Option<String> {
    tags.iter()
        .filter(|t| !t.ends_with("^{}"))
        .filter_map(|t| {
            let v = t.strip_prefix(&cfg.tag_prefix)?;
            let ok = v.split('.').count() >= 3
                && v.split('.')
                    .all(|p| !p.is_empty() && p.bytes().all(|c| c.is_ascii_digit()));
            let in_series = cfg.series.is_empty()
                || v == cfg.series
                || v.starts_with(&format!("{}.", cfg.series));
            (ok && in_series).then(|| (version_key(v), t.clone()))
        })
        .max()
        .map(|(_, t)| t)
}

// ------------------------------------------------------------------ manifest

/// One module of a staged build, in load order.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ModuleEntry {
    pub name: String,
    /// "built": this build's file, insmod'ed; "stock": the running kernel's own module, modprobe'd.
    pub source: String,
    /// The file name under the staged directory ("" for a stock module).
    pub file: String,
    pub sha256: String,
    pub vermagic: String,
    pub depends: Vec<String>,
}

/// The modversion check of a module build: the CRCs this build's vmlinux exports against the ones the
/// running kernel's own stock modules were linked with (a mismatch means insmod would refuse vkms).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct AbiCheck {
    pub stock_modules: usize,
    pub symbols: usize,
    pub matched: usize,
    pub mismatched: Vec<String>,
    pub vermagic: String,
}

/// What `build` produced and `install` / `load` / `status` read.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Manifest {
    pub object: String,
    pub mode: Mode,
    pub release: String,
    pub tag: String,
    pub source_commit: String,
    pub builder_image: String,
    pub compiler: String,
    pub config: Vec<String>,
    /// Every .config difference from the base config ("SYMBOL: old -> new").
    pub config_delta: Vec<String>,
    #[serde(default)]
    pub modules: Vec<ModuleEntry>,
    #[serde(default)]
    pub abi: Option<AbiCheck>,
    /// mode = "kernel": the kernel image and modules VHD file names with their sha256.
    #[serde(default)]
    pub artifacts: BTreeMap<String, String>,
}

impl Manifest {
    pub const OBJECT: &'static str = "mios.wsl_kernel.build";

    pub fn read(dir: &Path) -> Result<Self, String> {
        let p = dir.join(MANIFEST);
        let text = fs::read_to_string(&p).map_err(|e| format!("{}: {e}", p.display()))?;
        let m: Self = serde_json::from_str(&text).map_err(|e| format!("{}: {e}", p.display()))?;
        if m.object != Self::OBJECT {
            return Err(format!("{}: not a {} manifest", p.display(), Self::OBJECT));
        }
        let names_ok = m.modules.iter().all(|e| {
            module_name_ok(&e.name)
                && match e.source.as_str() {
                    "built" => e.file == format!("{}.ko", e.name) && e.sha256.len() == 64,
                    "stock" => e.file.is_empty(),
                    _ => false,
                }
        });
        if !names_ok
            || m.artifacts.keys().any(|k| {
                k.is_empty()
                    || !k
                        .bytes()
                        .all(|c| c.is_ascii_alphanumeric() || b"-_.".contains(&c))
            })
        {
            return Err(format!("{}: invalid module or artifact entry", p.display()));
        }
        Ok(m)
    }
}

/// The result `load` records: Ok, or the kernel's refusal (dmesg/insmod text).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LoadResult {
    pub ok: bool,
    pub error: String,
}

// ------------------------------------------------------------------ live status

/// The vkms DRM card (cardN) and its connectors, read-only from sysfs.
pub fn vkms_card(sys: &Path) -> Option<(String, Vec<String>)> {
    let names: Vec<String> = fs::read_dir(sys.join("class/drm"))
        .ok()?
        .filter_map(|e| e.ok())
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .collect();
    let mut cards: Vec<&String> = names
        .iter()
        .filter(|n| {
            n.strip_prefix("card")
                .is_some_and(|d| !d.is_empty() && d.bytes().all(|c| c.is_ascii_digit()))
        })
        .collect();
    cards.sort();
    for card in cards {
        let dev = sys.join("class/drm").join(card).join("device");
        let parent = fs::read_link(&dev)
            .ok()
            .or_else(|| fs::canonicalize(&dev).ok())
            .and_then(|p| p.file_name().map(|f| f.to_string_lossy().into_owned()));
        if parent.as_deref() == Some("vkms") {
            let mut conns: Vec<String> = names
                .iter()
                .filter(|n| n.starts_with(&format!("{card}-")))
                .cloned()
                .collect();
            conns.sort();
            return Some((card.clone(), conns));
        }
    }
    None
}

/// This WSL guest's KMS state for the MiOS desktop.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Status {
    pub object: String,
    pub wsl: bool,
    pub kms: String,
    pub mode: Mode,
    pub release: String,
    /// The vkms card (cardN) and its connectors when the device exists.
    pub card: Option<String>,
    pub connectors: Vec<String>,
    pub alias: String,
    /// The card the alias points at, when it exists.
    pub alias_target: Option<String>,
    /// Releases with a staged build of the configured mode.
    pub staged: Vec<String>,
    /// Of the staged build's modules for this release, those the kernel has (/sys/module).
    pub loaded: Vec<String>,
    pub ready: bool,
    /// The one missing step when not ready.
    pub missing: Option<String>,
}

fn staged_releases(cfg: &Config, root: &Path) -> Vec<String> {
    let dir = root
        .join(cfg.store_dir.trim_start_matches('/'))
        .join(cfg.mode.as_str());
    let mut out: Vec<String> = fs::read_dir(&dir)
        .map(|d| {
            d.filter_map(|e| e.ok())
                .filter(|e| e.path().join(MANIFEST).is_file())
                .map(|e| e.file_name().to_string_lossy().into_owned())
                .collect()
        })
        .unwrap_or_default();
    out.sort();
    out
}

/// What is missing for the MiOS desktop's KMS device on this host, None when it is there.
/// Ordered from the most basic: not WSL, switched off, no build, built for another kernel,
/// not loaded (with the kernel's refusal when `load` recorded one), no device alias.
pub fn status(cfg: &Config, root: &Path, sys: &Path, proc_: &Path) -> Status {
    let wsl = proc_.join("sys/fs/binfmt_misc/WSLInterop").exists()
        || fs::read_to_string(proc_.join("version"))
            .is_ok_and(|v| v.to_ascii_lowercase().contains("microsoft"))
        || release(proc_).contains("WSL");
    let rel = release(proc_);
    let card = vkms_card(sys);
    let alias_path = root.join(cfg.device_alias.trim_start_matches('/'));
    let alias_target = fs::read_link(&alias_path)
        .ok()
        .and_then(|p| p.file_name().map(|f| f.to_string_lossy().into_owned()));
    let staged = staged_releases(cfg, root);
    let dir = cfg.store_for(root, cfg.mode, &rel);
    let manifest = Manifest::read(&dir).ok();
    let loaded: Vec<String> = manifest
        .as_ref()
        .map(|m| {
            m.modules
                .iter()
                .filter(|e| sys.join("module").join(&e.name).is_dir())
                .map(|e| e.name.clone())
                .collect()
        })
        .unwrap_or_default();
    let missing = missing_step(
        cfg,
        wsl,
        &rel,
        card.as_ref(),
        alias_target.as_deref(),
        &staged,
        &dir,
    );
    Status {
        object: "mios.wsl_kms".into(),
        wsl,
        kms: cfg.kms.clone(),
        mode: cfg.mode,
        release: rel,
        connectors: card.as_ref().map(|c| c.1.clone()).unwrap_or_default(),
        card: card.map(|c| c.0),
        alias: cfg.device_alias.clone(),
        alias_target,
        staged,
        loaded,
        ready: missing.is_none(),
        missing,
    }
}

fn missing_step(
    cfg: &Config,
    wsl: bool,
    rel: &str,
    card: Option<&(String, Vec<String>)>,
    alias_target: Option<&str>,
    staged: &[String],
    dir: &Path,
) -> Option<String> {
    if !wsl {
        return Some("this host is not a WSL guest: [wsl2.kernel] applies to MiOS-DEV only".into());
    }
    if cfg.kms == "none" {
        return Some("[wsl2].kms = \"none\": this WSL guest gets no KMS device".into());
    }
    let rel = if rel.is_empty() {
        "(unreadable: no /proc/sys/kernel/osrelease)"
    } else {
        rel
    };
    if let Some((name, conns)) = card {
        if conns.is_empty() {
            return Some(format!("the vkms device {name} has no connector"));
        }
        if alias_target != Some(name.as_str()) {
            return Some(format!(
                "the vkms device {name} has no {} alias: system unit {} writes the udev rule {} that names it",
                cfg.device_alias, cfg.load_unit, cfg.udev_rule
            ));
        }
        return None;
    }
    let other = || {
        staged
            .iter()
            .filter(|r| r.as_str() != rel)
            .cloned()
            .collect::<Vec<_>>()
            .join(", ")
    };
    match cfg.mode {
        Mode::Modules => {
            if !staged.iter().any(|r| r == rel) {
                let build = "`mios-gen wsl-kernel build` (heavy: the kernel tree, under the build lock) then `sudo mios-gen wsl-kernel install`";
                return Some(if staged.is_empty() {
                    format!("no vkms build for kernel {rel} is installed: run {build}")
                } else {
                    format!(
                        "vkms is built for kernel {} but this WSL guest runs {rel} (a WSL update replaced it): run {build}",
                        other()
                    )
                });
            }
            let refused = fs::read_to_string(dir.join(LOAD_RESULT))
                .ok()
                .and_then(|t| serde_json::from_str::<LoadResult>(&t).ok())
                .filter(|r| !r.ok);
            Some(match refused {
                Some(r) => format!(
                    "the kernel refused the vkms build for {rel}: {} (mode = \"kernel\" builds a whole MiOS WSL kernel instead)",
                    r.error
                ),
                None => format!(
                    "the vkms modules for {rel} are installed but not loaded: start system unit {}",
                    cfg.load_unit
                ),
            })
        }
        Mode::Kernel => Some(if staged.is_empty() {
            "no MiOS WSL kernel is built: run `mios-gen wsl-kernel build --mode kernel`, `sudo mios-gen wsl-kernel install`, then the Windows-side install (build-mios.ps1 Set-MiosWslKernel; restarts every WSL distro: the operator's OK)".to_string()
        } else {
            format!(
                "the MiOS WSL kernel {} is staged but WSL runs {rel}: its Windows-side install (.wslconfig kernel= / kernelModules=, then wsl --shutdown) needs the operator's OK",
                other()
            )
        }),
    }
}

/// The missing step for a host whose sysfs shows no KMS device: [`status`] without the card probe,
/// for the availability report (which reads KMS from its own host facts). None when the SSOT has
/// no [wsl2.kernel] or the host is not a WSL guest.
pub fn missing(data: &Value, root: &Path, proc_: &Path) -> Option<String> {
    let cfg = Config::from_ssot(data).ok().flatten()?;
    let st = status(&cfg, root, &root.join("nonexistent-sys"), proc_);
    if !st.wsl {
        return None;
    }
    st.missing
}

#[cfg(test)]
mod tests {
    use super::*;

    pub const SSOT: &str = r#"
[remote.vnc]
operator_uid = 1000
[wsl2]
kms = "vkms"
[wsl2.kernel]
mode = "modules"
repo = "https://github.com/microsoft/WSL2-Linux-Kernel"
tag_prefix = "linux-msft-wsl-"
series = ""
modules_config = ["CONFIG_DRM_VKMS=m", "CONFIG_DRM_FBDEV_EMULATION=n"]
kernel_config = ["CONFIG_DRM_VKMS=y", "CONFIG_DRM_FBDEV_EMULATION=n"]
kernel_base_config = "Microsoft/config-wsl"
kernel_localversion = "-microsoft-standard-WSL2-mios"
load = ["vkms"]
builder_image = "mcr.microsoft.com/azurelinux/base/core:3.0"
builder_packages = ["gcc", "make"]
builder_install = "tdnf -y install"
builder_clean = "tdnf clean all"
work_dir = "/var/tmp/mios-wsl-kernel"
store_dir = "/var/lib/mios/wsl-kernel"
build_lock = "~/.cache/mios-fleet-build.lock"
lock_retry_seconds = 120
jobs = 0
udev_rule = "/run/udev/rules.d/71-mios-wsl-kms.rules"
load_unit = "mios-wsl-kms.service"
desktop_unit = "mios-wsl-desktop.service"
windows_dir = "MiOS/wsl-kernel"
[wsl2.kernel.module_params]
vkms = ["enable_cursor=1"]
[desktop.hyprland.hardware_profiles.igpu]
device = "/dev/dri/igpu"
"#;

    fn cfg() -> Config {
        Config::from_ssot(&toml::from_str(SSOT).unwrap())
            .unwrap()
            .unwrap()
    }

    fn fake(release: &str) -> tempfile::TempDir {
        let d = tempfile::tempdir().unwrap();
        let p = d.path().join("proc/sys/kernel");
        fs::create_dir_all(&p).unwrap();
        fs::write(p.join("osrelease"), format!("{release}\n")).unwrap();
        fs::create_dir_all(d.path().join("sys/class/drm")).unwrap();
        d
    }

    fn manifest(release: &str) -> Manifest {
        Manifest {
            object: Manifest::OBJECT.into(),
            mode: Mode::Modules,
            release: release.into(),
            tag: format!("linux-msft-wsl-{}", version_of(release).unwrap()),
            source_commit: "abc".into(),
            builder_image: "img".into(),
            compiler: "gcc (GCC) 13.2.0".into(),
            config: vec!["CONFIG_DRM_VKMS=m".into()],
            config_delta: vec![],
            modules: vec![ModuleEntry {
                name: "vkms".into(),
                source: "built".into(),
                file: "vkms.ko".into(),
                sha256: "0".repeat(64),
                vermagic: format!("{release} SMP preempt mod_unload modversions"),
                depends: vec![],
            }],
            abi: None,
            artifacts: BTreeMap::new(),
        }
    }

    fn stage(d: &Path, c: &Config, release: &str) -> PathBuf {
        let dir = c.store_for(d, Mode::Modules, release);
        fs::create_dir_all(&dir).unwrap();
        fs::write(
            dir.join(MANIFEST),
            serde_json::to_string(&manifest(release)).unwrap(),
        )
        .unwrap();
        dir
    }

    #[cfg(unix)]
    fn add_card(d: &Path, card: &str, parent: &str, conns: &[&str]) {
        let drm = d.join("sys/class/drm");
        let dev = d.join("sys/devices/faux").join(parent);
        fs::create_dir_all(&dev).unwrap();
        fs::create_dir_all(drm.join(card)).unwrap();
        std::os::unix::fs::symlink(&dev, drm.join(card).join("device")).unwrap();
        for c in conns {
            fs::create_dir_all(drm.join(format!("{card}-{c}"))).unwrap();
        }
    }

    const REL: &str = "6.18.58.1-microsoft-standard-WSL2";

    #[test]
    fn the_table_is_validated() {
        let c = cfg();
        assert_eq!(c.mode, Mode::Modules);
        assert_eq!(c.alias_symlink(), "dri/igpu");
        assert_eq!(
            c.modules_config[1].line(),
            "# CONFIG_DRM_FBDEV_EMULATION is not set"
        );
        assert_eq!(c.module_params["vkms"], ["enable_cursor=1"]);
        let mut d: Value = toml::from_str(SSOT).unwrap();
        d["wsl2"]["kernel"]["modules_config"] = Value::Array(vec!["CONFIG_DRM=y".into()]);
        assert!(Config::from_ssot(&d)
            .unwrap_err()
            .contains("only set =m or =n"));
        let mut d: Value = toml::from_str(SSOT).unwrap();
        d["wsl2"]["kernel"]["kernel_localversion"] = Value::String("-mios".into());
        assert!(Config::from_ssot(&d).unwrap_err().contains("WSL"));
        let mut d: Value = toml::from_str(SSOT).unwrap();
        d["wsl2"]["kernel"]["builder_install"] = Value::String("tdnf install; rm -rf /".into());
        assert!(Config::from_ssot(&d).is_err());
        let mut d: Value = toml::from_str(SSOT).unwrap();
        d["wsl2"]["kms"] = Value::String("dxg".into());
        assert!(Config::from_ssot(&d).unwrap_err().contains("vkms|none"));
        let mut d: Value = toml::from_str(SSOT).unwrap();
        d["wsl2"].as_table_mut().unwrap().remove("kernel");
        assert_eq!(Config::from_ssot(&d).unwrap(), None);
        assert!(Fragment::parse("CONFIG_X=\"a\"b\"").is_err());
        assert!(Fragment::parse("X=y").is_err());
        assert_eq!(
            Fragment::parse("CONFIG_HZ=250").unwrap().line(),
            "CONFIG_HZ=250"
        );
    }

    #[test]
    fn versions_and_the_latest_tag() {
        assert_eq!(version_of(REL), Some("6.18.58.1"));
        assert_eq!(version_of("garbage"), None);
        let c = cfg();
        assert_eq!(tag_for(&c, "6.18.58.1"), "linux-msft-wsl-6.18.58.1");
        let tags: Vec<String> = [
            "linux-msft-wsl-6.6.87.2",
            "linux-msft-wsl-6.18.9.1",
            "linux-msft-wsl-6.18.64.1",
            "linux-msft-wsl-6.18.64.1^{}",
            "linux-msft-wsl-6.18.58.1",
            "rolling-lts/wsl/6.18.99.1",
            "linux-msft-wsl-6.18.x",
        ]
        .iter()
        .map(|s| s.to_string())
        .collect();
        assert_eq!(
            latest_tag(&c, &tags).as_deref(),
            Some("linux-msft-wsl-6.18.64.1")
        );
        let mut c6 = c.clone();
        c6.series = "6.6".into();
        assert_eq!(
            latest_tag(&c6, &tags).as_deref(),
            Some("linux-msft-wsl-6.6.87.2")
        );
        c6.series = "7".into();
        assert_eq!(latest_tag(&c6, &tags), None);
    }

    #[cfg(unix)]
    #[test]
    fn status_names_each_missing_step_in_order() {
        let c = cfg();
        let d = fake(REL);
        let (root, sys, proc_) = (d.path(), d.path().join("sys"), d.path().join("proc"));
        // Not WSL until /proc says so.
        let st = status(&c, root, &sys, &proc_);
        assert!(st.wsl, "a WSL release counts");
        let m = st.missing.unwrap();
        assert!(
            m.starts_with("no vkms build for kernel 6.18.58.1-microsoft-standard-WSL2"),
            "{m}"
        );
        // Built for another kernel (WSL updated it).
        stage(root, &c, "6.18.40.1-microsoft-standard-WSL2");
        let m = status(&c, root, &sys, &proc_).missing.unwrap();
        assert!(
            m.contains("built for kernel 6.18.40.1") && m.contains("runs 6.18.58.1"),
            "{m}"
        );
        // Installed for this kernel, not loaded; then a load the kernel refused.
        let dir = stage(root, &c, REL);
        let m = status(&c, root, &sys, &proc_).missing.unwrap();
        assert!(
            m.contains("installed but not loaded") && m.contains("mios-wsl-kms.service"),
            "{m}"
        );
        fs::write(
            dir.join(LOAD_RESULT),
            r#"{"ok":false,"error":"vkms: disagrees about version of symbol drm_dev_alloc"}"#,
        )
        .unwrap();
        let m = status(&c, root, &sys, &proc_).missing.unwrap();
        assert!(
            m.contains("disagrees about version") && m.contains("mode = \"kernel\""),
            "{m}"
        );
        // vgem alone is no KMS device; vkms without its alias is named; with it, ready.
        add_card(root, "card0", "vgem", &[]);
        add_card(root, "card1", "vkms", &["Virtual-1"]);
        fs::create_dir_all(sys.join("module/vkms")).unwrap();
        let st = status(&c, root, &sys, &proc_);
        assert_eq!(st.card.as_deref(), Some("card1"));
        assert_eq!(st.connectors, ["card1-Virtual-1"]);
        assert_eq!(st.loaded, ["vkms"]);
        assert!(st.missing.unwrap().contains("no /dev/dri/igpu alias"));
        fs::create_dir_all(root.join("dev/dri")).unwrap();
        std::os::unix::fs::symlink("card1", root.join("dev/dri/igpu")).unwrap();
        let st = status(&c, root, &sys, &proc_);
        assert!(st.ready, "{:?}", st.missing);
        // Switched off in the SSOT.
        let mut off = c.clone();
        off.kms = "none".into();
        assert!(status(&off, root, &sys, &proc_)
            .missing
            .unwrap()
            .contains("[wsl2].kms = \"none\""));
    }

    #[test]
    fn kernel_mode_names_the_windows_side_install() {
        let mut c = cfg();
        c.mode = Mode::Kernel;
        let d = fake(REL);
        let (root, sys, proc_) = (d.path(), d.path().join("sys"), d.path().join("proc"));
        let m = status(&c, root, &sys, &proc_).missing.unwrap();
        assert!(
            m.contains("--mode kernel") && m.contains("operator's OK"),
            "{m}"
        );
        let dir = c.store_for(root, Mode::Kernel, "6.18.64.1-microsoft-standard-WSL2-mios");
        fs::create_dir_all(&dir).unwrap();
        let mut man = manifest(REL);
        man.mode = Mode::Kernel;
        man.modules.clear();
        fs::write(dir.join(MANIFEST), serde_json::to_string(&man).unwrap()).unwrap();
        let m = status(&c, root, &sys, &proc_).missing.unwrap();
        assert!(
            m.contains("6.18.64.1-microsoft-standard-WSL2-mios is staged but WSL runs"),
            "{m}"
        );
    }

    #[test]
    fn a_manifest_with_a_foreign_file_is_refused() {
        let d = tempfile::tempdir().unwrap();
        let mut m = manifest(REL);
        m.modules[0].file = "../../etc/shadow".into();
        fs::write(d.path().join(MANIFEST), serde_json::to_string(&m).unwrap()).unwrap();
        assert!(Manifest::read(d.path()).unwrap_err().contains("invalid"));
        let m = manifest(REL);
        fs::write(d.path().join(MANIFEST), serde_json::to_string(&m).unwrap()).unwrap();
        assert_eq!(Manifest::read(d.path()).unwrap(), m);
    }

    #[test]
    fn missing_is_silent_off_wsl_and_without_the_table() {
        let d = tempfile::tempdir().unwrap();
        let p = d.path().join("proc/sys/kernel");
        fs::create_dir_all(&p).unwrap();
        fs::write(p.join("osrelease"), "7.3.4-200.fc44.x86_64\n").unwrap();
        let data: Value = toml::from_str(SSOT).unwrap();
        assert_eq!(missing(&data, d.path(), &d.path().join("proc")), None);
        fs::write(p.join("osrelease"), format!("{REL}\n")).unwrap();
        assert!(missing(&data, d.path(), &d.path().join("proc")).is_some());
        let mut data = data;
        data["wsl2"].as_table_mut().unwrap().remove("kernel");
        assert_eq!(missing(&data, d.path(), &d.path().join("proc")), None);
    }
}
