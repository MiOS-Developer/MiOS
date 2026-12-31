// AI-hint: Tests of what mios-unit-gen adds to a declared unit: the [security.sandbox_baseline] directives and the shared [unit_bases] ones.
// AI-related: usr/share/mios/mios.toml, tools/native/mios-unit-gen/src/lib.rs, tools/native/mios-unit-gen/src/unit_bases.rs
#![allow(clippy::panic, clippy::type_complexity)]
fn shipped(path: &str) -> String {
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../..");
    std::fs::read_to_string(root.join(path)).unwrap_or_else(|e| panic!("{path}: {e}"))
}
fn ssot() -> String {
    shipped("usr/share/mios/mios.toml")
}

/// The sandbox baseline reaches confined long-running services only, and a unit relaxes it key by key.
#[test]
fn from_test_sandbox_baseline_is_baked_in_and_relaxed_per_key() {
    let shipped: toml::Value = toml::from_str(&ssot()).unwrap();
    let mut on = shipped["security"]["sandbox_baseline"].clone();
    assert_eq!(on["enabled"].as_bool(), Some(false), "off as shipped");
    let lines: Vec<String> = on["directives"].clone().try_into().unwrap();
    for wanted in [
        "NoNewPrivileges=yes",
        "ProtectSystem=strict",
        "ProtectHome=yes",
        "PrivateTmp=yes",
        "SystemCallFilter=@system-service",
        "RestrictAddressFamilies=AF_UNIX AF_INET AF_INET6",
        "CapabilityBoundingSet=",
    ] {
        assert!(lines.iter().any(|l| l == wanted), "{wanted}");
    }
    let off = format!(
        "[security.sandbox_baseline]\n{}",
        toml::to_string(&on).unwrap()
    );
    on["enabled"] = true.into();
    let on = format!(
        "[security.sandbox_baseline]\n{}",
        toml::to_string(&on).unwrap()
    );
    let render = |head: &str, name: &str, body: &str| {
        let doc = format!("{head}[units.\"{name}\".Service]\nExecStart = \"/x\"\n{body}");
        mios_unit_gen::render_units(&doc).unwrap()[name].clone()
    };
    let relax = |keys: &str| {
        let body = format!("[units.\"a.service\".Service.sandbox]\n{keys}");
        render(&on, "a.service", &body)
    };
    let without = |out: &str, key: &str| {
        for line in lines.iter().filter(|l| !l.starts_with(key)) {
            assert!(out.contains(&format!("{line}\n")), "{line} in {out}");
        }
    };
    without(&render(&on, "a.service", ""), "none");

    let out = relax("ProtectHome = \"\"\nReadWritePaths = \"/etc/mios /var/lib/mios\"\n");
    without(&out, "ProtectHome");
    assert!(!out.contains("ProtectHome"));
    assert!(out.contains("ReadWritePaths=/etc/mios /var/lib/mios\n"));
    let out = relax("NoNewPrivileges = \"no\"\nCapabilityBoundingSet = \"CAP_NET_BIND_SERVICE\"\n");
    assert!(out.contains("NoNewPrivileges=no\n") && !out.contains("NoNewPrivileges=yes"));
    assert!(out.contains("CapabilityBoundingSet=CAP_NET_BIND_SERVICE\n"));
    let out = render(&on, "a.service", "ProtectSystem = \"full\"\n");
    assert!(out.contains("ProtectSystem=full\n") && out.matches("ProtectSystem").count() == 1);

    let roster = format!("[security.privileged_units]\nunconfined = [\"a.service\"]\n{on}");
    for (head, name, body) in [
        (&off, "a.service", ""),
        (&on, "a.service", "Type = \"oneshot\"\n"),
        (&on, "a.service.d/10.conf", ""),
        (&roster, "a.service", ""),
    ] {
        assert!(
            !render(head, name, body).contains("NoNewPrivileges"),
            "{name} {body}"
        );
    }

    let mut doc = shipped;
    let worker = |doc: &toml::Value| {
        mios_unit_gen::render_units(&toml::to_string(doc).unwrap()).unwrap()
            ["hermes-worker.service"]
            .clone()
    };
    let before = worker(&doc);
    doc["security"]["sandbox_baseline"]["enabled"] = true.into();
    assert_eq!(
        before,
        worker(&doc),
        "the worker already declares its own sandbox"
    );
}

/// Units of one family take their common directives from one base: changing it there changes them all.
#[test]
fn from_test_shipped_unit_bases_reach_every_unit_of_the_family() {
    let families: [(&str, &[&str], &[(&str, &str)]); 3] = [
        (
            "gpu-detector",
            &[
                "mios-gpu-amd",
                "mios-gpu-detect",
                "mios-gpu-intel",
                "mios-gpu-nvidia",
                "mios-gpu-pv-detect",
                "mios-gpu-status",
                "mios-cdi-detect",
            ],
            &[("Service", "Type"), ("Service", "RemainAfterExit")],
        ),
        (
            "perms-fixer",
            &["mios-libexec-perms", "mios-additionalimagestores-perms"],
            &[
                ("Unit", "After"),
                ("Service", "NoNewPrivileges"),
                ("Service", "ProtectSystem"),
                ("Service", "Type"),
                ("Service", "RemainAfterExit"),
            ],
        ),
        (
            "wsl-oneshot",
            &[
                "mios-wsl-init",
                "mios-wsl-runtime-dir",
                "mios-wsl-interop-priority",
                "mios-wsl-early",
            ],
            &[("Unit", "ConditionVirtualization"), ("Service", "Type")],
        ),
    ];
    let mut doc: toml::Value = toml::from_str(&ssot()).unwrap();
    let strict = &doc["unit_bases"]["perms-fixer"]["Service"]["NoNewPrivileges"];
    assert_eq!(strict.as_str(), Some("yes"));

    // The shipped files say the same, as do all drop-ins and one unit of each other kind.
    let system = mios_unit_gen::project_units(&ssot()).unwrap();
    let user = mios_unit_gen::project_user_units(&ssot()).unwrap();
    let others = [
        "mios-podman-gc.timer",
        "mios-storage-link.service",
        "mios-ras-check.service",
        "mios-ras-check.timer",
        "mios-firstboot.target",
    ];
    let named = families.iter().flat_map(|(_, units, _)| units.iter());
    let mut names: Vec<String> = named.map(|unit| format!("{unit}.service")).collect();
    names.extend(others.map(String::from));
    names.extend(system.keys().filter(|n| n.contains(".d/")).cloned());
    let system = names.iter().map(|name| ("system", name, &system[name]));
    let user = user.iter().filter(|(name, _)| name.contains(".d/"));
    for (scope, name, body) in system.chain(user.map(|(name, body)| ("user", name, body))) {
        let says = |text: &str| -> Vec<String> {
            let prose = |line: &&str| line.starts_with('#') || line.starts_with("Documentation=");
            text.lines()
                .filter(|l| !prose(l))
                .map(String::from)
                .collect()
        };
        let file = shipped(&format!("usr/lib/systemd/{scope}/{name}"));
        assert_eq!(says(body), says(&file), "{scope} {name}");
    }

    let shipped = mios_unit_gen::render_units(&ssot()).unwrap();
    for (base, units, keys) in families {
        for unit in units {
            let body = &shipped[&format!("{unit}.service")];
            assert!(
                body.contains("\nType=oneshot\n") && body.contains("\nRemainAfterExit=yes\n"),
                "{unit}: {body}"
            );
        }
        for (section, key) in keys {
            doc["unit_bases"][base][section][key] = format!("probe-{key}").into();
        }
        let service = doc["unit_bases"][base]["Service"].as_table_mut().unwrap();
        service.insert("PrivateDevices".into(), true.into());
    }
    let probed = mios_unit_gen::render_units(&toml::to_string(&doc).unwrap()).unwrap();
    for (_, units, keys) in families {
        for unit in units {
            let body = &probed[&format!("{unit}.service")];
            assert!(body.contains("PrivateDevices=yes\n"), "{unit}: {body}");
            for (_, key) in keys {
                assert!(
                    body.contains(&format!("\n{key}=probe-{key}\n")),
                    "{unit} {key}: {body}"
                );
                assert_eq!(
                    body.matches(&format!("\n{key}=")).count(),
                    1,
                    "{unit} {key}"
                );
            }
        }
    }
    assert!(probed["mios-wsl-early.service"].contains("[Install]\nWantedBy=sysinit.target\n"));
    assert!(probed["mios-wsl-init.service"].contains("[Install]\nWantedBy=multi-user.target\n"));

    for key in ["base", "extends"] {
        let bad = format!(
            "[unit_bases.a.Service]\nType = \"oneshot\"\n[units.\"x.service\"]\n{key} = \"nope\"\n"
        );
        let why = mios_unit_gen::render_units(&bad).unwrap_err().to_string();
        assert!(
            why.contains("unknown unit base") && why.contains("nope"),
            "{why}"
        );
    }
}
