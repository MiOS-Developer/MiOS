// AI-hint: Compiler-backed PowerShell gates fail closed on unreadable sources and unavailable tools.
// AI-related: automation/lint-powershell.sh, automation/lint-ps-analyzer.sh
use crate::Report;
use std::path::Path;
use std::process::Command;

const SCRIPT: &str = r#"
$ErrorActionPreference = 'Stop'
try {
    $files = ConvertFrom-Json -InputObject $env:GATE_INPUTS_JSON
    $files = @($files)
    if ($files.Count -eq 0) { throw 'No PowerShell sources selected' }
    $findings = [Collections.Generic.List[string]]::new()
    if ($env:GATE_ANALYZE -eq '1') {
        Import-Module PSScriptAnalyzer -ErrorAction Stop
        if (-not (Test-Path -LiteralPath $env:GATE_SETTINGS -PathType Leaf)) {
            throw 'PSScriptAnalyzer settings are missing'
        }
    }
    foreach ($file in $files) {
        $text = [IO.File]::ReadAllText($file, [Text.Encoding]::UTF8)
        $tokens = $null
        $errors = $null
        [Management.Automation.Language.Parser]::ParseInput($text, [ref]$tokens, [ref]$errors) | Out-Null
        foreach ($parseError in $errors) {
            $findings.Add(('PARSE_ERROR: {0}:{1}:{2}: {3}' -f $file, $parseError.Extent.StartLineNumber, $parseError.Extent.StartColumnNumber, $parseError.ErrorId))
        }
        if ($env:GATE_ANALYZE -eq '1' -and $errors.Count -eq 0) {
            $results = @(Invoke-ScriptAnalyzer -Path $file -Settings $env:GATE_SETTINGS -Severity Error -ErrorAction Stop)
            foreach ($result in $results) {
                $findings.Add(('PSSA_ERROR: {0}:{1}: {2}' -f $file, $result.Line, $result.RuleName))
            }
        }
    }
    [pscustomobject]@{checked=$files.Count; findings=@($findings.ToArray())} | ConvertTo-Json -Compress
} catch {
    # Exception text may contain source snippets or operator settings.
    [Console]::Error.WriteLine('PowerShell gate could not read or analyze its inputs')
    exit 2
}
"#;

fn subjects(root: &Path) -> Result<Vec<String>, String> {
    let output = Command::new("git")
        .arg("-C")
        .arg(root)
        .args(["ls-files", "-z", "--", "*.ps1", "*.psm1", "*.psd1"])
        .output()
        .map_err(|_| "Git source census is unavailable".to_string())?;
    if !output.status.success() {
        return Err("Git source census failed".into());
    }
    let text = std::str::from_utf8(&output.stdout).map_err(|_| "Non-UTF-8 source path")?;
    let mut files = Vec::new();
    for relative in text.split('\0').filter(|path| !path.is_empty()) {
        let path = root.join(relative);
        if !path.is_file() {
            return Err(format!(
                "Tracked PowerShell input is unreadable: {relative}"
            ));
        }
        files.push(path.to_string_lossy().into_owned());
    }
    if files.is_empty() {
        return Err("No tracked PowerShell sources; an empty census is not a pass".into());
    }
    Ok(files)
}

// On Linux pwsh runs commands on a small fixed-stack pipeline thread.
// The analyzer can exhaust it walking the generated globals AST. Keep the
// entire census and the same script in one runspace on a bounded stack.
const ANALYZER_HOST: &str = r#"
$ErrorActionPreference = 'Stop'
Add-Type -TypeDefinition @'
using System;
using System.Threading;
using System.Management.Automation;
using System.Management.Automation.Runspaces;

public static class MiOSAnalyzer {
    public static string Run(string script) {
        string receipt = null;
        var worker = new Thread(() => {
            try {
                using (var runspace = RunspaceFactory.CreateRunspace())
                using (var shell = PowerShell.Create()) {
                    runspace.ThreadOptions = PSThreadOptions.UseCurrentThread;
                    runspace.Open();
                    shell.Runspace = runspace;
                    var rows = shell.AddScript(script).Invoke();
                    if (!shell.HadErrors && rows.Count == 1)
                        receipt = rows[0].ToString();
                }
            } catch (Exception) { /* Report failure without source snippets. */ }
        }, 64 * 1024 * 1024);
        worker.Start();
        worker.Join();
        return receipt;
    }
}
'@
$result = [MiOSAnalyzer]::Run($env:GATE_ANALYZER_SCRIPT)
if ([string]::IsNullOrEmpty($result)) { exit 2 }
$result
"#;

fn execute(root: &Path, files: &[String], analyze: bool, binary: &str) -> Result<Report, String> {
    let mut interpreter = Command::new(binary);
    let command = if analyze && cfg!(target_os = "linux") {
        interpreter.env("GATE_ANALYZER_SCRIPT", SCRIPT);
        ANALYZER_HOST
    } else {
        SCRIPT
    };
    let output = interpreter
        .args(["-NoProfile", "-NonInteractive", "-Command", command])
        .env(
            "GATE_INPUTS_JSON",
            serde_json::to_string(files).map_err(|e| e.to_string())?,
        )
        .env("GATE_ANALYZE", if analyze { "1" } else { "0" })
        .env(
            "GATE_SETTINGS",
            root.join("automation/PSScriptAnalyzerSettings.psd1"),
        )
        .output()
        .map_err(|_| format!("Required native PowerShell interpreter unavailable: {binary}"))?;
    if !output.status.success() {
        return Err(format!(
            "PowerShell gate execution failed (exit {:?})",
            output.status.code()
        ));
    }
    let result: serde_json::Value = serde_json::from_slice(&output.stdout)
        .map_err(|_| "PowerShell gate returned no valid receipt".to_string())?;
    if result["checked"].as_u64() != Some(files.len() as u64) {
        return Err("PowerShell gate receipt has an incomplete source census".into());
    }
    let findings = result["findings"]
        .as_array()
        .ok_or("PowerShell gate receipt is missing findings")?
        .iter()
        .map(|value| {
            value
                .as_str()
                .map(str::to_string)
                .ok_or_else(|| "PowerShell gate receipt has an invalid finding".to_string())
        })
        .collect::<Result<Vec<_>, _>>()?;
    Ok(Report {
        check: name(analyze).into(),
        ok: findings.is_empty(),
        could_not_run: None,
        summary: format!("{} tracked PowerShell sources checked", files.len()),
        findings,
    })
}

fn name(analyze: bool) -> &'static str {
    if analyze {
        "powershell-analyze"
    } else {
        "powershell-parse"
    }
}

pub fn check(root: &Path, analyze: bool) -> Report {
    // A Linux process must never hand ext4 paths to Windows PowerShell.
    let binary = if cfg!(windows) {
        "powershell.exe"
    } else {
        "pwsh"
    };
    subjects(root)
        .and_then(|files| execute(root, &files, analyze, binary))
        .unwrap_or_else(|error| Report {
            check: name(analyze).into(),
            ok: false,
            could_not_run: Some(error),
            summary: String::new(),
            findings: Vec::new(),
        })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    /// Ok: the start of each finding. Err: why the check could not run.
    type Want = Result<Vec<&'static str>, &'static str>;

    fn judge(name: &str, got: Result<Report, String>, want: Want, bad: &mut Vec<String>) {
        let got = got.map(|r| (r.ok, r.findings));
        let as_wanted = match (&got, &want) {
            (Ok((ok, found)), Ok(starts)) => {
                *ok == starts.is_empty()
                    && found.len() == starts.len()
                    && found.iter().zip(starts).all(|(f, s)| f.starts_with(s))
            }
            (Err(why), Err(says)) => why.contains(says),
            _ => false,
        };
        if !as_wanted {
            bad.push(format!("{name}: want {want:?}, got {got:?}"));
        }
    }

    /// The parts around the interpreter: which files it is given, and which answers it may give.
    #[cfg(unix)]
    #[test]
    fn the_census_and_the_receipt_fail_closed() {
        let mut bad = Vec::new();
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let git = |args: &[&str]| {
            Command::new("git")
                .arg("-C")
                .arg(root)
                .args(args)
                .output()
                .unwrap()
        };
        let mut census = |name: &str, want: Result<&[&str], &str>| {
            let got = subjects(root);
            let full = want.map(|w| {
                w.iter()
                    .map(|p| root.join(p).to_string_lossy().into_owned())
                    .collect::<Vec<_>>()
            });
            if got != full.map_err(str::to_string) {
                bad.push(format!("census, {name}: want {want:?}, got {got:?}"));
            }
        };
        census("no git checkout", Err("Git source census failed"));
        git(&["init", "-q"]);
        fs::write(root.join("other.txt"), "x\n").unwrap();
        fs::write(root.join("untracked.ps1"), "x\n").unwrap();
        git(&["add", "other.txt"]);
        census(
            "no tracked source",
            Err("No tracked PowerShell sources; an empty census is not a pass"),
        );
        for file in ["a b.ps1", "c.psm1", "d.psd1"] {
            fs::write(root.join(file), "x\n").unwrap();
            git(&["add", file]);
        }
        census("every kind of source", Ok(&["a b.ps1", "c.psm1", "d.psd1"]));
        fs::remove_file(root.join("c.psm1")).unwrap();
        census(
            "a tracked source that is gone",
            Err("Tracked PowerShell input is unreadable: c.psm1"),
        );

        let files = vec!["a.ps1".to_string(), "b.ps1".to_string()];
        let answers: [(&str, &str, Want); 8] = [
            ("clean", r#"echo '{"checked":2,"findings":[]}'"#, Ok(vec![])),
            (
                "one finding",
                r#"echo '{"checked":2,"findings":["PARSE_ERROR: a.ps1:1:1: X"]}'"#,
                Ok(vec!["PARSE_ERROR: a.ps1:1:1: X"]),
            ),
            (
                "the files are passed on",
                r#"echo "{\"checked\":2,\"findings\":$GATE_INPUTS_JSON}""#,
                Ok(vec!["a.ps1", "b.ps1"]),
            ),
            (
                "exit 2",
                "exit 2",
                Err("PowerShell gate execution failed (exit Some(2))"),
            ),
            (
                "no answer",
                "exit 0",
                Err("PowerShell gate returned no valid receipt"),
            ),
            (
                "a file short",
                r#"echo '{"checked":1,"findings":[]}'"#,
                Err("PowerShell gate receipt has an incomplete source census"),
            ),
            (
                "no findings list",
                r#"echo '{"checked":2}'"#,
                Err("PowerShell gate receipt is missing findings"),
            ),
            (
                "a finding that is no text",
                r#"echo '{"checked":2,"findings":[1]}'"#,
                Err("PowerShell gate receipt has an invalid finding"),
            ),
        ];
        for (name, answer, want) in answers {
            // `install` writes the program, so no other test's child can hold it open for writing.
            let (text, stub) = (root.join("stub.txt"), root.join("stub"));
            fs::write(&text, format!("#!/bin/sh\n{answer}\n")).unwrap();
            assert!(Command::new("install")
                .args(["-m", "755"])
                .args([&text, &stub])
                .status()
                .unwrap()
                .success());
            judge(
                name,
                execute(root, &files, false, &stub.to_string_lossy()),
                want,
                &mut bad,
            );
        }
        let missing = execute(root, &files, false, "missing-mios-powershell");
        let why = "Required native PowerShell interpreter unavailable: missing-mios-powershell";
        judge("no interpreter", missing, Err(why), &mut bad);
        assert!(bad.is_empty(), "{}", bad.join("\n"));
    }

    /// The real interpreter and its analyzer module, which the check itself requires.
    #[test]
    fn the_real_parser_and_analyzer_name_what_is_wrong() {
        const RULES: &str = "automation/PSScriptAnalyzerSettings.psd1";
        const FAILED: &str = "PowerShell gate execution failed (exit Some(2))";
        let binary = if cfg!(windows) {
            "powershell.exe"
        } else {
            "pwsh"
        };
        // Name, analyze, the first source (None: absent), whether the analyzer settings exist.
        let cases: [(&str, bool, Option<&str>, bool, Want); 7] = [
            (
                "parses",
                false,
                Some("function Valid { 'ok' }\n"),
                false,
                Ok(vec![]),
            ),
            (
                "does not parse",
                false,
                Some("function Broken {\n"),
                false,
                Ok(vec!["PARSE_ERROR: "]),
            ),
            ("cannot be read", false, None, false, Err(FAILED)),
            (
                "analyzer without settings",
                true,
                Some("'ok'\n"),
                false,
                Err(FAILED),
            ),
            ("analyzer, clean", true, Some("'ok'\n"), true, Ok(vec![])),
            (
                "analyzer, a banned call",
                true,
                Some("ConvertTo-SecureString 'fixture' -AsPlainText -Force\n"),
                true,
                Ok(vec!["PSSA_ERROR: "]),
            ),
            (
                "analyzer, does not parse",
                true,
                Some("function Broken {\n"),
                true,
                Ok(vec!["PARSE_ERROR: "]),
            ),
        ];
        let mut bad = Vec::new();
        for (name, analyze, source, settings, want) in cases {
            let dir = tempfile::tempdir().unwrap();
            let (first, second) = (
                dir.path().join("operator's source.ps1"),
                dir.path().join("second source.ps1"),
            );
            fs::write(&second, "'ok'\n").unwrap();
            if let Some(text) = source {
                fs::write(&first, text).unwrap();
            }
            if settings {
                fs::create_dir(dir.path().join("automation")).unwrap();
                fs::write(dir.path().join(RULES), "@{}\n").unwrap();
            }
            let files = [&first, &second].map(|p| p.to_string_lossy().into_owned());
            let got = execute(dir.path(), &files, analyze, binary);
            if name == "analyzer, a banned call" {
                let rule = "PSAvoidUsingConvertToSecureStringWithPlainText";
                if !got
                    .as_ref()
                    .is_ok_and(|r| r.findings.iter().any(|f| f.contains(rule)))
                {
                    bad.push(format!("{name}: {rule} is not named"));
                }
            }
            judge(name, got, want, &mut bad);
        }
        assert!(bad.is_empty(), "{}", bad.join("\n"));
    }
}
