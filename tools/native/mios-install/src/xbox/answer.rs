// AI-hint: Renders the Xbox image's unattend answer file and offline registry text from the rendered xbox-spec.json, and holds the error, constants and file helpers the payload modules share.
// AI-related: usr/libexec/mios/win/xbox/answer.py, usr/share/mios/windows/build/New-MiOSXboxImage.ps1, tools/native/mios-install/src/xbox/setup_script.rs, tools/native/mios-install/src/xbox/stage.rs
use super::{base::RID500_NAMES, value::Value, xml::Element};
use crate::dict;
use std::{
    fmt,
    fs::{self, OpenOptions, Permissions},
    io::{self, Write},
    os::unix::fs::{OpenOptionsExt, PermissionsExt},
    path::Path,
};

pub const TOOLS: &[mios_runtime::Tool] = &[];

pub const UNS: &str = "urn:schemas-microsoft-com:unattend";
pub const WCM: &str = "http://schemas.microsoft.com/WMIConfig/2002/State";
/// Microsoft's component public key token.
pub const PKT: &str = "31bf3856ad364e35";
/// Where the image build loads each offline hive under HKLM.
pub const OFFLINE_MOUNT: &[(&str, &str)] = &[
    ("SOFTWARE", "MiOS_SW"),
    ("SYSTEM", "MiOS_SYS"),
    ("DEFAULT_USER", "MiOS_DEFU"),
];
/// The spec names groups in English; membership goes by SID, so it holds in any Windows language.
pub const GROUP_SIDS: &[(&str, &str)] = &[
    ("administrators", "S-1-5-32-544"),
    ("users", "S-1-5-32-545"),
    ("remote desktop users", "S-1-5-32-555"),
    ("remote management users", "S-1-5-32-580"),
    ("performance log users", "S-1-5-32-559"),
];
pub const INSTALLER_ROLES: &[&str] = &[
    "virtio_guest_tools",
    "spice_vdagent",
    "qemu_ga",
    "winfsp",
    "webview2",
    "looking_glass_host",
    "looking_glass_idd",
    "pwsh",
];
pub const SETUP_SCRIPT: &str = "mios-xbox-setup.ps1";
pub const PS_EXE: &str = r"%SystemRoot%\System32\WindowsPowerShell\v1.0\powershell.exe";
pub const STATE_DIR: &str = "ProgramData/MiOS";
/// Below the tree root.
pub const PROVISION_SCRIPT: &str = "usr/share/mios/windows/build/MiOS-Xbox.Provision.ps1";

/// A spec value or build input the payload needs is missing or malformed: named, never a secret.
#[derive(Clone, Debug, PartialEq)]
pub struct PayloadError(pub String);

impl fmt::Display for PayloadError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for PayloadError {}

type Result<T> = std::result::Result<T, PayloadError>;

fn fail<T>(why: impl Into<String>) -> Result<T> {
    Err(PayloadError(why.into()))
}

/// A key of the [windows.xbox] table that must be there.
pub fn req<'a>(x: &'a Value, dotted: &str) -> Result<&'a Value> {
    x.at(dotted)
        .ok_or_else(|| PayloadError(format!("windows.xbox.{dotted}: missing in xbox-spec.json")))
}

/// A key of the whole document that must be there.
fn top<'a>(doc: &'a Value, dotted: &str) -> Result<&'a Value> {
    doc.at(dotted)
        .ok_or_else(|| PayloadError(format!("{dotted}: missing in xbox-spec.json")))
}

fn list<'a>(value: &'a Value, what: &str) -> Result<&'a [Value]> {
    value
        .as_list()
        .ok_or_else(|| PayloadError(format!("{what}: not a list in xbox-spec.json")))
}

fn int(value: &Value, what: &str) -> Result<i64> {
    match value {
        Value::Int(value) => Some(*value),
        Value::Bool(value) => Some(i64::from(*value)),
        Value::Str(text) => text.trim().parse().ok(),
        _ => None,
    }
    .ok_or_else(|| PayloadError(format!("{what}: not an integer")))
}

/// A Windows path as one relative to the system drive, with forward slashes.
pub fn win_rel(path: &str) -> String {
    let below = match path.as_bytes() {
        [drive, b':', ..] if drive.is_ascii_alphabetic() => &path[2..],
        _ => path,
    };
    below.replace('\\', "/").trim_start_matches('/').to_owned()
}

pub fn crlf(text: &str) -> Vec<u8> {
    text.replace("\r\n", "\n")
        .replace('\n', "\r\n")
        .into_bytes()
}

/// Replace `path` with `data`, making its directories. The file has `mode` before it holds any data.
pub fn write(path: &Path, data: &[u8], mode: u32) -> io::Result<()> {
    if let Some(dir) = path.parent() {
        fs::create_dir_all(dir)?;
    }
    let mut tmp = path.as_os_str().to_owned();
    tmp.push(".tmp");
    let mut file = OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .mode(mode)
        .open(&tmp)?;
    let done = file
        .set_permissions(Permissions::from_mode(mode))
        .and_then(|()| file.write_all(data))
        .and_then(|()| file.sync_all())
        .and_then(|()| fs::rename(&tmp, path));
    if done.is_err() {
        let _ = fs::remove_file(&tmp);
    }
    done
}

fn ns(tag: &str) -> String {
    format!("{{{UNS}}}{tag}")
}

fn el<'a>(parent: &'a mut Element, tag: &str) -> &'a mut Element {
    parent.sub(&ns(tag), &[])
}

/// One child with text for each row, in order.
fn leaves(parent: &mut Element, rows: Value) {
    for (tag, value) in rows.as_dict().into_iter().flat_map(|rows| rows.items()) {
        el(parent, tag).text = match value {
            Value::Null => String::new(),
            Value::Bool(value) => value.to_string(),
            value => value.to_string(),
        };
    }
}

fn pass<'a>(root: &'a mut Element, name: &str) -> &'a mut Element {
    root.sub(&ns("settings"), &[("pass", name)])
}

fn component<'a>(settings: &'a mut Element, name: &str, arch: &str) -> &'a mut Element {
    let attrs = [
        ("name", name),
        ("processorArchitecture", arch),
        ("publicKeyToken", PKT),
        ("language", "neutral"),
        ("versionScope", "nonSxS"),
    ];
    settings.sub(&ns("component"), &attrs)
}

fn added<'a>(parent: &'a mut Element, tag: &str) -> &'a mut Element {
    parent.sub(&ns(tag), &[(&format!("{{{WCM}}}action"), "add")])
}

fn password(parent: &mut Element, tag: &str, value: &Value) -> Result<()> {
    if value.text().trim().is_empty() {
        return fail(format!(
            "users: empty credential for <{tag}> (the layered SSOT must supply it)"
        ));
    }
    leaves(
        el(parent, tag),
        dict! {"Value" => value, "PlainText" => true},
    );
    Ok(())
}

/// A local account: its first group here, the others at setup.
fn account(
    accounts: &mut Element,
    description: &str,
    user: &Value,
    path: &str,
    group: &Value,
) -> Result<()> {
    let name = top(user, "name").map_err(|e| PayloadError(format!("{path}.{e}")))?;
    let shown = user.get("display_name").filter(|shown| shown.truthy());
    let row = added(accounts, "LocalAccount");
    leaves(
        row,
        dict! {
            "Description" => description,
            "DisplayName" => shown.unwrap_or(name),
            "Group" => group,
            "Name" => name,
        },
    );
    password(row, "Password", &user["password"])
}

/// autounattend.xml, with every value from the rendered spec. It holds the account credentials.
pub fn render_answer_file(doc: &Value) -> Result<Vec<u8>> {
    let x = top(doc, "spec")?;
    let Some(arch) = req(x, "source.arch")?.as_str() else {
        return fail("windows.xbox.source.arch: not a string");
    };
    let setup = |key: &str| req(x, &format!("settings.setup.{key}"));
    let oobe = |key: &str| Ok(req(x, &format!("settings.oobe.{key}"))?.truthy());
    let region = |key: &str| top(doc, &format!("region.{key}"));
    let users = top(doc, "users")?;
    let desk = top(doc, "users.desktop")?;
    let name = top(doc, "users.desktop.name")?.to_string().to_lowercase();
    let autologon = desk["autologon"].truthy();
    let service = &users["service_account"];
    // Without this a malformed table would skip the sign-in check below.
    if service.truthy() && service.as_dict().is_none() {
        return fail("users.service_account: not a table in xbox-spec.json");
    }
    let service = &service["name"];
    if autologon && service.truthy() && name == service.to_string().to_lowercase() {
        return fail("users.desktop: AutoLogon would sign in the service account");
    }
    if autologon && RID500_NAMES.contains(&name.as_str()) {
        return fail("users.desktop: AutoLogon would sign in the built-in Administrator");
    }
    let Some(group) = desk["groups"].rows().first() else {
        return fail("windows.xbox.users.desktop.groups: empty");
    };
    let first = group.text().to_lowercase();
    let admin = users.get("admin").filter(|admin| admin.truthy());
    let admin_group = admin.and_then(|admin| admin["groups"].rows().first());
    if admin.is_some() {
        if admin_group.map(|group| group.text().to_lowercase()) != Some("administrators".into()) {
            return fail("windows.xbox.users.admin.groups: the first group must be Administrators (separate elevation admin)");
        }
        if first != "users" && first != "administrators" {
            return fail("windows.xbox.users.desktop.groups: the first group must be Users or Administrators");
        }
    } else if first != "administrators" {
        return fail("windows.xbox.users.desktop.groups: the first group must be Administrators (separate desktop admin)");
    }
    let (input, language) = (region("input_locale")?, region("ui_language")?);
    let mut root = Element::new(&ns("unattend"), &[]);

    let pe = pass(&mut root, "windowsPE");
    let intl = component(pe, "Microsoft-Windows-International-Core-WinPE", arch);
    leaves(intl, dict! {"InputLocale" => input});
    leaves(
        el(intl, "SetupUILanguage"),
        dict! {"UILanguage" => language},
    );
    let locale =
        dict! {"SystemLocale" => language, "UILanguage" => language, "UserLocale" => language};
    leaves(intl, locale.clone());
    let st = component(pe, "Microsoft-Windows-Setup", arch);
    if setup("wipe_disk")?.truthy() {
        let disk = added(el(st, "DiskConfiguration"), "Disk");
        let parts = el(disk, "CreatePartitions");
        for row in [
            dict! {"Order" => 1, "Size" => setup("efi_mb")?, "Type" => "EFI"},
            dict! {"Order" => 2, "Size" => setup("msr_mb")?, "Type" => "MSR"},
            dict! {"Extend" => true, "Order" => 3, "Type" => "Primary"},
        ] {
            leaves(added(parts, "CreatePartition"), row);
        }
        leaves(disk, dict! {"DiskID" => setup("disk_id")?});
        let parts = el(disk, "ModifyPartitions");
        for row in [
            dict! {"Format" => "FAT32", "Label" => "System", "Order" => 1, "PartitionID" => 1},
            dict! {"Order" => 2, "PartitionID" => 2},
            dict! {"Format" => "NTFS", "Label" => "Windows", "Letter" => "C", "Order" => 3, "PartitionID" => 3},
        ] {
            leaves(added(parts, "ModifyPartition"), row);
        }
        leaves(disk, dict! {"WillWipeDisk" => true});
    }
    let os = el(el(st, "ImageInstall"), "OSImage");
    // The image build exports exactly the wanted edition, as index 1.
    leaves(
        added(el(os, "InstallFrom"), "MetaData"),
        dict! {"Key" => "/IMAGE/INDEX", "Value" => 1},
    );
    leaves(
        el(os, "InstallTo"),
        dict! {"DiskID" => setup("disk_id")?, "PartitionID" => 3},
    );
    let data = el(st, "UserData");
    leaves(data, dict! {"AcceptEula" => true});
    leaves(
        el(data, "ProductKey"),
        dict! {"Key" => setup("install_key")?, "WillShowUI" => "OnError"},
    );

    let sp = pass(&mut root, "specialize");
    let computer = top(doc, "users.computer_name")?.to_string();
    if !(1..=15).contains(&computer.len())
        || !computer
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-')
        || computer.bytes().all(|b| b.is_ascii_digit())
    {
        return fail("windows.xbox.users.computer_name_ref: not a valid NetBIOS computer name (1-15 of A-Z 0-9 -)");
    }
    leaves(
        component(sp, "Microsoft-Windows-Shell-Setup", arch),
        dict! {"ComputerName" => computer, "TimeZone" => region("timezone")?},
    );
    if req(x, "xbox.enable")?.truthy() && req(x, "xbox.home_app")?.truthy() {
        leaves(
            component(sp, "Microsoft-Windows-Gaming-Configuration", arch),
            dict! {
                "GamingHomeApp" => req(x, "xbox.home_app")?,
                "StartupToGamingHome" => req(x, "xbox.start_on_startup")?.truthy(),
            },
        );
    }
    leaves(
        component(sp, "Microsoft-Windows-SecureStartup-FilterDriver", arch),
        dict! {"PreventDeviceEncryption" => true},
    );
    let deployment = component(sp, "Microsoft-Windows-Deployment", arch);
    let run = el(deployment, "RunSynchronous");
    for (order, path, why) in [
        (
            1,
            r"reg add HKLM\SYSTEM\CurrentControlSet\Control\TimeZoneInformation /v RealTimeIsUniversal /t REG_DWORD /d 1 /f",
            "UTC hardware clock",
        ),
        (
            2,
            r"reg add HKLM\SYSTEM\CurrentControlSet\Control\BitLocker /v PreventDeviceEncryption /t REG_DWORD /d 1 /f",
            "Prevent automatic BitLocker device encryption",
        ),
    ] {
        leaves(
            added(run, "RunSynchronousCommand"),
            dict! {"Order" => order, "Path" => path, "Description" => why},
        );
    }

    let ob = pass(&mut root, "oobeSystem");
    let intl = component(ob, "Microsoft-Windows-International-Core", arch);
    leaves(intl, dict! {"InputLocale" => input});
    leaves(intl, locale);
    let shell = component(ob, "Microsoft-Windows-Shell-Setup", arch);
    if autologon {
        let logon = el(shell, "AutoLogon");
        let count = match &desk["logon_count"] {
            count if count.truthy() => int(count, "users.desktop.logon_count")?,
            _ => 0,
        };
        if count < 1 {
            return fail("users.desktop.logon_count: missing (render_spec derives it from the credential resolver)");
        }
        leaves(logon, dict! {"Enabled" => true, "LogonCount" => count});
        password(logon, "Password", &desk["password"])?;
        leaves(logon, dict! {"Username" => &desk["name"]});
    }
    // First-logon commands would run as the standard desktop user and stop at the UAC prompt; privileged
    // steps belong to the SYSTEM setup stage.
    if req(x, "provision.first_logon_commands")?.truthy() {
        return fail("windows.xbox.provision.first_logon_commands: must be false (nothing privileged runs as the desktop user)");
    }
    leaves(
        el(shell, "OOBE"),
        dict! {
            "HideEULAPage" => oobe("hide_eula")?,
            "HideLocalAccountScreen" => oobe("hide_local_account_screen")?,
            "HideOEMRegistrationScreen" => oobe("hide_oem_registration")?,
            "HideOnlineAccountScreens" => oobe("hide_online_account_screens")?,
            "HideWirelessSetupInOOBE" => oobe("hide_wireless_setup")?,
            "ProtectYourPC" => int(
                req(x, "settings.oobe.protect_your_pc")?,
                "windows.xbox.settings.oobe.protect_your_pc",
            )?,
        },
    );
    let theme = &doc["identity"]["theme"];
    let background = &theme["background"]["unattend"];
    if ![&theme["name"], background, &theme["window_color"]]
        .iter()
        .all(|value| value.truthy())
    {
        return fail("xbox-spec.json has no identity.theme (render it with render_spec.py)");
    }
    leaves(
        el(shell, "Themes"),
        dict! {
            "DesktopBackground" => background,
            "ThemeName" => &theme["name"],
            "UWPAppsUseLightTheme" => top(doc, "identity.theme.uwp_apps_use_light_theme")?.truthy(),
            "WindowColor" => &theme["window_color"],
        },
    );
    let accounts = el(shell, "UserAccounts");
    password(
        accounts,
        "AdministratorPassword",
        &users["builtin_administrator"]["password"],
    )?;
    let accounts = el(accounts, "LocalAccounts");
    let description = if admin.is_some() {
        "MiOS desktop gaming user (layered SSOT)"
    } else {
        "MiOS desktop administrator (layered SSOT)"
    };
    account(accounts, description, desk, "users.desktop", group)?;
    if let (Some(admin), Some(group)) = (admin, admin_group) {
        let description = "MiOS elevation administrator (layered SSOT)";
        account(accounts, description, admin, "users.admin", group)?;
    }

    root.indent();
    let body = root.to_text(&[(UNS, ""), (WCM, "wcm")]);
    Ok(format!(
        "<?xml version=\"1.0\" encoding=\"utf-8\"?>\n\
         <!-- MiOS-Xbox answer file rendered by usr/libexec/mios/win/xbox/answer.py from xbox-spec.json \
         (layered SSOT). Do not edit; re-render. -->\n{body}\n"
    )
    .into_bytes())
}

fn reg_str(text: &str) -> String {
    format!("\"{}\"", text.replace('\\', "\\\\").replace('"', "\\\""))
}

/// The .reg text (UTF-16LE with a BOM) of every registry item and debloated service of the spec, under the names
/// the image build loads the hives at. Items that share one value through `kv_field` become one `k=v;` string.
pub fn render_registry(doc: &Value) -> Result<Vec<u8>> {
    let mut keys: Vec<(String, Vec<(String, String)>)> = Vec::new();
    let mut put = |key: String, name: String, data: String| {
        let at = keys.iter().position(|row| row.0 == key).unwrap_or_else(|| {
            keys.push((key, Vec::new()));
            keys.len() - 1
        });
        let values = &mut keys[at].1;
        match values.iter_mut().find(|row| row.0 == name) {
            Some(row) => row.1 = data,
            None => values.push((name, data)),
        }
    };
    let mount = |hive: &str| Some(OFFLINE_MOUNT.iter().find(|row| row.0 == hive)?.1);
    let mut shared: Vec<(String, String, String)> = Vec::new();
    for item in list(top(doc, "registry")?, "registry")? {
        let bad = |why: String| PayloadError(format!("registry item {}: {why}", item["owner"]));
        let need = |key: &str| {
            item.get(key)
                .ok_or_else(|| bad(format!("no {key} in xbox-spec.json")))
        };
        let hive = need("hive")?;
        let mounted =
            mount(hive.text()).ok_or_else(|| bad(format!("unknown hive {}", hive.repr())))?;
        let key = format!("{mounted}\\{}", need("key")?);
        let name = need("name")?.to_string();
        if item["delete"].truthy() {
            put(key, name, "-".into());
        } else if item["kv_field"].truthy() {
            let field = format!("{}={};", item["kv_field"], need("data")?);
            match shared.iter_mut().find(|row| row.0 == key && row.1 == name) {
                Some(row) => row.2 += &field,
                None => shared.push((key, name, field)),
            }
        } else {
            let data = match need("type")?.text() {
                "REG_DWORD" => int(need("data")?, "data")
                    .map_err(|e| bad(e.0))
                    .and_then(|v| u32::try_from(v).map_err(|_| bad("DWORD out of range".into())))
                    .map(|v| format!("dword:{v:08x}"))?,
                "REG_SZ" => reg_str(&need("data")?.to_string()),
                _ => return Err(bad(format!("unsupported type {}", item["type"].repr()))),
            };
            put(key, name, data);
        }
    }
    for (key, name, fields) in shared {
        put(key, name, reg_str(&fields));
    }
    let debloat = match &doc["debloat_services"] {
        services if services.truthy() => list(services, "debloat_services")?,
        _ => &[],
    };
    for service in debloat {
        let name = top(service, "name")?;
        let what = format!("debloat service {name}: start");
        let start = u32::try_from(int(&service["start"], &what)?)
            .map_err(|_| PayloadError(format!("{what}: DWORD out of range")))?;
        put(
            format!("MiOS_SYS\\ControlSet001\\Services\\{name}"),
            "Start".into(),
            format!("dword:{start:08x}"),
        );
    }
    let mut text = String::from(
        "Windows Registry Editor Version 5.00\r\n\r\n\
         ; MiOS-Xbox offline registry, rendered by answer.py from xbox-spec.json (one owner per value).\r\n\
         ; Imported by New-MiOSXboxImage.ps1 with the image hives loaded at HKLM\\MiOS_SW / MiOS_SYS / MiOS_DEFU.\r\n\r\n",
    );
    for (key, values) in keys {
        text += &format!("[HKEY_LOCAL_MACHINE\\{key}]\r\n");
        for (name, data) in values {
            // @ is the key's default value.
            let name = match name.as_str() {
                "" => "@".into(),
                name => reg_str(name),
            };
            text += &format!("{name}={data}\r\n");
        }
        text += "\r\n";
    }
    let units = std::iter::once(0xfeff).chain(text.encode_utf16());
    Ok(units.flat_map(u16::to_le_bytes).collect())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::xbox::{base::sha256_bytes, testing::set};

    const DOC: &str = r##"{
      "spec": {"source": {"arch": "amd64"}, "provision": {"first_logon_commands": false},
        "xbox": {"enable": true, "home_app": "App_1!A&B", "start_on_startup": true},
        "settings": {
          "setup": {"wipe_disk": true, "efi_mb": 300, "msr_mb": 16, "disk_id": 0, "install_key": "AAAAA-BBBBB"},
          "oobe": {"hide_eula": true, "hide_local_account_screen": true, "hide_oem_registration": true,
            "hide_online_account_screens": true, "hide_wireless_setup": false, "protect_your_pc": 3}}},
      "region": {"input_locale": "0409:00000409", "ui_language": "en-US", "timezone": "UTC"},
      "identity": {"theme": {"name": "MiOS", "window_color": "0xff425780", "uwp_apps_use_light_theme": false,
        "background": {"unattend": "%WINDIR%\\Web\\a.bmp"}}},
      "users": {"computer_name": "MIOS-FIX", "service_account": {"name": "svc"},
        "builtin_administrator": {"password": "root<&>\"pw"},
        "desktop": {"name": "gamer", "display_name": "", "groups": ["Users", "Remote Desktop Users"],
          "autologon": true, "logon_count": 9999999, "password": "Fixture é"},
        "admin": {"name": "admin", "display_name": "MiOS Admin", "groups": ["Administrators"], "password": "pw2"}},
      "registry": [
        {"owner": "a", "hive": "DEFAULT_USER", "key": "Soft\\GPU", "name": "Prefs", "type": "REG_SZ", "data": 1, "kv_field": "HDR"},
        {"owner": "b", "hive": "SOFTWARE", "key": "K", "name": "", "type": "REG_SZ", "data": "C:\\a \"b\" é"},
        {"owner": "c", "hive": "SYSTEM", "key": "S", "name": "Max", "type": "REG_DWORD", "data": 4294967295},
        {"owner": "d", "hive": "SOFTWARE", "key": "K", "name": "Gone", "delete": true},
        {"owner": "e", "hive": "SOFTWARE", "key": "K", "name": "", "type": "REG_DWORD", "data": true},
        {"owner": "f", "hive": "DEFAULT_USER", "key": "Soft\\GPU", "name": "Prefs", "type": "REG_SZ", "data": 0, "kv_field": "VRR"}],
      "debloat_services": [{"name": "DiagTrack", "start": 4}]
    }"##;

    fn doc() -> Value {
        Value::parse_json(DOC).unwrap()
    }

    #[test]
    fn answer_file_is_byte_identical() {
        let mut doc = doc();
        let full = render_answer_file(&doc).unwrap();
        assert_eq!(
            sha256_bytes(&full),
            "65a7084542029218fc3bb9e8ff995ef8961b4238e2e0541e6307d4de61b37310",
            "{}",
            String::from_utf8_lossy(&full)
        );
        set(&mut doc, "users.admin", Value::Null);
        set(&mut doc, "users.desktop.groups", vec!["Administrators"]);
        set(&mut doc, "users.desktop.autologon", false);
        set(&mut doc, "spec.settings.setup.wipe_disk", false);
        set(&mut doc, "spec.xbox.home_app", "");
        let small = render_answer_file(&doc).unwrap();
        assert_eq!(
            sha256_bytes(&small),
            "3d3c2c16e71689976d9dd97ac0b4073d5b415e0d0d9549070b47035925ecdbae",
            "{}",
            String::from_utf8_lossy(&small)
        );
    }

    #[test]
    fn answer_file_refuses_as_python_does() {
        let refused = |dotted: &str, value: Value| {
            let mut doc = doc();
            set(&mut doc, dotted, value);
            render_answer_file(&doc).unwrap_err().0
        };
        for (dotted, value, why) in [
            ("users.service_account.name", "GAMER".into(), "users.desktop: AutoLogon would sign in the service account"),
            ("users.desktop.name", "Administrator".into(), "users.desktop: AutoLogon would sign in the built-in Administrator"),
            ("users.desktop.groups", vec!["Guests"].into(), "windows.xbox.users.desktop.groups: the first group must be Users or Administrators"),
            ("users.admin.groups", Value::Null, "windows.xbox.users.admin.groups: the first group must be Administrators (separate elevation admin)"),
            ("users.computer_name", "12345".into(), "windows.xbox.users.computer_name_ref: not a valid NetBIOS computer name (1-15 of A-Z 0-9 -)"),
            ("users.desktop.password", "  ".into(), "users: empty credential for <Password> (the layered SSOT must supply it)"),
            ("users.desktop.logon_count", 0.into(), "users.desktop.logon_count: missing (render_spec derives it from the credential resolver)"),
            ("spec.provision.first_logon_commands", true.into(), "windows.xbox.provision.first_logon_commands: must be false (nothing privileged runs as the desktop user)"),
            ("users.service_account", "gamer".into(), "users.service_account: not a table in xbox-spec.json"),
            ("spec.source.arch", Value::Null, "windows.xbox.source.arch: not a string"),
            ("spec.source", Value::dict(), "windows.xbox.source.arch: missing in xbox-spec.json"),
            ("identity.theme", Value::Null, "xbox-spec.json has no identity.theme (render it with render_spec.py)"),
        ] {
            assert_eq!(refused(dotted, value), why);
        }
        // Windows takes a NetBIOS name: 1-15 letters, digits and hyphens.
        for (name, ok) in [
            ("MIOS-WORKSTATIO", true),
            ("MiOS-Workstation", false),
            ("TOO_LONG_COMPUTER_NAME_OVER_15", false),
            ("Name With Space", false),
            ("Bad:Char*", false),
            ("", false),
        ] {
            let mut doc = doc();
            set(&mut doc, "users.computer_name", name);
            match render_answer_file(&doc) {
                Ok(xml) => {
                    let row = format!("<ComputerName>{name}</ComputerName>");
                    assert!(
                        ok && String::from_utf8(xml).unwrap().contains(&row),
                        "{name:?}"
                    );
                }
                Err(error) => assert!(
                    !ok && error.0.contains("computer_name"),
                    "{name:?}: {error:?}"
                ),
            }
        }
    }

    #[test]
    fn registry_matches_python() {
        let bytes = render_registry(&doc()).unwrap();
        assert_eq!(bytes[..2], [0xff, 0xfe]);
        let units: Vec<_> = bytes[2..]
            .chunks(2)
            .map(|c| u16::from_le_bytes([c[0], c[1]]))
            .collect();
        let text = String::from_utf16(&units).unwrap();
        assert_eq!(text.split_once("MiOS_DEFU.\r\n\r\n").unwrap().1, "[HKEY_LOCAL_MACHINE\\MiOS_SW\\K]\r\n@=dword:00000001\r\n\"Gone\"=-\r\n\r\n[HKEY_LOCAL_MACHINE\\MiOS_SYS\\S]\r\n\"Max\"=dword:ffffffff\r\n\r\n[HKEY_LOCAL_MACHINE\\MiOS_DEFU\\Soft\\GPU]\r\n\"Prefs\"=\"HDR=1;VRR=0;\"\r\n\r\n[HKEY_LOCAL_MACHINE\\MiOS_SYS\\ControlSet001\\Services\\DiagTrack]\r\n\"Start\"=dword:00000004\r\n\r\n");
        for (field, value, why) in [
            (
                "hive",
                Value::from("SAM"),
                "registry item z: unknown hive 'SAM'",
            ),
            ("data", (-1).into(), "registry item z: DWORD out of range"),
            (
                "type",
                "REG_QWORD".into(),
                "registry item z: unsupported type 'REG_QWORD'",
            ),
        ] {
            let mut item = dict! {"owner" => "z", "hive" => "SYSTEM", "key" => "k", "name" => "n", "type" => "REG_DWORD", "data" => 1};
            item.as_dict_mut().unwrap().insert(field, value);
            let doc = dict! {"registry" => vec![item]};
            assert_eq!(render_registry(&doc).unwrap_err().0, why);
        }
        for key in ["registry", "debloat_services"] {
            let mut doc = doc();
            doc.as_dict_mut().unwrap().insert(key, "text");
            let why = format!("{key}: not a list in xbox-spec.json");
            assert_eq!(render_registry(&doc).unwrap_err().0, why);
        }
    }

    #[test]
    fn files_and_paths() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("a/b.xml");
        write(&path, b"one", 0o644).unwrap();
        write(&path, b"two", 0o600).unwrap();
        assert_eq!(fs::read(&path).unwrap(), b"two");
        assert_eq!(
            fs::metadata(&path).unwrap().permissions().mode() & 0o7777,
            0o600
        );
        // The target is a directory: the write fails and leaves no temporary file.
        assert!(write(&dir.path().join("a"), b"x", 0o600).is_err());
        assert!(!dir.path().join("a.tmp").exists());
        assert_eq!(win_rel(r"C:\\Program Files\MiOS"), "Program Files/MiOS");
        assert_eq!(crlf("a\r\nb\n"), b"a\r\nb\r\n");
    }
}
