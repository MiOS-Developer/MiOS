// AI-hint: The MiOS Windows shell of the Xbox image: the terminal fragment, tool configs and all-users PowerShell profile rendered from the SSOT.
// AI-related: usr/libexec/mios/win/xbox/render_spec.py, usr/share/mios/mios.toml, tools/native/mios-install/src/xbox/wt.rs
use super::{
    base::{
        checked_relative, checked_tree_file, full, psq, rel, sha256_bytes, shell_file_bytes,
        SpecError,
    },
    resolve::SHELL_TOOLS,
    value::{repr, Value},
    wt,
};
use crate::dict;
use mios_resolver::palette::palette_defaults;
use mios_runtime::support::{Json, Outcome};
use regex::Regex;
use sha1::{Digest, Sha1};
use std::{fs, path::Path};

pub const TOOLS: &[mios_runtime::Tool] = &[];

/// The `mios` verbs the image itself implements; the rest need the host layer.
const LOCAL_VERBS: [&str; 2] = ["dash", "help"];
const PS51_PROFILE: &str = r"Windows\System32\WindowsPowerShell\v1.0\profile.ps1";
const WT_FRAGMENTS: &str = r"ProgramData\Microsoft\Windows Terminal\Fragments";
const CURSOR_SHAPES: [&str; 6] = [
    "bar",
    "vintage",
    "underscore",
    "filledBox",
    "emptyBox",
    "doubleUnderscore",
];
const EXECUTION_POLICY_KEY: &str = r"Microsoft\PowerShell\1\ShellIds\Microsoft.PowerShell";
/// PowerShell 7's own default; never a machine-wide Bypass.
const EXECUTION_POLICY: &str = "RemoteSigned";
/// RFC 4122's namespace for names that are URLs.
const NAMESPACE_URL: [u8; 16] =
    *b"\x6b\xa7\xb8\x11\x9d\xad\x11\xd1\x80\xb4\x00\xc0\x4f\xd4\x30\xc8";

const PROFILE_TOP: &str = "\
# MiOS all-users PowerShell profile (MiOS-Xbox image, xbox-bm-39). Rendered by render_spec.py from the SSOT
# ([windows.xbox.shell], [verbs], [theme.prompt]); re-render, never edit. Dot-sourced by the all-users profile of
# Windows PowerShell 5.1 and of PowerShell 7; a per-user profile (Get-MiOS) runs after it and may redefine both.";
const PROFILE_PATH: &str = "\
try { [Console]::OutputEncoding = [Text.UTF8Encoding]::new($false) } catch {}
$OutputEncoding = [Text.UTF8Encoding]::new($false)
foreach ($d in @($MiOSBinDir, (Join-Path $MiOSBinDir 'fastfetch'))) {
    if ((Test-Path -LiteralPath $d) -and (@($env:PATH -split ';') -notcontains $d)) { $env:PATH = $d + ';' + $env:PATH }
}";
const PROFILE_PROMPT: &str = "\
if ([Environment]::UserInteractive -and $Host.Name -eq 'ConsoleHost' -and (Test-Path -LiteralPath $MiOSPrompt)) {
    $MiOSPromptShell = if ($PSVersionTable.PSEdition -eq 'Core') { 'pwsh' } else { 'powershell' }
    try { & $MiOSPrompt init $MiOSPromptShell --config (Join-Path $MiOSShellDir 'mios.omp.json') | Invoke-Expression } catch {}
}
$MiOSVerbs = [ordered]@{";
const PROFILE_MIOS: &str = "\
}
function global:mios {
    param([Parameter(Position = 0)][string]$Verb = 'help', [Parameter(ValueFromRemainingArguments = $true)][string[]]$Rest)
    switch ($Verb) {";
const PROFILE_END: &str = r#"        'help' { $MiOSVerbs.GetEnumerator() | ForEach-Object { '{0,-8} {1}' -f $_.Key, $_.Value }; return }
        default {
            if ($MiOSVerbs.Contains($Verb)) { Write-Host ('mios {0}: needs the MiOS host layer on this machine (Get-MiOS). {1}' -f $Verb, $MiOSVerbs[$Verb]); return }
            Write-Error ("mios: unknown verb '{0}' (mios help lists every verb)" -f $Verb)
        }
    }
}"#;

/// Whether the whole of `text` matches. `\w`, only used inside a class here, is a letter, a number or an underscore as
/// in Python: Rust's own also takes combining marks and joiners, which hide in a name.
fn is(pattern: &str, text: &str) -> bool {
    let pattern = pattern.replace(r"\w", r"\p{L}\p{N}_");
    Regex::new(&format!("^(?:{pattern})$")).is_ok_and(|re| re.is_match(text))
}

fn slashed(path: &str) -> String {
    path.replace('\\', "/")
}

/// The name-based (version 5) UUID of a URL.
fn url_uuid(url: &str) -> String {
    let hash = Sha1::new().chain_update(NAMESPACE_URL).chain_update(url);
    let mut id = hash.finalize();
    id[6] = id[6] & 0x0f | 0x50;
    id[8] = id[8] & 0x3f | 0x80;
    let hex = format!("{id:x}");
    let [a, b, c, d, e] = [0..8, 8..12, 12..16, 16..20, 20..32].map(|part| &hex[part]);
    format!("{a}-{b}-{c}-{d}-{e}")
}

/// The MiOS fastfetch config with the staged logo and the [theme.fastfetch] colours and padding. Each value must occur
/// exactly once.
fn fastfetch_config(
    text: &str,
    theme: &Value,
    logo: &str,
    what: &str,
) -> Result<String, SpecError> {
    let bad = |key: &str, why| Err(SpecError::new(format!("theme.fastfetch.{key}"), why));
    for key in ["logo_color", "keys_color", "title_color", "output_color"] {
        if !is("[a-z_]+", theme[key].text()) {
            return bad(key, "must be an ANSI colour name");
        }
    }
    let sides = ["top", "right", "left"].map(|side| (side, format!("logo_padding_{side}")));
    for (_, key) in &sides {
        if theme[key.as_str()].as_int().is_none_or(|size| size < 0) {
            return bad(key, "must be a non-negative integer");
        }
    }
    let sides = sides.map(|(side, key)| format!("\"{side}\": {}", theme[key.as_str()]));
    let color = |key: &str| theme[key].json().dumps(false, true);
    let mut text = text.to_owned();
    for (pattern, new) in [
        (
            r#"("logo"\s*:\s*\{[^{}]*?"source"\s*:\s*)"[^"]*""#,
            Json::Str(logo.into()).dumps(false, true),
        ),
        (
            r#"("color"\s*:\s*\{\s*"1"\s*:\s*)"[^"]*""#,
            color("logo_color"),
        ),
        (
            r#""padding"\s*:\s*\{[^{}]*\}"#,
            format!("\"padding\": {{ {} }}", sides.join(", ")),
        ),
        (r#"("keys"\s*:\s*)"[^"]*""#, color("keys_color")),
        (r#"("title"\s*:\s*)"[^"]*""#, color("title_color")),
        (r#"("output"\s*:\s*)"[^"]*""#, color("output_color")),
    ] {
        let mut count = 0;
        let found = Regex::new(pattern).map_err(|e| SpecError::new(what, e.to_string()))?;
        let made = found.replace_all(&text, |hit: &regex::Captures| {
            count += 1;
            format!("{}{new}", hit.get(1).map_or("", |kept| kept.as_str()))
        });
        text = made.into_owned();
        if count != 1 {
            let pattern = repr(pattern);
            let why = format!(
                "the MiOS fastfetch config has {count} matches for {pattern} (expected exactly one)"
            );
            return Err(SpecError::new(what, why));
        }
    }
    Ok(text)
}

/// The shell record and its registry rows. Every file is rendered here with its sha256; the binaries are resolved at
/// build time and only described.
pub fn render_shell(
    x: &Value,
    resolved: &Value,
    merged: &Value,
    root: &Path,
) -> Outcome<(Value, Vec<Value>)> {
    let sh = &x["shell"];
    let of = |name: &str| &resolved[format!("shell.{name}").as_str()];
    let key = |name: &str| full(&format!("shell.{name}"));
    let refuse = |key: String, why: &str| Err(SpecError::new(key, why).into());
    let refuse_if = |bad: bool, key: String, why: &str| {
        let refused = bad.then(|| SpecError::new(key, why));
        refused.map_or(Ok(()), Err)
    };
    let below = |table: &Value, table_name: &str, name: &str| {
        rel(
            table[name].text(),
            &key(&format!("{table_name}{name}")),
            false,
        )
    };

    let dest = &x["components"]["dest_dir"];
    let dest = rel(dest.text(), &full("components.dest_dir"), true)?;
    let shell_dir = format!("{dest}\\{}", below(sh, "", "dir")?);
    let bin_dir = format!("{dest}\\{}", below(sh, "", "bin_dir")?);
    let version = Regex::new(r"\d+\.\d+")?;
    let mut tools = Vec::new();
    for tool in SHELL_TOOLS {
        let (table, asset) = (&sh[tool], sh[tool]["asset"].text());
        let upstream = table["upstream"].text();
        refuse_if(
            !is(
                r"https://github\.com/[\w.-]+/[\w.-]+?(?:\.git)?/?",
                upstream,
            ),
            key(&format!("{tool}.upstream")),
            "must be a GitHub repository URL (releases + asset digest)",
        )?;
        let pinned = version.is_match(asset);
        refuse_if(
            table["channel"].text() != "latest" || pinned || asset.trim().is_empty(),
            key(tool),
            "channel must be 'latest' and asset a glob without a version (no pins)",
        )?;
        tools.push(dict! {"upstream" => upstream, "asset" => asset});
    }
    let exe = |tool: &str| {
        let exe = sh[tool]["exe"].text();
        let why = "must be a plain .exe file name";
        is(r"[A-Za-z0-9][\w.\-]*\.exe", exe)
            .then_some(exe)
            .ok_or_else(|| SpecError::new(key(&format!("{tool}.exe")), why))
    };
    let (prompt_exe, fastfetch_exe) = (exe("oh_my_posh")?, exe("fastfetch")?);
    let pwsh = &sh["pwsh"];
    let pwsh_dir = below(pwsh, "pwsh.", "install_dir")?;
    let property = |p: &Value| is(r"[A-Z][A-Z0-9_]*=[\w.\-]*", p.text());
    let properties = &pwsh["msi_properties"];
    refuse_if(
        !properties
            .as_list()
            .is_some_and(|rows| rows.iter().all(property)),
        key("pwsh.msi_properties"),
        "must be NAME=value MSI public properties",
    )?;
    let signer = pwsh["signer"].text();
    refuse_if(
        pwsh["install_at"].text() != "SetupComplete" || signer.trim().is_empty(),
        key("pwsh"),
        "install_at must be SetupComplete and signer a non-empty subject",
    )?;
    let fastfetch_dir = slashed(&format!("{bin_dir}\\fastfetch"));
    let install_dir = slashed(&pwsh_dir);
    for (tool, name, value) in [
        (0, "signer", Value::from(signer)),
        (0, "install_dir", install_dir.as_str().into()),
        (0, "msi_properties", properties.clone()),
        (0, "exe", format!("{install_dir}/pwsh.exe").into()),
        (
            1,
            "path",
            slashed(&format!("{bin_dir}\\{prompt_exe}")).into(),
        ),
        (2, "dest_dir", fastfetch_dir.as_str().into()),
        (2, "path", format!("{fastfetch_dir}/{fastfetch_exe}").into()),
    ] {
        if let Some(table) = tools[tool].as_dict_mut() {
            table.insert(name, value);
        }
    }
    let policy = sh["execution_policy"].text();
    if policy != EXECUTION_POLICY {
        let why = format!(
            "{}: MiOS sets {EXECUTION_POLICY} (never a machine-wide Bypass/Unrestricted)",
            repr(policy)
        );
        return refuse(key("execution_policy"), &why);
    }

    let fragment_path = below(sh, "", "wt_fragment")?;
    let lower = fragment_path.to_lowercase();
    let inside = lower.strip_prefix(&format!("{}\\", WT_FRAGMENTS.to_lowercase()));
    if !inside.is_some_and(|name| name.matches('\\').count() == 1 && name.ends_with(".json")) {
        let why =
            format!("must be {WT_FRAGMENTS}\\<app>\\<name>.json (a machine-wide WT fragment)");
        return refuse(key("wt_fragment"), &why);
    }
    // The scheme stands for the whole palette, so the spec coverage gate must see each of its colours as read.
    for color in palette_defaults().keys() {
        let _ = &merged["colors"][*color];
    }
    let scheme = wt::color_scheme(merged)?;
    let (padding, scrollbar) = wt::wt_edge(merged)?;
    let profile_name = of("profile_name_ref").to_string().trim().to_owned();
    let scheme_name = of("scheme_name_ref").to_string().trim().to_owned();
    refuse_if(
        profile_name.is_empty() || scheme["name"].as_str() != Some(&scheme_name),
        key("scheme_name_ref"),
        "the terminal profile/scheme names must be the [theme.terminal] ones",
    )?;
    let (look, font) = (of("look_ref"), of("font_ref"));
    refuse_if(
        look.as_dict().is_none() || font.as_dict().is_none(),
        key("look_ref"),
        "look_ref/font_ref must reference tables ([theme], [theme.font])",
    )?;
    let opacity = &look["opacity"];
    refuse_if(
        !opacity
            .as_int()
            .is_some_and(|share| (0..=100).contains(&share)),
        "theme.opacity".into(),
        "must be an integer 0..100",
    )?;
    let (acrylic, suppress) = (&look["acrylic"], &look["suppress_app_title"]);
    refuse_if(
        acrylic.as_bool().is_none() || suppress.as_bool().is_none(),
        "theme".into(),
        "acrylic and suppress_app_title must be booleans",
    )?;
    let cursor = look["cursor_shape"].text();
    if !CURSOR_SHAPES.contains(&cursor) {
        let why = format!("must be one of {}", CURSOR_SHAPES.join(", "));
        return refuse("theme.cursor_shape".into(), &why);
    }
    let (family, size) = (&font["family"], &font["size"]);
    let sized = match size {
        Value::Int(size) => *size > 0,
        Value::Float(size) => *size > 0.0,
        _ => false,
    };
    refuse_if(
        !family.truthy() || family.to_string().trim().is_empty() || !sized,
        key("font_ref"),
        "must reference [theme.font] with a family and a positive size",
    )?;
    // The same name always gives the same profile.
    let guid = url_uuid(&format!("mios:windows-terminal:{profile_name}"));
    let profile = dict! {
        "guid" => format!("{{{guid}}}"),
        "name" => &profile_name,
        "hidden" => false,
        "commandline" => format!("\"C:\\{pwsh_dir}\\pwsh.exe\" -NoLogo"),
        "startingDirectory" => "%USERPROFILE%",
        "colorScheme" => &scheme_name,
        "font" => dict! {"face" => family.to_string(), "size" => size},
        "opacity" => opacity,
        "useAcrylic" => acrylic,
        "cursorShape" => cursor,
        "padding" => padding,
        "scrollbarState" => scrollbar,
        "suppressApplicationTitle" => suppress,
    };
    let fragment = dict! {"profiles" => vec![profile], "schemes" => vec![scheme]};
    let rendered = |name: &str, path: &str, encoding: &str, text: String| {
        dict! {"name" => name, "path" => slashed(path), "encoding" => encoding, "text" => text}
    };
    let copied = |name: &str, file: &str, source: &str| {
        let path = slashed(&format!("{shell_dir}\\{file}"));
        dict! {"name" => name, "path" => path, "source" => source}
    };
    let fragment = fragment.json().pretty(2, true, true) + "\n";
    let fragment = rendered("wt_fragment", &fragment_path, "utf-8", fragment);

    let (prompt_key, config_key) = (key("prompt_config_ref"), key("fastfetch_config_ref"));
    let prompt = checked_relative(of("prompt_config_ref").text(), &prompt_key, true)?;
    let config = checked_relative(of("fastfetch_config_ref").text(), &config_key, false)?;
    checked_tree_file(root, &prompt, &prompt_key, false)?;
    let config = format!("usr/share/mios/{config}");
    let config = fs::read_to_string(checked_tree_file(root, &config, &config_key, false)?)
        .map_err(|e| format!("{config_key}: {e}"))?;
    let config = config.replace("\r\n", "\n").replace('\r', "\n");
    let logo = Regex::new(r#""logo"\s*:\s*\{[^{}]*?"source"\s*:\s*"(/usr/share/mios/[^"]+)""#)?;
    let Some(logo) = logo.captures(&config) else {
        return refuse(
            config_key,
            "the fastfetch config's logo source is not a /usr/share/mios file in the tree",
        );
    };
    let logo = checked_relative(&logo[1], &config_key, true)?;
    checked_tree_file(root, &logo, &config_key, false)?;
    let logo_name = logo.rsplit('/').next().unwrap_or(&logo);
    let theme = of("fastfetch_theme_ref");
    refuse_if(
        theme.as_dict().is_none(),
        key("fastfetch_theme_ref"),
        "must reference [theme.fastfetch]",
    )?;
    let logo_path = slashed(&format!("C:\\{shell_dir}\\{logo_name}"));
    let config = fastfetch_config(&config, theme, &logo_path, &config_key)?;

    let Some(table) = of("verbs_ref").as_dict() else {
        return refuse(key("verbs_ref"), "must reference the [verbs] table");
    };
    // The agent's tool verbs share the table; only the entries with a surface are `mios <verb>` ones.
    let listed = table
        .items()
        .filter(|(_, verb)| verb.get("surface").is_some());
    let mut verbs = Vec::new();
    let mut verb_lines = Vec::new();
    for (name, verb) in listed {
        let about = &verb["description"];
        let text = about.to_string();
        refuse_if(
            !is("[a-z][a-z0-9_-]*", name) || !about.truthy() || text.trim().is_empty(),
            format!("verbs.{name}"),
            "every verb needs a lower-case name and a description",
        )?;
        verb_lines.push(format!("    {} = {}", psq(name), psq(text.trim())));
        verbs.push(name.as_str());
    }
    refuse_if(
        verbs.is_empty(),
        key("verbs_ref"),
        "[verbs] has no `mios <verb>` entries (name = { description, surface })",
    )?;
    let missing: Vec<_> = LOCAL_VERBS
        .into_iter()
        .filter(|v| !verbs.contains(v))
        .collect();
    if !missing.is_empty() {
        let missing = Value::from(missing).repr();
        let why = format!("[verbs] lacks the verbs the image implements: {missing}");
        return refuse(key("verbs_ref"), &why);
    }
    let dirs = format!(
        "$MiOSShellDir = {}\n$MiOSBinDir = {}",
        psq(format!("C:\\{shell_dir}")),
        psq(format!("C:\\{bin_dir}"))
    );
    let prompt_line = format!("$MiOSPrompt = Join-Path $MiOSBinDir {}", psq(prompt_exe));
    let dash = format!(
        "        'dash' {{ & (Join-Path $MiOSBinDir {}) -c (Join-Path $MiOSShellDir 'fastfetch.jsonc') @Rest; return }}",
        psq(format!("fastfetch\\{fastfetch_exe}"))
    );
    let top = [
        PROFILE_TOP,
        &dirs,
        PROFILE_PATH,
        &prompt_line,
        PROFILE_PROMPT,
    ];
    let end = [PROFILE_MIOS, &dash, PROFILE_END];
    let lines = top.into_iter().flat_map(str::lines);
    let lines = lines.chain(verb_lines.iter().map(String::as_str));
    let script: String = lines
        .chain(end.into_iter().flat_map(str::lines))
        .flat_map(|line| [line, "\r\n"])
        .collect();
    let profile_path = format!("{shell_dir}\\profile.ps1");
    // Windows PowerShell 5.1 reads a script without a BOM as ANSI.
    const SCRIPT: &str = "utf-8-sig";
    let mut files = vec![
        fragment,
        copied("omp_config", "mios.omp.json", &prompt),
        copied("fastfetch_logo", logo_name, &logo),
        rendered(
            "fastfetch_config",
            &format!("{shell_dir}\\fastfetch.jsonc"),
            "utf-8",
            config,
        ),
        rendered("profile", &profile_path, SCRIPT, script),
    ];

    let hooks_key = key("all_users_profiles");
    let hooks = sh["all_users_profiles"].rows().iter();
    let hooks = hooks.map(|path| rel(path.text(), &hooks_key, false));
    let hooks = hooks.collect::<Result<Vec<_>, _>>()?;
    let mut wanted = [PS51_PROFILE, &format!("{pwsh_dir}\\profile.ps1")].map(str::to_lowercase);
    wanted.sort();
    let mut named: Vec<_> = hooks.iter().map(|path| path.to_lowercase()).collect();
    named.sort();
    if named != wanted {
        let why = format!(
            "must be the all-users profiles of Windows PowerShell 5.1 and PowerShell 7: {}",
            wanted.join(", ")
        );
        return refuse(hooks_key, &why);
    }
    for path in &hooks {
        let core = path.to_lowercase().starts_with(&pwsh_dir.to_lowercase());
        let text = format!(
            "# MiOS all-users profile hook (xbox-bm-39). Rendered by render_spec.py; re-render, never edit.\r\n\
             $MiOSProfile = {}\r\n\
             if (Test-Path -LiteralPath $MiOSProfile) {{ . $MiOSProfile }}\r\n",
            psq(format!("C:\\{profile_path}"))
        );
        let name = if core {
            "profile_hook:pwsh"
        } else {
            "profile_hook:powershell"
        };
        files.push(rendered(name, path, SCRIPT, text));
    }
    for file in &mut files {
        let data = shell_file_bytes(file, root)?;
        if let Some(file) = file.as_dict_mut() {
            file.insert("sha256", sha256_bytes(&data));
            file.insert("size", data.len() as i64);
        }
    }

    let registry = vec![dict! {
        "owner" => "shell.execution_policy",
        "hive" => "SOFTWARE",
        "key" => EXECUTION_POLICY_KEY,
        "name" => "ExecutionPolicy",
        "type" => "REG_SZ",
        "data" => policy,
    }];
    let record = dict! {
        "files" => files,
        "tools" => SHELL_TOOLS.iter().copied().zip(tools).collect::<Value>(),
        "verbs" => verbs,
        "local_verbs" => LOCAL_VERBS.to_vec(),
        "profile_name" => profile_name,
        "scheme_name" => scheme_name,
        "execution_policy" => policy,
        "shell_dir" => slashed(&shell_dir),
        "bin_dir" => slashed(&bin_dir),
    };
    Ok((record, registry))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::xbox::{base::resolve_ref, value::Trace};
    use std::sync::Arc;

    const CONFIG: &str = r#"{
  // the logo
  "logo": {
    "source": "/usr/share/mios/branding/m.txt",
    "color": { "1": "blue" },
    "padding": { "top": 1, "right": 0, "left": 0 }
  },
  "display": { "color": { "keys": "a", "title": "b", "output": "c" } }
}
"#;
    const SETTINGS: &str = r#"[theme]
opacity = 85
acrylic = true
suppress_app_title = false
cursor_shape = 'bar'
padding = '4, 2'
scrollbar_state = 'hidden'
[theme.terminal]
profile_name = " MiOS-Wïn "
scheme_name = 'MiOS'
[theme.font]
family = 'Mono'
size = 10.5
[theme.prompt]
omp_path = '/usr/share/mios/omp.json'
[theme.fastfetch]
logo_color = 'red'
keys_color = 'yellow'
title_color = 'white'
output_color = 'cyan'
logo_padding_top = 3
logo_padding_right = 2
logo_padding_left = 1
[branding]
fastfetch_config = 'fastfetch/config.jsonc'
[verbs]
dash = { description = "The operator's dashboard ", surface = 'cli' }
agent_tool = { description = 'not listed' }
help = { description = 'This list', surface = 'cli' }
build = { description = 'Build', surface = 'cli' }
[colors]
bg = '#112233'
fg = '#445566'
cursor = '#778899'
muted = '#aabbcc'
info = '#123123'
ansi_0_black = '#000000'
ansi_1_red = '#100000'
ansi_2_green = '#200000'
ansi_3_yellow = '#300000'
ansi_4_blue = '#400000'
ansi_5_magenta = '#500000'
ansi_6_cyan = '#600000'
ansi_7_white = '#700000'
ansi_8_bright_black = '#800000'
ansi_9_bright_red = '#900000'
ansi_10_bright_green = '#a00000'
ansi_11_bright_yellow = '#b00000'
ansi_12_bright_blue = '#c00000'
ansi_13_bright_magenta = '#d00000'
ansi_14_bright_cyan = '#e00000'
ansi_15_bright_white = '#f00000'
[windows.xbox.components]
dest_dir = 'C:\Program Files\MiOS'
[windows.xbox.shell]
dir = 'shell'
bin_dir = 'bin'
wt_fragment = 'ProgramData\Microsoft\Windows Terminal\Fragments\MiOS\mios.json'
all_users_profiles = ['Windows\System32\WindowsPowerShell\v1.0\profile.ps1', 'Program Files\PowerShell\7\profile.ps1']
profile_name_ref = 'theme.terminal.profile_name'
scheme_name_ref = 'theme.terminal.scheme_name'
look_ref = 'theme'
font_ref = 'theme.font'
prompt_config_ref = 'theme.prompt.omp_path'
fastfetch_config_ref = 'branding.fastfetch_config'
fastfetch_theme_ref = 'theme.fastfetch'
verbs_ref = 'verbs'
execution_policy = 'RemoteSigned'
[windows.xbox.shell.pwsh]
upstream = 'https://github.com/a/p.git'
channel = 'latest'
asset = 'P-*-win-x64.msi'
signer = 'Some Signer'
install_dir = 'Program Files\PowerShell\7'
msi_properties = ['ADD_PATH=1', 'USE_MU=']
install_at = 'SetupComplete'
[windows.xbox.shell.oh_my_posh]
upstream = 'https://github.com/a/posh/'
channel = 'latest'
asset = 'posh-amd64.exe'
exe = 'posh.exe'
[windows.xbox.shell.fastfetch]
upstream = 'https://github.com/a/fast'
channel = 'latest'
asset = 'fast-amd64.zip'
exe = 'fast.exe'
"#;

    fn tree() -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        for (path, text) in [
            ("omp.json", "{}\n"),
            ("branding/m.txt", "MiOS\n"),
            ("fastfetch/config.jsonc", CONFIG),
        ] {
            let path = dir.path().join("usr/share/mios").join(path);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, text).unwrap();
        }
        dir
    }
    /// SETTINGS with `old` replaced, rendered in `root`.
    fn render(root: &Path, old: &str, new: &str) -> Outcome<(Value, Vec<Value>)> {
        assert!(SETTINGS.contains(old), "{old}");
        let text = SETTINGS.replacen(old, new, 1);
        let trace = Arc::new(Trace::default());
        let merged = Value::from(text.parse::<toml::Value>().unwrap()).traced("", &trace);
        let x = merged.at("windows.xbox").unwrap();
        let refs = x["shell"].as_dict().unwrap().items();
        let refs = refs.filter(|(key, _)| key.ends_with("_ref"));
        let resolved = refs.map(|(key, target)| {
            let key = format!("shell.{key}");
            let value = resolve_ref(&merged, &key, target.text(), false).unwrap();
            (key, value)
        });
        let resolved = resolved.collect();
        let made = render_shell(x, &resolved, &merged, root)?;
        for key in ["colors.info", "theme.opacity", "verbs.help.description"] {
            assert!(trace.read().contains(key), "{key} is not seen as read");
        }
        Ok(made)
    }

    #[test]
    fn the_record_matches_the_python_one() {
        let dir = tree();
        let (mut record, registry) = render(dir.path(), "", "").unwrap();
        let files = record.as_dict_mut().unwrap().remove("files").unwrap();
        let columns = ["name", "path", "size", "sha256"];
        let rows = files.rows().iter();
        let rows: Vec<_> = rows
            .map(|file| columns.map(|name| file[name].to_string()).join("|"))
            .collect();
        let expected = [
            "wt_fragment|ProgramData/Microsoft/Windows Terminal/Fragments/MiOS/mios.json|1189|c26866b51b6b0ebc1f91fe59adfbf9e5ae99298ffde700ba033454d959ff2403",
            "omp_config|Program Files/MiOS/shell/mios.omp.json|3|ca3d163bab055381827226140568f3bef7eaac187cebd76878e0b63e9e442356",
            "fastfetch_logo|Program Files/MiOS/shell/m.txt|5|72c90fdd20f0f30752d9493c6beb8ce7a6565b85425dba5f0397d8849e05fc97",
            "fastfetch_config|Program Files/MiOS/shell/fastfetch.jsonc|249|71999b0f1e64b448874b957f43d5bb6ee4b5af8e16458d457caf2de753ca7914",
            "profile|Program Files/MiOS/shell/profile.ps1|1980|e5b813b5a5b676ae51cdfbd5579e83fbb309df967fee6e7da92ea97806e2f370",
            "profile_hook:powershell|Windows/System32/WindowsPowerShell/v1.0/profile.ps1|218|bfa41b839473c2383fd1394cd3cf89b9e36a25414b9cd5cc4549af488acea3d5",
            "profile_hook:pwsh|Program Files/PowerShell/7/profile.ps1|218|bfa41b839473c2383fd1394cd3cf89b9e36a25414b9cd5cc4549af488acea3d5",
        ];
        assert_eq!(rows, expected);
        assert_eq!(
            record.json().dumps(false, false),
            r#"{"tools": {"pwsh": {"upstream": "https://github.com/a/p.git", "asset": "P-*-win-x64.msi", "signer": "Some Signer", "install_dir": "Program Files/PowerShell/7", "msi_properties": ["ADD_PATH=1", "USE_MU="], "exe": "Program Files/PowerShell/7/pwsh.exe"}, "oh_my_posh": {"upstream": "https://github.com/a/posh/", "asset": "posh-amd64.exe", "path": "Program Files/MiOS/bin/posh.exe"}, "fastfetch": {"upstream": "https://github.com/a/fast", "asset": "fast-amd64.zip", "dest_dir": "Program Files/MiOS/bin/fastfetch", "path": "Program Files/MiOS/bin/fastfetch/fast.exe"}}, "verbs": ["dash", "help", "build"], "local_verbs": ["dash", "help"], "profile_name": "MiOS-Wïn", "scheme_name": "MiOS", "execution_policy": "RemoteSigned", "shell_dir": "Program Files/MiOS/shell", "bin_dir": "Program Files/MiOS/bin"}"#
        );
        let fragment = files.rows()[0]["text"].text();
        assert!(fragment.contains("{fac81b53-4eec-5313-acf1-bc8f09d38a19}"));
        assert_eq!(registry.len(), 1);
        assert_eq!(registry[0]["data"].text(), "RemoteSigned");
    }

    #[test]
    fn unsafe_or_drifted_settings_are_refused() {
        let dir = tree();
        let link = dir.path().join("usr/share/mios/out.json");
        std::os::unix::fs::symlink("/etc/hostname", link).unwrap();
        for (old, new, setting) in [
            (
                "//github.com/a/fast",
                "//example.invalid/a/fast",
                "fastfetch.upstream",
            ),
            ("fast-amd64", "fast-2.71.0", "fastfetch"),
            ("'posh.exe'", "'../posh.exe'", "oh_my_posh.exe"),
            ("'posh.exe'", "\"po\\u200dsh.exe\"", "oh_my_posh.exe"),
            ("USE_MU=", "USE_MU=1 /i other.msi", "pwsh.msi_properties"),
            (
                "['ADD_PATH=1', 'USE_MU=']",
                "'ADD_PATH=1'",
                "pwsh.msi_properties",
            ),
            ("'SetupComplete'", "'FirstLogon'", "pwsh"),
            ("'RemoteSigned'", "'Bypass'", "execution_policy"),
            ("Fragments\\MiOS", "Fragments", "wt_fragment"),
            (
                "PowerShell\\7\\profile",
                "PowerShell\\6\\profile",
                "all_users_profiles",
            ),
            ("dash = {", "dash2 = {", "verbs_ref"),
            ("/usr/share/mios/omp", "../../omp", "prompt_config_ref"),
            ("mios/omp.json", "mios/out.json", "prompt_config_ref"),
            ("fastfetch/config.jsonc", "omp.json", "fastfetch_config_ref"),
        ] {
            let error = render(dir.path(), old, new).unwrap_err().to_string();
            let expected = format!("windows.xbox.shell.{setting}: ");
            assert!(error.starts_with(&expected), "{setting}: {error}");
        }
        for (old, new, setting) in [
            ("opacity = 85", "opacity = 150", "theme.opacity"),
            ("'red'", "'#123456'", "theme.fastfetch.logo_color"),
            ("top = 3", "top = -1", "theme.fastfetch.logo_padding_top"),
            ("'This list'", "' '", "verbs.help"),
        ] {
            let error = render(dir.path(), old, new).unwrap_err().to_string();
            assert!(error.starts_with(&format!("{setting}: ")), "{error}");
        }
    }

    #[test]
    fn an_ambiguous_fastfetch_config_is_refused() {
        let dir = tree();
        let config = dir.path().join("usr/share/mios/fastfetch/config.jsonc");
        fs::write(config, format!("{CONFIG}{CONFIG}")).unwrap();
        let error = render(dir.path(), "", "").unwrap_err().to_string();
        assert!(error.contains("has 2 matches for"), "{error}");
    }
}
