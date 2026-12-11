// AI-hint: Tests for the headless-Blade toggle core: [blade.headless] list resolution from the vendor SSOT, protected-name refusal, exact on -> off round trips for Windows and Linux Blades on in-memory hosts, the prototype's live state files, and the boot-target hand-off to role-apply.
// AI-related: /usr/share/mios/templates/rust, tools/native/mios-service-core/src/headless.rs, usr/share/mios/mios.toml, usr/libexec/mios/role-apply
// AI-functions: vendor, FakeWin, FakeLinux

use mios_service_core::headless::*;
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet};

fn vendor() -> Value {
    let doc: toml::Value =
        toml::from_str(include_str!("../../../../usr/share/mios/mios.toml")).unwrap();
    serde_json::to_value(doc).unwrap()
}

fn strings(v: &[&str]) -> Vec<String> {
    v.iter().map(|s| (*s).to_owned()).collect()
}

// ---------------------------------------------------------------------------
// SSOT list resolution
// ---------------------------------------------------------------------------

#[test]
fn windows_lists_resolve_from_the_vendor_ssot() {
    let doc = vendor();
    let plan = WindowsPlan::from_ssot(&doc).unwrap();
    assert_eq!(
        plan.services,
        strings(&[
            "MiOS-Wallpaper-Service",
            "XboxGipSvc",
            "XblGameSave",
            "XboxNetApiSvc",
            "WSearch",
            "SysMain",
            "DiagTrack",
            "dmwappushservice",
            "Spooler",
            "MapsBroker",
            "TabletInputService",
            "RetailDemo",
            "Fax",
        ]),
        "the wallpaper service is MiOS-Wallpaper-Service, never mios-wallpaperd"
    );
    for name in [
        "Taskmgr",
        "XboxPcAppFT",
        "FileExplorerGitIntegration",
        "FileExplorerSourceControlIntegration",
        "OneDrive.Sync.Service",
        "StartMenuExperienceHost",
        "SearchHost",
        "ShellHost",
        "TextInputHost",
        "GameBar",
        "GameBarFTServer",
        "GameBarPresenceWriter",
        "Widgets",
        "WidgetService",
        "PhoneExperienceHost",
        "CrossDeviceResume",
    ] {
        assert!(plan.close_processes.iter().any(|n| n == name), "{name}");
    }
    for name in [
        "XboxPcApp",
        "OneDrive",
        "ms-teams",
        "EpicGamesLauncher",
        "EADesktop",
        "Battle.net",
        "GalaxyClient",
    ] {
        assert!(plan.closes(name), "{name} is closed by on");
    }
    assert!(
        !plan.closes("msedge"),
        "the operator's browser windows are never closed"
    );
    for name in [
        "steam",
        "steam.exe",
        "steamwebhelper",
        "sunshine",
        "sunshinesvc",
    ] {
        assert!(
            plan.process_protected(name) && !plan.closes(name),
            "{name}: remote play keeps every Blade reachable over the mesh"
        );
    }
    assert!(
        plan.protected_services
            .iter()
            .any(|n| n == "SunshineService"),
        "the Sunshine service is never stopped"
    );
    for name in ["XblAuthManager", "GamingServices", "GamingServicesNet"] {
        assert!(
            !plan.services.iter().any(|n| n == name),
            "{name} stays up in headless mode"
        );
        assert!(
            plan.protected_services.iter().any(|n| n == name),
            "{name} is protected"
        );
    }
    for name in [
        "claude",
        "vmmemWSL",
        "wsl",
        "wslhost",
        "wslrelay",
        "wslservice",
        "tailscaled",
        "sshd",
        "LogonUI",
        "dwm",
        "pwsh",
        "powershell",
        "WindowsTerminal",
        "OpenConsole",
        "mios-launch",
    ] {
        assert!(plan.process_protected(name), "{name} must be protected");
    }
    for name in [
        "WSLService",
        "LxssManager",
        "vmcompute",
        "Tailscale",
        "sshd",
        "miosd",
    ] {
        assert!(plan.protected_services.iter().any(|n| n == name), "{name}");
    }
    let profile = lookup(&doc, "theme.terminal.profile_name")
        .unwrap()
        .as_str()
        .unwrap();
    assert_eq!(profile, "MiOS-WIN");
    assert!(
        plan.landing.iter().any(|a| a == profile),
        "{:?}",
        plan.landing
    );
    assert!(plan.landing[0].eq_ignore_ascii_case("wt.exe"));
    let home = lookup(&doc, "windows.xbox.xbox.home_app")
        .unwrap()
        .as_str()
        .unwrap();
    assert_eq!(plan.relaunch_target("XboxPcAppFT"), Some(&home.to_owned()));
    assert_eq!(
        plan.relaunch_target("xboxpcapp.exe"),
        Some(&home.to_owned())
    );
    assert_eq!(plan.relaunch_target("Antigravity"), None);
    assert_eq!(
        plan.elevate.port,
        lookup(&doc, "ports.ssh").unwrap().to_string(),
        "the elevated part uses the host admin sshd port"
    );
    assert_eq!(plan.user_state, r"MiOS\state\headless-user.json");
    assert_eq!(plan.admin_state, r"MiOS\state\headless-admin.json");
    assert_eq!(plan.shell.process, "explorer");
    assert_eq!(plan.shell.auto_restart_value, "AutoRestartShell");
    assert_eq!(plan.shell.exit_message, 0x5B4);
    assert_eq!(plan.steam_task.task_path, r"\MiOS\");
    assert_eq!(plan.steam_task.task_name, "mios-headless-steam");
    assert_eq!(
        plan.steam_task.full_task_name(),
        r"\MiOS\mios-headless-steam"
    );
    assert_eq!(plan.steam_task.delay_s, 20);
    assert_eq!(plan.steam_task.process, "steam");
    assert_eq!(plan.steam_task.args, strings(&["-silent"]));
    assert_eq!(plan.steam_task.run_value, "Steam");
}

#[test]
fn linux_lists_resolve_from_the_vendor_ssot() {
    let doc = vendor();
    let plan = LinuxPlan::from_ssot(&doc).unwrap();
    let vt = lookup(&doc, "desktop.greeter.vt").unwrap();
    assert_eq!(plan.headless_target, "mios-headless.target");
    assert_eq!(plan.console_unit, format!("getty@tty{vt}.service"));
    assert_eq!(plan.console_tty, format!("tty{vt}"));
    assert_eq!(plan.display_manager, "display-manager.service");
    assert!(plan.state_file.starts_with("/var/lib/mios/"));
    assert!(plan.unit_protected("sshd.service"));
    // role-apply's target for a headless boot must be a shipped unit.
    assert!(lookup(&doc, "units")
        .and_then(|u| u.get(plan.headless_target.as_str()))
        .is_some());
}

#[test]
fn the_selector_offers_the_toggle_as_an_options_entry() {
    let doc = vendor();
    let sections = lookup(&doc, "terminal.tui_launcher.sections").unwrap();
    assert!(sections.as_array().unwrap().iter().any(|s| s == "options"));
    let titles = lookup(&doc, "keybindings.tmux.launcher.section_titles").unwrap();
    assert_eq!(titles["options"], "Options");
    let entry = lookup(&doc, "terminal.tuis")
        .unwrap()
        .as_array()
        .unwrap()
        .iter()
        .find(|t| t["section"] == "options")
        .expect("an options entry");
    let argv: Vec<&str> = entry["argv"]
        .as_array()
        .unwrap()
        .iter()
        .map(|a| a.as_str().unwrap())
        .collect();
    assert_eq!(&argv[1..], ["headless", "toggle"]);
    assert_eq!(
        entry["vt_ok"], true,
        "the toggle must work from the Linux console"
    );
}

#[test]
fn a_list_naming_a_protected_entry_is_refused() {
    let mut doc = vendor();
    doc["blade"]["headless"]["windows"]["close_processes"]
        .as_array_mut()
        .unwrap()
        .push(json!("SSHD.exe"));
    let error = WindowsPlan::from_ssot(&doc).unwrap_err();
    assert!(error.contains("protected"), "{error}");

    let mut doc = vendor();
    doc["blade"]["headless"]["windows"]["services"]
        .as_array_mut()
        .unwrap()
        .push(json!("WSLService"));
    assert!(WindowsPlan::from_ssot(&doc)
        .unwrap_err()
        .contains("protected"));

    let mut doc = vendor();
    doc["blade"]["headless"]["linux"]["protected_units"]
        .as_array_mut()
        .unwrap()
        .push(json!("display-manager.service"));
    assert!(LinuxPlan::from_ssot(&doc)
        .unwrap_err()
        .contains("protected"));

    let mut doc = vendor();
    doc["blade"]["headless"]["windows"]["relaunch_refs"]["NotClosed"] =
        json!("windows.xbox.xbox.home_app");
    assert!(WindowsPlan::from_ssot(&doc)
        .unwrap_err()
        .contains("never closes"));
}

#[test]
fn stamps_archives_and_bom_state_files() {
    assert_eq!(utc_stamp(0), "1970-01-01T00:00:00Z");
    assert_eq!(utc_stamp(951_782_400), "2000-02-29T00:00:00Z");
    assert_eq!(utc_stamp(1_700_000_000), "2023-11-14T22:13:20Z");
    assert_eq!(
        archived_path(r"C:\s\headless-admin.json", "2023-11-14T22:13:20Z"),
        r"C:\s\headless-admin.json.restored-20231114221320"
    );
    let state: AdminState =
        parse_state(b"\xEF\xBB\xBF{\"mode\":\"headless\",\"services\":[]}").unwrap();
    assert_eq!(state.mode, "headless");
}

// ---------------------------------------------------------------------------
// Windows: an in-memory Blade
// ---------------------------------------------------------------------------

#[derive(Clone, Debug, PartialEq)]
struct Svc {
    mode: String,
    delayed: bool,
    running: bool,
    denied: bool,
    depends_on: Vec<String>,
}

fn svc(mode: &str, running: bool) -> Svc {
    Svc {
        mode: mode.into(),
        delayed: false,
        running,
        denied: false,
        depends_on: Vec::new(),
    }
}

struct FakeWin {
    session: u32,
    elevated: bool,
    locked: bool,
    shell_up: bool,
    next_pid: u32,
    processes: Vec<WinProcess>,
    terminated: Vec<String>,
    ran: Vec<Vec<String>>,
    services: BTreeMap<String, Svc>,
    ars: Option<u32>,
    session_shell: Option<String>,
    extras: Extras,
}

/// Everything beyond services the toggle records: one comparable value for exact round trips.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Extras {
    /// (machine, kind, name) -> StartupApproved bytes of an existing Run entry.
    startup: BTreeMap<(bool, String, String), Option<Vec<u8>>>,
    dwords: BTreeMap<(String, String), u32>,
    tasks: BTreeMap<String, Option<bool>>,
    active: String,
    schemes: BTreeSet<String>,
    power: BTreeMap<(String, String, String), u32>,
    features: BTreeMap<String, String>,
    logon_tasks: BTreeMap<String, String>,
    steam_exe: Option<String>,
}

const BALANCED: &str = "381b4222-f694-41f0-9685-ff5bb260df2e";
const HIGH: &str = "8c5e7fda-e8bf-4a96-9a85-a6e23a8c635c";
const SUB_VIDEO: &str = "7516b95f-f776-4464-8c53-06167f40cc99";
const VIDEO_IDLE: &str = "3c0bc021-c8a8-4e07-a973-6b14cbcb2b7e";
const SUB_SLEEP: &str = "238c9fa8-0aad-41ed-83f4-97be242c8f20";
const STANDBY_IDLE: &str = "29f6c1db-86da-48c5-9fdb-f2b67b1f44da";
const HIBERNATE_IDLE: &str = "9d7815a6-7ee4-497e-8888-515a05f02364";
const STEAM_ON: [u8; 12] = [2, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0];
const TEAMS_ON: [u8; 12] = [6, 0, 0, 0, 9, 9, 9, 9, 9, 9, 9, 9];
const XBL_TASK: &str = r"\Microsoft\XblGameSave\XblGameSaveTask";
const ONEDRIVE_REPORTING: &str = r"\OneDrive Reporting Task-S-1-5-21-1-1001";
const ONEDRIVE_STARTUP: &str = r"\OneDrive Startup Task-S-1-5-21-1-1001";
const ONEDRIVE_UPDATE: &str = r"\OneDrive Standalone Update Task-S-1-5-21-1-1001";
const DEFRAG: &str = r"\Microsoft\Windows\Defrag\ScheduledDefrag";

fn extras() -> Extras {
    let run = |machine: bool, kind: &str, name: &str| (machine, kind.to_owned(), name.to_owned());
    let mut startup = BTreeMap::new();
    startup.insert(run(false, "Run", "OneDrive"), None);
    startup.insert(run(false, "Run", "Steam"), Some(STEAM_ON.to_vec()));
    startup.insert(run(false, "Run", "Notepad"), None);
    startup.insert(run(true, "Run32", "Teams"), Some(TEAMS_ON.to_vec()));
    startup.insert(
        run(true, "Run", "EADesktop"),
        Some(STARTUP_DISABLED.to_vec()),
    );
    let mut dwords = BTreeMap::new();
    dwords.insert(
        (
            r"Software\Microsoft\GameBar".to_owned(),
            "AutoGameModeEnabled".to_owned(),
        ),
        1,
    );
    dwords.insert(
        (
            r"System\GameConfigStore".to_owned(),
            "GameDVR_Enabled".to_owned(),
        ),
        0,
    );
    let mut tasks = BTreeMap::new();
    tasks.insert(XBL_TASK.to_owned(), Some(true));
    tasks.insert(ONEDRIVE_REPORTING.to_owned(), Some(true));
    tasks.insert(ONEDRIVE_STARTUP.to_owned(), Some(false));
    tasks.insert(ONEDRIVE_UPDATE.to_owned(), None);
    tasks.insert(DEFRAG.to_owned(), Some(true));
    let mut power = BTreeMap::new();
    for scheme in [BALANCED, HIGH] {
        power.insert(
            (
                scheme.to_owned(),
                SUB_VIDEO.to_owned(),
                VIDEO_IDLE.to_owned(),
            ),
            600,
        );
        power.insert(
            (
                scheme.to_owned(),
                SUB_SLEEP.to_owned(),
                STANDBY_IDLE.to_owned(),
            ),
            1800,
        );
        power.insert(
            (
                scheme.to_owned(),
                SUB_SLEEP.to_owned(),
                HIBERNATE_IDLE.to_owned(),
            ),
            3600,
        );
    }
    let mut features = BTreeMap::new();
    for (name, state) in [
        ("Printing-PrintToPDFServices-Features", "Enabled"),
        ("Printing-Foundation-Features", "Enabled"),
        ("WorkFolders-Client", "Disabled"),
        ("WindowsMediaPlayer", "Enabled"),
        ("MediaPlayback", "Enabled"),
    ] {
        features.insert(name.to_owned(), state.to_owned());
    }
    Extras {
        startup,
        dwords,
        tasks,
        active: BALANCED.into(),
        schemes: [BALANCED, HIGH].iter().map(|s| (*s).to_owned()).collect(),
        power,
        features,
        logon_tasks: BTreeMap::new(),
        steam_exe: Some(r"C:\Program Files (x86)\Steam\steam.exe".into()),
    }
}

const LOCAL: &str = r"C:\Users\user\AppData\Local";
const LIVE_SHELL: &str = r#""C:\Users\user\AppData\Local\Microsoft\WindowsApps\wt.exe" --fullscreen -w mios-headless -p MiOS-WIN"#;

impl FakeWin {
    fn new(plan: &WindowsPlan) -> Self {
        let mut services = BTreeMap::new();
        services.insert("MiOS-Wallpaper-Service".into(), svc("Auto", true));
        services.insert(
            "GamingServices".into(),
            Svc {
                denied: true,
                ..svc("Auto", true)
            },
        );
        services.insert(
            "GamingServicesNet".into(),
            Svc {
                denied: true,
                ..svc("Auto", true)
            },
        );
        services.insert("XboxGipSvc".into(), svc("Manual", false));
        services.insert("XblAuthManager".into(), svc("Manual", true));
        services.insert(
            "XblGameSave".into(),
            Svc {
                depends_on: vec!["XblAuthManager".into()],
                ..svc("Manual", true)
            },
        );
        services.insert("XboxNetApiSvc".into(), svc("Manual", false));
        services.insert(
            "WSearch".into(),
            Svc {
                delayed: true,
                ..svc("Auto", true)
            },
        );
        services.insert("SysMain".into(), svc("Auto", false));
        services.insert("DiagTrack".into(), svc("Disabled", false));
        services.insert("Spooler".into(), svc("Auto", true));
        services.insert(
            "MapsBroker".into(),
            Svc {
                delayed: true,
                ..svc("Auto", false)
            },
        );
        services.insert("sshd".into(), svc("Auto", true));
        services.insert("WSLService".into(), svc("Auto", true));
        let mut fake = FakeWin {
            session: 1,
            elevated: true,
            locked: true,
            shell_up: true,
            next_pid: 100,
            processes: Vec::new(),
            terminated: Vec::new(),
            ran: Vec::new(),
            services,
            ars: Some(1),
            session_shell: None,
            extras: extras(),
        };
        for (name, session) in [
            ("explorer", 1),
            ("Taskmgr", 1),
            ("XboxPcAppFT", 1),
            ("XboxPcAppCE", 1),
            ("SearchHost", 1),
            ("TextInputHost", 1),
            ("Antigravity", 1),
            ("Antigravity", 1),
            ("claude", 1),
            ("pwsh", 1),
            ("WindowsTerminal", 1),
            ("vmmemWSL", 0),
            ("sshd", 0),
            ("Notepad", 1),
            ("Taskmgr", 2),
            ("explorer", 2),
        ] {
            fake.spawn(name, session);
        }
        let _ = plan;
        fake
    }
    fn spawn(&mut self, name: &str, session: u32) {
        self.next_pid += 1;
        self.processes.push(WinProcess {
            pid: self.next_pid,
            session,
            name: name.into(),
            path: format!(r"C:\x\{name}.exe"),
        });
    }
    fn alive(&self, name: &str, session: u32) -> usize {
        self.processes
            .iter()
            .filter(|p| p.session == session && windows_name_eq(&p.name, name))
            .count()
    }
    fn snapshot(&self) -> BTreeMap<String, (String, bool, bool)> {
        self.services
            .iter()
            .map(|(n, s)| (n.clone(), (s.mode.clone(), s.delayed, s.running)))
            .collect()
    }
}

impl WindowsHost for FakeWin {
    fn now(&self) -> String {
        utc_stamp(1_700_000_000)
    }
    fn session(&self) -> u32 {
        self.session
    }
    fn processes(&self) -> Result<Vec<WinProcess>, String> {
        Ok(self.processes.clone())
    }
    fn terminate(&mut self, pid: u32) -> Result<(), String> {
        let i = self
            .processes
            .iter()
            .position(|p| p.pid == pid)
            .ok_or("no such pid")?;
        let p = self.processes.remove(i);
        if windows_name_eq(&p.name, "explorer") && p.session == self.session {
            self.shell_up = false;
        }
        self.terminated.push(p.name);
        Ok(())
    }
    fn shell_running(&self, _: &ShellPolicy) -> bool {
        self.shell_up
    }
    fn request_shell_exit(&mut self, _: &ShellPolicy) -> Result<(), String> {
        // A locked session ignores the taskbar's exit message (seen live on MiOS-Xbox).
        if !self.locked {
            let session = self.session;
            self.processes
                .retain(|p| !(p.session == session && p.name == "explorer"));
            self.shell_up = false;
        }
        Ok(())
    }
    fn wait_ms(&mut self, _: u64) {}
    fn run(&mut self, argv: &[String]) -> Result<(), String> {
        if argv[0].eq_ignore_ascii_case("explorer.exe") && argv.len() == 1 {
            self.shell_up = true;
            self.spawn("explorer", self.session);
        }
        self.ran.push(argv.to_vec());
        Ok(())
    }
    fn free_memory_mb(&self) -> Option<i64> {
        Some(4096)
    }
    fn elevated(&self) -> bool {
        self.elevated
    }
    fn service(&self, name: &str) -> Result<Option<WinService>, String> {
        Ok(self.services.get(name).map(|s| WinService {
            start_mode: s.mode.clone(),
            delayed: s.delayed,
            running: s.running,
        }))
    }
    fn stop_service(&mut self, name: &str, _: u64) -> StopResult {
        let dependents_running = self
            .services
            .values()
            .any(|s| s.running && s.depends_on.iter().any(|d| d == name));
        let Some(s) = self.services.get_mut(name) else {
            return StopResult::Failed("missing".into());
        };
        if s.denied {
            StopResult::AccessDenied
        } else if !s.running {
            StopResult::NotRunning
        } else if dependents_running {
            StopResult::DependentsRunning
        } else {
            s.running = false;
            StopResult::Stopped
        }
    }
    fn set_start_mode(&mut self, name: &str, mode: &str) -> Result<(), String> {
        let s = self.services.get_mut(name).ok_or("missing")?;
        if s.denied {
            return Err("access denied".into());
        }
        // Like ChangeServiceConfigW: the delayed-start flag is kept as it is.
        s.mode = mode.into();
        Ok(())
    }
    fn start_service(&mut self, name: &str) -> Result<(), String> {
        let deps = self.services.get(name).ok_or("missing")?.depends_on.clone();
        for d in deps {
            self.start_service(&d)?;
        }
        let s = self.services.get_mut(name).unwrap();
        if s.denied {
            return Err("access denied".into());
        }
        s.running = true;
        Ok(())
    }
    fn auto_restart_shell(&self, _: &ShellPolicy) -> Result<Option<u32>, String> {
        Ok(self.ars)
    }
    fn set_auto_restart_shell(
        &mut self,
        _: &ShellPolicy,
        value: Option<u32>,
    ) -> Result<(), String> {
        if !self.elevated {
            return Err("access denied".into());
        }
        self.ars = value;
        Ok(())
    }
    fn local_app_data(&self) -> Result<String, String> {
        Ok(LOCAL.into())
    }
    fn session_shell(&self, _: &WindowsPlan) -> Result<Option<String>, String> {
        Ok(self.session_shell.clone())
    }
    fn set_session_shell(&mut self, _: &WindowsPlan, value: Option<&str>) -> Result<(), String> {
        self.session_shell = value.map(str::to_owned);
        Ok(())
    }
    fn startup_entries(
        &self,
        machine: bool,
        _: &StartupPolicy,
    ) -> Result<Vec<StartupEntry>, String> {
        Ok(self
            .extras
            .startup
            .iter()
            .filter(|((m, _, _), _)| *m == machine)
            .map(|((_, kind, name), approved)| StartupEntry {
                kind: kind.clone(),
                name: name.clone(),
                approved: approved.clone(),
            })
            .collect())
    }
    fn startup_approved(
        &self,
        machine: bool,
        _: &StartupPolicy,
        kind: &str,
        name: &str,
    ) -> Result<Option<Vec<u8>>, String> {
        Ok(self
            .extras
            .startup
            .get(&(machine, kind.to_owned(), name.to_owned()))
            .cloned()
            .flatten())
    }
    fn set_startup_approved(
        &mut self,
        machine: bool,
        _: &StartupPolicy,
        kind: &str,
        name: &str,
        value: Option<&[u8]>,
    ) -> Result<(), String> {
        if machine && !self.elevated {
            return Err("access denied".into());
        }
        let entry = self
            .extras
            .startup
            .get_mut(&(machine, kind.to_owned(), name.to_owned()))
            .ok_or("no such Run entry")?;
        *entry = value.map(<[u8]>::to_vec);
        Ok(())
    }
    fn user_dword(&self, key: &str, name: &str) -> Result<Option<u32>, String> {
        Ok(self
            .extras
            .dwords
            .get(&(key.to_owned(), name.to_owned()))
            .copied())
    }
    fn set_user_dword(&mut self, key: &str, name: &str, value: Option<u32>) -> Result<(), String> {
        let k = (key.to_owned(), name.to_owned());
        match value {
            Some(v) => self.extras.dwords.insert(k, v),
            None => self.extras.dwords.remove(&k),
        };
        Ok(())
    }
    fn tasks(&self) -> Result<Vec<WinTask>, String> {
        Ok(self
            .extras
            .tasks
            .iter()
            .map(|(path, enabled)| WinTask {
                path: path.clone(),
                enabled: *enabled,
            })
            .collect())
    }
    fn set_task_enabled(&mut self, path: &str, enabled: bool) -> Result<(), String> {
        let t = self.extras.tasks.get_mut(path).ok_or("no such task")?;
        *t = Some(enabled);
        Ok(())
    }
    fn power_active(&self) -> Result<String, String> {
        Ok(self.extras.active.clone())
    }
    fn power_scheme_exists(&self, scheme: &str) -> bool {
        self.extras.schemes.contains(scheme)
    }
    fn power_ac(&self, scheme: &str, subgroup: &str, setting: &str) -> Result<u32, String> {
        self.extras
            .power
            .get(&(scheme.to_owned(), subgroup.to_owned(), setting.to_owned()))
            .copied()
            .ok_or_else(|| "no such setting".into())
    }
    fn set_power_ac(
        &mut self,
        scheme: &str,
        subgroup: &str,
        setting: &str,
        value: u32,
    ) -> Result<(), String> {
        self.extras.power.insert(
            (scheme.to_owned(), subgroup.to_owned(), setting.to_owned()),
            value,
        );
        Ok(())
    }
    fn set_power_active(&mut self, scheme: &str) -> Result<(), String> {
        self.extras.active = scheme.to_owned();
        Ok(())
    }
    fn feature_state(&self, name: &str) -> Result<Option<String>, String> {
        Ok(self.extras.features.get(name).cloned())
    }
    fn set_feature(&mut self, name: &str, enable: bool) -> Result<bool, String> {
        let state = self
            .extras
            .features
            .get_mut(name)
            .ok_or("unknown feature")?;
        *state = if enable { "Enabled" } else { "Disabled" }.to_owned();
        // MediaPlayback finishes at the next reboot, as it does on Windows.
        Ok(name == "MediaPlayback")
    }
    fn register_logon_task(&mut self, full_name: &str, xml: &str) -> Result<(), String> {
        self.extras
            .logon_tasks
            .insert(full_name.to_owned(), xml.to_owned());
        Ok(())
    }
    fn unregister_logon_task(&mut self, full_name: &str) -> Result<(), String> {
        self.extras.logon_tasks.remove(full_name);
        Ok(())
    }
    fn steam_executable(&self, _run_value: &str) -> Result<Option<String>, String> {
        Ok(self.extras.steam_exe.clone())
    }
}

/// Through the JSON a state file holds, as the real toggle reads it back.
fn through_file<T: serde::Serialize + serde::de::DeserializeOwned>(state: &T) -> T {
    parse_state(serde_json::to_string_pretty(state).unwrap().as_bytes()).unwrap()
}

#[test]
fn windows_on_then_off_restores_exactly() {
    let plan = WindowsPlan::from_ssot(&vendor()).unwrap();
    let mut host = FakeWin::new(&plan);
    let services_before = host.snapshot();

    let (user, _) = windows_user_on(&plan, &mut host, None, true).unwrap();
    assert_eq!(
        user.explorer.as_deref(),
        Some("still-running"),
        "the session is locked"
    );
    for name in [
        "Taskmgr",
        "XboxPcAppFT",
        "XboxPcAppCE",
        "SearchHost",
        "TextInputHost",
        "Antigravity",
    ] {
        assert_eq!(host.alive(name, 1), 0, "{name} closed");
    }
    assert_eq!(host.alive("Notepad", 1), 1, "an unlisted app stays");
    assert_eq!(
        host.alive("Taskmgr", 2),
        1,
        "another session is never touched"
    );
    assert!(
        host.ran.iter().any(|a| a == &plan.landing),
        "the landing terminal opened"
    );
    assert!(plan.landing.iter().any(|a| a == "--fullscreen"));
    assert_eq!(
        host.session_shell.as_deref(),
        Some(LIVE_SHELL),
        "tmux-os is the session type"
    );
    assert_eq!(user.shell_prev.as_deref(), Some(SHELL_UNSET));

    let plan_file = PlanFile {
        plan: plan.clone(),
        session: 1,
        user_state: "u".into(),
        admin_state: "a".into(),
    };
    let plan_file: PlanFile = through_file(&plan_file);
    let (admin, _) = windows_admin_on(&plan_file.plan, &mut host, None, plan_file.session).unwrap();
    assert_eq!(host.ars, Some(0));
    assert_eq!(
        host.alive("explorer", 1),
        0,
        "the elevated part stops the shell"
    );
    assert_eq!(
        host.alive("explorer", 2),
        1,
        "only in the operator's session"
    );
    let outcome = |n: &str| {
        admin
            .services
            .iter()
            .find(|r| r.name == n)
            .and_then(|r| r.outcome.clone())
            .unwrap()
    };
    for name in ["GamingServices", "GamingServicesNet", "XblAuthManager"] {
        assert!(
            !admin.services.iter().any(|r| r.name == name),
            "{name} is protected: never recorded or stopped"
        );
    }
    assert!(host.services["XblAuthManager"].running);
    assert!(host.services["GamingServicesNet"].running);
    assert_eq!(outcome("XblGameSave"), "stopped");
    assert_eq!(outcome("Spooler"), "stopped");
    assert_eq!(host.services["Spooler"].mode, "Manual");
    assert_eq!(
        host.services["MapsBroker"].mode, "Manual",
        "delayed Automatic, stopped: still Manual"
    );
    assert!(
        admin.absent.iter().any(|n| n == "Fax"),
        "a listed service that is not installed is recorded as absent"
    );
    assert_eq!(outcome("MiOS-Wallpaper-Service"), "stopped");
    assert_eq!(host.services["MiOS-Wallpaper-Service"].mode, "Manual");
    assert_eq!(host.services["WSearch"].mode, "Manual");
    assert_eq!(
        host.services["SysMain"].mode, "Manual",
        "Automatic but stopped: still Manual"
    );
    assert_eq!(host.services["DiagTrack"].mode, "Disabled");
    assert!(host.services["GamingServices"].running);
    assert!(host.services["sshd"].running && host.services["WSLService"].running);

    let admin = through_file(&admin);
    let user = through_file(&user);
    windows_admin_off(&plan_file.plan, &mut host, &admin).unwrap();
    windows_user_off(&plan, &mut host, Some(&user)).unwrap();

    assert_eq!(
        host.snapshot(),
        services_before,
        "every service back to its recorded mode and state"
    );
    assert_eq!(host.ars, Some(1));
    assert!(host.shell_up);
    assert_eq!(host.session_shell, None, "the session shell is unset again");
    assert_eq!(host.alive("explorer", 1), 1);
    let home = plan.relaunch_target("XboxPcAppCE").unwrap().clone();
    let reopened: Vec<_> = host
        .ran
        .iter()
        .filter(|a| a.iter().any(|x| x.contains(&home)))
        .collect();
    assert_eq!(
        reopened.len(),
        1,
        "the Xbox gaming home reopens once: {:?}",
        host.ran
    );
    assert!(!host
        .ran
        .iter()
        .any(|a| a.iter().any(|x| x.contains("Antigravity"))));
}

#[test]
fn protected_processes_and_services_are_never_touched() {
    let mut plan = WindowsPlan::from_ssot(&vendor()).unwrap();
    // Bypass the SSOT refusal on purpose: the toggle itself must still never touch them.
    plan.close_processes
        .extend(strings(&["claude", "pwsh", "vmmemWSL"]));
    plan.close_apps.push("WindowsTerminal.exe".into());
    plan.services.extend(strings(&["sshd", "WSLService"]));
    let mut host = FakeWin::new(&plan);
    let protected_pids: BTreeSet<u32> = host
        .processes
        .iter()
        .filter(|p| plan.process_protected(&p.name))
        .map(|p| p.pid)
        .collect();
    assert!(!protected_pids.is_empty());
    let (user, _) = windows_user_on(&plan, &mut host, None, false).unwrap();
    let (admin, _) = windows_admin_on(&plan, &mut host, None, 1).unwrap();
    let alive: BTreeSet<u32> = host.processes.iter().map(|p| p.pid).collect();
    assert!(
        protected_pids.is_subset(&alive),
        "a protected process was closed"
    );
    for name in ["claude", "pwsh", "WindowsTerminal", "vmmemWSL", "sshd"] {
        assert!(
            !host.terminated.iter().any(|t| windows_name_eq(t, name)),
            "{name}"
        );
    }
    assert!(user.protected_skipped.iter().any(|n| n == "claude"));
    assert!(host.services["sshd"].running && host.services["sshd"].mode == "Auto");
    assert!(host.services["WSLService"].running);
    assert!(admin.protected_skipped.iter().any(|n| n == "WSLService"));
    assert!(!admin.services.iter().any(|r| r.name == "sshd"));
}

#[test]
fn a_second_on_keeps_the_first_record() {
    let plan = WindowsPlan::from_ssot(&vendor()).unwrap();
    let mut host = FakeWin::new(&plan);
    let before = host.snapshot();
    let (first, _) = windows_admin_on(&plan, &mut host, None, 1).unwrap();
    let (second, _) = windows_admin_on(&plan, &mut host, Some(through_file(&first)), 1).unwrap();
    assert_eq!(second.at, first.at);
    assert_eq!(
        second.auto_restart_shell,
        Some(1),
        "not the 0 the first on set"
    );
    let wallpaper = second
        .services
        .iter()
        .find(|r| r.name == "MiOS-Wallpaper-Service")
        .unwrap();
    assert_eq!(
        (wallpaper.start_mode.as_str(), wallpaper.state.as_str()),
        ("Auto", "Running")
    );
    windows_admin_off(&plan, &mut host, &second).unwrap();
    assert_eq!(host.snapshot(), before);
    assert_eq!(host.ars, Some(1));
}

#[test]
fn the_parts_refuse_the_wrong_context() {
    let plan = WindowsPlan::from_ssot(&vendor()).unwrap();
    let mut host = FakeWin::new(&plan);
    host.session = 0;
    assert!(windows_user_on(&plan, &mut host, None, true)
        .unwrap_err()
        .contains("session 0"));
    host.elevated = false;
    let before = host.snapshot();
    assert!(windows_admin_on(&plan, &mut host, None, 1)
        .unwrap_err()
        .contains("--admin"));
    assert_eq!(host.snapshot(), before);
    assert_eq!(host.ars, Some(1));
}

#[test]
fn the_extras_resolve_from_the_vendor_ssot() {
    let plan = WindowsPlan::from_ssot(&vendor()).unwrap();
    assert!(plan.disables_startup("OneDrive"));
    assert!(
        plan.disables_startup("MicrosoftEdgeAutoLaunch_0123ABCD"),
        "a trailing * is a prefix"
    );
    assert!(
        !plan.disables_startup("Steam"),
        "Remote Play needs Steam at sign-in"
    );
    assert!(!plan.disables_startup("Notepad"));
    assert!(
        plan.startup.run_keys.contains_key("Run") && plan.startup.run_keys.contains_key("Run32")
    );
    assert!(plan.task_listed(XBL_TASK));
    assert!(
        plan.task_listed(ONEDRIVE_REPORTING),
        "the SID suffix is matched as a prefix"
    );
    assert!(!plan.task_listed(DEFRAG));
    assert_eq!(plan.user_values.len(), 6);
    assert!(plan.user_values.iter().all(|v| v.value == 0));
    assert_eq!(plan.power.ac.len(), 3);
    assert_eq!(plan.power.prefer_schemes[1], HIGH);
    assert!(
        !plan.features.apply,
        "the default never touches a feature: a change can need a reboot"
    );
    assert_eq!(
        plan.features.disable.last().map(String::as_str),
        Some("MediaPlayback")
    );
}

#[test]
fn a_startup_list_matching_steam_is_refused() {
    let mut doc = vendor();
    doc["blade"]["headless"]["windows"]["startup_disable"]
        .as_array_mut()
        .unwrap()
        .push(Value::String("Ste*".into()));
    let err = WindowsPlan::from_ssot(&doc).unwrap_err();
    assert!(err.contains("steam") && err.contains("protected"), "{err}");
}

fn features_opted_in() -> WindowsPlan {
    let mut doc = vendor();
    doc["blade"]["headless"]["windows"]["features_apply"] = Value::Bool(true);
    WindowsPlan::from_ssot(&doc).unwrap()
}

#[test]
fn the_extras_turn_off_and_back_exactly() {
    let plan = features_opted_in();
    let mut host = FakeWin::new(&plan);
    let before = host.extras.clone();

    let (user, _) = windows_user_on(&plan, &mut host, None, false).unwrap();
    let (admin, report) = windows_admin_on(&plan, &mut host, None, 1).unwrap();
    let e = &host.extras;
    let run = |machine: bool, kind: &str, name: &str| {
        e.startup[&(machine, kind.to_owned(), name.to_owned())].clone()
    };
    assert_eq!(
        run(false, "Run", "OneDrive"),
        Some(STARTUP_DISABLED.to_vec())
    );
    assert_eq!(
        run(false, "Run", "Steam"),
        Some(STEAM_ON.to_vec()),
        "Steam stays on at sign-in"
    );
    assert_eq!(
        run(false, "Run", "Notepad"),
        None,
        "an unlisted entry is untouched"
    );
    assert_eq!(run(true, "Run32", "Teams"), Some(STARTUP_DISABLED.to_vec()));
    assert_eq!(user.startup.len(), 1);
    assert_eq!(
        user.startup[0].approved, None,
        "OneDrive had no StartupApproved value"
    );
    assert_eq!(
        admin.startup.len(),
        1,
        "EADesktop was already disabled: not recorded"
    );
    assert_eq!(
        admin.startup[0].approved.as_deref(),
        Some("060000000909090909090909")
    );
    for v in &plan.user_values {
        assert_eq!(e.dwords[&(v.key.clone(), v.name.clone())], 0, "{}", v.name);
    }
    assert_eq!(
        user.values.len(),
        5,
        "GameDVR_Enabled was already 0: not recorded"
    );
    assert_eq!(e.tasks[XBL_TASK], Some(false));
    assert_eq!(e.tasks[ONEDRIVE_REPORTING], Some(false));
    assert_eq!(
        e.tasks[ONEDRIVE_UPDATE], None,
        "an unreadable state is left alone"
    );
    assert_eq!(e.tasks[DEFRAG], Some(true), "an unlisted task is untouched");
    assert_eq!(
        admin.tasks.len(),
        2,
        "the already disabled OneDrive Startup task is not ours"
    );
    assert!(report.iter().any(|l| l.contains("state unreadable")));
    assert_eq!(e.active, HIGH, "High performance is present and preferred");
    assert_eq!(
        e.power[&(HIGH.to_owned(), SUB_VIDEO.to_owned(), VIDEO_IDLE.to_owned())],
        60
    );
    assert_eq!(
        e.power[&(
            HIGH.to_owned(),
            SUB_SLEEP.to_owned(),
            STANDBY_IDLE.to_owned()
        )],
        0
    );
    assert_eq!(
        e.power[&(
            BALANCED.to_owned(),
            SUB_VIDEO.to_owned(),
            VIDEO_IDLE.to_owned()
        )],
        600
    );
    let power = admin.power.clone().unwrap();
    assert_eq!(
        (power.active_before.as_str(), power.scheme.as_str()),
        (BALANCED, HIGH)
    );
    assert_eq!(e.features["MediaPlayback"], "Disabled");
    assert_eq!(e.features["WorkFolders-Client"], "Disabled");
    assert_eq!(
        admin.features.len(),
        4,
        "WorkFolders was already off; InternetPrinting is not on this build"
    );
    assert!(admin
        .features
        .iter()
        .any(|f| f.name == "MediaPlayback" && f.reboot_pending));
    assert!(report.iter().any(|l| l.contains("not on this build")));

    // A second `on` keeps the first record.
    let (user2, _) = windows_user_on(&plan, &mut host, Some(through_file(&user)), false).unwrap();
    let (admin2, _) = windows_admin_on(&plan, &mut host, Some(through_file(&admin)), 1).unwrap();
    assert_eq!(
        (&user2.startup, &user2.values),
        (&user.startup, &user.values)
    );
    assert_eq!(admin2.startup, admin.startup);
    assert_eq!(admin2.tasks, admin.tasks);
    assert_eq!(
        admin2.power, admin.power,
        "not the High performance now active"
    );
    assert_eq!(admin2.features, admin.features);

    let report = windows_admin_off(&plan, &mut host, &through_file(&admin2)).unwrap();
    windows_user_off(&plan, &mut host, Some(&through_file(&user2))).unwrap();
    assert_eq!(
        host.extras, before,
        "every value, task, scheme and feature back as recorded"
    );
    assert!(report
        .iter()
        .any(|l| l.contains("MediaPlayback") && l.contains("next reboot")));
}

#[test]
fn features_stay_untouched_by_default() {
    let plan = WindowsPlan::from_ssot(&vendor()).unwrap();
    let mut host = FakeWin::new(&plan);
    let features = host.extras.features.clone();
    let (admin, report) = windows_admin_on(&plan, &mut host, None, 1).unwrap();
    assert!(admin.features.is_empty());
    assert_eq!(host.extras.features, features);
    assert!(report.iter().any(|l| l.contains("features_apply = false")));
    windows_admin_off(&plan, &mut host, &admin).unwrap();
    assert_eq!(host.extras.features, features);
}

#[test]
fn schtasks_and_dism_output_parse() {
    let csv = "\r\n\"\\Microsoft\\XblGameSave\\XblGameSaveTask\",\"N/A\",\"Ready\"\r\n\
               \"\\OneDrive Startup Task-S-1\",\"11/29/2026 9:00:00 AM\",\"Disabled\"\r\n\
               \"\\Lokal\",\"N/A\",\"Bereit\"\r\n\
               INFO: something\r\n";
    let tasks = parse_schtasks_csv(csv);
    assert_eq!(tasks.len(), 3);
    assert_eq!(tasks[0].path, XBL_TASK);
    assert_eq!(tasks[0].enabled, Some(true));
    assert_eq!(tasks[1].enabled, Some(false));
    assert_eq!(
        tasks[2].enabled, None,
        "a localized status is never guessed"
    );
    let dism = "Deployment Image Servicing and Management tool\r\n\r\nFeature Name : MediaPlayback\r\nDisplay Name : Media Features\r\nRestart Required : Possible\r\nState : Disable Pending\r\n";
    assert_eq!(parse_dism_state(dism).as_deref(), Some("Disable Pending"));
    assert_eq!(parse_dism_state("nothing here"), None);
    assert!(startup_enabled(None));
    assert!(startup_enabled(Some(&STEAM_ON)));
    assert!(startup_enabled(Some(&TEAMS_ON)));
    assert!(!startup_enabled(Some(&STARTUP_DISABLED)));
}

/// The prototype's live state files on MiOS-Xbox (Windows PowerShell 5.1 ConvertTo-Json, BOM).
const LIVE_ADMIN: &str = "\u{feff}{\r\n    \"mode\":  \"headless\",\r\n    \"at\":  \"2026-11-29T03:52:19.9189574Z\",\r\n    \"services\":  [\r\n                     {\r\n                         \"name\":  \"GamingServices\",\r\n                         \"start_mode\":  \"Auto\",\r\n                         \"state\":  \"Running\"\r\n                     },\r\n                     {\r\n                         \"name\":  \"XblAuthManager\",\r\n                         \"start_mode\":  \"Manual\",\r\n                         \"state\":  \"Running\"\r\n                     },\r\n                     {\r\n                         \"name\":  \"WSearch\",\r\n                         \"start_mode\":  \"Auto\",\r\n                         \"state\":  \"Running\"\r\n                     },\r\n                     {\r\n                         \"name\":  \"SysMain\",\r\n                         \"start_mode\":  \"Auto\",\r\n                         \"state\":  \"Stopped\"\r\n                     },\r\n                     {\r\n                         \"name\":  \"DiagTrack\",\r\n                         \"start_mode\":  \"Disabled\",\r\n                         \"state\":  \"Stopped\"\r\n                     },\r\n                     {\r\n                         \"name\":  \"MiOS-Wallpaper-Service\",\r\n                         \"start_mode\":  \"Auto\",\r\n                         \"state\":  \"Running\"\r\n                     }\r\n                 ],\r\n    \"auto_restart_shell\":  1\r\n}";

#[test]
fn a_list_that_closes_steam_is_refused() {
    let mut doc = vendor();
    doc["blade"]["headless"]["windows"]["close_apps"]
        .as_array_mut()
        .unwrap()
        .push(Value::String("steam".into()));
    let err = WindowsPlan::from_ssot(&doc).unwrap_err();
    assert!(err.contains("steam") && err.contains("protected"), "{err}");
}

#[test]
fn a_trustedinstaller_protected_service_is_cannot_stop_and_left_alone() {
    let mut doc = vendor();
    let w = &mut doc["blade"]["headless"]["windows"];
    let protected = w["protected_services"].as_array_mut().unwrap();
    protected.retain(|v| v.as_str() != Some("GamingServices"));
    w["services"]
        .as_array_mut()
        .unwrap()
        .push(Value::String("GamingServices".into()));
    let plan = WindowsPlan::from_ssot(&doc).unwrap();
    let mut host = FakeWin::new(&plan);
    let (admin, _) = windows_admin_on(&plan, &mut host, None, 1).unwrap();
    let r = admin
        .services
        .iter()
        .find(|r| r.name == "GamingServices")
        .unwrap();
    assert_eq!(r.outcome.as_deref(), Some("cannot-stop"));
    assert!(host.services["GamingServices"].running);
    assert_eq!(host.services["GamingServices"].mode, "Auto");
    let admin = through_file(&admin);
    windows_admin_off(&plan, &mut host, &admin).unwrap();
    assert!(host.services["GamingServices"].running);
    assert_eq!(host.services["GamingServices"].mode, "Auto");
}

const LIVE_USER: &str = r#"{
  "mode": "headless",
  "at": "2026-11-29T03:45:48.2805666Z",
  "closed": [
    { "name": "XboxPcAppFT", "pid": 13652, "cmd": "\"C:\\Program Files\\WindowsApps\\x\\XboxPcAppFT.exe\" -Embedding", "relaunch": false },
    { "name": "TextInputHost", "pid": 7720, "cmd": "", "relaunch": false },
    { "name": "Antigravity", "pid": 36136, "cmd": "x", "relaunch": true },
    { "name": "Antigravity", "pid": 20796, "cmd": "y", "relaunch": true }
  ],
  "explorer": "still-running",
  "free_mb_before": 5517,
  "landing": "wt -p MiOS-WIN",
  "free_mb_after": 5956,
  "shell_prev": "<unset>",
  "shell": "\"C:\\Users\\user\\AppData\\Local\\Microsoft\\WindowsApps\\wt.exe\" --fullscreen -w mios-headless -p MiOS-WIN"
}"#;

#[test]
fn the_prototype_live_state_turns_off_with_the_new_code() {
    let plan = WindowsPlan::from_ssot(&vendor()).unwrap();
    let admin: AdminState = parse_state(LIVE_ADMIN.as_bytes()).unwrap();
    let user: UserState = parse_state(LIVE_USER.as_bytes()).unwrap();
    assert_eq!(admin.auto_restart_shell, Some(1));
    assert_eq!(user.closed.len(), 4);
    // The machine as the prototype left it: wallpaper and search stopped and Manual, the
    // TrustedInstaller-protected gaming services untouched, the shell gone, AutoRestartShell 0.
    let mut host = FakeWin::new(&plan);
    host.services
        .get_mut("MiOS-Wallpaper-Service")
        .unwrap()
        .mode = "Manual".into();
    host.services
        .get_mut("MiOS-Wallpaper-Service")
        .unwrap()
        .running = false;
    host.services.get_mut("WSearch").unwrap().mode = "Manual".into();
    host.services.get_mut("WSearch").unwrap().running = false;
    host.services.get_mut("SysMain").unwrap().mode = "Manual".into();
    host.services.get_mut("XblAuthManager").unwrap().running = false;
    host.services.get_mut("XblGameSave").unwrap().running = false;
    host.ars = Some(0);
    host.shell_up = false;
    host.session_shell = Some(LIVE_SHELL.into());
    host.processes.retain(|p| p.name != "explorer");
    assert_eq!(user.shell.as_deref(), Some(LIVE_SHELL));
    assert_eq!(
        session_shell_line(&plan, LOCAL),
        LIVE_SHELL,
        "the line the prototype set"
    );
    windows_admin_off(&plan, &mut host, &admin).unwrap();
    windows_user_off(&plan, &mut host, Some(&user)).unwrap();
    assert_eq!(
        host.session_shell, None,
        "shell_prev <unset>: the value is removed"
    );
    let s = &host.services;
    assert_eq!(
        (
            s["MiOS-Wallpaper-Service"].mode.as_str(),
            s["MiOS-Wallpaper-Service"].running
        ),
        ("Auto", true)
    );
    assert_eq!(
        (s["WSearch"].mode.as_str(), s["WSearch"].running),
        ("Auto", true)
    );
    assert!(
        s["WSearch"].delayed,
        "the delayed-start flag survives the round trip"
    );
    assert_eq!(
        (s["SysMain"].mode.as_str(), s["SysMain"].running),
        ("Auto", false)
    );
    assert!(s["XblAuthManager"].running);
    assert_eq!(s["DiagTrack"].mode, "Disabled");
    assert!(s["GamingServices"].running);
    assert_eq!(host.ars, Some(1));
    assert!(host.shell_up);
    let home = plan.relaunch_target("XboxPcAppFT").unwrap();
    assert!(host
        .ran
        .iter()
        .any(|a| a.iter().any(|x| x.contains(home.as_str()))));
    assert!(!host
        .ran
        .iter()
        .any(|a| a.iter().any(|x| x.contains("Antigravity"))));
}

#[test]
fn the_session_shell_is_recorded_and_restored() {
    let plan = WindowsPlan::from_ssot(&vendor()).unwrap();
    assert_eq!(session_shell_line(&plan, LOCAL), LIVE_SHELL);
    assert_eq!(
        command_line(&strings(&[
            r"C:\a b\x.exe",
            "plain",
            "two words",
            r#"q"t"#,
            r"tail\"
        ])),
        r#""C:\a b\x.exe" plain "two words" "q\"t" tail\"#
    );

    // Unset before: on sets the tmux-os shell, off removes it again.
    let mut host = FakeWin::new(&plan);
    let (state, _) = windows_user_on(&plan, &mut host, None, false).unwrap();
    assert_eq!(state.shell_prev.as_deref(), Some(SHELL_UNSET));
    assert_eq!(state.shell.as_deref(), Some(LIVE_SHELL));
    assert_eq!(host.session_shell.as_deref(), Some(LIVE_SHELL));
    // A second on keeps the first record, never recording its own value as the previous one.
    let (state, _) = windows_user_on(&plan, &mut host, Some(through_file(&state)), false).unwrap();
    assert_eq!(state.shell_prev.as_deref(), Some(SHELL_UNSET));
    windows_user_off(&plan, &mut host, Some(&through_file(&state))).unwrap();
    assert_eq!(host.session_shell, None);

    // An operator's own session shell comes back exactly.
    let mut host = FakeWin::new(&plan);
    host.session_shell = Some(r"C:\Tools\shell.exe /x".into());
    let (state, _) = windows_user_on(&plan, &mut host, None, false).unwrap();
    assert_eq!(state.shell_prev.as_deref(), Some(r"C:\Tools\shell.exe /x"));
    assert_eq!(host.session_shell.as_deref(), Some(LIVE_SHELL));
    windows_user_off(&plan, &mut host, Some(&state)).unwrap();
    assert_eq!(
        host.session_shell.as_deref(),
        Some(r"C:\Tools\shell.exe /x")
    );

    // Already the tmux-os shell with no record (set by hand): its previous value was the default.
    let mut host = FakeWin::new(&plan);
    host.session_shell = Some(LIVE_SHELL.into());
    let (state, _) = windows_user_on(&plan, &mut host, None, false).unwrap();
    assert_eq!(state.shell_prev.as_deref(), Some(SHELL_UNSET));

    // No state file at all: off still removes a tmux-os session shell, and leaves any other alone.
    let mut host = FakeWin::new(&plan);
    host.session_shell = Some(LIVE_SHELL.into());
    windows_user_off(&plan, &mut host, None).unwrap();
    assert_eq!(host.session_shell, None);
    host.session_shell = Some(r"C:\Tools\shell.exe".into());
    windows_user_off(&plan, &mut host, None).unwrap();
    assert_eq!(host.session_shell.as_deref(), Some(r"C:\Tools\shell.exe"));
}

#[test]
fn steam_logon_task_round_trips_and_generates_expected_xml() {
    let plan = WindowsPlan::from_ssot(&vendor()).unwrap();
    let mut host = FakeWin::new(&plan);
    let (user, report) = windows_user_on(&plan, &mut host, None, false).unwrap();
    assert_eq!(
        user.steam_task.as_deref(),
        Some(r"\MiOS\mios-headless-steam")
    );
    assert!(report
        .iter()
        .any(|l| l.contains(r"\MiOS\mios-headless-steam") && l.contains("registered")));
    let xml = host
        .extras
        .logon_tasks
        .get(r"\MiOS\mios-headless-steam")
        .expect("steam logon task registered on headless on");
    assert!(xml.contains("<LogonTrigger>"));
    assert!(xml.contains("<Delay>PT20S</Delay>"));
    assert!(xml.contains("<RunLevel>LeastPrivilege</RunLevel>"));
    assert!(xml.contains(&format!(
        "<Command>{}\\MiOS\\bin\\mios-launch.exe</Command>",
        LOCAL
    )));
    assert!(xml.contains("<Arguments>--headless steam-reconcile</Arguments>"));

    // off removes the task; a second off with no state is idempotent.
    let user = through_file(&user);
    windows_user_off(&plan, &mut host, Some(&user)).unwrap();
    assert!(!host
        .extras
        .logon_tasks
        .contains_key(r"\MiOS\mios-headless-steam"));
    windows_user_off(&plan, &mut host, None).unwrap();
}

#[test]
fn steam_reconcile_positive_and_negative_controls() {
    let plan = WindowsPlan::from_ssot(&vendor()).unwrap();
    assert_eq!(
        extract_executable_path(r#""C:\Program Files (x86)\Steam\steam.exe" -silent"#).as_deref(),
        Some(r"C:\Program Files (x86)\Steam\steam.exe")
    );
    assert_eq!(
        extract_executable_path(r"C:\Steam\steam.exe -silent").as_deref(),
        Some(r"C:\Steam\steam.exe")
    );

    // Positive control: headless shell (wt.exe) active + Steam not running -> launches Steam -silent.
    let mut host = FakeWin::new(&plan);
    host.session_shell = Some(LIVE_SHELL.into());
    let msg = windows_steam_reconcile(&plan, &mut host).unwrap();
    assert!(msg.contains("launched"), "{msg}");
    assert_eq!(
        host.ran,
        vec![strings(&[
            r"C:\Program Files (x86)\Steam\steam.exe",
            "-silent"
        ])]
    );

    // Negative control 1: Winlogon shell is unset (default explorer) -> skips without launching.
    let mut host = FakeWin::new(&plan);
    host.session_shell = None;
    let msg = windows_steam_reconcile(&plan, &mut host).unwrap();
    assert!(msg.contains("skipped"), "{msg}");
    assert!(host.ran.is_empty());

    // Negative control 1b: Winlogon shell explicitly names explorer.exe -> skips.
    let mut host = FakeWin::new(&plan);
    host.session_shell = Some(r"C:\Windows\explorer.exe".into());
    let msg = windows_steam_reconcile(&plan, &mut host).unwrap();
    assert!(msg.contains("skipped"), "{msg}");
    assert!(host.ran.is_empty());

    // Negative control 2: Steam is already running in the session -> skips without duplicate launch.
    let mut host = FakeWin::new(&plan);
    host.session_shell = Some(LIVE_SHELL.into());
    host.spawn("steam", 1);
    let msg = windows_steam_reconcile(&plan, &mut host).unwrap();
    assert!(msg.contains("already running"), "{msg}");
    assert!(host.ran.is_empty());

    // Negative control 3: steam_process missing from protected_processes -> refused.
    let mut unprotected = plan.clone();
    unprotected
        .protected_processes
        .retain(|p| !windows_name_eq(p, "steam"));
    let mut host = FakeWin::new(&unprotected);
    host.session_shell = Some(LIVE_SHELL.into());
    let err = windows_steam_reconcile(&unprotected, &mut host).unwrap_err();
    assert!(err.contains("protected_processes"), "{err}");
    assert!(host.ran.is_empty());
}

// ---------------------------------------------------------------------------
// Linux: an in-memory Blade
// ---------------------------------------------------------------------------

struct FakeLinux {
    default: String,
    aliases: BTreeMap<String, String>,
    installed: BTreeSet<String>,
    active: BTreeSet<String>,
    sessions: Vec<LoginSession>,
    ended: Vec<String>,
    console: String,
    console_tty: String,
}

fn session(id: &str, class: &str, kind: &str, tty: &str) -> LoginSession {
    LoginSession {
        id: id.into(),
        user: if class == "greeter" { "greetd" } else { "mios" }.into(),
        class: class.into(),
        kind: kind.into(),
        state: "active".into(),
        tty: tty.into(),
        remote: false,
    }
}

impl FakeLinux {
    fn graphical_blade(plan: &LinuxPlan) -> Self {
        let mut aliases = BTreeMap::new();
        aliases.insert(
            "display-manager.service".to_owned(),
            "greetd.service".to_owned(),
        );
        FakeLinux {
            default: "mios-hybrid.target".into(),
            aliases,
            installed: ["greetd.service".to_owned(), plan.console_unit.clone()].into(),
            active: ["greetd.service".to_owned(), "sshd.service".to_owned()].into(),
            sessions: vec![
                session("c1", "greeter", "wayland", &plan.console_tty),
                session("4", "user", "tty", ""),
            ],
            ended: Vec::new(),
            console: plan.console_unit.clone(),
            console_tty: plan.console_tty.clone(),
        }
    }
}

impl LinuxHost for FakeLinux {
    fn now(&self) -> String {
        utc_stamp(1_700_000_000)
    }
    fn default_target(&self) -> Result<String, String> {
        Ok(self.default.clone())
    }
    fn set_default_target(&mut self, target: &str) -> Result<(), String> {
        self.default = target.into();
        Ok(())
    }
    fn unit_id(&self, unit: &str) -> Result<Option<String>, String> {
        let id = self
            .aliases
            .get(unit)
            .cloned()
            .unwrap_or_else(|| unit.to_owned());
        Ok(self.installed.contains(&id).then_some(id))
    }
    fn active(&self, unit: &str) -> Result<bool, String> {
        Ok(self.active.contains(unit))
    }
    fn start(&mut self, unit: &str) -> Result<(), String> {
        if unit == "greetd.service" {
            // greetd Conflicts= the getty on its VT: starting it ends a console login there.
            self.active.remove(&self.console.clone());
            let tty = self.console_tty.clone();
            let (gone, kept): (Vec<_>, Vec<_>) = self
                .sessions
                .drain(..)
                .partition(|s| s.tty == tty && s.class == "user");
            self.ended.extend(gone.into_iter().map(|s| s.id));
            self.sessions = kept;
            self.sessions
                .push(session("c2", "greeter", "wayland", &tty));
        }
        self.active.insert(unit.into());
        Ok(())
    }
    fn stop(&mut self, unit: &str) -> Result<(), String> {
        if unit == "greetd.service" {
            // Stopping the display manager ends every session it started.
            let (gone, kept): (Vec<_>, Vec<_>) = self
                .sessions
                .drain(..)
                .partition(|s| s.class == "greeter" || s.kind == "wayland" || s.kind == "x11");
            self.ended
                .extend(gone.into_iter().filter(|s| s.class == "user").map(|s| s.id));
            self.sessions = kept;
        }
        self.active.remove(unit);
        Ok(())
    }
    fn sessions(&self) -> Result<Vec<LoginSession>, String> {
        Ok(self.sessions.clone())
    }
}

#[test]
fn linux_on_then_off_with_an_idle_greeter_restores_exactly() {
    let plan = LinuxPlan::from_ssot(&vendor()).unwrap();
    let mut host = FakeLinux::graphical_blade(&plan);
    let (default_before, active_before) = (host.default.clone(), host.active.clone());

    let (state, _) = linux_on(&plan, &mut host, None).unwrap();
    assert_eq!(host.default, plan.headless_target);
    assert!(
        !host.active.contains("greetd.service"),
        "the idle greeter is stopped"
    );
    assert!(
        host.active.contains(&plan.console_unit),
        "the console login is up"
    );
    assert!(host.active.contains("sshd.service"));
    assert!(host.ended.is_empty(), "no logged-in session ended");
    assert_eq!(state.display_manager.as_deref(), Some("greetd.service"));
    let state: LinuxState = through_file(&state);
    assert_eq!(
        linux_boot_target(&plan, Some(&state), "mios-hybrid.target"),
        plan.headless_target
    );

    let (left, _) = linux_off(&plan, &mut host, &state).unwrap();
    assert!(left.is_none());
    assert_eq!(host.default, default_before);
    assert_eq!(host.active, active_before);
    assert!(host.ended.is_empty());
    assert_eq!(
        linux_boot_target(&plan, None, "mios-hybrid.target"),
        "mios-hybrid.target"
    );
}

#[test]
fn linux_on_keeps_a_logged_in_graphical_session() {
    let plan = LinuxPlan::from_ssot(&vendor()).unwrap();
    let mut host = FakeLinux::graphical_blade(&plan);
    host.sessions = vec![session("2", "user", "wayland", &plan.console_tty)];
    let (state, report) = linux_on(&plan, &mut host, None).unwrap();
    assert!(
        host.active.contains("greetd.service"),
        "kept serving the session"
    );
    assert!(host.ended.is_empty());
    assert_eq!(
        host.default, plan.headless_target,
        "headless from the next boot"
    );
    assert_eq!(state.kept_sessions.len(), 1);
    assert!(report.iter().any(|l| l.contains("next boot")), "{report:?}");
    let (left, _) = linux_off(&plan, &mut host, &state).unwrap();
    assert!(left.is_none());
    assert_eq!(host.default, "mios-hybrid.target");
    assert!(host.ended.is_empty());
}

#[test]
fn linux_off_never_ends_a_console_login() {
    let plan = LinuxPlan::from_ssot(&vendor()).unwrap();
    let mut host = FakeLinux::graphical_blade(&plan);
    let (state, _) = linux_on(&plan, &mut host, None).unwrap();
    host.sessions
        .push(session("7", "user", "tty", &plan.console_tty));
    let (left, report) = linux_off(&plan, &mut host, &state).unwrap();
    let left = left.expect("state kept while the console login is up");
    assert!(host.ended.is_empty(), "{report:?}");
    assert!(!host.active.contains("greetd.service"));
    assert_eq!(
        host.default, "mios-hybrid.target",
        "the boot default is back already"
    );
    host.sessions.retain(|s| s.id != "7");
    let (left, _) = linux_off(&plan, &mut host, &left).unwrap();
    assert!(left.is_none());
    assert!(host.active.contains("greetd.service"));
    assert_eq!(host.default, "mios-hybrid.target");
}

#[test]
fn linux_on_a_headless_guest_changes_nothing() {
    let plan = LinuxPlan::from_ssot(&vendor()).unwrap();
    let mut host = FakeLinux::graphical_blade(&plan);
    host.default = plan.headless_target.clone();
    host.installed.clear();
    host.active = ["sshd.service".to_owned()].into();
    host.sessions.clear();
    let (state, _) = linux_on(&plan, &mut host, None).unwrap();
    assert!(!state.default_set && !state.display_manager_stopped);
    assert_eq!(host.active, ["sshd.service".to_owned()].into());
    let (left, _) = linux_off(&plan, &mut host, &state).unwrap();
    assert!(left.is_none());
    assert_eq!(host.default, plan.headless_target);
}
