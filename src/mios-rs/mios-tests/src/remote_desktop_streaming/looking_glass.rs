// AI-hint: Tests of Looking Glass, device forwarding and the RDP server set-up on Linux and Windows.
// AI-related: src/mios-rs/mios-tests/src/support.rs, src/mios-rs/mios-tests/src/remote_desktop_streaming.rs, usr/libexec/mios/mios-rdp, usr/lib/mios/selinux-rdp.sh, usr/share/mios/windows/mios-looking-glass-idd.ps1
use super::stage::miosd_in;
use crate::support::*;
use regex::Regex;
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    os::unix::fs::MetadataExt,
    path::Path,
};

type Any<T> = Result<T, Box<dyn std::error::Error>>;

const SHIPPED: &str = "usr/share/mios/mios.toml";
const GUEST_SCRIPT: &str = "usr/share/mios/windows/mios-looking-glass-idd.ps1";

/// A domain as virt-manager makes it: no SPICE, no framebuffer, one core per vCPU.
const DRIFTED: &str = "<domain type='kvm'><name>mios-xbox-current</name><vcpu>8</vcpu>\
    <devices><graphics type='vnc' port='-1' autoport='yes'/></devices></domain>\n";

/// setup-looking-glass.py on the shipped settings with `section` over [vm.looking_glass]. `first` is shell to run before it.
fn setup_after(first: &str, dir: &Path, section: &str, args: &[&str]) -> Run {
    let password = dir.join("vm/vnc.passwd");
    let own = format!("[vm.looking_glass]\nvnc_passwd_file = {password:?}\n{section}\n");
    write(&dir.join("own/mios.toml"), &own);
    let script = format!("{first}\nexec tools/lib/miosd.sh setup-looking-glass.py \"$@\"");
    run("sh")
        .args(["-c", &script, "sh"])
        .args(args)
        .env("MIOS_TOML_ROOT", dir)
        .env("MIOS_VENDOR_TOML", repo().join(SHIPPED))
        .env("MIOS_HOST_TOML", "/dev/null")
        .env("MIOS_USER_TOML", dir.join("own/mios.toml"))
}
fn setup(dir: &Path, section: &str, args: &[&str]) -> Run {
    setup_after("", dir, section, args)
}

fn mode(path: &Path) -> u32 {
    fs::metadata(path).unwrap().mode() & 0o7777
}

fn looking_glass(key: &str) -> String {
    match setting(&["vm", "looking_glass", key]) {
        toml::Value::String(value) => value.clone(),
        value => value.to_string(),
    }
}

/// The guest script, and the sign-in mirror script it writes in the guest.
fn guest_scripts() -> Any<(String, String)> {
    let whole = text(GUEST_SCRIPT).replace("\r\n", "\n");
    let inner = Regex::new(r"(?s)\$mirrorScript -Value @'\n(.*?)\n'@")?;
    let mirror = inner.captures(&whole).ok_or("no mirror script")?[1].to_owned();
    Ok((whole, mirror))
}

/// Runs `body` in PowerShell with only function `name` of the guest script defined; %SCRIPT% is the script's path.
fn with_guest_function(name: &str, body: &str) -> Any<String> {
    let script = r"$e=$null
$ast=[System.Management.Automation.Language.Parser]::ParseFile('%SCRIPT%',[ref]$null,[ref]$e)
$f=$ast.FindAll({param($a) $a -is [System.Management.Automation.Language.FunctionDefinitionAst] -and $a.Name -eq '%NAME%'}, $true) | Select-Object -First 1
if (-not $f) { throw 'function %NAME% not found' }
. ([scriptblock]::Create($f.Extent.Text))
";
    let script = (script.to_owned() + body)
        .replace("%NAME%", name)
        .replace("%SCRIPT%", &repo().join(GUEST_SCRIPT).to_string_lossy());
    powershell(&script).ok()
}
fn powershell(script: &str) -> Run {
    run("pwsh")
        .args(["-NoProfile", "-NonInteractive", "-Command", script])
        .limit(120)
}

/// What the mirror script asked Windows for, and its log, with this many monitors and this SetDisplayConfig answer.
fn mirror_calls(script: &str, monitors: u32, answer: u32) -> Any<(Vec<String>, String)> {
    const WINDOWS: &str = r#"Add-Type -Namespace MiOS -Name Display -MemberDefinition @"
public static int SetDisplayConfig(uint a, System.IntPtr b, uint c, System.IntPtr d, uint f) { System.IO.File.AppendAllText(System.Environment.GetEnvironmentVariable("T_OUT"), "SDC " + f + "\n"); return int.Parse(System.Environment.GetEnvironmentVariable("T_RC")); }
public static int GetSystemMetrics(int i) { return i == 80 ? int.Parse(System.Environment.GetEnvironmentVariable("T_MON")) : 0; }
"@"#;
    let native =
        Regex::new(r#"(?s)Add-Type -Namespace MiOS -Name Display -MemberDefinition @"\n.*?\n"@"#)?;
    let script = native.replace(script, regex::NoExpand(WINDOWS));
    has(&script, &["T_MON"])?;
    let dir = tempfile::tempdir()?;
    let (file, calls) = (dir.path().join("mirror.ps1"), dir.path().join("calls"));
    write(&file, &script);
    write(&calls, "");
    let start = "function Start-Process { param($FilePath, $ArgumentList, [switch]$Wait) Add-Content -LiteralPath $env:T_OUT ('DISPLAYSWITCH ' + $ArgumentList) }";
    powershell(&format!("{start}\n& '{}'", file.display()))
        .env("T_OUT", &calls)
        .env("T_MON", monitors.to_string())
        .env("T_RC", answer.to_string())
        .env("TEMP", dir.path())
        .env("SystemRoot", "C:\\Windows")
        .ok()?;
    let log = fs::read_to_string(dir.path().join("mios-display-mirror.log")).unwrap_or_default();
    let calls = fs::read_to_string(calls)?;
    Ok((calls.lines().map(|l| l.trim().to_owned()).collect(), log))
}

/// `mios-rdp ARGS` on these settings, and every question it asked mios-toml-get.
fn mios_rdp(settings: &toml::Table, args: &[&str]) -> Any<(Done, String)> {
    let dir = tempfile::tempdir()?;
    let (file, log) = (dir.path().join("mios.toml"), dir.path().join("asked"));
    write(&file, &toml::to_string(settings)?);
    write(&log, "");
    let getter = format!(
        "#!/bin/sh\necho \"$*\" >>'{}'\nexec '{}' \"$@\"\n",
        log.display(),
        repo().join("usr/libexec/mios/mios-toml-get").display()
    );
    let getter = stand_in(dir.path(), "getter", &getter);
    let tailnet = "#!/bin/sh\necho '{\"Self\": {\"DNSName\": \"mios-1.tail.test.\"}}'\n";
    stand_in(&dir.path().join("bin"), "tailscale", tailnet);
    let done = run("bash")
        .args(["usr/libexec/mios/mios-rdp"])
        .args(args)
        .path_first(&dir.path().join("bin"))
        .env("MIOS_TOML_GET", getter)
        .env("MIOS_MIOSD_BIN", miosd_in(&dir.path().join("bin")))
        .env("MIOS_NATIVE_BIN_DIR", "")
        .env("MIOS_VENDOR_TOML", &file)
        .env("MIOS_HOST_TOML", "/dev/null")
        .env("MIOS_USER_TOML", "/dev/null")
        .done()?;
    Ok((done, fs::read_to_string(log)?))
}

const USER_AT_CONSOLE: &str =
    " USERNAME              SESSIONNAME        ID  STATE   IDLE TIME  LOGON TIME
>user                  console             1  Active      none   11/28/2026 9:01 AM
";
const NOBODY_AT_CONSOLE: &str =
    " USERNAME              SESSIONNAME        ID  STATE   IDLE TIME  LOGON TIME
 admin                                     2  Disc          5  11/28/2026 8:00 AM
";

/// `mios-rdp windows-sessions`, with `query user` answering `users` (None: it cannot be run). `change` is [windows.remote] or [identity] keys.
fn windows_sessions(
    users: Option<&str>,
    change: &[(&str, &str, &str)],
    more: &[&str],
) -> Any<(Done, String)> {
    let mut settings: toml::Table =
        "[identity]\nusername = 'user'\nadmin_username = 'admin'\nhostname = 'mios-1.tail.test'\n[windows.remote]"
            .parse()?;
    let ports = ["windows_rdp", "sunshine"].map(|key| (key, setting(&["ports", key]).clone()));
    settings.insert(
        "ports".into(),
        toml::Table::from_iter(ports.map(|(k, v)| (k.into(), v))).into(),
    );
    settings["windows"]["remote"] = setting(&["windows", "remote"]).clone();
    settings["windows"]["remote"]["console_probe"] = "/nonexistent/query.exe".into();
    for (section, key, value) in change {
        let table = match *section {
            "identity" => &mut settings["identity"],
            _ => &mut settings["windows"]["remote"],
        };
        table[key] = (*value).into();
    }
    let file = tempfile::NamedTempFile::new()?;
    fs::write(file.path(), users.unwrap_or_default())?;
    let file = file.path().to_string_lossy();
    let mut args = vec!["windows-sessions"];
    if users.is_some() {
        args.extend(["--quser", &file]);
    }
    args.extend(more);
    mios_rdp(&settings, &args)
}
fn windows_choices(users: Option<&str>, change: &[(&str, &str, &str)]) -> Any<serde_json::Value> {
    let (done, _) = windows_sessions(users, change, &[])?;
    if done.code != 0 {
        return Err(done.err.into());
    }
    Ok(serde_json::from_str(&done.out)?)
}
/// The RDP choices of an answer: (user, has a warning).
fn rdp_users(answer: &serde_json::Value) -> Vec<(&str, bool)> {
    let options = answer["options"].as_array().unwrap().iter();
    options
        .filter(|one| one["transport"] == "rdp")
        .map(|one| (one["user"].as_str().unwrap(), one.get("warning").is_some()))
        .collect()
}

/// A machine whose SELinux tools read and change files instead of the policy.
struct Policy(tempfile::TempDir);
impl Policy {
    fn new() -> Policy {
        let policy = Policy(tempfile::tempdir().unwrap());
        for (name, value) in [
            ("mode", "Enforcing\n"),
            ("port", "8340\n"),
            ("allow", "allow gnome_remote_desktop_t gnome_remote_desktop_port_t:tcp_socket name_bind;\n"),
            ("all", "gnome_remote_desktop_port_t tcp 3389-3399\nhttp_port_t tcp 80, 443\nunreserved_port_t tcp 1024-32767\nephemeral_port_t tcp 32768-60999\n"),
            ("local", ""),
            ("added", ""),
        ] {
            policy.set(name, value);
        }
        let here = policy.0.path().display();
        for (name, script) in [
            ("getenforce", "cat mode"),
            ("sesearch", "cat allow"),
            ("getter", "case \"$*\" in 'remote.gnome port_key') echo rdp_gnome;; 'ports rdp_gnome') cat port;; *) exit 2;; esac"),
            ("semanage", "case \"$*\" in 'port -l') cat all;; 'port -C -l') cat local;;
'port -a -t gnome_remote_desktop_port_t -p tcp '*) echo \"$7\" >>added; echo \"gnome_remote_desktop_port_t tcp $7\" | tee -a all >>local;; *) exit 3;; esac"),
        ] {
            stand_in(policy.0.path(), name, &format!("#!/bin/sh\ncd '{here}'\n{script}\n"));
        }
        policy
    }
    fn set(&self, name: &str, value: &str) {
        fs::write(self.0.path().join(name), value).unwrap();
    }
    fn add(&self, name: &str, row: &str) {
        let old = fs::read_to_string(self.0.path().join(name)).unwrap();
        self.set(name, &(old + row));
    }
    /// Registers the port; whether that worked and every port added so far.
    fn register(&self) -> Any<(bool, String)> {
        let script = ". usr/lib/mios/selinux-rdp.sh; mios_selinux_rdp_port \"$1\"";
        let getter = self.0.path().join("getter");
        let done = run("bash")
            .args(["-c", script, "bash", &getter.to_string_lossy()])
            .path_first(self.0.path())
            .done()?;
        let added = fs::read_to_string(self.0.path().join("added"))?;
        Ok((done.code == 0, added))
    }
}

pub const CASES: &[Case] = &[
    (
        "a drifted Looking Glass domain is repaired with a private password",
        || {
            let dir = tempfile::tempdir()?;
            let (from, to) = (dir.path().join("in.xml"), dir.path().join("out.xml"));
            let (from_arg, to_arg) = (from.to_string_lossy(), to.to_string_lossy());
            write(&from, DRIFTED);
            let port = looking_glass("spice_port");
            setup(dir.path(), "", &["--check", &from_arg])
                .refused("does not have exactly one SPICE")?;
            write(&dir.path().join("vm/vnc.passwd"), "abcd1234\n");
            fs::set_permissions(
                dir.path().join("vm/vnc.passwd"),
                std::os::unix::fs::PermissionsExt::from_mode(0o600),
            )?;
            setup(dir.path(), "", &["--render", &from_arg, &to_arg]).ok()?;
            let out = fs::read_to_string(&to)?;
            has(
                &out,
                &[
                    "passwd=\"abcd1234\"",
                    &format!("type=\"spice\" port=\"{port}\" autoport=\"no\""),
                ],
            )?;
            assert_eq!(mode(&to), 0o600);
            assert_eq!(setup(dir.path(), "", &["--check", &to_arg]).ok()?, "");
            setup(dir.path(), "vnc_console = false", &["--check", &to_arg])
                .refused("VNC console present but [vm.looking_glass] vnc_console is false")?;
            Ok(())
        },
    ),
    (
        "the shipped Xbox domains match the Looking Glass settings",
        || {
            let dir = tempfile::tempdir()?;
            for name in ["Xbox-Final-NoAutoSelect.xml", "Xbox-AutoEnroll.xml"] {
                let file = format!("usr/libexec/mios/{name}");
                let check = ["--check", &file, "--vcpus", "template"];
                assert_eq!(setup(dir.path(), "", &check).ok()?, "", "{name}");
                setup(dir.path(), "spice_port = 5931", &check).refused("SPICE is not on")?;
            }
            // Both scripts apply the profile to the file they then define.
            for name in ["virt-apply.sh", "xbox-repair.sh"] {
                let script = text(&format!("usr/libexec/mios/{name}"));
                let rendered =
                    script.find("\n/usr/libexec/mios/vfio/setup-looking-glass.py --render");
                let defined = script.find("\nif virsh define");
                assert!(rendered.is_some() && rendered < defined, "{name}");
                lacks(script, &["graphics type=\"vnc\""])?;
            }
            Ok(())
        },
    ),
    (
        "the client dials the address and framebuffer of the settings",
        || {
            let dir = tempfile::tempdir()?;
            let (host, port) = (looking_glass("spice_listen"), looking_glass("spice_port"));
            let shm = looking_glass("shm_path");
            let args = setup(dir.path(), "", &["--client-args"]).ok()?;
            let args: Vec<&str> = args.split_whitespace().collect();
            for want in [
                &*format!("spice:port={port}"),
                &format!("spice:host={host}"),
                &format!("app:shmFile={shm}"),
                // The client refuses autoResize together with setGuestRes.
                "win:setGuestRes=yes",
                "win:keepAspect=yes",
                "win:autoResize=no",
            ] {
                assert!(args.contains(&want), "{want}: {args:?}");
            }
            let ini = setup(dir.path(), "", &["--write-client-ini", "--dry-run"]).ok()?;
            has(
                &ini,
                &[
                    "\n[spice]\n",
                    &format!("\nport={port}\n"),
                    &format!("\nhost={host}\n"),
                ],
            )?;
            // Without the section the program falls back on the same port, clear of the ports libvirt hands out first.
            let bare = setup(dir.path(), "", &["--client-args"]);
            has(
                &bare.env("MIOS_VENDOR_TOML", "/dev/null").ok()?,
                &[&format!("spice:port={port} ")],
            )?;
            assert!(!(5900..5930).contains(&port.parse::<u16>()?));
            let launch = setup(
                dir.path(),
                "",
                &["--launch", "mios-xbox-current", "--dry-run"],
            )
            .ok()?;
            let launch: serde_json::Value = serde_json::from_str(&launch)?;
            assert_eq!(launch["domain"], "mios-xbox-current");
            assert_eq!(launch["client"][0], *looking_glass("client"));
            Ok(())
        },
    ),
    (
        "the framebuffer snippets and checks use the size asked for",
        || {
            let dir = tempfile::tempdir()?;
            let ask = |args: &[&str]| setup(dir.path(), "", args).ok();
            let xml = ask(&["--generate", "--size-mb", "96"])?;
            has(
                &xml,
                &[
                    "<shmem name=\"looking-glass\">",
                    "<model type=\"ivshmem-plain\"/>",
                    "<size unit=\"M\">96</size>",
                ],
            )?;
            let qemu = ask(&["--generate-qemu", "--size-mb", "96"])?;
            has(
                &qemu,
                &[
                    "-object memory-backend-file",
                    "size=100663296",
                    "-device ivshmem-plain",
                ],
            )?;
            let state = ask(&["--verify", "--mock", "--json", "--size-mb", "64"])?;
            let state: serde_json::Value = serde_json::from_str(&state)?;
            assert_eq!(
                (&state["status"], &state["size_mb"]),
                (&"pass".into(), &64.into())
            );
            let checks = serde_json::json!({"shm_allocation": "pass", "kvmfr_device": "pass"});
            assert_eq!(state["checks"], checks);
            let screen = r#"[{"name": "x", "width": 3840, "height": 2160, "scale": 2}]"#;
            stand_in(
                &dir.path().join("bin"),
                "hyprctl",
                &format!("#!/bin/sh\necho '{screen}'\n"),
            );
            let shipped = looking_glass("shm_size_mb").parse::<u32>()?;
            for (size, code) in [(shipped, 0), (64, 1)] {
                let section = format!("shm_size_mb = {size}");
                let check = setup(dir.path(), &section, &["--shm-check"]);
                let done = check.path_first(&dir.path().join("bin")).done()?;
                assert_eq!(done.code, code, "{size}: {}", done.err);
                let answer: serde_json::Value = serde_json::from_str(&done.out)?;
                assert_eq!(
                    (&answer["required_mb"], &answer["ok"]),
                    (&128.into(), &(code == 0).into())
                );
            }
            Ok(())
        },
    ),
    ("a full disk changes no Looking Glass file", || {
        let dir = tempfile::tempdir()?;
        let path = |name: &str| dir.path().join(name).to_string_lossy().into_owned();
        write(&dir.path().join("client.ini"), "old\n");
        write(&dir.path().join("in.xml"), DRIFTED);
        let names = |name: &str| {
            let mut names: Vec<_> = fs::read_dir(dir.path().join(name))
                .unwrap()
                .map(|entry| entry.unwrap().file_name().into_string().unwrap())
                .collect();
            names.sort();
            names
        };
        // Writes past the limit of 0 fail with "File too large" once its signal is ignored.
        let full = "trap '' XFSZ; ulimit -f 0";
        let ini = ["--write-client-ini", &path("client.ini")];
        let render = ["--render", &path("in.xml"), &path("out.xml")];
        for args in [&ini[..], &render] {
            // The settings file of this run is there already, so the limit hits the program only.
            setup_after(full, dir.path(), "", args).refused("File too large")?;
        }
        assert_eq!(fs::read_to_string(path("client.ini"))?, "old\n");
        assert_eq!(names("."), ["client.ini", "in.xml", "own", "vm"]);
        assert!(names("vm").is_empty(), "an unfinished password file");
        for args in [&ini[..], &render] {
            setup(dir.path(), "", args).ok()?;
        }
        has(&fs::read_to_string(path("client.ini"))?, &["[spice]"])?;
        let password = fs::read_to_string(path("vm/vnc.passwd"))?;
        assert!(Regex::new(r"\A\S{8}\n\z")?.is_match(&password));
        Ok(())
    }),
    (
        "the framebuffer belongs to the login user and is labelled at boot",
        || {
            let shm = looking_glass("shm_path");
            let rules: Vec<&str> = text("usr/lib/tmpfiles.d/50-mios.conf")
                .lines()
                .filter(|line| line.split_whitespace().nth(1) == Some(&shm))
                .collect();
            let fields: Vec<String> = rules
                .iter()
                .map(|line| line.split_whitespace().collect::<Vec<_>>().join(" "))
                .collect();
            // By number: the login name is the operator's to choose.
            assert_eq!(
                fields,
                ["f", "z"].map(|kind| format!("{kind} {shm} 0660 1000 kvm -"))
            );
            let unit = text("usr/lib/systemd/system/mios-vfio-setup.service");
            let tool = "/usr/libexec/mios/vfio/setup-looking-glass.py";
            assert_eq!(
                unit_values(unit, "Service", "ExecStart"),
                [format!("{tool} --verify")]
            );
            let label = format!("-{tool} --ensure-selinux");
            assert!(unit_values(unit, "Service", "ExecStartPre").contains(&&*label));
            assert_eq!(
                unit_values(unit, "Install", "WantedBy"),
                ["multi-user.target"]
            );

            if fs::metadata("/proc/self")?.uid() != 0 || !installed("systemd-tmpfiles") {
                println!("the framebuffer rules were read but not applied: that needs root and systemd-tmpfiles");
                return Ok(());
            }
            let root = tempfile::tempdir()?;
            let at = |path: &str| root.path().join(path);
            write(
                &at("etc/passwd"),
                "root:x:0:0:root:/root:/bin/sh\noperator:x:1000:1000::/home/operator:/bin/sh\n",
            );
            write(
                &at("etc/group"),
                "root:x:0:\noperator:x:1000:\nkvm:x:36:operator\n",
            );
            let conf = at("usr/lib/tmpfiles.d/mios-test.conf");
            let create = || {
                let rooted = format!("--root={}", root.path().display());
                run("systemd-tmpfiles").args([&rooted, "--create"])
            };
            write(&conf, &(rules.join("\n") + "\n"));
            create().ok()?;
            let made = fs::metadata(at(shm.trim_start_matches('/')))?;
            assert_eq!(
                (made.uid(), made.gid(), made.mode() & 0o7777),
                (1000, 36, 0o660)
            );
            write(
                &conf,
                &(rules.join("\n").replace(" 1000 ", " mios ") + "\n"),
            );
            create().refused("Failed to resolve user")?;
            Ok(())
        },
    ),
    (
        "SELinux labels of the image keep the framebuffer, the models and GNOME's own state right",
        || {
            let stream = native("miosd")
                .args(["render-selinux", "--toml", SHIPPED, "--emit", "stream"])
                .ok()?;
            let rule = Regex::new(r"(?m)^fcontext -a -t (\S+) '(.+)'$")?;
            let label = |path: &str| {
                let matches = |pattern: &str| {
                    Regex::new(&format!("^(?:{pattern})$"))
                        .unwrap()
                        .is_match(path)
                };
                let rules = rule.captures_iter(&stream).filter(|one| matches(&one[2]));
                rules.last().map(|one| one[1].to_owned())
            };
            let shared = looking_glass("shm_selinux_type");
            for (path, want) in [
                ("/dev/shm/looking-glass", Some(&*shared)),
                ("/var/lib/mios/llamacpp/models", Some("container_ro_file_t")),
                (
                    "/var/lib/mios/llamacpp/models/granite-4.1-8b.gguf",
                    Some("container_ro_file_t"),
                ),
                // Lane state beside the models keeps its private container label.
                ("/var/lib/mios/llamacpp/slots", None),
                // The package labels this one so that its daemon can write it.
                (
                    "/var/lib/gnome-remote-desktop/.local/share/gnome-remote-desktop",
                    None,
                ),
            ] {
                assert_eq!(label(path).as_deref(), want, "{path}");
            }
            assert_eq!(
                (&*shared, &*looking_glass("shm_path")),
                ("svirt_tmpfs_t", "/dev/shm/looking-glass")
            );
            Ok(())
        },
    ),
    (
        "the GNOME RDP port joins its SELinux type once and takes nobody else's",
        || {
            let policy = Policy::new();
            for _ in 0..2 {
                assert_eq!(policy.register()?, (true, "8340\n".into()));
            }
            // What is there, whether registering works, what it adds.
            let refused = (false, "");
            for (name, value, (works, added)) in [
                ("port", "14567\n", (true, "14567\n")),
                ("all", "http_port_t tcp 8330-8350\n", refused),
                ("local", "http_port_t tcp 8340\n", refused),
                ("local", "unreserved_port_t tcp 8330-8350\n", refused),
                (
                    "all",
                    "gnome_remote_desktop_port_t tcp 8330-8350\n",
                    (true, ""),
                ),
                ("port", "\n", refused),
                ("port", "0\n", refused),
                ("port", "65536\n", refused),
                ("port", "8340;touch unwanted\n", refused),
                ("port", "port-name\n", refused),
                ("allow", "", refused),
                ("mode", "Disabled\n", (true, "")),
            ] {
                let policy = Policy::new();
                match name {
                    "all" | "local" => policy.add(name, value),
                    _ => policy.set(name, value),
                }
                assert_eq!(policy.register()?, (works, added.into()), "{name}: {value}");
            }
            let owned = Policy::new();
            for table in ["all", "local"] {
                owned.add(table, "gnome_remote_desktop_port_t tcp 8330-8350\n");
            }
            assert_eq!(owned.register()?, (true, String::new()));
            Ok(())
        },
    ),
    (
        "the Xbox launcher opens Looking Glass in a floating window",
        || {
            let launcher = setting(&["desktop", "launchers", "mios-xbox"]);
            assert_eq!(
                launcher["exec_cmd"].as_str(),
                Some("/usr/libexec/mios/vfio/setup-looking-glass.py --launch")
            );
            let class = launcher["startup_wm_class"].as_str().unwrap();
            assert!(looking_glass("client").ends_with(&format!("/{class}")));
            let rules = setting(&["desktop", "hyprland", "window_rules"])
                .as_array()
                .unwrap();
            let rules: Vec<_> = rules
                .iter()
                .filter(|rule| {
                    rule.get("name").and_then(|name| name.as_str()) == Some("mios-looking-glass")
                })
                .collect();
            let [rule] = rules[..] else {
                return Err("not exactly one window rule".into());
            };
            assert_eq!(
                rule["match"]["class"].as_str(),
                Some(&*format!("^({class})$"))
            );
            assert_eq!(
                (rule["float"].as_bool(), rule["center"].as_bool()),
                (Some(true), Some(true))
            );
            assert!(
                rule.get("size").is_none(),
                "the placement rule sets the size"
            );
            Ok(())
        },
    ),
    (
        "the Windows guest script keeps signing on and its folders private",
        || {
            let (whole, mirror) = guest_scripts()?;
            lacks(
                &whole.to_lowercase(),
                &["testsigning on", "nointegritychecks on"],
            )?;
            // Every folder it writes into goes through Protect-MiOSDir before the first write.
            for (protect, first_write) in [
                ("Protect-MiOSDir $dir\n", "-OutFile $zip"),
                (
                    "Protect-MiOSDir $mirrorDir $true\n",
                    "Set-Content -Encoding UTF8 -Path $mirrorScript",
                ),
            ] {
                let at = whole.find(protect);
                assert!(at.is_some() && at < whole.find(first_write), "{protect}");
            }
            assert!(
                !Regex::new(r"New-Item -ItemType Directory -Force -Path \$(dir|mirrorDir)")?
                    .is_match(&whole)
            );
            has(
                &whole,
                &[
                    "$adm = @('S-1-5-18', 'S-1-5-32-544')",
                    "SetAccessRuleProtection($true, $false)",
                ],
            )?;
            lacks(&whole, &["UninstallString.Trim("])?;

            let asked = Regex::new(
                r"SetDisplayConfig\(0, \[System\.IntPtr\]::Zero, 0, \[System\.IntPtr\]::Zero, 0x([0-9A-Fa-f]+)\)",
            )?;
            let asked: Vec<u32> = asked
                .captures_iter(&mirror)
                .map(|one| u32::from_str_radix(&one[1], 16).unwrap())
                .collect();
            // Apply the clone topology; Windows refuses any flag but these two (allow changes, persist) beside it.
            assert_eq!(
                asked.iter().map(|flags| flags & !0xC00).collect::<Vec<_>>(),
                [0x82]
            );
            let switch = Regex::new(
                r"if \(\$rc -eq 5\) \{[\s\S]*DisplaySwitch\.exe'\) -ArgumentList '/clone'",
            )?;
            assert!(switch.is_match(&mirror));
            has(&mirror, &["GetSystemMetrics(80)", "$env:TEMP"])?;
            // Users cannot write beside the script.
            lacks(&mirror, &["if ($rc -ne 0)", "$PSScriptRoot"])
        },
    ),
    (
        "the Windows guest script runs in PowerShell as intended",
        || {
            if !installed("pwsh") {
                return skip("pwsh is not installed");
            }
            let (whole, mirror) = guest_scripts()?;
            for script in [&whole, &mirror] {
                let parse = "$s=[Console]::In.ReadToEnd(); $e=$null; [System.Management.Automation.Language.Parser]::ParseInput($s, [ref]$null, [ref]$e) | Out-Null; $e.Count";
                assert_eq!(powershell(parse).input(script).ok()?.trim(), "0");
            }
            // The preference is set on every run, installed or not, and only when it differs.
            let out = with_guest_function(
                "Set-IddPreferences",
                r#"
$ErrorActionPreference='Stop'
function Above($node, $kinds) { $p=$node.Parent; while ($p) { foreach ($k in $kinds) { if ($p.GetType().Name -eq $k) { return $true } }; $p=$p.Parent }; $false }
$commands=$ast.FindAll({param($a) $a -is [System.Management.Automation.Language.CommandAst]}, $true)
foreach ($c in $commands) {
  if ($c.GetCommandName() -eq 'Set-IddPreferences') { 'CALL ' + (Above $c @('IfStatementAst','FunctionDefinitionAst')) }
  if ($c.GetCommandName() -eq 'New-ItemProperty' -and $c.Extent.Text -match 'ExclusiveMonitor') { 'WRITE ' + (Above $c @('FunctionDefinitionAst')) }
}
function Say($m) { $m }
$script:reg=@{}
function Test-Path { $true }
function New-Item { }
function Get-ItemProperty { if ($script:reg.ContainsKey('ExclusiveMonitor')) { [pscustomobject]@{ExclusiveMonitor=$script:reg['ExclusiveMonitor']} } }
$script:sets=@()
function New-ItemProperty { param($Path,$Name,$PropertyType,$Value,[switch]$Force) $script:reg[$Name]=$Value; $script:sets += "SET $Name=$Value" }
Set-IddPreferences 1
Set-IddPreferences 1
Set-IddPreferences 0
$script:sets
"#,
            )?;
            let lines = |start: &str| -> Vec<&str> {
                out.lines()
                    .map(str::trim)
                    .filter(|l| l.starts_with(start))
                    .collect()
            };
            assert_eq!(lines("CALL"), ["CALL False"], "{out}");
            assert_eq!(lines("WRITE"), ["WRITE True"]);
            assert_eq!(
                lines("SET"),
                ["SET ExclusiveMonitor=1", "SET ExclusiveMonitor=0"]
            );
            has(&out, &["(unchanged)"])?;

            let (mut body, mut want) = (String::new(), Vec::new());
            for (line, program, args) in [
                (
                    r#""C:\Program Files\Looking Glass (host)\uninstaller.exe" /S _?=C:\x"#,
                    r"C:\Program Files\Looking Glass (host)\uninstaller.exe",
                    r"/S _?=C:\x",
                ),
                (
                    r#""C:\Program Files\LG\u.exe""#,
                    r"C:\Program Files\LG\u.exe",
                    "",
                ),
                (
                    r"C:\Program Files\LG\u.exe /S",
                    r"C:\Program Files\LG\u.exe",
                    "/S",
                ),
                (r"C:\LG\u.exe", r"C:\LG\u.exe", ""),
            ] {
                body += &format!("$r = Split-CommandLine '{line}'; \"$($r[0])|$($r[1])\"\n");
                want.push(format!("{program}|{args}"));
            }
            body += "try { Split-CommandLine '\"C:\\x\\u.exe /S' | Out-Null; 'accepted' } catch { 'unbalanced' }\n";
            want.push("unbalanced".into());
            let split = with_guest_function("Split-CommandLine", &body)?;
            assert_eq!(split.lines().map(str::trim).collect::<Vec<_>>(), want);

            let clone = "SDC 3202";
            for (monitors, answer, calls, log) in [
                (
                    1,
                    87,
                    &[][..],
                    "1 display(s) on the desktop: nothing to duplicate",
                ),
                (2, 0, &[clone], "= 0"),
                // A refused clone is written down, never handed to the switcher and its flyout.
                (2, 87, &[clone], "= 87"),
                // No console desktop yet: the switcher of Windows applies it later.
                (3, 5, &[clone, "DISPLAYSWITCH /clone"], "= 5"),
            ] {
                let (did, wrote) = mirror_calls(&mirror, monitors, answer)?;
                assert_eq!(did, calls, "{monitors} monitors, answer {answer}");
                has(&wrote, &[log])?;
            }
            // Without its two guards the script would open the flyout.
            let guard = Regex::new(r"(?s)if \(\$monitors -lt 2\) \{\n.*?\n\}")?;
            assert_eq!(guard.find_iter(&mirror).count(), 1);
            let eager = mirror.replacen("if ($rc -eq 5)", "if ($rc -ne 0)", 1);
            let blind = guard.replace(&eager, "").into_owned();
            for (script, monitors) in [(&eager, 2), (&blind, 1)] {
                assert_eq!(
                    mirror_calls(script, monitors, 87)?.0,
                    [clone, "DISPLAYSWITCH /clone"]
                );
            }
            Ok(())
        },
    ),
    (
        "USB forwarding ships closed and its helper cannot load modules",
        || {
            let forward = setting(&["remote", "device_forwarding"]);
            let words = |value: &toml::Value| -> Vec<String> {
                let words = value.as_array().unwrap().iter();
                words
                    .map(|word| word.as_str().unwrap().to_owned())
                    .collect()
            };
            assert_eq!(
                setting(&["remote", "rdp", "redirect", "usb"]).as_bool(),
                Some(false)
            );
            let usb = &forward["usb"];
            assert!(
                words(&usb["allow"]).is_empty(),
                "nothing is forwarded until it is allowed"
            );
            for class in ["class:03", "class:09"] {
                assert!(words(&usb["deny"]).contains(&class.to_owned()), "{class}");
            }
            assert!((1..=16).contains(&usb["max_devices"].as_integer().unwrap()));
            assert!(["auto", "none"].contains(&forward["default_target"].as_str().unwrap()));
            assert!(words(&forward["exclude_domains"])
                .iter()
                .any(|name| name.starts_with("mios-xbox")));
            assert_eq!(words(&forward["libvirt_uris"]), ["qemu:///session"]);
            let server = setting(&["remote", "rdp", "native"]);
            for key in [
                "usb_attach_timeout_ms",
                "usb_max_transfer_kib",
                "usb_max_inflight",
            ] {
                assert!(server[key].as_integer() > Some(0), "{key}");
            }

            let socket = text("usr/lib/systemd/system/mios-rdp-usb.socket");
            let listen = unit_values(socket, "Socket", "ListenSequentialPacket");
            assert_eq!(listen, [server["usb_helper_socket"].as_str().unwrap()]);
            let preset = text("usr/lib/systemd/system-preset/90-mios.preset");
            assert!(preset
                .lines()
                .any(|line| line == "enable mios-rdp-usb.socket"));
            let helper = text("usr/lib/systemd/system/mios-rdp-usb@.service");
            let value = |key| unit_values(helper, "Service", key);
            assert_eq!(value("ProtectKernelModules"), ["yes"]);
            // Attaching a device writes to /sys.
            assert!(!value("ProtectKernelTunables").contains(&"yes"));
            assert_eq!(
                value("ExecStart"),
                ["/usr/libexec/mios/rdp-native/mios-rdp-priv --usb"]
            );
            Ok(())
        },
    ),
    (
        "the RDP server and the .rdp file follow the USB setting",
        || {
            let dir = tempfile::tempdir()?;
            for usb in [false, true] {
                let keep = ["ports", "remote"].map(|key| (key.into(), setting(&[key]).clone()));
                let mut settings = toml::Table::from_iter(keep);
                settings["remote"]["rdp"]["redirect"]["usb"] = usb.into();
                // This needs no network of its own.
                let rdp = settings["remote"]["rdp"].as_table_mut().unwrap();
                rdp.insert("allow_loopback".into(), true.into());
                let (done, _) =
                    mios_rdp(&settings, &["native-config", &dir.path().to_string_lossy()])?;
                assert_eq!(done.code, 0, "{}", done.err);
                let config = fs::read_to_string(dir.path().join("native.json"))?;
                let config: serde_json::Value = serde_json::from_str(&config)?;
                assert_eq!(config["redirect"]["usb"], usb);
                let forward = serde_json::to_value(setting(&["remote", "device_forwarding"]))?;
                assert_eq!(config["device_forwarding"], forward);

                let (done, _) = mios_rdp(&settings, &["rdp-file"])?;
                assert_eq!(done.code, 0, "{}", done.err);
                let address = format!(
                    "full address:s:mios-1.tail.test:{}\n",
                    setting(&["ports", "rdp"])
                );
                has(&done.out, &[&address])?;
                assert_eq!(
                    done.out.contains("\nusbdevicestoredirect:s:*\n"),
                    usb,
                    "{}",
                    done.out
                );
            }
            Ok(())
        },
    ),
    (
        "the RDP root helpers may see who calls but not into other programs",
        || {
            let caps = unit_values(
                text("usr/lib/systemd/system/mios-rdp-priv@.service"),
                "Service",
                "CapabilityBoundingSet",
            )
            .join(" ");
            // CAP_SYS_PTRACE: the helper reads /proc/PID/exe of a caller that is another user.
            for cap in [
                "CAP_SYS_PTRACE",
                "CAP_DAC_READ_SEARCH",
                "CAP_SETUID",
                "CAP_SETGID",
                "CAP_AUDIT_WRITE",
            ] {
                assert!(caps.split(' ').any(|have| have == cap), "{cap}");
            }
            // Every system call set, by name, as systemd itself lists them.
            let mut sets = BTreeMap::<String, Vec<String>>::new();
            if installed("systemd-analyze") {
                let listed = run("systemd-analyze").args(["syscall-filter"]).ok()?;
                let listed = Regex::new(r"\x1b\[[0-9;]*m")?
                    .replace_all(&listed, "")
                    .into_owned();
                let mut set = String::new();
                for line in listed.lines().filter(|line| !line.trim().is_empty()) {
                    if !line.starts_with(' ') {
                        set = line.trim().into();
                    } else if !line.trim().starts_with('#') {
                        sets.entry(set.clone())
                            .or_default()
                            .push(line.trim().into());
                    }
                }
            }
            fn expand(
                sets: &BTreeMap<String, Vec<String>>,
                name: &str,
                calls: &mut BTreeSet<String>,
            ) {
                if calls.insert(name.into()) {
                    for member in sets.get(name).into_iter().flatten() {
                        expand(sets, member, calls);
                    }
                }
            }
            for unit in ["mios-rdp-priv@.service", "mios-rdp-usb@.service"] {
                let file = text(&format!("usr/lib/systemd/system/{unit}"));
                assert_eq!(
                    unit_values(file, "Service", "NoNewPrivileges"),
                    ["yes"],
                    "{unit}"
                );
                let filters = unit_values(file, "Service", "SystemCallFilter");
                assert_eq!(filters[0], "@system-service", "{unit}");
                let (mut allowed, mut denied) = (BTreeSet::new(), BTreeSet::new());
                for filter in filters {
                    let (words, calls) = match filter.strip_prefix('~') {
                        Some(words) => (words, &mut denied),
                        None => (filter, &mut allowed),
                    };
                    words
                        .split_whitespace()
                        .for_each(|word| expand(&sets, word, calls));
                }
                for call in ["process_vm_readv", "process_vm_writev"] {
                    assert!(denied.contains(call), "{unit}: {call}");
                }
                for call in ["@debug", "ptrace", "pidfd_getfd"] {
                    assert!(
                        !allowed.contains(call) || denied.contains(call),
                        "{unit}: {call}"
                    );
                }
                if !sets.is_empty() {
                    // The helper's own socket needs these.
                    assert!(["read", "sendmsg"]
                        .iter()
                        .all(|call| allowed.contains(*call) && !denied.contains(*call)));
                }
            }
            if sets.is_empty() {
                return skip(
                    "systemd-analyze is not installed, so the call sets were not looked into",
                );
            }
            Ok(())
        },
    ),
    (
        "a Windows host offers the live desktop first and RDP by who is at the console",
        || {
            let answer = windows_choices(Some(USER_AT_CONSOLE), &[])?;
            assert_eq!(answer["console_user"], "user");
            let options = answer["options"].as_array().unwrap();
            let ids: Vec<_> = options
                .iter()
                .map(|one| one["id"].as_str().unwrap())
                .collect();
            assert_eq!(ids, ["stream", "rdp-console", "rdp-admin"]);
            let [stream, same, other] = &options[..] else {
                unreachable!()
            };
            assert_eq!(stream["default"], true);
            assert_eq!(
                stream["address"],
                format!("mios-1.tail.test:{}", setting(&["ports", "sunshine"]))
            );
            assert!(stream["disconnects"].is_null());
            assert_eq!(
                (&same["user"], &same["reconnects"]),
                (&r".\user".into(), &true.into())
            );
            assert!(same.get("warning").is_none());
            assert_eq!(
                (&other["user"], &other["explicit"]),
                (&r".\admin".into(), &true.into())
            );
            assert_eq!(other["disconnects"], "user");
            assert_eq!(
                other["warning"],
                "this disconnects the active console session of user"
            );

            let nobody = windows_choices(Some(NOBODY_AT_CONSOLE), &[])?;
            assert!(nobody["console_user"].is_null());
            assert_eq!(
                rdp_users(&nobody),
                [(r".\user", false), (r".\admin", false)]
            );
            let unknown = windows_choices(None, &[])?;
            assert_eq!(unknown["probed"], false);
            assert_eq!(rdp_users(&unknown), [(r".\user", true), (r".\admin", true)]);
            // Names that could reach a shell are left out.
            let hostile = Some(">evil$(id)       console    1  Active  none  11/28/2026\n");
            let hostile = windows_choices(hostile, &[("identity", "admin_username", "x;rm -rf")])?;
            assert!(hostile["console_user"].is_null());
            assert_eq!(rdp_users(&hostile), [(r".\user", false)]);
            Ok(())
        },
    ),
    (
        "a Windows sign-in is a local account, never a Microsoft one",
        || {
            let port = setting(&["ports", "windows_rdp"]);
            let answer = windows_choices(Some(USER_AT_CONSOLE), &[])?;
            let link = answer["options"][1]["uri"]
                .as_str()
                .unwrap()
                .replace("%20", " ")
                .replace("%5C", "\\");
            has(
                &link,
                &[
                    "rdp://",
                    &format!("full address=s:mios-1.tail.test:{port}"),
                    r"username=s:.\user",
                ],
            )?;
            let (file, asked) =
                windows_sessions(Some(USER_AT_CONSOLE), &[], &["--rdp-file", "rdp-console"])?;
            assert_eq!(file.code, 0, "{}", file.err);
            has(
                &file.out,
                &[
                    &format!("full address:s:mios-1.tail.test:{port}\n"),
                    "username:s:.\\user\n",
                    "authentication level:i:2\n",
                ],
            )?;
            lacks(&file.out, &["@"])?;
            // [identity] holds passwords: only the account names are asked for.
            lacks(&asked, &["--section identity"])?;
            has(&asked, &["identity username"])?;
            for form in [
                "{user}@outlook.com",
                r"MicrosoftAccount\{user}@x",
                "no-user-placeholder",
            ] {
                let change = [("windows.remote", "account_form", form)];
                let (done, _) = windows_sessions(Some(""), &change, &[])?;
                assert_ne!(done.code, 0, "{form}");
                has(&done.err, &["account_form"])?;
            }
            Ok(())
        },
    ),
];
