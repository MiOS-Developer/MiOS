// AI-hint: Rust CLI entry point for mios-install -- installs [image].ref to a disk, a mounted root, or over the running root through the image's own bootc.
// AI-related: tools/native/mios-install/src/lib.rs, usr/share/mios/mios.toml, usr/libexec/mios/deploy/baremetal_install.py
// AI-functions: main, run, parse, ssot

#![forbid(unsafe_code)]
#![warn(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

#[cfg(target_os = "linux")]
use mios_install::{answer, check_target_root, plan_filesystem};
use mios_install::{
    boot_disks, default_sys, existing_root_preflight, loaded_ref, mock_disks, plan,
    plan_existing_root, plan_offline, rank, root_fstype, scan, select, uefi, FsOpts, Source,
};
use mios_resolver::runtime;
use std::path::PathBuf;
use std::process::{Command, ExitCode};

const USAGE: &str = "usage: mios-install disk [--target-disk DEV | --auto-select] [--image-ref REF]
                         [--source oci-archive:PATH] [--filesystem xfs|ext4|btrfs]
                         [--yes] [--force] [--dry-run] [--mock] [--json]
       mios-install filesystem ROOT [--image-ref REF] [--source oci-archive:PATH]
                         [--root-mount-spec SPEC] [--boot-mount-spec SPEC] [--skip-finalize]
                         [--answer-file PATH | --no-answer]
                         [--yes] [--force] [--dry-run] [--json]
       mios-install existing-root [--image-ref REF] [--cleanup] [--yes] [--force] [--dry-run] [--json]
       mios-install run TOOL [ARGS]   (Xbox image and Windows setup tools; no TOOL lists them)
       mios-install mutable VERB [OPTIONS]   (Linux artifact deployment; see deploy-model.md)

The mutable verbs are seal, source-check, inventory, plan, apply, rollback,
rpm-plan and rpm-prepare. Mutable apply requires an exact ready reviewed plan.

Bootc modes install [image].ref from mios.toml by running the image's own bootc in a
privileged podman container. `disk` erases DEV (`bootc install to-disk --wipe`);
a disk backing the running system is always refused. `filesystem` deploys into
an empty root filesystem mounted at ROOT (`bootc install to-filesystem`), for
layouts partitioned beforehand. `existing-root` installs
over the running system (`bootc install to-existing-root`), which keeps running
until reboot; --cleanup removes the previous install's files at first boot.
--source installs offline: the archive is loaded with podman, the loaded image
([image].local_tag) runs bootc, and the host tracks [image].ref for upgrades.
With --skip-finalize, `filesystem` also provisions identity: it resolves the install
answer ([install.answer]: the MiOS-Repo partition, then its URL, then a prompt on a TTY)
before installing, fails if there is none (--no-answer opts out), and writes the answer's
headscale pre-auth key and k3s join token as systemd-creds ciphertext into the target's
/etc/credstore.encrypted -- never a plain file.
`existing-root` refuses a root filesystem without fs-verity when
[security].composefs_mode needs it (xfs under `verity`).
A real bootc install needs --yes. --force only skips the UEFI and fs-verity checks.
";

#[derive(Default)]
struct Args {
    verb: String,
    cleanup: bool,
    source: Option<Source>,
    target: Option<String>,
    auto: bool,
    image: Option<String>,
    filesystem: Option<String>,
    yes: bool,
    force: bool,
    dry_run: bool,
    mock: bool,
    json: bool,
    sys: Option<PathBuf>,
    mounts: Option<PathBuf>,
    root: Option<String>,
    fs_opts: FsOpts,
    answer_file: Option<PathBuf>,
    answer_dir: Option<PathBuf>,
    no_answer: bool,
}

fn parse(argv: &[String]) -> Result<Args, String> {
    let mut a = Args::default();
    let mut it = argv.iter();
    match it.next().map(String::as_str) {
        Some(v @ ("disk" | "existing-root" | "filesystem")) => a.verb = v.to_string(),
        Some("-h" | "--help") => return Err(String::new()),
        Some(other) => return Err(format!("unknown verb {other:?}")),
        None => return Err("a verb is required".into()),
    }
    while let Some(arg) = it.next() {
        let mut value = |flag: &str| {
            it.next()
                .cloned()
                .ok_or_else(|| format!("{flag} needs a value"))
        };
        match arg.as_str() {
            "--target-disk" => a.target = Some(value("--target-disk")?),
            "--image-ref" => a.image = Some(value("--image-ref")?),
            "--source" => a.source = Some(Source::parse(&value("--source")?)?),
            "--filesystem" => {
                let fs = value("--filesystem")?;
                if !matches!(fs.as_str(), "xfs" | "ext4" | "btrfs") {
                    return Err(format!(
                        "--filesystem {fs:?} is not one of bootc's xfs | ext4 | btrfs"
                    ));
                }
                a.filesystem = Some(fs);
            }
            // Test hook: read a fixture tree instead of /sys.
            "--sysfs" => a.sys = Some(PathBuf::from(value("--sysfs")?)),
            // Test hook: read a fixture mount table instead of /proc/self/mounts.
            "--mounts" => a.mounts = Some(PathBuf::from(value("--mounts")?)),
            "--root-mount-spec" => a.fs_opts.root_mount_spec = Some(value("--root-mount-spec")?),
            "--boot-mount-spec" => a.fs_opts.boot_mount_spec = Some(value("--boot-mount-spec")?),
            "--skip-finalize" => a.fs_opts.skip_finalize = true,
            "--answer-file" => a.answer_file = Some(PathBuf::from(value("--answer-file")?)),
            // Test hook: read the answer file from this directory instead of the MiOS-Repo partition.
            "--answer-dir" => a.answer_dir = Some(PathBuf::from(value("--answer-dir")?)),
            "--no-answer" => a.no_answer = true,
            "--auto-select" => a.auto = true,
            "--cleanup" => a.cleanup = true,
            "--yes" => a.yes = true,
            "--force" => a.force = true,
            "--dry-run" => a.dry_run = true,
            "--mock" => a.mock = true,
            "--json" => a.json = true,
            "-h" | "--help" => return Err(String::new()),
            root if a.verb == "filesystem" && a.root.is_none() && !root.starts_with('-') => {
                a.root = Some(root.to_string())
            }
            other => return Err(format!("unknown option {other:?}")),
        }
    }
    let disk_only =
        a.target.is_some() || a.auto || a.filesystem.is_some() || a.mock || a.source.is_some();
    if a.verb == "existing-root" && disk_only {
        return Err(
            "--target-disk, --auto-select, --filesystem, --source and --mock apply to `disk` only"
                .into(),
        );
    }
    if a.verb != "existing-root" && a.cleanup {
        return Err("--cleanup applies to `existing-root` only".into());
    }
    let fs_only = a.fs_opts.root_mount_spec.is_some()
        || a.fs_opts.boot_mount_spec.is_some()
        || a.fs_opts.skip_finalize;
    if a.verb != "filesystem" && fs_only {
        return Err(
            "--root-mount-spec, --boot-mount-spec and --skip-finalize apply to `filesystem` only"
                .into(),
        );
    }
    if a.verb != "filesystem" && (a.answer_file.is_some() || a.answer_dir.is_some() || a.no_answer)
    {
        return Err("--answer-file and --no-answer apply to `filesystem` only".into());
    }
    if a.no_answer && a.answer_file.is_some() {
        return Err("--answer-file and --no-answer exclude each other".into());
    }
    if a.verb == "filesystem" {
        if a.root.is_none() {
            return Err("`filesystem` needs the mounted target root, e.g. /mnt/target".into());
        }
        if a.target.is_some() || a.auto || a.filesystem.is_some() || a.mock {
            return Err(
                "--target-disk, --auto-select, --filesystem and --mock apply to `disk` only".into(),
            );
        }
    }
    Ok(a)
}

/// Run the planned command; a real install needs --yes.
fn execute(command: &[String], yes: bool, what: String) -> Result<(), String> {
    if !yes {
        return Err(format!("{what}; pass --yes to confirm"));
    }
    let status = Command::new(&command[0])
        .args(&command[1..])
        .status()
        .map_err(|e| format!("could not run {}: {e}", command[0]))?;
    if !status.success() {
        return Err(format!("{} exited with {status}", command.join(" ")));
    }
    Ok(())
}

/// Load an offline archive (after --yes only) and rewrite the planned
/// image to the one podman reports as loaded, not an assumed tag.
fn apply_preload(preload: &[Vec<String>], command: &mut [String]) -> Result<(), String> {
    let Some(load) = preload.first() else {
        return Ok(());
    };
    let out = Command::new(&load[0])
        .args(&load[1..])
        .output()
        .map_err(|e| format!("could not run {}: {e}", load[0]))?;
    if !out.status.success() {
        return Err(format!("{} exited with {}", load.join(" "), out.status));
    }
    let got = loaded_ref(&String::from_utf8_lossy(&out.stdout))
        .ok_or_else(|| format!("{} reported no loaded image", load.join(" ")))?;
    let planned = ssot("MIOS_LOCAL_TAG")?;
    for part in command.iter_mut() {
        if *part == planned {
            *part = got.clone();
        }
    }
    Ok(())
}

/// A value from the environment or the layered mios.toml; never a literal.
fn ssot(name: &str) -> Result<String, String> {
    runtime::require(name).map_err(|e| e.to_string())
}

/// Resolve the install answer: --answer-file, else the MiOS-Repo partition,
/// else [install.answer].url, else a prompt on a TTY.
#[cfg(target_os = "linux")]
fn resolve_answer(a: &Args) -> Result<answer::Resolved, String> {
    if let Some(p) = &a.answer_file {
        let text = std::fs::read_to_string(p)
            .map_err(|e| format!("install answer file {}: {e}", p.display()))?;
        return Ok(answer::Resolved::Found(
            answer::parse(&text)?,
            answer::Via::Partition,
        ));
    }
    let label = ssot("MIOS_INSTALL_ANSWER_LABEL")?;
    let file = ssot("MIOS_INSTALL_ANSWER_FILE")?;
    let url = runtime::get("MIOS_INSTALL_ANSWER_URL").unwrap_or_default();
    let timeout: u64 = ssot("MIOS_INSTALL_ANSWER_URL_TIMEOUT_S")?
        .parse()
        .map_err(|_| {
            "[install.answer].url_timeout_s is not a whole number of seconds".to_string()
        })?;
    answer::resolve_or_plan(
        a.dry_run || a.mock,
        || answer::planned_sources(&label, &file, &url),
        || match &a.answer_dir {
            Some(d) => answer::read_answer_file(d, &file),
            None => answer::read_from_partition(&label, &file),
        },
        || answer::read_from_url(&url, timeout),
        answer::read_interactive,
    )
}

fn run(a: &Args) -> Result<serde_json::Value, String> {
    let image = match &a.image {
        Some(i) => i.clone(),
        None => ssot("MIOS_IMAGE_REF")?,
    };
    let bound = ssot("MIOS_BOOTC_INSTALL_BOUND_IMAGES")?;
    if !matches!(bound.as_str(), "stored" | "pull") {
        return Err(format!(
            "[bootc_install].bound_images = {bound:?} is not bootc's stored | pull"
        ));
    }
    let min_gb: u64 = ssot("MIOS_BOOTC_INSTALL_ROOT_MIN_GB")?
        .parse()
        .map_err(|_| "[bootc_install].root_min_gb is not a whole number of GB".to_string())?;
    let min_bytes = min_gb * 1024 * 1024 * 1024;

    let sys = a.sys.clone().unwrap_or_else(default_sys);
    let run_it = !a.dry_run && !a.mock;
    if a.verb == "existing-root" {
        if !uefi(&sys) && !a.force {
            return Err(
                "MiOS requires UEFI firmware (/sys/firmware/efi is absent); --force skips this check"
                    .into(),
            );
        }
        let composefs_mode = ssot("MIOS_SECURITY_COMPOSEFS_MODE")?;
        let mounts_path = a
            .mounts
            .clone()
            .unwrap_or_else(|| PathBuf::from("/proc/self/mounts"));
        let mounts = std::fs::read_to_string(&mounts_path).unwrap_or_default();
        let fstype = root_fstype(&mounts).unwrap_or_default();
        if !a.force {
            existing_root_preflight(&fstype, &composefs_mode)
                .map_err(|e| format!("{e}; --force skips this check"))?;
        }
        let command = plan_existing_root(&image, &bound, a.cleanup);
        if run_it {
            execute(
                &command,
                a.yes,
                format!("this replaces the running system with {image} at next boot"),
            )?;
        }
        return Ok(serde_json::json!({
            "status": "success",
            "mode": "existing-root",
            "image_ref": image,
            "bound_images": bound,
            "cleanup": a.cleanup,
            "root_fstype": fstype,
            "composefs_mode": composefs_mode,
            "command": command,
            "executed": run_it,
            "dry_run": a.dry_run,
        }));
    }
    // This path verifies a mounted tree using Linux mountinfo and systemd credentials.
    #[cfg(not(target_os = "linux"))]
    if a.verb == "filesystem" {
        return Err("filesystem deployment requires Linux".into());
    }
    #[cfg(target_os = "linux")]
    if a.verb == "filesystem" {
        if !uefi(&sys) && !a.force {
            return Err(
                "MiOS requires UEFI firmware (/sys/firmware/efi is absent); --force skips this check"
                    .into(),
            );
        }
        let root = a.root.clone().unwrap_or_default();
        let mountinfo = std::fs::read_to_string("/proc/self/mountinfo").unwrap_or_default();
        let entries: Vec<String> = std::fs::read_dir(&root)
            .map_err(|e| format!("cannot read {root}: {e}"))?
            .flatten()
            .map(|e| e.file_name().to_string_lossy().to_string())
            .collect();
        check_target_root(&root, &mountinfo, &entries)?;
        let (run_ref, track, preload) = match &a.source {
            Some(Source::OciArchive(path)) => (
                ssot("MIOS_LOCAL_TAG")?,
                Some(image.clone()),
                vec![vec![
                    "podman".to_string(),
                    "load".into(),
                    "-i".into(),
                    path.clone(),
                ]],
            ),
            None => (image.clone(), None, Vec::new()),
        };
        let mut command = plan_filesystem(&run_ref, track.as_deref(), &root, &bound, &a.fs_opts);
        // Identity is resolved before the install so a missing answer costs nothing.
        let provision = a.fs_opts.skip_finalize && !a.no_answer;
        let resolved = if provision {
            Some(resolve_answer(a)?)
        } else {
            None
        };
        let planned = match &resolved {
            Some(answer::Resolved::Planned(v)) => Some(v.clone()),
            _ => None,
        };
        let mut credentials: Vec<String> = Vec::new();
        if run_it {
            if a.yes {
                apply_preload(&preload, &mut command)?;
            }
            execute(&command, a.yes, format!("this deploys {image} into {root}"))?;
            if let Some(answer::Resolved::Found(ans, _)) = &resolved {
                credentials = answer::write_credentials(
                    std::path::Path::new(&root),
                    ans,
                    &answer::run_with_stdin,
                )?;
            }
        }
        return Ok(serde_json::json!({
            "answer_source": match &resolved {
                Some(answer::Resolved::Found(_, v)) => Some(format!("{v:?}").to_lowercase()),
                _ => None,
            },
            "answer_planned": planned,
            "credentials": credentials,
            "status": "success",
            "mode": "filesystem",
            "image_ref": image,
            "root": root,
            "bound_images": bound,
            "preload": preload,
            "command": command,
            "executed": run_it,
            "dry_run": a.dry_run,
        }));
    }
    let (disks, boot, is_uefi) = if a.mock {
        let (d, b) = mock_disks();
        (d, b, true)
    } else {
        let mountinfo = std::fs::read_to_string("/proc/self/mountinfo").unwrap_or_default();
        (scan(&sys), boot_disks(&sys, &mountinfo), uefi(&sys))
    };
    if !is_uefi && !a.force {
        return Err(
            "MiOS requires UEFI firmware (/sys/firmware/efi is absent); --force skips this check"
                .into(),
        );
    }
    let ranked = rank(disks, &boot, min_bytes);
    let target = select(&ranked, a.target.as_deref(), a.auto)?;
    let p = match &a.source {
        Some(src) => plan_offline(
            &image,
            src,
            &ssot("MIOS_LOCAL_TAG")?,
            target,
            a.filesystem.as_deref(),
            &bound,
            is_uefi,
        ),
        None => plan(&image, target, a.filesystem.as_deref(), &bound, is_uefi),
    };

    if run_it {
        let mut command = p.command.clone();
        if a.yes && !p.preload.is_empty() {
            // Loading an offline archive can take minutes. Revalidate the exact
            // previously selected disk after preload, without ranking a replacement.
            let sequence = || {
                std::fs::read_to_string(sys.join("block").join(&p.target.name).join("diskseq"))
                    .map_err(|e| format!("cannot identify install disk: {e}"))?
                    .trim()
                    .parse::<u64>()
                    .map_err(|e| format!("invalid install disk sequence: {e}"))
            };
            let before = sequence()?;
            apply_preload(&p.preload, &mut command)?;
            let mounts = std::fs::read_to_string("/proc/self/mountinfo")
                .map_err(|e| format!("cannot recheck boot media: {e}"))?;
            let now = rank(scan(&sys), &boot_disks(&sys, &mounts), min_bytes);
            if before == 0
                || select(&now, Some(&p.target.device_path), false)? != p.target
                || sequence()? != before
            {
                return Err("install disk changed during preflight".into());
            }
        }
        execute(
            &command,
            a.yes,
            format!(
                "this ERASES {} ({}, {} GB, serial {})",
                p.target.device_path,
                p.target.model,
                p.target.size_bytes / (1024 * 1024 * 1024),
                p.target.serial
            ),
        )?;
    }
    let mut v = serde_json::to_value(&p).map_err(|e| e.to_string())?;
    if let Some(o) = v.as_object_mut() {
        o.insert("status".into(), "success".into());
        o.insert("mode".into(), "disk".into());
        o.insert("executed".into(), run_it.into());
        o.insert("dry_run".into(), a.dry_run.into());
        o.insert("mock".into(), a.mock.into());
    }
    Ok(v)
}

fn main() -> ExitCode {
    // Read lossily: std::env::args() panics on an argument that is not UTF-8.
    let mut argv: Vec<String> = std::env::args_os()
        .map(|arg| arg.to_string_lossy().into_owned())
        .collect();
    #[cfg(target_os = "linux")]
    if let Some(code) = mios_install::xbox::dispatch(&argv) {
        return ExitCode::from(u8::try_from(code).unwrap_or(1));
    }
    argv.drain(..argv.len().min(1));
    if argv.first().is_some_and(|v| v == "mutable") {
        #[cfg(target_os = "linux")]
        return match mios_install::mutable::cli(&argv[1..]) {
            Ok(v) => {
                println!("{}", v);
                if v["ready"] == false {
                    ExitCode::from(3)
                } else {
                    ExitCode::SUCCESS
                }
            }
            Err(e) => {
                eprintln!("mios-install mutable: {e}");
                ExitCode::from(2)
            }
        };
        #[cfg(not(target_os = "linux"))]
        {
            eprintln!("mutable deployment requires Linux");
            return ExitCode::from(2);
        }
    }
    let args = match parse(&argv) {
        Ok(a) => a,
        Err(e) if e.is_empty() => {
            print!("{USAGE}");
            return ExitCode::SUCCESS;
        }
        Err(e) => {
            eprint!("mios-install: {e}\n{USAGE}");
            return ExitCode::from(2);
        }
    };
    match run(&args) {
        Ok(v) => {
            if args.json {
                println!("{}", serde_json::to_string_pretty(&v).unwrap_or_default());
            } else {
                let verb = if v["executed"] == true {
                    "Installed"
                } else {
                    "Planned"
                };
                println!(
                    "[mios-install] {verb} {} on {}: {}",
                    v["image_ref"].as_str().unwrap_or_default(),
                    v["target"]["device_path"]
                        .as_str()
                        .or_else(|| v["root"].as_str())
                        .unwrap_or("the running system"),
                    v["command"]
                        .as_array()
                        .map(|c| c
                            .iter()
                            .filter_map(|s| s.as_str())
                            .collect::<Vec<_>>()
                            .join(" "))
                        .unwrap_or_default()
                );
            }
            ExitCode::SUCCESS
        }
        Err(e) => {
            if args.json {
                println!("{}", serde_json::json!({ "status": "error", "error": e }));
            } else {
                eprintln!("mios-install: {e}");
            }
            ExitCode::from(1)
        }
    }
}
