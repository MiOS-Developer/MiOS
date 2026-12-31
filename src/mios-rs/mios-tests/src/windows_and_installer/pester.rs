// AI-hint: Runs each Pester file in tests/powershell as one case of a table.
// AI-related: src/mios-rs/mios-tests/src/support.rs, tests/powershell, usr/share/mios/mios.toml
use super::powershell::{bootstrap, pwsh_file};
use crate::support::*;
use std::time::{Duration, Instant};
use tempfile::tempdir;

/// Ends with 77 without Pester 5 or newer, with 1 when a test failed or none ran.
const RUNNER: &str = r#"param($Path)
if (-not (Get-Module -ListAvailable Pester | Where-Object { $_.Version.Major -ge 5 })) { exit 77 }
Import-Module Pester -MinimumVersion 5.0.0 -ErrorAction Stop
$config = [PesterConfiguration]::Default
$config.Run.Path = $Path
$config.Run.PassThru = $true
$config.Output.Verbosity = 'None'
$result = Invoke-Pester -Configuration $config
$result.Failed | ForEach-Object { "$($_.ExpandedPath): $($_.ErrorRecord)" }
$result.FailedContainers | ForEach-Object { "$($_.Item): $($_.ErrorRecord)" }
$result.FailedBlocks | ForEach-Object { "$($_.ExpandedPath): $($_.ErrorRecord)" }
"$($result.PassedCount) passed"
if ($result.Result -ne 'Passed' -or $result.PassedCount -eq 0) { exit 1 }
"#;

/// A podman that only exports, or fails to in the way MOCK_PODMAN_MODE names.
const PODMAN: &str = r#"#!/bin/sh
[ -z "$MOCK_PODMAN_LOG" ] || echo "$*" >>"$MOCK_PODMAN_LOG"
fill() { head -c "$2" /dev/zero | tr '\0' "$1"; }
case "$1:$MOCK_PODMAN_MODE" in
create:*) echo e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855 ;;
export:success)
    all=$(i=0; while [ $i -lt 256 ]; do printf '\\%03o' $i; i=$((i + 1)); done)
    i=0; while [ $i -lt 128 ]; do printf "$all"; i=$((i + 1)); done ;;
export:empty) ;;
export:deadlock) fill E 131072 >&2; exit 1 ;;
export:hang) fill A 4096; exec sleep 60 ;;
export:*)
    fill A 32768
    echo 'Error: simulated storage corruption in layer sha256:abc1234' >&2
    exit 125 ;;
esac
"#;

fn pester(name: &str) -> Check {
    pester_file(&repo().join(format!("tests/powershell/{name}.Tests.ps1")))
}
fn pester_file(file: &std::path::Path) -> Check {
    let dir = tempdir()?;
    write(&dir.path().join("run.ps1"), RUNNER);
    let podman = stand_in(dir.path(), "podman", PODMAN);
    // The clean environment has a private HOME, and Pester may be in the caller's.
    let home = std::env::var("HOME").unwrap_or_default();
    let modules = format!("{home}/.local/share/powershell/Modules");
    let done = pwsh_file(&dir.path().join("run.ps1"))?
        .args([file.canonicalize()?])
        .env("PSModulePath", modules)
        .env("MIOS_BOOTSTRAP_ROOT", bootstrap()?)
        .env("MIOS_TEST_PODMAN_BIN", podman)
        .limit(300)
        .done()?;
    match done.code {
        0 => Ok(()),
        77 => skip("PowerShell has no Pester 5 or newer"),
        code => Err(format!("exit {code}\n{}{}", done.out, done.err).into()),
    }
}

/// One row per file, and the list of those files.
macro_rules! rows {
    ($($name:literal)*) => {
        const FILES: &[&str] = &[$($name),*];
        const CASES: &[Case] = &[
            $((concat!($name, ".Tests.ps1"), || pester($name)),)*
            ("every Pester file has a row", listed),
            ("a failing, broken or empty Pester file fails", refusals),
            ("the stand-in podman exports and fails as asked", stand_in_podman),
        ];
    };
}
rows! {
    "GlobalsProjection" "InstallationMode" "LanPortProxy" "MiOSBuild" "MiOSConsole" "MiOSInstall"
    "MiOSWin" "NativeBuildLifecycle" "NativeClientConfig" "NativeClientScope" "NativeLoginHandoff"
    "NativeProfile" "PodmanPrereqFallback" "ReinstallState" "TailnetNode" "TetherMetric"
    "VerifiedInstaller" "WindowsExport" "WindowsPeople" "WindowsRemoteAccess" "WslKeepAlive"
    "WslKernel" "XboxGuestScripts"
}

fn listed() -> Check {
    let found = files(r"\.Tests\.ps1$");
    let mut rows: Vec<String> = FILES
        .iter()
        .map(|name| format!("tests/powershell/{name}.Tests.ps1"))
        .collect();
    rows.sort();
    assert_eq!(found, rows);
    Ok(())
}

fn refusals() -> Check {
    let dir = tempdir()?;
    let file = dir.path().join("Planted.Tests.ps1");
    let try_it = |text: &str| {
        write(&file, text);
        pester_file(&file)
    };
    try_it("Describe 'a' { It 'b' { 1 | Should -Be 1 } }")?;
    for (text, why) in [
        ("Describe 'a' { It 'b' { 1 | Should -Be 2 } }", "a.b: "),
        (
            "Describe 'a' { BeforeAll { throw 'early' }; It 'b' { } }",
            "early",
        ),
        (
            "Describe 'a' { AfterAll { throw 'late' }; It 'b' { } }",
            "late",
        ),
        ("throw 'unreadable'", "unreadable"),
        ("Describe 'a' { }", "0 passed"),
        ("Describe 'a' { It 'b' -Skip { } }", "0 passed"),
    ] {
        let said = try_it(text).err().ok_or(text)?.to_string();
        has(&said, &["exit 1", why])?;
    }
    Ok(())
}

fn stand_in_podman() -> Check {
    let dir = tempdir()?;
    let podman = stand_in(dir.path(), "podman", PODMAN);
    let log = dir.path().join("log");
    let ask = |mode: &str, arg: &str| {
        let run = run(&podman).args([arg, "x"]).env("MOCK_PODMAN_MODE", mode);
        run.env("MOCK_PODMAN_LOG", &log)
    };
    assert_eq!(ask("", "create").ok()?.trim().len(), 64);
    let sum = run("sh")
        .args(["-c", "\"$0\" export x | sha256sum"])
        .args([&podman])
        .env("MOCK_PODMAN_MODE", "success")
        .ok()?;
    let bytes: Vec<u8> = (0..32768).map(|n| n as u8).collect();
    std::fs::write(dir.path().join("bytes"), bytes)?;
    let want = run("sh")
        .args(["-c", "sha256sum <bytes"])
        .dir(dir.path())
        .ok()?;
    assert_eq!(sum, want);
    assert_eq!(ask("empty", "export").ok()?, "");
    let flood = ask("deadlock", "export").done()?;
    assert_eq!((flood.code, flood.err.len()), (1, 131072));
    let broken = ask("failure", "export").done()?;
    assert_eq!((broken.code, broken.out.len()), (125, 32768));
    let start = Instant::now();
    assert!(ask("hang", "export").limit(1).done().is_err());
    assert!(start.elapsed() < Duration::from_secs(20));
    has(
        &std::fs::read_to_string(&log)?,
        &["create x\n", "export x\n"],
    )
}

#[test]
fn pester_files() {
    table(CASES);
}
