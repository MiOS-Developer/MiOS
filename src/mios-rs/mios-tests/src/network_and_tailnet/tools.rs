// AI-hint: Tests of the smaller network tools.
// AI-related: src/mios-rs/mios-tests/src/network_and_tailnet.rs, usr/share/mios/mios.toml
use crate::support::*;

/// The pod members nothing installs, each with whether its pod would start it.
fn off_by_default(containers: &toml::Table) -> Vec<(&str, bool)> {
    let look = |spec: &toml::Value| {
        let container = spec.get("Container")?;
        container.get("Pod")?;
        let wanted_by = spec.get("Install")?.get("WantedBy")?.as_str()?;
        let held = container.get("StartWithPod").and_then(|v| v.as_str()) == Some("false");
        wanted_by.is_empty().then_some(!held)
    };
    containers
        .iter()
        .filter_map(|(name, spec)| Some((name.as_str(), look(spec)?)))
        .collect()
}

pub(super) const CASES: &[Case] = &[(
    // Quadlet adds every member to its pod's Wants= unless StartWithPod=false.
    "a container that is off by default is not started by its pod",
    || {
        let containers = setting(&["containers"]).as_table().unwrap();
        let off = off_by_default(containers);
        assert!(off.contains(&("mios-node-container", false)), "{off:?}");
        assert!(off.iter().all(|(_, starts)| !starts), "{off:?}");

        let mut broken = containers.clone();
        broken["mios-node-container"]["Container"]
            .as_table_mut()
            .unwrap()
            .remove("StartWithPod");
        assert!(off_by_default(&broken).contains(&("mios-node-container", true)));
        Ok(())
    },
)];
