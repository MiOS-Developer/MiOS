// AI-hint: The offline MiOS-Xbox gate: checks rendered setup inputs or a serviced install.wim against every spec item and the deny-lists, and reports named findings.
// AI-related: usr/libexec/mios/win/xbox/conform.py, tools/native/mios-install/src/xbox/observe.rs, tools/native/mios-install/src/xbox/image.rs, tools/native/mios-install/src/xbox/items.rs
use super::{
    base::{psq, sha256_file, tree, write_atomic},
    image::{
        collect_image, pick_index, ToolError, SCRIPT_REF_RE, SETUP_HOOK_RE, TS_ADMX, WINDOWSAPPS,
    },
    items::{
        canon_item_path, canon_value, gpu_inf_is_vendor_display, is_ts_policy_key, items_from_spec,
        load_spec, reg_deny_hits, spec_credential_warnings, spec_deny_findings, spec_policy,
        ts_policy_problem, value_equal, Finding, SpecError, START2_TARGET, TS_POLICIES,
        TS_POLICY_KEY, WEAK_CREDENTIALS,
    },
    observe::{collect_rendered, is_stage_script, Account, Observations, Refused, RID500_RE},
    value::{repr, Value},
};
use crate::dict;
use mios_runtime::{
    port::cu_base::{env, which},
    support::{quiet_pipe, run, Outcome},
};
use regex::Regex;
use std::{
    collections::{BTreeSet, HashSet},
    path::{Path, PathBuf},
    time::Duration,
};

pub const TOOLS: &[mios_runtime::Tool] = &[("conform.py", main)];

const REPORT_SCHEMA: &str = "mios-xbox-conform/1";
const GPU_STEP_TIMEOUT: Duration = Duration::from_secs(120);

fn lower(value: &Value) -> String {
    value.to_string().to_lowercase()
}

fn base_name(path: &str) -> &str {
    path.rsplit(['/', '\\']).next().unwrap_or_default()
}

fn digest(path: &Path) -> Outcome<String> {
    sha256_file(path).map_err(|e| format!("{}: {e}", path.display()).into())
}

/// `name` as a pattern, with `star` for each `*` in it.
fn glob(name: &str, star: &str) -> Outcome<Regex> {
    Ok(Regex::new(
        &regex::escape(&name.to_lowercase()).replace(r"\*", star),
    )?)
}

/// Records a finding: its id, detail and source.
type Add<'a> = &'a mut dyn FnMut(&str, String, &str);

/// The input that lands at `path`: the exact relative path, else the first one ending in it.
fn find_file<'a>(obs: &'a Observations, path: &str) -> Option<&'a Path> {
    let want = path.replace('\\', "/").to_lowercase();
    let want = want.trim_start_matches('/');
    let below = format!("/{want}");
    let exact = obs.files.iter().find(|file| file.0 == want);
    exact
        .or_else(|| obs.files.iter().find(|file| file.0.ends_with(&below)))
        .map(|file| file.1.as_path())
}

/// Whether an installer (a name or a glob) is anywhere in the inputs.
fn staged(obs: &Observations, name: &str) -> Outcome<bool> {
    let name = glob(base_name(name), ".*")?;
    let name = Regex::new(&format!("(?s)^{}$", name.as_str().replace(r"\?", ".")))?;
    let mut paths = obs.files.iter().map(|file| &file.0).chain(&obs.listing);
    Ok(paths.any(|path| name.is_match(path.rsplit('/').next().unwrap_or_default())))
}

fn mentioned(obs: &Observations, name: &str) -> Outcome<bool> {
    let name = glob(base_name(name), r"[\w.\-*%]*")?;
    let mut texts = obs.script_text.iter();
    Ok(texts.any(|(_, text)| name.is_match(&text.to_lowercase())))
}

/// The scripts Windows Setup runs as SYSTEM.
fn stage_texts(obs: &Observations) -> Vec<&str> {
    let texts = obs.script_text.iter().filter(|s| is_stage_script(&s.0));
    texts.map(|s| s.1.as_str()).collect()
}

/// The device a stage script gates `step` on; Some(None) when it runs the step without a gate, None when it has none.
fn stage_step<'a>(texts: &[&'a str], step: &str) -> Option<Option<&'a str>> {
    let gated = format!("Invoke-MiOSGuestStep '{step}' '");
    let ungated = format!("Invoke-MiOSStep '{step}' {{");
    texts.iter().find_map(|text| {
        let mut gates = text.split('\n').filter_map(|line| {
            let (device, rest) = line.strip_prefix(&gated)?.split_once('\'')?;
            (!device.is_empty() && rest.starts_with(" {")).then_some(device)
        });
        gates.next().map(Some).or_else(|| {
            text.split('\n')
                .any(|l| l.starts_with(&ungated))
                .then_some(None)
        })
    })
}

/// A guest-only step runs only behind the device gate its item names, and one the spec does not install is never
/// rendered. Without a stage script in the inputs there is nothing to judge.
fn guest_gate(item: &Value, obs: &Observations, step: &str) -> Option<Finding> {
    let texts = stage_texts(obs);
    if texts.is_empty() {
        return None;
    }
    let (id, device) = (&item["id"], &item["device"]);
    let got = stage_step(&texts, step);
    if item["install"] == Value::Bool(false) {
        let id = match step {
            "looking_glass_host" => "looking_glass.two-servers".into(),
            _ => format!("off-spec:{id}"),
        };
        let what = format!("SetupComplete installs {step} although the SSOT does not");
        return got.map(|_| Finding::new(id, what, ""));
    }
    let (id, what) = match got {
        None => (
            format!("missing:{id}.step"),
            format!("SetupComplete has no {step} step"),
        ),
        Some(None) => {
            let device = if device.truthy() {
                device.to_string()
            } else {
                "no device".into()
            };
            (
                format!("guest_tools.ungated:{id}"),
                format!("SetupComplete runs {step} without its device gate ({device}): bare metal records it failed instead of not applicable"),
            )
        }
        Some(Some(got)) if device.truthy() && got != device.text() => (
            format!("guest_tools.wrong-device:{id}"),
            format!("{step} is gated on {got}, the SSOT says {device}"),
        ),
        _ => return None,
    };
    Some(Finding::new(id, what, ""))
}

/// Whether a script runs as the signed-in user: an answer-file command line, or a file a FirstLogonCommand names.
fn user_context(source: &str, obs: &Observations) -> bool {
    let file = base_name(source.split('#').next().unwrap_or_default()).to_lowercase();
    source.ends_with("#CommandLine")
        || obs.first_logon_commands.iter().any(|(line, _)| {
            let mut named = SCRIPT_REF_RE.find_iter(line);
            named.any(|name| name.as_str().to_lowercase() == file)
        })
}

/// The GPU step must be able to read the guest spec the image ships, and get the spec's values from it. This runs the
/// tree's own script, never one taken from the image: `gpu.script` proves the shipped copy is the same.
fn gpu_spec(item: &Value, obs: &Observations, add: Add) -> Outcome<()> {
    const MISSING: &str = "missing:gpu.post_setup";
    const OFF_SPEC: &str = "off-spec:gpu.post_setup";
    let shipped = item["spec_path"].text();
    let Some(spec) = find_file(obs, shipped) else {
        let what = format!("the guest spec {shipped} the GPU step reads is not shipped");
        add(MISSING, what, "");
        return Ok(());
    };
    let script = tree().join(item["script"].text());
    if !script.is_file() {
        let what = format!(
            "the tree has no GPU step {} (windows.xbox.drivers.gpu_step)",
            item["script"]
        );
        add(MISSING, what, "");
        return Ok(());
    }
    let named = env("XBOX_PWSH").unwrap_or_else(|| "pwsh".into());
    let named = match std::path::absolute(&named) {
        Ok(path) if named.contains('/') => path.to_string_lossy().into_owned(),
        _ => named,
    };
    let pwsh = which(&named).ok_or_else(|| {
        let why =
            "pwsh is required to run Read-MiOSGpuSpec on the shipped guest spec (gpu.post_setup)";
        ToolError(why.into())
    })?;
    let command = format!(
        r"$ErrorActionPreference = 'Stop'
try {{
  . {} -LibraryOnly
  $r = Read-MiOSGpuSpec {}
  $ids = @($r.Gpu.vendors.PSObject.Properties | ForEach-Object {{ [string]$_.Value.vendor_id }})
  [pscustomobject]@{{ mode = [string]$r.Mode; task = [string]$r.Gpu.task_name; record = [string]$r.Gpu.record_path;
    vendor_ids = $ids }} | ConvertTo-Json -Compress
}} catch {{ [Console]::Error.WriteLine('ERROR: ' + $_.Exception.Message); exit 3 }}
",
        psq(script.display()),
        psq(spec.display())
    );
    let pwsh = pwsh.to_string_lossy();
    let argv = [
        "env",
        "NO_COLOR=1",
        "TERM=dumb",
        &pwsh,
        "-NoLogo",
        "-NoProfile",
        "-NonInteractive",
        "-Command",
        &command,
    ];
    let done = run(&argv, None, Some(GPU_STEP_TIMEOUT))?;
    if done.timed_out {
        return Err(ToolError("pwsh Read-MiOSGpuSpec timed out".into()).into());
    }
    let (stdout, stderr) = (
        String::from_utf8_lossy(&done.stdout),
        String::from_utf8_lossy(&done.stderr),
    );
    if done.code != 0 {
        let said = if stderr.is_empty() { &stdout } else { &stderr };
        let why = said.trim().lines().last().unwrap_or("no output");
        let why: String = why.chars().take(300).collect();
        let what = format!("Read-MiOSGpuSpec fails on the shipped guest spec: {why}");
        add(OFF_SPEC, what, shipped);
        return Ok(());
    }
    let got = Value::parse_json(stdout.trim().lines().last().unwrap_or("{}")).unwrap_or_default();
    if got.as_dict().is_none() {
        add(
            OFF_SPEC,
            "Read-MiOSGpuSpec returned no JSON object".into(),
            shipped,
        );
        return Ok(());
    }
    for key in ["mode", "task", "record"] {
        let (got, want) = (&got[key], &item[key]);
        if want.truthy() && lower(got) != lower(want) {
            let (got, want) = (got.repr(), want.repr());
            let what =
                format!("the shipped guest spec gives the GPU step {key} {got}, spec {want}");
            add(OFF_SPEC, what, shipped);
        }
    }
    let sorted = |ids: BTreeSet<String>| Value::from(Vec::from_iter(ids)).repr();
    // PowerShell writes a list of one as the bare value.
    let ids = match &got["vendor_ids"] {
        Value::List(ids) => &ids[..],
        one => std::slice::from_ref(one),
    };
    let ids = ids.iter().filter(|id| id.truthy());
    let ids = sorted(ids.map(|id| id.to_string().to_uppercase()).collect());
    let want = sorted(
        item["vendor_ids"]
            .rows()
            .iter()
            .map(Value::to_string)
            .collect(),
    );
    if item["vendor_ids"].truthy() && ids != want {
        let what = format!("the shipped guest spec gives vendor ids {ids}, spec {want}");
        add(OFF_SPEC, what, shipped);
    }
    Ok(())
}

/// A Remote Desktop Services policy value must be the one its named policy writes, by Microsoft's table and, for an
/// image, by that image's own TerminalServer.admx.
fn ts_policy(item: &Value, obs: &Observations, image: bool, add: Add) {
    let off_spec = format!("off-spec:{}.policy", item["id"]);
    let (policy, name, value) = (item["policy"].text(), item["name"].text(), &item["value"]);
    if let Some(why) = ts_policy_problem(policy, name, value) {
        add(&off_spec, why, "xbox-spec");
    }
    if !image || policy.is_empty() {
        return;
    }
    let Some(admx) = &obs.admx else {
        let what =
            format!("{TS_ADMX} is not in the image: the RDS policy names cannot be verified");
        return add("missing:policy-definitions", what, "");
    };
    let Some(known) = admx.get(policy) else {
        let what = format!("the image's TerminalServer.admx defines no policy {policy}");
        return add(&off_spec, what, TS_ADMX);
    };
    let key = canon_item_path("software", &known.key);
    let key = key.strip_prefix(r"software\").unwrap_or(&key);
    if known.value.to_lowercase() != name.to_lowercase()
        || key != canon_item_path("software", item["path"].text())
    {
        let (key, writes, path) = (&known.key, &known.value, &item["path"]);
        let what = format!(
            r"the image's TerminalServer.admx policy {policy} writes {key}\{writes}, not {path}\{name}"
        );
        return add(&off_spec, what, TS_ADMX);
    }
    let got = canon_value("dword", value).as_int();
    if got.is_none() || ![known.enabled, known.disabled].contains(&got) {
        let of = |number: Option<i64>| Value::from(number).repr();
        let (value, on, off) = (value.repr(), of(known.enabled), of(known.disabled));
        let what = format!("{name}={value} is neither the Enabled ({on}) nor the Disabled ({off}) value of {policy}");
        add(&off_spec, what, TS_ADMX);
    }
}

fn reg_item(item: &Value, obs: &Observations, image: bool, add: Add) {
    let (id, name) = (&item["id"], item["name"].text());
    let (scope, path) = (item["scope"].text(), item["path"].text());
    let key = canon_item_path(scope, path);
    let at = |scope: &str, name: &str| {
        let hits = obs.reg.iter();
        let hits = hits.filter(|o| o.name == name && o.path == key && o.scope == scope);
        hits.collect::<Vec<_>>()
    };
    let seen = at(scope, &name.to_lowercase());
    let off_spec = format!("off-spec:{id}");
    if item["absent"].truthy() {
        for o in seen {
            add(&off_spec, format!("{name} must be absent"), &o.source);
        }
    } else {
        let service = key.strip_prefix(r"currentcontrolset\services\");
        let service = service.filter(|s| !s.is_empty() && !s.contains('\\'));
        match (seen.first(), service) {
            (None, _) => add(
                &format!("missing:{id}"),
                format!("{name} under {path} is never set"),
                "",
            ),
            (Some(first), Some(service))
                if image
                    && !id.text().starts_with("debloat.")
                    && at("system", "imagepath").is_empty() =>
            {
                let what = format!(
                    r"Services\{service} carries {name} but no ImagePath: the service is not registered in the image (orphan key)"
                );
                add(&format!("{off_spec}.orphan-service"), what, &first.source);
            }
            _ => {}
        }
        let field = &item["kv_field"];
        for o in seen.into_iter().filter(|o| !value_equal(item, &o.value)) {
            let want = &item["value"];
            let want = if field.truthy() {
                repr(&format!("{field}={want}"))
            } else {
                want.repr()
            };
            let got = canon_value(&o.vtype, &o.value).repr();
            add(&off_spec, format!("{name}={got}, spec {want}"), &o.source);
        }
    }
    if item["policy"].truthy() || is_ts_policy_key(scope, path) {
        ts_policy(item, obs, image, add);
    }
}

fn file_item(item: &Value, obs: &Observations, add: Add) -> Outcome<()> {
    let (id, path) = (&item["id"], item["path"].text());
    match find_file(obs, path) {
        None => add(&format!("missing:{id}"), format!("{path} not present"), ""),
        Some(file) if item["sha256"].truthy() && digest(file)? != lower(&item["sha256"]) => {
            let what = format!("{path} sha256 differs from the spec source");
            add(&format!("off-spec:{id}"), what, "");
        }
        Some(_) => {}
    }
    if item["kind"].text() != "component" {
        return Ok(());
    }
    let (task, service) = (item["task"].text(), item["service"].text());
    if !task.is_empty()
        && !obs.tasks.contains(&base_name(task).to_lowercase())
        && !mentioned(obs, path)?
    {
        let what = format!("scheduled task {task} is never registered");
        add(&format!("missing:{id}.task"), what, "");
    }
    let name = service.to_lowercase();
    let key = format!(r"currentcontrolset\services\{name}");
    if !name.is_empty()
        && !obs.services.contains(&name)
        && !obs.reg.iter().any(|o| o.scope == "system" && o.path == key)
    {
        let what = format!("service {service} is never created");
        add(&format!("missing:{id}.service"), what, "");
    }
    Ok(())
}

/// The image's build family must have a captured Start layout, and the Default profile must hold that one.
fn build_family(item: &Value, obs: &Observations, add: Add) -> Outcome<()> {
    let families: Vec<(&str, &Value)> = match (&item["families"], &item["family"]) {
        (Value::Dict(families), _) if !families.is_empty() => families
            .items()
            .map(|(name, family)| (name.as_str(), family))
            .collect(),
        (_, Value::List(names)) => names
            .iter()
            .map(|name| (name.text(), &Value::Null))
            .collect(),
        (_, name) => vec![(name.text(), &Value::Null)],
    };
    let (branch, build) = (
        obs.branch.as_deref(),
        obs.build.as_deref().unwrap_or_default(),
    );
    let found = families.iter().find(|(name, _)| match branch {
        Some(branch) => name.to_lowercase() == branch.to_lowercase(),
        None => build.starts_with(name),
    });
    let Some((name, family)) = found else {
        let mut known: Vec<_> = families.iter().map(|family| family.0).collect();
        known.sort_unstable();
        let known = known.join(", ");
        let from = item
            .get("family_source")
            .map_or("build".into(), Value::to_string);
        let got = branch.filter(|branch| !branch.is_empty()).unwrap_or(build);
        let what = format!("image {from} {got} has no Start layout assets (families: {known})");
        add("start.family-mismatch", what, "");
        return Ok(());
    };
    let want = &family["start2_sha256"];
    if !want.truthy() {
        let what = "start2.bin of this family is not captured";
        add(
            &format!("missing:start.layout_assets.{name}"),
            what.into(),
            "",
        );
        return Ok(());
    }
    let target = item["start2_target"].as_str().unwrap_or(START2_TARGET);
    match find_file(obs, target) {
        None => add(
            "missing:start.start2_bin",
            "Default profile start2.bin not staged".into(),
            "",
        ),
        Some(file) if digest(file)? != want.text() => {
            let what = format!("staged start2.bin is not the {name} asset");
            add("off-spec:start.start2_bin", what, "");
        }
        Some(_) => {}
    }
    Ok(())
}

/// The theme every new profile gets is the answer file's Themes element; without it that is the stock one.
fn theme(item: &Value, obs: &Observations, add: Add) {
    let id = &item["id"];
    let themes = obs.themes.iter();
    let mut themes = themes
        .filter(|t| ["specialize", "oobeSystem"].contains(&t["pass"].text()))
        .peekable();
    if themes.peek().is_none() {
        let what =
            "the answer file sets no Themes element: new profiles get the stock Windows theme";
        add(&format!("missing:{id}"), what.into(), "");
    }
    let light = item["uwp_apps_use_light_theme"].truthy();
    let want = [
        ("ThemeName", item["name"].to_string()),
        ("DesktopBackground", lower(&item["background"])),
        ("WindowColor", lower(&item["window_color"])),
        ("UWPAppsUseLightTheme", light.to_string()),
    ];
    for theme in themes {
        for (field, want) in &want {
            let got = &theme[*field];
            let same = if *field == "ThemeName" {
                got.text() == want
            } else {
                lower(got) == *want
            };
            if !same {
                let what = format!("Themes/{field}={}, spec {}", got.repr(), repr(want));
                add(
                    &format!("off-spec:{id}.{field}"),
                    what,
                    theme["source"].text(),
                );
            }
        }
    }
}

fn groups(account: &Account) -> BTreeSet<String> {
    let groups = account
        .group
        .split([';', ','])
        .map(|g| g.trim().to_lowercase());
    groups.filter(|group| !group.is_empty()).collect()
}

fn user(item: &Value, obs: &Observations, add: Add) {
    let (id, name) = (&item["id"], lower(&item["name"]));
    let want = lower(&item["password_sha256"]);
    let wrong = format!("users.password:{id}");
    let created = obs.answer_users.iter();
    let created: Vec<_> = created.filter(|u| u.name.to_lowercase() == name).collect();
    let signed_in = obs.autologon.as_ref();
    let own = signed_in.filter(|a| a.name.to_lowercase() == name);
    if created.is_empty() && own.is_none() {
        let what = "spec account is not created by the answer file";
        add(&format!("users.missing:{id}"), what.into(), "");
    }
    for account in &created {
        if account.empty {
            add(
                "users.empty-credential",
                format!("{id} has an empty password"),
                &account.source,
            );
        } else if account.sha256 != want {
            let what = "answer-file password does not equal the SSOT value";
            add(&wrong, what.into(), &account.source);
        }
    }
    let allowed: BTreeSet<_> = item["groups"].rows().iter().map(lower).collect();
    if !allowed.is_empty() {
        for account in &created {
            let extra: Vec<_> = groups(account).difference(&allowed).cloned().collect();
            if !extra.is_empty() {
                let extra = extra.join(", ");
                let what = format!("answer-file group(s) {extra} not in the spec groups of {id}");
                add(&format!("off-spec:users.group:{id}"), what, &account.source);
            }
        }
    }
    if !item["autologon"].truthy() {
        return;
    }
    if !allowed.is_empty() && !allowed.contains("administrators") {
        let by_file = created
            .iter()
            .filter(|u| groups(u).contains("administrators"));
        let by_script = obs.group_adds.iter().filter(|(group, member, _)| {
            group == "administrators" && member.rsplit('\\').next() == Some(&name)
        });
        for source in by_file
            .map(|u| &u.source)
            .chain(by_script.map(|add| &add.2))
        {
            let what = format!("the AutoLogon account {id} is made an Administrator; the spec keeps it a standard user (operator decision F2)");
            add("users.autologon-admin", what, source);
        }
    }
    match (signed_in.filter(|a| a.enabled), own) {
        (None, _) => add(
            "users.autologon",
            format!("no enabled AutoLogon for {id}"),
            "",
        ),
        (Some(other), None) => {
            let what = format!("AutoLogon signs in a different account than {id}");
            add("users.autologon", what, &other.source);
        }
        (_, Some(own)) => {
            if own.empty || own.sha256 != want {
                let what = "AutoLogon password does not equal the SSOT value";
                add(&wrong, what.into(), &own.source);
            }
            if item["persistent"].truthy() && !own.persistent {
                let what = "AutoLogon has a finite LogonCount";
                add("users.autologon-persistent", what.into(), &own.source);
            }
        }
    }
}

/// Check one item. The text returned is why these inputs cannot judge it.
fn check(
    item: &Value,
    obs: &Observations,
    image: bool,
    found: &mut Vec<Finding>,
) -> Outcome<Option<&'static str>> {
    const NO_ANSWER: Option<&str> = Some("no answer file in these inputs");
    let (id, name) = (&item["id"], &item["name"]);
    let (missing, off_spec) = (format!("missing:{id}"), format!("off-spec:{id}"));
    let mut add = |id: &str, what: String, source: &str| found.push(Finding::new(id, what, source));
    match item["kind"].text() {
        "reg" => reg_item(item, obs, image, &mut add),
        "feature" => {
            let want = item["state"].text();
            if want == "conditional" {
                return Ok(Some(
                    "conditional on nested virtualization; verified in-guest",
                ));
            }
            let states = obs
                .features
                .get(&lower(name))
                .map_or(&[][..], Vec::as_slice);
            if want == "enabled" && !states.iter().any(|state| state.0 == want) {
                add(
                    &missing,
                    format!("optional feature {name} is not enabled"),
                    "",
                );
            }
            for (state, source) in states.iter().filter(|state| state.0 != want) {
                add(
                    &off_spec,
                    format!("optional feature {name} {state}, spec {want}"),
                    source,
                );
            }
        }
        "capability" => {
            let proof = item["proof"].text();
            let added = || {
                let name = lower(name);
                obs.capabilities
                    .iter()
                    .any(|added| added.starts_with(&name))
            };
            if image && !proof.is_empty() {
                // Added offline: its own file must be in the image, not merely named by a script.
                if find_file(obs, proof).is_none() {
                    let what = format!("capability {name} is not baked: {proof} not in the image");
                    add(&format!("{missing}.offline"), what, "");
                }
            } else if image && obs.script_text.is_empty() {
                return Ok(Some("capabilities are verified in-guest"));
            } else if !added() {
                add(&missing, format!("capability {name} is never added"), "");
            }
        }
        "driver" => {
            if !obs.driver_bases.contains(&lower(&item["inf"])) {
                add(
                    &missing,
                    format!("driver {}.inf not in the driver set", item["inf"]),
                    "",
                );
            }
        }
        "looking_glass" => {
            let (texts, task) = (stage_texts(obs), &item["task"]);
            let switch = format!("-MirrorTask '{task}'");
            found.extend(guest_gate(item, obs, "looking_glass_idd"));
            if !texts.is_empty() && !texts.iter().any(|text| text.contains(&switch)) {
                let what =
                    format!("the IDD step does not register the display mirror task at {task}");
                found.push(Finding::new("looking_glass.mirror-task-path", what, ""));
            }
        }
        "guest_tool" => {
            let (gate, installer) = (guest_gate(item, obs, name.text()), item["installer"].text());
            let gated = gate.is_none();
            found.extend(gate);
            // One that is staged but never installed has only its gate to check.
            if item["install"] == Value::Bool(false) {
            } else if installer.is_empty() {
                if gated {
                    return Ok(Some("service-only guest tool; verified in-guest"));
                }
            } else if !staged(obs, installer)? {
                let what = format!("installer {installer} not staged");
                found.push(Finding::new(missing, what, ""));
            } else if !image && !mentioned(obs, installer)? {
                let what = format!("installer {installer} is staged but no setup script runs it");
                found.push(Finding::new(missing, what, ""));
            }
        }
        // Setup installs it, so only the guest holds the file; the inputs must stage the installer and run it.
        "component" if item["installed_by"].truthy() => {
            let (texts, installer) = (stage_texts(obs), item["installed_by"].text());
            let run = glob(installer, r"[\w.\-]*")?;
            if !staged(obs, installer)? {
                add(&missing, format!("installer {installer} not staged"), "");
            } else if !texts.is_empty() && !texts.iter().any(|t| run.is_match(&t.to_lowercase())) {
                let what =
                    format!("installer {installer} is staged but the SYSTEM stage never runs it");
                add(&missing, what, "");
            }
        }
        "component" | "file_hash" => file_item(item, obs, &mut add)?,
        "build_family" => {
            if obs.branch.is_none() && obs.build.is_none() {
                return Ok(Some("no image build/branch in these inputs"));
            }
            build_family(item, obs, &mut add)?;
        }
        "theme" | "user" | "computer_name" if !obs.answer_seen => return Ok(NO_ANSWER),
        "theme" => theme(item, obs, &mut add),
        "user" => user(item, obs, &mut add),
        "rid500" => {
            let hits = obs.script_text.iter().filter(|s| RID500_RE.is_match(&s.1));
            let hits: Vec<_> = hits.map(|s| s.0.as_str()).collect();
            if hits.is_empty() {
                let what = "no setup step disables the built-in Administrator (RID 500)";
                add(&missing, what.into(), "");
            } else if hits.iter().all(|source| user_context(source, obs)) {
                let what = "RID 500 is disabled only by a FirstLogonCommand (runs as the logged-on user; a standard user under UAC needs admin consent): it must be a SYSTEM step";
                add("users.rid500-not-system", what.into(), hits[0]);
            }
        }
        "computer_name" => {
            let want = &item["value"];
            if obs.computer_names.is_empty() {
                add(&missing, "answer file sets no ComputerName".into(), "");
            }
            for (name, source) in &obs.computer_names {
                if name.to_lowercase() != lower(want) {
                    let what = format!("ComputerName {}, spec {}", repr(name), want.repr());
                    add(&off_spec, what, source);
                }
            }
        }
        "gpu_step" if !item["spec_path"].truthy() => {
            return Ok(Some("verified in-guest by probe.py"));
        }
        "gpu_step" => gpu_spec(item, obs, &mut add)?,
        "appx" if !item["inbox"].truthy() => return Ok(Some("verified in-guest by probe.py")),
        "appx" if !image => {
            return Ok(Some(
                "integrated offline: verified by the image gate and probe.py",
            ));
        }
        "appx" => match obs
            .provisioned_apps
            .as_ref()
            .filter(|apps| !apps.is_empty())
        {
            None => add(
                &missing,
                format!("no provisioned app under {WINDOWSAPPS} in the image"),
                "",
            ),
            Some(apps) if !apps.contains(&lower(&item["pfn"])) => {
                let what = format!("inbox app {} is not provisioned in the image", item["pfn"]);
                add(&missing, what, "");
            }
            Some(_) => {}
        },
        _ => {}
    }
    Ok(None)
}

/// What no input may hold, whatever the items say.
fn denied(items: &[Value], obs: &Observations, image: bool, gpu: &Regex, found: &mut Vec<Finding>) {
    let mut add = |id: &str, what: String, source: &str| found.push(Finding::new(id, what, source));
    // An image's own ADMX is the complete list of policy values; without one, Microsoft's table and the spec's own.
    let policy_values: HashSet<String> = match &obs.admx {
        // A policy that only lists elements names no value: it must not allow the key's default one.
        Some(admx) if image => {
            let values = admx.values().map(|policy| policy.value.to_lowercase());
            values.filter(|value| !value.is_empty()).collect()
        }
        _ => {
            let own = items.iter().filter(|item| {
                item["kind"].text() == "reg"
                    && is_ts_policy_key(item["scope"].text(), item["path"].text())
            });
            let known = TS_POLICIES.iter().map(|policy| policy.1.to_lowercase());
            known.chain(own.map(|item| lower(&item["name"]))).collect()
        }
    };
    let policy_key = TS_POLICY_KEY.to_lowercase();
    for o in &obs.reg {
        for rule in reg_deny_hits(o.scope, &o.name, &o.vtype, &o.value) {
            add(
                rule,
                format!("legacy value {}={}", o.name, o.value.repr()),
                &o.source,
            );
        }
        if o.scope == "software" && o.path == policy_key && !policy_values.contains(&o.name) {
            let what = format!("{} under {TS_POLICY_KEY} is no TerminalServer.admx policy value (Windows ignores it; the intended redirection policy is not set)", o.name);
            add("deny.unknown-ts-policy-value", what, &o.source);
        }
        if (o.scope, &*o.path, &*o.name) == ("system", "setup", "cmdline")
            && SETUP_HOOK_RE.is_match(&o.value.to_string())
        {
            let what = r"Setup\CmdLine replaces Windows Setup's first-boot command (oobe\windeploy.exe) with a script hook";
            add("deny.setup-cmdline-hook", what.into(), &o.source);
        }
    }
    let signed_in = obs.autologon.as_ref().map(|a| a.name.to_lowercase());
    if let Some((_, source)) = obs.first_logon_commands.first() {
        let mut users = obs.answer_users.iter();
        let account = users.find(|u| Some(u.name.to_lowercase()) == signed_in);
        if account.is_some_and(|account| account.group.to_lowercase() != "administrators") {
            let what = "FirstLogonCommands run as the AutoLogon account, a standard user: under UAC they need administrator consent and do not run on Cancel (privileged work belongs in SetupComplete / a SYSTEM task)";
            add("users.firstlogon-standard-user", what.into(), source);
        }
    }
    let mut read = HashSet::new();
    for (key, text) in &obs.infs {
        let (base, at) = key.split_once('|').unwrap_or((key, ""));
        read.insert(base);
        if gpu_inf_is_vendor_display(base, Some(text), gpu) {
            let what = format!("GPU vendor display driver {base}.inf in the driver set");
            add("drivers.gpu-vendor", what, at);
        }
    }
    for base in obs
        .driver_bases
        .iter()
        .filter(|base| !read.contains(base.as_str()))
    {
        if gpu_inf_is_vendor_display(base, None, gpu) {
            let what = format!("GPU vendor display driver {base}.inf in the driver store");
            add("drivers.gpu-vendor", what, "");
        }
    }
    let users = items.iter().filter(|item| item["kind"].text() == "user");
    let hashes: HashSet<_> = users
        .clone()
        .map(|u| lower(&u["password_sha256"]))
        .collect();
    for account in obs.answer_users.iter().chain(&obs.autologon) {
        let source = &account.source;
        if account.empty {
            let what = "answer file carries an empty password";
            add("users.empty-credential", what.into(), source);
        } else if WEAK_CREDENTIALS.contains(&&*account.sha256) {
            for rule in ["deny.known-default-password", "deny.literal-credential"] {
                add(
                    rule,
                    "answer file carries a known default credential".into(),
                    source,
                );
            }
        } else if !hashes.is_empty() && !hashes.contains(&account.sha256) {
            let what = "answer-file credential is not an SSOT value";
            add("users.credential-not-from-ssot", what.into(), source);
        }
    }
    let service = users
        .map(|u| &u["service_account"])
        .filter(|name| name.truthy());
    let mut service = service.map(lower).chain(["administrator".into()]);
    if let Some(account) = &obs.autologon {
        if service.any(|name| Some(name) == signed_in) {
            let what = "AutoLogon signs in the service account / built-in Administrator (operator decision: never)";
            add(
                "users.autologon-service-account",
                what.into(),
                &account.source,
            );
        }
    }
    for (hash, context, source) in &obs.credentials {
        let weak = WEAK_CREDENTIALS.contains(&hash.as_str());
        if weak {
            let what = format!("known default credential literal ({context})");
            add("deny.known-default-password", what, source);
        }
        if weak || !hashes.contains(hash) {
            let what = format!("credential literal not resolved from the SSOT ({context})");
            add("deny.literal-credential", what, source);
        }
    }
}

/// One result row per item, and every finding once per source.
pub(super) fn evaluate(
    items: &[Value],
    obs: &Observations,
    image: bool,
    gpu: &Regex,
) -> Outcome<(Vec<Value>, Vec<Finding>)> {
    let mut found = spec_deny_findings(items);
    found.extend_from_slice(&obs.findings);
    let mut results = Vec::new();
    for item in items {
        let before = found.len();
        let skipped = check(item, obs, image, &mut found)?;
        let ids: Vec<_> = found[before..].iter().map(|f| f.id.as_str()).collect();
        let (status, detail) = match skipped {
            Some(why) => ("skipped", why.to_owned()),
            None if ids.is_empty() => ("pass", String::new()),
            None => ("fail", ids.join("; ")),
        };
        results.push(dict! {"id" => &item["id"], "kind" => &item["kind"], "status" => status, "detail" => detail});
    }
    denied(items, obs, image, gpu, &mut found);
    let mut seen = HashSet::new();
    found.retain(|f| seen.insert((f.id.clone(), f.source.clone())));
    Ok((results, found))
}

/// Print the findings and write the report; the exit code is 0 when there are none.
fn report(
    mode: &str,
    results: Vec<Value>,
    found: &[Finding],
    warnings: &[Finding],
    path: Option<&Path>,
) -> Outcome<i32> {
    let count = |status: &str| {
        results
            .iter()
            .filter(|r| r["status"].text() == status)
            .count()
    };
    let (passed, failed, skipped) = (count("pass"), count("fail"), count("skipped"));
    if let Some(path) = path {
        let rows = |rows: &[Finding]| Value::List(rows.iter().map(Finding::as_dict).collect());
        let report = dict! {
            "schema" => REPORT_SCHEMA, "mode" => mode, "ok" => found.is_empty(),
            "items" => results, "findings" => rows(found), "warnings" => rows(warnings),
        };
        write_atomic(path, &report.json().pretty(2, false, true))
            .map_err(|e| format!("{}: {e}", path.display()))?;
    }
    for finding in found {
        println!("FINDING {finding}");
    }
    for warning in warnings {
        println!("WARNING {warning}");
    }
    let verdict = if found.is_empty() {
        "CONFORMING"
    } else {
        "NON-CONFORMING"
    };
    println!("conform[{mode}]: {passed} pass, {failed} fail, {skipped} skipped, {} findings -> {verdict}", found.len());
    Ok(i32::from(!found.is_empty()))
}

/// Gate the files and folders a build renders. `root` holds the component sources. 0 conforms, 1 does not.
pub fn run_rendered(
    spec: &str,
    inputs: &[impl AsRef<Path>],
    report_path: Option<&Path>,
    root: &Path,
) -> Outcome<i32> {
    let doc = load_spec(spec)?;
    let (items, gpu) = (items_from_spec(&doc, Some(root))?, spec_policy(&doc)?);
    let mut obs = collect_rendered(inputs)?;
    if !obs.answer_seen {
        let what = "no unattend answer file among the rendered inputs";
        obs.findings.push(Finding::new("answer.missing", what, ""));
    }
    let (results, found) = evaluate(&items, &obs, false, &gpu)?;
    let warnings = spec_credential_warnings(&items);
    report("rendered", results, &found, &warnings, report_path)
}

/// Gate one image of an install.wim or .esd; index 0 is the image of the spec's edition. What the gate extracts is
/// left in `workdir`, or removed when none is named.
pub fn run_image(
    spec: &str,
    wim: &str,
    mut index: i64,
    answer: Option<&Path>,
    workdir: Option<&Path>,
    report_path: Option<&Path>,
    root: &Path,
) -> Outcome<i32> {
    let doc = load_spec(spec)?;
    let (items, gpu) = (items_from_spec(&doc, Some(root))?, spec_policy(&doc)?);
    if index == 0 {
        let edition = doc.at("spec.source.edition").filter(|e| e.truthy());
        let edition = edition.ok_or_else(|| {
            let why = "no --index and no windows.xbox.source.edition in the spec";
            SpecError(why.into())
        })?;
        index = pick_index(wim, &edition.to_string())?;
    }
    let roots = doc["spec"]["gate"]["staging_roots"].rows().iter();
    let roots: Vec<_> = roots
        .map(|root| format!("/{}", root.text().trim_matches('/')))
        .collect();
    let (results, found) = {
        let own = || {
            tempfile::Builder::new()
                .prefix("mios-xbox-conform.")
                .tempdir()
        };
        let own = workdir.is_none().then(own).transpose()?;
        let workdir = workdir
            .or(own.as_ref().map(|dir| dir.path()))
            .unwrap_or(Path::new("."));
        let obs = collect_image(wim, index, &items, workdir, answer, &roots)?;
        evaluate(&items, &obs, true, &gpu)?
    };
    let warnings = spec_credential_warnings(&items);
    report("image", results, &found, &warnings, report_path)
}

// ---- command line ----

const USAGE: &str = "usage: conform.py [-h] [--root ROOT] rendered --spec SPEC --input INPUT [--input INPUT ...] [--report REPORT]
       conform.py [-h] [--root ROOT] image --spec SPEC --wim WIM [--index INDEX] [--answer ANSWER] [--workdir WORKDIR] [--report REPORT]";
const HELP: &str = "MiOS-Xbox offline conformance gate: 0 conforms, 1 has findings, 2 is a usage, spec or tool error

  --root ROOT        MiOS tree with component sources / Start assets
  --spec SPEC        rendered xbox-spec.json
  --input INPUT      dir or file (repeatable)
  --wim WIM          install.wim or install.esd
  --index INDEX      image index (default: the one whose Edition ID is spec source.edition)
  --answer ANSWER    the answer file shipped beside the image (ISO root)
  --workdir WORKDIR  extraction dir on disk (default: a private temp dir, removed after)
  --report REPORT    write the result as JSON";
const OPTIONS: &[(&str, &[&str])] = &[
    ("", &["--root"]),
    ("rendered", &["--spec", "--input", "--report"]),
    (
        "image",
        &[
            "--spec",
            "--wim",
            "--index",
            "--answer",
            "--workdir",
            "--report",
        ],
    ),
];

fn main(args: &[String]) -> i32 {
    quiet_pipe();
    if args.iter().any(|arg| arg == "-h" || arg == "--help") {
        println!("{USAGE}\n\n{HELP}");
        return 0;
    }
    let usage = |why: String| {
        eprintln!("{USAGE}\nconform.py: error: {why}");
        2
    };
    let (mut mode, mut given) = (&OPTIONS[0], Vec::new());
    let mut rest = args.iter();
    while let Some(arg) = rest.next() {
        let named = OPTIONS[1..].iter().find(|known| known.0 == arg);
        if let Some(named) = named.filter(|_| mode.0.is_empty()) {
            mode = named;
            continue;
        }
        let (name, value) = match arg.split_once('=') {
            Some((name, value)) if name.starts_with("--") => (name, Some(value)),
            _ => (arg.as_str(), None),
        };
        if !mode.1.contains(&name) {
            return usage(format!("unrecognized argument: {arg}"));
        }
        // An option is not a value: `--report --spec` must not name a file.
        let mut next = || rest.next().filter(|next| !next.starts_with('-'));
        let Some(value) = value.or_else(|| next().map(String::as_str)) else {
            return usage(format!("argument {name}: expected one argument"));
        };
        given.push((name, value));
    }
    let last = |name: &str| {
        given
            .iter()
            .rev()
            .find(|row| row.0 == name)
            .map(|row| row.1)
    };
    let needed: &[&str] = match mode.0 {
        "" => return usage("a command is required: rendered or image".into()),
        "rendered" => &["--spec", "--input"],
        _ => &["--spec", "--wim"],
    };
    let missing: Vec<_> = needed
        .iter()
        .copied()
        .filter(|name| last(name).is_none())
        .collect();
    if !missing.is_empty() {
        let missing = missing.join(", ");
        return usage(format!("the following arguments are required: {missing}"));
    }
    let index = last("--index").unwrap_or("0");
    let Ok(index) = index.parse() else {
        return usage(format!(
            "argument --index: invalid int value: {}",
            repr(index)
        ));
    };
    let path = |name: &str| last(name).filter(|path| !path.is_empty()).map(Path::new);
    let spec = last("--spec").unwrap_or_default();
    let root = last("--root").map_or_else(tree, PathBuf::from);
    let done = if mode.0 == "rendered" {
        let inputs = given
            .iter()
            .filter(|row| row.0 == "--input")
            .map(|row| row.1);
        run_rendered(spec, &Vec::from_iter(inputs), path("--report"), &root)
    } else {
        let wim = last("--wim").unwrap_or_default();
        run_image(
            spec,
            wim,
            index,
            path("--answer"),
            path("--workdir"),
            path("--report"),
            &root,
        )
    };
    done.unwrap_or_else(|e| {
        if e.is::<Refused>() {
            eprintln!("{e}");
            return 1;
        }
        let what = if e.is::<SpecError>() {
            "spec error: "
        } else if e.is::<ToolError>() {
            "tool error: "
        } else {
            ""
        };
        eprintln!("conform: {what}{e}");
        2
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::xbox::{
        base::sha256_bytes,
        image::windowsapps_families,
        items::tests::{DRIVER_INSTALLS, GPU_INSTALLS, RDP},
        observe::{is_answer_file, parse_answer_file, parse_script, Policy},
        testing::{
            answer_file, at_mut, build_image, fixture_spec, have, ids, item_mut, live, program,
            put, put_json, reg_add_line, repo, set, terminalserver_admx, virtio_inf, Case, Extra,
            IMAGE_TOOLS,
        },
    };
    use std::{collections::BTreeMap, fs, io::Write};

    const SPEC: &str = r#"{"spec": {"drivers": {"deny_display_providers": []}}, "items": [
        {"id": "align", "kind": "reg", "scope": "user", "path": "Software\\Explorer", "name": "TaskbarAl", "type": "dword", "value": 1},
        {"id": "gone", "kind": "reg", "scope": "software", "path": "Old", "name": "Old", "type": "sz", "value": "", "absent": true},
        {"id": "hv", "kind": "feature", "name": "Hyper-V", "state": "enabled"},
        {"id": "ssh", "kind": "capability", "name": "OpenSSH.Server"},
        {"id": "disk", "kind": "driver", "inf": "viostor"},
        {"id": "ga", "kind": "guest_tool", "name": "qemu_ga", "installer": "qemu-ga*.msi", "device": "virtio_serial"},
        {"id": "relay", "kind": "component", "name": "relay", "path": "MiOS/relay.ps1", "task": "MiOS\\Relay", "sha256": "RELAY"},
        {"id": "desk", "kind": "user", "name": "desk", "autologon": true, "persistent": true, "groups": ["Users"], "password_sha256": "f52fbd32b2b3b86ff88ef6c490628285f482af15ddcb29541f94bcf526a3f6c7"},
        {"id": "rid", "kind": "rid500", "state": "disabled"},
        {"id": "pc", "kind": "computer_name", "value": "BOX"},
        {"id": "store", "kind": "appx", "name": "Store"}]}"#;
    const ANSWER: &str = r#"<unattend xmlns="urn:schemas-microsoft-com:unattend"><settings pass="oobeSystem">
<component name="Microsoft-Windows-Shell-Setup"><ComputerName>box</ComputerName><UserAccounts><LocalAccounts>
<LocalAccount><Name>desk</Name><Group>Users</Group><Password><Value>hunter2</Value><PlainText>true</PlainText></Password></LocalAccount>
</LocalAccounts></UserAccounts><AutoLogon><Username>desk</Username><Enabled>true</Enabled><LogonCount>9999999</LogonCount>
<Password><Value>hunter2</Value><PlainText>true</PlainText></Password></AutoLogon></component></settings></unattend>"#;
    const STAGE: &str = "reg add HKCU\\Software\\Explorer /v TaskbarAl /t REG_DWORD /d 1 /f
Enable-WindowsOptionalFeature -Online -FeatureName Hyper-V
Add-WindowsCapability -Online -Name OpenSSH.Server~~~~0.0.1.0
Invoke-MiOSGuestStep 'qemu_ga' 'virtio_serial' {
  msiexec /i C:\\MiOS\\qemu-ga-9.msi /qn }
schtasks /create /tn MiOS\\Relay /sc onstart /tr relay.ps1 /f
net user Administrator /active:no
";

    fn bundle(answer: &str, stage: &str) -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        let relay = sha256_bytes(b"relay");
        for (path, text) in [
            ("spec.json", SPEC.replace("RELAY", &relay).as_str()),
            ("in/autounattend.xml", answer),
            ("in/Windows/Setup/Scripts/stage.ps1", stage),
            ("in/MiOS/relay.ps1", "relay"),
            ("in/MiOS/qemu-ga-9.msi", "msi"),
            ("in/drivers/viostor.inf", "[Version]\nClass=SCSIAdapter\n"),
        ] {
            let path = dir.path().join(path);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, text).unwrap();
        }
        dir
    }

    fn gate(dir: &Path) -> (i32, Value) {
        let (spec, out) = (dir.join("spec.json"), dir.join("report.json"));
        let code = run_rendered(spec.to_str().unwrap(), &[dir.join("in")], Some(&out), dir);
        let report = Value::parse_json(&fs::read_to_string(out).unwrap()).unwrap();
        (code.unwrap(), report)
    }

    #[test]
    fn a_conforming_bundle_passes_every_item() {
        let dir = bundle(ANSWER, STAGE);
        let (code, report) = gate(dir.path());
        assert_eq!((code, report["findings"].repr()), (0, "[]".into()));
        let items = report["items"].rows().iter();
        let other: Vec<_> = items
            .filter(|r| r["status"].text() != "pass")
            .map(Value::repr)
            .collect();
        assert_eq!(other, ["{'id': 'store', 'kind': 'appx', 'status': 'skipped', 'detail': 'verified in-guest by probe.py'}"]);
    }

    #[test]
    fn each_deviation_is_one_named_finding() {
        let answer = ANSWER
            .replace(">box<", ">other<")
            .replace("<Group>Users", "<Group>Administrators")
            .replacen("hunter2", "hunter3", 1)
            .replace("9999999", "2");
        let stage = STAGE
            .replace("/d 1", "/d 0")
            .replace("Invoke-MiOSGuestStep 'qemu_ga' 'virtio_serial'", "Invoke-MiOSStep 'qemu_ga'")
            .replace("Enable-", "Disable-")
            .replace("Administrator /active", "Guest /passwordreq")
            + "reg add HKLM\\SOFTWARE\\Old /v Old /d x /f\nreg add HKLM\\SYSTEM\\Setup /v CmdLine /d \"cmd /c x\" /f\n";
        let dir = bundle(&answer, &stage);
        fs::write(dir.path().join("in/MiOS/relay.ps1"), "changed").unwrap();
        fs::write(dir.path().join("in/drivers/nvlddmkm.inf"), "").unwrap();
        fs::remove_file(dir.path().join("in/drivers/viostor.inf")).unwrap();
        let (code, report) = gate(dir.path());
        let found = report["findings"].rows().iter();
        let found: Vec<_> = found
            .map(|f| format!("{} {}", f["id"], f["source"]))
            .collect();
        assert_eq!(code, 1);
        assert_eq!(
            found,
            [
                "off-spec:align Windows/Setup/Scripts/stage.ps1:1",
                "off-spec:gone Windows/Setup/Scripts/stage.ps1:8",
                "missing:hv ",
                "off-spec:hv Windows/Setup/Scripts/stage.ps1:2",
                "missing:disk ",
                "guest_tools.ungated:ga ",
                "off-spec:relay ",
                "users.password:desk autounattend.xml#LocalAccount",
                "off-spec:users.group:desk autounattend.xml#LocalAccount",
                "users.autologon-admin autounattend.xml#LocalAccount",
                "users.autologon-persistent autounattend.xml#AutoLogon",
                "missing:rid ",
                "off-spec:pc autounattend.xml#ComputerName",
                "deny.TaskbarAl=0 Windows/Setup/Scripts/stage.ps1:1",
                "deny.setup-cmdline-hook Windows/Setup/Scripts/stage.ps1:9",
                "drivers.gpu-vendor drivers/nvlddmkm.inf",
                "users.credential-not-from-ssot autounattend.xml#LocalAccount",
            ]
        );
    }

    #[test]
    fn a_policy_must_match_the_image_template() {
        let item = |name: &str, value: i64| dict! {"id" => "p", "policy" => "TS_CLIENT_PNP", "name" => name, "path" => TS_POLICY_KEY, "value" => value};
        let known = Policy {
            key: format!(r"SOFTWARE\{TS_POLICY_KEY}"),
            value: "fDisablePNPRedir".into(),
            enabled: Some(1),
            disabled: None,
        };
        let mut obs = Observations::default();
        let found = |obs: &Observations, item: &Value| {
            let mut ids = Vec::new();
            ts_policy(item, obs, true, &mut |id, _, source| {
                ids.push(format!("{id} {source}"))
            });
            ids
        };
        let good = item("fDisablePNPRedir", 1);
        assert_eq!(found(&obs, &good), ["missing:policy-definitions "]);
        obs.admx = Some(BTreeMap::from([("TS_CLIENT_PNP".into(), known)]));
        assert!(found(&obs, &good).is_empty());
        let off_spec = format!("off-spec:p.policy {TS_ADMX}");
        let newer = dict! {"id" => "p", "policy" => "TS_CLIENT_LPT", "name" => "fDisableLPT", "path" => TS_POLICY_KEY, "value" => 1};
        assert_eq!(found(&obs, &newer), [off_spec.as_str()]);
        assert_eq!(
            found(&obs, &item("fDisablePNPRedir", 0)),
            [off_spec.as_str()]
        );
        assert_eq!(
            found(&obs, &item("fDisableCdm", 1)),
            ["off-spec:p.policy xbox-spec", &off_spec]
        );
    }

    #[test]
    fn a_policy_without_a_value_name_allows_no_default_value() {
        let mut obs = Observations {
            admx: Some(BTreeMap::from([("LIST_ONLY".into(), Policy::default())])),
            ..Default::default()
        };
        let key = format!(r"HKEY_LOCAL_MACHINE\SOFTWARE\{TS_POLICY_KEY}");
        obs.add_reg(&key, "", "sz", "x".into(), "SOFTWARE:1");
        let gpu = spec_policy(&Value::parse_json(SPEC).unwrap()).unwrap();
        let (_, found) = evaluate(&[], &obs, true, &gpu).unwrap();
        let ids: Vec<_> = found.iter().map(|f| f.id.as_str()).collect();
        assert_eq!(ids, ["deny.unknown-ts-policy-value"]);
    }

    const LITERAL: &[&str] = &["deny.literal-credential"];
    /// A setup script, and what the gate finds in it.
    const SCRIPTS: &[(&str, &str, &[&str])] = &[
        ("cmd", r#"reg add "HKCU\Software\Microsoft\Windows\CurrentVersion\Search" /v SearchboxTaskbarMode /t REG_DWORD /d 1 /f"#,
            &["off-spec:reg.preferences.search_box_mode", "deny.SearchboxTaskbarMode=1"]),
        ("cmd", r#"reg add "HKU\MiOSDefault\Software\Microsoft\Windows\CurrentVersion\Start" /v Start_ShowDownloads /t REG_DWORD /d 1 /f"#,
            &["deny.Start_ShowDownloads=1"]),
        ("ps1", r"Set-ItemProperty -Path 'HKCU:\Software\Microsoft\Windows\CurrentVersion\Start' -Name Start_ShowDocuments -Value 1 -Type DWord",
            &["deny.Start_ShowDocuments=1"]),
        ("cmd", r#"reg add "HKLM\SOFTWARE\Policies\Microsoft\Windows\Explorer" /v LockedStartLayout /t REG_DWORD /d 1 /f"#,
            &["deny.LockedStartLayout"]),
        ("cmd", r#"copy "%~dp0LayoutModification.xml" "C:\Users\Default\AppData\Local\Microsoft\Windows\Shell\""#,
            &["deny.LockedStartLayout"]),
        ("cmd", "curl -LO https://fedorapeople.org/groups/virt/virtio-win/direct-downloads/stable-virtio/virtio-win.iso", // pin-gate:allow (planted)
            &["deny.stable-virtio"]),
        ("cmd", r"pnputil.exe /add-driver C:\drivers\nv_dispi.inf /install", &["deny.pnputil-nvidia-inf"]),
        ("cmd", "pnputil -a nvlddmkm.inf", &["deny.pnputil-nvidia-inf"]),
        ("cmd", r"pnputil.exe /add-driver C:\drivers\viostor.inf /install", &[]),
        ("cmd", "dism /online /enable-feature /featurename:Microsoft-Hyper-V-All /all", &["off-spec:features.Microsoft-Hyper-V-All"]),
        ("cmd", r#"schtasks /create /tn "MiOS\Legacy" /ru user /rp mios /tr x.cmd /sc onlogon /f"#,
            &["deny.known-default-password", "deny.literal-credential"]),
        ("ps1", r#"New-LocalUser -Name "Admin" -Password "$AdminPassword""#, &[]),
        ("ps1", "$p = ConvertTo-SecureString 'Hunter2-not-ssot' -AsPlainText -Force", LITERAL),
        ("ps1", r#"Set-ItemProperty "HKLM:\SOFTWARE\Microsoft\Windows NT\CurrentVersion\Winlogon" -Name DefaultPassword -Value "Hunter2-positional-leak""#, LITERAL),
        ("ps1", "$p = ConvertTo-SecureString -AsPlainText -Force 'Hunter2-reordered'", LITERAL),
        ("ps1", "'Hunter2-piped' | ConvertTo-SecureString -AsPlainText -Force", LITERAL),
        ("ps1", r#"New-LocalUser -Name "Admin" -Password:"Hunter2-colon-syntax""#, LITERAL),
        ("ps1", r#"Set-ItemProperty -Force "HKLM:\SOFTWARE\Microsoft\Windows NT\CurrentVersion\Winlogon" -Name DefaultPassword -Value "Hunter2-switch-preceding""#, LITERAL),
        ("ps1", r#"Set-ItemProperty "HKLM:\SOFTWARE\Microsoft\Windows NT\CurrentVersion\Winlogon" DefaultPassword "Hunter2-positional-all""#, LITERAL),
        ("ps1", r#"$s = ConvertTo-SecureString -ErrorAction "Stop" "Hunter2-preceding-switch" -AsPlainText -Force"#, LITERAL),
        ("ps1", "$s = ConvertTo-SecureString Hunter2Unquoted -AsPlainText -Force", LITERAL),
        ("ps1", r#"New-LocalUser -Name "Admin" -Password Hunter2UnquotedParam"#, LITERAL),
        ("ps1", "\"Hunter2-multiline\" `\n| ConvertTo-SecureString -AsPlainText -Force", LITERAL),
        ("ps1", r#"("Hunter2-parenthesized") | ConvertTo-SecureString -AsPlainText -Force"#, LITERAL),
        ("ps1", r"Set-ItemProperty 'HKLM:\SOFTWARE\Microsoft\Windows NT\CurrentVersion\Winlogon' -Name DefaultPassword -Value 'Hunter2$With$Dollar'", LITERAL),
        ("ps1", r#"New-LocalUser -Name "Admin" -Password "P@ssw0rd$123""#, LITERAL),
        ("ps1", r#"Set-ItemPropertyValue -Path "HKLM:\SOFTWARE\Microsoft\Windows NT\CurrentVersion\Winlogon" -Name DefaultPassword -Value "Secret123""#, LITERAL),
        ("ps1", r#"sp "HKLM:\SOFTWARE\Microsoft\Windows NT\CurrentVersion\Winlogon" DefaultPassword "Hunter2-alias-sp""#, LITERAL),
        ("ps1", r#"New-LocalUser -Name "Admin" -Password="Hunter2-equals""#, LITERAL),
    ];

    /// The gate's command line; its exit code and report.
    fn command(case: &Case, args: &[&str]) -> (i32, String) {
        let spec = put_json(case.dir.path(), "xbox-spec.json", &case.doc);
        let report = case.scratch().join("report.json");
        let [root, spec, out] = [&case.root, &spec, &report].map(|path| path.to_str().unwrap());
        let mut argv = vec!["--root", root, args[0], "--spec", spec, "--report", out];
        argv.extend(&args[1..]);
        let argv: Vec<_> = argv.into_iter().map(str::to_owned).collect();
        (main(&argv), fs::read_to_string(report).unwrap_or_default())
    }

    #[test]
    fn every_planted_defect_of_a_bundle_is_named_and_nothing_else() {
        if !have(&["pwsh"]) {
            return;
        }
        let case = Case::new(fixture_spec());
        let password = case.doc["users"]["desktop"]["password"].text();
        let test =
            "xbox::conform::tests::every_planted_defect_of_a_bundle_is_named_and_nothing_else";
        let spec = put_json(case.dir.path(), "xbox-spec.json", &case.doc);
        let [root, spec, good] = [&case.root, &spec, &case.good].map(|path| path.to_str().unwrap());
        let args = ["--root", root, "rendered", "--spec", spec, "--input", good];
        let (code, said) = program(test, main, &args);
        assert_eq!(code, 0, "{said}");
        assert!(said.contains(" 0 findings -> ") && !said.contains(password));
        let (code, report) = command(&case, &["rendered", "--input", good]);
        assert!(!report.contains(password));
        let report = Value::parse_json(&report).unwrap();
        assert_eq!((code, &report["ok"]), (0, &Value::Bool(true)));
        assert_eq!(report["schema"].text(), REPORT_SCHEMA);

        let mut items = case.items.clone();
        set(
            item_mut(&mut items, "reg.preferences.taskbar_align"),
            "value",
            0,
        );
        let bad = case.bundle(&items);
        let scripts = bad.join("payload/Windows/Setup/Scripts");
        for (at, (kind, line, _)) in SCRIPTS.iter().enumerate() {
            put(
                &bad,
                &format!("payload/planted-{at}.{kind}"),
                format!("{line}\r\n"),
            );
        }
        for (base, class, provider) in [
            ("nvlddmkm", "Display", "NVIDIA"),
            (
                "fixture_amd_disp",
                "Display",
                "Advanced Micro Devices, Inc.",
            ),
            ("fixture_intel_disp", "Display", "Intel Corporation"),
            ("fixture_intel_net", "Net", "Intel Corporation"),
        ] {
            let inf = virtio_inf(base, class, provider);
            put(&bad, &format!("drivers/{base}/{base}.inf"), inf);
        }
        let windows = dict! {"build" => "26100", "branch" => "fixture_unknown_release"};
        put_json(&bad, "build-manifest.json", &dict! {"windows" => windows});
        let component = |id: &str| {
            let item = item_mut(&mut items.clone(), id)["path"].to_string();
            bad.join("payload").join(item)
        };
        fs::remove_file(component("components.mios-wallpaperd")).unwrap();
        fs::write(component("components.Set-MiOSWallpaper"), "tampered").unwrap();
        fs::remove_dir_all(bad.join("drivers/viostor")).unwrap();
        fs::remove_file(scripts.join("qemu-ga-x86_64.msi")).unwrap();
        let setup = scripts.join("SetupComplete.cmd");
        let text = fs::read_to_string(&setup).unwrap();
        let text = text.replace("net user Administrator /active:no", "rem");
        fs::write(&setup, text).unwrap();

        let (_, mut found) = case.rendered(&[&bad]);
        for (at, (_, line, want)) in SCRIPTS.iter().enumerate() {
            let file = format!("planted-{at}.");
            let own = found.extract_if(.., |finding| finding.source.contains(&file));
            assert_eq!(ids(&own.collect::<Vec<_>>()), *want, "{line}");
        }
        assert_eq!(
            ids(&found),
            [
                "off-spec:reg.preferences.taskbar_align",
                "missing:drivers.virtio_win.viostor",
                "missing:guest_tools.qemu_ga",
                "missing:components.mios-wallpaperd",
                "off-spec:components.Set-MiOSWallpaper",
                "start.family-mismatch",
                "missing:users.rid500",
                "deny.TaskbarAl=0",
                "drivers.gpu-vendor",
                "drivers.gpu-vendor",
                "drivers.gpu-vendor",
            ]
        );

        fs::remove_file(bad.join("autounattend.xml")).unwrap();
        let (code, report) = command(&case, &["rendered", "--input", bad.to_str().unwrap()]);
        assert!(code == 1 && report.contains("\"answer.missing\""));
    }

    #[test]
    fn an_answer_file_must_carry_the_accounts_of_the_spec() {
        let case = Case::new(fixture_spec());
        let judge = |text: &str| {
            let dir = case.scratch();
            put(&dir, "autounattend.xml", text);
            case.rendered(&[dir]).1
        };
        let user = case.items.iter().filter(|item| {
            item["kind"].text() == "reg"
                && item["scope"].text() == "user"
                && !item["absent"].truthy()
        });
        let script: Vec<_> = user
            .map(|item| reg_add_line(r"HKU\MiOSDefault", item))
            .collect();
        let answer = |password: Option<&str>, autologon| {
            let mut doc = case.doc.clone();
            if let Some(password) = password {
                set(&mut doc, "users.desktop.password", password);
            }
            answer_file(&doc, &script.join("\r\n"), autologon)
        };
        const WRONG: &str = "users.password:users.desktop";
        const KNOWN: &str = "deny.known-default-password";
        const EMPTY: &str = "users.empty-credential";
        for (password, autologon, want) in [
            (None, None, &[][..]),
            (
                Some("mios"),
                None,
                &[WRONG, WRONG, KNOWN, LITERAL[0], KNOWN, LITERAL[0]],
            ),
            (Some(""), None, &[EMPTY, WRONG, EMPTY]),
            (None, Some("user"), &["users.autologon"]),
        ] {
            let mut found = judge(&answer(password, autologon));
            // The rest of a bundle is not here.
            found.retain(|finding| !finding.source.is_empty() || finding.id.starts_with("users."));
            assert_eq!(ids(&found), want, "{password:?} {autologon:?}");
        }

        let legacy = r#"
& cmd.exe /d /c 'cmd /c reg add "HKCU\Software\Microsoft\Windows\CurrentVersion\Explorer\Advanced" /v TaskbarAl /t REG_DWORD /d 0 /f'
& cmd.exe /d /c 'cmd /c reg add "HKCU\Software\Microsoft\Windows\CurrentVersion\Search" /v SearchboxTaskbarMode /t REG_DWORD /d 1 /f'
& cmd.exe /d /c 'cmd /c reg add "HKCU\Software\Microsoft\Windows\CurrentVersion\Start" /v Start_ShowDownloads /t REG_DWORD /d 1 /f'
& cmd.exe /d /c 'cmd /c reg add "HKCU\Software\Microsoft\Windows\CurrentVersion\Start" /v Start_ShowDocuments /t REG_DWORD /d 1 /f'
& cmd.exe /d /c 'cmd /c reg add "HKU\MiOSDefault\Software\Microsoft\Windows\CurrentVersion\Explorer\Advanced" /v TaskbarAl /t REG_DWORD /d 0 /f'
& cmd.exe /d /c 'schtasks /create /tn "MiOS\Hydrate" /ru user /rp user /tr C:\mios\h.cmd /sc onlogon /f'"#;
        let mut doc = case.doc.clone();
        set(&mut doc, "users.desktop.password", "user");
        let legacy = answer_file(&doc, legacy.trim(), Some("user"))
            .replace("SpecializeScript>", "FirstLogonScript>");
        const LEGACY: [&str; 10] = [
            "deny.TaskbarAl=0",
            "deny.SearchboxTaskbarMode=1",
            "deny.Start_ShowDownloads=1",
            "deny.literal-credential",
            "deny.Start_ShowDocuments=1",
            "users.autologon",
            "off-spec:reg.preferences.taskbar_align",
            "missing:components.miosd",
            "missing:drivers.virtio_win.viostor",
            "missing:users.rid500",
        ];
        let found = judge(&legacy);
        for id in LEGACY {
            assert!(ids(&found).contains(&id), "{id}");
        }
        // A readable copy of the real one, when named.
        if let Some(real) = env("MIOS_XBOX_LEGACY_ANSWERFILE") {
            let (_, found) = case.rendered(&[real]);
            assert!(LEGACY[..4].iter().all(|id| ids(&found).contains(id)));
        }
    }

    #[test]
    fn every_planted_defect_of_an_image_is_named_and_the_edition_picks_the_image() {
        if !have(IMAGE_TOOLS) {
            return;
        }
        let case = Case::new(fixture_spec());
        let mut items = case.items.clone();
        set(
            item_mut(&mut items, "reg.preferences.taskbar_align"),
            "value",
            0,
        );
        set(
            item_mut(&mut items, "features.Microsoft-Hyper-V-All"),
            "state",
            "enabled",
        );
        items.retain(|item| item["id"].text() != "drivers.virtio_win.viostor");
        let miosd = item_mut(&mut items, "components.miosd")["path"].to_string();
        let answer = case.good.join("autounattend.xml");
        let gate = |items: &[Value], branch: &str, extra: Extra| {
            let wim = build_image(&case.scratch(), &case.good, items, branch, extra);
            let wim = wim.to_str().unwrap().to_owned();
            let args = ["image", "--wim", &wim, "--answer", answer.to_str().unwrap()];
            let (code, report) = command(&case, &[&args[..], &["--index", "1"]].concat());
            let report = Value::parse_json(&report).unwrap();
            let found = report["findings"].rows().iter();
            let found: Vec<_> = found.map(|f| f["id"].text().to_owned()).collect();
            (code, found, args.map(str::to_owned))
        };
        let extra = Extra {
            infs: vec![("nvlddmkm", virtio_inf("nvlddmkm", "Display", "NVIDIA"))],
            drop: vec![&miosd],
            ..Default::default()
        };
        let (code, found, _) = gate(&items, "fixture_unknown_release", extra);
        assert_eq!(code, 1);
        assert_eq!(
            found,
            [
                "off-spec:reg.preferences.taskbar_align",
                "off-spec:features.Microsoft-Hyper-V-All",
                "missing:drivers.virtio_win.viostor",
                "missing:components.miosd",
                "start.family-mismatch",
                "deny.TaskbarAl=0",
                "drivers.gpu-vendor",
            ]
        );

        let (code, found, args) = gate(&case.items, &case.branch, Extra::default());
        assert_eq!((code, found.len()), (0, 0));
        // Without --index, the spec's edition chooses, and no image has one yet.
        let args = args.each_ref().map(String::as_str);
        assert_eq!(command(&case, &args), (2, String::new()));
        let edition = ["--image-property", "WINDOWS/EDITIONID=Professional"];
        let info = [&["wimlib-imagex", "info", args[2], "1"][..], &edition].concat();
        assert_eq!(run(&info, None, None).unwrap().code, 0);
        assert_eq!(command(&case, &args).0, 0);
    }

    #[test]
    fn unusable_calls_are_not_a_verdict() {
        let dir = bundle(ANSWER, STAGE);
        let spec = format!("--spec={}", dir.path().join("spec.json").display());
        let run = |args: &[&str]| main(&args.iter().map(|a| (*a).to_owned()).collect::<Vec<_>>());
        assert_eq!(run(&[]), 2);
        assert_eq!(run(&["rendered", &spec]), 2);
        assert_eq!(run(&["rendered", &spec, "--input", "--report"]), 2);
        assert_eq!(run(&["rendered", "--spec", "/no/such", "--input", "/"]), 2);
        assert_eq!(run(&["rendered", &spec, "--input", "/"]), 1);
        let raw = dict! {"windows" => dict! {"xbox" => dict! {"preferences" => dict! {"taskbar_align" => 1}}}};
        let mut empty = fixture_spec();
        set(&mut empty, "users.desktop.password", "");
        for bad in [raw, empty] {
            let bad = put_json(dir.path(), "bad.json", &bad);
            let input = dir.path().join("in");
            let args = [
                "rendered",
                "--spec",
                bad.to_str().unwrap(),
                "--input",
                input.to_str().unwrap(),
            ];
            assert_eq!(run(&args), 2);
        }
        assert_eq!(run(&["image", &spec, "--wim", "x", "--index", "z"]), 2);
        assert_eq!(run(&["image", &spec, "--wim", "x"]), 2);
    }

    #[test]
    fn default_passwords_and_vendor_drivers_are_found_in_every_script() {
        const PASSWORD: &str = "deny.literal-credential";
        const DRIVER: &str = "deny.pnputil-nvidia-inf";
        let lines = [
            (
                PASSWORD,
                r#"schtasks /create /tn "MiOS\Legacy1" /ru user /rp mios /tr x.cmd /sc onlogon /f"#,
            ),
            (
                PASSWORD,
                r#"schtasks /create /tn "MiOS\Legacy2" /ru user /rp user /tr x.cmd /sc onlogon /f"#,
            ),
            (
                PASSWORD,
                r#"schtasks /create /tn "MiOS\Legacy3" /ru user /rp password /tr x.cmd /sc onlogon /f"#,
            ),
            (PASSWORD, "net user Admin mios /add"),
            (PASSWORD, "net user Admin user /add"),
            (PASSWORD, "net user Admin password /add"),
            (
                PASSWORD,
                "$p = ConvertTo-SecureString 'mios' -AsPlainText -Force",
            ),
            (
                PASSWORD,
                "$p = ConvertTo-SecureString 'user' -AsPlainText -Force",
            ),
            (
                PASSWORD,
                "$p = ConvertTo-SecureString 'password' -AsPlainText -Force",
            ),
            (
                PASSWORD,
                r#"Set-ItemProperty "HKLM:\SOFTWARE\Microsoft\Windows NT\CurrentVersion\Winlogon" -Name DefaultPassword -Value "mios""#,
            ),
            (
                PASSWORD,
                r#"Set-ItemProperty "HKLM:\SOFTWARE\Microsoft\Windows NT\CurrentVersion\Winlogon" -Name DefaultPassword -Value "password""#,
            ),
            (DRIVER, "pnputil /add-driver nvlddmkm.inf /install"),
            (DRIVER, "pnputil.exe -a nv_dispi.inf"),
            (
                DRIVER,
                r"pnputil /add-driver C:\Drivers\NVIDIA\nvlddmkm.inf /install",
            ),
            (
                DRIVER,
                r#"pnputil.exe /add-driver "C:\Program Files\NVIDIA\nvaei.inf" /install"#,
            ),
            (DRIVER, "pnputil -a nv_disp.inf"),
            (DRIVER, "PNPUTIL.EXE /Add-Driver NVLDDMKM.INF /Install"),
            (DRIVER, "pnputil.exe /add-driver nv4_disp.inf"),
            (
                DRIVER,
                "call pnputil.exe /add-driver nv_desktop.inf /install",
            ),
            (DRIVER, "PNPUTIL /ADD-DRIVER NV_DISP.INF"),
            (
                DRIVER,
                r"pnputil.exe /add-driver C:\path\nvlddmkm.inf /install",
            ),
            (
                DRIVER,
                "echo setup & pnputil /add-driver nvlddmkm.inf /install & echo done",
            ),
            ("", "pnputil /add-driver viostor.inf /install"),
            ("", "pnputil /add-driver netkvm.inf /install"),
            (
                "",
                r"pnputil.exe /add-driver C:\Drivers\VirtIO\viorng.inf /install",
            ),
            ("", r#"pnputil.exe -a "C:\Drivers\viomem.inf""#),
            ("", "pnputil.exe /add-driver qxldod.inf /install"),
            ("", "pnputil.exe /add-driver virtio.inf"),
            ("", "echo nvlddmkm.inf mentioned in log"),
            ("", "pnputil /enum-drivers"),
        ];
        let mut doc = fixture_spec();
        let mut items = crate::xbox::items::items_from_spec(&doc, None).unwrap();
        items.retain(|item| item["kind"].text() == "user");
        let gpu = spec_policy(&doc).unwrap();
        let text = lines.map(|line| line.1).join("\r\n");
        let scripts = [
            "Windows/Setup/Scripts/SetupComplete.cmd",
            "Windows/Setup/Scripts/cred.ps1",
        ];
        for password in ["Fixture-Only-Pw-7x!", "mios", "user", "password"] {
            let own = items[0]["password_sha256"].text() == sha256_bytes(password.as_bytes());
            assert_eq!(own, password.starts_with("Fixture"));
            set(&mut doc, "users.desktop.password", password);
            let dir = tempfile::tempdir().unwrap();
            put(dir.path(), "autounattend.xml", answer_file(&doc, "", None));
            for script in scripts {
                put(dir.path(), script, &text);
            }
            let obs = collect_rendered(&[dir.path()]).unwrap();
            let (_, found) = evaluate(&items, &obs, false, &gpu).unwrap();
            let at = |source: &str| {
                let found = found.iter().filter(|f| f.source.starts_with(source));
                found.map(|f| f.id.as_str()).collect::<Vec<_>>()
            };
            let weak = ["deny.known-default-password", PASSWORD];
            for id in weak {
                assert_eq!(at("autounattend.xml").contains(&id), !own, "{password}");
            }
            for script in scripts {
                for (n, (want, line)) in lines.iter().enumerate() {
                    let found = found
                        .iter()
                        .filter(|f| f.source == format!("{script}:{}", n + 1));
                    let found: Vec<_> = found.map(|f| f.id.as_str()).collect();
                    match *want {
                        "" => assert!(found.is_empty(), "{line}: {found:?}"),
                        want => assert!(found.contains(&want), "{line}: {found:?}"),
                    }
                }
            }
        }
    }

    #[test]
    fn a_machine_value_must_be_set_as_the_spec_says() {
        let rows = [
            (
                r"ControlSet001\Control\TimeZoneInformation",
                "RealTimeIsUniversal",
            ),
            (
                r"ControlSet001\Control\BitLocker",
                "PreventDeviceEncryption",
            ),
        ];
        let items = rows.map(|(path, name)| dict! {"id" => name, "kind" => "reg", "scope" => "system", "path" => path, "name" => name, "type" => "dword", "value" => 1});
        let gpu = spec_policy(&fixture_spec()).unwrap();
        for (set_to, status, finding) in [
            (Some(1), "pass", None),
            (Some(0), "fail", Some("off-spec")),
            (None, "fail", Some("missing")),
        ] {
            let dir = tempfile::tempdir().unwrap();
            let add = |(path, name)| {
                set_to.map_or(String::new(), |value| {
                    format!(
                        "reg add \"HKLM\\SYSTEM\\{path}\" /v {name} /t REG_DWORD /d {value} /f\r\n"
                    )
                })
            };
            put(dir.path(), "SetupComplete.cmd", rows.map(add).concat());
            let obs = collect_rendered(&[dir.path()]).unwrap();
            let (results, found) = evaluate(&items, &obs, false, &gpu).unwrap();
            let want = rows
                .iter()
                .filter_map(|row| Some(format!("{}:{}", finding?, row.1)));
            assert_eq!(ids(&found), want.collect::<Vec<_>>());
            assert!(results.iter().all(|row| row["status"].text() == status));
        }
    }

    #[test]
    fn privileged_work_of_the_standard_user_is_refused() {
        let command = "<FirstLogonCommands><SynchronousCommand><CommandLine>powershell.exe -File \"C:\\Windows\\Setup\\Scripts\\mios-xbox-firstlogon.ps1\"</CommandLine><Order>1</Order></SynchronousCommand></FirstLogonCommands><AutoLogon>";
        let stage = STAGE.replace(
            "net user Administrator /active:no",
            "Start-Service -Name 'sshd' -EA 0",
        );
        let dir = bundle(&ANSWER.replace("<AutoLogon>", command), &stage);
        put(
            dir.path(),
            "in/Windows/Setup/Scripts/mios-xbox-firstlogon.ps1",
            "Invoke-MiOSStep 'finalize_rid500' {\n    Get-LocalUser | Where-Object { $_.SID.Value -like '*-500' } | Disable-LocalUser\n}\n",
        );
        let (code, report) = gate(dir.path());
        let found = report["findings"].rows().iter();
        let found: Vec<_> = found.map(|f| f["id"].text()).collect();
        assert_eq!(code, 1);
        assert_eq!(
            found,
            [
                "deny.false-ok-step",
                "users.rid500-not-system",
                "users.firstlogon-standard-user"
            ]
        );
    }

    #[test]
    fn an_image_must_hold_the_capability_and_the_first_boot_command() {
        let doc = live().1;
        let mut items = crate::xbox::items::items_from_spec(&doc, None).unwrap();
        let wanted = ["capabilities.OpenSSH.Server", "reg.settings.ssh.start"];
        items.retain(|item| wanted.contains(&item["id"].text()));
        assert_eq!(items.len(), 2);
        let gpu = spec_policy(&doc).unwrap();
        let judge = |baked: bool, command: &str| {
            let mut obs = Observations::default();
            let service = r"HKEY_LOCAL_MACHINE\SYSTEM\ControlSet001\Services\sshd";
            let exe = "Windows/System32/OpenSSH/sshd.exe";
            obs.add_reg(service, "Start", "dword", 2.into(), "SYSTEM:1");
            if baked {
                obs.files.push((exe.to_lowercase(), "/dev/null".into()));
                let path = format!("C:/{exe}").replace('/', r"\");
                obs.add_reg(service, "ImagePath", "expand_sz", path.into(), "SYSTEM:2");
            }
            let setup = r"HKEY_LOCAL_MACHINE\SYSTEM\Setup";
            obs.add_reg(setup, "CmdLine", "sz", command.into(), "SYSTEM:3");
            let (_, found) = evaluate(&items, &obs, true, &gpu).unwrap();
            ids(&found).join(" ")
        };
        assert_eq!(judge(true, r"oobe\windeploy.exe"), "");
        assert_eq!(
            judge(false, r"oobe\windeploy.exe"),
            "off-spec:reg.settings.ssh.start.orphan-service missing:capabilities.OpenSSH.Server.offline"
        );
        let hook = r"cmd.exe /c C:\Windows\Setup\Scripts\SetupComplete.cmd";
        assert_eq!(judge(true, hook), "deny.setup-cmdline-hook");

        // The gate reads that key from a real image, although no item names it.
        if !have(IMAGE_TOOLS) {
            return;
        }
        let case = Case::new(fixture_spec());
        let hooked = dict! {"id" => "hook", "kind" => "reg", "scope" => "system", "path" => "Setup", "name" => "CmdLine", "type" => "sz", "value" => hook};
        let items = [&case.items[..], &[hooked]].concat();
        let (_, found) = case.image(&items, Extra::default());
        let mut found = found.iter().filter(|f| f.source.starts_with("SYSTEM:"));
        assert!(found.any(|f| f.id == "deny.setup-cmdline-hook"));
    }

    /// The retired settings and names in `files`, as (finding, file). With `retired`, a script that starts by refusing
    /// (tests/test-mios-xbox-legacy-retired.py runs those) may keep dead driver and wallpaper lines.
    fn retired_in(files: &[PathBuf], retired: bool) -> Vec<(String, PathBuf)> {
        let gone = Regex::new(
            r"(?i)\bSet-MiOSCustomDefaults\b([\t ]+(\(|was removed|call removed))?|UserOnce\.ps1",
        );
        let gone = gone.unwrap();
        let dead = [
            "deny.stable-virtio",
            "deny.ForceUnsigned",
            "deny.static-wallpaper",
        ];
        let mut hits = Vec::new();
        for file in files {
            let source = file.to_str().unwrap();
            let text = String::from_utf8_lossy(&fs::read(file).unwrap()).into_owned();
            let refuses = retired && text.contains("RETIRED for MiOS-Xbox images (xb-20");
            let kept = |line: &&str| !line.contains("pin-gate:allow");
            let text: Vec<_> = text.lines().filter(kept).collect();
            let text = text.join("\n");
            let mut obs = Observations::default();
            if is_answer_file(file).unwrap() {
                parse_answer_file(file, source, &mut obs).unwrap();
            } else {
                parse_script(&text, source, &mut obs);
            }
            let reg = obs.reg.iter();
            let mut ids: Vec<_> = reg
                .flat_map(|o| reg_deny_hits(o.scope, &o.name, &o.vtype, &o.value))
                .map(str::to_owned)
                .collect();
            ids.extend(obs.findings.iter().map(|f| f.id.clone()));
            let named = gone
                .captures_iter(&text)
                .filter(|found| found.get(1).is_none());
            ids.extend(named.map(|_| "legacy".to_owned()));
            ids.retain(|id| !(refuses && dead.contains(&id.as_str())));
            hits.extend(ids.into_iter().map(|id| (id, file.clone())));
        }
        hits
    }

    #[test]
    fn no_shipped_script_carries_a_retired_setting() {
        let files = |dir: &Path, ends: &[&str]| -> Vec<PathBuf> {
            let files = fs::read_dir(dir)
                .unwrap()
                .map(|entry| entry.unwrap().path());
            let ends = |path: &PathBuf| {
                ends.iter()
                    .any(|end| path.extension().is_some_and(|e| e == *end))
            };
            files.filter(|path| path.is_file() && ends(path)).collect()
        };
        let windows = repo().join("usr/share/mios/windows");
        for (dir, ends) in [
            ("", &["ps1", "cfg"][..]),
            ("build", &["ps1"]),
            ("xbox", &["ps1"]),
        ] {
            let files = files(&windows.join(dir), ends);
            assert!(!files.is_empty());
            assert_eq!(retired_in(&files, false), []);
        }
        let other = std::env::var_os("MIOS_BOOTSTRAP_TREE")
            .map_or_else(
                || "/var/lib/mios-build/repos/mios-bootstrap-build".into(),
                PathBuf::from,
            )
            .join("field/autounattend");
        if other.is_dir() {
            let files = files(&other, &["ps1", "cmd", "xml", "sh"]);
            assert_eq!(retired_in(&files, true), []);
        } else {
            let why = format!("UNRUN bootstrap scripts: no {}\n", other.display());
            std::io::stderr().write_all(why.as_bytes()).unwrap();
        }

        let dir = tempfile::tempdir().unwrap();
        for (name, line, want) in [
            (
                "a.ps1",
                r"Set-ItemProperty -LiteralPath 'Registry::HKCU\Software\Microsoft\Windows\CurrentVersion\Explorer\Advanced' -Name 'TaskbarAl' -Type 'DWord' -Value 0",
                "deny.TaskbarAl=0",
            ),
            (
                "b.cmd",
                r#"reg add "HKU\DefaultUser\Software\Microsoft\Windows\CurrentVersion\Search" /v SearchboxTaskbarMode /t REG_DWORD /d 1 /f"#,
                "deny.SearchboxTaskbarMode=1",
            ),
            (
                "c.ps1",
                "function Set-MiOSCustomDefaults { param($Mount) }",
                "legacy",
            ),
            (
                "d.ps1",
                r"Copy-Item mios-wallpaper.jpg C:\Windows\Web",
                "deny.static-wallpaper",
            ),
        ] {
            let file = put(dir.path(), name, line);
            let found = retired_in(std::slice::from_ref(&file), true);
            assert!(found.contains(&(want.into(), file)), "{found:?}");
        }
    }

    #[test]
    fn every_inbox_app_must_be_in_the_image() {
        let (_, doc) = live();
        let items = items_from_spec(&doc, None).unwrap();
        let items: Vec<_> = items
            .into_iter()
            .filter(|item| item["kind"].text() == "appx")
            .collect();
        let gpu = spec_policy(&doc).unwrap();
        let gate = |apps: Option<Vec<String>>, image: bool| {
            let obs = Observations {
                provisioned_apps: apps.map(|apps| windowsapps_families(&apps)),
                ..Default::default()
            };
            let (rows, found) = evaluate(&items, &obs, image, &gpu).unwrap();
            let failed: Vec<_> = ids(&found).into_iter().map(str::to_owned).collect();
            let of = |status: &str| {
                let rows = rows.iter().filter(|row| row["status"].text() == status);
                rows.map(|row| row["id"].to_string()).collect::<Vec<_>>()
            };
            for id in of("fail") {
                assert!(failed.contains(&format!("missing:{id}")), "{id}");
            }
            (of("pass"), of("fail"), of("skipped"))
        };
        let apps = doc["spec"]["source"]["apps"].rows().iter();
        let folder = |app: &Value| {
            let (name, id) = app.text().rsplit_once('_').unwrap();
            format!("/Program Files/WindowsApps/{name}_1.0.0.0_x64__{id}")
        };
        let folders: Vec<_> = apps.clone().map(folder).collect();
        let all: Vec<_> = apps.map(|app| format!("source.apps.{app}")).collect();
        let (pass, fail, skipped) = gate(Some(folders.clone()), true);
        assert_eq!((pass, fail), (all.clone(), vec![]));
        assert!(skipped.contains(&"store_hydrate.Microsoft.GamingServices".into()));
        // An image that has only other apps, one without the first, and one whose listing failed.
        let other = "/Program Files/WindowsApps/Microsoft.OneDriveSync_1.0_neutral__8wekyb3d8bbwe";
        assert_eq!(gate(Some(vec![other.into()]), true).1, all);
        let (pass, fail, _) = gate(Some(folders[1..].to_vec()), true);
        assert_eq!((&pass[..], &fail[..]), (&all[1..], &all[..1]));
        assert_eq!(gate(None, true).1, all);
        // Rendered inputs hold no image, so they decide nothing.
        let (pass, fail, skipped) = gate(None, false);
        assert!(pass.is_empty() && fail.is_empty() && skipped.len() == items.len());
    }

    #[test]
    fn setup_scripts_and_the_guest_spec_are_gated() {
        if !have(&["pwsh"]) {
            return;
        }
        const SCRIPT: &str = "payload/Windows/Setup/Scripts/SetupComplete.cmd";
        let case = Case::new(live().1);
        let of = |role: &str| {
            let item = case.items.iter().find(|item| item["id"].text() == role);
            item.unwrap()
        };
        let guest = format!("payload/{}", of("gpu.post_setup")["spec_path"]);
        let own = fs::read_to_string(case.good.join(SCRIPT)).unwrap();
        let gate = |script: &str, change: &dyn Fn(&mut Value)| {
            let bundle = case.copy();
            put(&bundle, SCRIPT, format!("{own}{script}"));
            let path = bundle.join(&guest);
            let mut spec = Value::parse_json(&fs::read_to_string(&path).unwrap()).unwrap();
            change(&mut spec);
            match spec {
                Value::Null => fs::remove_file(&path).unwrap(),
                spec => fs::write(&path, spec.json().compact(false, true)).unwrap(),
            }
            case.rendered(&[bundle]).1
        };
        // The separate administrator may be one, and other drivers may be installed.
        let admin = format!(
            "Add-LocalGroupMember -SID 'S-1-5-32-544' -Member '{}'",
            of("users.admin")["name"]
        );
        let good = [&[&*admin], DRIVER_INSTALLS].concat().join("\r\n");
        assert_eq!(gate(&good, &|_| ()), []);

        let user = &of("users.desktop")["name"];
        let mut lines = vec![
            (
                format!("Add-LocalGroupMember -SID 'S-1-5-32-544' -Member '{user}'"),
                "users.autologon-admin",
            ),
            (
                format!("Add-LocalGroupMember -Group Administrators -Member {user}"),
                "users.autologon-admin",
            ),
            (
                format!("net localgroup Administrators {user} /add"),
                "users.autologon-admin",
            ),
            (
                format!(
                    r#"reg add "HKLM\SOFTWARE\{TS_POLICY_KEY}" /v fDisableLocation /t REG_DWORD /d 0 /f"#
                ),
                "deny.unknown-ts-policy-value",
            ),
        ];
        lines.extend(
            GPU_INSTALLS
                .iter()
                .map(|(line, rule)| ((*line).to_owned(), *rule)),
        );
        let script: Vec<_> = lines.iter().map(|line| line.0.as_str()).collect();
        let found = gate(&script.join("\r\n"), &|spec| {
            at_mut(spec, "spec").as_dict_mut().unwrap().remove("gpu");
        });
        for (at, (line, rule)) in lines.iter().enumerate() {
            let source = format!("SetupComplete.cmd:{}", own.lines().count() + at + 1);
            let found = found.iter().filter(|f| f.source.ends_with(&source));
            let found: Vec<_> = found.map(|f| f.id.as_str()).collect();
            assert_eq!(found, [*rule], "{line}");
        }
        let unread = found.iter().find(|f| f.id == "off-spec:gpu.post_setup");
        assert!(unread.unwrap().detail.contains("windows.xbox.gpu missing"));

        type Change = fn(&mut Value);
        let changes: [(Change, &str); 3] = [
            (
                |spec| set(spec, "spec.drivers.gpu", "nvidia-package"),
                "off-spec:gpu.post_setup",
            ),
            (
                |spec| set(spec, "spec.gpu.record_path", r"C:\elsewhere.json"),
                "off-spec:gpu.post_setup",
            ),
            (|spec| *spec = Value::Null, "missing:gpu.post_setup"),
        ];
        for (change, id) in changes {
            let found = gate("", &change);
            assert!(ids(&found).contains(&id), "{found:?}");
        }
    }

    #[test]
    fn an_image_is_gated_by_its_own_policy_template() {
        if !have(IMAGE_TOOLS) {
            return;
        }
        let case = Case::new(live().1);
        let (rows, found) = case.image(&case.items, Extra::default());
        let policy = |id: &&str| id.contains("rdp") || id.contains("policy");
        assert_eq!(ids(&found).into_iter().find(policy), None);
        let rdp = RDP.iter().map(|row| format!("reg.settings.rdp.{}", row.0));
        for id in rdp.chain(["gpu.post_setup".into()]) {
            let row = rows.iter().find(|row| row["id"].text() == id);
            assert_eq!(row.unwrap()["status"].text(), "pass", "{id}");
        }
        let (rows, _) = case.rendered(&[&case.good]);
        let gpu = rows.iter().find(|row| row["id"].text() == "gpu.post_setup");
        assert_eq!(gpu.unwrap()["status"].text(), "pass");

        // An older image: no camera value, a location value no policy writes, a template without the location policy;
        // and no guest spec.
        let (camera, location) = (
            "reg.settings.rdp.allow_camera",
            "reg.settings.rdp.allow_location",
        );
        let mut old = case.items.clone();
        old.retain(|item| item["id"].text() != camera);
        set(item_mut(&mut old, location), "name", "fDisableLocation");
        let mut policies = TS_POLICIES.to_vec();
        policies.retain(|policy| policy.0 != "TS_LOCATION_REDIRECTION");
        let guest = case
            .items
            .iter()
            .find(|i| i["id"].text() == "gpu.post_setup");
        let extra = Extra {
            admx: Some(terminalserver_admx(&policies)),
            drop: vec![guest.unwrap()["spec_path"].text()],
            ..Default::default()
        };
        let (_, found) = case.image(&old, extra);
        let found = ids(&found);
        for id in [
            &format!("missing:{camera}"),
            &format!("missing:{location}"),
            &format!("off-spec:{location}.policy"),
            "deny.unknown-ts-policy-value",
            "missing:gpu.post_setup",
        ] {
            assert!(found.contains(&id), "{id}: {found:?}");
        }
    }

    #[test]
    fn a_changed_live_payload_is_named() {
        const LEGACY: &str = "Windows/Setup/Scripts/legacy.cmd";
        const KEY: &str = r"HKCU\Software\Microsoft\Windows\CurrentVersion";
        if !have(&["pwsh"]) {
            return;
        }
        let case = Case::live_payload();
        let drivers = Path::new(case.inputs["drivers_dir"].text());
        let add = |key: &str, name: &str, value: i32| {
            format!("reg add \"{KEY}\\{key}\" /v {name} /t REG_DWORD /d {value} /f\n")
        };
        let answer = fs::read_to_string(case.good.join("autounattend.xml")).unwrap();
        let swap = |from: &str, to: &str| {
            assert!(answer.contains(from), "{from}");
            Some(answer.replace(from, to))
        };
        let users = &case.doc["users"];
        let name = |role: &str| format!("<Username>{}</Username>", users[role]["name"]);
        for (path, text, found) in [
            (
                LEGACY,
                Some(add(r"Explorer\Advanced", "TaskbarAl", 0)),
                &["deny.TaskbarAl=0"][..],
            ),
            (
                LEGACY,
                Some(
                    add("Search", "SearchboxTaskbarMode", 1)
                        + &add("Start", "Start_ShowDownloads", 1),
                ),
                &["deny.SearchboxTaskbarMode=1", "deny.Start_ShowDownloads=1"],
            ),
            (
                "autounattend.xml",
                swap(&name("desktop"), &name("service_account")),
                &["users.autologon-service-account"],
            ),
            (
                "autounattend.xml",
                swap("<LogonCount>9999999<", "<LogonCount>1<"),
                &["users.autologon-persistent"],
            ),
            (
                "Program Files/MiOS/windows/mios-gpu-driver.ps1",
                None,
                &["missing:gpu.script"],
            ),
            (
                "Program Files/MiOS/miosd.exe",
                None,
                &["missing:components.miosd"],
            ),
            (
                "Program Files/MiOS/installers/qemu-ga-x86_64.msi",
                None,
                &["missing:guest_tools.qemu_ga"],
            ),
        ] {
            let payload = case.copy();
            match text {
                Some(text) => drop(put(&payload, path, text)),
                None => fs::remove_file(payload.join(path)).unwrap(),
            }
            let (_, seen) = case.rendered(&[&payload, drivers]);
            for id in found {
                assert!(
                    ids(&seen).contains(id),
                    "{path}: {id} not in {:?}",
                    ids(&seen)
                );
            }
        }
        // An answer file of the retired pipeline on its own.
        let old = case.scratch();
        let command = add(r"Explorer\Advanced", "TaskbarAl", 0);
        let text = format!(
            "<unattend xmlns=\"urn:schemas-microsoft-com:unattend\"><settings pass=\"oobeSystem\">\
             <component name=\"Microsoft-Windows-Shell-Setup\"><AutoLogon><Enabled>true</Enabled><LogonCount>1</LogonCount>\
             <Username>mios-sudo</Username><Password><Value>x-not-ssot</Value><PlainText>true</PlainText></Password></AutoLogon>\
             <FirstLogonCommands><SynchronousCommand><CommandLine>cmd /c {}</CommandLine></SynchronousCommand>\
             </FirstLogonCommands></component></settings></unattend>",
            command.trim()
        );
        put(&old, "autounattend.xml", text);
        let (_, seen) = case.rendered(&[&old, drivers]);
        for id in [
            "deny.TaskbarAl=0",
            "users.autologon",
            "users.autologon-service-account",
        ] {
            assert!(ids(&seen).contains(&id), "{id} not in {:?}", ids(&seen));
        }
    }
}
