// AI-hint: `miosd security status`: one report of which security features are really in force, measured from the kernel, systemd, the boot-chain verifier and bootc. It enforces nothing; mios-security-report.timer writes it after boot and daily.
// AI-related: usr/libexec/mios/mios-boot-chain-verify, usr/lib/containers/policy.json, usr/lib/systemd/system/mios-security-report.service

use super::{config_watch, flag, gpu_wipe, isolation, strings, table, tool};
use serde::Serialize;
use serde_json::Value as Json;
use std::path::Path;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum State {
    /// In force, as measured.
    On,
    /// It records or logs, and blocks nothing.
    LogOnly,
    /// Switched off in mios.toml, or never set up here.
    Off,
    /// It should work here and does not.
    Problem,
    /// This host gives no way to tell.
    Unknown,
}

#[derive(Debug, Serialize)]
pub struct Feature {
    pub name: &'static str,
    pub state: State,
    pub detail: String,
}

type Found = (State, String);

fn boot_chain() -> Found {
    // The verifier exits 0 for a report whatever it measured.
    let text = match tool(
        "/usr/libexec/mios/mios-boot-chain-verify",
        &["report", "--json"],
        "",
    ) {
        Ok(t) => t,
        Err(e) => return (State::Problem, e),
    };
    match serde_json::from_str::<Json>(&text) {
        Ok(rep) => judge_boot_chain(&rep),
        Err(e) => (
            State::Problem,
            format!("the boot-chain verifier printed no report: {e}"),
        ),
    }
}

fn judge_boot_chain(rep: &Json) -> Found {
    let parts: Vec<String> = rep["boundaries"]
        .as_object()
        .into_iter()
        .flatten()
        .map(|(name, b)| format!("{name} {}", b["status"].as_str().unwrap_or("?")))
        .collect();
    let state = match rep["verdict"].as_str() {
        Some("pass") => State::On,
        Some("fail") => State::Problem,
        Some("substrate-only") => State::Off,
        _ => State::Unknown,
    };
    let lead = if state == State::Off {
        "not an image-booted machine; "
    } else {
        ""
    };
    (state, format!("{lead}{}", parts.join(", ")))
}

/// The rule policy.json applies to an image: the longest matching scope, else the default.
fn policy_type(policy: &Json, image: &str) -> String {
    let bare = image.split('@').next().unwrap_or(image);
    let rows = policy["transports"]["docker"]
        .as_object()
        .into_iter()
        .flatten()
        .filter(|(scope, _)| {
            bare.strip_prefix(scope.as_str())
                .is_some_and(|rest| rest.is_empty() || rest.starts_with(['/', ':']))
        })
        .max_by_key(|(scope, _)| scope.len())
        .map_or(&policy["default"], |(_, rows)| rows);
    rows[0]["type"].as_str().unwrap_or("none").to_string()
}

fn image_signature(online: bool) -> Found {
    let text = match tool("bootc", &["status", "--json"], "") {
        Ok(t) => t,
        Err(e) => return (State::Unknown, e),
    };
    let booted =
        serde_json::from_str::<Json>(&text).unwrap_or_default()["status"]["booted"]["image"].take();
    let (Some(image), Some(digest)) = (
        booted["image"]["image"].as_str(),
        booted["imageDigest"].as_str(),
    ) else {
        return (State::Off, "this machine did not boot from an image".into());
    };
    if booted["image"]["transport"]
        .as_str()
        .is_some_and(|t| t != "registry")
    {
        return (
            State::Off,
            format!("{image} was built on this machine or a peer, so it has no registry signature"),
        );
    }
    // /etc is what containers/image reads.
    let rule = std::fs::read_to_string("/etc/containers/policy.json")
        .ok()
        .and_then(|t| serde_json::from_str::<Json>(&t).ok())
        .map_or("unreadable".to_string(), |p| policy_type(&p, image));
    let enforced = !booted["image"]["signature"].is_null() && rule == "sigstoreSigned";
    let mut detail = format!("{image}: policy {rule}, checked on upgrade: {enforced}");
    if !online {
        let state = if enforced { State::On } else { State::Off };
        return (state, format!("{detail}; signature not looked up"));
    }
    let name = image
        .rsplit_once(':')
        .filter(|(_, tag)| !tag.contains('/'))
        .map_or(image, |(n, _)| n);
    let target = format!("{name}@{digest}");
    let keys: Vec<_> = std::fs::read_dir("/usr/share/pki/containers")
        .into_iter()
        .flatten()
        .flatten()
        .map(|e| e.path().display().to_string())
        .filter(|p| p.ends_with(".pub"))
        .collect();
    let mut errors = Vec::new();
    for key in &keys {
        match tool(
            "cosign",
            &["verify", "--key", key, "--output", "json", &target],
            "",
        ) {
            Ok(_) => {
                let state = if enforced { State::On } else { State::LogOnly };
                return (state, format!("{detail}; signed by {key}"));
            }
            Err(e) => errors.push(e.lines().next().unwrap_or_default().to_string()),
        }
    }
    detail += &format!("; no valid MiOS signature found ({})", errors.join("; "));
    (State::Problem, detail)
}

fn attestation() -> Found {
    let ready = "/usr/share/doc/mios/keylime-ready";
    if active("mios-attest.service") {
        (State::On, "the attestation service is running".into())
    } else if Path::new(ready).exists() {
        (
            State::Problem,
            "the attestation service is set up and not running".into(),
        )
    } else {
        (
            State::Off,
            "no machine proves its boot state to another: the service waits for Keylime".into(),
        )
    }
}

fn isolation_state(doc: &toml::Value) -> Result<Found, String> {
    let want = isolation::parse(doc)?;
    let Some(have) = isolation::loaded()? else {
        return Ok(match (want.mode, isolation::impossible()) {
            (isolation::Mode::Off, _) => (State::Off, "switched off".into()),
            (isolation::Mode::Observe, Some(why)) => (State::Off, why.into()),
            (isolation::Mode::Enforce, Some(why)) => (State::Problem, why.into()),
            _ => (
                State::Problem,
                "switched on, but the kernel holds no rules".into(),
            ),
        });
    };
    let outside: Vec<String> = have
        .outside
        .iter()
        .map(|(s, n)| format!("{s} {n}"))
        .collect();
    let state = if have.covered == 0 {
        State::Problem
    } else if have.enforcing {
        State::On
    } else {
        State::LogOnly
    };
    Ok((
        state,
        format!(
            "{} of {} services covered; connections outside the matrix: {}",
            have.covered,
            want.allow.len(),
            if outside.is_empty() {
                "none".into()
            } else {
                outside.join(", ")
            }
        ),
    ))
}

fn config_watch_state(doc: &toml::Value) -> Result<Found, String> {
    let on = flag(
        table(doc, "security.config_watch")?,
        "security.config_watch",
        "enable",
    )?;
    if !on {
        return Ok((State::Off, "switched off".into()));
    }
    // The same test as mios-config-watch.service; the kernel refuses audit rules from inside one.
    if tool("systemd-detect-virt", &["--container"], "").is_ok() {
        return Ok((
            State::Off,
            "not possible here: only the machine that hosts this system can watch files".into(),
        ));
    }
    let (held, silenced) = config_watch::loaded()?;
    if held == 0 || silenced {
        return Ok((
            State::Problem,
            format!("{held} rules loaded, silenced by task,never: {silenced}"),
        ));
    }
    let today: usize = config_watch::changes("today")?.values().sum();
    Ok((
        State::LogOnly,
        format!("{held} rules loaded, {today} changes recorded today"),
    ))
}

fn gpu_state(doc: &toml::Value) -> Result<Found, String> {
    let on = flag(
        table(doc, "security.gpu_wipe")?,
        "security.gpu_wipe",
        "enable",
    )?;
    let gpus = gpu_wipe::gpus();
    if gpus.is_empty() {
        return Ok((State::Off, "no GPU".into()));
    }
    let mut state = if on { State::On } else { State::Off };
    let mut parts = Vec::new();
    for (node, driver) in gpus {
        if driver == "amdgpu" {
            parts.push(format!("{node}: wiped when an AI service stops: {on}"));
            continue;
        }
        let (outcome, detail) = gpu_wipe::driver_note(&driver);
        match outcome {
            gpu_wipe::Outcome::DriverClears => {}
            gpu_wipe::Outcome::HostOwns if state != State::Problem => state = State::Off,
            gpu_wipe::Outcome::HostOwns => {}
            _ => state = State::Problem,
        }
        parts.push(format!("{node}: {detail}"));
    }
    Ok((state, parts.join("; ")))
}

fn active(unit: &str) -> bool {
    tool("systemctl", &["is-active", unit], "").is_ok()
}

/// Someone switched the unit off on purpose, as MiOS does for these on WSL.
fn masked(unit: &str) -> bool {
    tool(
        "systemctl",
        &["show", "--value", "-p", "LoadState", unit],
        "",
    )
    .is_ok_and(|s| s.trim() == "masked")
}

fn judge_down(down: &[(&str, bool)]) -> Found {
    let names = |want: bool| {
        let v: Vec<_> = down
            .iter()
            .filter(|(_, m)| *m == want)
            .map(|(u, _)| *u)
            .collect();
        v.join(", ")
    };
    let (stopped, masked) = (names(false), names(true));
    match (stopped.is_empty(), masked.is_empty()) {
        (true, _) => (
            State::Off,
            format!("switched off on this machine (masked): {masked}"),
        ),
        (false, true) => (State::Problem, format!("not running: {stopped}")),
        (false, false) => (
            State::Problem,
            format!("not running: {stopped}; masked: {masked}"),
        ),
    }
}

fn services(doc: &toml::Value) -> Result<Found, String> {
    let units = strings(table(doc, "security")?, "security", "enable_units")?;
    let down: Vec<(&str, bool)> = units
        .iter()
        .map(String::as_str)
        .filter(|u| !active(u))
        .map(|u| (u, masked(u)))
        .collect();
    Ok(if down.is_empty() {
        let note = match super::program_list::observing() {
            true => "; the program allow-list (fapolicyd) only records",
            false => "",
        };
        (State::On, format!("{} running{note}", units.join(", ")))
    } else {
        judge_down(&down)
    })
}

fn report(doc: &toml::Value, online: bool) -> Vec<Feature> {
    let or_problem = |r: Result<Found, String>| r.unwrap_or_else(|e| (State::Problem, e));
    [
        ("boot chain", boot_chain()),
        ("image signature", image_signature(online)),
        ("attestation", attestation()),
        ("container isolation", or_problem(isolation_state(doc))),
        ("settings watch", or_problem(config_watch_state(doc))),
        ("gpu memory wipe", or_problem(gpu_state(doc))),
        ("security services", or_problem(services(doc))),
    ]
    .into_iter()
    .map(|(name, (state, detail))| Feature {
        name,
        state,
        detail,
    })
    .collect()
}

pub fn run(
    doc: &toml::Value,
    json: bool,
    write: Option<&Path>,
    online: bool,
) -> Result<i32, String> {
    let features = report(doc, online);
    let text = serde_json::to_string_pretty(&features).map_err(|e| e.to_string())?;
    if let Some(path) = write {
        std::fs::write(path, format!("{text}\n"))
            .map_err(|e| format!("{}: {e}", path.display()))?;
    }
    if json {
        println!("{text}");
        return Ok(0);
    }
    for f in &features {
        println!(
            "{:<20} {:<9} {}",
            f.name,
            format!("{:?}", f.state),
            f.detail
        );
    }
    Ok(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_longest_policy_scope_wins() {
        let p: Json = serde_json::from_str(
            r#"{"default":[{"type":"reject"}],"transports":{"docker":{
            "ghcr.io/mios":[{"type":"sigstoreSigned"}],"ghcr.io/mios/open":[{"type":"insecureAcceptAnything"}]}}}"#,
        )
        .expect("json");
        assert_eq!(
            policy_type(&p, "ghcr.io/mios/mios:latest"),
            "sigstoreSigned"
        );
        assert_eq!(
            policy_type(&p, "ghcr.io/mios/open:1"),
            "insecureAcceptAnything"
        );
        assert_eq!(policy_type(&p, "ghcr.io/mios-other/x"), "reject");
        assert_eq!(policy_type(&Json::Null, "x"), "none");
    }

    #[test]
    fn a_masked_service_is_off_and_a_stopped_one_is_a_problem() {
        assert_eq!(judge_down(&[("a", true), ("b", true)]).0, State::Off);
        assert_eq!(judge_down(&[("a", false)]).0, State::Problem);
        let (state, detail) = judge_down(&[("a", true), ("b", false)]);
        assert_eq!(state, State::Problem);
        assert_eq!(detail, "not running: b; masked: a");
    }

    #[test]
    fn an_unmeasured_boot_chain_is_never_on() {
        let judge =
            |v: &str| judge_boot_chain(&serde_json::json!({"verdict": v, "boundaries": {}})).0;
        assert_eq!(judge("pass"), State::On);
        assert_eq!(judge("fail"), State::Problem);
        assert_eq!(judge("degraded"), State::Unknown);
        assert_eq!(judge("substrate-only"), State::Off);
        assert_eq!(judge_boot_chain(&Json::Null).0, State::Unknown);
    }
}
