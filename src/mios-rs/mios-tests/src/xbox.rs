// AI-hint: Tests of the Xbox image, as one table of cases.
// AI-related: src/mios-rs/mios-tests/src/support.rs, src/mios-rs/mios-tests/src/xbox/portal-home.ps1, src/mios-rs/mios-tests/src/xbox/gpu-driver.ps1, src/mios-rs/mios-tests/src/xbox/worker-job.ps1, usr/share/mios/mios.toml
use crate::support::*;
use regex::Regex;
use std::{
    fs,
    io::{BufRead, BufReader, Write},
    net::TcpListener,
    path::{Path, PathBuf},
};

const GPU: &str = "usr/share/mios/windows/xbox/mios-gpu-driver.ps1";
const BUILD: &str = "usr/share/mios/windows/build";
const PORTAL: &str = "usr/share/mios/windows/portal";
const REGISTER: &str = "usr/share/mios/windows/portal/Register-MiOSPortalHome.ps1";
const IDENTITY: &str = "tests/fixtures/mios-xbox/fixture-identity.toml";
const FIRMWARE: [&str; 2] = [
    "/usr/share/edk2/ovmf/OVMF_CODE_4M.secboot.qcow2",
    "/usr/share/edk2/ovmf/OVMF_VARS_4M.secboot.qcow2",
];

type Got<T> = Result<T, Box<dyn std::error::Error>>;

/// The lines of a table, each split at ` ~ `. A line that starts with `#` is a comment.
fn rows(table: &str) -> Vec<Vec<&str>> {
    let lines = table.lines().map(str::trim);
    let lines = lines.filter(|line| !line.is_empty() && !line.starts_with("# "));
    lines.map(|line| line.split(" ~ ").collect()).collect()
}

fn here(path: &str) -> String {
    let root = repo().canonicalize().unwrap();
    root.join(path).display().to_string()
}

/// One of the Xbox tools, judging this checkout.
fn tool(args: &[&str]) -> Run {
    let run = native("mios-install").env("MIOS_ROOT", here(""));
    run.args(["run"]).args(args).limit(300)
}

/// The output of a tool that must end with code 2, saying `why`.
fn stops(run: Run, why: &str) -> Got<String> {
    let done = run.done()?;
    let all = done.out + &done.err;
    if done.code != 2 || !all.contains(why) {
        return Err(format!("exit {}, expected 2 and: {why}\n{all}", done.code).into());
    }
    Ok(all)
}

/// Runs a PowerShell script; a machine without PowerShell skips the case.
fn pwsh(script: &str, args: &[&str]) -> Got<String> {
    if !installed("pwsh") {
        skip("PowerShell (pwsh) is not installed")?;
    }
    let run = run("pwsh").args(["-NoProfile", "-NonInteractive", "-File", script]);
    run.args(args).limit(300).ok()
}

/// Runs a script beside this file. It names each failed check, and must have done this many.
fn checks(script: &str, wanted: u32, args: &[&str]) -> Check {
    let script = here(&format!("src/mios-rs/mios-tests/src/xbox/{script}"));
    let said = pwsh(&script, args)?;
    let count = said.lines().last().and_then(|l| l.strip_suffix(" checks"));
    if count.and_then(|n| n.parse::<u32>().ok()) != Some(wanted) {
        return Err(format!("not {wanted} checks:\n{said}").into());
    }
    Ok(())
}

/// What Windows PowerShell 5.1 would not take in these scripts.
fn syntax(files: &[&str]) -> Got<String> {
    const PROBE: &str = r#"
foreach ($file in $args) {
    $t = $null; $e = $null
    $ast = [Management.Automation.Language.Parser]::ParseFile($file, [ref]$t, [ref]$e)
    if (-not $t) { "$file is empty" }
    $new = @($t | Where-Object { $_.Kind -in 'QuestionQuestion', 'QuestionQuestionEquals', 'QuestionDot', 'QuestionLBracket', 'AndAnd', 'OrOr' })
    $new += $ast.FindAll({ param($a) $a.GetType().Name -in 'TernaryExpressionAst', 'PipelineChainAst' -or
        ($a -is [Management.Automation.Language.CommandParameterAst] -and $a.ParameterName -in 'AsHashtable', 'Parallel', 'SkipCertificateCheck') }, $true)
    foreach ($x in $e) { "${file}: $($x.Message)" }
    foreach ($x in $new) { "${file}:$($x.Extent.StartLineNumber): PowerShell 7 only: $($x.Extent.Text)" }
}
"#;
    let dir = tempfile::tempdir()?;
    let probe = dir.path().join("probe.ps1");
    write(&probe, PROBE);
    pwsh(probe.to_str().unwrap(), files)
}

/// The GPU tables of mios.toml with their comments.
fn gpu_tables() -> String {
    let mut wanted = false;
    let lines = text("usr/share/mios/mios.toml").lines().filter(|line| {
        if let Some(table) = line.strip_prefix('[') {
            let table = table.trim_end().trim_end_matches(']');
            wanted = table == "windows.xbox.drivers"
                || table == "windows.xbox.gpu"
                || table.starts_with("windows.xbox.gpu.");
        }
        wanted
    });
    lines.map(|line| format!("{line}\n")).collect()
}

fn gpu_problems(tables: &str) -> Vec<String> {
    let mut wrong = Vec::new();
    let tree: toml::Table = tables.parse().unwrap();
    let xbox = &tree["windows"]["xbox"];
    if xbox["drivers"]["gpu"].as_str() != Some("detect") {
        wrong.push("the image bakes a GPU driver".to_owned());
    }
    let gpu = &xbox["gpu"];
    let mut need = |table: &str, node: &toml::Value, keys: &str| {
        let gone = keys.split(' ').filter(|key| node.get(key).is_none());
        wrong.extend(gone.map(|key| format!("{table}.{key} is missing")));
    };
    let keys = "install_stage task_name record_path work_dir skip_vendor_ids vendors";
    need("gpu", gpu, keys);
    for (name, id) in [("nvidia", "10DE"), ("amd", "1002"), ("intel", "8086")] {
        let vendor = &gpu["vendors"][name];
        need(name, vendor, "resolver download_hosts signer_org_regex provider_regex install_args success_exit_codes");
        if vendor["vendor_id"].as_str() != Some(id) {
            need(name, vendor, &format!("PCI-id-{id}"));
        }
        for host in vendor["download_hosts"].as_array().unwrap() {
            if host.as_str().unwrap().contains(['/', ':']) {
                need(name, vendor, "bare-download-host");
            }
        }
    }
    if gpu["vendors"]["nvidia"]["components"] != toml::Value::Array(vec!["Display.Driver".into()]) {
        wrong.push("more than the display driver".to_owned());
    }
    let key = Regex::new(r"^\s*\w+\s*=").unwrap();
    let version = r"\b\d{3}\.\d{2}\b|adrenalin-edition-\d|gfx_win_\d|/Windows/\d|\d+(\.\d+){3}";
    let version = Regex::new(version).unwrap();
    let mut before = "";
    for line in tables.lines() {
        if key.is_match(line) && !line.contains('#') && !before.trim().starts_with('#') {
            wrong.push(format!("no comment: {line}"));
        }
        if version.is_match(line.split('#').next().unwrap()) {
            wrong.push(format!("a pinned version: {line}"));
        }
        before = line;
    }
    wrong
}

fn gpu_script_problems(script: &str) -> Vec<String> {
    let code: Vec<&str> = script
        .lines()
        .filter(|line| !line.trim_start().starts_with('#'))
        .collect();
    let code = code.join("\n");
    let mut wrong = Vec::new();
    for row in rows(
        r"
        a vendor's address ~ (?i)nvidia\.com|geforce\.com|amd\.com|intel\.com
        a pinned driver ~ \b\d{3}\.\d{2}-desktop|adrenalin-edition-\d|gfx_win_\d
        unsigned drivers ~ (?i)-ForceUnsigned|testsigning|nointegritychecks
        unchecked TLS ~ (?i)SkipCertificateCheck|ServerCertificateValidationCallback",
    ) {
        if Regex::new(row[1]).unwrap().is_match(&code) {
            wrong.push(row[0].to_owned());
        }
    }
    let calls =
        "Get-MiOSSignature ~ Get-AuthenticodeSignature ~ Test-MiOSSigner ~ Test-MiOSAllowedUrl ~ \
                 Resolve-MiOSRedirectUrl ~ Write-MiOSJsonAtomic ~ [switch]$Register";
    let gone = calls.split(" ~ ").filter(|call| !code.contains(call));
    wrong.extend(gone.map(str::to_owned));
    wrong
}

/// The feature ids of the image that are no Windows feature id with a clear state.
fn feature_problems(features: &toml::Table) -> Vec<&str> {
    let bad = |row: &toml::Value| {
        let id = row.get("id").and_then(toml::Value::as_integer);
        let state = row.get("enabled").and_then(toml::Value::as_bool);
        state.is_none() || !id.is_some_and(|id| (10_000_000..100_000_000).contains(&id))
    };
    let rows = features.iter().filter(|(_, row)| bad(row));
    rows.map(|(key, _)| key.as_str()).collect()
}

/// The settings of a libvirt domain that differ from what the Xbox VM needs.
fn domain_problems(xml: &str) -> Vec<&'static str> {
    let comment = Regex::new("(?s)<!--.*?-->").unwrap();
    let xml = &comment.replace_all(xml, "");
    let find = |form: &str| {
        let found = Regex::new(form).unwrap().captures(xml);
        found.map_or(String::new(), |found| found[1].trim().to_owned())
    };
    let tag = |name: &str| find(&format!(r"(?s)(<{name}\b[^>]*>)"));
    let has = |tag: &str, name: &str, value: &str| {
        ['\'', '"'].map(|q| tag.contains(&format!(" {name}={q}{value}{q}"))) != [false; 2]
    };
    let (loader, nvram, tpm, clock) = (tag("loader"), tag("nvram"), tag("tpm"), tag("clock"));
    let backend = find(r"(?s)<tpm\b.*?(<backend\b[^>]*>).*?</tpm>");
    let timer = find(r#"(<timer\b[^>]*name=['"]hypervclock['"][^>]*>)"#);
    let rows = [
        ("machine", tag("type").contains("-q35-")),
        ("loader", find("<loader[^>]*>([^<]*)<") == FIRMWARE[0]),
        ("loader format", has(&loader, "format", "qcow2")),
        ("loader secure", has(&loader, "secure", "yes")),
        ("loader readonly", has(&loader, "readonly", "yes")),
        ("nvram template", has(&nvram, "template", FIRMWARE[1])),
        (
            "nvram templateFormat",
            has(&nvram, "templateFormat", "qcow2"),
        ),
        ("nvram format", has(&nvram, "format", "qcow2")),
        ("tpm model", has(&tpm, "model", "tpm-crb")),
        ("tpm type", has(&backend, "type", "emulator")),
        ("tpm version", has(&backend, "version", "2.0")),
        ("clock offset", has(&clock, "offset", "utc")),
        ("hypervclock", has(&timer, "present", "yes")),
    ];
    let bad = rows.into_iter().filter(|row| !row.1);
    bad.map(|row| row.0).collect()
}

/// The version pins of a file, by rule. A line with `pin-gate:allow` is a deny list of a gate.
fn pins(name: &str, text: &str) -> Vec<String> {
    let rules = rows(
        r#"
        old driver channel ~ (?i)stable-virtio|archive-virtio/
        driver version ~ (?i)virtio-win-0\.1\.\d+|qemu-ga-win-\d+\.\d+
        Windows build ~ (?:^|[^\d.])2\d{4}\.\d{1,5}(?:[^\d.]|$)
        Windows build ~ (?i)(?:\b(?:uup_?build|BuildNumber)\b|-Build\b)\s*[:=]?\s*['"]?\d{5}\b
        Looking Glass release ~ (?i)looking-glass\.io/artifact/([^sb\W]|[sb][^tl])|looking-glass-(host|idd)-?(setup)?-?B\d+
        commit ~ (?i)\b(commit|checkout|rev|revision|ref)\b\W{0,6}[0-9a-f]{40}\b
        release address ~ /releases/(download|tag)/v?\d
        version address ~ https?://[^\s"'/]+/[^\s"']*(\d+\.\d+|20\d\d-?[01]\d-?[0-3]\d)
        version ~ (?i)\b[\w\-]*version\b['"]?\s*(:[&'\w ]+)?[:=]\s*['"]v?\d+(\.\d+){1,3}['"]"#,
    );
    let rules: Vec<_> = rules
        .iter()
        .map(|row| (row[0], Regex::new(row[1]).unwrap()))
        .collect();
    let mut found = Vec::new();
    for (n, line) in text.lines().enumerate() {
        if line.contains("pin-gate:allow") {
            continue;
        }
        let hits = rules.iter().filter(|(_, form)| form.is_match(line));
        found.extend(hits.map(|(rule, _)| format!("{name}:{}: {rule}: {}", n + 1, line.trim())));
    }
    found
}

/// The bootstrap repository's old image scripts; where conform.rs looks for them, or beside this checkout.
fn old_scripts() -> Got<PathBuf> {
    let tree = std::env::var("MIOS_BOOTSTRAP_ROOT").unwrap_or_default();
    let beside = here("../mios-bootstrap");
    let places = [
        &tree,
        "/var/lib/mios-build/repos/mios-bootstrap-build",
        &beside,
    ];
    let mut places = places
        .iter()
        .map(|place| Path::new(place).join("field/autounattend"));
    if let Some(found) = places.find(|place| place.join("MiOS-Provision.lib.ps1").is_file()) {
        return Ok(found);
    }
    skip("no mios-bootstrap checkout: set MIOS_BOOTSTRAP_ROOT")?;
    unreachable!()
}

/// The coverage gate over this tree's settings and one more layer. No output may show the planted password.
fn coverage(layer: &str) -> Got<Done> {
    let dir = tempfile::tempdir()?;
    let more = dir.path().join("more.toml");
    write(&more, layer);
    let vendor = here("usr/share/mios/mios.toml");
    let layers = [&vendor, &here(IDENTITY), more.to_str().unwrap()];
    let layers = layers.map(|path| format!("--layer={path}"));
    let gate = tool(&["spec_coverage.py", "--check"]);
    let done = gate.args(layers).done()?;
    lacks(&(done.out.clone() + &done.err), &["fixture-private"])?;
    Ok(done)
}

/// The text from the first `from` up to the next `to`; the rest when `to` is empty.
fn part<'a>(text: &'a str, from: &str, to: &str) -> &'a str {
    let at = text.find(from).unwrap_or_else(|| panic!("no {from}"));
    let rest = &text[at..];
    match to {
        "" => rest,
        to => {
            &rest[..rest
                .find(to)
                .unwrap_or_else(|| panic!("no {to} after {from}"))]
        }
    }
}

const ORDER: &str = r#"
    # The home is written only when asked for, for a healthy package; HKLM only when elevated.
    Set-GamingHome ~ set_home ~ Set-ItemProperty
    Set-GamingHome ~ Test-HomeHealthy ~ Set-ItemProperty
    Set-GamingHome ~ if ($elevated) { $hives += 'HKLM' }
    Test-DesktopCaller ~ IsSystem
    Set-GamingHome ~ PSObject.Properties['GamingHomeApp']
    script ~ Set-MiOSPalette $c; Set-PortalShell $c
    # What the Xbox app starts is recorded before it is removed; only an enabled startup task is turned off.
    Remove-XboxAutostart ~ xbox_autostart_off ~ xbox-autostart-removed.json ~ Remove-ItemProperty
    Remove-XboxAutostart ~ [int]$st.State -ne 2) { continue }
    startup-task ~ xbox-autostart-removed.json ~ -Name State -Value 1
    # The user's guard watches without a window and is never stopped; SYSTEM's runs its protected copy.
    Install-HomeGuard ~ "--headless powershell.exe $arg -Watch"
    Install-HomeGuard ~ -Execute $conhost
    Install-HomeGuard ~ ExecutionTimeLimit ([TimeSpan]::Zero)
    Install-HomeGuard ~ $user = Resolve-GuardUser
    Install-HomeGuard ~ -HomeOnly
    Install-HomeGuard ~ Test-Elevated ~ -User 'SYSTEM'
    system ~ Copy-Item -LiteralPath $self ~ -User 'SYSTEM'
    system ~ -File "{0}" -ConfigPath "{1}" -HomeOnly' -f $sysScript, $sysConfig
    # The shell is the desktop user's, whose policy value would win over it; never the administrator's own.
    Set-PortalShell ~ Set-ItemProperty -LiteralPath $wk -Name Shell -Value $cmd
    Get-PortalShellCommand ~ --headless
    Set-PortalShell ~ policy conflict: machine policy ~ policy conflict: per-user policy ~ refusing to overwrite it ~ Set-ItemProperty -LiteralPath $wk -Name Shell
    script ~ Software\Microsoft\Windows\CurrentVersion\Policies\System
    Set-PortalShell ~ StartupToGamingHome -Value 0
    Get-DesktopHive ~ HKEY_USERS ~ return 'HKCU:'
    Get-DesktopHive ~ IsSystem ~ return 'HKCU:'
    shell-body ~ CurrentVersion\Run ~ while ($healthy)
    shell-body ~ $fails -ge 3 ~ explorer.exe
    # Only a shell command MiOS wrote is taken out again, never one that merely names its script.
    Test-MiOSOwnedShell ~ $exactConhost = ~ $v -ieq $exactConhost
    script ~ (Test-MiOSOwnedShell ([string]$item.Shell) ([string]$cfg.home_dir)) ~ Remove-ItemProperty -LiteralPath $wk -Name Shell
    run ~ if ($GuardOnly) ~ if ($HomeOnly) ~ Assert-DeveloperMode ~ Install-Layout $cfg ~ Register-Package $cfg ~ if ($SetHome -and -not $LayoutOnly) { Set-GamingHome
    home-only ~ while ($Watch) ~ exit 0
    Assert-DeveloperMode ~ Test-Elevated ~ New-ItemProperty
    provision ~ -RegisterOnly -SetHome -InstallGuard
    # The launcher runs once, starts the Portal, then the companions, outside the package's context.
    script ~ companions = $companions
    launcher-main ~ Start(cfg); ~ StartCompanions(cfg); ~ WaitForPortal(cfg.Exe);
    launcher ~ PROC_THREAD_ATTRIBUTE_DESKTOP_APP_POLICY = new IntPtr(0x00020012)
    launcher ~ PROCESS_CREATION_DESKTOP_APP_BREAKAWAY_ENABLE_PROCESS_TREE = 0x00000001
    launcher ~ UpdateProcThreadAttribute(attrs, 0, PROC_THREAD_ATTRIBUTE_DESKTOP_APP_POLICY
    launcher ~ STARTUPINFOEX
    launcher ~ EXTENDED_STARTUPINFO_PRESENT
    launcher ~ new Mutex(
"#;

const CASES: &[Case] = &[
    ("the GPU settings pin nothing", || {
        let tables = gpu_tables();
        assert_eq!(gpu_problems(&tables), [""; 0]);
        for row in rows(
            r#"
                gpu      = "detect" ~ gpu = "baked" ~ the image bakes a GPU driver
                components = ["Display.Driver"] ~ components = ["Display.Driver", "NvApp"] ~ more than the display driver
                channel = "latest" ~ version = "617.42" ~ a pinned version: version = "617.42"
                vendor_id = "10DE" ~ vendor_id = "10DE"\nextra_key = 1 ~ no comment: vendor_id = "10DE"
                "drivers.amd.com" ~ "https://a/" ~ amd.bare-download-host is missing"#,
        ) {
            assert!(tables.contains(row[0]), "{row:?}");
            let wrong = gpu_problems(&tables.replacen(row[0], &row[1].replace("\\n", "\n"), 1));
            assert!(
                wrong.iter().any(|line| line.starts_with(row[2])),
                "{row:?}: {wrong:?}"
            );
        }
        Ok(())
    }),
    ("the GPU driver script checks what it installs", || {
        assert_eq!(gpu_script_problems(text(GPU)), [""; 0]);
        for (line, why) in [
            (
                "$u = 'https://us.download.nvidia.com/x.exe'",
                "a vendor's address",
            ),
            ("bcdedit /set testsigning on", "unsigned drivers"),
        ] {
            assert_eq!(
                gpu_script_problems(&format!("{}\n{line}\n", text(GPU))),
                [why]
            );
        }
        Ok(())
    }),
    ("the guest's scripts are Windows PowerShell", || {
        let mut all = files(&format!("^{BUILD}/.*\\.ps1$"));
        assert_eq!(all.len(), 4);
        all.extend([REGISTER, GPU]);
        let all: Vec<_> = all.into_iter().map(here).collect();
        let said = syntax(&all.iter().map(String::as_str).collect::<Vec<_>>())?;
        assert_eq!(said.trim(), "");
        let dir = tempfile::tempdir()?;
        let bad = dir.path().join("bad.ps1");
        write(&bad, "$x = $null ?? 1\nIf (\n");
        let said = syntax(&[bad.to_str().unwrap()])?;
        has(
            &said,
            &["bad.ps1:1: PowerShell 7 only: ??", "bad.ps1: Missing"],
        )
    }),
    ("the GPU driver step", || {
        let dir = tempfile::tempdir()?;
        let spec = dir.path().join("spec.json");
        let xbox: toml::Table = gpu_tables().parse()?;
        write(&spec, &serde_json::to_string(&xbox)?);
        // Answers the script's HEAD requests: /moved stays on this host, /away leaves it.
        let server = TcpListener::bind("127.0.0.1:0")?;
        let port = server.local_addr()?.port();
        std::thread::spawn(move || {
            for mut client in server.incoming().flatten() {
                let mut line = String::new();
                let mut read = BufReader::new(client.try_clone().unwrap());
                read.read_line(&mut line).ok();
                while read.read_line(&mut String::new()).is_ok_and(|n| n > 2) {}
                let (code, to) = match line.split(' ').nth(1) {
                    Some("/moved") => ("302 Found", "/file"),
                    Some("/away") => ("302 Found", "http://localhost/x"),
                    _ => ("200 OK", ""),
                };
                let more = "Content-Length: 0\r\nConnection: close";
                write!(
                    client,
                    "HTTP/1.1 {code}\r\nLocation: {to}\r\n{more}\r\n\r\n"
                )
                .ok();
            }
        });
        let server = format!("http://127.0.0.1:{port}");
        let root = dir.path().to_str().unwrap();
        checks(
            "gpu-driver.ps1",
            123,
            &[&here(GPU), spec.to_str().unwrap(), root, &server],
        )
    }),
    ("the image servicing reads only the spec", || {
        let script = text("usr/share/mios/windows/build/New-MiOSXboxImage.ps1");
        let never = "<unattend ~ LabConfig ~ ForceUnsigned ~ <TimeZone>UTC ~ MIOS_AI_ENDPOINT ~ net user Administrator ~ \
                     TaskbarAl ~ SearchboxTaskbarMode ~ mios-wallpaper.jpg ~ MiOS Operator ~ Copy-Item -LiteralPath $wim";
        let always = "projection -ne 'guest' ~ refusing a credential-bearing spec ~ Get-AuthenticodeSignature ~ throw ~ \
                      deny_display_providers ~ layout_assets ~ xbox-registry.reg ~ EditionId ~ \
                      Move-Item -LiteralPath $wim -Destination $mediaWim";
        lacks(script, &never.split(" ~ ").collect::<Vec<_>>())?;
        has(script, &always.split(" ~ ").collect::<Vec<_>>())
    }),
    ("the worker job", || {
        let dir = tempfile::tempdir()?;
        let job = here(&format!("{BUILD}/MiOS-Xbox-Worker.ps1"));
        checks("worker-job.ps1", 5, &[&job, dir.path().to_str().unwrap()])
    }),
    ("the guest probe asks with the layered settings", || {
        let dir = tempfile::tempdir()?;
        let user = dir.path().join("user.toml");
        let name = Regex::new("(?m)^username = .*").unwrap();
        write(
            &user,
            &name.replace(text(IDENTITY), "username = \"ssot-rendered\""),
        );
        let ask = |args: &[&str]| {
            let run = tool(args).env("MIOS_USER_TOML", &user);
            run.env("MIOS_USER_TOML_D", dir.path().join("none"))
        };
        let recorded: serde_json::Value =
            serde_json::from_str(text("tests/fixtures/mios-xbox/xbox-spec.fixture.json"))?;
        let recorded = recorded["users"]["desktop"]["name"].as_str().unwrap();
        for (args, who) in [
            (&["probe.py", "request"][..], "ssot-rendered"),
            (&["probe.py", "request", "--fixture"], recorded),
        ] {
            let asked: serde_json::Value = serde_json::from_str(&ask(args).ok()?)?;
            assert_eq!(asked["desktop_user"], who);
        }
        // Something listens here, and the build's own password is still unknown.
        let guest = TcpListener::bind("127.0.0.1:0")?;
        let endpoint = format!("http://{}/wsman", guest.local_addr()?);
        let run = ask(&["probe.py", "run", "--endpoint", &endpoint]);
        let run = run.env("MIOS_WINRM_USER", "env-user");
        let said = stops(run.env("MIOS_WINRM_PASSWORD", "env-not-ssot"), "one-off")?;
        lacks(&said, &["env-user", "env-not", "-> CONFORMING"])
    }),
    ("the Portal home on Windows", || {
        let dir = tempfile::tempdir()?;
        let at = |name: &str| dir.path().join(name).display().to_string();
        write(Path::new(&at("pack/app/firefox.exe")), "exe");
        let sha = run("sha256sum").args([at("pack/app/firefox.exe")]).ok()?;
        let pack = serde_json::json!({
            "executable": "firefox.exe", "app_dir": "app", "files": {"firefox.exe": &sha[..64]},
            "windows": {"install_dir": r"C:\P", "icon": "main.ico", "arguments": ["-app", r"C:\P\a.ini", "-profile", "p"]},
        });
        write(Path::new(&at("pack/manifest.json")), &pack.to_string());
        let (config, folder) = (
            at("portal-home.json"),
            r"%LOCALAPPDATA%\Programs\MiOS Portal",
        );
        let render = ["render_spec.py", "--portal-home-config", &config];
        stops(tool(&render), "needs --pack")?;
        assert!(!Path::new(&config).exists());
        let layers = [here("usr/share/mios/mios.toml"), here(IDENTITY)];
        let run = tool(&render).args(["--pack", &at("pack"), "--portal-dir", folder]);
        run.args(["--layers"]).args(&layers).ok()?;
        let wrote: serde_json::Value = serde_json::from_str(&fs::read_to_string(&config)?)?;
        assert_eq!(wrote["portal_dir"], folder);
        checks("portal-home.ps1", 37, &[&here(REGISTER), &at("")])
    }),
    ("the Portal home's scripts do things in order", || {
        let src = text(REGISTER);
        let cs = text("usr/share/mios/windows/portal/mios-portal-home.cs");
        let from = |mark: &str| &src[src.rfind(mark).unwrap()..];
        let function = |name: &str| {
            let body = part(src, &format!("function {name}"), "");
            &body[..body[1..]
                .find("\nfunction ")
                .map_or(body.len(), |end| end + 1)]
        };
        let guard = function("Install-HomeGuard");
        let system = part(guard, "if (Test-Elevated)", "");
        // Every step of a row is in its part, and comes after the one before it.
        for row in rows(ORDER) {
            let whole = match row[0] {
                "script" => src,
                "run" => from("$cfg = Read-Config"),
                "home-only" => from("if ($HomeOnly)"),
                "system" => system,
                "shell-body" => part(src, "$ShellScriptBody = @'", "'@"),
                "startup-task" => part(function("Remove-XboxAutostart"), "SystemAppData", ""),
                "provision" => text("usr/share/mios/windows/build/MiOS-Xbox.Provision.ps1"),
                "launcher" => cs,
                "launcher-main" => part(
                    cs,
                    "private static int Main()",
                    "private static Config Load()",
                ),
                name => function(name),
            };
            let at: Vec<_> = row[1..].iter().map(|step| whole.find(step)).collect();
            assert!(
                at[0].is_some() && at.windows(2).all(|two| two[0] < two[1]),
                "{row:?}: {at:?}"
            );
        }
        lacks(system, &["$self, $ConfigPath"])?;
        // A policy or a shell that is not MiOS's own stays as it is.
        lacks(function("Set-PortalShell"), &["-LiteralPath $pk -Name"])?;
        let read = Regex::new(r"Get-ItemProperty[^\n]*-Name GamingHomeApp").unwrap();
        assert!(
            !read.is_match(function("Set-GamingHome")),
            "the home value is read without -Name"
        );
        let arguments = r"Main\s*\(\s*string\s*\[\]|GetCommandLine|Environment\.CommandLine\b";
        assert!(
            !Regex::new(arguments).unwrap().is_match(cs),
            "the launcher takes no arguments"
        );
        // New-Item -Force on an existing registry key empties it.
        let empties = |line: &&str| {
            let makes = Regex::new(r"^[^#]*\bNew-Item\s").unwrap().is_match(line);
            let checked =
                line.contains("if (-not (Test-Path -LiteralPath") && !line.contains("-Force");
            makes && !line.contains("-ItemType Directory") && !checked
        };
        assert_eq!(src.lines().find(empties), None);
        Ok(())
    }),
    ("the Portal launcher is C# 5", || {
        if !installed("mcs") {
            return skip("the C# compiler (mcs, of Mono) is not installed");
        }
        let dir = tempfile::tempdir()?;
        let out = format!("-out:{}/home.exe", dir.path().display());
        let flags = [
            "-langversion:5",
            "-target:winexe",
            "-r:System.Runtime.Serialization.dll",
            &out,
        ];
        let source = format!("{PORTAL}/mios-portal-home.cs");
        run("mcs").args(flags).args([source]).ok().map(drop)
    }),
    ("the image reads every setting it should", || {
        let done = coverage("")?;
        let whole = done.out + &done.err;
        has(&whole, &["[spec-coverage] mios-xbox: "])?;
        let mut bad = whole.lines().filter(|line| line.contains("VIOLATION"));
        if let Some(first) = bad.next() {
            return Err(format!("{} settings, first: {first}", 1 + bad.count()).into());
        }
        assert_eq!(done.code, 0);
        Ok(())
    }),
    ("the coverage gate names settings, not values", || {
        for (layer, wanted) in [
            (
                "[colors]\nspec_probe_unread = \"#010203\"\n",
                &[
                    "VIOLATION mios-xbox: colors.spec_probe_unread",
                    "[spec-coverage] not traced yet (UNRUN): ",
                ][..],
            ),
            (
                "[identity]\ndefault_password = \"fixture-private-parity-value\"\n\
                 [spec.parity]\nequal = [[\"identity.default_password\", \"identity.username\"]]\n",
                &["identity.default_password differs from identity.username"],
            ),
        ] {
            let done = coverage(layer)?;
            assert_eq!(done.code, 1);
            has(&(done.out + &done.err), wanted)?;
        }
        Ok(())
    }),
    ("the tracked OEM logo is what the settings render", || {
        tool(&["render_spec.py", "--check-fixture", &here("")])
            .ok()
            .map(drop)
    }),
    ("the image switches real Windows features", || {
        let features = setting(&["windows", "xbox", "xbox", "feature_overrides"])
            .as_table()
            .unwrap();
        assert!(features.len() >= 153, "{}", features.len());
        assert_eq!(feature_problems(features), [""; 0]);
        let ids: Vec<_> = features
            .values()
            .map(|row| row["id"].as_integer().unwrap())
            .collect();
        for id in [58989070, 59765208, 52580392, 50902630, 60786016] {
            assert!(ids.contains(&id), "{id}");
        }
        let bad = "a={id='58989070',enabled=true}\nb={id=9999999,enabled=true}\nc={id=100000000,enabled=true}\n\
                   d={id=-58989070,enabled=true}\ne={id=58989070,enabled=1}\nf={id=58989070,enabled=true}";
        assert_eq!(feature_problems(&bad.parse()?), ["a", "b", "c", "d", "e"]);
        Ok(())
    }),
    ("Looking Glass shares the configured memory", || {
        let looking = |args: &[&str]| miosd("setup-looking-glass.py").args(args);
        assert_eq!(
            setting(&["vm", "looking_glass", "shm_size_mb"]).as_integer(),
            Some(128)
        );
        assert_eq!(
            setting(&["vm", "looking_glass", "shm_path"]).as_str(),
            Some("/dev/shm/looking-glass")
        );
        let shmem = looking(&["--generate"]).ok()?;
        has(
            &shmem,
            &[
                "<shmem name=\"looking-glass\">",
                "<size unit=\"M\">128</size>",
            ],
        )?;
        let client = looking(&["--client-args"]).ok()?;
        assert!(
            client
                .split_whitespace()
                .any(|arg| arg == "spice:port=5930"),
            "{client}"
        );
        let dir = tempfile::tempdir()?;
        let memory = stand_in(dir.path(), "memory", "");
        for (mode, want) in [("660", "pass"), ("644", "fail"), ("gone", "fail")] {
            match mode {
                "gone" => fs::remove_file(&memory)?,
                mode => drop(run("chmod").args([mode, memory.to_str().unwrap()]).ok()?),
            }
            let said = looking(&["--verify", "--json", "--shm-path", memory.to_str().unwrap()]);
            let said: serde_json::Value = serde_json::from_str(&said.done()?.out)?;
            assert_eq!(said["checks"]["shm_allocation"], want, "{mode}");
        }
        Ok(())
    }),
    ("the VM templates fit the image", || {
        const TEMPLATES: [&str; 3] = [
            "usr/libexec/mios/Xbox-AutoEnroll.xml",
            "usr/libexec/mios/Xbox-Final-NoAutoSelect.xml",
            "tools/win11-secureboot-template.xml",
        ];
        for path in TEMPLATES {
            assert_eq!(domain_problems(text(path)), [""; 0], "{path}");
        }
        let good = text(TEMPLATES[0]);
        let swap =
            |form: &str, to: &str| Regex::new(form).unwrap().replace_all(good, to).into_owned();
        let raw = |xml: &str| xml.replace("ormat='qcow2'", "ormat='raw'");
        let tpm = "(?s)<tpm.*?</tpm>";
        let old_tpm = "<tpm model='tpm-tis'><backend type='emulator' version='1.2'/></tpm>";
        let local = swap("(?s)<clock.*?</clock>", "<clock offset='localtime'/>");
        for (bad, want) in [
            (
                raw(&good.replace("_4M.secboot.qcow2", ".secboot.fd")),
                "loader, loader format, nvram template, nvram templateFormat, nvram format",
            ),
            (
                raw(good),
                "loader format, nvram templateFormat, nvram format",
            ),
            (
                good.replace("/edk2/ovmf/", "/edk2/x64/"),
                "loader, nvram template",
            ),
            (swap(tpm, ""), "tpm model, tpm type, tpm version"),
            (swap(tpm, old_tpm), "tpm model, tpm version"),
            (local, "clock offset, hypervclock"),
            (good.replace("pc-q35-", "pc-i440fx-"), "machine"),
        ] {
            assert_eq!(domain_problems(&bad).join(", "), want);
        }
        Ok(())
    }),
    ("the firmware package has the templates' files", || {
        let packages = run("python3")
            .args(["tools/ci-suites.py", "--dnf-packages"])
            .ok()?;
        assert!(
            packages.split_whitespace().any(|name| name == "edk2-ovmf"),
            "CI must install it"
        );
        if !Path::new(FIRMWARE[0]).exists()
            && run("rpm")
                .args(["-q", "edk2-ovmf"])
                .done()
                .map_or(true, |rpm| rpm.code != 0)
        {
            return skip("the package edk2-ovmf is not installed");
        }
        for (path, size) in FIRMWARE.into_iter().zip([3_000_000, 500_000]) {
            let bytes = fs::read(path).map_err(|e| format!("{path}: {e}"))?;
            assert!(
                bytes.starts_with(b"QFI\xfb") && bytes.len() > size,
                "{path}"
            );
        }
        let descriptor =
            fs::read("/usr/share/qemu/firmware/30-edk2-ovmf-4m-qcow2-x64-sb-enrolled.json")?;
        let descriptor: serde_json::Value = serde_json::from_slice(&descriptor)?;
        for (part, path) in ["executable", "nvram-template"].into_iter().zip(FIRMWARE) {
            assert_eq!(
                descriptor["mapping"][part],
                serde_json::json!({"filename": path, "format": "qcow2"})
            );
        }
        has(
            &descriptor["features"].to_string(),
            &["\"secure-boot\"", "\"enrolled-keys\""],
        )
    }),
    ("the TPM's key directory matches its package", || {
        let rows = text("usr/lib/tmpfiles.d/50-mios.conf")
            .lines()
            .map(|line| line.split_whitespace().collect::<Vec<_>>());
        let rows: Vec<_> = rows
            .filter(|row| row.get(1) == Some(&"/var/lib/swtpm-localca"))
            .collect();
        assert!(
            rows.len() == 1 && rows[0][0] == "d" && rows[0][2..5] == ["0750", "tss", "root"],
            "{rows:?}"
        );
        if let Ok(package) = run("rpm").args(["-qlv", "swtpm-tools"]).ok() {
            for line in package
                .lines()
                .filter(|line| line.ends_with(" /var/lib/swtpm-localca"))
            {
                let row: Vec<_> = line.split_whitespace().collect();
                assert_eq!([row[0], row[2], row[3]], ["drwxr-x---", "tss", "root"]);
            }
        }
        Ok(())
    }),
    ("no version is pinned in the Xbox pipeline", || {
        // The tools come first, each without its test section.
        let sources = files(
            r"^tools/native/mios-install/src/xbox/\w+\.rs$|^usr/share/mios/windows/(build|xbox)/.*\.(ps1|json)$|^automation/21-virt\.sh$",
        );
        assert!(sources.len() > 30);
        let tests = Regex::new(r"(?m)^(pub\(super\) )?mod tests \{").unwrap();
        for path in sources
            .into_iter()
            .filter(|path| !path.ends_with("/xbox/testing.rs"))
        {
            let code = tests.split(text(path)).next().unwrap();
            assert!(
                !code.is_empty() && pins(path, code).is_empty(),
                "{:#?}",
                pins(path, code)
            );
        }
        for row in rows(
            r#"
            old driver channel ~ $u = 'https://x.org/direct-downloads/stable-virtio/virtio-win.iso'
            old driver channel ~ $u = 'https://x.org/archive-virtio/v.iso'
            driver version ~ get virtio-win-0.1.285-1.iso
            Windows build ~ $UupBuild = '29683.1000'
            Windows build ~ & .\mios-uup-fetch.ps1 -Build 29683
            Looking Glass release ~ $lg = 'https://looking-glass.io/artifact/B7/host'
            commit ~ git checkout 0123456789abcdef0123456789abcdef01234567
            release address ~ $w = 'https://github.com/o/r/releases/download/v2/r.msi'
            version address ~ let url = "https://x.org/r-2.1.msi";
            version address ~ let url = "https://x.org/2026-10-16/r.zip";
            version ~ $qemuGaVersion = "105.0.2"
            version ~ const PWSH_VERSION: &str = "7.4.6";
            none ~ $build = $Spec.source.build   # resolved at build time
            none ~ Resolve -Feed 'https://x.org/direct-downloads/latest-virtio/' https://looking-glass.io/artifact/stable/host
            none ~ Write-Host "host 10.0.2.15 build $($Manifest.windows.build)"
            none ~ $u = 'stable-virtio'   # pin-gate:allow (a deny-list pattern)"#,
        ) {
            let found = pins("f", row[1]);
            let named = found
                .iter()
                .any(|pin| pin.contains(&format!(" {}: ", row[0])));
            assert!(
                if row[0] == "none" {
                    found.is_empty()
                } else {
                    named
                },
                "{row:?}: {found:?}"
            );
        }
        Ok(())
    }),
    ("a pinned download address stops the resolver", || {
        let dir = tempfile::tempdir()?;
        let at = |name: &str| dir.path().join(name).display().to_string();
        let (pin, out) = (at("pin.toml"), at("build-manifest.json"));
        write(Path::new(&pin), "[windows.xbox.drivers.virtio_win]\nupstream = \"https://example.invalid/stable-virtio/v.iso\"\n");
        let run = tool(&["resolve_latest.py", "resolve", "--out", &out]);
        let run = run.args(["--layers", &here("usr/share/mios/mios.toml"), &pin]);
        stops(run, "pins are forbidden")?;
        assert!(!Path::new(&out).exists());
        Ok(())
    }),
    ("the old image scripts refuse before doing anything", || {
        let called = files("^automation/")
            .into_iter()
            .filter(|path| repo().join(path).is_file());
        for path in called {
            lacks(
                text(path),
                &["mios-remaster-xbox-answerfile", "mios-define-current-xbox"],
            )?;
        }
        let old = old_scripts()?;
        let at = |name: &str| old.join(name).display().to_string();
        let names = [
            "New-MiOSAutounattend.ps1",
            "New-MiOSISO.ps1",
            "Build-MiOSXboxISO.ps1",
            "Build-MiOSXbox.ps1",
            "Deploy-MiOSXbox.ps1",
            "Merge-MiOSPresets.ps1",
            "ConvertTo-MiOSPreset.ps1",
        ];
        let dir = tempfile::tempdir()?;
        let first = dir.path().join("first.ps1");
        write(&first, "foreach ($f in $args) { $e = $null\n$ast = [Management.Automation.Language.Parser]::ParseFile($f, [ref]$null, [ref]$e)\n\
                       \"$($e.Count) $(($ast.EndBlock.Statements | Select-Object -First 1).Extent.Text -replace '\\s+', ' ')\" }\n");
        let paths = names.map(at);
        let said = pwsh(
            first.to_str().unwrap(),
            &paths.each_ref().map(String::as_str),
        )?;
        assert_eq!(said.lines().count(), names.len(), "{said}");
        for (n, line) in said.lines().enumerate() {
            let want = match n {
                0 => r"^\d+ if \(\$SourceIso -or \$OutIso\) \{ throw 'MiOS-Xbox: .*retired",
                _ => r"^0 throw 'MiOS-Xbox: .*retired.*build\.py",
            };
            assert!(
                Regex::new(want).unwrap().is_match(line),
                "{}: {line}",
                names[n]
            );
        }
        let merge = run("pwsh").args(["-NoProfile", "-NonInteractive", "-File", &paths[5]]);
        merge.refused("retired")?;
        let work = dir.path().join("none");
        let iso = run("bash")
            .args([at("mios-build-iso.sh")])
            .env("MIOS_ISO_WORKDIR", &work)
            .done()?;
        assert!(
            iso.code == 2 && iso.err.contains("retired") && !work.exists(),
            "{iso:?}"
        );
        Ok(())
    }),
    ("the old provisioning library follows the settings", || {
        const SCRIPT: &str = r#"param([string]$Lib, [string]$Vendor, [string]$Extra)
$ErrorActionPreference = 'Stop'
$env:MIOS_BOOTSTRAP_BASE_TOML = '-'
. $Lib
function Say { try { (New-MiOSGlobalPrefCommands -Toml $toml) -join "`n" } catch { "ERROR: $($_.Exception.Message)" }; '====' }
$toml = Read-MiosToml -Path $Vendor -SingleFile
Say
Merge-MiosTomlLayer -Dst $toml -Src (ConvertFrom-MiosTomlFile -Path $Extra)
Say
[void]$toml.scalars.Remove('windows.xbox.preferences.taskbar_align')
Say
"#;
        let lib = old_scripts()?.join("MiOS-Provision.lib.ps1");
        let dir = tempfile::tempdir()?;
        let (script, extra) = (dir.path().join("lib.ps1"), dir.path().join("extra.toml"));
        write(&script, SCRIPT);
        write(&extra, "[windows.xbox.preferences]\nsearch_box_mode = 2\n");
        let paths = [
            &lib,
            &PathBuf::from(here("usr/share/mios/mios.toml")),
            &extra,
        ];
        let said = pwsh(
            script.to_str().unwrap(),
            &paths.map(|path| path.to_str().unwrap()),
        )?;
        let said: Vec<_> = said.split("====").collect();
        let set = |name: &str, value: u8| format!("/v {name} /t REG_DWORD /d {value} /f");
        let align =
            r#"reg add "HKCU\Software\Microsoft\Windows\CurrentVersion\Explorer\Advanced" "#;
        has(said[0], &[&(align.to_owned() + &set("TaskbarAl", 1))])?;
        for (name, value) in [
            ("SearchboxTaskbarMode", 0),
            ("AllowPinnedFolderPersonalFolder", 1),
            ("AllowPinnedFolderDownloads", 0),
            ("AllowPinnedFolderDocuments", 0),
        ] {
            has(said[0], &[&set(name, value)])?;
        }
        lacks(
            said[0],
            &["ERROR:", "Start_ShowDownloads", &set("TaskbarAl", 0)],
        )?;
        has(said[1], &[&set("SearchboxTaskbarMode", 2)])?;
        has(
            said[2],
            &["ERROR: MiOS SSOT: spec key 'windows.xbox.preferences.taskbar_align' is missing"],
        )
    }),
];
#[test]
fn xbox() {
    table(CASES);
}
