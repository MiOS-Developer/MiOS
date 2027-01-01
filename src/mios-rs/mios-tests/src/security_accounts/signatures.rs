// AI-hint: Tests of signed images (cosign publish, the local registry unit, image build phase 49 and pulls through its policy) and of signed kernel modules and lockdown, as one table of cases.
// AI-related: src/mios-rs/mios-tests/src/support.rs, src/mios-rs/mios-tests/src/security_accounts.rs, src/mios-rs/mios-runtime/src/port/mios_cosign_publish.rs, automation/49-cosign-policy.sh, automation/76-uki-render.sh, usr/libexec/mios/mios-livepatch, usr/libexec/mios/sec/lockdown_probe.py
use crate::support::*;
use serde_json::{json, Value};
use std::{
    collections::HashMap,
    error::Error,
    fs,
    io::{BufRead, BufReader, Read, Write},
    net::{TcpListener, TcpStream},
    os::unix::fs::symlink,
    path::Path,
    sync::{Arc, Mutex},
    thread,
};

const IMAGE: &str = "localhost:5000/mios:latest";
const SECRET: &str = "private-signer-output-must-not-escape";
const COSIGN: &str = r#"#!/bin/sh
echo "$*" >>"$CALLS"
[ "$1" != "$FAIL" ] || { echo "$SECRET"; echo "$SECRET" >&2; exit 7; }
[ "$1" = verify ] && printf '%s' "$PROOF" || echo "$SECRET"
"#;

fn digest(letter: &str) -> String {
    format!("sha256:{}", letter.repeat(64))
}
/// What cosign prints for one signature on each of these manifests.
fn proof(digests: &[&str]) -> String {
    let one = |d: &&str| json!({"critical": {"image": {"docker-manifest-digest": d}}});
    Value::from(digests.iter().map(one).collect::<Vec<_>>()).to_string()
}

/// mios-cosign-publish with a stand-in cosign as the only one on PATH.
struct Publish {
    dir: tempfile::TempDir,
    image: String,
    fail: &'static str,
    proof: String,
}
struct Published {
    code: i32,
    report: Value,
    /// The cosign command lines, in order.
    calls: Vec<String>,
}
impl Publish {
    fn new() -> Publish {
        let dir = tempfile::tempdir().unwrap();
        stand_in(dir.path(), "bin/cosign", COSIGN);
        for key in ["key", "pub"] {
            write(&dir.path().join(key), "a stand-in key\n");
        }
        Publish {
            dir,
            image: IMAGE.into(),
            fail: "",
            proof: proof(&[&digest("a")]),
        }
    }
    fn run(&self, args: &[&str]) -> Result<Published, Box<dyn Error>> {
        let at = |name: &str| self.dir.path().join(name);
        fs::write(at("calls"), "")?;
        let done = run(native_path("miosd")?)
            .args(["run", "mios-cosign-publish"])
            .args(["--json", "--image", &self.image])
            .args([Path::new("--key"), &at("key")])
            .args([Path::new("--pubkey"), &at("pub")])
            .args(args)
            .env("PATH", at("bin"))
            .env("CALLS", at("calls"))
            .env("FAIL", self.fail)
            .env("PROOF", &self.proof)
            .env("SECRET", SECRET)
            .done()?;
        lacks(&format!("{}{}", done.out, done.err), &[SECRET])?;
        Ok(Published {
            code: done.code,
            report: serde_json::from_str(&done.out)
                .map_err(|e| format!("{e}\n{}{}", done.out, done.err))?,
            calls: fs::read_to_string(at("calls"))?
                .lines()
                .map(String::from)
                .collect(),
        })
    }
    /// Signing and verifying must be refused `why`, after cosign ran these `actions`.
    fn refused(&self, args: &[&str], why: &str, actions: &[&str]) -> Check {
        let got = self.run(args)?;
        let report = &got.report;
        let signs = !args.contains(&"--verify-only");
        let checked = if signs {
            &report["verification"]
        } else {
            report
        };
        let told = format!("{} {}", report["signing"]["error"], checked["error"]);
        let ran: Vec<&str> = got
            .calls
            .iter()
            .filter_map(|c| c.split(' ').next())
            .collect();
        let refused = got.code == 1
            && checked["verified"] == false
            && checked["permitted_for_switch"] == false
            && checked["digest"].is_null()
            && (!signs || report["ready_for_switch"] == false)
            && (!signs || report["signing"]["success"] == actions.contains(&"verify"));
        if refused && told.contains(why) && ran == actions {
            return Ok(());
        }
        Err(format!(
            "{args:?}, expected: {why}; exit {}, cosign ran {ran:?}\n{report:#}",
            got.code
        )
        .into())
    }
}

/// Runs a program as root of a private copy-on-write /etc and /usr. $2 keeps /etc/containers and /usr/share/pki between runs.
const BOX: &str = r#"set -eu
box=$1 state=$2; shift 2
mount -t tmpfs none "$box"; mkdir "$box"/etc "$box"/usr "$box"/work-etc "$box"/work-usr
for top in etc usr; do
    mount -t overlay none -o "lowerdir=/$top,upperdir=$box/$top,workdir=$box/work-$top,userxattr" "/$top"
done
for dir in /etc/containers /usr/lib/containers /usr/share/pki /run; do
    mkdir -p "$dir"; mount -t tmpfs none "$dir"
done
cp -rT "$state/etc" /etc/containers; cp -rT "$state/pki" /usr/share/pki
code=0; "$@" || code=$?
cp -rT /etc/containers "$state/etc"; cp -rT /usr/share/pki "$state/pki"
exit $code"#;
const POLICY: &str = "usr/lib/containers/policy.json";
const ATTACHMENTS: &str = "registries.d/ghcr.io-mios-dev.yaml";

/// A machine without MiOS, in which phase 49 and skopeo run.
struct Machine(tempfile::TempDir);
impl Machine {
    /// Err when this computer cannot run the phase.
    fn new() -> Result<Machine, Box<dyn Error>> {
        let dir = tempfile::tempdir()?;
        for folder in ["box", "etc", "pki", "keys", "native"] {
            fs::create_dir(dir.path().join(folder))?;
        }
        let machine = Machine(dir);
        if !installed("skopeo") {
            skip("needs skopeo")?;
        }
        if machine.run("true").done()?.code != 0 {
            skip("needs user namespaces and overlay mounts")?;
        }
        let policy = ["--policy", POLICY, "copy", "dir:/nowhere", "dir:/nowhere"];
        let loaded = run("skopeo").args(policy).done()?;
        if loaded.err.contains(r#"Unknown key \"keyPaths\""#) {
            skip("needs a skopeo that knows policies with two keys")?;
        }
        // The phase's downloads are not under test; a tool that is there skips its download.
        for tool in ["cosign", "rekor-cli"] {
            stand_in(&machine.at("bin"), tool, "#!/bin/sh\n");
        }
        let catalog = std::env::var("MIOS_NATIVE_BIN_DIR").unwrap_or_default();
        for tool in ["miosd", "mios-gen"] {
            let launch = repo().join("tools/lib/native.sh");
            let script = format!(
                "#!/bin/sh\nexport MIOS_NATIVE_BIN_DIR='{catalog}'\nexec bash '{}' {tool} \"$@\"\n",
                launch.display()
            );
            stand_in(&machine.at("native"), tool, &script);
        }
        // a and b are MiOS's keys, c is someone else's.
        write(&machine.at("keys/pass"), "test\n");
        for key in ["a", "b", "c"] {
            run("skopeo")
                .args(["generate-sigstore-key", "--passphrase-file", "pass"])
                .args(["--output-prefix", key])
                .dir(&machine.at("keys"))
                .ok()?;
        }
        Ok(machine)
    }
    fn at(&self, path: &str) -> std::path::PathBuf {
        self.0.path().join(path)
    }
    fn read(&self, path: &str) -> String {
        fs::read_to_string(self.at(path)).unwrap_or_default()
    }
    fn run(&self, program: &str) -> Run {
        run("unshare")
            .args(["--user", "--map-root-user", "--mount", "bash", "-c", BOX])
            .args(["bash".as_ref(), self.at("box").as_os_str()])
            .args([self.0.path().as_os_str(), program.as_ref()])
            .limit(300)
    }
    /// Phase 49 on a source tree with these trust anchors, `edit`ed settings.
    fn phase(&self, anchors: &[(&str, &str)], edit: (&str, &str)) -> Run {
        const SSOT: &str = "usr/share/mios/mios.toml";
        let source = self.at("source");
        for path in files(r"^usr/lib/containers/registries\.d/") {
            write(&source.join(path), text(path));
        }
        let ssot = text(SSOT).replacen(edit.0, edit.1, 1);
        assert_eq!(edit.0 == edit.1, ssot == text(SSOT), "nothing to edit");
        write(&source.join(SSOT), &ssot);
        for (key, name) in anchors {
            let key = self.read(&format!("keys/{key}.pub"));
            let path = format!("usr/share/pki/containers/{name}.pub");
            write(&source.join(path), &key);
        }
        self.run("env")
            .args(["-u", "MIOS_NATIVE_BIN_DIR", "bash"])
            .args([repo().join("automation/49-cosign-policy.sh")])
            .path_first(&self.at("bin"))
            .env("CTX", &source)
            .env("MIOS_ROOT", &source)
            .env("MIOS_VENDOR_TOML", source.join(SSOT))
            .env("MIOS_MIOSD_BIN", self.at("native/miosd"))
            .env("MIOS_GEN_BIN", self.at("native/mios-gen"))
    }
    /// Pushes a new image to the registry at `port`, signed with `key` if one is named.
    fn push(&self, port: u16, name: &str, key: &str) -> Check {
        let image = self.at(&format!("images/{}", name.replace(['/', ':'], "-")));
        let config = json!({"architecture": "amd64", "os": "linux", "author": name,
            "rootfs": {"type": "layers", "diff_ids": []}})
        .to_string();
        let sum = run("sha256sum").input(&config).ok()?;
        let sum = sum.split(' ').next().unwrap();
        let manifest = json!({"schemaVersion": 2,
            "mediaType": "application/vnd.oci.image.manifest.v1+json", "layers": [],
            "config": {"mediaType": "application/vnd.oci.image.config.v1+json",
                "digest": format!("sha256:{sum}"), "size": config.len()}});
        write(&image.join(sum), &config);
        write(&image.join("manifest.json"), &manifest.to_string());
        write(&image.join("version"), "Directory Transport Version: 1.1\n");
        let mut push =
            self.run("skopeo")
                .args(["--insecure-policy", "copy", "--dest-tls-verify=false"]);
        if !key.is_empty() {
            push = push
                .args(["--sign-identity", &format!("ghcr.io/{name}")])
                .args([
                    "--sign-by-sigstore-private-key".as_ref(),
                    self.at("keys").join(format!("{key}.private")).as_os_str(),
                ])
                .args([
                    "--sign-passphrase-file".as_ref(),
                    self.at("keys/pass").as_os_str(),
                ]);
        }
        push.args([format!("dir:{}", image.display())])
            .args([format!("docker://127.0.0.1:{port}/{name}")])
            .ok()?;
        Ok(())
    }
    /// A pull as any program on the machine does it, through /etc/containers.
    fn pull(&self, name: &str) -> Run {
        let to = format!("dir:{}", self.at("pulled").display());
        self.run("skopeo")
            .args(["copy", &format!("docker://ghcr.io/{name}"), &to])
    }
}

type Stored = Arc<Mutex<HashMap<String, (Vec<u8>, String)>>>;
/// A plain-HTTP image registry on loopback, just enough for skopeo's push and pull; it ends with the tests.
fn registry() -> u16 {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let stored = Stored::default();
    thread::spawn(move || {
        for client in listener.incoming().flatten() {
            let stored = stored.clone();
            thread::spawn(move || answer(client, &stored).ok());
        }
    });
    port
}
fn answer(client: TcpStream, stored: &Stored) -> std::io::Result<()> {
    let mut from = BufReader::new(&client);
    // skopeo tries HTTPS first; a TLS hello starts with this byte.
    if from.fill_buf()?.first() == Some(&0x16) {
        return Ok(());
    }
    let mut line = String::new();
    from.read_line(&mut line)?;
    let mut words = line.split(' ');
    let (method, url) = (words.next().unwrap_or(""), words.next().unwrap_or(""));
    let (path, query) = url.split_once('?').unwrap_or((url, ""));
    let (mut size, mut kind) = (0, String::new());
    loop {
        let mut header = String::new();
        from.read_line(&mut header)?;
        let Some((name, value)) = header.trim().split_once(": ") else {
            break;
        };
        match name.to_ascii_lowercase().as_str() {
            "content-length" => size = value.parse().unwrap_or(0),
            "content-type" => kind = value.into(),
            _ => {}
        }
    }
    let mut body = vec![0; size];
    from.read_exact(&mut body)?;
    let mut stored = stored.lock().unwrap();
    let mut place = path.to_string();
    let (status, content) = match method {
        "POST" => {
            place = format!("{path}{}", stored.len());
            stored.insert(place.clone(), Default::default());
            ("202 Accepted", Default::default())
        }
        "PATCH" => {
            stored.entry(place.clone()).or_default().0.extend(body);
            ("202 Accepted", Default::default())
        }
        "PUT" => {
            if let Some(digest) = query.strip_prefix("digest=") {
                body = stored.get(path).cloned().unwrap_or_default().0;
                let blobs = path.split("uploads/").next().unwrap();
                place = format!("{blobs}{}", digest.replace("%3A", ":"));
            }
            stored.insert(place.clone(), (body, kind));
            ("201 Created", Default::default())
        }
        _ if path == "/v2/" => ("200 OK", Default::default()),
        _ => match stored.get(path) {
            Some(found) => ("200 OK", found.clone()),
            None => ("404 Not Found", Default::default()),
        },
    };
    let (content, kind) = content;
    write!(
        &client,
        "HTTP/1.1 {status}\r\nLocation: {place}\r\nContent-Type: {kind}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        content.len()
    )?;
    if method != "HEAD" {
        (&client).write_all(&content)?;
    }
    Ok(())
}

const ANCHORS: &[(&str, &str)] = &[("a", "mios-cosign"), ("b", "mios-cosign-backup")];

const CASES: &[Case] = &[
    ("a signed image is verified before a switch to it", || {
        let mut publish = Publish::new();
        let done = publish.run(&[])?;
        let (signing, checked) = (&done.report["signing"], &done.report["verification"]);
        assert_eq!(
            (done.code, &done.report["ready_for_switch"]),
            (0, &true.into())
        );
        assert_eq!(signing["success"], true);
        // Signing alone proves nothing.
        assert_eq!(signing["verified"], false);
        assert_eq!(signing["permitted_for_switch"], false);
        assert!(signing["signature_ref"].is_null());
        assert_eq!(checked["verified"], true);
        assert_eq!(checked["permitted_for_switch"], true);
        assert_eq!(checked["digest"], digest("a"));
        let calls: Vec<(&str, bool)> = done
            .calls
            .iter()
            .map(|c| (c.split(' ').next().unwrap(), c.ends_with(IMAGE)))
            .collect();
        assert_eq!(calls, [("sign", true), ("verify", true)]);
        has(&done.calls[0], &["--tlog-upload=false"])?;
        has(&done.calls[1], &[&format!(" --output json {IMAGE}")])?;

        // Checking alone needs no private key, and takes two signatures on one image.
        fs::remove_file(publish.dir.path().join("key"))?;
        publish.image = format!("localhost:5000/unsigned-name@{}", digest("a"));
        for signatures in [1, 2] {
            publish.proof = proof(&vec![digest("a").as_str(); signatures]);
            let done = publish.run(&["--verify-only"])?;
            assert_eq!(done.code, 0, "{:#}", done.report);
            assert_eq!(done.report["permitted_for_switch"], true);
            assert_eq!(done.report["digest"], digest("a"));
            assert!(done.calls.len() == 1 && done.calls[0].starts_with("verify "));
        }
        Ok(())
    }),
    ("an image without proof never permits a switch", || {
        const CHECK: &[&str] = &["--verify-only"];
        const NO_KEY: &str = "readable, non-empty file";
        let mut publish = Publish::new();
        for flag in ["--mock", "--dry-run"] {
            publish.refused(&[flag], "Simulation performs no signing", &[])?;
            publish.refused(&[flag, CHECK[0]], "Simulation provides no signature", &[])?;
            assert_eq!(publish.run(&[flag])?.report["signing"]["simulated"], true);
            assert_eq!(publish.run(&[flag, CHECK[0]])?.report["simulated"], true);
        }
        for (fail, args, ran) in [
            ("sign", &[][..], &["sign"][..]),
            ("verify", &[], &["sign", "verify"]),
            ("verify", CHECK, &["verify"]),
        ] {
            publish.fail = fail;
            publish.refused(args, "exit 7", ran)?;
        }
        publish.fail = "";
        // No simulation makes a release for the Field stick, and no image without its digest.
        let release = ["--field-release", "no-repo", "no-archive", "no-output"];
        let release = |flags: &[&str]| {
            run(native_path("miosd")?)
                .args(["run", "mios-cosign-publish"])
                .args(release)
                .args(flags)
                .done()
        };
        for flag in ["--mock", "--dry-run", CHECK[0]] {
            let done = release(&[flag])?;
            assert_eq!(done.code, 2, "{flag}");
            has(
                &done.err,
                &["--field-release requires explicit publication"],
            )?;
        }
        let done = release(&["--image", IMAGE])?;
        assert_eq!((done.code, &*done.out), (1, ""));
        has(&done.err, &["Field release rejected."])?;
        let (one, other) = (digest("a"), digest("b"));
        for output in ["", "not-json", "null", "{}", "[]", "[null]", "[7]", "[{}]"]
            .map(String::from)
            .into_iter()
            .chain([proof(&["not-a-digest"]), proof(&[&one, &other])])
        {
            publish.proof = output;
            publish.refused(CHECK, "no unambiguous manifest proof", &["verify"])?;
        }
        publish.proof = proof(&[&one]);
        publish.image = format!("localhost:5000/mios@{other}");
        publish.refused(CHECK, "no unambiguous manifest proof", &["verify"])?;
        publish.image = IMAGE.into();

        let at = |name: &str| publish.dir.path().join(name);
        fs::remove_file(at("pub"))?;
        let signed = publish.run(&[])?;
        assert_eq!((signed.code, signed.calls.len()), (1, 1));
        assert_eq!(signed.report["signing"]["success"], true);
        assert_eq!(signed.report["ready_for_switch"], false);
        has(&signed.report["verification"].to_string(), &[NO_KEY])?;
        publish.refused(CHECK, NO_KEY, &[])?;
        for kind in ["missing", "empty", "folder", "broken link"] {
            fs::remove_file(at("key")).ok();
            match kind {
                "empty" => fs::write(at("key"), "")?,
                "folder" => fs::create_dir(at("key"))?,
                "broken link" => symlink("nowhere", at("key"))?,
                _ => {}
            }
            publish.refused(&[], NO_KEY, &[])?;
            fs::remove_dir(at("key")).ok();
        }
        fs::remove_file(at("key"))?;
        fs::write(at("key"), "a stand-in key\n")?;
        fs::write(at("pub"), "a stand-in key\n")?;
        fs::write(at("bin/cosign"), "not a program\n")?;
        publish.refused(&[], "could not run", &[])?;
        fs::remove_file(at("bin/cosign"))?;
        for args in [&[][..], CHECK] {
            publish.refused(args, "cosign is unavailable", &[])?;
        }
        Ok(())
    }),
    ("the baked registry unit listens on loopback only", || {
        const UNIT: &str = "usr/lib/systemd/system/mios-registry.service";
        let mut paths = files(r"^usr/lib/mios/mios\.d/");
        paths.extend([UNIT, "usr/share/mios/mios.toml"]);
        let image = tree(&paths);
        let render = native("mios-render-quadlets")
            .args(["--root".as_ref(), image.path().as_os_str()])
            .done()?;
        if render.code == 127 {
            return skip("needs mios-render-quadlets, which is not built");
        }
        assert_eq!(render.code, 0, "{}", render.err);
        let unit = fs::read_to_string(image.path().join(UNIT))?;
        let loopback = setting(&["network", "loopback"]).as_str().unwrap();
        let start = unit.split("\nExecStart=").nth(1).unwrap();
        let start = start.split("\nExecStop=").next().unwrap();
        // The ports stay variables, which install.env fills in at start.
        has(
            start,
            &[
                &format!(
                    "-p {loopback}:${{MIOS_PORTS_REGISTRY}}:${{MIOS_PORTS_REGISTRY_INTERNAL}} "
                ),
                "REGISTRY_HTTP_ADDR=0.0.0.0:${MIOS_PORTS_REGISTRY_INTERNAL} ",
            ],
        )?;
        lacks(start, &[":-"])?;
        assert_eq!(start.matches(" -p ").count(), 1);
        assert_eq!(
            unit_values(&unit, "Service", "EnvironmentFile"),
            ["-/etc/mios/install.env"]
        );
        assert_eq!(
            unit_values(&unit, "Install", "WantedBy"),
            ["multi-user.target"]
        );
        let baked = setting(&["build", "bake", "core"]).as_array().unwrap();
        let run = start.split_whitespace().last().unwrap();
        assert!(
            run.contains("/registry:") && baked.iter().any(|image| image.as_str() == Some(run)),
            "{run} is not baked"
        );
        Ok(())
    }),
    (
        "phase 49 activates no unsound policy, and none on a host",
        || {
            let machine = Machine::new()?;
            let same = ("", "");
            machine
                .phase(&[], same)
                .env("container", "test")
                .refused("MiOS trust anchor /usr/share/pki/containers/mios-cosign")?;
            assert_eq!(machine.read("etc/policy.json"), "");
            let typo = (
                "\npolicy_mode = \"insecureAcceptAnything\"",
                "\npolicy_mode = \"insecureAcceptEverything\"",
            );
            machine
                .phase(ANCHORS, typo)
                .env("container", "test")
                .refused("insecureAcceptEverything")?;
            assert_eq!(machine.read("etc/policy.json"), "");
            // On a running host /etc/containers belongs to the owner.
            let own = "{\"default\":[{\"type\":\"insecureAcceptAnything\"}]}\n";
            write(&machine.at("etc/policy.json"), own);
            has(&machine.phase(ANCHORS, same).ok()?, &["Not an image build"])?;
            assert_eq!(machine.read("etc/policy.json"), own);
            assert_eq!(fs::read_dir(machine.at("etc"))?.count(), 1);
            for (key, name) in ANCHORS {
                let anchor = machine.read(&format!("pki/containers/{name}.pub"));
                assert_eq!(anchor, machine.read(&format!("keys/{key}.pub")));
            }
            Ok(())
        },
    ),
    (
        "an image pulls MiOS images only when MiOS signed them",
        || {
            let machine = Machine::new()?;
            machine
                .phase(ANCHORS, ("", ""))
                .env("container", "test")
                .ok()?;
            let policy = machine.read("etc/policy.json");
            assert!(!policy.is_empty() && policy == machine.read(&format!("source/{POLICY}")));
            for (key, name) in ANCHORS {
                let anchor = machine.read(&format!("pki/containers/{name}.pub"));
                assert_eq!(anchor, machine.read(&format!("keys/{key}.pub")));
            }
            has(
                &machine.read(&format!("etc/{ATTACHMENTS}")),
                &["ghcr.io/mios-dev:\n    use-sigstore-attachments: true"],
            )?;

            let port = registry();
            let to_loopback = ["mios-dev", "other"].map(|owner| {
            format!("[[registry]]\nprefix = \"ghcr.io/{owner}\"\nlocation = \"127.0.0.1:{port}/{owner}\"\ninsecure = true\n")
        });
            write(&machine.at("etc/registries.conf"), &to_loopback.concat());
            let loopback = "etc/registries.d/loopback.yaml";
            let attach = |on: bool| {
                let yaml =
                    format!("docker:\n  127.0.0.1:{port}:\n    use-sigstore-attachments: {on}\n");
                write(&machine.at(loopback), &yaml);
            };
            attach(true);
            for (name, key) in [
                ("mios-dev/mios:signed-a", "a"),
                ("mios-dev/mios:signed-b", "b"),
                ("mios-dev/mios:signed-c", "c"),
                ("mios-dev/mios-micro:unsigned", ""),
                ("other/thing:unsigned", ""),
            ] {
                machine.push(port, name, key)?;
            }
            machine.pull("mios-dev/mios:signed-a").ok()?;
            machine.pull("mios-dev/mios:signed-b").ok()?;
            machine.pull("other/thing:unsigned").ok()?;
            let foreign = machine.pull("mios-dev/mios:signed-c");
            foreign.refused("cryptographic signature verification failed")?;
            let unsigned = "A signature was required, but no signature exists";
            machine
                .pull("mios-dev/mios-micro:unsigned")
                .refused(unsigned)?;
            // Signatures are only looked up where registries.d says so.
            attach(false);
            machine.pull("mios-dev/mios:signed-a").refused(unsigned)?;
            attach(true);
            machine.pull("mios-dev/mios:signed-a").ok()?;
            Ok(())
        },
    ),
    (
        "the kernel starts with signed modules and lockdown=integrity",
        || {
            const SCRIPT: &str = "automation/76-uki-render.sh";
            const DROP_IN: &str = "etc/cmdline.d/02-security.conf";
            const CMDLINE: &str = "usr/lib/kernel/cmdline";
            let kargs: toml::Table = text("usr/lib/bootc/kargs.d/30-security.toml").parse()?;
            let kargs = kargs["kargs"].as_array().unwrap();
            let kargs: Vec<&str> = kargs.iter().filter_map(|karg| karg.as_str()).collect();
            // The script writes the drop-in into a tree that has none.
            let image = tempfile::tempdir()?;
            let writes: Vec<&str> = text(SCRIPT)
                .lines()
                .filter(|line| line.contains("${ROOT}/etc/cmdline.d"))
                .collect();
            run("bash")
                .args(["-euc", &writes.join("\n")])
                .env("ROOT", image.path())
                .ok()?;
            let written = fs::read_to_string(image.path().join(DROP_IN))?;
            for (from, words) in [
                ("kargs.d", kargs.join(" ")),
                (DROP_IN, text(DROP_IN).into()),
                (SCRIPT, written),
                (CMDLINE, text(CMDLINE).into()),
            ] {
                let words: Vec<&str> = words
                    .lines()
                    .filter(|line| !line.starts_with('#'))
                    .flat_map(str::split_whitespace)
                    .filter(|word| word.starts_with("lockdown=") || word.contains("sig_enforce"))
                    .collect();
                assert_eq!(
                    words,
                    ["module.sig_enforce=1", "lockdown=integrity"],
                    "{from}"
                );
            }
            // The image build refuses a command line that lost one of them.
            let check = |cmdline: &str| {
                let file = image.path().join("cmdline");
                write(&file, cmdline);
                run("bash").args([SCRIPT]).env("MIOS_UKI_VERIFY_ONLY", file)
            };
            check(text(CMDLINE)).ok()?;
            for lost in ["module.sig_enforce=1", "lockdown="] {
                check(&text(CMDLINE).replace(lost, "x")).refused(&format!("cmdline: {lost}"))?;
            }
            Ok(())
        },
    ),
    (
        "a kernel module loads only with a whole signature trailer",
        || {
            const MAGIC: &str = "~Module signature append~\n";
            let dir = tempfile::tempdir()?;
            let module = format!("\x7fELF{}", "\0".repeat(200));
            let verify = |end: &str| {
                let file = dir.path().join("test.ko");
                write(&file, &format!("{module}{end}"));
                run("usr/libexec/mios/mios-livepatch")
                    .args(["--json".as_ref(), "--verify".as_ref(), file.as_os_str()])
                    .args(["--ima-log".as_ref(), dir.path().join("ima").as_os_str()])
            };
            let signed: Value = serde_json::from_str(&verify(&format!("signature{MAGIC}")).ok()?)?;
            assert_eq!(signed["signature"]["verified"], true);
            assert_eq!(signed["signature"]["has_sig_trailer"], true);
            for end in [
                "",
                "signature~Module signature INVALID~\n",
                &format!("signature{MAGIC}{}", "\0".repeat(64)),
            ] {
                let out = verify(end).refused("\"status\": \"unsigned\"")?;
                has(&out, &["\"verified\": false", "\"status\": \"failed\""])?;
            }
            Ok(())
        },
    ),
    ("a kernel without lockdown is reported", || {
        let probe = |mode: &str| {
            run("usr/libexec/mios/sec/lockdown_probe.py")
                .args(["--mock", "--mock-mode", mode, "--json"])
                .args(["--require-mode", "integrity"])
        };
        for mode in ["integrity", "confidentiality"] {
            has(&probe(mode).ok()?, &["\"compliant\": true"])?;
        }
        probe("none").refused("\"compliant\": false")?;
        // The boot check wants exactly the mode the kernel command line asks for.
        const CHECK: &str = "usr/lib/greenboot/check/wanted.d/31-kernel-lockdown.sh";
        let dir = tempfile::tempdir()?;
        let kernel = dir.path().join("lockdown");
        let script = text(CHECK).replace("/sys/kernel/security/lockdown", kernel.to_str().unwrap());
        assert_ne!(script, text(CHECK));
        let boot = |modes: &str| {
            write(&kernel, modes);
            run("bash").args(["-c", &script])
        };
        boot("none [integrity] confidentiality\n").ok()?;
        for modes in [
            "[none] integrity confidentiality\n",
            "none integrity [confidentiality]\n",
        ] {
            boot(modes).refused("image kargs declare lockdown=integrity")?;
        }
        Ok(())
    }),
];
#[test]
fn signatures() {
    table(CASES);
}
