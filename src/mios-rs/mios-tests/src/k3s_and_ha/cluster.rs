// AI-hint: Tests: cluster settings, pods, volumes and front doors, as one table of cases.
// AI-related: src/mios-rs/mios-tests/src/support.rs
use crate::support::*;
use serde_json::Value as Json;
use std::{fs, path::Path};
use toml::{Table, Value};

const SSOT: &str = "usr/share/mios/mios.toml";
const PROJECTOR: &str = "/usr/libexec/mios/mios-k3s-cluster-config";

fn keys(path: &[&str]) -> Vec<&'static str> {
    let table = setting(path).as_table().unwrap();
    table.keys().map(String::as_str).collect()
}
fn word(path: &[&str]) -> &'static str {
    setting(path).as_str().unwrap()
}
/// Reads the shipped settings and `host` as this machine's own file.
fn hosted(run: Run, host: &Path) -> Run {
    run.env("MIOS_VENDOR_TOML", repo().join(SSOT))
        .env("MIOS_VENDOR_TOML_D", "/nonexistent")
        .env("MIOS_HOST_TOML", host)
        .env("MIOS_HOST_TOML_D", "/nonexistent")
}
fn listing(dir: &Path) -> Vec<String> {
    let mut names: Vec<_> = fs::read_dir(dir)
        .unwrap()
        .map(|entry| entry.unwrap().file_name().into_string().unwrap())
        .collect();
    names.sort();
    names
}

/// Whether KEY in [SECTION] of a unit, or of the k3s container's settings, holds this word.
fn holds(unit: &str, section: &str, key: &str, wanted: &str) -> bool {
    let shipped = match unit {
        "mios-k3s" => match setting(&["containers", unit, section, key]) {
            Value::Array(all) => all.iter().filter_map(Value::as_str).collect(),
            one => vec![one.as_str().unwrap()],
        },
        _ => unit_values(
            text(&format!("usr/lib/systemd/system/{unit}")),
            section,
            key,
        ),
    };
    shipped
        .iter()
        .any(|line| line.split_whitespace().any(|word| word == wanted))
}

/// What the volume generator writes for this [k3s].volume; `pinned` means the administrator mounts /var/lib/rancher.
fn volume(
    value: &str,
    pinned: bool,
    out: &Path,
) -> Result<Vec<String>, Box<dyn std::error::Error>> {
    let host = out.with_extension("toml");
    write(&host, &format!("[k3s]\nvolume = {value:?}\n"));
    fs::create_dir(out)?;
    let start = "import os, runpy, sys
pinned, program, sys.argv = sys.argv[1] == 'true', sys.argv[2], sys.argv[2:]
os.path.lexists = lambda path: pinned and path == '/etc/systemd/system/var-lib-rancher.mount'
runpy.run_path(program, run_name='__main__')";
    let pinned = pinned.to_string();
    let program = "usr/lib/systemd/system-generators/mios-k3s-volume";
    let out_arg = out.to_str().unwrap();
    hosted(run("python3"), &host)
        .args(["-Bc", start, &pinned, program, out_arg, out_arg, out_arg])
        .ok()?;
    Ok(listing(out))
}

/// The admission policy files rendered with the feature on or off, over a stale policy.
fn admission(on: bool, with_keys: bool) -> (tempfile::TempDir, Run) {
    let dir = tempfile::tempdir().unwrap();
    let (toml, root, out) = (
        dir.path().join("m.toml"),
        dir.path().join("root"),
        dir.path().join("out"),
    );
    let mut shipped = settings().clone();
    shipped["security"]["sigstore"]["admission"]["enabled"] = on.into();
    write(&toml, &shipped.to_string());
    for key in ["mios-cosign.pub", "mios-cosign-backup.pub"] {
        if with_keys {
            let path = root.join("usr/share/pki/containers").join(key);
            write(&path, &format!("PUBKEY-{key}\n"));
        }
    }
    write(&out.join("policy.yaml"), "stale");
    let run = run("bash")
        .args(["automation/36-ceph-k3s.sh", "--render-admission"])
        .args([toml, root, out]);
    (dir, run)
}

/// The drift gate's k3s workload check on `root`, with the mios-gen in `bin`.
fn gate(root: &Path, bin: &Path) -> Run {
    run("bash")
        .args(["automation/98-drift-checks.sh", "check_k3s_workloads"])
        .env("MIOS_DRIFT_CHECK_ROOT", root)
        .env("MIOS_NATIVE_BIN_DIR", bin)
}

const CASES: &[Case] = &[
    ("each k3s unit starts only for its own role", || {
        let dir = tempfile::tempdir()?;
        let (host, token, config) = (
            dir.path().join("host.toml"),
            dir.path().join("token"),
            dir.path().join("k3s"),
        );
        write(&token, "shared\n");
        write(&host, &format!("[k3s.cluster]\nrole = \"agent\"\nserver_url = \"https://h:8450\"\ntoken_file = {token:?}\n"));
        hosted(miosd("mios-k3s-cluster-config"), &host)
            .env("MIOS_K3S_CONFIG_DIR", &config)
            .ok()?;
        let files = listing(&config);
        let markers: Vec<_> = files.iter().filter(|f| config.join(f).is_file()).collect();
        let [marker] = markers[..] else {
            return Err(format!("one marker expected: {files:?}").into());
        };
        let marker = format!("/etc/rancher/k3s/{marker}");
        let agent = "k3s-agent.service";
        for (unit, condition) in [
            (agent, marker.clone()),
            ("k3s.service", format!("!{marker}")),
            ("mios-k3s", format!("!{marker}")),
        ] {
            assert!(
                holds(unit, "Unit", "ConditionPathExists", &condition),
                "{unit}"
            );
            assert!(holds(unit, "Service", "ExecStartPre", PROJECTOR), "{unit}");
            for key in ["Wants", "After"] {
                let first = "mios-k3s-cluster-config.service";
                assert!(holds(unit, "Unit", key, first), "{unit} {key}");
            }
        }
        let oneshot = "mios-k3s-cluster-config.service";
        assert!(holds(oneshot, "Service", "Type", "oneshot"));
        assert!(holds(oneshot, "Service", "ExecStart", PROJECTOR));
        assert!(holds(agent, "Install", "WantedBy", "multi-user.target"));
        let start = unit_values(
            text("usr/lib/systemd/system/k3s-agent.service"),
            "Service",
            "ExecStart",
        );
        assert_eq!(start, ["/usr/bin/k3s agent"]);
        let config = "/etc/rancher/k3s:/etc/rancher/k3s:z";
        assert!(holds("mios-k3s", "Container", "Volume", config));
        let mut preset = text("usr/lib/systemd/system-preset/90-mios.preset").lines();
        let named = preset.find(|line| line.ends_with(" k3s-agent.service"));
        assert_eq!(named, Some("enable k3s-agent.service"));
        Ok(())
    }),
    (
        "the k3s pod waits for updates and the mesh without asking for them",
        || {
            let unit = "mios-k3s.service.d/40-boot-order.conf";
            for job in [
                "system-update.target",
                "dnf5-offline-transaction.service",
                "tailscaled.service",
            ] {
                assert!(holds(unit, "Unit", "After", job), "{job}");
            }
            let file = text("usr/lib/systemd/system/mios-k3s.service.d/40-boot-order.conf");
            for key in ["Requires", "Wants"] {
                assert!(unit_values(file, "Unit", key).is_empty(), "{key}");
            }
            assert_eq!(unit_values(file, "Service", "TimeoutStartSec"), ["5min"]);
            Ok(())
        },
    ),
    ("a k3s volume is mounted only when it names one", || {
        let dir = tempfile::tempdir()?;
        let out = |name: &str| dir.path().join(name);
        for (at, bad) in ["", "k3s", "/dev/../etc", "a/b/c", "fedora/k3s\nWhat=/"]
            .iter()
            .enumerate()
        {
            for pinned in [false, true] {
                let made = volume(bad, pinned, &out(&format!("{at}{pinned}")))?;
                assert!(made.is_empty(), "{bad:?}: {made:?}");
            }
        }
        for (name, value) in [("short", "fedora/k3s"), ("long", "/dev/fedora/k3s")] {
            assert_eq!(
                volume(value, false, &out(name))?,
                [
                    "mios-k3s-kubelet-dir.service",
                    "mios-k3s.service.d",
                    "var-lib-kubelet.mount",
                    "var-lib-rancher.mount"
                ]
            );
            let read = |file: &str| fs::read_to_string(out(name).join(file)).unwrap();
            has(
                &read("var-lib-rancher.mount"),
                &["What=/dev/fedora/k3s\nWhere=/var/lib/rancher\n"],
            )?;
            has(
                &read("var-lib-kubelet.mount"),
                &["What=/var/lib/rancher/kubelet\nWhere=/var/lib/kubelet\nType=none\nOptions=bind\n"],
            )?;
            has(
                &read("mios-k3s.service.d/50-volume.conf"),
                &["RequiresMountsFor=/var/lib/rancher /var/lib/kubelet"],
            )?;
        }
        // The administrator's own mount, and a kubelet that already runs outside it, stay as they are.
        assert_eq!(
            volume("vg/lv", true, &out("pinned"))?,
            ["mios-k3s.service.d"]
        );
        assert_eq!(
            listing(&out("pinned/mios-k3s.service.d")),
            ["50-volume.conf"]
        );
        let drop_in = fs::read_to_string(out("pinned/mios-k3s.service.d/50-volume.conf"))?;
        has(
            &drop_in,
            &[
                "Requires=var-lib-rancher.mount",
                "AssertPathIsMountPoint=/var/lib/rancher",
            ],
        )?;
        lacks(&drop_in, &["kubelet"])
    }),
    (
        "no image policy is rendered while it is off, as shipped",
        || {
            assert_eq!(
                setting(&["security", "sigstore", "admission", "enabled"]).as_bool(),
                Some(false)
            );
            let (dir, run) = admission(false, true);
            run.ok()?;
            assert!(
                listing(&dir.path().join("out")).is_empty(),
                "a stale policy stays"
            );
            Ok(())
        },
    ),
    ("the image policy refuses unsigned images", || {
        let (dir, run) = admission(true, true);
        run.ok()?;
        let out = dir.path().join("out");
        assert_eq!(listing(&out), ["kyverno-helmchart.yaml", "policy.yaml"]);
        let text = fs::read_to_string(out.join("policy.yaml"))?;
        let policy: Json = serde_json::from_str(text.split_once('\n').unwrap().1)?;
        assert_eq!(policy["kind"], "ClusterPolicy");
        assert_eq!(policy["spec"]["validationFailureAction"], "Enforce");
        let rules = policy["spec"]["rules"].as_array().unwrap();
        let refs: Vec<_> = rules
            .iter()
            .map(|r| &r["verifyImages"][0]["imageReferences"][0])
            .collect();
        assert_eq!(refs, ["ghcr.io/mios-dev/*", "ghcr.io/mios-developer/*"]);
        for rule in rules {
            let images = &rule["verifyImages"][0];
            assert!(images["required"] == true && images["verifyDigest"] == true);
            let keys = &images["attestors"][0]["entries"];
            assert_eq!(keys[0]["keys"]["publicKeys"], "PUBKEY-mios-cosign.pub");
            assert_eq!(keys.as_array().map(Vec::len), Some(2));
            assert_eq!(images["attestations"].as_array().map(Vec::len), Some(2));
        }
        Ok(())
    }),
    ("no image policy is rendered without its keys", || {
        admission(true, false).1.refused("refusing").map(drop)
    }),
    (
        "the shipped front doors are off, safe and up to date",
        || {
            let operator = |key: &str| setting(&["k3s", "tailscale_operator", key]);
            assert_eq!(operator("enabled").as_bool(), Some(false));
            assert_eq!(operator("replicas").as_integer(), Some(2));
            assert_eq!(operator("tags"), &Value::from(vec!["tag:mios-blade"]));
            assert_eq!(operator("proxygroup").as_str(), Some("mios-frontdoor"));
            // The credential is a path; no setting holds it.
            assert!(operator("oauth_secret_dir")
                .as_str()
                .unwrap()
                .starts_with('/'));
            let secrets = keys(&["k3s", "tailscale_operator"]);
            assert_eq!(
                secrets.iter().filter(|key| key.contains("secret")).count(),
                1
            );

            let doors =
                || miosd("mios-k3s-tailscale-frontdoors").args([Path::new("--root"), repo()]);
            doors().args(["--check"]).ok()?;
            let out = tempfile::tempdir()?;
            has(
                &doors().args([Path::new("--out"), out.path()]).ok()?,
                &[": 0 manifest(s) in "],
            )?;
            assert!(listing(out.path()).is_empty());
            // The program writes through the older folder name.
            let alias = fs::read_link(repo().join("usr/share/mios/k3s-manifests"))?;
            assert_eq!(alias, Path::new("k3s"));

            let name = "mios-k3s-tailscale-frontdoors";
            let surfaces = setting(&["laws", "projection_registry", "surfaces"])
                .as_array()
                .unwrap();
            let generator = format!("usr/libexec/mios/{name}");
            let checks: Vec<_> = surfaces
                .iter()
                .filter(|s| s["generator"].as_str() == Some(&generator))
                .map(|s| s["check"].as_str().unwrap())
                .collect();
            assert_eq!(checks, ["check_tailnet_publishers"]);
            // Workloads render first, and never from this machine's own settings.
            let steps = setting(&["generation", "sync", "steps"])
                .as_array()
                .unwrap();
            let find = |id: &str| {
                steps
                    .iter()
                    .position(|s| s["id"].as_str() == Some(id))
                    .unwrap()
            };
            let step = find("k3s.tailscale-frontdoors");
            assert!(find("k3s.workloads") < step);
            let calls = format!("calls = [{{ tool = \"miosd\", args = [\"run\", \"{name}\", \"--root\", \"{{root}}\"] }}]");
            assert_eq!(steps[step]["calls"], calls.parse::<Table>()?["calls"]);
            Ok(())
        },
    ),
    ("a front door has one publisher", || {
        let [name] = keys(&["k3s", "tailscale_operator", "services"])[..] else {
            return Err("one shipped record expected".into());
        };
        let dir = tempfile::tempdir()?;
        let (host, out) = (dir.path().join("host.toml"), dir.path().join("out"));
        let doors = |args: &[&str]| {
            hosted(miosd("mios-k3s-tailscale-frontdoors"), &host)
                .args(["--out", out.to_str().unwrap()])
                .args(args)
        };
        let set = |operator: bool, record: &str, serve: bool| {
            write(
                &host,
                &format!(
                    "[k3s.tailscale_operator]\nenabled = {operator}\n[k3s.tailscale_operator.services.{name}]\n{record}\n\
                     [tailscale.services.{name}]\nenabled = {serve}\n"
                ),
            )
        };
        let twice = format!("svc:{name}: more than one publisher");
        let place = format!("[k3s.tailscale_operator.services.{name}].namespace is 'other'");
        for (operator, record, why) in [
            (false, "enabled = true", &twice),
            (true, "enabled = true", &twice),
            (false, "namespace = \"other\"", &place),
        ] {
            set(operator, record, true);
            let done = doors(&[]).done()?;
            assert_eq!(done.code, 2, "{done:?}");
            has(&done.err, &[why])?;
            let blamed = done.err.matches("svc:").count();
            assert!(blamed <= 1, "no other name is at fault: {}", done.err);
            assert!(!out.exists(), "{why}");
        }
        set(true, "enabled = true", false);
        assert_eq!(
            doors(&["--check"]).done()?.code,
            1,
            "nothing is rendered yet"
        );
        doors(&[]).ok()?;
        doors(&["--check"]).ok()?;
        let door = format!("mios-tailscale-svc-{name}.yaml");
        let (chart, group) = (
            "mios-tailscale-operator.yaml",
            "mios-tailscale-proxygroup.yaml",
        );
        assert_eq!(listing(&out), [chart, group, &door]);
        let read = |file: &str| fs::read_to_string(out.join(file)).unwrap();
        write(&out.join(group), &(read(group) + "# hand edit\n"));
        doors(&["--check"]).refused(group).map(drop)
    }),
    ("every shared name is placed exactly once", || {
        let services = |table: &str| {
            let records = setting(&["k3s", table]).as_table().unwrap().values();
            let field = if table == "workloads" {
                "tailscale_service"
            } else {
                "service"
            };
            records.filter_map(move |r| r.get(field)?.as_str())
        };
        let table = |name: &&str| setting(&["tailscale", "services", name]).is_table();
        let mut shared: Vec<_> = keys(&["tailscale", "services"])
            .into_iter()
            .filter(table)
            .collect();
        let mut placed: Vec<_> = keys(&["k3s", "per_blade"])
            .into_iter()
            .chain(services("workloads"))
            .chain(services("stateful"))
            .filter(|name| shared.contains(name))
            .collect();
        shared.sort();
        placed.sort();
        assert_eq!(placed, shared);
        Ok(())
    }),
    (
        "the gate shows what the pod check says and passes without the program",
        || {
            let dir = tempfile::tempdir()?;
            has(
                &gate(repo(), dir.path()).ok()?,
                &["check skipped (no native mios-gen)"],
            )?;
            let says = "pod stub-pod member stub-member moved";
            let script = |code: u8| {
                let script = format!("#!/bin/sh\necho '{says}'\nexit {code}\n");
                stand_in(dir.path(), "mios-gen", &script);
            };
            script(0);
            gate(repo(), dir.path()).ok()?;
            script(1);
            gate(repo(), dir.path()).refused(&format!("VIOLATION: check_k3s_workloads: {says}"))?;
            Ok(())
        },
    ),
    (
        "the gate names the pod and member that moved without a new projection",
        || {
            let copied = files(&format!("^{}/", word(&["k3s", "manifests", "output_dir"])));
            // The gate finds this checkout's mios-gen while it looks at the copy.
            let bin = tempfile::tempdir()?;
            let kept = std::env::var("MIOS_NATIVE_BIN_DIR").unwrap_or_default();
            let launch = repo().join("tools/lib/native.sh");
            let script = format!(
                "#!/bin/sh\nMIOS_NATIVE_BIN_DIR='{kept}' exec bash {launch:?} mios-gen \"$@\"\n"
            );
            stand_in(bin.path(), "mios-gen", &script);
            // One pod member that k3s runs, and one that it does not.
            for (member, port, manifest) in [
                ("mios-open-webui", "open_webui", true),
                ("mios-searxng", "searxng", false),
            ] {
                let copy = tree(&copied);
                let mut doc = settings().clone();
                let save = |doc: &Table| {
                    write(&copy.path().join(SSOT), &doc.to_string());
                };
                let project = || {
                    let run = native("mios-gen")
                        .args(["k3s", "--root"])
                        .args([copy.path()]);
                    run.ok().and_then(|_| gate(copy.path(), bin.path()).ok())
                };
                // Saved again, the settings are in another order, and so is the projection.
                save(&doc);
                project()?;
                let place = |group: &Value| {
                    let members = group.get("members")?.as_array()?;
                    members.iter().position(|m| m.as_str() == Some(port))
                };
                let groups = doc["ports"]["categories"].as_table_mut().unwrap();
                let (_, group) = groups.iter_mut().find(|(_, g)| place(g).is_some()).unwrap();
                let number = |key: &str| group[key].as_integer().unwrap();
                let base = number("base");
                let old = base + place(group).unwrap() as i64 * number("stride");
                group["base"] = (base + 1).into();
                save(&doc);
                let pods = setting(&["pods"]).as_table().unwrap();
                let holds =
                    |pod: &Value| pod["members"].as_array().unwrap().contains(&member.into());
                let (pod, _) = pods.iter().find(|(_, pod)| holds(pod)).unwrap();
                let all = gate(copy.path(), bin.path()).refused(&format!(
                    "pod {pod} member {member}: port {port} is {} in mios.toml, {old} projected",
                    old + 1
                ))?;
                has(&all, &["VIOLATION: check_k3s_workloads: "])?;
                assert_eq!(all.contains("open-webui.yaml is stale"), manifest, "{all}");
                project()?;
            }
            for path in copied {
                assert_eq!(
                    fs::read(repo().join(path))?,
                    text(path).as_bytes(),
                    "{path}"
                );
            }
            Ok(())
        },
    ),
];
#[test]
fn cases() {
    table(CASES);
}
