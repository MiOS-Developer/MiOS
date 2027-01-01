// AI-hint: Tests of the container device files for GPUs: the generator as units call it, the image phases that set up GPUs, and the GPU probes.
// AI-related: src/mios-rs/mios-tests/src/support.rs, src/mios-rs/mios-tests/src/audio_video_gpu.rs, src/mios-rs/mios-runtime/src/port/mios_cdi_gen.rs, automation/20-hardware.sh, automation/22-akmod-guards.sh, automation/lib/gpu-driver-verify.sh, usr/libexec/mios/gpu-detect, usr/libexec/mios/gpu-pv-detect, usr/libexec/mios/mios-metal-vfio-gen
use crate::support::*;
use std::{fs, os::unix::fs::symlink, os::unix::fs::PermissionsExt, path::Path, path::PathBuf};
use tempfile::TempDir;

const UNITS: &str = "usr/lib/systemd/system";
const WANTS: &str = "usr/lib/systemd/system/multi-user.target.wants";
const TOOLKIT_UNITS: [&str; 2] = ["nvidia-cdi-refresh.service", "nvidia-cdi-refresh.path"];
const PV_UNIT: &str = "usr/lib/systemd/system/mios-gpu-pv-detect.service";
const PV_PROBE: &str = "usr/libexec/mios/gpu-pv-detect";
const SIGNED: &str = "nvidia=MiOS Module Signing CA,nvidia_modeset=MiOS Module Signing CA,amdgpu=Fedora kernel signing key,xe=Fedora kernel signing key,i915=Fedora kernel signing key";

/// Shell functions in place of every program that would touch the machine; each notes its call in $CALLS.
const STAND_INS: &str = r#"
for c in akmods depmod dnf dnf5 go lspci modprobe nvidia-container-cli nvidia-cdi-hook nvidia-ctk semanage systemctl wall; do
    eval "$c() { echo \"$c \$*\" >>\"\$CALLS\"; }"
done
logger() { :; }
rm() { PATH="$OUTER" command rm "$@"; }
rpm() { printf %s "$OWNER"; }
nvidia-smi() { return "$SMI"; }
systemd-detect-virt() { printf %s "$VIRT"; [[ -n $VIRT && $VIRT != none ]]; }
modinfo() {
    local kv
    [[ $1 != nvidia ]] || return 0
    while read -r -d, kv; do
        [[ ${kv%%=*} == "${@: -1}" ]] || continue
        [[ $* != *"-F signer"* ]] || echo "${kv#*=}"
        return 0
    done <<<"$MODS,"
    return 1
}
unset -f akmods lspci $MISSING
"#;
const PACKAGES: &str = r#"
warn() { echo "$*" >&2; }
die() { warn "$*"; exit 1; }
DNF_BIN=dnf5 DNF_SETOPT=() DNF_OPTS=()
_in_build_profile() { :; }
_is_section_enabled() { [[ " $OFF " != *" $1 "* ]]; }
install_packages_strict() { echo "strict:$1" >>"$CALLS"; [[ $1 != gpu-nvidia-runtime ]] || return "$INSTALL"; }
install_packages() { echo "optional:$1" >>"$CALLS"; }
mios_latest_git_ref() { return 1; }
mios_latest_git_tag_matching() { return 1; }
mios_record_resolved() { :; }
"#;

/// Writes a program through a child: a file this process holds open for writing cannot be started.
fn program(path: &Path, script: &str) -> Check {
    fs::create_dir_all(path.parent().unwrap())?;
    let save = run("sh").args([
        "-c",
        "cat >\"$0\" && chmod 755 \"$0\"",
        path.to_str().unwrap(),
    ]);
    save.input(script).ok().map(drop)
}

/// A private root to run image phases and boot scripts in: their absolute paths point into it.
struct Image(TempDir);
impl Image {
    fn new() -> Image {
        let image = Image(tempfile::tempdir().unwrap());
        for lib in ["common.sh", "packages.sh", "upstream-latest.sh"] {
            image.write(&format!("automation/lib/{lib}"), PACKAGES);
        }
        // The hardware phase's own step for Xbox controllers, which packages.sh keeps for two phases.
        let packages = image.moved("automation/lib/packages.sh");
        let step = &packages[packages.find("mios_install_xbox_modules() {").unwrap()..];
        let step = &step[..step.find("\n}\n").unwrap() + 3];
        image.write("automation/lib/packages.sh", &format!("{PACKAGES}{step}"));
        image.write("tmp/mios-kver", "6.1.0");
        image.write("usr/lib/mios/paths.sh", "");
        image.copy("usr/lib/mios/log.sh");
        for dir in [
            "etc",
            "run",
            "var/lib/mios",
            "usr/lib/modules-load.d",
            UNITS,
        ] {
            fs::create_dir_all(image.path(dir)).unwrap();
        }
        // Only these programs, so nothing installed here is started or found.
        let path = std::env::var_os("PATH").unwrap();
        for name in "awk basename bash cat chmod date dirname find grep head install ln mkdir python3 sed sort tail touch tr uname".split(' ') {
            let mut real = std::env::split_paths(&path).map(|dir| dir.join(name));
            let real = real.find(|path| path.is_file());
            let real = real.unwrap_or_else(|| panic!("no {name} on PATH"));
            fs::create_dir_all(image.path("bin")).unwrap();
            symlink(real, image.path("bin").join(name)).unwrap();
        }
        image
    }
    fn path(&self, path: &str) -> PathBuf {
        self.0.path().join(path)
    }
    fn write(&self, path: &str, text: &str) {
        write(&self.path(path), text);
    }
    fn read(&self, path: &str) -> String {
        fs::read_to_string(self.path(path)).unwrap_or_default()
    }
    fn copy(&self, path: &str) {
        self.write(path, text(path));
        let mode = fs::metadata(repo().join(path)).unwrap().permissions();
        fs::set_permissions(self.path(path), mode).unwrap();
    }
    /// The tracked script with its absolute paths moved into this root.
    fn moved(&self, path: &str) -> String {
        let fixed = regex::Regex::new(
            r#"(^|[^\w.})$/])/(usr|lib|etc|var|run|tmp|mnt|dev/dxg|dev/nvidia0)\b"#,
        );
        let root = self.0.path().display();
        let moved = fixed
            .unwrap()
            .replace_all(text(path), format!("${{1}}{root}/$2"));
        moved.into_owned()
    }
    fn run(&self, path: &str, vars: &[(&str, &str)]) -> Result<Done, Box<dyn std::error::Error>> {
        self.write(path, &format!("{STAND_INS}{}", self.moved(path)));
        fs::remove_file(self.path("calls")).ok();
        let bin = self.path("bin");
        let mut run = run(bin.join("bash"))
            .args([self.path(path)])
            .env("PATH", &bin);
        let defaults = [
            ("INSTALL", "0"),
            ("MODS", SIGNED),
            ("MISSING", ""),
            ("OFF", ""),
            ("SMI", "1"),
        ];
        for (name, value) in defaults
            .iter()
            .chain(&[("OWNER", "nvidia-container-toolkit-base"), ("VIRT", "none")])
            .chain(vars)
        {
            run = run.env(name, value);
        }
        run.env("OUTER", std::env::var_os("PATH").unwrap())
            .env("CALLS", self.path("calls"))
            .env("MIOS_TOML", self.path("mios.toml"))
            .env("MIOS_MIOSD_BIN", self.path("miosd"))
            .done()
    }
    fn link(&self, unit: &str) -> Option<PathBuf> {
        fs::read_link(self.path(WANTS).join(unit)).ok()
    }
}

/// What a phase must do: exit well or not, and what its output says.
fn outcome(what: &str, done: &Done, good: bool, says: &str) -> Check {
    let all = format!("{}{}", done.out, done.err);
    if (done.code == 0) != good || !all.contains(says) {
        return Err(format!("{what}: exit {}, expected {says:?}\n{all}", done.code).into());
    }
    Ok(())
}

/// A root ready for automation/20-hardware.sh.
fn hardware(strict: bool) -> Image {
    let image = Image::new();
    for unit in TOOLKIT_UNITS {
        image.write(&format!("{UNITS}/{unit}"), "[Unit]\n");
    }
    for lib in ["module-sign.sh", "gpu-driver-verify.sh"] {
        let path = format!("automation/lib/{lib}");
        image.write(&path, &image.moved(&path));
    }
    let native = repo().join("tools/lib/native.sh");
    let getter = format!(
        "#!/bin/bash\nexec bash '{}' mios-toml-get \"$@\"\n",
        native.display()
    );
    program(&image.path("usr/bin/mios-toml-get"), &getter).unwrap();
    image.copy(PV_PROBE);
    image.copy(PV_UNIT);
    let mut drivers = setting(&["build", "host_gpu_drivers"])
        .as_table()
        .unwrap()
        .clone();
    drivers.insert("strict".into(), strict.into());
    let mut build = toml::Table::new();
    build.insert("host_gpu_drivers".into(), drivers.into());
    build.insert(
        "module_signing".into(),
        setting(&["build", "module_signing"]).clone(),
    );
    let mut settings = toml::Table::new();
    settings.insert("build".into(), build.into());
    image.write("mios.toml", &settings.to_string());
    image
}
const HARDWARE: &str = "automation/20-hardware.sh";

pub const CASES: &[Case] = &[
    ("mios-cdi-gen answers the refresh unit and asks the toolkit on PATH", || {
        let dir = tempfile::tempdir()?;
        let (root, out) = (dir.path(), dir.path().join("cdi"));
        let cdi = |args: &[&str]| {
            miosd("mios-cdi-gen")
                .args(args)
                .args(["--json", "--output-dir"])
                .args([&out])
                .env("MIOS_CDI_GEN_ROOT", root)
                .env("MIOS_CDI_GEN_TOML", "/nonexistent")
                .path_first(&root.join("bin"))
                .done()
        };
        has(&miosd("mios-cdi-gen").args(["--help"]).ok()?, &["--check-nvidia-owner"])?;
        let done = cdi(&["--check-nvidia-owner"])?;
        assert_eq!(done.code, 1, "{done:?}");
        has(&done.out, &[r#""host_owned": false"#])?;

        let device = root.join("sys/bus/pci/devices/0000:01:00.0");
        write(&device.join("vendor"), "0x10de\n");
        write(&device.join("class"), "0x030000\n");
        symlink("/x/drivers/nvidia", device.join("driver"))?;
        let information = "proc/driver/nvidia/gpus/0000:01:00.0/information";
        write(&root.join(information), "Device Minor: 0\n");
        fs::create_dir(root.join("dev"))?;
        for node in ["nvidia0", "nvidiactl"] {
            symlink("/dev/null", root.join("dev").join(node))?;
        }
        let done = cdi(&["--check-nvidia-owner"])?;
        assert_eq!(done.code, 0, "{done:?}");
        has(&done.out, &[r#""host_owned": true"#])?;
        assert!(!out.exists(), "asking who owns the GPU wrote files");

        let tool = root.join("bin/nvidia-ctk");
        let spec = serde_json::json!({
            "cdiVersion": "0.8.0", "kind": "nvidia.com/gpu",
            "devices": [{"name": "0", "containerEdits": {"deviceNodes": [{"path": "/dev/nvidia0"}]}}],
            "containerEdits": {
                "deviceNodes": [{"path": "/dev/nvidiactl"}],
                "mounts": [{"hostPath": tool}],
                "hooks": [{"path": tool}],
            },
        });
        program(&tool, &format!("#!/bin/sh\ncat <<'E'\n{spec}\nE\n"))?;
        let done = cdi(&["--vendor", "nvidia"])?;
        assert_eq!(done.code, 0, "{done:?}");
        let written: serde_json::Value = serde_json::from_str(&fs::read_to_string(out.join("nvidia.yaml"))?)?;
        assert_eq!(written, spec);
        Ok(())
    }),
    ("the hardware phase needs the whole NVIDIA container runtime", || {
        let gone = |unit: &'static str| (unit, "", false, unit);
        for (missing_unit, vars, good, says) in [
            ("", "", true, "GPU stack"),
            ("", "MISSING=nvidia-ctk", false, "command is missing: nvidia-ctk"),
            ("", "MISSING=nvidia-container-cli", false, "command is missing: nvidia-container-cli"),
            ("", "MISSING=nvidia-cdi-hook", false, "command is missing: nvidia-cdi-hook"),
            ("", "INSTALL=7", false, ""),
            ("", "OWNER=unrelated-package", false, "official NVIDIA runtime unit is missing"),
            ("", "OFF=gpu-nvidia-runtime", false, "requires selected"),
            ("", "OFF=gpu-nvidia-runtime gpu-nvidia", true, "GPU stack"),
            gone(TOOLKIT_UNITS[0]),
            gone(TOOLKIT_UNITS[1]),
        ] {
            let image = hardware(false);
            if !missing_unit.is_empty() {
                fs::remove_file(image.path(UNITS).join(missing_unit))?;
            }
            let vars: Vec<_> = vars.split_once('=').into_iter().collect();
            let done = image.run(HARDWARE, &vars)?;
            outcome(&format!("{vars:?}"), &done, good, says)?;
            let calls = image.read("calls");
            // The driver is there already, so only the runtime is installed, and no spec is made.
            lacks(&calls, &["optional:gpu-nvidia\n", "nvidia-ctk"])?;
            let off = vars.iter().any(|(name, _)| *name == "OFF");
            assert_eq!(calls.contains("strict:gpu-nvidia-runtime\n"), !off, "{vars:?}");
            if vars.first() == Some(&("INSTALL", "7")) {
                assert_eq!(done.code, 7, "the installer's own status");
            }
        }
        Ok(())
    }),
    ("the hardware phase checks who signed the GPU modules", || {
        let without = |module: &str, signer: &str| {
            let (start, rest) = SIGNED.split_once(&format!("{module}=")).unwrap();
            let (_, rest) = rest.split_once(',').unwrap();
            format!("{start}{module}={signer},{rest}")
        };
        let unsigned = without("amdgpu", "");
        let foreign = without("nvidia", "akmods throwaway");
        for (mods, strict, good, says) in [
            (SIGNED, true, true, "nvidia/nvidia signed by 'MiOS Module Signing CA'"),
            (&unsigned, true, false, "amd/amdgpu is UNSIGNED"),
            (&unsigned, true, false, "GPU driver verification failed"),
            (&unsigned, false, true, "amd/amdgpu is UNSIGNED"),
            (&foreign, true, false, "not the MiOS module authority"),
            ("amdgpu=Fedora kernel signing key", true, true, "nvidia/nvidia not present"),
        ] {
            outcome(says, &hardware(strict).run(HARDWARE, &[("MODS", mods)])?, good, says)?;
        }
        let names = |key| setting(&["build", "host_gpu_drivers", key]).as_array().unwrap();
        for (key, wanted) in [("amd", vec!["amdgpu"]), ("intel", vec!["xe", "i915"])] {
            assert!(wanted.iter().all(|name| names(key).contains(&(*name).into())), "{key}");
        }
        assert!(names("mios_signed").iter().all(|name| names("nvidia").contains(name)));
        Ok(())
    }),
    ("the hardware phase enables the shipped GPU-PV probe and never invents one", || {
        for (missing, mode) in [("", 0o755), (PV_PROBE, 0), (PV_UNIT, 0), ("", 0o644)] {
            let image = hardware(false);
            if missing.is_empty() {
                fs::set_permissions(image.path(PV_PROBE), fs::Permissions::from_mode(mode))?;
            } else {
                fs::remove_file(image.path(missing))?;
            }
            let good = mode == 0o755;
            let says = if good { "GPU-PV shim installed" } else { "Canonical GPU-PV" };
            outcome(missing, &image.run(HARDWARE, &[])?, good, says)?;
            for path in [PV_PROBE, PV_UNIT] {
                let expected = if path == missing { "" } else { text(path) };
                assert_eq!(image.read(path), expected, "{path} was rewritten");
            }
            let link = good.then(|| "../mios-gpu-pv-detect.service".into());
            assert_eq!(image.link("mios-gpu-pv-detect.service"), link);
        }
        Ok(())
    }),
    ("the NVIDIA unit guards are the ones the guard phase writes", || {
        let image = Image::new();
        let phase = "automation/22-akmod-guards.sh";
        outcome(phase, &image.run(phase, &[])?, true, "7 drop-ins installed")?;
        let guards = files(r"^usr/lib/systemd/system/.*/10-mios-akmod-guard\.conf$");
        assert_eq!(guards.len(), 7);
        let root = image.0.path().to_str().unwrap();
        for guard in guards {
            assert_eq!(image.read(guard).replace(root, ""), text(guard), "{guard}");
        }
        let conditions = |unit: &str| {
            let guard = format!("{UNITS}/{unit}.service.d/10-mios-akmod-guard.conf");
            unit_values(text(&guard), "Service", "ExecCondition")
        };
        // The empty line drops the inherited module check: a driver on disk does not make the GPU ours.
        let owner = "/usr/libexec/mios/mios-cdi-gen --check-nvidia-owner";
        assert_eq!(conditions("nvidia-cdi-refresh"), ["", owner]);
        let conditions = conditions("nvidia-persistenced").join("\n");
        has(&conditions, &["modules.dep", "/sys/bus/pci/drivers/nvidia/"])
    }),
    ("the GPU phases hand over to miosd and keep their own fallback", || {
        // The phase, its miosd step, what a miosd failure does, and a unit the fallback enables.
        for (phase, step, stops, unit) in [
            ("23-gpu-passthrough", "passthrough", true, "nvidia-cdi-refresh.path"),
            ("25-gpu-cdi-toolkits", "spec", false, ""),
            ("26-nvidia-cdi-refresh", "refresh", true, "nvidia-cdi-refresh.service"),
            ("27-vm-gating", "vm-gating", true, ""),
        ] {
            let path = format!("automation/{phase}.sh");
            let image = Image::new();
            program(&image.path("miosd"), "#!/bin/sh\necho \"miosd $*\" >>\"$CALLS\"\nexit \"$MIOSD\"\n")?;
            for unit in TOOLKIT_UNITS {
                image.write(&format!("{UNITS}/{unit}"), "");
            }
            let call = format!("miosd render-cdi --root / --phase {step}\n");
            for (status, good) in [("0", true), ("1", !stops)] {
                outcome(phase, &image.run(&path, &[("MIOSD", status)])?, good, "")?;
                has(&image.read("calls"), &[&call])?;
                lacks(&image.read("calls"), &["nvidia-ctk", "systemctl"])?;
                assert!(!image.path(WANTS).exists(), "{phase} did miosd's work too");
            }
            outcome(phase, &image.run(&path, &[("MIOS_NATIVE", "0")])?, true, "")?;
            lacks(&image.read("calls"), &["miosd", "nvidia-ctk"])?;
            if !unit.is_empty() {
                assert_eq!(image.link(unit), Some(format!("../{unit}").into()));
            }
            let modules = image.read("usr/lib/modules-load.d/mios.conf");
            assert_eq!(modules.contains("hv_sock"), step == "vm-gating", "{phase}");
            assert!(!image.path("etc/cdi").exists());
        }

        let phase = "automation/26-nvidia-cdi-refresh.sh";
        for unit in TOOLKIT_UNITS {
            let image = Image::new();
            let other = TOOLKIT_UNITS.into_iter().find(|other| *other != unit).unwrap();
            image.write(&format!("{UNITS}/{other}"), "");
            outcome(unit, &image.run(phase, &[("MIOS_NATIVE", "0")])?, false, unit)?;
            let off = [("MIOS_NATIVE", "0"), ("OFF", "gpu-nvidia-runtime")];
            outcome(unit, &image.run(phase, &off)?, true, "outside the selected")?;
        }
        Ok(())
    }),
    ("a failing virtualization probe means bare metal", || {
        let image = Image::new();
        let probe = "usr/libexec/mios/gpu-detect";
        let (conf, renderer) = ("etc/modprobe.d/99-mios-virt-gpu.conf", "etc/environment.d/60-mios-renderer.conf");
        fs::create_dir_all(image.path("etc/modprobe.d"))?;
        for (virt, dxg, seen, blocked) in [
            ("microsoft", false, "microsoft", true),
            ("none", false, "none", false),
            ("microsoft", true, "microsoft", false),
            ("", true, "none", false),
        ] {
            if dxg {
                image.write("dev/dxg", "");
            }
            let done = image.run(probe, &[("VIRT", virt)])?;
            outcome(virt, &done, true, &format!("Virtualization: {seen}\n"))?;
            assert_eq!(image.read(conf).contains("install nvidia /bin/false"), blocked, "{virt} {dxg}");
            let software = image.read(renderer).contains("GSK_RENDERER=ngl");
            assert_eq!(software, seen != "none", "{virt} {dxg}");
        }
        Ok(())
    }),
    ("the GPU-PV probe records the time and what it saw", || {
        let image = Image::new();
        let now = || run("date").args(["-u", "+%Y-%m-%dT%H:%M:%SZ"]).ok();
        for (seen, smi) in [("0", "1"), ("1", "0")] {
            if seen == "1" {
                image.write("dev/dxg", "");
                fs::create_dir_all(image.path("mnt/wslg/.X11-unix"))?;
            }
            let before = now()?;
            outcome(seen, &image.run(PV_PROBE, &[("SMI", smi)])?, true, "")?;
            let status = image.read("run/mios/gpu-pv.status");
            let (time, flags) = status.split_once('\n').ok_or("no status")?;
            let time = time.strip_prefix("Timestamp=").ok_or("no time")?;
            assert!(before.trim() <= time && time <= now()?.trim(), "{time}");
            let expected = format!("Gpu_pv_present={seen}\nWslg_active={seen}\nNvidia_in_guest={seen}\n");
            assert_eq!(flags, expected);
        }
        Ok(())
    }),
    ("bare-metal GPUs are assigned by class, never by PCI address", || {
        let generate = |toml: &Path| run(repo().join("usr/libexec/mios/mios-metal-vfio-gen")).args([toml]);
        let shipped = generate(&repo().join("usr/share/mios/mios.toml")).ok()?;
        assert!(setting(&["metal", "gpu", "classes", "discrete"]).is_table());
        let mode = setting(&["metal", "dgpumode"]).as_str().unwrap();
        has(&shipped, &[&format!("MIOS_METAL_DGPU_MODE=\"{mode}\"\n")])?;
        let dir = tempfile::tempdir()?;
        let toml = dir.path().join("mios.toml");
        for (assignments, class, says) in [
            ("a = ['discrete']", "0x03", ""),
            ("a = ['0000:01:00.0']", "0x03", "'0000:01:00.0'"),
            ("a = ['discrete']", "0000:01:00.0", "discrete holds a PCI address"),
            ("a = ['other']", "0x03", "does not define"),
            ("a = ['discrete'], b = ['discrete']", "0x03", "assigned to both"),
        ] {
            write(&toml, &format!("[metal.gpu]\nassignments = {{ {assignments} }}\n[metal.gpu.classes.discrete]\npci_class = '{class}'\n"));
            if says.is_empty() {
                generate(&toml).ok()?;
            } else {
                generate(&toml).refused(says)?;
            }
        }
        Ok(())
    }),
    ("GPU settings: every vendor has nodes, and NVIDIA's runtime comes from the stable repository", || {
        for (vendor, spec) in setting(&["gpu", "cdi"]).as_table().unwrap() {
            if spec.get("device").is_some() {
                let nodes = setting(&["gpu", "render_cdi", vendor, "device_nodes"]);
                assert!(!nodes.as_array().unwrap().is_empty(), "{vendor}");
            }
        }
        let permissions = setting(&["gpu", "cdi", "scope", "permissions"]).as_str().unwrap();
        assert!(["r", "w", "rw", "rwm"].contains(&permissions), "{permissions}");

        let names = |path: &[&str]| {
            let list = setting(path).as_array().unwrap().iter();
            let mut names: Vec<_> = list.map(|name| name.as_str().unwrap()).collect();
            names.sort_unstable();
            names
        };
        assert_eq!(
            names(&["packages", "gpu-nvidia-runtime", "pkgs"]),
            [
                "libnvidia-container-tools",
                "libnvidia-container1",
                "nvidia-container-toolkit",
                "nvidia-container-toolkit-base",
            ]
        );
        for path in [&["packages", "gpu-nvidia", "requires_sections"], &["bootstrap", "linux", "categories"]] {
            assert!(names(path).contains(&"gpu-nvidia-runtime"), "{path:?}");
        }
        let repository = |key| setting(&["repos", "external", "nvidia-container-toolkit", key]);
        for key in ["enabled", "repo_gpgcheck"] {
            assert_eq!(repository(key).as_bool(), Some(true), "{key}");
        }
        let url = repository("baseurl").as_str().unwrap();
        assert!(url.contains("/stable/rpm/") && !url.contains("/experimental/"), "{url}");
        let key = "https://nvidia.github.io/libnvidia-container/gpgkey";
        assert_eq!(repository("gpgkey").as_str(), Some(key));
        Ok(())
    }),
];
