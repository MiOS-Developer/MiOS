// AI-hint: Tests of the hardware tools.
// AI-related: src/mios-rs/mios-tests/src/support.rs, src/mios-rs/mios-tests/src/audio_video_gpu.rs, src/mios-rs/mios-runtime/src/port/powerd.rs
use crate::support::*;
use serde_json::{json, Value};
use std::{error::Error, fs};

/// Fails unless the state has every one of these values.
fn reports(state: &Value, wanted: Value) -> Check {
    for (key, want) in wanted.as_object().unwrap() {
        if state[key] != *want {
            return Err(format!("{key} is {}, expected {want}", state[key]).into());
        }
    }
    Ok(())
}

pub const CASES: &[Case] = &[
    (
        "powerd saves power on battery and undoes it on mains",
        || {
            let dir = tempfile::tempdir()?;
            let root = dir.path();
            let put = |path: &str, value: &str| write(&root.join(path), &format!("{value}\n"));
            let supply = |online, status| {
                put("sys/class/power_supply/ACAD/online", online);
                put("sys/class/power_supply/BAT0/status", status);
            };
            put("sys/class/power_supply/ACAD/type", "Mains");
            put("sys/class/power_supply/BAT0/type", "Battery");
            put("sys/class/power_supply/BAT0/capacity", "85");
            supply("1", "Charging");
            let cpu = |n, file| format!("sys/devices/system/cpu/cpu{n}/cpufreq/{file}");
            let (epp, governor) = ("energy_performance_preference", "scaling_governor");
            for n in 0..4 {
                put(&cpu(n, epp), "balance_performance");
                put(&cpu(n, governor), "performance");
            }
            let every_cpu_has = |want: [&str; 2]| {
                for n in 0..4 {
                    let got =
                        [epp, governor].map(|f| fs::read_to_string(root.join(cpu(n, f))).unwrap());
                    assert_eq!(got.each_ref().map(|text| text.trim()), want, "cpu{n}");
                }
            };

            // Of the two training containers only one runs, so only that one is paused.
            let bin = root.join("bin");
            let podman = "#!/bin/sh\n[ \"$1\" = container ] || echo \"$*\" >>\"${0%/*}/log\"\n\
                      [ \"$1 $5\" != 'container mios-finetune' ] || echo running\n";
            stand_in(&bin, "podman", podman);
            let asked = || fs::read_to_string(bin.join("log")).unwrap_or_default();
            // Every call is a new process that knows the last one only by the state file.
            let powerd = |args: &[&str]| -> Result<Value, Box<dyn Error>> {
                let (root, file) = (root.to_str().unwrap(), root.join("run/state.json"));
                let state = [
                    "--json",
                    "--sysfs-root",
                    root,
                    "--state-file",
                    file.to_str().unwrap(),
                ];
                let out = miosd("powerd.py")
                    .args(state)
                    .args(args)
                    .path_first(&bin)
                    .ok()?;
                Ok(serde_json::from_str(&out)?)
            };
            let paused = json!(["mios-finetune", "mios-embed-backfill"]);
            let battery = json!({"power_source": "BATTERY", "ac_online": false, "cpu_epp": "power",
            "governor": "powersave", "active_model_tier": "light_3b", "gpu_power_state": "low",
            "battery_pct": 85, "battery_status": "Discharging", "paused_containers": paused});
            let mains = json!({"power_source": "AC", "ac_online": true, "cpu_epp": "balance_performance",
            "governor": "performance", "active_model_tier": "heavy", "gpu_power_state": "high",
            "battery_pct": 85, "battery_status": "Charging", "paused_containers": []});

            reports(&powerd(&["--status"])?, mains.clone())?;
            supply("0", "Discharging");
            let unplugged = powerd(&["--status"])?;
            reports(&unplugged, battery.clone())?;
            every_cpu_has(["power", "powersave"]);
            // Nothing changed since, so the next process takes the saved state over and does nothing.
            assert_eq!(powerd(&["--status"])?, unplugged);
            assert_eq!(asked(), "pause mios-finetune\n");

            supply("1", "Charging");
            reports(&powerd(&["--status"])?, mains.clone())?;
            every_cpu_has(["balance_performance", "performance"]);
            has(
                &asked(),
                &["unpause mios-finetune\n", "unpause mios-embed-backfill\n"],
            )?;

            // Told instead of polled. A mock run reports the same but touches neither CPU nor container.
            reports(&powerd(&["--set-state", "dc"])?, battery.clone())?;
            reports(&powerd(&["--set-state", "ac"])?, mains.clone())?;
            let before = asked();
            for (args, mut want) in [
                (&["--mock", "--set-state", "dc"][..], battery),
                (&["--mock", "--status"], mains),
            ] {
                // It knows neither the battery nor the saved state.
                want["battery_pct"] = json!(100);
                if args.contains(&"--status") {
                    want["battery_status"] = json!("Full");
                }
                reports(&powerd(args)?, want)?;
            }
            every_cpu_has(["balance_performance", "performance"]);
            assert_eq!(asked(), before);
            Ok(())
        },
    ),
    ("system services may use every core", || {
        // The inference lanes live in system.slice, so a core list there confines them on any machine.
        let units = setting(&["units"]).as_table().unwrap();
        for (name, unit) in units.iter().filter(|u| u.0.starts_with("system.slice")) {
            let cores = unit.get("Slice").and_then(|slice| slice.get("AllowedCPUs"));
            if cores.is_some_and(|cores| cores.as_str() != Some("")) {
                return Err(format!("[units.\"{name}\"] sets AllowedCPUs").into());
            }
        }
        let set: Vec<_> = files(r"/systemd/system/system\.slice(\.d/|$)")
            .into_iter()
            .flat_map(|path| unit_values(text(path), "Slice", "AllowedCPUs"))
            .collect();
        assert_eq!(set, [""], "one drop-in clears the list and none sets it");
        Ok(())
    }),
];
