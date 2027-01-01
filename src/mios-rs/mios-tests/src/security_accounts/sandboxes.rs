// AI-hint: Tests of the sandboxes agent code runs in, the program allow-list, and the licence policy, as one table of cases.
// AI-related: usr/libexec/mios/mios-sandbox-exec, usr/libexec/mios/mios-seccomp-filter, etc/fapolicyd/fapolicyd.rules, usr/share/containers/systemd/users/mios-coderun-sandbox@.container, usr/share/mios/mios.toml
use crate::support::*;
use regex::Regex;
use std::{collections::BTreeSet, fs, io::Read, path::Path};

const WRAPPER: &str = "usr/libexec/mios/mios-sandbox-exec";
const TOML: &str = "usr/share/mios/mios.toml";

/// The bubblewrap arguments the wrapper says it uses.
fn printed(options: &str) -> Result<Vec<String>, Box<dyn std::error::Error>> {
    let args = ["--print-argv", "--workspace", "/ws"];
    let run = run("bash").args([WRAPPER]).args(args);
    let out = run.args(options.split_whitespace()).ok()?;
    Ok(out.lines().map(str::to_owned).collect())
}

fn flags(text: &str) -> BTreeSet<String> {
    let flag = Regex::new("--[a-z][a-z-]+").unwrap();
    flag.find_iter(text).map(|m| m.as_str().into()).collect()
}

/// The shipped wrapper in `dir`, where the installed generator does not exist. PATH starts with `dir`.
fn wrapper_in(dir: &Path) -> Run {
    let installed = "\"/usr/libexec/mios/mios-seccomp-filter\"";
    assert_eq!(text(WRAPPER).matches(installed).count(), 1);
    let absent = format!("\"{}/absent\"", dir.display());
    write(
        &dir.join("wrapper"),
        &text(WRAPPER).replace(installed, &absent),
    );
    stand_in(dir, "systemctl", "#!/bin/sh\nexit 1\n");
    run("bash")
        .args([dir.join("wrapper")])
        .path_first(dir)
        .env("MIOS_SANDBOX_LOG", dir.join("log"))
        .env("MIOS_VENDOR_TOML", repo().join(TOML))
}

/// What the first matching rule says about `uid` (from a program in /usr) opening or starting `path`.
fn verdict<'a>(
    rules: &'a str,
    (uid, caller): (u32, &str),
    perm: &str,
    (path, trust): (&str, &str),
) -> &'a str {
    // `*` in a rule stands for one path part.
    let glob = |pattern: &str| {
        let part = |(want, got): (&str, &str)| {
            want == "*" || want == got || want == ".*" && got.starts_with('.')
        };
        pattern.split('/').count() == path.split('/').count()
            && pattern.split('/').zip(path.split('/')).all(part)
    };
    let fits = |word: &str, trusted: &str, object: bool| match word.split_once('=') {
        None => word == "all",
        Some(("uid", id)) => id == uid.to_string(),
        Some(("trust", t)) => t == trusted,
        Some(("perm", p)) => p == perm || p == "any",
        Some(("dir", dir)) => object && path.starts_with(dir),
        Some(("path", paths)) => paths
            .split(',')
            .any(|p| glob(p.strip_prefix("glob:").unwrap_or(p))),
        // Only the rules about programs that themselves live in an AI folder use it.
        Some(("ftype", _)) => true,
        _ => panic!("unknown word in a rule: {word}"),
    };
    let lines = rules.lines().map(str::trim);
    for line in lines.filter(|l| !l.is_empty() && !l.starts_with('#')) {
        let (left, right) = line.split_once(" : ").unwrap();
        let (decision, subject) = left.split_once(' ').unwrap();
        if subject.split_whitespace().all(|w| fits(w, caller, false))
            && right.split_whitespace().all(|w| fits(w, trust, true))
        {
            return decision;
        }
    }
    "no rule"
}

/// Only trusted programs start, for root too, and nothing after the final refusal can start one.
fn perimeter(rules: &str) -> Check {
    let (shell, yes, no) = ("1", "1", "0");
    for uid in [0, 1000, 1234] {
        for (perm, file, want) in [
            ("execute", ("/usr/bin/python3", yes), "allow"),
            ("execute", ("/tmp/payload", no), "deny_audit"),
            ("execute", ("/home/user/script.sh", no), "deny_audit"),
            ("execute", ("/var/tmp/x", no), "deny_audit"),
            ("execute", ("/usr/bin/added-by-hand", no), "deny_audit"),
            ("open", ("/home/user/notes", no), "allow"),
        ] {
            let got = verdict(rules, (uid, shell), perm, file);
            if got != want {
                return Err(format!("uid {uid} {perm} {file:?}: {got}, not {want}").into());
            }
        }
    }
    // The uids and callers above are samples, so no caller at all may start just anything.
    let open = Regex::new(r"(?m)^\s*allow\s+perm=(any|execute)\b[^:\n]*:\s*all\b.*").unwrap();
    if let Some(rule) = open.find(rules) {
        return Err(format!("starts anything: {}", rule.as_str()).into());
    }
    let (_, after) = rules
        .split_once("\ndeny_audit perm=execute all : all\n")
        .ok_or("no final refusal")?;
    let rule = |l: &&str| !l.is_empty() && !l.starts_with('#');
    match after
        .lines()
        .filter(rule)
        .find(|l| !l.starts_with("allow perm=open "))
    {
        Some(line) => Err(format!("after the refusal: {line}").into()),
        None => Ok(()),
    }
}

const CASES: &[Case] = &[
    ("the wrapper has one confined flag set", || {
        let base = "--ro-bind / / --dev /dev --proc /proc --tmpfs /tmp --bind /ws /ws --chdir /ws \
                    --unshare-all --die-with-parent --new-session --cap-drop ALL";
        for (options, more) in [
            ("", " --seccomp 9"),
            ("--level enforce", " --seccomp 9"),
            ("--net", " --share-net --seccomp 9"),
            ("--level observe", ""),
        ] {
            assert_eq!(
                printed(options)?.join(" "),
                format!("{base}{more}"),
                "{options}"
            );
        }
        // The manual shows the same set, and the policy module names none of it.
        let real = flags(&printed("--net")?.join(" "));
        let manual = text("usr/share/doc/mios/manual/ch62-sandbox-seccomp.md");
        let section = manual.split_once("62_two_argv_builders").unwrap().1;
        let mut shown = flags(section.split("```").nth(1).unwrap());
        assert!(
            shown.remove("--net"),
            "the block says when --share-net applies"
        );
        assert_eq!(shown, real);
        let policy = text("usr/lib/mios/agent-pipe/mios_pipe/access/sandbox.py");
        assert!(flags(policy).is_disjoint(&real) && !policy.contains("--unshare-net"));
        // The deleted second builder stays deleted.
        for path in files(
            r"^usr/lib/mios/agent-pipe/(.*/)?[^/]*\.py$|/ch62-sandbox-seccomp\.md$|/aios-engineering-blueprint\.md$",
        ) {
            if !path.contains("/test_") {
                lacks(text(path), &["build_bwrap_argv"]).map_err(|e| format!("{path}: {e}"))?;
            }
        }
        Ok(())
    }),
    (
        "the syscall filter refuses exactly the shipped list",
        || {
            let dir = tempfile::tempdir()?;
            let out = dir.path().join("filter");
            let make = |args: &[&str]| {
                let make = miosd("mios-seccomp-filter").args(args);
                make.env("MIOS_VENDOR_TOML", repo().join(TOML))
            };
            let file = out.to_str().unwrap();
            make(&["--arch", "riscv64", "--out", file]).refused("no verified seccomp table")?;
            assert!(!out.exists(), "a refused architecture still got a filter");

            let list = make(&["--arch", "x86_64", "--describe"]).ok()?;
            let mut denied: Vec<(u32, &str)> = Vec::new();
            for line in list.lines().skip(1) {
                let (number, name) = line.trim().split_once(char::is_whitespace).unwrap();
                denied.push((number.parse()?, name.trim()));
            }
            assert!(
                list.contains(&format!("denied={} ", denied.len())),
                "{list}"
            );
            let extra = setting(&["sandbox", "seccomp_deny"]).as_array().unwrap();
            assert!(extra.iter().any(|name| name.as_str() == Some("swapon")));
            let always = ["ptrace", "mount", "chroot", "init_module", "bpf", "keyctl"];
            for name in always
                .into_iter()
                .chain(extra.iter().filter_map(|n| n.as_str()))
            {
                assert!(
                    denied.iter().any(|row| row.1 == name),
                    "{name} is not refused"
                );
            }

            make(&["--arch", "x86_64", "--out", file]).ok()?;
            let bytes = fs::read(&out)?;
            assert_eq!(bytes.len(), 8 * (4 + denied.len() + 2));
            let rows: Vec<(u8, u8, u32)> = bytes
                .chunks(8)
                .map(|i| (i[2], i[3], u32::from_le_bytes(i[4..].try_into().unwrap())))
                .collect();
            let last = rows.len() - 1;
            assert_eq!(rows[1].2, 0xC000_003E, "the architecture word");
            assert_eq!(
                2 + usize::from(rows[1].1),
                last,
                "a wrong architecture is refused"
            );
            for (at, ((number, name), row)) in denied.iter().zip(&rows[4..]).enumerate() {
                assert_eq!(row.2, *number, "{name}");
                assert_eq!(5 + at + usize::from(row.0), last, "{name} is refused");
            }
            assert_eq!(rows[last].2, 0x0005_0001, "refused means EPERM");
            Ok(())
        },
    ),
    ("without bwrap or a syscall filter nothing runs", || {
        let command = ["--workspace", "/", "--", "/bin/true"];
        for (generator, why) in [
            (
                None,
                "generator missing; refusing to run with no syscall filter",
            ),
            (
                Some("exit 4"),
                "(rc=4); refusing to run with no syscall filter",
            ),
        ] {
            let dir = tempfile::tempdir()?;
            stand_in(dir.path(), "bwrap", "#!/bin/sh\necho started\n");
            if let Some(body) = generator {
                stand_in(
                    dir.path(),
                    "mios-seccomp-filter",
                    &format!("#!/bin/sh\n{body}\n"),
                );
            }
            // No setting may name another generator: this one succeeds and writes nothing.
            let run = wrapper_in(dir.path()).env("MIOS_SECCOMP_FILTER_BIN", "/bin/true");
            let done = run.args(command).done()?;
            assert_eq!((done.code, &*done.out), (126, ""), "{}", done.err);
            has(&done.err, &[why])?;
        }
        let empty = tempfile::tempdir()?;
        let run = run("/bin/bash").args([WRAPPER]).args(command);
        let done = run.env("PATH", empty.path()).done()?;
        assert_eq!(done.code, 126, "{done:?}");
        has(&done.err, &["refusing to run unsandboxed"])
    }),
    (
        "the command runs under the printed flags with the filter attached",
        || {
            // Exit 3 is the generator saying the settings turned the filter off.
            for (generator, options, filter) in [
                ("printf 12345678 >\"$2\"", "", "12345678"),
                ("exit 3", "--level observe", ""),
            ] {
                let dir = tempfile::tempdir()?;
                stand_in(
                    dir.path(),
                    "bwrap",
                    "#!/bin/bash\nprintf '%s\\n' \"$@\"; echo \"filter=$(cat <&9)\"\n",
                );
                stand_in(
                    dir.path(),
                    "mios-seccomp-filter",
                    &format!("#!/bin/sh\n{generator}\n"),
                );
                fs::create_dir(dir.path().join("ws"))?;
                let ws = dir.path().join("ws").display().to_string();
                let run =
                    wrapper_in(dir.path()).args(["--workspace", &ws, "--", "echo", "hi there"]);
                let mut want = printed(options)?.join("\n").replace("/ws", &ws);
                want += &format!("\n--\ntimeout\n120\necho\nhi there\nfilter={filter}\n");
                assert_eq!(run.ok()?, want, "{generator}");
            }
            Ok(())
        },
    ),
    ("a confined command is really confined", || {
        if !installed("bwrap") {
            return skip("bwrap is not installed");
        }
        let probe = |more: &[&str]| {
            run("bwrap")
                .args(["--ro-bind", "/", "/", "--dev", "/dev"])
                .args(more)
                .args(["--die-with-parent", "/bin/true"])
                .done()
        };
        let done = probe(&[])?;
        if done.code != 0 {
            return skip(format!("this kernel refuses bwrap: {}", done.err));
        }
        // Some machines refuse a new network namespace; the rest is still worth checking there.
        let net: &[&str] = if probe(&["--unshare-net"])?.code == 0 {
            &[]
        } else {
            &["--net"]
        };
        let dir = tempfile::tempdir()?;
        let tool = repo().join("tools/lib/miosd.sh");
        stand_in(
            dir.path(),
            "mios-seccomp-filter",
            &format!(
                "#!/bin/bash\nexec bash '{}' mios-seccomp-filter \"$@\"\n",
                tool.display()
            ),
        );
        let ws = dir.path().join("ws");
        fs::create_dir(&ws)?;
        // The sandbox has its own /tmp, so the folder it must not write to is elsewhere.
        let outside = tempfile::tempdir_in("/var/tmp")?;
        let script = format!(
            "echo pid1=$(cat /proc/1/comm)\n\
             echo mode=$(sed -n 's/^Seccomp:[^0-9]*//p' /proc/self/status)\n\
             echo chroot=$(chroot /tmp /bin/true 2>&1)\n\
             touch ./inside && echo inside=written\n\
             ls -d {0}; touch {0}/x 2>/dev/null || echo outside=refused\n",
            outside.path().display()
        );
        let run = wrapper_in(dir.path())
            .args(net)
            .args([Path::new("--workspace"), &ws]);
        let seen = run.args(["--", "/bin/sh", "-c", &script]).done()?;
        let all = format!("{}{}", seen.out, seen.err);
        has(
            &all,
            &[
                "pid1=bwrap\n",
                "mode=2\n",
                "inside=written\n",
                &format!("\n{}\noutside=refused\n", outside.path().display()),
            ],
        )
        .map_err(|e| format!("{e}\n{all}"))?;
        assert!(
            Regex::new("chroot=.*not permitted")?.is_match(&all),
            "{all}"
        );
        assert!(ws.join("inside").exists() && !outside.path().join("x").exists());
        Ok(())
    }),
    (
        "sandbox and GPU containers get what they need and no more",
        || {
            let shipped =
                |name: &str| format!("usr/share/containers/systemd/users/{name}.container");
            // These two are written during the build; their tracked snapshots are the written files.
            let snapshots = setting(&["build", "quadlet_render", "snapshot_dir"])
                .as_str()
                .unwrap();
            let built = |name: &str| format!("{snapshots}/{name}.container.snap");
            let (coderun, micro_vm) = (
                shipped("mios-coderun-sandbox@"),
                shipped("mios-microvm-krun@"),
            );
            let (sunshine, worker) = (built("users__mios-sunshine"), built("mios-llm-worker@"));
            let gpu = setting(&["gpu", "cdi", "nvidia", "device"])
                .as_str()
                .unwrap();
            for (path, section, key, want) in [
                // Root of its own user namespace: keep-id would leave it on another host id.
                (&coderun, "Container", "User", &["root"][..]),
                (&coderun, "Container", "UserNS", &[]),
                (&coderun, "Container", "DropCapability", &["ALL"]),
                (&coderun, "Container", "ReadOnly", &["true"]),
                (&coderun, "Container", "Network", &["none"]),
                (&coderun, "Unit", "ConditionUser", &["!@system"]),
                // Quadlet has no Runtime= key and drops a unit that uses one.
                (&micro_vm, "Container", "GlobalArgs", &["--runtime=krun"]),
                (&micro_vm, "Container", "Network", &["none"]),
                (&micro_vm, "Container", "DropCapability", &["ALL"]),
                (&micro_vm, "Unit", "ConditionPathExists", &["/dev/kvm"]),
                // Streaming works with any GPU vendor, so it names no vendor's device.
                (
                    &sunshine,
                    "Container",
                    "AddDevice",
                    &["/dev/dri", "/dev/uinput"],
                ),
                (&sunshine, "Container", "UserNS", &["keep-id"]),
                (&sunshine, "Unit", "ConditionUser", &["!@system"]),
                (&worker, "Container", "AddDevice", &[gpu]),
            ] {
                assert_eq!(unit_values(text(path), section, key), want, "{path} {key}");
            }
            for path in [&coderun, &micro_vm, &sunshine, &worker] {
                lacks(
                    &text(path).to_lowercase(),
                    &["privileged=true", "--privileged"],
                )
                .map_err(|e| format!("{path}: {e}"))?;
            }
            let user = unit_values(text(&worker), "Container", "User");
            assert!(
                matches!(user[..], [id] if id.parse::<u32>()? > 0),
                "{user:?}"
            );

            let podman: toml::Table =
                text("usr/share/containers/containers.conf.d/10-mios-pasta.conf").parse()?;
            let krun = podman["engine"]["runtimes"]["krun"].as_array().unwrap();
            assert!(krun.contains(&"/usr/bin/crun-krun".into()));
            let packages = setting(&["packages", "containers", "pkgs"])
                .as_array()
                .unwrap();
            assert!(
                packages.contains(&"crun-krun".into()),
                "nothing installs the micro-VM runtime"
            );
            Ok(())
        },
    ),
    (
        "the hardware VM owns its devices and only the kvm group sees its screen",
        || {
            let rules = text("usr/lib/udev/rules.d/99-kvmfr.rules");
            let rules: Vec<_> = rules.lines().filter(|l| !l.starts_with('#')).collect();
            assert!(!rules.is_empty());
            for rule in rules {
                has(rule, &["kvmfr", "GROUP=\"kvm\"", "MODE=\"0660\""])?;
            }
            let screen = miosd("setup-looking-glass.py").args(["--generate"]);
            let screen = screen.env("MIOS_VENDOR_TOML", repo().join(TOML)).ok()?;
            has(&screen, &["<shmem name=", "looking-glass"])?;
            for name in ["Xbox-Final-NoAutoSelect", "Xbox-AutoEnroll"] {
                let vm = text(&format!("usr/libexec/mios/{name}.xml"));
                has(
                    vm,
                    &[
                        "<emulator>/usr/bin/qemu-system-x86_64</emulator>",
                        "<hostdev mode=\"subsystem\" type=\"pci\" managed=\"yes\">",
                    ],
                )?;
            }
            Ok(())
        },
    ),
    ("only trusted programs start, also for root", || {
        let rules = text("etc/fapolicyd/fapolicyd.rules");
        perimeter(rules)?;
        let end = "\ndeny_audit perm=execute all : all\n";
        for (broken, why) in [
            (
                format!("allow perm=any uid=0 : all\n{rules}"),
                "uid 0 execute",
            ),
            // A trusted caller does not make the program it starts trusted.
            (
                format!("allow perm=any uid=0 trust=1 : all\n{rules}"),
                "uid 0 execute",
            ),
            (
                format!("allow perm=execute all : dir=/tmp/\n{rules}"),
                "uid 0 execute",
            ),
            (
                rules.replace("uid=0 : trust=1", "uid=0 : all"),
                "uid 0 execute",
            ),
            (
                format!("{rules}\nallow perm=execute all : dir=/tmp/\n"),
                "after the refusal",
            ),
            (
                format!("allow perm=execute dir=/var/lib/mios/ai/ : all\n{rules}"),
                "starts anything",
            ),
            (
                format!("allow perm=any uid=974 : all\n{rules}"),
                "starts anything",
            ),
            (rules.replace(end, "\n"), "no rule"),
            (rules.replace(": trust=1", ": trust=0"), "/usr/bin/python3"),
        ] {
            let error = perimeter(&broken).expect_err(why).to_string();
            has(&error, &[why])?;
        }

        let homes = text("usr/lib/fapolicyd/rules.d/90-mios-deny.rules");
        for dir in ["/var/home/", "/home/", "/run/media/"] {
            let file = format!("{dir}x");
            for (caller, want) in [("0", "deny"), ("1", "no rule")] {
                for (uid, perm) in [0, 1000, 1234]
                    .into_iter()
                    .flat_map(|uid| [(uid, "open"), (uid, "execute")])
                {
                    let got = verdict(homes, (uid, caller), perm, (&file, "0"));
                    assert_eq!(got, want, "uid {uid} {perm} {file}, caller trust {caller}");
                }
            }
        }
        Ok(())
    }),
    ("the licence policy keeps copyleft out", || {
        let policy = |key| setting(&["security", "licensing", key]);
        let list = |value: &'static toml::Value| -> Vec<&str> {
            value
                .as_array()
                .unwrap()
                .iter()
                .filter_map(|v| v.as_str())
                .collect()
        };
        assert_eq!(policy("zero_copyleft_taint").as_bool(), Some(true));
        let (allowed, denied) = (
            list(policy("allowed_licenses")),
            list(policy("denied_licenses")),
        );
        for (part, name, licence) in [
            ("coreutils", "uutils-coreutils", "MIT"),
            ("oci_runtime", "youki", "Apache-2.0"),
            ("bootloader", "systemd-boot", "LGPL-2.1-or-later"),
            ("dbus_daemon", "dbus-broker", "Apache-2.0"),
        ] {
            let row = &policy("replacements")[part];
            assert_eq!(row["replacement"].as_str(), Some(name));
            assert_eq!(row["replacement_license"].as_str(), Some(licence));
            assert!(allowed.contains(&licence), "{licence}");
            let old = row["upstream_license"].as_str().unwrap();
            assert!(
                denied.contains(&old),
                "{part} replaces {old}, which is not refused"
            );
        }
        let mut lists = vec![("mios.toml", allowed)];
        for path in ["tools/native/deny.toml", "src/mios-rs/deny.toml"] {
            let file: toml::Table = text(path).parse()?;
            let file: &'static toml::Table = Box::leak(Box::new(file));
            lists.push((path, list(&file["licenses"]["allow"])));
        }
        for (path, allowed) in lists {
            assert!(
                allowed.contains(&"MIT") && allowed.contains(&"Apache-2.0"),
                "{path}"
            );
            let copyleft = |l: &&&str| ["GPL", "AGPL", "SSPL"].iter().any(|c| l.starts_with(c));
            assert_eq!(allowed.iter().find(copyleft), None, "{path}");
        }
        Ok(())
    }),
    (
        "commands never build a shell line from their arguments",
        || {
            // eval and os.system() are the gate's; its own tests break it.
            let check = ["drift-check", "--only", "check_cli_eval_safety", "--root"];
            let gate = native("miosd").args(check).args([repo()]).ok()?;
            has(&gate, &["eval-safe", "os.system absent"])?;
            let shell = Regex::new(r"\bshell\s*=\s*True\b")?;
            let bad = |code: &str| {
                code.lines()
                    .any(|l| shell.is_match(l.split('#').next().unwrap()))
            };
            assert!(bad("run(line, shell=True)") && !bad("run(argv)  # never shell=True"));
            let programs = files("^usr/libexec/mios/(.*/)?[^/]*$");
            assert!(programs.len() > 100);
            // On a MiOS host many of these are links to miosd, too big to read once each.
            let compiled = |path: &str| {
                let mut head = Vec::new();
                let file = fs::File::open(repo().join(path)).unwrap();
                file.take(4).read_to_end(&mut head).unwrap();
                head == b"\x7fELF"
            };
            for path in programs {
                if repo().join(path).is_file() && !path.contains("/test_") && !compiled(path) {
                    assert!(!bad(text(path)), "{path} starts a shell");
                }
            }

            let import = "usr/libexec/mios/mios-v2v-import";
            let plan = run("bash").args([import, "--dry-run"]).ok()?;
            has(&plan, &["Planned command: virt-v2v -o libvirt"])?;
            let dir = tempfile::tempdir()?;
            stand_in(dir.path(), "virt-v2v", "#!/bin/sh\nprintf '[%s]' \"$@\"\n");
            write(&dir.path().join("on.toml"), "[virt.v2v]\nenabled = true\n");
            let evil = format!(
                "/x/a b;touch {0}/hit;$(touch {0}/hit).ova",
                dir.path().display()
            );
            let run = run("bash")
                .args([import, "guest", &evil])
                .path_first(dir.path());
            let seen = run.env("MIOS_TOML", dir.path().join("on.toml")).ok()?;
            has(&seen, &["[-on][guest]", &format!("[{evil}]")])?;
            assert!(!dir.path().join("hit").exists());
            Ok(())
        },
    ),
];
#[test]
fn sandboxes() {
    table(CASES);
}
