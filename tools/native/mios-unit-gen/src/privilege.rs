// AI-hint: Law 6 privilege gate for generated .service units: a root/unconfined service must be on [security.privileged_units].
//! Privilege roster gate for `[units."*.service".Service]` (task_1980).
//!
//! The `.service` counterpart of `check_quadlet_privilege`: a unit whose
//! `[Service]` runs as root (no `User=`, or `User=root`/`0`) must be named in
//! `[security.privileged_units]` -- `root` (justified, new work), `unconfined`,
//! or `legacy_root` (the shrink-only baseline). Enforcement is on only when the
//! SSOT declares a `root` roster, so a bare fragment still renders.

use crate::UnitGenError;
use serde::Deserialize;

#[derive(Deserialize, Debug, Clone, Default)]
pub struct PrivilegeRoster {
    pub root: Option<Vec<String>>,
    pub unconfined: Option<Vec<String>>,
    pub legacy_root: Option<Vec<String>>,
}

impl PrivilegeRoster {
    fn enforced(&self) -> bool {
        self.root.is_some()
    }

    fn lists(&self, unit: &str) -> bool {
        [&self.root, &self.unconfined, &self.legacy_root]
            .iter()
            .any(|l| l.as_ref().is_some_and(|v| v.iter().any(|n| n == unit)))
    }
}

/// Refuse an unlisted root `.service`. Drop-ins and non-service units pass.
pub fn check_root_service(
    unit: &str,
    sections: &toml::map::Map<String, toml::Value>,
    roster: &PrivilegeRoster,
) -> Result<(), UnitGenError> {
    if !roster.enforced() || !unit.ends_with(".service") {
        return Ok(());
    }
    let Some(service) = sections.get("Service").and_then(|v| v.as_table()) else {
        return Ok(());
    };
    let user = service.get("User").and_then(|v| v.as_str()).unwrap_or("");
    if !matches!(user, "" | "root" | "0") || roster.lists(unit) {
        return Ok(());
    }
    Err(UnitGenError::GoldenMaster(format!(
        "{unit}: runs as root but is absent from [security.privileged_units] \
         (root / unconfined / legacy_root); add it to `root` with a justification or set User="
    )))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn run(body: &str, roster: &str) -> Result<(), UnitGenError> {
        let v: toml::Value = toml::from_str(body).unwrap();
        let r: PrivilegeRoster = toml::from_str(roster).unwrap();
        let t = v["units"]["a.service"].as_table().unwrap().clone();
        check_root_service("a.service", &t, &r)
    }
    const ROOT: &str = "[units.\"a.service\".Service]\nExecStart=\"/x\"\n";

    #[test]
    fn unlisted_root_is_refused_listed_and_user_pass() {
        assert!(run(ROOT, "root=[\"b.service\"]").is_err());
        assert!(run(ROOT, "root=[\"a.service\"]").is_ok());
        assert!(run(ROOT, "root=[]\nlegacy_root=[\"a.service\"]").is_ok());
        let u = "[units.\"a.service\".Service]\nUser=\"mios\"\n";
        assert!(run(u, "root=[]").is_ok());
        assert!(run(ROOT, "").is_ok());
    }

    #[test]
    fn a_user_unit_is_not_root_but_the_same_system_unit_is() {
        let ssot = |table: &str| {
            format!(
                "[security.privileged_units]\nroot=[]\n[{table}.\"a.service\".Service]\nExecStart=\"/x\"\n"
            )
        };
        assert!(crate::render_user_units(&ssot("user_units")).is_ok());
        assert!(crate::render_units(&ssot("units")).is_err());
    }
}
