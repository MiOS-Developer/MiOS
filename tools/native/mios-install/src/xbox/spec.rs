// AI-hint: Renders the Xbox image specification from the layered SSOT: checks [windows.xbox], resolves its references and credentials, lists every registry write, and writes the JSON each build step reads.
// AI-related: usr/libexec/mios/win/xbox/render_spec.py, usr/share/mios/mios.toml, tools/native/mios-install/src/xbox/base.rs
use super::{
    accounts::{check_accounts, check_provision, operator_home, ssh_inputs},
    base::{self, full, SpecError, ONE_OFF_REF, ROOT, SCHEMA},
    identity::{check_oem_logo_projection, render_identity, write_oem_logo_projection},
    items::{is_ts_policy_key, ts_policy_problem, TS_POLICY_KEY},
    portal_home,
    shell::render_shell,
    value::{repr, Dict, Trace, Value},
};
use crate::dict;
use mios_runtime::support::{quiet_pipe, Outcome};
use regex::Regex;
use std::{
    collections::{HashMap, HashSet},
    env, fs,
    path::{Path, PathBuf},
};

pub const TOOLS: &[mios_runtime::Tool] = &[("render_spec.py", main)];

/// The Python type name, then the keys below [windows.xbox] that must have it; the portal_home module lists its own.
const REQUIRED: &str = "\
bool enable
int spec_schema
str source.provider source.channel source.build source.arch source.edition source.language_ref
list source.apps
str source.app_frameworks preferences.default_console preferences.default_terminal
int preferences.taskbar_align preferences.search_box_mode preferences.taskbar_widgets
int preferences.taskbar_chat preferences.task_view_button preferences.touch_keyboard_button
int preferences.taskbar_end_task preferences.desktop_icons_hidden preferences.recycle_bin_hidden
int preferences.edge_desktop_shortcut preferences.hide_file_extensions
list start.pins start.taskbar_pins start.folders start.folders_universe
str start.folder_policy_hive start.folder_policy_key start.folder_policy_prefix start.pins_policy_hive
str start.pins_policy_key start.layout_family_source
dict start.layout_assets
str start.capture.user
int start.capture.logon_timeout_s start.capture.settle_s start.capture.open_start_after_s
list gate.negative_controls
bool xbox.enable xbox.device_form_spoof
int xbox.device_form
str xbox.home_app
bool xbox.start_on_startup
int xbox.game_mode xbox.game_bar xbox.background_capture xbox.auto_hdr xbox.hags xbox.override_state
str xbox.override_hive xbox.override_key
dict xbox.feature_overrides
list features.enable features.enable_if_nested_virt features.disable features.capabilities_add
str drivers.gpu drivers.gpu_step
list drivers.deny_display_providers
dict drivers.virtio_win drivers.looking_glass_idd guest_tools.virtio_win_guest_tools guest_tools.qemu_ga
dict guest_tools.spice_vdagent guest_tools.winfsp guest_tools.virtiofs guest_tools.looking_glass_host
str components.dest_dir
list components.ship components.not_shipped
dict settings.oobe settings.privacy settings.power settings.display
str settings.input.keyboard_ref settings.region.timezone_ref settings.region.language_ref
dict settings.region.timezone_map settings.region.keyboard_map
int settings.region.utc_clock
dict settings.enablements
int settings.security.prevent_device_encryption settings.ssh.start
bool settings.ssh.enable
int settings.rdp.enable settings.rdp.allow_audio_playback settings.rdp.allow_microphone
int settings.rdp.allow_camera settings.rdp.allow_drives settings.rdp.allow_com_ports
int settings.rdp.allow_clipboard settings.rdp.allow_location settings.rdp.allow_time_zone
str users.computer_name_ref users.service_account_ref users.desktop.name_ref users.desktop.password_ref
str users.desktop.display_name_ref
list users.desktop.groups
bool users.desktop.autologon users.desktop.autologon_persistent
str users.builtin_administrator.password_ref users.builtin_administrator.disable_at store_hydrate.stage
list store_hydrate.packages
dict baked.webview2
bool debloat.enable
str debloat.profile
dict debloat.profiles
str vm.name vm.disk_size vm.disk_format vm.pool vm.memory_kib_ref vm.vcpus_ref vm.worker.name
str vm.worker.overlay_of
bool vm.worker.gpu_passthrough
int vm.worker.memory_gib vm.worker.vcpus
str vm.worker.credential_source vm.worker.base_answer_file settings.setup.install_key
int settings.setup.disk_id
bool settings.setup.wipe_disk
int settings.setup.efi_mb settings.setup.msr_mb
bool winrm.enable
str winrm.remote_address winrm.port_ref
int probe.winrm_port
str probe.transport
int probe.operation_timeout_s probe.read_timeout_s probe.connect_timeout_s
str probe.python gpu.task_name gpu.script_path gpu.spec_path gpu.record_path build.work_root
str build.artifact_root build.native_dir build.iso_label build.iso_name
int build.memory_headroom_gib build.exchange_disk_gib build.worker_boot_timeout_s
int build.worker_build_timeout_s build.worker_poll_s build.download_tries build.extract_memsize_mib
str build.heavy_lock build.host_memory_max build.converter.upstream build.converter.subdir
str build.converter.channel build.converter.entry
dict build.converter.config build.converter.store_apps registry_map features.capability_fod
str features.fod_metadata
bool provision.first_logon_commands
str provision.state_dir provision.log_dir provision.verify_task provision.hydrate_task
str provision.retry_task provision.serial_port provision.mirror_task
list provision.legacy_mirror_tasks
str devices.record drivers.looking_glass_idd.required_device
bool guest_tools.looking_glass_host.install
str identity.accent_ref identity.cursor_ref identity.cursor_theme_ref identity.cursor_repo_ref
str identity.font_ref identity.font_dir identity.system_root identity.theme_name_ref
str identity.theme_mode_ref identity.transparency_ref identity.background_color_ref identity.background
str identity.oem_manufacturer_ref identity.oem_model_ref identity.oem_support_url_ref
str identity.oem_support_hours_ref identity.oem_logo_ref identity.oem_logo_source_ref
str identity.oem_logo_projection shell.dir shell.bin_dir shell.wt_fragment
list shell.all_users_profiles
str shell.profile_name_ref shell.scheme_name_ref shell.look_ref shell.font_ref shell.prompt_config_ref
str shell.fastfetch_config_ref shell.fastfetch_theme_ref shell.verbs_ref shell.execution_policy
str shell.pwsh.upstream shell.pwsh.channel shell.pwsh.asset shell.pwsh.signer shell.pwsh.install_dir
list shell.pwsh.msi_properties
str shell.pwsh.install_at shell.oh_my_posh.upstream shell.oh_my_posh.channel shell.oh_my_posh.asset
str shell.oh_my_posh.exe shell.fastfetch.upstream shell.fastfetch.channel shell.fastfetch.asset
str shell.fastfetch.exe
int provision.serial_baud
str provision.network_category
int provision.network_wait_s
str ssh.install ssh.port_ref ssh.settings_ref ssh.authorized_keys_key
list ssh.authorized_keys_files
str ssh.settings_path ssh.authorized_keys_path
dict services tasks
str wallpaper.html_ref wallpaper.target_ref wallpaper.setup_component
bool release_signing.trust_root";

fn refuse<T>(key: impl Into<String>, why: impl Into<String>) -> Result<T, SpecError> {
    Err(SpecError::new(key, why))
}

/// What a registry-mapped setting writes: a boolean as 0 or 1.
fn reg_data(path: &str, value: &Value) -> Result<Value, SpecError> {
    match value {
        Value::Bool(on) => Ok(i64::from(*on).into()),
        Value::Int(_) | Value::Str(_) => Ok(value.clone()),
        _ => refuse(
            full(path),
            "registry-mapped value must be an integer, boolean or string",
        ),
    }
}

/// One registry row; `write` is its type and data, None deletes the value.
fn reg_row(
    owner: &str,
    [hive, key, name]: [&str; 3],
    write: Option<(&Value, Value)>,
) -> Result<Value, SpecError> {
    if !base::HIVES.contains(&hive) {
        return refuse(full(owner), format!("unknown hive {}", repr(hive)));
    }
    let mut row = dict! {"owner" => owner, "hive" => hive, "key" => key, "name" => name};
    let Some((kind, data)) = write else {
        if let Some(row) = row.as_dict_mut() {
            row.insert("delete", true);
        }
        return Ok(row);
    };
    if !base::REG_TYPES.contains(&kind.text()) {
        return refuse(
            full(owner),
            format!("unknown registry type {}", kind.repr()),
        );
    }
    if kind.text() == "REG_DWORD" && !matches!(data, Value::Int(_) | Value::Bool(_)) {
        return refuse(full(owner), "REG_DWORD data must be an integer");
    }
    if let Some(row) = row.as_dict_mut() {
        row.insert("type", kind);
        row.insert("data", data);
    }
    Ok(row)
}

/// The rows [windows.xbox.registry_map] writes.
fn mapped_registry(x: &Value) -> Result<Vec<Value>, SpecError> {
    let mut rows = Vec::new();
    let map = &x["registry_map"];
    for (path, to) in map.as_dict().into_iter().flat_map(Dict::items) {
        let entry = full(&format!("registry_map.{path}"));
        if to.as_dict().is_none() {
            return refuse(entry, "must be a table");
        }
        for field in ["hive", "key", "name", "type"] {
            if to[field].text().is_empty() {
                return refuse(format!("{entry}.{field}"), "missing");
            }
        }
        let Some(value) = x.at(path) else {
            let why = format!("missing (mapped by {})", full("registry_map"));
            return refuse(full(path), why);
        };
        if let Some(when) = to.get("when") {
            match x.at(when.text()) {
                None => {
                    let why = format!("missing (gate of registry_map.{path})");
                    return refuse(full(&when.to_string()), why);
                }
                Some(gate) if !gate.truthy() => continue,
                Some(_) => {}
            }
        }
        let (hive, key, name) = (to["hive"].text(), to["key"].text(), to["name"].text());
        let data = reg_data(path, value)?;
        let policy = to.get("policy");
        let remote_desktop = is_ts_policy_key(hive, key);
        if policy.is_some() || remote_desktop {
            // Microsoft's table decides the value name and data, so a misnamed value or a policy for the wrong
            // device cannot render.
            if !remote_desktop || to["type"].text() != "REG_DWORD" {
                let why =
                    format!("a policy entry must be a REG_DWORD under SOFTWARE\\{TS_POLICY_KEY}");
                return refuse(entry, why);
            }
            let policy = policy.map(Value::to_string).unwrap_or_default();
            if let Some(why) = ts_policy_problem(&policy, name, &data) {
                return refuse(entry, why);
            }
        }
        let mut row = reg_row(path, [hive, key, name], Some((&to["type"], data)))?;
        for extra in ["kv_field", "policy"] {
            if let (Some(row), true) = (row.as_dict_mut(), to[extra].truthy()) {
                row.insert(extra, &to[extra]);
            }
        }
        rows.push(row);
    }
    // Each redirection switch has its one policy entry: a stale or renamed key in a host or user layer fails here.
    let rdp = x["settings"]["rdp"].as_dict();
    let mut switches: Vec<_> = rdp.into_iter().flat_map(Dict::keys).collect();
    switches.sort_unstable();
    for switch in switches.into_iter().filter(|switch| *switch != "enable") {
        let path = format!("settings.rdp.{switch}");
        if !map[path.as_str()]["policy"].truthy() {
            let why = "no registry_map entry naming its TerminalServer.admx policy";
            return refuse(full(&path), why);
        }
    }
    Ok(rows)
}

/// Every registry write the spec implies; two owners of one value are an error.
fn build_registry(x: &Value) -> Result<Vec<Value>, SpecError> {
    let mut rows = mapped_registry(x)?;
    let (dword, text) = (Value::from("REG_DWORD"), Value::from("REG_SZ"));

    let start = &x["start"];
    let (folders, universe) = (start["folders"].rows(), start["folders_universe"].rows());
    for (i, folder) in folders.iter().enumerate() {
        if !universe.contains(folder) {
            let why = format!("{} is not in start.folders_universe", folder.repr());
            return refuse(full(&format!("start.folders[{i}]")), why);
        }
        if folders[..i].contains(folder) {
            return refuse(full("start.folders"), "duplicate folder");
        }
    }
    let at = |name: &str| start[name].text();
    for folder in universe {
        let name = format!("{}{folder}", at("folder_policy_prefix"));
        let to = [at("folder_policy_hive"), at("folder_policy_key"), &name];
        let shown = i64::from(folders.contains(folder));
        rows.push(reg_row("start.folders", to, Some((&dword, shown.into())))?);
    }
    let pins = dict! {"pinnedList" => &start["pins"]};
    rows.push(reg_row(
        "start.pins",
        [
            at("pins_policy_hive"),
            at("pins_policy_key"),
            "ConfigureStartPins",
        ],
        Some((&text, pins.json().compact(false, true).into())),
    )?);

    let xbox = &x["xbox"];
    if xbox["enable"].truthy() {
        for (name, feature) in feature_overrides(x) {
            if feature["enabled"].truthy() {
                let key = format!("{}\\{}", xbox["override_key"], feature["id"]);
                rows.push(reg_row(
                    &format!("xbox.feature_overrides.{name}"),
                    [xbox["override_hive"].text(), &key, "EnabledState"],
                    Some((&dword, xbox["override_state"].clone())),
                )?);
            }
        }
    }

    if let Some((name, profile)) = debloat_profile(x)? {
        for (section, hive) in base::DEBLOAT_HIVES {
            for (i, entry) in profile[*section].rows().iter().enumerate() {
                let owner = format!("debloat.profiles.{name}.{section}[{i}]");
                let to = [*hive, entry["key"].text(), entry["name"].text()];
                if to.contains(&"") {
                    return refuse(full(&owner), "needs key and name");
                }
                let write =
                    (!entry["delete"].truthy()).then(|| (&entry["type"], entry["data"].clone()));
                rows.push(reg_row(&owner, to, write)?);
            }
        }
    }

    let mut owners = HashMap::new();
    for row in &rows {
        let (hive, key, name) = (row["hive"].text(), row["key"].text(), row["name"].text());
        let field = row["kv_field"].to_string();
        let value = (hive, key.to_lowercase(), name.to_lowercase(), field);
        if let Some(owner) = owners.insert(value, row["owner"].text()) {
            let why = format!(
                "registry value {hive}\\{key}\\{name} already owned by {}",
                full(owner)
            );
            return refuse(full(row["owner"].text()), why);
        }
    }
    Ok(rows)
}

/// The debloat profile the SSOT selects, by name; None when debloating is off.
fn debloat_profile(x: &Value) -> Result<Option<(&str, &Value)>, SpecError> {
    let debloat = &x["debloat"];
    if !debloat["enable"].truthy() {
        return Ok(None);
    }
    let name = debloat["profile"].text();
    let profile = &debloat["profiles"][name];
    if profile.as_dict().is_none() {
        let key = full(&format!("debloat.profiles.{name}"));
        return refuse(key, "missing (selected by debloat.profile)");
    }
    Ok(Some((name, profile)))
}

/// [windows.xbox.xbox.feature_overrides], sorted by name.
fn feature_overrides(x: &Value) -> Vec<&(String, Value)> {
    let table = x["xbox"]["feature_overrides"].as_dict();
    let mut features: Vec<_> = table.into_iter().flat_map(Dict::items).collect();
    features.sort_unstable_by_key(|feature| &feature.0);
    features
}

fn feature_ids(x: &Value) -> Result<Vec<Value>, SpecError> {
    let mut ids = HashSet::new();
    let mut rows = Vec::new();
    for (name, feature) in feature_overrides(x) {
        let path = full(&format!("xbox.feature_overrides.{name}"));
        if feature.as_dict().is_none() {
            return refuse(path, "must be a table");
        }
        let Some(id) = feature["id"].as_int().filter(|id| *id > 0) else {
            return refuse(format!("{path}.id"), "must be a positive integer");
        };
        let Some(enabled) = feature["enabled"].as_bool() else {
            return refuse(format!("{path}.enabled"), "must be a boolean");
        };
        if !ids.insert(id) {
            return refuse(format!("{path}.id"), format!("duplicate feature id {id}"));
        }
        let group = feature.get("group").cloned().unwrap_or_else(|| "".into());
        rows.push(dict! {"name" => name, "id" => id, "enabled" => enabled, "group" => group});
    }
    Ok(rows)
}

/// The language tag `xx-YY` of a POSIX locale; `key` is the setting a refusal names.
fn lang_tag(locale: &Value, key: &Value) -> Outcome<String> {
    let shape = Regex::new(r"^([a-z]{2,3})[_-]([A-Za-z]{2})(?:\..*)?$")?;
    let Some(parts) = shape.captures(locale.text()) else {
        return Ok(refuse(key.text(), "locale must look like xx_YY[.charset]")?);
    };
    Ok(format!("{}-{}", &parts[1], parts[2].to_uppercase()))
}

/// One image serves VMs and bare metal: every guest-only piece names the PCI device it needs, so each later step
/// decides per device and never by the presence of a hypervisor, which nested virtualisation shows on bare metal too.
fn check_devices(x: &Value) -> Result<(), SpecError> {
    let tables = x["devices"].as_dict().into_iter().flat_map(Dict::items);
    let devices: Vec<_> = tables.filter(|row| row.1.as_dict().is_some()).collect();
    if devices.is_empty() {
        let why = r#"no [windows.xbox.devices.<name>] table (pci = ["VVVV:DDDD", ...])"#;
        return refuse(full("devices"), why);
    }
    let hex =
        |id: &str| id.len() == 4 && id.bytes().all(|c| matches!(c, b'0'..=b'9' | b'A'..=b'F'));
    let known = |id: &Value| {
        let parts = id.text().split_once(':');
        parts.is_some_and(|(vendor, device)| hex(vendor) && (device == "*" || hex(device)))
    };
    for (name, device) in &devices {
        let path = full(&format!("devices.{name}.pci"));
        let ids = device["pci"].rows();
        if ids.is_empty() {
            let why = r#"must be a non-empty list of "VVVV:DDDD" PCI ids"#;
            return refuse(path, why);
        }
        if let Some(id) = ids.iter().find(|id| !known(id)) {
            let why = r#"is not "VVVV:DDDD" (upper-case hex) or "VVVV:*""#;
            return refuse(path, format!("{} {why}", id.repr()));
        }
    }
    let tools = x["guest_tools"].as_dict().into_iter().flat_map(Dict::items);
    let mut pieces: Vec<_> = tools
        .filter(|tool| tool.1.as_dict().is_some())
        .map(|(name, tool)| (format!("guest_tools.{name}"), tool))
        .collect();
    pieces.push((
        "drivers.looking_glass_idd".into(),
        &x["drivers"]["looking_glass_idd"],
    ));
    for (path, piece) in pieces {
        let needs = full(&format!("{path}.required_device"));
        let device = piece["required_device"].text();
        if device.is_empty() {
            let why = "missing: every guest-only piece names the device it needs";
            return refuse(needs, why);
        }
        if !devices.iter().any(|known| known.0 == device) {
            let why = format!("{} is not a [windows.xbox.devices] table", repr(device));
            return refuse(needs, why);
        }
        if piece.get("install").is_some_and(|v| v.as_bool().is_none()) {
            return refuse(full(&format!("{path}.install")), "must be true or false");
        }
    }
    if x["guest_tools"]["looking_glass_host"]["install"].truthy() {
        let why = "must be false while the Looking Glass IDD is installed: one Looking Glass server per IVSHMEM device";
        return refuse(full("guest_tools.looking_glass_host.install"), why);
    }
    let task = x["provision"]["mirror_task"].text();
    if task.trim_matches(['/', '\\']).is_empty() {
        return refuse(full("provision.mirror_task"), "empty task name");
    }
    Ok(())
}

/// The accounts with their credentials.
fn users(x: &Value, resolved: &Value, logon_count: i64) -> Result<Value, SpecError> {
    let of = |name: &str| {
        let path = format!("users.{name}");
        let found = resolved.get(&path);
        found.ok_or_else(|| SpecError::new(full(&path), "missing"))
    };
    let (users, desktop) = (&x["users"], &x["users"]["desktop"]);
    let one_off = |account: &Value| account["password_ref"].text() == ONE_OFF_REF;
    let mut out = dict! {
        "computer_name" => of("computer_name_ref")?,
        "service_account" => dict! {"name" => of("service_account_ref")?},
        "desktop" => dict! {
            "name" => of("desktop.name_ref")?,
            "password" => of("desktop.password_ref")?,
            "display_name" => of("desktop.display_name_ref")?,
            "groups" => &desktop["groups"],
            "autologon" => &desktop["autologon"],
            "autologon_persistent" => &desktop["autologon_persistent"],
            "logon_count" => logon_count,
            "one_off" => one_off(desktop),
        },
        "builtin_administrator" => dict! {
            "password" => of("builtin_administrator.password_ref")?,
            "disable_at" => &users["builtin_administrator"]["disable_at"],
        },
    };
    if let (Some(admin), Some(out)) = (users.get("admin"), out.as_dict_mut()) {
        let groups = admin.get("groups").cloned();
        let account = dict! {
            "name" => of("admin.name_ref")?,
            "password" => of("admin.password_ref")?,
            "display_name" => of("admin.display_name_ref")?,
            "groups" => groups.unwrap_or_else(|| vec!["Administrators", "Remote Desktop Users"].into()),
            "autologon" => admin["autologon"].truthy(),
            "one_off" => one_off(admin),
        };
        out.insert("admin", account);
    }
    Ok(out)
}

/// The rendered spec of the merged SSOT. `layers` is recorded in it, `root` holds the sources it names, and `home` is
/// where the operator's SSH public keys are. `merged` may be traced: pass its trace, so that listing the references
/// does not count as reading every key.
pub fn render(
    merged: &Value,
    layers: &[PathBuf],
    root: &Path,
    home: &Path,
    trace: Option<&Trace>,
) -> Outcome<Value> {
    let x = merged.at(ROOT).filter(|x| x.as_dict().is_some());
    let x = x.ok_or_else(|| SpecError::new(ROOT, "missing"))?;
    for line in REQUIRED.lines() {
        let mut words = line.split(' ');
        let kind = words.next().unwrap_or_default();
        let keys: Vec<_> = words.map(|key| (key, kind)).collect();
        base::typecheck(x, &keys)?;
    }
    base::typecheck(x, portal_home::REQUIRED)?;
    let check = |ok: bool, key: &str, why: &str| if ok { Ok(()) } else { refuse(full(key), why) };
    check(
        base::GPU_MODES.contains(&x["drivers"]["gpu"].text()),
        "drivers.gpu",
        &format!(
            "must be one of ('{}',) (no GPU vendor package in the image)",
            base::GPU_MODES.join("', '")
        ),
    )?;
    check(
        x["spec_schema"].as_int() == Some(SCHEMA),
        "spec_schema",
        &format!("renderer understands schema {SCHEMA}"),
    )?;

    let mut resolved = Value::dict();
    for (path, target) in base::walk_refs(x, "", trace) {
        let credential = base::CREDENTIAL_REFS.contains(&path.as_str());
        let value = base::resolve_ref(merged, &path, &target, credential)?;
        if let Some(resolved) = resolved.as_dict_mut() {
            resolved.insert(path, value);
        }
    }

    for (i, component) in x["components"]["ship"].rows().iter().enumerate() {
        for field in ["name", "kind", "source"] {
            let path = format!("components.ship[{i}].{field}");
            check(!component[field].text().is_empty(), &path, "missing")?;
        }
    }
    let packages = x["store_hydrate"]["packages"].rows();
    for (i, package) in packages.iter().enumerate() {
        check(
            package["name"].truthy() && package["store_id"].truthy(),
            &format!("store_hydrate.packages[{i}]"),
            "needs name and store_id",
        )?;
    }

    let region = &x["settings"]["region"];
    let mapped = |table: &str, reference: &str, why: &str| {
        let name = &resolved[reference];
        let found = region[table].get(name.text()).filter(|v| v.truthy());
        let key = || full(&format!("settings.region.{table}.{name}"));
        found.ok_or_else(|| SpecError::new(key(), why))
    };
    let timezone = mapped(
        "timezone_map",
        "settings.region.timezone_ref",
        "no Windows timezone id for the SSOT timezone",
    )?;
    let input_locale = mapped(
        "keyboard_map",
        "settings.input.keyboard_ref",
        "no Windows input locale for the SSOT keyboard layout",
    )?;
    let ui_language = lang_tag(
        &resolved["settings.region.language_ref"],
        &region["language_ref"],
    )?;

    let logon_count = check_accounts(merged, x, &resolved)?;
    let users = users(x, &resolved, logon_count)?;
    let worker = &x["vm"]["worker"];
    check(
        base::WORKER_CREDENTIAL_SOURCES.contains(&worker["credential_source"].text()),
        "vm.worker.credential_source",
        &format!(
            "must be one of ('{}',)",
            base::WORKER_CREDENTIAL_SOURCES.join("', '")
        ),
    )?;
    check(
        !worker["gpu_passthrough"].truthy(),
        "vm.worker.gpu_passthrough",
        "the build worker never holds a GPU",
    )?;
    let port = &resolved["winrm.port_ref"];
    check(
        port.as_int().is_some_and(|port| 0 < port && port < 65536),
        "winrm.port_ref",
        "must resolve to a TCP port",
    )?;
    let from = &x["source"];
    let mut source: Dict = Dict::new();
    for (key, value) in from.as_dict().into_iter().flat_map(Dict::items) {
        if !key.ends_with("_ref") {
            source.insert(key, value);
        }
    }
    let language = lang_tag(&resolved["source.language_ref"], &from["language_ref"])?;
    source.insert("language", language.to_lowercase());

    let services = debloat_profile(x)?.and_then(|(_, profile)| profile.get("services"));
    let ssh = ssh_inputs(merged, x, &resolved, home)?;
    check_provision(x)?;
    portal_home::check_apps(x)?;
    check_devices(x)?;
    let features = feature_ids(x)?;
    let mut registry = build_registry(x)?;
    let portal_home = portal_home::check_portal_home(x, &resolved, root)?;
    let (identity, identity_registry) = render_identity(x, &resolved, root)?;
    let (shell, shell_registry) = render_shell(x, &resolved, merged, root)?;
    registry.extend(identity_registry);
    registry.extend(shell_registry);
    let winrm = dict! {
        "enable" => &x["winrm"]["enable"],
        "remote_address" => &x["winrm"]["remote_address"],
        "port" => port,
    };
    // The credentials are in `users` alone.
    if let Some(resolved) = resolved.as_dict_mut() {
        for path in base::CREDENTIAL_REFS {
            resolved.insert(*path, "<credential>");
        }
    }
    let layers: Vec<_> = layers.iter().map(|p| p.display().to_string()).collect();
    Ok(dict! {
        "schema" => SCHEMA,
        "layers" => layers,
        "spec" => x,
        "resolved" => resolved,
        "users" => users,
        "region" => dict! {"timezone" => timezone, "ui_language" => ui_language, "input_locale" => input_locale},
        "source" => source,
        "feature_overrides" => features,
        "registry" => registry,
        "identity" => identity,
        "shell" => shell,
        "debloat_services" => services.cloned().unwrap_or(Value::List(Vec::new())),
        "winrm" => winrm,
        "ssh" => ssh,
        "portal_home" => portal_home,
    })
}

/// The spec the image carries, which the GPU step and the in-guest provisioning read: no credential, names stay.
pub fn guest_projection(spec: &Value) -> Value {
    let mut out = spec.clone();
    if let Some(out) = out.as_dict_mut() {
        if let Some(users) = out.get_mut("users").and_then(Value::as_dict_mut) {
            let names: Vec<_> = users.keys().map(str::to_owned).collect();
            for name in names {
                let account = users.get_mut(&name).and_then(Value::as_dict_mut);
                account.map(|account| account.remove("password"));
            }
        }
        out.insert("projection", "guest");
    }
    out
}

/// The system's layers with `fragment` as the last of the vendor tier: a preview of a staged SSOT change.
fn layers_with_fragment(fragment: &str) -> Vec<PathBuf> {
    let named = |name: &str| {
        let value = env::var_os(name).filter(|value| !value.is_empty());
        value.map(PathBuf::from)
    };
    let vendor = named("MIOS_VENDOR_TOML").or_else(|| named("MIOS_TOML"));
    let dir = named("MIOS_VENDOR_TOML_D").unwrap_or_else(|| {
        let root = named("MIOS_TOML_ROOT").unwrap_or_else(|| "/".into());
        root.join("usr/lib/mios/mios.d")
    });
    let mut layers = base::layer_paths();
    let is_vendor = |path: &PathBuf| {
        path.parent() == Some(&dir)
            || vendor.as_ref().map_or_else(
                || path.ends_with("usr/share/mios/mios.toml"),
                |vendor| path == vendor,
            )
    };
    let tier = layers.iter().take_while(|path| is_vendor(path)).count();
    layers.insert(tier, fragment.into());
    layers
}

/// Render exactly these layers, lowest precedence first, or the system's.
pub fn render_layers(layers: Option<&[PathBuf]>) -> Outcome<Value> {
    let merged = base::load_merged(layers)?;
    let mut used = layers.map_or_else(base::layer_paths, <[PathBuf]>::to_vec);
    used.retain(|path| path.is_file());
    render(&merged, &used, &base::tree(), &operator_home(), None)
}

const USAGE: &str = "\
usage: render_spec.py [-h] [--layers TOML [TOML ...] | --with-fragment TOML]
                      (--out JSON | --check | --write-oem-logo |
                      --check-fixture ROOT | --portal-home-config JSON)
                      [--pack DIR] [--portal-dir WINPATH]";
const HELP: &str = "\
Render [windows.xbox] from the layered SSOT into xbox-spec.json.

options:
  -h, --help            show this help message and exit
  --layers TOML [TOML ...]
                        explicit layer files, lowest precedence first
  --with-fragment TOML  default layers plus this staged fragment as the top
                        vendor layer
  --out JSON            write xbox-spec.json here (mode 0600)
  --check               validate only; write nothing
  --write-oem-logo      regenerate the tracked OEM logo projection
  --check-fixture ROOT  verify ROOT's tracked OEM logo projection against its
                        render
  --portal-home-config JSON
                        write the register script's inputs (portal-home.json)
                        for a live host; needs --pack
  --pack DIR            mios-portal-winpack build output (manifest.json +
                        app/)
  --portal-dir WINPATH  where the Portal app folder is on that host (default
                        [windows.xbox.portal_home].portal_dir)";

#[derive(Default)]
struct Args<'a> {
    layers: Option<Vec<PathBuf>>,
    fragment: Option<&'a str>,
    /// The one output asked for: its option and that option's value.
    output: (&'a str, &'a str),
    pack: Option<&'a str>,
    portal_dir: Option<&'a str>,
}

fn parse(args: &[String]) -> Result<Args<'_>, String> {
    let mut out = Args::default();
    let mut rest = args.iter().map(String::as_str).peekable();
    while let Some(arg) = rest.next() {
        let (name, given) = match arg.split_once('=') {
            Some((name, value)) if name.starts_with("--") => (name, Some(value)),
            _ => (arg, None),
        };
        let mut value = || {
            given
                .or_else(|| rest.next_if(|next| !next.starts_with('-')))
                .ok_or_else(|| {
                    let least = if name == "--layers" { "at least " } else { "" };
                    format!("argument {name}: expected {least}one argument")
                })
        };
        match name {
            "--layers" => {
                let mut layers = vec![value()?.into()];
                while let (None, Some(next)) = (given, rest.next_if(|next| !next.starts_with('-')))
                {
                    layers.push(next.into());
                }
                out.layers = Some(layers);
            }
            "--with-fragment" => out.fragment = Some(value()?),
            "--pack" => out.pack = Some(value()?),
            "--portal-dir" => out.portal_dir = Some(value()?),
            "--out"
            | "--check-fixture"
            | "--portal-home-config"
            | "--check"
            | "--write-oem-logo" => {
                let before = out.output.0;
                if !before.is_empty() && before != name {
                    return Err(format!(
                        "argument {name}: not allowed with argument {before}"
                    ));
                }
                let flag = name == "--check" || name == "--write-oem-logo";
                if flag && given.is_some() {
                    return Err(format!("argument {name}: ignored explicit argument"));
                }
                out.output = (name, if flag { "" } else { value()? });
            }
            _ => return Err(format!("unrecognized arguments: {arg}")),
        }
    }
    let staged = out.layers.is_some() || out.fragment.is_some();
    let why = if out.layers.is_some() && out.fragment.is_some() {
        "argument --with-fragment: not allowed with argument --layers"
    } else {
        match out.output.0 {
            "" => "one of the arguments --out --check --write-oem-logo --check-fixture --portal-home-config is required",
            "--portal-home-config" if out.pack.is_none() => {
                "--portal-home-config needs --pack DIR (the Portal app's mios-portal-winpack output)"
            }
            "--portal-home-config" => return Ok(out),
            _ if out.pack.is_some() || out.portal_dir.is_some() => {
                "--pack and --portal-dir go with --portal-home-config"
            }
            "--write-oem-logo" | "--check-fixture" if staged => {
                "OEM logo projections use the checked tree's vendor SSOT; --layers and --with-fragment are image inputs"
            }
            _ => return Ok(out),
        }
    };
    Err(why.into())
}

/// 0 done, 2 the SSOT or the command line is wrong (the key is named), 1 anything else.
fn main(args: &[String]) -> i32 {
    quiet_pipe();
    if args.iter().any(|arg| arg == "-h" || arg == "--help") {
        println!("{USAGE}\n\n{HELP}");
        return 0;
    }
    let args = match parse(args) {
        Ok(args) => args,
        Err(why) => {
            eprintln!("{USAGE}\nrender_spec.py: error: {why}");
            return 2;
        }
    };
    let logo = ["--write-oem-logo", "--check-fixture"].contains(&args.output.0);
    act(args).unwrap_or_else(|e| {
        eprintln!("render_spec: {e}");
        if logo || e.is::<SpecError>() {
            2
        } else {
            1
        }
    })
}

fn act(args: Args) -> Outcome<i32> {
    let (output, target) = args.output;
    let unwritten = |e: std::io::Error| format!("cannot write {target}: {e}");
    let layers = match args.fragment {
        Some(path) if !Path::new(path).is_file() => {
            return Err(format!("no such fragment: {path}").into())
        }
        Some(path) => Some(layers_with_fragment(path)),
        None => args.layers,
    };
    match output {
        "--write-oem-logo" => {
            for path in write_oem_logo_projection(&base::tree())? {
                eprintln!("render_spec: wrote {path}");
            }
        }
        "--check-fixture" => {
            let problems = check_oem_logo_projection(&std::path::absolute(target)?)?;
            for problem in &problems {
                eprintln!("render_spec: {problem}");
            }
            if !problems.is_empty() {
                return Ok(1);
            }
            eprintln!("render_spec: the OEM logo projection matches its render");
        }
        "--portal-home-config" => {
            let merged = base::load_merged(layers.as_deref())?;
            let record = portal_home::portal_home_record(&merged, &base::tree())?;
            let pack = Path::new(args.pack.unwrap_or_default());
            let manifest = portal_home::read_portal_pack(pack, false)?;
            let config = portal_home::portal_home_config(&record, &manifest, args.portal_dir, "")?;
            if let Some(dir) = Path::new(target).parent() {
                fs::create_dir_all(dir).map_err(unwritten)?;
            }
            fs::write(target, config.json().pretty(2, true, true) + "\n").map_err(unwritten)?;
            let app = &config["aumid"];
            eprintln!("render_spec: wrote {target} (home app {app})");
        }
        _ => {
            let spec = render_layers(layers.as_deref())?;
            let rows = spec["registry"].rows().len();
            if output == "--check" {
                eprintln!("render_spec: ok ({rows} registry items)");
                return Ok(0);
            }
            let text = spec.json().pretty(2, true, true) + "\n";
            base::write_atomic(Path::new(target), &text).map_err(unwritten)?;
            let features = spec["feature_overrides"].rows().len();
            eprintln!(
                "render_spec: wrote {target} ({rows} registry items, {features} feature toggles)"
            );
        }
    }
    Ok(0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::xbox::testing;
    use std::sync::Arc;

    fn rendered(merged: &Value, trace: &Trace) -> Outcome<Value> {
        testing::render(merged, Some(trace))
    }

    #[test]
    fn the_repository_ssot_renders() {
        let merged = testing::merged(
            r#"
            [windows.xbox.registry_map."vm.name"]
            hive = "SOFTWARE"
            key = 'Test\Key'
            name = "Field"
            type = "REG_SZ"
            kv_field = "F"
            when = "winrm.enable"
            [windows.xbox.xbox.feature_overrides.a_first]
            id = 9
            enabled = true
            [windows.xbox]
            unused = 1
            unused_ref = "identity.hostname"
            vm.name = "box"
            winrm.enable = true
            preferences.task_view_button = 0
            [windows.xbox.xbox]
            enable = true
            auto_hdr = 0
            override_key = 'O'
            override_hive = "SYSTEM"
            override_state = 2
            "#,
        );
        let trace = Arc::new(Trace::default());
        let spec = rendered(&merged.clone().traced("", &trace), &trace).unwrap();
        // Listing the references is not a use of every key.
        let read = trace.read();
        let read = |key: &str| read.contains(&full(key));
        assert!(read("preferences.taskbar_align") && read("winrm.port_ref"));
        assert!(!read("unused") && !read("unused_ref"));
        assert_eq!(spec["spec"], merged["windows"]["xbox"]);
        assert_eq!(spec["layers"], testing::LAYERS.to_vec().into());
        assert_eq!(
            spec["feature_overrides"].rows()[0].repr(),
            "{'name': 'a_first', 'id': 9, 'enabled': True, 'group': ''}"
        );
        for row in [
            dict! {"owner" => "vm.name", "hive" => "SOFTWARE", "key" => r"Test\Key", "name" => "Field",
            "type" => "REG_SZ", "data" => "box", "kv_field" => "F"},
            dict! {"owner" => "xbox.feature_overrides.a_first", "hive" => "SYSTEM", "key" => r"O\9",
            "name" => "EnabledState", "type" => "REG_DWORD", "data" => 2},
        ] {
            assert!(spec["registry"].rows().contains(&row), "{}", row.repr());
        }
        for (name, field) in [
            ("ShowTaskViewButton", Value::Null),
            ("DirectXUserGlobalSettings", "AutoHDREnable".into()),
        ] {
            let rows = spec["registry"].rows().iter();
            let rows: Vec<_> = rows.filter(|row| row["name"].text() == name).collect();
            assert_eq!(rows.len(), 1, "{name}");
            assert_eq!(
                (&rows[0]["data"], &rows[0]["kv_field"]),
                (&Value::Int(0), &field)
            );
        }

        // Only `users` holds a password, and the image's copy holds none.
        let password = spec["users"]["desktop"]["password"].text();
        assert!(password.len() > 8);
        for path in base::CREDENTIAL_REFS {
            assert_eq!(spec["resolved"][*path].text(), "<credential>");
        }
        let guest = guest_projection(&spec);
        assert_eq!(guest["projection"].text(), "guest");
        assert!(!guest.json().dumps(true, true).contains(password));
        assert_eq!(
            guest["users"]["desktop"]["name"],
            spec["users"]["desktop"]["name"]
        );
    }

    #[test]
    fn a_bad_setting_is_named() {
        for (extra, named, why) in [
            ("preferences.taskbar_align = true", "preferences.taskbar_align", "must be an integer"),
            ("shell.execution_policy = 'Bypass'", "shell.execution_policy", "never a machine-wide Bypass"),
            ("users.desktop.password_ref = 'identity.gone'", "users.desktop.password_ref", "missing key identity.gone"),
            (
                "[locale]\ntimezone = 'Mars/Olympus_Mons'",
                "settings.region.timezone_map.Mars/Olympus_Mons",
                "no Windows timezone id",
            ),
            ("shell.font_ref = 'no.such'", "shell.font_ref", "references missing key no.such"),
            ("drivers.gpu = 'x'", "drivers.gpu", "must be one of"),
            ("vm.worker.gpu_passthrough = true", "vm.worker.gpu_passthrough", "never holds a GPU"),
            ("settings.rdp.allow_new = 1", "settings.rdp.allow_new", "no registry_map entry"),
            ("start.folders = ['Nope']", "start.folders[0]", "'Nope' is not in start.folders_universe"),
            ("start.folders = ['Settings', 'Settings']", "start.folders", "duplicate folder"),
            ("xbox.feature_overrides.q = { id = 0, enabled = true }", "xbox.feature_overrides.q.id", "positive"),
            ("xbox.feature_overrides.q = { id = 59765208, enabled = true }", "xbox.feature_overrides.xbox_full_screen_experience_59765208.id", "duplicate feature id 59765208"),
            ("provision.first_logon_commands = true", "provision.first_logon_commands", "must be false"),
            ("provision.network_category = 'Public'", "provision.network_category", "must be one of"),
            ("ssh.install = 'online'", "ssh.install", "must be"),
            ("services.MiOS-FhsSync.component = 'not-shipped'", "services.MiOS-FhsSync.component", "must name a components.ship entry"),
            ("tasks.MiOS-OsControl.run_as = 'admin'", "tasks.MiOS-OsControl.run_as", "must be one of"),
            (
                "tasks.MiOS-AgentRelay = { component = 'mios-agent-relay', run_as = 'system', trigger = 'startup' }",
                "tasks.MiOS-AgentRelay.component",
                "per-request",
            ),
            (
                "services.MiOS-AgentRelay = { component = 'mios-agent-relay', host = 'self', args = '', display = 'x' }",
                "services.MiOS-AgentRelay.component",
                "per-request",
            ),
            ("debloat = { enable = true, profile = 'q' }", "debloat.profiles.q", "missing"),
            ("devices.q.pci = ['1af4:1110']", "devices.q.pci", "'1af4:1110' is not \"VVVV:DDDD\""),
            ("guest_tools.winfsp.required_device = 'q'", "guest_tools.winfsp.required_device", "'q' is not a"),
            ("guest_tools.looking_glass_host.install = true", "guest_tools.looking_glass_host.install", "one Looking Glass server per IVSHMEM device"),
            (
                "registry_map.'vm.name' = { hive = 'SAM', key = 'a', name = 'b', type = 'REG_SZ' }",
                "vm.name",
                "unknown hive 'SAM'",
            ),
            (
                "registry_map.'settings.rdp.allow_camera'.policy = 'Q'",
                "registry_map.settings.rdp.allow_camera",
                "Q is not a TerminalServer.admx policy",
            ),
            (
                "registry_map.'settings.rdp.allow_location'.name = 'fDisableLocation'",
                "registry_map.settings.rdp.allow_location",
                "writes fDisableLocationRedir, not fDisableLocation",
            ),
            (
                "registry_map.'settings.rdp.allow_camera'.name = 'fDisableCam'",
                "registry_map.settings.rdp.allow_camera",
                "writes fDisableCameraRedir, not fDisableCam",
            ),
            (
                "settings.rdp.allow_camera = 2",
                "registry_map.settings.rdp.allow_camera",
                "the policy's values are 1 (Enabled) and 0 (Disabled)",
            ),
            (
                "registry_map.'vm.name' = { hive = 'SYSTEM', key = 'a', name = 'b', type = 'REG_SZ' }
                 registry_map.'vm.pool' = { hive = 'SYSTEM', key = 'A', name = 'B', type = 'REG_SZ' }",
                "vm.pool",
                "already owned by windows.xbox.vm.name",
            ),
        ] {
            let merged = testing::merged(&format!("[windows.xbox]\n{extra}"));
            let error = rendered(&merged, &Trace::default()).unwrap_err();
            let error = error.downcast::<SpecError>().unwrap();
            assert_eq!(error.key, full(named));
            assert!(error.why.contains(why), "{error}");
        }
        let (mut merged, clipboard) = (testing::live().0, "settings.rdp.allow_clipboard");
        let map = testing::at_mut(&mut merged, "windows.xbox.registry_map");
        let row = map.as_dict_mut().unwrap().get_mut(clipboard).unwrap();
        row.as_dict_mut().unwrap().remove("policy");
        let error = rendered(&merged, &Trace::default()).unwrap_err();
        let error = error.downcast::<SpecError>().unwrap();
        assert_eq!(error.key, full(&format!("registry_map.{clipboard}")));
        assert!(error
            .why
            .contains("without naming its TerminalServer.admx policy"));
    }

    /// The feature ids the first MiOS-Xbox image had: the operator decided that all of them stay on.
    const SHIPPED: &str = "\
        35262205 35620393 35620394 38664959 38679741 39258685 40268500 40729001 40950262 41040327 41118774 \
        41355275 41356296 41863571 42105254 42106010 42250125 42550315 42589465 42592269 42941381 43693406 \
        44950080 45596742 45624564 45690266 45703317 46107637 47123936 47205210 47370305 47448915 47622034 \
        48064775 48433719 48546544 48655351 49059846 49221331 49256040 49381526 49402389 49615568 49793372 \
        49820095 50564196 50730971 50902630 52580392 53343270 53397005 54792954 55120633 55305888 55324166 \
        55345819 55390938 55495322 55844454 55994763 56784836 57048216 57048218 57048226 57048231 57048237 \
        57118881 57156807 57259990 57645315 57703775 57739723 57741219 57882334 57900749 57941090 58182453 \
        58324036 58381341 58383338 58423575 58527096 58536988 58680439 58778013 58938944 58978959 58988972 \
        58989002 58989021 58989070 59100632 59162732 59193521 59203365 59213523 59265307 59270880 59275076 \
        59339532 59359094 59673297 59765208 59800000 59982341 60063638 60124892 60233104 60786016";

    /// What is wrong with the feature list and the research settings, each named by its key.
    fn catalogue_problems(merged: &Value) -> Vec<String> {
        let x = &merged["windows"]["xbox"];
        let sources = &x["research"]["sources"];
        let sourced = |row: &Value| {
            let mut names = row["sources"].rows().iter();
            names.all(|name| sources.get(name.text()).is_some())
        };
        let mut wrong = Vec::new();
        let mut on = HashSet::new();
        for (key, feature) in feature_overrides(x) {
            let id = feature["id"].to_string();
            let stem = key.strip_suffix(&format!("_{id}")).unwrap_or_default();
            let vague = ["shell_2026", "bundle_", "base_rollout"];
            let sure = ["dictionary", "community", "unverified"];
            for (ok, what) in [
                (
                    !stem.is_empty() && !vague.iter().any(|v| stem.starts_with(v)),
                    "name",
                ),
                (!feature["desc"].text().trim().is_empty(), "desc"),
                (feature["group"].truthy(), "group"),
                (feature["enabled"].as_bool().is_some(), "enabled"),
                (sure.contains(&feature["confidence"].text()), "confidence"),
                (feature["sources"].truthy() && sourced(feature), "sources"),
            ] {
                if !ok {
                    wrong.push(format!("{key}: {what}"));
                }
            }
            if feature["enabled"] == Value::Bool(true) {
                on.insert(id);
            }
        }
        let off = SHIPPED.split(' ').filter(|id| !on.contains(*id));
        wrong.extend(off.map(|id| format!("{id} is off or gone")));
        let settings = x["research"]["settings"].as_dict().unwrap();
        for (key, row) in settings.items() {
            let fields = ["enabled", "method", "target", "desc", "sources"];
            if fields.iter().any(|field| row.get(field).is_none()) || !sourced(row) {
                wrong.push(format!("settings.{key}"));
            }
        }
        wrong
    }

    #[test]
    fn the_feature_catalogue_is_whole_and_sourced() {
        let (merged, _) = testing::live();
        assert_eq!(SHIPPED.split(' ').count(), 109);
        assert_eq!(catalogue_problems(&merged), Vec::<String>::new());
        let of = |id: i64| {
            let rows = feature_overrides(&merged["windows"]["xbox"]).into_iter();
            let mut rows = rows.filter(|row| row.1["id"].as_int() == Some(id));
            rows.next().unwrap()
        };
        assert_eq!(of(42550315).1["name"].text(), "RunInPlaceUpgrade");
        assert_eq!(of(55305888).1["name"].text(), "KnowYourPC_W11FAQList");
        // Low latency profile on; taskbar position is the spec's own; Auto SR needs an NPU, which no VM has.
        let on = [60716524, 59213768, 49579327].map(|id| of(id).1["enabled"].truthy());
        assert_eq!(on, [true, false, false]);
        let rows = feature_overrides(&merged["windows"]["xbox"]).into_iter();
        let added = rows.filter(|row| row.1["group"].text() == "research_2026");
        assert!(added.count() >= 20);

        let table = "windows.xbox.xbox.feature_overrides";
        let key = |id| format!("{table}.{}", of(id).0);
        let gone = Value::Null;
        for (path, value, want) in [
            (key(58989070), gone, "58989070 is off or gone"),
            (
                format!("{}.enabled", key(59765208)),
                false.into(),
                "59765208 is off or gone",
            ),
            (
                format!("{}.desc", key(42592269)),
                " ".into(),
                "taskbar_end_task_42592269: desc",
            ),
            (
                format!("{}.sources", key(42592269)),
                vec!["nowhere"].into(),
                "taskbar_end_task_42592269: sources",
            ),
            (
                format!("{table}.shell_2026_47205210"),
                of(47205210).1.clone(),
                "shell_2026_47205210: name",
            ),
        ] {
            let mut bad = merged.clone();
            testing::set(&mut bad, &path, value);
            assert!(catalogue_problems(&bad).iter().any(|p| p == want), "{want}");
        }
    }

    #[test]
    fn a_standard_desktop_user_signs_in_and_never_an_administrator() {
        let (merged, doc) = testing::live();
        let users = &doc["users"];
        let desktop = &users["desktop"];
        assert_eq!(desktop["name"].text(), "mios-fixture");
        assert_eq!(desktop["logon_count"], Value::Int(9_999_999));
        for flag in ["autologon", "autologon_persistent", "one_off"] {
            assert_eq!(desktop[flag], Value::Bool(true), "{flag}");
        }
        assert!(["Users", "Administrators"].contains(&desktop["groups"].rows()[0].text()));
        assert_eq!(users["admin"]["groups"].rows()[0].text(), "Administrators");
        let service = users["service_account"]["name"].text();
        assert_ne!(service.to_lowercase(), "mios-fixture");
        let builtin = &users["builtin_administrator"];
        assert_eq!(builtin["disable_at"].text(), "finalize");

        // Its passwords are this build's own: no layer supplies one, and the next build has others.
        let mut bare = merged;
        let identity = testing::at_mut(&mut bare, "identity")
            .as_dict_mut()
            .unwrap();
        for key in ["default_password", "admin_password"] {
            identity.remove(key);
        }
        let again = [0; 2].map(|_| testing::render(&bare, None).unwrap());
        for role in ["desktop", "builtin_administrator"] {
            let [a, b] = [0, 1].map(|at| again[at]["users"][role]["password"].text());
            assert!(!a.is_empty() && !b.is_empty() && a != b, "{role}");
        }

        // Once a layer supplies the password, a refusal never repeats it.
        const NAMED: &str =
            "[windows.xbox.users.desktop]\npassword_ref = 'identity.default_password'\n";
        let named = |extra: &str| testing::merged(&format!("{NAMED}{extra}"));
        let mut empty = named("");
        testing::render(&empty, None).unwrap();
        testing::set(&mut empty, "identity.default_password", "");
        for (merged, why) in [
            (
                named("name_ref = 'autounattend.service.svc_user'"),
                "resolves to the service account",
            ),
            (
                named("autologon_persistent = false"),
                "autologon_persistent",
            ),
            (
                named("[autounattend]\nautologon_user = 'mios-sudo'"),
                "identity/autounattend",
            ),
            (named("[identity]\nusername = 'Administrator'"), "RID 500"),
            (empty, "identity.default_password"),
        ] {
            let error = testing::render(&merged, None).unwrap_err().to_string();
            assert!(error.contains(why), "{error}");
            assert!(!error.contains("Fixture-Only-Pw-7x!"));
        }
    }

    #[test]
    fn the_command_line_takes_one_output_and_its_own_options() {
        let parse = |line: &str| {
            let args: Vec<_> = line.split_whitespace().map(str::to_owned).collect();
            super::parse(&args)
                .map(|args| (args.layers.map_or(0, |l| l.len()), args.output.0.to_owned()))
        };
        assert_eq!(parse("--layers a b --check"), Ok((2, "--check".into())));
        assert_eq!(parse("--out=x --layers=a"), Ok((1, "--out".into())));
        for (line, why) in [
            ("", "is required"),
            ("--layers --check", "expected"),
            ("--check --out x", "not allowed with argument --check"),
            ("--check --layers a --with-fragment b", "not allowed"),
            ("--check --pack a", "go with --portal-home-config"),
            ("--portal-home-config a", "needs --pack"),
            ("--write-oem-logo --layers a", "image inputs"),
            ("--check-fixture . --layers a", "vendor SSOT"),
            ("--check-fixture . --with-fragment a", "vendor SSOT"),
            ("--check --bogus", "unrecognized"),
        ] {
            assert!(parse(line).unwrap_err().contains(why), "{line}");
        }
    }

    #[test]
    fn the_shipped_settings_render_as_meant() {
        let (merged, doc) = testing::live();
        let (x, rows) = (&doc["spec"], doc["registry"].rows());
        let data = |name: &str| {
            let found: Vec<_> = rows
                .iter()
                .filter(|row| row["name"].text() == name)
                .collect();
            assert_eq!(found.len(), 1, "{name}");
            found[0]["data"].clone()
        };
        let folders = ["PersonalFolder", "Network", "FileExplorer", "Settings"];
        for (key, want) in [
            ("preferences.taskbar_align", Value::Int(1)),
            ("start.folders", folders.to_vec().into()),
            ("start.taskbar_pins", Value::List(vec![])),
            ("drivers.gpu", "detect".into()),
            ("vm.name", "mios-xbox".into()),
            ("vm.worker.name", "mios-xbox-worker".into()),
            ("vm.worker.gpu_passthrough", false.into()),
            (
                "drivers.looking_glass_idd.required_device",
                "ivshmem".into(),
            ),
        ] {
            assert_eq!(x.at(key), Some(&want), "{key}");
        }
        assert_eq!(data("TaskbarAl"), Value::Int(1));
        assert_eq!(data("SearchboxTaskbarMode"), Value::Int(0));
        assert_eq!(data("ConfigureStartPins").text(), r#"{"pinnedList":[]}"#);
        let of = |folder: &str| data(&format!("AllowPinnedFolder{folder}"));
        for folder in x["start"]["folders_universe"].rows() {
            let shown = folders.contains(&folder.text());
            assert_eq!(of(folder.text()), Value::Int(shown.into()), "{folder}");
        }
        assert_eq!(
            [of("Downloads"), of("Documents")],
            [Value::Int(0), Value::Int(0)]
        );

        for (path, target) in base::walk_refs(x, "", None) {
            if !base::CREDENTIAL_REFS.contains(&path.as_str()) {
                assert_eq!(doc["resolved"].get(&path), merged.at(&target), "{path}");
            }
        }
        // The image bakes no password: each account has one made for this render.
        let users = &doc["users"];
        let (desktop, admin) = (&users["desktop"], &users["builtin_administrator"]);
        assert_eq!(desktop["name"], merged["identity"]["username"]);
        assert_eq!(desktop["one_off"], Value::Bool(true));
        assert_eq!(admin["disable_at"].text(), "finalize");
        assert_ne!(desktop["password"], admin["password"]);
        for account in [desktop, admin] {
            let password = account["password"].text();
            assert_ne!(account["password"], merged["identity"]["default_password"]);
            assert_eq!(password.len(), 24);
            for kind in [char::is_uppercase, char::is_lowercase, char::is_numeric] {
                assert!(password.contains(kind));
            }
        }

        let features = doc["feature_overrides"].rows();
        for id in [58989070, 59765208] {
            assert!(
                features.iter().any(|row| row["id"] == Value::Int(id)),
                "{id}"
            );
        }
        let written = rows
            .iter()
            .filter(|row| row["name"].text() == "EnabledState");
        let written: HashSet<_> = written
            .map(|row| row["key"].text().rsplit('\\').next().unwrap().to_owned())
            .collect();
        let on = features.iter().filter(|row| row["enabled"].truthy());
        assert_eq!(written, on.map(|row| row["id"].to_string()).collect());

        let text = x.json().dumps(false, true);
        let pin = Regex::new(r#""(build|version|[a-z_]*_version)": "\d"#).unwrap();
        assert!(!text.contains("stable-virtio") && !pin.is_match(&text));
        let devices = &x["devices"];
        for device in ["virtio", "virtio_serial", "viofs", "ivshmem"] {
            assert!(devices[device].as_dict().is_some(), "{device}");
        }
        assert!(devices["ivshmem"]["pci"]
            .rows()
            .contains(&"1AF4:1110".into()));
        for (name, tool) in x["guest_tools"].as_dict().unwrap().items() {
            assert_eq!(tool.get("version"), None, "{name}");
            let device = &devices[tool["required_device"].text()];
            assert!(device.as_dict().is_some(), "{name}");
        }
        assert!(x["provision"]["mirror_task"].text().starts_with("MiOS\\"));
    }

    #[test]
    fn a_missing_or_blank_setting_is_named() {
        let (merged, _) = testing::live();
        let refused = |merged: Value, key: &str| {
            let error = testing::render(&merged, None).unwrap_err();
            assert_eq!(error.downcast::<SpecError>().unwrap().key, key);
        };
        for (table, key) in [
            ("preferences", "taskbar_align"),
            ("guest_tools.qemu_ga", "required_device"),
        ] {
            let (mut merged, table) = (merged.clone(), full(table));
            let rows = testing::at_mut(&mut merged, &table).as_dict_mut();
            rows.unwrap().remove(key).unwrap();
            refused(merged, &format!("{table}.{key}"));
        }
        let mut bare = merged.clone();
        let record = &merged["windows"]["xbox"]["devices"]["record"];
        testing::set(&mut bare, &full("devices"), dict! {"record" => record});
        refused(bare, &full("devices"));
        // A layer that names a password again must supply one.
        let mut blank = merged.clone();
        let (key, setting) = (
            "identity.default_password",
            full("users.desktop.password_ref"),
        );
        testing::set(&mut blank, &setting, key);
        testing::set(&mut blank, key, "");
        refused(blank, key);
    }
}
