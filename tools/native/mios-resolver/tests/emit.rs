// AI-hint: Integration tests for the mios-resolver emit bindings: characterization snapshots over vendor and host fixtures, a proptest differential over arbitrary [ports] tables, the CLI goldens of the four layer scenarios, and a typed round trip through the MIOS_* exports.
// AI-related: tools/native/mios-resolver/src/emit.rs, tools/native/mios-resolver/src/names.rs, tools/native/mios-resolver/tests/golden/, tools/check-runtime.py, tests/test-task-2054-golden-trycmd-insta-snapshots.py, tests/test-task-2174-proptest-round-trip-typed.py

mod cli {
    use mios_resolver::emit_json::emit_json;
    use mios_resolver::emit_shell::emit_shell;

    #[test]
    fn repeated_env_projection_keeps_explicit_values_without_recursive_aliases() {
        // Use the shipped generation policy so removing its env exclusion is
        // detected, rather than proving a separate test-only policy correct.
        let vendor: toml::Value =
            toml::from_str(include_str!("../../../../usr/share/mios/mios.toml")).unwrap();
        let mut fixture: toml::Value = toml::from_str(
            "[identity]\nrole = 'operator'\n[env]\nMIOS_CUSTOM = 'literal value'\nMIOS_ENV_CUSTOM = 'explicit env name'\n",
        )
        .unwrap();
        fixture
            .as_table_mut()
            .unwrap()
            .insert("generation".into(), vendor["generation"].clone());
        let scratch = tempfile::tempdir().unwrap();
        let root = scratch.path();
        let config = root.join("vendor.toml");

        for negative_control in [false, true] {
            let mut doc = fixture.clone();
            if negative_control {
                doc["generation"]["walk"]["excluded_sections"]
                    .as_array_mut()
                    .unwrap()
                    .retain(|value| value.as_str() != Some("env"));
            }
            std::fs::write(&config, toml::to_string(&doc).unwrap()).unwrap();
            let mut inherited = std::collections::BTreeMap::<String, String>::new();
            let mut previous = None;
            for generation in 0..3 {
                let output = std::process::Command::new(env!("CARGO_BIN_EXE_mios-resolver"))
                    .env_clear()
                    .envs(&inherited)
                    .env("MIOS_VENDOR_TOML", &config)
                    .env("MIOS_HOST_TOML", root.join("absent-host"))
                    .env("MIOS_USER_TOML", root.join("absent-user"))
                    .env("MIOS_VENDOR_TOML_D", root.join("absent.d"))
                    .env("MIOS_HOST_TOML_D", root.join("absent.d"))
                    .env("MIOS_USER_TOML_D", root.join("absent.d"))
                    .arg("--emit=json")
                    .output()
                    .unwrap();
                assert!(output.status.success(), "{:?}", output);
                let json: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
                inherited = json["exports"]
                    .as_object()
                    .unwrap()
                    .iter()
                    .map(|(key, value)| (key.clone(), value.as_str().unwrap().to_owned()))
                    .collect();
                assert_eq!(inherited["MIOS_IDENTITY_ROLE"], "operator");
                assert_eq!(inherited["MIOS_CUSTOM"], "literal value");
                assert_eq!(inherited["MIOS_ENV_CUSTOM"], "explicit env name");
                let recursive = inherited
                    .keys()
                    .any(|key| key.starts_with("MIOS_ENV_MIOS_"));
                if negative_control {
                    assert!(
                        recursive,
                        "control must reproduce the recursive alias defect"
                    );
                    if generation == 1 {
                        assert!(
                            inherited.len() > previous.unwrap(),
                            "control must add aliases for inherited canonical values"
                        );
                    }
                } else {
                    assert!(
                        !recursive,
                        "projection {generation} introduced recursive aliases"
                    );
                    if let Some(count) = previous {
                        assert_eq!(inherited.len(), count, "stable environment must not grow");
                    }
                }
                previous = Some(inherited.len());
            }
        }
    }

    #[test]
    fn rooted_cli_honors_explicit_vendor_selectors() {
        let scratch = tempfile::tempdir().unwrap();
        let root = scratch.path();
        let vendor = root.join("usr/share/mios/mios.toml");
        std::fs::create_dir_all(vendor.parent().unwrap()).unwrap();
        std::fs::write(&vendor, "[selector_probe]\nvalue = 'root-default'\n").unwrap();
        let alias = root.join("operator.toml");
        std::fs::write(&alias, "[selector_probe]\nvalue = 'operator-alias'\n").unwrap();
        let canonical = root.join("canonical.toml");
        std::fs::write(&canonical, "[selector_probe]\nvalue = 'canonical-vendor'\n").unwrap();

        // A child environment keeps concurrent tests independent of these inputs.
        for cli_root in [false, true] {
            for selector in ["default", "alias", "canonical", "missing"] {
                let mut command = std::process::Command::new(env!("CARGO_BIN_EXE_mios-resolver"));
                command.env_clear().arg("--emit=json");
                command.env("MIOS_HOST_TOML", root.join("absent-host.toml"));
                command.env("MIOS_USER_TOML", root.join("absent-user.toml"));
                if cli_root {
                    command.arg("--root").arg(root);
                } else {
                    command.env("MIOS_TOML_ROOT", root);
                }
                if selector != "default" {
                    command.env("MIOS_TOML", &alias);
                }
                if selector == "canonical" {
                    command.env("MIOS_VENDOR_TOML", &canonical);
                } else if selector == "missing" {
                    command.env("MIOS_TOML", root.join("absent-operator.toml"));
                }
                let output = command.output().unwrap();
                assert!(
                    output.status.success(),
                    "{cli_root}/{selector}: {:?}",
                    output
                );
                let json: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
                let expected = match selector {
                    "alias" => Some("operator-alias"),
                    "canonical" => Some("canonical-vendor"),
                    "missing" => None,
                    _ => Some("root-default"),
                };
                assert_eq!(
                    json["merged"]["selector_probe"]["value"].as_str(),
                    expected,
                    "{cli_root}/{selector}"
                );
            }
        }
    }

    #[test]
    fn user_empty_string_never_overrides_vendor_endpoint() {
        let scratch = tempfile::tempdir().unwrap();
        let root = scratch.path();
        let vendor = root.join("usr/share/mios/mios.toml");
        std::fs::create_dir_all(vendor.parent().unwrap()).unwrap();
        std::fs::write(&vendor, "[ai]\nendpoint = 'http://vendor:1/v1'\n").unwrap();

        let user = root.join(".config/mios/mios.toml");
        std::fs::create_dir_all(user.parent().unwrap()).unwrap();
        std::fs::write(&user, "[ai]\nendpoint = ''\nmodel = 'user-model'\n").unwrap();

        let mut command = std::process::Command::new(env!("CARGO_BIN_EXE_mios-resolver"));
        command.env_clear().arg("--emit=json");
        command.env("MIOS_VENDOR_TOML", &vendor);
        command.env("HOME", root);
        command.env("XDG_CONFIG_HOME", "");
        command.env("MIOS_HOST_TOML", root.join("absent-host.toml"));

        let output = command.output().unwrap();
        assert!(output.status.success(), "{:?}", output);
        let json: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
        assert_eq!(
            json["merged"]["ai"]["endpoint"].as_str(),
            Some("http://vendor:1/v1"),
            "MIOS_AI_ENDPOINT must retain the vendor URL when the user sets an empty string"
        );
        assert_eq!(
            json["exports"]["MIOS_AI_ENDPOINT"].as_str(),
            Some("http://vendor:1/v1"),
            "exports.MIOS_AI_ENDPOINT must be emitted with vendor URL"
        );
        assert_eq!(
            json["merged"]["ai"]["model"].as_str(),
            Some("user-model"),
            "empty XDG_CONFIG_HOME must load the user tier from HOME/.config/mios"
        );
    }

    #[test]
    fn emitters_print_the_values_of_a_document() {
        let role = "[identity]\nrole = \"mini\"\n";
        // A bare-safe word stays unquoted, as Python's shlex.quote leaves it.
        let cases: [(&str, &str, &[&str]); 3] = [
            ("shell", role, &["export MIOS_IDENTITY_ROLE=mini"]),
            ("json", role, &["\"role\": \"mini\""]),
            (
                "shell",
                include_str!("fixtures/vendor_only.toml"),
                &[
                    "export MIOS_IDENTITY_ROLE=mini",
                    "export MIOS_PORTS_HERMES=8080",
                ],
            ),
        ];
        for (format, text, expected) in cases {
            let doc: toml::Value = toml::from_str(text).unwrap();
            let out = match format {
                "shell" => emit_shell(&doc, 0, None),
                _ => emit_json(&doc, 0),
            };
            for want in expected {
                assert!(out.contains(want), "{format}: {want} missing from {out}");
            }
        }
    }

    #[test]
    fn test_miette_error_diagnostic_format() {
        use mios_resolver::error::ResolverError;
        let err = ResolverError::InvalidColorHex {
            key: "accent".to_string(),
            value: "not-a-color".to_string(),
        };
        let display_str = format!("{}", err);
        assert!(display_str.contains("Invalid hex color format"));
        assert!(display_str.contains("accent"));
    }
}

mod differential {
    use mios_resolver::emit_json::emit_json;
    use proptest::prelude::*;

    proptest! {
        #[test]
        fn test_resolver_proptest_valid_ports(
            stack_id in 0i64..10i64,
            port_val in 1000i64..9000i64,
        ) {
            let toml_str = format!(
                "[ports]\nstack_id = {}\nssh = {}\n",
                stack_id, port_val
            );
            let val: toml::Value = toml::from_str(&toml_str).unwrap();
            let json_out = emit_json(&val, stack_id * 10000);
            prop_assert!(json_out.contains("\"ssh\":"));
        }
    }
}

/// The CLI output (stdout and exit code) of the four layer scenarios against
/// tests/golden/. Accept an intended change with
/// `MIOS_GOLDEN_ACCEPT=1 cargo test -p mios-resolver --test emit golden_scenarios`.
mod golden_scenarios {
    use std::path::{Path, PathBuf};
    use std::process::Command;

    fn fixtures() -> PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures")
    }

    /// Run the CLI with every tier pinned explicitly; `None` leaves a tier absent.
    fn run(
        format: &str,
        vendor: &Path,
        vendor_d: Option<&Path>,
        host: Option<&Path>,
        user: Option<&Path>,
    ) -> (i32, String) {
        let scratch = tempfile::tempdir().unwrap();
        let absent = scratch.path().join("absent");
        let out = Command::new(env!("CARGO_BIN_EXE_mios-resolver"))
            .env_clear()
            .env("LC_ALL", "C")
            .env("MIOS_VENDOR_TOML", vendor)
            .env("MIOS_VENDOR_TOML_D", vendor_d.unwrap_or(&absent))
            .env("MIOS_HOST_TOML", host.unwrap_or(&absent))
            .env("MIOS_HOST_TOML_D", &absent)
            .env("MIOS_USER_TOML", user.unwrap_or(&absent))
            .env("MIOS_USER_TOML_D", &absent)
            .arg(format!("--emit={format}"))
            .output()
            .unwrap();
        (
            out.status.code().unwrap_or(-1),
            String::from_utf8(out.stdout).unwrap(),
        )
    }

    fn check(name: &str, code: i32, stdout: &str) {
        assert_eq!(code, 0, "{name}: resolver exited {code}");
        let golden = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("tests/golden")
            .join(format!("{name}.txt"));
        if std::env::var_os("MIOS_GOLDEN_ACCEPT").is_some() {
            std::fs::write(&golden, stdout).unwrap();
            return;
        }
        let want = std::fs::read_to_string(&golden).unwrap_or_else(|_| {
            panic!(
                "missing golden {}; accept with MIOS_GOLDEN_ACCEPT=1",
                golden.display()
            )
        });
        // The key order of the JSON depends on what else a build links in; its values do not.
        let comparable = |text: &str| {
            if name.ends_with("_json") {
                serde_json::from_str(text).expect("the JSON output parses")
            } else {
                serde_json::Value::from(text)
            }
        };
        assert_eq!(
            comparable(stdout),
            comparable(&want),
            "{name}: output deviates from {}",
            golden.display()
        );
    }

    fn scenarios() -> Vec<(&'static str, (i32, String))> {
        let f = fixtures();
        let g = f.join("golden");
        let vendor = f.join("vendor_only.toml");
        let (host, user) = (g.join("host.toml"), g.join("user.toml"));
        let vendor_d = g.join("vendor.d");
        let mut all = Vec::new();
        for fmt in ["install-env", "json"] {
            let tag = fmt.replace('-', "_");
            all.push((
                leak(format!("s1_vendor_only_{tag}")),
                run(fmt, &vendor, None, None, None),
            ));
            all.push((
                leak(format!("s2_host_{tag}")),
                run(fmt, &vendor, None, Some(&host), None),
            ));
            all.push((
                leak(format!("s3_host_user_{tag}")),
                run(fmt, &vendor, None, Some(&host), Some(&user)),
            ));
            all.push((
                leak(format!("s4_fragment_{tag}")),
                run(fmt, &vendor, Some(&vendor_d), None, None),
            ));
        }
        all
    }

    fn leak(s: String) -> &'static str {
        Box::leak(s.into_boxed_str())
    }

    #[test]
    fn four_layer_scenarios_match_their_goldens() {
        for (name, (code, stdout)) in scenarios() {
            check(name, code, &stdout);
        }
    }

    #[test]
    fn overlay_tiers_change_the_result_in_precedence_order() {
        let all = scenarios();
        let get = |n: &str| all.iter().find(|(k, _)| *k == n).unwrap().1 .1.clone();
        let s1 = get("s1_vendor_only_install_env");
        assert!(s1.contains("8080") && !s1.contains("8081"));
        assert!(get("s2_host_install_env").contains("8081"));
        // user wins over host, host over vendor
        let s3 = get("s3_host_user_install_env");
        assert!(s3.contains("8082") && !s3.contains("8081"));
        assert!(get("s4_fragment_install_env").contains("8090"));
    }
}

/// A typed config survives TOML -> MIOS_* shell exports -> typed config.
mod roundtrip {
    use mios_resolver::emit::emit_shell::emit_shell;
    use mios_resolver::names::canonical_name;
    use proptest::prelude::*;
    use std::collections::BTreeMap;

    /// Typed model of one section. Empty strings are excluded on purpose: the
    /// projection drops empty values (an empty field means "unset").
    #[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
    struct Svc {
        label: String,
        port: i64,
        enabled: bool,
        ratio: i64,
    }

    const SECTION: &str = "rtrip";

    fn svc_strategy() -> impl Strategy<Value = Svc> {
        (
            // quotes, spaces, unicode and shell metacharacters, but no `${MIOS_`
            // reference (that is deliberately expanded) and no control characters.
            r#"[A-Za-z0-9 _.:/@'"\\;&|<>*?#~%^-]{1,24}|é[a-z]{1,6}|[a-z]+ [a-z]+"#,
            0i64..=65535,
            any::<bool>(),
            -1_000_000i64..=1_000_000,
        )
            .prop_map(|(label, port, enabled, ratio)| Svc {
                label,
                port,
                enabled,
                ratio,
            })
    }

    fn to_env(cfg: &Svc) -> BTreeMap<String, String> {
        let mut table = toml::map::Map::new();
        table.insert(SECTION.into(), toml::Value::try_from(cfg).unwrap());
        let merged = toml::Value::Table(table);
        let shell = emit_shell(&merged, 0, None);
        let mut env = BTreeMap::new();
        for line in shell.lines() {
            let rest = line.strip_prefix("export ").expect("export line");
            let words = shlex::split(rest).expect("quoted value must parse");
            assert_eq!(words.len(), 1, "one word per export: {line}");
            let (k, v) = words[0].split_once('=').expect("NAME=value");
            env.insert(k.to_string(), v.to_string());
        }
        env
    }

    fn from_env(env: &BTreeMap<String, String>) -> Result<Svc, String> {
        let get = |f: &str| {
            let name = canonical_name(&format!("{SECTION}.{f}"));
            env.get(&name).cloned().ok_or(format!("{name} missing"))
        };
        Ok(Svc {
            label: get("label")?,
            port: get("port")?.parse().map_err(|e| format!("port: {e}"))?,
            enabled: get("enabled")?
                .parse()
                .map_err(|e| format!("enabled: {e}"))?,
            ratio: get("ratio")?.parse().map_err(|e| format!("ratio: {e}"))?,
        })
    }

    proptest! {
        #[test]
        fn typed_config_survives_the_mios_env_projection(cfg in svc_strategy()) {
            let env = to_env(&cfg);
            let back = from_env(&env).map_err(TestCaseError::fail)?;
            // Field-wise first so a failure shrinks to and names the minimal field.
            prop_assert_eq!(&back.label, &cfg.label, "field label degraded");
            prop_assert_eq!(back.port, cfg.port, "field port degraded");
            prop_assert_eq!(back.enabled, cfg.enabled, "field enabled degraded");
            prop_assert_eq!(back.ratio, cfg.ratio, "field ratio degraded");
            prop_assert_eq!(back, cfg);
        }
    }

    #[test]
    fn a_degraded_projection_is_detected() {
        let cfg = Svc {
            label: "a b".into(),
            port: 1,
            enabled: true,
            ratio: 0,
        };
        let mut env = to_env(&cfg);
        env.insert(canonical_name(&format!("{SECTION}.label")), "a_b".into());
        assert_ne!(from_env(&env).unwrap(), cfg);
        env.remove(&canonical_name(&format!("{SECTION}.port")));
        assert!(from_env(&env).is_err());
    }
}
