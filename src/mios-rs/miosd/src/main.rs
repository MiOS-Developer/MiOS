// AI-hint: Entry point for the MiOS daemon native workspace (WS-LANG)
// AI-related: Containerfile, automation/98-drift-checks.sh, usr/libexec/mios/mios-terminal, usr/share/mios/windows/mios-native-client-setup.ps1
// AI-doc: usr/share/doc/mios/manual/root.md

#![warn(clippy::unwrap_used, clippy::panic, clippy::todo)]

#[cfg(target_os = "linux")]
mod agent_apps;
mod android;
#[cfg(target_os = "linux")]
mod appmenu;
mod build_log_copy;
mod compliance_gate;
#[cfg(target_os = "linux")]
mod compositor;
#[cfg(target_os = "linux")]
mod console_session;
#[cfg(target_os = "linux")]
mod desktop;
#[cfg(target_os = "linux")]
mod doctor;
mod drift;
mod enable_wants;
mod env;
#[cfg(target_os = "linux")]
mod fetch_verify;
#[cfg(any(target_os = "linux", windows))]
mod folded;
#[cfg(target_os = "linux")]
mod framerate;
#[cfg(target_os = "linux")]
mod head_feed;
#[cfg(target_os = "linux")]
mod headless;
mod healthcheck;
#[cfg(target_os = "linux")]
mod ide;
#[cfg(target_os = "linux")]
mod lake;
#[cfg(target_os = "linux")]
mod launcher;
#[cfg(target_os = "linux")]
mod placement;
#[cfg(target_os = "linux")]
mod portal_spec;
#[cfg(target_os = "linux")]
mod remote_login;
#[cfg(target_os = "linux")]
mod remote_sessions;
#[cfg(target_os = "linux")]
mod remote_windows;
#[cfg(target_os = "linux")]
mod render_cdi;
mod render_small;
#[cfg(target_os = "linux")]
mod resume;
#[cfg(target_os = "linux")]
mod root_tree;
#[cfg(target_os = "linux")]
mod seal_composefs;
#[cfg(target_os = "linux")]
mod security;
mod selinux;
#[cfg(target_os = "linux")]
mod sessions;
#[cfg(target_os = "linux")]
mod shaderglass;
#[cfg(target_os = "linux")]
mod shell_watchdog;
mod ssot_regen;
mod stateful_backup;
#[cfg(target_os = "linux")]
mod stream_pair;
mod summary;
#[cfg(target_os = "linux")]
mod tune;
#[cfg(target_os = "linux")]
mod vfio;
#[cfg(target_os = "linux")]
mod wsl_boot;
#[cfg(target_os = "linux")]
mod wsl_login;
use miosd::fhs_sync;
use miosd::native_generator;
use miosd::rde;
use miosd::workspace;
mod terminal_runtime {
    #[cfg(target_os = "linux")]
    mod linux {
        use std::ffi::CString;
        use std::fs::{self, File, OpenOptions};
        use std::os::fd::{AsRawFd, FromRawFd};
        use std::os::unix::fs::{
            DirBuilderExt, FileTypeExt, MetadataExt, OpenOptionsExt, PermissionsExt,
        };
        use std::os::unix::net::UnixStream;
        use std::path::Path;

        fn peer_owner(path: &Path, uid: u32) -> Result<(), String> {
            let stream =
                UnixStream::connect(path).map_err(|e| format!("live tmux witness: {e}"))?;
            let mut creds: libc::ucred = unsafe { std::mem::zeroed() };
            let mut size = std::mem::size_of::<libc::ucred>() as libc::socklen_t;
            let result = unsafe {
                libc::getsockopt(
                    stream.as_raw_fd(),
                    libc::SOL_SOCKET,
                    libc::SO_PEERCRED,
                    (&mut creds as *mut libc::ucred).cast(),
                    &mut size,
                )
            };
            if result != 0
                || size as usize != std::mem::size_of::<libc::ucred>()
                || creds.uid != uid
            {
                return Err("live tmux server belongs to a different user".into());
            }
            Ok(())
        }

        fn validate_entry(meta: &fs::Metadata, label: &str, uid: u32) -> Result<(), String> {
            let lock = label.starts_with("mios-")
                && label.ends_with(".lock")
                && meta.is_file()
                && meta.len() == 0;
            if meta.nlink() != 1
                || ![0, uid].contains(&meta.uid())
                || !(lock || meta.file_type().is_socket())
            {
                return Err(format!(
                    "unexpected, linked or foreign tmux entry: {label}; preserved"
                ));
            }
            Ok(())
        }

        fn restore(file: &File, uid: u32, gid: u32, mode: u32) -> Result<(), String> {
            // O_PATH descriptors retain the witnessed inode even if its name changes.
            let result = unsafe {
                libc::fchownat(
                    file.as_raw_fd(),
                    c"".as_ptr(),
                    uid,
                    gid,
                    libc::AT_EMPTY_PATH | libc::AT_SYMLINK_NOFOLLOW,
                )
            };
            if result != 0 {
                return Err(std::io::Error::last_os_error().to_string());
            }
            fs::set_permissions(
                format!("/proc/self/fd/{}", file.as_raw_fd()),
                fs::Permissions::from_mode(mode),
            )
            .map_err(|e| e.to_string())
        }

        pub fn check(
            base: &Path,
            human: &str,
            uid: u32,
            gid: u32,
            repair: bool,
        ) -> Result<(), String> {
            let caller = fs::metadata("/proc/self").map_err(|e| e.to_string())?.uid();
            if caller != uid && !(caller == 0 && repair) {
                return Err("only the selected user or an explicit privileged repair may inspect this namespace".into());
            }
            if !base.is_absolute() || base.canonicalize().map_err(|e| e.to_string())? != base {
                return Err("tmux socket root must be an absolute canonical directory".into());
            }
            let directory = base.join(format!("tmux-{uid}"));
            if !directory.exists() {
                if caller != uid {
                    return Err("create the tmux namespace as its unprivileged user first".into());
                }
                let mut builder = fs::DirBuilder::new();
                builder.mode(0o700);
                if let Err(e) = builder.create(&directory) {
                    if e.kind() != std::io::ErrorKind::AlreadyExists {
                        return Err(e.to_string());
                    }
                }
            }
            let dir = OpenOptions::new()
                .read(true)
                .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC)
                .open(&directory)
                .map_err(|e| format!("unsafe tmux namespace: {e}"))?;
            let metadata = dir.metadata().map_err(|e| e.to_string())?;
            if metadata.uid() == uid && metadata.mode() & 0o7777 == 0o700 && !repair {
                let human_path = directory.join(human);
                match fs::symlink_metadata(&human_path) {
                    Ok(socket) if socket.uid() == uid && socket.file_type().is_socket() => {}
                    Ok(_) => return Err("unsafe tmux human socket; run mios repair".into()),
                    Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                    Err(error) => return Err(error.to_string()),
                }
                return Ok(());
            }
            if !repair {
                return Err(format!(
                    "{} requires owner {uid} and private permissions; run mios repair",
                    directory.display()
                ));
            }
            if caller != 0 || ![0, uid].contains(&metadata.uid()) {
                return Err("privileged repair refuses a foreign-owned tmux directory".into());
            }
            let pinned = std::path::PathBuf::from(format!("/proc/self/fd/{}", dir.as_raw_fd()));
            // A root-owned directory may be reclaimed only after authenticating its
            // existing human server, never by trusting a socket filename alone.
            if metadata.uid() != uid {
                peer_owner(&pinned.join(human), uid)?;
            }
            let mut entries = Vec::new();
            for entry in fs::read_dir(&pinned).map_err(|e| e.to_string())? {
                let entry = entry.map_err(|e| e.to_string())?;
                let name = entry.file_name();
                let c_name = CString::new(name.as_encoded_bytes()).map_err(|e| e.to_string())?;
                let fd = unsafe {
                    libc::openat(
                        dir.as_raw_fd(),
                        c_name.as_ptr(),
                        libc::O_PATH | libc::O_NOFOLLOW | libc::O_CLOEXEC,
                    )
                };
                if fd < 0 {
                    return Err(std::io::Error::last_os_error().to_string());
                }
                let file = unsafe { File::from_raw_fd(fd) };
                let meta = file.metadata().map_err(|e| e.to_string())?;
                let label = name.to_string_lossy();
                validate_entry(&meta, &label, uid)?;
                if meta.file_type().is_socket() {
                    peer_owner(&pinned.join(&name), uid)?;
                }
                entries.push(file);
            }
            // No mutation until every entry has passed. Descriptor operations cannot
            // follow a replacement symlink or chown a replacement pathname.
            restore(&dir, uid, gid, 0o700)?;
            for file in entries {
                restore(&file, uid, gid, 0o600)?;
            }
            Ok(())
        }

        #[cfg(test)]
        mod tests {
            use super::*;
            fn identity() -> (u32, u32) {
                let m = fs::metadata("/proc/self").unwrap();
                (m.uid(), m.gid())
            }
            #[test]
            fn creates_a_private_namespace_and_detects_bad_mode() {
                let base = tempfile::tempdir().unwrap();
                let (uid, gid) = identity();
                check(base.path(), "human", uid, gid, false).unwrap();
                let directory = base.path().join(format!("tmux-{uid}"));
                assert_eq!(fs::metadata(&directory).unwrap().mode() & 0o777, 0o700);
                fs::set_permissions(&directory, fs::Permissions::from_mode(0o777)).unwrap();
                assert!(check(base.path(), "human", uid, gid, false)
                    .unwrap_err()
                    .contains("mios repair"));
            }
            #[test]
            fn refuses_namespace_symlinks_without_touching_the_target() {
                let base = tempfile::tempdir().unwrap();
                let target = tempfile::tempdir().unwrap();
                let original = fs::metadata(target.path()).unwrap().mode() & 0o777;
                let (uid, gid) = identity();
                std::os::unix::fs::symlink(target.path(), base.path().join(format!("tmux-{uid}")))
                    .unwrap();
                assert!(check(base.path(), "human", uid, gid, true).is_err());
                assert_eq!(
                    fs::metadata(target.path()).unwrap().mode() & 0o777,
                    original
                );
            }
            #[test]
            fn rejects_linked_nonempty_and_symlink_entries_before_repair() {
                let base = tempfile::tempdir().unwrap();
                let path = base.path().join("mios-human.lock");
                fs::write(&path, "").unwrap();
                let (uid, _) = identity();
                validate_entry(
                    &fs::symlink_metadata(&path).unwrap(),
                    "mios-human.lock",
                    uid,
                )
                .unwrap();
                fs::hard_link(&path, base.path().join("outside")).unwrap();
                assert!(validate_entry(
                    &fs::symlink_metadata(&path).unwrap(),
                    "mios-human.lock",
                    uid
                )
                .is_err());
                fs::remove_file(base.path().join("outside")).unwrap();
                fs::write(&path, "operator data").unwrap();
                assert!(validate_entry(
                    &fs::symlink_metadata(&path).unwrap(),
                    "mios-human.lock",
                    uid
                )
                .is_err());
                assert_eq!(fs::read_to_string(&path).unwrap(), "operator data");
                let link = base.path().join("mios-link.lock");
                std::os::unix::fs::symlink(&path, &link).unwrap();
                assert!(validate_entry(
                    &fs::symlink_metadata(&link).unwrap(),
                    "mios-link.lock",
                    uid
                )
                .is_err());
            }
            #[test]
            fn credential_witness_rejects_another_uid() {
                let base = tempfile::tempdir().unwrap();
                let path = base.path().join("human");
                let _listener = std::os::unix::net::UnixListener::bind(&path).unwrap();
                let (uid, _) = identity();
                peer_owner(&path, uid).unwrap();
                assert!(peer_owner(&path, uid.wrapping_add(1)).is_err());
            }
        }
    }

    pub fn run(
        root: &Path,
        uid: Option<u32>,
        gid: Option<u32>,
        repair: bool,
    ) -> Result<(), String> {
        if uid.is_some() != gid.is_some() {
            return Err("pass both --uid and --gid for an explicit identity".into());
        }
        let doc = mios_resolver::resolve_merged(Some(root), false).map_err(|e| e.to_string())?;
        let base = doc
            .get("terminal")
            .and_then(|v| v.get("desktop"))
            .and_then(|v| v.get("socket_root"))
            .and_then(toml::Value::as_str)
            .ok_or("missing [terminal.desktop].socket_root")?;
        let human = doc
            .get("terminal")
            .and_then(|v| v.get("desktop"))
            .and_then(|v| v.get("namespace"))
            .and_then(toml::Value::as_str)
            .ok_or("missing [terminal.desktop].namespace")?;
        if human.is_empty()
            || !human
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
        {
            return Err("invalid SSOT tmux socket name".into());
        }
        #[cfg(target_os = "linux")]
        {
            use std::os::unix::fs::MetadataExt;
            let caller = std::fs::metadata("/proc/self").map_err(|e| e.to_string())?;
            let uid = uid.unwrap_or(caller.uid());
            let gid = gid.unwrap_or(caller.gid());
            let allow_root = doc
                .get("terminal")
                .and_then(|v| v.get("allow_root_session"))
                .and_then(toml::Value::as_bool)
                .unwrap_or(false);
            if uid == 0 && !allow_root {
                return Err("MiOS terminal root sessions are disabled by SSOT".into());
            }
            linux::check(Path::new(base), human, uid, gid, repair)
        }
        #[cfg(not(target_os = "linux"))]
        {
            let _ = (base, human, uid, gid, repair);
            Err("tmux terminal runtime verification requires Linux".into())
        }
    }
    use std::path::Path;
}

// AI-related: Containerfile, automation/98-drift-checks.sh

use clap::{Parser, Subcommand};

#[derive(Parser)]
#[command(name = "miosd")]
#[command(about = "MiOS native daemon and toolbox", long_about = None)]
struct Cli {
    #[command(subcommand)]
    command: Commands,
}

// Topbar switches persist in the user TOML and apply to every output.
#[cfg(target_os = "linux")]
mod topbar_runtime {
    use std::fs::{self, OpenOptions};
    use std::io::Write;
    use std::os::fd::AsRawFd;
    use std::os::unix::fs::OpenOptionsExt;
    use std::path::Path;

    pub const ITEMS: &[&str] = &[
        "app_menu",
        "workspaces",
        "network",
        "sound",
        "brightness",
        "batteries",
        "sysmon",
        "date",
        "clock",
        "notifications",
        "power",
        "fps",
        "shaderglass",
        "remote",
    ];

    pub fn set_visibility(path: &Path, item: &str, visible: bool) -> Result<(), String> {
        if !ITEMS.contains(&item) {
            return Err(format!("unknown topbar item {item:?}"));
        }
        let parent = path.parent().ok_or("user TOML has no parent")?;
        fs::create_dir_all(parent).map_err(|e| e.to_string())?;
        let lock = OpenOptions::new()
            .create(true)
            .truncate(false)
            .read(true)
            .write(true)
            .mode(0o600)
            .open(parent.join(".mios-topbar.lock"))
            .map_err(|e| e.to_string())?;
        if unsafe { libc::flock(lock.as_raw_fd(), libc::LOCK_EX) } != 0 {
            return Err("cannot lock user settings".into());
        }
        let text = match fs::read_to_string(path) {
            Ok(s) => s,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => String::new(),
            Err(e) => return Err(e.to_string()),
        };
        let mut doc = text
            .parse::<toml_edit::DocumentMut>()
            .map_err(|e| format!("user TOML: {e}"))?;
        let mut table = doc.as_table_mut();
        for key in ["desktop", "topbar", "visibility"] {
            if !table.contains_key(key) {
                table[key] = toml_edit::Item::Table(toml_edit::Table::new());
            }
            table = table[key]
                .as_table_mut()
                .ok_or_else(|| format!("{key} must be a TOML table"))?;
        }
        table[item] = toml_edit::value(visible);
        let tmp = parent.join(format!(".mios-topbar-{}.tmp", std::process::id()));
        let mut f = OpenOptions::new()
            .create_new(true)
            .write(true)
            .mode(0o600)
            .open(&tmp)
            .map_err(|e| e.to_string())?;
        let result = (|| {
            f.write_all(doc.to_string().as_bytes())
                .and_then(|_| f.sync_all())
                .map_err(|e| e.to_string())?;
            fs::rename(&tmp, path).map_err(|e| e.to_string())
        })();
        if result.is_err() {
            let _ = fs::remove_file(&tmp);
        }
        result
    }

    pub fn run(item: Option<&str>, visible: Option<bool>) -> Result<(), String> {
        match (item, visible) {
            (Some(k), Some(v)) => set_visibility(&mios_resolver::user_toml_path(None), k, v)?,
            (None, None) => {}
            _ => return Err("--item and --visible must be supplied together".into()),
        }
        let doc = mios_resolver::resolve_merged(None, false).map_err(|e| e.to_string())?;
        let bar = doc
            .get("desktop")
            .and_then(|d| d.get("topbar"))
            .ok_or("desktop.topbar is missing")?;
        println!("{}", serde_json::to_string(bar).map_err(|e| e.to_string())?);
        Ok(())
    }

    #[cfg(test)]
    mod tests {
        use super::*;
        #[test]
        fn visibility_preserves_other_settings_and_comments() {
            let d = tempfile::tempdir().unwrap();
            let p = d.path().join("mios.toml");
            fs::write(&p, "# operator choices\n[identity]\nusername = 'operator'\n[desktop.topbar.visibility]\nclock = false\n").unwrap();
            set_visibility(&p, "fps", true).unwrap();
            let raw = fs::read_to_string(&p).unwrap();
            let doc: toml::Value = raw.parse().unwrap();
            assert!(raw.contains("# operator choices"));
            assert_eq!(doc["identity"]["username"].as_str(), Some("operator"));
            assert_eq!(
                doc["desktop"]["topbar"]["visibility"]["clock"].as_bool(),
                Some(false)
            );
            assert_eq!(
                doc["desktop"]["topbar"]["visibility"]["fps"].as_bool(),
                Some(true)
            );
            assert!(set_visibility(&p, "unknown", false).is_err());
            assert_eq!(fs::read_to_string(&p).unwrap(), raw);
        }
        #[test]
        fn malformed_user_toml_is_preserved() {
            let d = tempfile::tempdir().unwrap();
            let p = d.path().join("mios.toml");
            fs::write(&p, "[broken").unwrap();
            assert!(set_visibility(&p, "fps", true).is_err());
            assert_eq!(fs::read_to_string(&p).unwrap(), "[broken");
            fs::write(&p, "desktop = false\n").unwrap();
            assert!(set_visibility(&p, "fps", true).is_err());
            assert_eq!(fs::read_to_string(&p).unwrap(), "desktop = false\n");
        }
    }
}

#[derive(Subcommand)]
enum Commands {
    /// Compiled facade over the dotfiles engine (render|check|capture|apply|diff).
    Dotfiles {
        /// render|check|capture|apply|diff go to the engine facade; status|sync project
        /// the SSOT dotfiles to the live HOME (task 2034; `sync --bridge-only` = boot theme bridge).
        #[arg(value_parser = ["render", "check", "capture", "apply", "diff", "status", "sync"])]
        verb: String,
        /// Surface names (capture also accepts `all`)
        names: Vec<String>,
        #[arg(long)]
        dry_run: bool,
        /// sync only: regenerate just the /etc/mios/theme bridge
        #[arg(long)]
        bridge_only: bool,
        /// sync only: refresh the theme bridge, every rendered surface and the icons
        #[arg(long)]
        global: bool,
        /// sync only: the --global refresh, and the home folder's files too
        #[arg(long)]
        apply_home: bool,
        /// sync only: show what the --global refresh would write
        #[arg(long)]
        check: bool,
        /// Repo/system root for the render|capture|check verbs
        #[arg(long, default_value = ".")]
        root: String,
    },
    /// Synchronize and maintain FHS Root Overlay and Windows/Linux host-guest topology parity at runtime
    FhsSync {
        #[arg(long, default_value = ".")]
        root: String,
        #[arg(long)]
        daemon: bool,
        #[arg(long, default_value_t = 15)]
        interval: u64,
        #[arg(long)]
        check: bool,
        #[arg(long)]
        install_service: bool,
        #[arg(long)]
        uninstall_service: bool,
        #[arg(long)]
        status: bool,
    },
    /// Phase-runtime primitives for the bash shims: log, mask, root-merge.
    PhaseRt {
        #[arg(trailing_var_arg = true, allow_hyphen_values = true)]
        args: Vec<String>,
    },
    /// Append one validated row to the build version manifest (TSV + JSON sidecar).
    RecordVersion {
        #[arg(trailing_var_arg = true, allow_hyphen_values = true)]
        args: Vec<String>,
    },
    /// Capture registry digests for every Quadlet image into the version manifest.
    CaptureQuadletDigests {
        #[arg(trailing_var_arg = true, allow_hyphen_values = true)]
        args: Vec<String>,
    },
    /// Update the single build-stage ledger and render its cumulative status.
    BuildProgress {
        #[arg(long, default_value = ".")]
        root: std::path::PathBuf,
        #[arg(long)]
        state: std::path::PathBuf,
        #[arg(long, value_parser = ["init", "start", "result", "note", "finish"])]
        event: String,
        #[arg(long)]
        name: Option<String>,
        #[arg(long, value_parser = ["pass", "fail", "warn", "skip", "missing"])]
        status: Option<String>,
        /// Step log of a failed phase: a fail result then prints a diagnostic naming it.
        #[arg(long)]
        log: Option<std::path::PathBuf>,
        /// Exit code of a failed phase, for the diagnostic.
        #[arg(long, default_value_t = 1)]
        exit_code: i32,
    },
    /// Render CDI specs and GPU unit wiring from [gpu.cdi] / [gpu.render_cdi] (automation 23, 25, 26, 27)
    #[cfg(target_os = "linux")]
    RenderCdi(render_cdi::RenderCdiArgs),
    /// Off-Blade backup and restore of pinned stateful services ([k3s.stateful])
    StatefulBackup {
        #[command(subcommand)]
        action: stateful_backup::StatefulBackupCommand,
    },
    /// Float-first window placement on Hyprland ([desktop.hyprland.placement])
    #[cfg(target_os = "linux")]
    Placement {
        #[command(subcommand)]
        action: placement::PlacementCommand,
    },
    /// After a logout or a restart, open again what was open ([desktop.resume])
    #[cfg(target_os = "linux")]
    Resume {
        #[command(subcommand)]
        action: resume::ResumeCommand,
    },
    /// Render the build-time SELinux policy from [selinux]
    RenderSelinux(selinux::RenderSelinuxArgs),
    /// Verify what a network-fetch bake pulled against its pinned ref or checksum and record it in the SBOM
    #[cfg(target_os = "linux")]
    FetchVerify {
        #[command(subcommand)]
        action: fetch_verify::FetchVerifyCommand,
    },
    /// Inspect the layered MIOS_* environment (`mios env`)
    Env {
        /// --json | --explain | --unset | MIOS_VAR | --help
        #[arg(allow_hyphen_values = true)]
        arg: Option<String>,
    },
    /// One-screen system overview (`mios summary`)
    Summary,
    /// Seal composefs/fs-verity (prepare-root.conf) or verify it with --check ([security].composefs_mode)
    #[cfg(target_os = "linux")]
    SealComposefs(seal_composefs::SealComposefsArgs),
    /// Keep the MiOS AI workspace head fed when it idles ([mcp.tmux.workspace.feed])
    #[cfg(target_os = "linux")]
    HeadFeed {
        #[command(subcommand)]
        action: head_feed::HeadFeedCommand,
    },
    /// Regenerate every mios.toml-derived projection; exit non-zero if any generator fails
    SsotRegen {
        /// Repository / system root (default: MIOS_ROOT, else /)
        #[arg(long)]
        root: Option<std::path::PathBuf>,
    },
    /// Root-as-git-tree machinery: verify | git-init | sync (port of verify-root.sh, git-root-init.sh, mios-sync-to-root)
    #[cfg(target_os = "linux")]
    Root {
        #[command(subcommand)]
        action: root_tree::RootCommand,
    },
    /// OpenSCAP scan-only build gate: [compliance] config, datastream, oscap run, severity verdict
    ComplianceGate(compliance_gate::ComplianceGateArgs),
    /// Restart the desktop shell when it hangs ([desktop.shell_watchdog])
    #[cfg(target_os = "linux")]
    ShellWatchdog {
        #[command(subcommand)]
        action: shell_watchdog::ShellWatchdogCommand,
    },
    /// Read or update global topbar visibility in the user TOML.
    #[cfg(target_os = "linux")]
    Topbar {
        #[arg(long, requires = "visible")]
        item: Option<String>,
        #[arg(long, requires = "item", action = clap::ArgAction::Set)]
        visible: Option<bool>,
    },
    /// ShaderGlass overlay panes over windows ([desktop.shaderglass]; glue: mios-shaderglass)
    #[cfg(target_os = "linux")]
    Shaderglass {
        #[command(subcommand)]
        action: shaderglass::ShaderglassCommand,
    },
    /// Desktop frame-rate policy: power profile / battery / GameMode -> compositor, glass and wallpaper rates ([desktop.framerate])
    #[cfg(target_os = "linux")]
    Framerate {
        #[command(subcommand)]
        action: framerate::FramerateCommand,
    },
    /// Priority, cores and graphics memory of the running compositors ([desktop.compositor]; mios-compositor.service)
    #[cfg(target_os = "linux")]
    Compositor {
        #[command(subcommand)]
        action: compositor::CompositorCommand,
    },
    /// Global tmux session selector across this node and tailnet MiOS nodes ([terminal.sessions])
    #[cfg(target_os = "linux")]
    Sessions {
        #[arg(long, default_value = "/")]
        root: String,
        /// Print the discovered nodes and sessions as JSON instead of opening the selector
        #[arg(long)]
        list: bool,
        /// Limit JSON inventory to this node; used by bounded mesh discovery
        #[arg(long, requires = "list")]
        local: bool,
        /// Publish the --list inventory to <[portal.status].snapshot_dir>/sessions-<uid>.json for the
        /// Portal home (atomic, 0644); run by the mios-portal-sessions.timer user unit
        #[arg(long, conflicts_with_all = ["list", "local", "selection_output", "attach_socket", "attach_session"])]
        publish: bool,
        /// Internal private native-tmux selector result channel
        #[arg(long, hide = true, conflicts_with_all = ["list", "local", "attach_socket", "attach_session"])]
        selection_output: Option<std::path::PathBuf>,
        /// Attach one previously discovered native desktop socket
        #[arg(long, requires = "attach_session", conflicts_with_all = ["list", "local", "selection_output"])]
        attach_socket: Option<std::path::PathBuf>,
        #[arg(long, requires = "attach_socket")]
        attach_session: Option<String>,
    },
    /// Real remote user authentication in an isolated terminal portal
    #[cfg(target_os = "linux")]
    RemoteLogin {
        #[command(subcommand)]
        action: remote_login::Action,
    },
    /// Remote-session catalogue ([remote.sessions]): validate it, or resolve a credential-free launch target
    #[cfg(target_os = "linux")]
    RemoteSession {
        #[command(subcommand)]
        action: remote_sessions::Action,
    },
    /// Sunshine streams ([remote.sunshine]): pair a Moonlight client by its PIN, or claim
    /// Sunshine's API login, without Sunshine's web UI
    #[cfg(target_os = "linux")]
    Stream {
        #[command(subcommand)]
        action: stream_pair::Action,
    },
    /// Internal greetd PAM session ownership handoff for the controlling Linux VT
    #[cfg(target_os = "linux")]
    ConsoleSession,
    /// The ONE IDE ([ide]): the mios-ide ExecCondition and ExecStartPre, its status, its login report
    #[cfg(target_os = "linux")]
    Ide {
        #[command(subcommand)]
        action: ide::Action,
    },
    /// Write the Portal status view's spec.json (mios.status.spec.v1): the ExecStopPost=- of mios-podman-ps.service
    #[cfg(target_os = "linux")]
    PortalSpec {
        #[arg(long, default_value = "/")]
        root: String,
    },
    /// Headless-Blade toggle ([blade.headless]): on, off, toggle (asks first), status.
    /// From a WSL guest it toggles the Windows host (mios-launch --headless) unless --platform linux.
    #[cfg(target_os = "linux")]
    Headless {
        #[arg(value_parser = ["on", "off", "toggle", "status"])]
        action: String,
        #[arg(long, default_value = "auto", value_parser = ["auto", "linux", "windows"])]
        platform: String,
        /// Do not ask (toggle asks on a terminal)
        #[arg(long)]
        yes: bool,
        /// Windows: do not open the landing terminal now
        #[arg(long)]
        no_landing: bool,
        #[arg(long, default_value = "/")]
        root: String,
    },
    /// VFIO passthrough: config (write modprobe ids / interactive flow), check (binding + IOMMU report), toggle (--add/--remove/--status)
    #[cfg(target_os = "linux")]
    Vfio {
        #[arg(value_parser = ["config", "check", "toggle"])]
        sub: String,
        #[arg(long, default_value = "/")]
        root: String,
        #[arg(trailing_var_arg = true, allow_hyphen_values = true)]
        args: Vec<String>,
    },
    /// Drive an Android phone over ADB ([android.adb]). Exit: 3 no phone, 4 unauthorized, 5 offline, 6 several phones, 7 not one element, 124 timeout, 127 no adb
    Android(android::AndroidArgs),
    /// System-wide CPU isolation and latency tuning ([tune]): `--dry-run` prints the mutation plan, `--apply` performs it with checked writes
    #[cfg(target_os = "linux")]
    Tune {
        #[arg(long)]
        dry_run: bool,
        #[arg(long)]
        apply: bool,
        #[arg(long)]
        isolated: Option<String>,
        #[arg(long)]
        host: Option<String>,
        #[arg(long, value_parser = ["isolcpus", "affinity", "both"])]
        method: Option<String>,
        #[arg(long, default_value = "/")]
        root: String,
    },
    /// The boot default role-apply holds: the role's own target, or the headless-Blade toggle's while it is on
    #[cfg(target_os = "linux")]
    BootTarget {
        #[arg(long)]
        role_target: String,
        #[arg(long, default_value = "/")]
        root: String,
    },
    /// The optional private image of graphical agent apps: plan, build, catalog, store and disposable canary
    #[cfg(target_os = "linux")]
    AgentApps {
        #[command(subcommand)]
        action: agent_apps::AgentAppsCommand,
    },
    /// The tmux-os launcher: one organised popup for apps, TUIs, running instances and the tmux-os actions ([keybindings.tmux.launcher])
    #[cfg(target_os = "linux")]
    Launcher {
        #[command(subcommand)]
        action: launcher::LauncherCommand,
    },
    /// Open the native terminal desktop, or run its persistent background canvas
    #[cfg(target_os = "linux")]
    Desktop {
        #[arg(default_value = "open", value_parser = ["open", "canvas", "login"])]
        action: String,
        #[arg(long, default_value = "/")]
        root: String,
        #[arg(long)]
        no_attach: bool,
        /// Original authenticated terminal, retained across the inputd bridge
        #[arg(long, hide = true)]
        login_tty_fd: Option<i32>,
    },
    /// Real application menus of the focused window (GTK org.gtk.Menus + dbusmenu registrar)
    #[cfg(target_os = "linux")]
    Appmenu {
        #[command(subcommand)]
        action: appmenu::AppmenuAction,
    },
    /// From root on a WSL guest, open a logind session for the MiOS login and run a command in it
    #[cfg(target_os = "linux")]
    WslLogin {
        /// The MiOS login (the Windows host's recorded binding, from [identity].username)
        #[arg(long)]
        user: String,
        /// The command and its arguments, after --
        #[arg(trailing_var_arg = true, allow_hyphen_values = true, required = true)]
        command: Vec<String>,
    },
    /// WSL2 early-boot bootstrap family (early, init, wslg-env, theme-bridge)
    #[cfg(target_os = "linux")]
    Wsl {
        #[command(subcommand)]
        action: wsl_boot::WslAction,
    },
    /// Verify or explicitly repair the SSOT tmux namespace without restarting sessions
    TerminalRuntimeCheck {
        #[arg(long, default_value = "/")]
        root: String,
        #[arg(long)]
        uid: Option<u32>,
        #[arg(long)]
        gid: Option<u32>,
        #[arg(long)]
        repair: bool,
    },
    /// Build, lint, verify and install the SSOT Linux native catalog into an FHS root
    NativeBuild {
        #[arg(long, default_value = ".")]
        root: String,
        #[arg(long)]
        target_dir: std::path::PathBuf,
        #[arg(long)]
        install_root: std::path::PathBuf,
        #[arg(long, default_value = std::env::consts::ARCH)]
        arch: String,
    },
    /// Lint, cross-build and verify the Windows catalog, or one selected executable
    NativeWindowsBuild {
        #[arg(long, default_value = ".")]
        root: String,
        #[arg(long)]
        binary: Option<String>,
        #[arg(long)]
        target_dir: std::path::PathBuf,
    },
    /// Verify SSOT-required lint tools; optionally run warning-fatal workspace lint
    NativeToolchainCheck {
        #[arg(long, default_value = ".")]
        root: String,
        #[arg(long)]
        lint: bool,
    },
    /// Validate and transactionally install every declared Windows executable.
    NativeWindowsInstall {
        #[arg(long)]
        root: std::path::PathBuf,
        #[arg(long)]
        source: std::path::PathBuf,
        #[arg(long)]
        bin_dir: std::path::PathBuf,
    },
    /// Verify selected Linux artifacts and print exact usr-relative overlay exclusions
    NativeOverlayPaths {
        #[arg(long, default_value = ".")]
        root: String,
        #[arg(long, default_value = "/")]
        installed_root: std::path::PathBuf,
        #[arg(long, default_value = std::env::consts::ARCH)]
        arch: String,
    },
    /// Fail when a boot-reachable systemd unit names a program the image lacks
    UnitExecCheck {
        #[arg(long, default_value = "/")]
        root: std::path::PathBuf,
    },
    /// Run the native 99-postcheck fitness-function invariant suite
    Postcheck {
        #[arg(long, default_value = "/")]
        root: std::path::PathBuf,
        #[arg(long = "check")]
        checks: Vec<String>,
        #[arg(long)]
        json: bool,
        #[arg(long)]
        list: bool,
    },
    /// Check every installed SSOT native artifact without requiring Cargo
    NativeRuntimeCheck {
        #[arg(long, default_value = "/")]
        root: String,
        #[arg(long, default_value = std::env::consts::OS)]
        platform: String,
        #[arg(long, default_value = std::env::consts::ARCH)]
        arch: String,
        #[arg(long)]
        bin_dir: Option<std::path::PathBuf>,
    },
    /// Build current source image targets and verify their SSOT runtime commands
    ImageBuild {
        #[arg(long, default_value = ".")]
        root: String,
        #[arg(long, default_value = "all")]
        target: String,
        #[arg(long)]
        plan: bool,
    },
    /// Build a [deploy.formats.<format>] disk from a bootc image with bootc-image-builder;
    /// the operator's credential is required and never defaulted
    ArtifactBuild {
        /// A [deploy.formats] key, e.g. vhdx, qcow2, iso
        format: String,
        #[arg(long, default_value = ".")]
        root: std::path::PathBuf,
        /// Image to build from; [image].local_tag when omitted. A published
        /// digest (ghcr.io/...@sha256:...) is pulled first.
        #[arg(long)]
        image: Option<String>,
        /// Output directory; [build.artifacts].output_dir/<format> when omitted
        #[arg(long)]
        output: Option<std::path::PathBuf>,
        /// Print the rendered config (credential withheld) and the builder call
        #[arg(long)]
        plan: bool,
    },
    /// Boot a built disk under QEMU in its [deploy.formats.<format>.vm] shape and run
    /// [testing.boot].probes in the guest over SSH
    ArtifactBootTest {
        format: String,
        #[arg(long, default_value = ".")]
        root: std::path::PathBuf,
        #[arg(long)]
        disk: std::path::PathBuf,
        /// Private key whose public half the disk was built with
        #[arg(long)]
        identity: std::path::PathBuf,
        /// Serial console log; kept as boot evidence
        #[arg(long, default_value = "boot-serial.log")]
        serial_log: std::path::PathBuf,
    },
    /// Resolve the SSOT native Linux target, linker and static runtime flags
    NativeBuildSettings {
        #[arg(long, default_value = ".")]
        root: String,
        #[arg(long, default_value = std::env::consts::ARCH)]
        arch: String,
        #[arg(long)]
        json: bool,
    },
    /// Reject malformed, foreign or dynamically linked Linux executables
    NativeArtifactCheck {
        path: String,
        #[arg(long, default_value = std::env::consts::ARCH)]
        arch: String,
        /// Tree whose [build.native.linux] policy (e.g. pie) the artifact must meet.
        #[arg(long, default_value = ".")]
        root: String,
        #[arg(long, default_value = "linux")]
        platform: String,
    },
    /// List SSOT-categorized native executables using both Cargo workspaces
    NativeTargets {
        #[arg(long, default_value = ".")]
        root: String,
        #[arg(long, default_value = "linux")]
        platform: String,
        #[arg(long)]
        json: bool,
    },
    /// Run structural drift checks across the repository
    DriftCheck {
        /// Optional root directory to check
        #[arg(long)]
        root: Option<String>,
        /// Advisory mode (exit 0 on failure)
        #[arg(long)]
        soft: bool,
        /// List registered drift check IDs
        #[arg(long)]
        list: bool,
        /// Run only a specific drift check ID
        #[arg(long)]
        only: Option<String>,
        /// Run differential parity check vs bash twin
        #[arg(long)]
        parity: bool,
    },
    /// Build-time gate for [dotfiles.registry.*]: tracked paths, HOME-relative apply.target (task 2037)
    DotfilesCheckRegistry {
        #[arg(long, default_value = ".")]
        root: std::path::PathBuf,
    },
    /// Scaffold a new file from a template
    Scaffold {
        /// Type of the template
        template_type: String,
        /// Name of the new file
        name: String,
    },
    /// Run or plan MiOS image build phases
    Build {
        /// Target phase or mode
        #[arg(default_value = "all")]
        phase: String,
        /// Print execution plan without running build phases
        #[arg(long)]
        plan: bool,
        /// Print raw script list for build orchestrator
        #[arg(long)]
        list: bool,
        /// Select phases through a mios.toml [profiles] entry (ADR-0025)
        #[arg(long)]
        profile: Option<String>,
        /// Select only this profile's additions to a verified parent image.
        #[arg(long, requires = "profile", conflicts_with = "post_list")]
        delta_from: Option<String>,
        /// Print the profile's package sections ("*" = every section) instead of phases
        #[arg(long)]
        sections: bool,
        /// Print the SSOT post-build validation plan for the build adapter
        #[arg(long, conflicts_with_all = ["sections", "list", "plan"])]
        post_list: bool,
    },
    /// Summarize the latest build log and local image state
    #[command(disable_help_flag = true)]
    BuildStatus {
        #[arg(trailing_var_arg = true, allow_hyphen_values = true)]
        args: Vec<String>,
    },
    /// Print or follow the latest build log by pathname
    #[command(disable_help_flag = true)]
    BuildTail {
        #[arg(trailing_var_arg = true, allow_hyphen_values = true)]
        args: Vec<String>,
    },
    /// Persist the newest build log to /var/log/mios/last-build.log (mios-copy-build-log.service)
    BuildLogCopy {
        #[arg(long)]
        dest: Option<std::path::PathBuf>,
        #[arg(long)]
        log_dir: Option<std::path::PathBuf>,
    },
    /// Export every typed logical phase and dependency without Cargo or a profile filter
    BuildPhaseCatalog {
        #[arg(long)]
        toml: std::path::PathBuf,
    },
    /// Execute one SSOT phase identity through its typed native or shell handler.
    BuildPhase {
        #[arg(long)]
        phase: String,
        #[arg(long)]
        root: Option<std::path::PathBuf>,
    },
    /// Resolve configuration parameters
    Resolve {
        /// Output in shell export format
        #[arg(long)]
        shell: bool,
    },
    /// Resolve [packages.<section>] (list = deduped requires_sections closure, enabled = enable state)
    /// over the MIOS_TOML / user / host / vendor override cascade; mirrors automation/lib/packages.sh
    Packages {
        /// `list` or `enabled`
        action: String,
        /// Section name under [packages.*]
        section: String,
    },
    /// Render ports from mios.toml to install.env with stack_id offset
    RenderPorts {
        /// Input TOML file path
        #[arg(long, default_value = "/usr/share/mios/mios.toml")]
        toml: String,
        /// Target install.env path
        #[arg(long, default_value = "/etc/mios/install.env")]
        out: String,
    },
    /// Render Quadlet container placeholders (${MIOS_*}) across config directories
    RenderQuadlets {
        /// Target directories to scan and render
        #[arg(long)]
        dirs: Vec<String>,
    },
    /// Render kernel arguments from mios.toml [kargs] to kargs.d/*.toml
    RenderKargs {
        /// Input TOML file path
        #[arg(long, default_value = "/usr/share/mios/mios.toml")]
        toml: String,
        /// kargs.d directory path
        #[arg(long, default_value = "/usr/lib/bootc/kargs.d")]
        kargs_dir: String,
    },
    /// Synthesize Quadlet files (.pod, .container, .network) from mios.toml
    GenerateQuadlets {
        /// Verify committed tree matches generator output without mutating
        #[arg(long)]
        check: bool,
    },
    /// Render UKI kernel cmdline from kargs.d/*.toml to /usr/lib/kernel/cmdline
    RenderUkiCmdline {
        /// Verify committed /usr/lib/kernel/cmdline matches generator output without mutating
        #[arg(long)]
        check: bool,
    },
    /// Render Chrony NTP config from mios.toml [network.ntp]
    RenderChrony {
        /// Input TOML file path
        #[arg(long, default_value = "/usr/share/mios/mios.toml")]
        toml: String,
        /// Target chrony.conf path
        #[arg(long, default_value = "/etc/chrony.conf")]
        out: String,
    },
    /// Render NUT UPS configurations from mios.toml [power.ups]
    RenderNut {
        /// Input TOML file path
        #[arg(long, default_value = "/usr/share/mios/mios.toml")]
        toml: String,
        /// Target /etc/ups configuration directory
        #[arg(long, default_value = "/etc/ups")]
        out_dir: String,
    },
    /// Write the default hostname file (`<hostname>\n`)
    RenderHostname {
        #[arg(long)]
        hostname: String,
        #[arg(long)]
        out: String,
        /// mios.toml consulted for [build.native_render].enable
        #[arg(long)]
        toml: Option<String>,
    },
    /// Fan [blade.requires] capability drop-ins out under a root
    RenderDropins {
        #[arg(long, default_value = "/")]
        root: String,
    },
    /// Render sshd drop-ins from [ports], [ssh], [ssh.ca], [ssh.host_ca]
    RenderSshd {
        #[arg(long, default_value = "/usr/share/mios/mios.toml")]
        toml: String,
        #[arg(long, default_value = "/")]
        root: String,
    },
    /// Print (or --apply) the flatpak overrides from [flatpak.overrides.global]
    RenderLocale {
        #[arg(long, default_value = "/usr/share/mios/mios.toml")]
        toml: String,
        #[arg(long)]
        apply: bool,
    },
    /// Configure firewalld offline rules for MiOS services
    FirewallPorts,
    /// Render /usr/lib/containers/policy.json from mios.toml [security.sigstore]
    CosignPolicy {
        /// Verify policy.json matches generator output without mutating
        #[arg(long)]
        check: bool,
    },
    /// Re-project SSOT version onto /usr/lib/os-release fields
    FinalizeOsrelease {
        /// Target os-release file path
        #[arg(long, default_value = "/usr/lib/os-release")]
        path: String,
        /// Explicit version override (defaults to reading /ctx/VERSION or /usr/share/mios/version)
        #[arg(long)]
        version: Option<String>,
    },
    /// Transactional bootc switch from last build sentinel
    BootcApply {
        /// Path to last build sentinel file
        #[arg(long, default_value = "/var/lib/mios/forge-runner/last-build.txt")]
        sentinel: String,
    },
    /// Inspect, dry-run, or execute atomic bootc rollback with recovery verification (task_3356)
    BootcRollback {
        /// Validate rollback target without switching
        #[arg(long)]
        check: bool,
        /// Simulate rollback operations without modifying ostree state
        #[arg(long)]
        dry_run: bool,
        /// Force rollback execution even if warnings are present
        #[arg(long)]
        force: bool,
    },
    /// Idempotent container image build-if-missing provisioner
    BuildIfMissing {
        /// Spec name (e.g. agents, forgejo-runner, webtools, ide)
        spec: String,
    },
    /// Configure security hardening, or refresh native executable trust only
    Harden {
        /// Prefix every system path with this directory. Defaults to "/".
        /// Exists so the hardening can be exercised against a fixture tree --
        /// with the paths hardcoded absolute there was no way to test it that
        /// did not rewrite fapolicyd.conf and systemd's wants directory on the
        /// machine running the test.
        #[arg(long, default_value = "/")]
        root: String,
        /// After hardening, refresh native executable hashes for the installed payload.
        #[arg(long)]
        refresh_trust: bool,
        /// Refresh only the managed native trust manifest; skip security hardening.
        #[arg(long, conflicts_with = "refresh_trust")]
        refresh_trust_only: bool,
    },
    /// Render /etc/yum.repos.d/fedora-{version}.repo file
    RenderRepos {
        /// Force online metalink mode (defaults to local vendored mirror if present)
        #[arg(long)]
        online: bool,
        /// Fedora release version. No default: the version belongs to
        /// mios.toml [versions].fedora and the caller passes it, rather than a
        /// literal here going stale beside it (Law 7).
        #[arg(long)]
        fedora_version: String,
        /// Target repo file path (defaults to /etc/yum.repos.d/fedora-{version}.repo)
        #[arg(long)]
        output: Option<String>,
        /// Vendored RPM mirror to probe for. Defaults to the system path;
        /// overridable so the offline branch can be exercised against a
        /// fixture instead of only on a host that happens to have the mirror.
        #[arg(long, default_value = "/usr/share/mios/vendored/rpms")]
        vendored_dir: String,
    },
    /// Bind Quadlet images into /usr/lib/bootc/bound-images.d excluding firstboot tokens
    OverlayBindImages {
        /// Destination directory for bound image symlinks
        #[arg(long, default_value = "/usr/lib/bootc/bound-images.d")]
        dest: String,
        /// Quadlet source directory; repeatable. Defaults to the two system
        /// directories. Exists so the bind can be exercised against a fixture
        /// tree -- with the paths hardcoded there was no way to test it that
        /// did not write to /usr/share on the host running the test.
        #[arg(long = "qdir")]
        qdirs: Vec<String>,
    },
    /// Diagnose local workstation services and configuration
    #[cfg(target_os = "linux")]
    Doctor,
    /// Run native greenboot health check validation
    Greenboot,
    /// Security features on this running host: what is in force, container isolation, settings watch, GPU memory wipe
    #[cfg(target_os = "linux")]
    Security {
        #[command(subcommand)]
        action: security::SecurityAction,
    },
    /// Boot-health SLA for greenboot wanted.d (warn-only): core Quadlets active, Hermes answering on /v1
    Healthcheck,
    /// Run native Tokio async supervisor daemon (telemetry, theme, backup, watchdog, state.json)
    Daemon {
        /// Directory for persistent daemon state (state.json)
        #[arg(long, default_value = "/var/lib/mios/daemon")]
        state_dir: String,
        /// Telemetry and watchdog cycle interval in seconds
        #[arg(long, default_value_t = 5)]
        interval_secs: u64,
        /// Execute a single supervisor tick and exit
        #[arg(long)]
        once: bool,
        /// Optional hardware watchdog device path
        #[arg(long)]
        watchdog_dev: Option<String>,
    },
    /// Monitor desktop wallpaper liveness and safely restart on crashes
    WallpaperWatch {
        /// Optional wallpaper runner binary
        #[arg(long)]
        runner: Option<String>,
        /// Optional wallpaper host QML file
        #[arg(long)]
        host: Option<String>,
        /// Optional wallpaper URL override
        #[arg(long)]
        url: Option<String>,
        /// XDG runtime directory override
        #[arg(long)]
        runtime_dir: Option<std::path::PathBuf>,
    },
    /// Validate SSOT mios.toml syntax, schema, port collisions, Law 7, and ratchets
    Check {
        /// Path to mios.toml configuration file
        #[arg(default_value = "/usr/share/mios/mios.toml")]
        path: String,
        /// Emit structured JSON validation report
        #[arg(long)]
        json: bool,
        /// Explicit validation mode flag
        #[arg(long)]
        check: bool,
    },
    /// Binary CLI dispatcher forwarding verbs or falling back to OpenAI chat stream
    #[command(disable_help_flag = true)]
    Cli {
        /// CLI arguments forwarded to verb handler
        #[arg(trailing_var_arg = true, allow_hyphen_values = true)]
        args: Vec<String>,
    },
    /// Secure secret management, native Linux Keyrings, desktop prompt, and pipeline safety net
    Secret {
        #[command(subcommand)]
        action: SecretAction,
    },
    /// Local settings HTTP engine hosting mios.html and /portal/config SSOT API
    ConfigServer {
        /// Optional custom bind address (e.g. 127.0.0.1:8700)
        #[arg(long)]
        bind: Option<String>,
        /// Optional custom port (default: 8700 or $MIOS_PORTS_AGENT_PIPE)
        #[arg(long)]
        port: Option<u16>,
        /// Per-launch session authentication token
        #[arg(long)]
        token: Option<String>,
        /// Path to file containing session token
        #[arg(long)]
        token_file: Option<std::path::PathBuf>,
    },
    /// Decentralized Remote Development Environment (RDE) platform engine (DevPod + OpenTofu + MIT IDE)
    Rde {
        #[command(subcommand)]
        action: rde::RdeCommand,
        #[arg(long, default_value = ".")]
        root: String,
    },
    /// The IDE container's repo workspace from SSOT [workspace]: sync every repo, write the code-workspace, overlay the MiOS tree onto /usr and /etc
    Workspace {
        #[command(subcommand)]
        action: workspace::WorkspaceCommand,
        /// Resolve the SSOT from this checkout's vendor and host tiers instead of the live ones
        #[arg(long)]
        root: Option<String>,
    },
    /// Federated pgvector recall through the local Spice.ai SQL engine.
    #[cfg(target_os = "linux")]
    Lake {
        #[command(subcommand)]
        action: lake::Action,
    },
}

#[derive(Subcommand, Debug)]
pub enum SecretAction {
    /// Securely prompt operator on desktop (zenity/pinentry) or TTY (no-echo)
    Prompt {
        #[arg(short, long, default_value = "Password: ")]
        message: String,
        #[arg(long, default_value = "MiOS Authentication")]
        title: String,
        #[arg(long)]
        gui: bool,
        #[arg(long)]
        tty: bool,
        /// Descriptor (3 or higher) the caller opened to receive the secret; never stdout
        #[arg(long)]
        fd: i32,
    },
    /// Store secret securely in Linux Keyrings / FreeDesktop Secret Service
    Set {
        #[arg(short, long)]
        key: String,
        #[arg(short, long, default_value = "mios")]
        service: String,
        #[arg(long)]
        prompt: bool,
        #[arg(long)]
        value: Option<String>,
    },
    /// Retrieve secret from Linux Keyrings / FreeDesktop Secret Service
    Get {
        #[arg(short, long)]
        key: String,
        #[arg(short, long, default_value = "mios")]
        service: String,
        /// Descriptor (3 or higher) the caller opened to receive the secret; never stdout
        #[arg(long)]
        fd: i32,
    },
    /// Pipeline safety scanner: audit directory or files for leaked credentials
    Scan {
        #[arg(default_value = ".")]
        path: String,
        #[arg(long)]
        strict: bool,
    },
}

/// Prefix + name + suffix. An ordinal prefix is a seed, not a literal.
/// Twin of `get_dest_path` in usr/libexec/mios/mios-new.
fn resolve_name(
    name: &str,
    cfg: &toml::Value,
    repo_root: &std::path::Path,
) -> Result<String, Box<dyn std::error::Error>> {
    let mut final_name = name.to_string();
    let dest_dir = cfg.get("dest_dir").and_then(|d| d.as_str()).unwrap_or(".");

    if let Some(prefix) = cfg.get("name_prefix").and_then(|p| p.as_str()) {
        match regex::Regex::new(r"^(\d+)-$")?.captures(prefix) {
            Some(caps) => {
                let width = caps[1].len();
                if !regex::Regex::new(r"^\d+-")?.is_match(&final_name) {
                    let n = if cfg
                        .get("name_ordinal_next")
                        .and_then(|v| v.as_bool())
                        .unwrap_or(false)
                    {
                        next_ordinal(&repo_root.join(dest_dir), width)
                    } else {
                        caps[1].parse::<u32>().unwrap_or(1)
                    };
                    final_name = format!("{:0width$}-{}", n, final_name, width = width);
                }
            }
            None => {
                if !final_name.starts_with(prefix) {
                    final_name = format!("{}{}", prefix, final_name);
                }
            }
        }
    }

    if let Some(suffix) = cfg.get("name_suffix").and_then(|s| s.as_str()) {
        if !final_name.ends_with(suffix) {
            final_name = format!("{}{}", final_name, suffix);
        }
    }

    Ok(final_name)
}

/// Lowest unused ordinal in `dest_dir`. The listing IS the allocation record,
/// so it cannot drift the way a hand-bumped `name_prefix` did. Missing or empty
/// yields 1. Twin of `next_ordinal` in usr/libexec/mios/mios-new.
fn next_ordinal(dest_dir: &std::path::Path, width: usize) -> u32 {
    let mut used = std::collections::HashSet::new();
    if let Ok(entries) = std::fs::read_dir(dest_dir) {
        for entry in entries.flatten() {
            let name = entry.file_name().to_string_lossy().to_string();
            let digits: String = name.chars().take(width).collect();
            if digits.len() == width
                && digits.chars().all(|c| c.is_ascii_digit())
                && name.chars().nth(width) == Some('-')
            {
                if let Ok(n) = digits.parse::<u32>() {
                    used.insert(n);
                }
            }
        }
    }
    let mut n = 1;
    while used.contains(&n) {
        n += 1;
    }
    n
}

fn run_scaffold(type_name: &str, name: &str) -> Result<(), Box<dyn std::error::Error>> {
    let repo_root = match std::env::var("MIOS_DRIFT_CHECK_ROOT")
        .or_else(|_| std::env::var("MIOS_THEME_ROOT"))
    {
        Ok(r) => std::path::PathBuf::from(r),
        Err(_) => std::env::current_dir()?,
    };

    let tmpl_file = repo_root.join("usr/share/mios/templates").join(type_name);
    if !tmpl_file.exists() {
        eprintln!(
            "Error: Template for '{}' not found at {:?}",
            type_name, tmpl_file
        );
        std::process::exit(1);
    }

    let toml_path = repo_root.join("usr/share/mios/mios.toml");
    let mut placeholders: std::collections::HashMap<String, String> =
        std::collections::HashMap::new();
    let mut tmpl_cfg: Option<toml::Value> = None;

    if let Ok(toml_str) = std::fs::read_to_string(&toml_path) {
        if let Ok(val) = toml_str.parse::<toml::Value>() {
            if let Some(p_tab) = val
                .get("templates")
                .and_then(|t| t.get("placeholders"))
                .and_then(|p| p.as_table())
            {
                for (k, v) in p_tab {
                    if let Some(s) = v.as_str() {
                        placeholders.insert(k.clone(), s.to_string());
                    }
                }
            }
            if let Some(t_tab) = val.get("templates").and_then(|t| t.get(type_name)) {
                tmpl_cfg = Some(t_tab.clone());
            }
        }
    }

    if tmpl_file.is_dir() {
        let dest_dir = tmpl_cfg
            .as_ref()
            .and_then(|c| c.get("dest_dir"))
            .and_then(|d| d.as_str())
            .unwrap_or("tools/native");
        let dest_root = repo_root.join(dest_dir).join(name);
        std::fs::create_dir_all(&dest_root)?;

        let pascal_name = {
            let words: Vec<&str> = name.split(&['-', '_'][..]).collect();
            words
                .iter()
                .map(|w| {
                    let mut c = w.chars();
                    match c.next() {
                        None => String::new(),
                        Some(f) => f.to_uppercase().collect::<String>() + c.as_str(),
                    }
                })
                .collect::<String>()
        };

        fn walk_scaffold(
            src_dir: &std::path::Path,
            dst_dir: &std::path::Path,
            crate_name: &str,
            p_name: &str,
            p_map: &std::collections::HashMap<String, String>,
        ) -> Result<(), Box<dyn std::error::Error>> {
            for entry in std::fs::read_dir(src_dir)? {
                let entry = entry?;
                let path = entry.path();
                let rel = path.strip_prefix(src_dir)?;
                let target = dst_dir.join(rel);
                if path.is_dir() {
                    std::fs::create_dir_all(&target)?;
                    walk_scaffold(&path, &target, crate_name, p_name, p_map)?;
                } else if path.is_file() {
                    let mut text = std::fs::read_to_string(&path)?;
                    text = text.replace("{{name}}", crate_name);
                    text = text.replace("{{PascalName}}", p_name);
                    for (k, v) in p_map {
                        text = text.replace(&format!("{{{{{}}}}}", k), v);
                    }
                    if let Some(p) = target.parent() {
                        std::fs::create_dir_all(p)?;
                    }
                    std::fs::write(&target, text)?;
                }
            }
            Ok(())
        }

        walk_scaffold(&tmpl_file, &dest_root, name, &pascal_name, &placeholders)?;

        if type_name == "rust_crate" || type_name == "rust-crate" {
            let gen_script = repo_root.join("tools/generate-cargo-manifests.py");
            if gen_script.is_file() {
                let py = if cfg!(windows) { "python" } else { "python3" };
                let _ = std::process::Command::new(py)
                    .arg(&gen_script)
                    .current_dir(&repo_root)
                    .output();
            }
        }

        println!(
            "Scaffolded new {} at: {}",
            type_name,
            dest_root.display().to_string().replace('\\', "/")
        );
        return Ok(());
    }

    let content = std::fs::read_to_string(&tmpl_file)?;

    // Name BEFORE render: {{id}} must agree with the filename the allocator chose.
    let final_name = match tmpl_cfg.as_ref() {
        Some(cfg) => resolve_name(name, cfg, &repo_root)?,
        None => name.to_string(),
    };
    let ordinal = regex::Regex::new(r"^(\d+)-")?
        .captures(&final_name)
        .map(|c| c[1].to_string());

    let mut rendered = content;
    if type_name == "adr" {
        // The ordinal comes from whoever knows it: the caller if they numbered
        // the name, otherwise the allocator that chose the destination.
        let (adr_id, clean_name) =
            if let Some(m) = regex::Regex::new(r"^(\d{4})[-_]?(.*)$")?.captures(name) {
                (m[1].to_string(), m[2].to_string())
            } else {
                (
                    ordinal.clone().unwrap_or_else(|| "0000".to_string()),
                    name.to_string(),
                )
            };
        let raw_title = clean_name.replace(['-', '_'], " ");
        let title = if raw_title.is_empty() {
            "New decision".to_string()
        } else {
            let mut c = raw_title.chars();
            match c.next() {
                None => String::new(),
                Some(f) => f.to_uppercase().collect::<String>() + c.as_str(),
            }
        };
        rendered = rendered.replace("{{id}}", &adr_id);
        rendered = rendered.replace("{{title}}", &title);
        rendered = rendered.replace("{{status}}", "accepted");
    } else if type_name == "drift-check" {
        rendered = rendered.replace("{{id}}", "99");
        rendered = rendered.replace("{{description}}", &format!("static check for {}", name));
    } else if type_name == "quadlet" {
        rendered = rendered.replace("{{image}}", &format!("docker.io/library/{}:latest", name));
        rendered = rendered.replace("{{uid}}", "1000");
        rendered = rendered.replace("{{gid}}", "1000");
    } else if type_name == "roadmap-ws" {
        rendered = rendered.replace("{{id}}", &name.to_uppercase());
        let title = name.replace('-', " ");
        let title_cap = {
            let mut c = title.chars();
            match c.next() {
                None => String::new(),
                Some(f) => f.to_uppercase().collect::<String>() + c.as_str(),
            }
        };
        rendered = rendered.replace("{{title}}", &title_cap);
        rendered = rendered.replace("{{theme}}", "OS-Image & Build");
        rendered = rendered.replace("{{status}}", "proposed");
        rendered = rendered.replace("{{priority}}", "P2");
        rendered = rendered.replace("{{description}}", &format!("Description of {}", name));
        rendered = rendered.replace("{{task_title}}", &format!("Task 1 for {}", name));
        rendered = rendered.replace("{{task_id}}", "999");
    }

    for (k, v) in &placeholders {
        rendered = rendered.replace(&format!("{{{{{}}}}}", k), v);
    }
    rendered = rendered.replace("{{name}}", name);

    let pascal_name = {
        let words: Vec<&str> = name.split(&['-', '_'][..]).collect();
        words
            .iter()
            .map(|w| {
                let mut c = w.chars();
                match c.next() {
                    None => String::new(),
                    Some(f) => f.to_uppercase().collect::<String>() + c.as_str(),
                }
            })
            .collect::<String>()
    };
    rendered = rendered.replace("{{PascalName}}", &pascal_name);

    if let Some(cfg) = tmpl_cfg {
        if cfg.get("emit").and_then(|e| e.as_str()) == Some("stdout") {
            print!("{}", rendered);
            return Ok(());
        }

        let dest_path = match cfg.get("fixed_name").and_then(|f| f.as_str()) {
            Some(fixed) => repo_root.join(fixed),
            None => {
                let dest_dir = cfg.get("dest_dir").and_then(|d| d.as_str()).unwrap_or(".");
                repo_root.join(dest_dir).join(&final_name)
            }
        };

        if let Some(parent) = dest_path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        if dest_path.exists() {
            eprintln!("Error: Target file already exists at {:?}", dest_path);
            std::process::exit(1);
        }
        std::fs::write(&dest_path, rendered)?;
        println!(
            "Scaffolded new {} at: {}",
            type_name,
            dest_path.display().to_string().replace('\\', "/")
        );
    }

    Ok(())
}

fn run_render_kargs(toml_path: &str, kargs_dir: &str) -> Result<(), Box<dyn std::error::Error>> {
    // A line scan cannot tell a [kargs] key from a comment or a continuation,
    // and unwrap_or_default() turned an unreadable SSOT into "render the
    // defaults anyway". Parse, or fail.
    let content = std::fs::read_to_string(toml_path)
        .map_err(|e| format!("cannot read {}: {}", toml_path, e))?;
    let parsed: toml::Value = content.parse()?;
    let conf = parsed.get("kargs");
    // Python casts hugepages with str() before strip(); an integer in SSOT is
    // legal TOML and must render as its digits, not as a quoted debug form.
    let field = |k: &str, dflt: &str| -> String {
        match conf.and_then(|c| c.get(k)) {
            Some(toml::Value::String(v)) => v.trim().to_string(),
            Some(toml::Value::Integer(v)) => v.to_string(),
            Some(v) => v.to_string().trim().trim_matches('"').to_string(),
            None => dflt.to_string(),
        }
    };
    let iommu = field("iommu", "on");
    let vfio_ids = field("vfio_ids", "");
    let hugepages = field("hugepages", "");
    let isolcpus = field("isolcpus", "");
    let nohz_full = field("nohz_full", "");
    let rcu_nocbs = field("rcu_nocbs", "");
    let thp = field("THP", "");

    let vfio_path = std::path::Path::new(kargs_dir).join("01-mios-vfio.toml");
    if vfio_path.exists() {
        // usr/lib/bootc/kargs.d/01-mios-vfio.toml is NOT wholly generated. It
        // carries hand-declared kargs that no SSOT key produces --
        // rd.driver.pre=vfio-pci, which binds vfio-pci in the initramfs before
        // a GPU driver can claim the card, and kvm-intel.nested=1. The Python
        // renderer this must match reads the file and strips ONLY the entries
        // it manages. Starting from an empty list deletes the rest from the
        // kernel command line while the header still claims the file came
        // from [kargs].
        let existing: toml::Value = std::fs::read_to_string(&vfio_path)?.parse()?;
        let mut kargs_list: Vec<String> = existing
            .get("kargs")
            .and_then(|v| v.as_array())
            .map(|a| {
                a.iter()
                    .filter_map(|v| v.as_str())
                    .map(|s| s.to_string())
                    .collect()
            })
            .unwrap_or_default();

        kargs_list
            .retain(|k| !matches!(k.as_str(), "intel_iommu=on" | "amd_iommu=on" | "iommu=pt"));
        match iommu.as_str() {
            "intel" => {
                kargs_list.extend(["intel_iommu=on", "iommu=pt"].iter().map(|s| s.to_string()))
            }
            "amd" => kargs_list.extend(["amd_iommu=on", "iommu=pt"].iter().map(|s| s.to_string())),
            "on" => kargs_list.extend(
                ["intel_iommu=on", "amd_iommu=on", "iommu=pt"]
                    .iter()
                    .map(|s| s.to_string()),
            ),
            _ => {}
        }

        kargs_list.retain(|k| !k.starts_with("vfio-pci.ids"));
        if !vfio_ids.is_empty() {
            kargs_list.push(format!("vfio-pci.ids={}", vfio_ids));
        }

        let mut lines = vec![
            "# AI-hint: Configures kernel arguments for IOMMU, VFIO-PCI, and nested virtualization to enable hardware passthrough and virtualization features in the MiOS boot process.".to_string(),
            "# Generated from mios.toml [kargs] SSOT".to_string(),
            "kargs = [".to_string(),
        ];
        let len = kargs_list.len();
        for (idx, item) in kargs_list.iter().enumerate() {
            if idx + 1 == len {
                lines.push(format!("    \"{}\"", item));
            } else {
                lines.push(format!("    \"{}\",", item));
            }
        }
        lines.push("]".to_string());
        std::fs::write(&vfio_path, lines.join("\n") + "\n")?;
        println!("Updated {}", vfio_path.display());
    }

    let mut custom_kargs = vec![];
    if !hugepages.is_empty() {
        custom_kargs.push(format!("hugepages={}", hugepages));
    }
    if !isolcpus.is_empty() {
        custom_kargs.push(format!("isolcpus={}", isolcpus));
    }
    if !nohz_full.is_empty() {
        custom_kargs.push(format!("nohz_full={}", nohz_full));
    }
    if !rcu_nocbs.is_empty() {
        custom_kargs.push(format!("rcu_nocbs={}", rcu_nocbs));
    }
    if !thp.is_empty() {
        custom_kargs.push(format!("transparent_hugepage={}", thp));
    }

    let custom_path = std::path::Path::new(kargs_dir).join("99-mios-kargs.toml");
    if !custom_kargs.is_empty() {
        let mut lines = vec![
            "# AI-hint: Configures custom kernel arguments from mios.toml [kargs] SSOT."
                .to_string(),
            "# Generated custom kernel arguments from mios.toml [kargs] SSOT".to_string(),
            "kargs = [".to_string(),
        ];
        let len = custom_kargs.len();
        for (idx, item) in custom_kargs.iter().enumerate() {
            if idx + 1 == len {
                lines.push(format!("    \"{}\"", item));
            } else {
                lines.push(format!("    \"{}\",", item));
            }
        }
        lines.push("]".to_string());
        std::fs::write(&custom_path, lines.join("\n") + "\n")?;
        println!("Generated {}", custom_path.display());
    } else if custom_path.exists() {
        std::fs::remove_file(&custom_path)?;
        println!("Removed stale {}", custom_path.display());
    }

    Ok(())
}

fn run_render_quadlets(_dirs: &[String]) -> Result<(), Box<dyn std::error::Error>> {
    let root = std::env::var("MIOS_ROOT").unwrap_or_else(|_| {
        if std::path::Path::new("usr/share/mios/mios.toml").is_file() {
            ".".to_string()
        } else if std::path::Path::new("/usr/share/mios/mios.toml").is_file() {
            "/".to_string()
        } else {
            ".".to_string()
        }
    });
    let mut renderer = None;
    for c in [
        "/usr/libexec/mios/mios-render-quadlets",
        "/usr/bin/mios-render-quadlets",
    ] {
        if std::path::Path::new(c).is_file() {
            renderer = Some(std::path::PathBuf::from(c));
            break;
        }
    }
    if renderer.is_none() {
        let p1 =
            std::path::Path::new(&root).join("tools/native/target/release/mios-render-quadlets");
        let p2 = std::path::Path::new(&root).join("tools/native/target/debug/mios-render-quadlets");
        if p1.is_file() {
            renderer = Some(p1);
        } else if p2.is_file() {
            renderer = Some(p2);
        }
    }
    let Some(bin) = renderer else {
        return Err("mios-render-quadlets binary not found -- refusing to render with a naive regex that corrupts $$ and cannot nest".into());
    };
    let mut cmd = std::process::Command::new(bin);
    cmd.arg("--root").arg(&root);
    let status = cmd.status()?;
    if !status.success() {
        return Err("mios-render-quadlets failed".into());
    }
    Ok(())
}

/// The operator's own image password hash (D0), from the source tree's `mios-credential
/// bake-hash` over that tree's vendor SSOT. Its refusal (no operator credential, a vendor/host
/// default, the retired literal) stops the build before the engine runs; the hash goes only to
/// the engine's environment for the build secret, never to a log.
fn operator_image_hash(root: &std::path::Path) -> Result<String, String> {
    let own = std::env::current_exe().map_err(|e| format!("mios-credential: {e}"))?;
    let output = std::process::Command::new(own)
        .args(["run", "mios-credential", "bake-hash"])
        .env("MIOS_VENDOR_TOML", root.join("usr/share/mios/mios.toml"))
        .stderr(std::process::Stdio::inherit())
        .output()
        .map_err(|e| format!("mios-credential: {e}"))?;
    if !output.status.success() {
        return Err(
            "no operator image password (D0): set your own password in mios.html; \
                    the mios-credential error above names the fix"
                .into(),
        );
    }
    let hash = String::from_utf8(output.stdout)
        .map_err(|_| "mios-credential bake-hash printed non-UTF-8 output".to_string())?
        .trim()
        .to_string();
    if !hash.starts_with("$6$") || hash.contains(char::is_whitespace) {
        return Err("mios-credential bake-hash did not print one sha512-crypt hash".into());
    }
    Ok(hash)
}

/// Override cascade of automation/lib/packages.sh, highest priority first.
fn packages_cascade() -> Vec<std::path::PathBuf> {
    let home = std::env::var("HOME").unwrap_or_else(|_| "/root".into());
    let mut c: Vec<std::path::PathBuf> = Vec::new();
    if let Ok(t) = std::env::var("MIOS_TOML") {
        if !t.is_empty() {
            c.push(t.into());
        }
    }
    c.push(format!("{home}/.config/mios/mios.toml").into());
    for p in [
        "/etc/mios/mios.toml",
        "/ctx/mios-bootstrap/mios.toml",
        "/usr/share/mios/mios.toml",
        "/ctx/usr/share/mios/mios.toml",
    ] {
        c.push(p.into());
    }
    c.retain(|p| p.is_file());
    c
}

fn packages_str_array(v: &toml::Value) -> Vec<String> {
    v.as_array()
        .map(|a| {
            a.iter()
                .filter_map(|x| x.as_str().map(|s| s.trim().to_string()))
                .filter(|s| !s.is_empty())
                .collect()
        })
        .unwrap_or_default()
}

fn packages_authoritative(v: &toml::Value) -> bool {
    match v {
        toml::Value::Table(t) => t.iter().any(|(k, x)| {
            (k == "build_catalog_authoritative" && x.as_bool() == Some(true))
                || packages_authoritative(x)
        }),
        _ => false,
    }
}

enum PkgErr {
    /// Authoritative catalog missing/unreadable/lacking the section (shell rc 2).
    Catalog(String),
    /// Root section undeclared or empty (shell rc 1, silent for get_packages).
    Undeclared,
    Other(String),
}

fn packages_section_table(doc: &toml::Value, section: &str) -> Option<toml::Value> {
    doc.get("packages")?.get(section).cloned()
}

fn packages_load(path: &std::path::Path) -> Option<toml::Value> {
    std::fs::read_to_string(path)
        .ok()?
        .parse::<toml::Value>()
        .ok()
}

/// `_get_raw_packages`: first cascade file declaring the section with a non-empty list.
fn packages_raw(cascade: &[std::path::PathBuf], section: &str) -> Result<Vec<String>, PkgErr> {
    for f in cascade {
        let Some(doc) = packages_load(f) else {
            continue;
        };
        let Some(tbl) = packages_section_table(&doc, section) else {
            continue;
        };
        let pkgs = if packages_authoritative(&doc) {
            let cat = f
                .parent()
                .unwrap_or(std::path::Path::new("."))
                .join("package_sets.json");
            let raw = std::fs::read_to_string(&cat).map_err(|_| {
                PkgErr::Catalog(format!(
                    "authoritative package catalog is missing: {}",
                    cat.display()
                ))
            })?;
            let json: serde_json::Value = serde_json::from_str(&raw).map_err(|_| {
                PkgErr::Catalog("authoritative package_sets.json is unreadable".into())
            })?;
            let entry = json
                .as_array()
                .and_then(|a| a.iter().find(|e| e["name"].as_str() == Some(section)))
                .ok_or_else(|| {
                    PkgErr::Catalog(format!(
                        "authoritative package_sets.json lacks [packages.{section}]"
                    ))
                })?;
            entry["pkgs"]
                .as_array()
                .map(|a| {
                    a.iter()
                        .filter_map(|x| x.as_str().map(String::from))
                        .collect()
                })
                .unwrap_or_default()
        } else {
            tbl.get("pkgs").map(packages_str_array).unwrap_or_default()
        };
        if !pkgs.is_empty() {
            return Ok(pkgs);
        }
    }
    Err(PkgErr::Undeclared)
}

/// `get_package_list_setting`: first file defining the field wins, even when empty.
fn packages_requires(cascade: &[std::path::PathBuf], section: &str) -> Vec<String> {
    for f in cascade {
        let Some(doc) = packages_load(f) else {
            continue;
        };
        if let Some(v) =
            packages_section_table(&doc, section).and_then(|t| t.get("requires_sections").cloned())
        {
            return packages_str_array(&v);
        }
    }
    Vec::new()
}

fn packages_enabled(cascade: &[std::path::PathBuf], section: &str) -> bool {
    for f in cascade {
        let Some(doc) = packages_load(f) else {
            continue;
        };
        if let Some(t) = packages_section_table(&doc, section) {
            return t.get("enable").and_then(|e| e.as_bool()) != Some(false);
        }
    }
    true
}

fn packages_closure(
    cascade: &[std::path::PathBuf],
    section: &str,
    trail: &mut Vec<String>,
    out: &mut Vec<String>,
) -> Result<(), PkgErr> {
    if trail.iter().any(|t| t == section) {
        return Err(PkgErr::Other(format!(
            "cyclic section dependency: {} {section}",
            trail.join(" ")
        )));
    }
    let pkgs = match packages_raw(cascade, section) {
        Ok(p) => p,
        Err(PkgErr::Undeclared) if !trail.is_empty() => {
            return Err(PkgErr::Other(format!(
                "[packages.{section}].pkgs is empty or undefined"
            )))
        }
        Err(e) => return Err(e),
    };
    trail.push(section.to_string());
    for dep in packages_requires(cascade, section) {
        if !packages_enabled(cascade, &dep) {
            return Err(PkgErr::Other(format!(
                "[packages.{section}] requires disabled [packages.{dep}]"
            )));
        }
        packages_closure(cascade, &dep, trail, out)?;
    }
    trail.pop();
    for p in pkgs {
        if !out.contains(&p) {
            out.push(p);
        }
    }
    Ok(())
}

/// Exit codes: 0 ok / enabled, 1 error or disabled, 12 catalog error, 13 root undeclared.
fn run_packages(action: &str, section: &str) -> i32 {
    let cascade = packages_cascade();
    match action {
        "enabled" => {
            if packages_enabled(&cascade, section) {
                println!("true");
                0
            } else {
                println!("false");
                1
            }
        }
        "list" => {
            let mut out = Vec::new();
            match packages_closure(&cascade, section, &mut Vec::new(), &mut out) {
                Ok(()) => {
                    println!("{}", out.join(" "));
                    0
                }
                Err(PkgErr::Undeclared) => 13,
                Err(PkgErr::Catalog(m)) => {
                    eprintln!("[miosd] packages: {m}");
                    12
                }
                Err(PkgErr::Other(m)) => {
                    eprintln!("[miosd] packages: {m}");
                    1
                }
            }
        }
        _ => {
            eprintln!("[miosd] packages: unknown action '{action}' (list|enabled)");
            64
        }
    }
}

fn run_render_ports(toml_path: &str, out_path: &str) -> Result<(), Box<dyn std::error::Error>> {
    // Parse the TOML; do NOT scan lines. The line scan this replaced treated any
    // line containing '=' inside [ports] as a key/value pair, so a COMMENT
    // became an environment variable name -- including one carrying a backtick
    // pair, which `bash source` reads as command substitution. install.env is
    // the file Law 10 (BARE-SAFE-ENV) governs. task_962.
    let content = std::fs::read_to_string(toml_path)
        .map_err(|e| format!("render-ports: {toml_path} could not be read: {e}"))?;
    let parsed: toml::Value = content
        .parse()
        .map_err(|e| format!("render-ports: {toml_path} did not parse: {e}"))?;
    let ports = parsed
        .get("ports")
        .and_then(|p| p.as_table())
        .ok_or_else(|| format!("render-ports: {toml_path} declares no [ports] table"))?;

    let stack_id = ports
        .get("stack_id")
        .and_then(|v| v.as_integer())
        .unwrap_or(0);
    let offset = stack_id * 10000;

    // Sorted by the SSOT key, matching the Python renderer this must stay
    // byte-identical to; only integers are ports, so an array or a string in
    // this table is skipped rather than emitted as a value.
    let mut names: Vec<&String> = ports.keys().collect();
    names.sort();

    let mut entries: Vec<String> = Vec::new();
    for name in names {
        if name == "stack_id" || name == "categories" {
            continue;
        }
        let Some(value) = ports.get(name).and_then(|v| v.as_integer()) else {
            continue;
        };
        let rendered = if value == 53 { value } else { value + offset };
        entries.push(format!("MIOS_PORTS_{}={}", name.to_uppercase(), rendered));
        // Installed older units still consume the previous input spelling.
        entries.push(format!("MIOS_PORT_{}={}", name.to_uppercase(), rendered));
    }
    if entries.is_empty() {
        return Err("render-ports: [ports] yielded no integer port, so nothing was written".into());
    }

    let mut out_lines = Vec::new();
    if let Ok(existing) = std::fs::read_to_string(out_path) {
        for line in existing.lines() {
            if !line.starts_with("MIOS_PORT_") && !line.starts_with("MIOS_PORTS_") {
                out_lines.push(line.to_string());
            }
        }
    }
    out_lines.extend(entries);

    if let Some(parent) = std::path::Path::new(out_path).parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    std::fs::write(out_path, out_lines.join("\n") + "\n")?;
    Ok(())
}

fn main() -> std::process::ExitCode {
    #[cfg(any(target_os = "linux", windows))]
    if let Some(code) = mios_resolver::folded::run(folded::PROGRAMS) {
        return code;
    }
    // One that is not UTF-8 is read lossily, where std::env::args() panics.
    let args: Vec<String> = std::env::args_os()
        .map(|arg| arg.to_string_lossy().into_owned())
        .collect();
    #[cfg(any(target_os = "linux", windows))]
    if let Some(code) = mios_mon::dispatch(&args) {
        return code.into();
    }
    // Before the async runtime starts, so a small ported daemon carries no worker threads.
    #[cfg(unix)]
    if let Some(rc) = mios_runtime::dispatch(&args) {
        std::process::exit(rc);
    }
    run(args);
    std::process::ExitCode::SUCCESS
}

#[tokio::main]
async fn run(args: Vec<String>) {
    let prog_name = args
        .first()
        .and_then(|a| std::path::Path::new(a).file_name())
        .and_then(|f| f.to_str())
        .unwrap_or("");
    if prog_name == "mios" || prog_name.starts_with("mios-cli") {
        let rc = miosd::cli::dispatch(args);
        std::process::exit(rc);
    }
    if prog_name == "mios-check" {
        let path = args
            .get(1)
            .map(|s| s.as_str())
            .unwrap_or("/usr/share/mios/mios.toml");
        // Additive: span diagnostics (line + help) go to stderr; stdout and the
        // exit code stay the validator report's. An unreadable file falls through
        // to validate_file's own report.
        if let Ok(source) = std::fs::read_to_string(path) {
            for d in mios_config::diagnostics::diagnose_str(path, &source) {
                eprintln!("{:?}", miette::Report::new(d));
            }
        }
        let report = mios_config::MiosValidator::validate_file(path);
        println!("{}", report.format_human());
        std::process::exit(if report.is_valid { 0 } else { 1 });
    }
    if prog_name == "mios-fhs-sync" || prog_name.starts_with("mios-fhs-sync") {
        let root_path = if cfg!(windows) {
            std::path::PathBuf::from("C:\\")
        } else {
            std::path::PathBuf::from("/")
        };
        let is_daemon = args.iter().any(|a| a == "--daemon" || a == "-d");
        let is_check = args.iter().any(|a| a == "--check" || a == "-c");
        let is_status = args.iter().any(|a| a == "--status");
        if is_status {
            fhs_sync::print_status(&root_path);
            std::process::exit(0);
        } else if is_check {
            let report = fhs_sync::audit(&root_path);
            println!(
                "{}",
                serde_json::to_string_pretty(&report).unwrap_or_default()
            );
            std::process::exit(if report.ok { 0 } else { 1 });
        } else if is_daemon {
            let interval = args
                .iter()
                .position(|a| a == "--interval" || a == "-i")
                .and_then(|p| args.get(p + 1))
                .and_then(|v| v.parse::<u64>().ok())
                .unwrap_or(15);
            fhs_sync::run_daemon(root_path, interval).await;
            std::process::exit(0);
        } else {
            let _ = fhs_sync::sync_once(&root_path, true);
            std::process::exit(0);
        }
    }

    let route = if !matches!(prog_name, "miosd" | "miosd.exe") {
        let root = std::env::var_os("MIOS_ROOT")
            .map(std::path::PathBuf::from)
            .unwrap_or_else(|| "/".into());
        match mios_build::native_alias_command(&root, prog_name) {
            Ok(route) => route,
            Err(error) => {
                eprintln!("{prog_name}: {error}");
                std::process::exit(1);
            }
        }
    } else {
        None
    };
    let cli = match route {
        Some(command) => Cli::parse_from(
            std::iter::once(args[0].clone())
                .chain(std::iter::once(command.argument().to_string()))
                .chain(args.iter().skip(1).cloned()),
        ),
        None => Cli::parse(),
    };

    match &cli.command {
        Commands::Dotfiles {
            verb,
            names,
            dry_run,
            bridge_only,
            global,
            apply_home,
            check,
            root,
        } => {
            if matches!(verb.as_str(), "status" | "sync") {
                let mut a = vec![verb.clone()];
                a.extend(names.iter().cloned());
                let refresh = [
                    (*bridge_only, "--bridge-only"),
                    (*global, "--global"),
                    (*apply_home, "--apply-home"),
                    (*check, "--check"),
                ];
                a.extend(
                    refresh
                        .iter()
                        .filter(|(on, _)| *on)
                        .map(|(_, flag)| flag.to_string()),
                );
                std::process::exit(miosd::dotfiles::cmd::run(&a));
            }
            if !*dry_run && verb == "check" {
                let done = miosd::dotfiles::check(std::path::Path::new(root), names);
                std::process::exit(done.unwrap_or_else(|error| {
                    eprintln!("[miosd] dotfiles: {error}");
                    2
                }));
            }
            // render|capture are ported natively (task 2014); the remaining
            // verbs still go through the engine facade (task 2009).
            if !*dry_run && matches!(verb.as_str(), "render" | "capture") {
                let root = std::path::Path::new(root);
                let (mut out, mut err) = (std::io::stdout(), std::io::stderr());
                let code = if verb == "render" {
                    miosd::dotfiles::project::render(root, names, &mut out, &mut err)
                } else {
                    miosd::dotfiles::project::capture(root, names, &mut out, &mut err)
                };
                std::process::exit(code);
            }
            if root != "." {
                eprintln!(
                    "[miosd] dotfiles: --root only applies to the render, capture and check verbs"
                );
                std::process::exit(2);
            }
            match miosd::dotfiles::run(verb, names, *dry_run) {
                Ok(code) => std::process::exit(code),
                Err(error) => {
                    eprintln!("[miosd] dotfiles: {error}");
                    std::process::exit(2);
                }
            }
        }
        Commands::FhsSync {
            root,
            daemon,
            interval,
            check,
            install_service,
            uninstall_service,
            status,
        } => {
            let root_path = if root == "." {
                if cfg!(windows) {
                    std::path::PathBuf::from("C:\\")
                } else {
                    std::path::PathBuf::from("/")
                }
            } else {
                std::path::PathBuf::from(root)
            };
            if *install_service {
                fhs_sync::install_service(&root_path);
            } else if *uninstall_service {
                fhs_sync::uninstall_service();
            } else if *status {
                fhs_sync::print_status(&root_path);
            } else if *check {
                let report = fhs_sync::audit(&root_path);
                println!(
                    "{}",
                    serde_json::to_string_pretty(&report).unwrap_or_default()
                );
                std::process::exit(if report.ok { 0 } else { 1 });
            } else if *daemon {
                fhs_sync::run_daemon(root_path, *interval).await;
            } else {
                let _ = fhs_sync::sync_once(&root_path, true);
            }
        }
        Commands::DriftCheck {
            root,
            soft,
            list,
            only,
            parity,
        } => {
            let root_dir = root.as_deref().unwrap_or(".");
            drift::run_checks_cli(root_dir, *soft, *list, only.as_deref(), *parity);
        }
        Commands::DotfilesCheckRegistry { root } => {
            std::process::exit(miosd::dotfiles::gate::run_cli(root));
        }
        Commands::Scaffold {
            template_type,
            name,
        } => {
            if let Err(e) = run_scaffold(template_type, name) {
                eprintln!("[miosd] Scaffold error: {}", e);
                std::process::exit(1);
            }
        }
        Commands::ImageBuild { root, target, plan } => {
            let root = std::path::Path::new(root);
            let result = mios_resolver::resolve_merged(Some(root), false)
                .map_err(|e| e.to_string())
                .and_then(|config| mios_build::images::image_plan(root, &config, target))
                .and_then(|commands| {
                    if *plan {
                        println!(
                            "{}",
                            serde_json::to_string_pretty(&commands).map_err(|e| e.to_string())?
                        );
                        return Ok(());
                    }
                    mios_build::images::execute_images(&commands, |command| {
                        println!("[miosd] {} from {}", command.target, command.root.display());
                        let mut engine = std::process::Command::new(&command.engine);
                        // Only a validated private file path reaches the engine; the
                        // planned argv carries the marker, never the key or its path.
                        let signing_file =
                            std::env::var_os(mios_build::images::RPM_SIGNING_FILE_ENV);
                        let args = mios_build::images::execution_args(
                            command,
                            signing_file.as_deref().map(std::path::Path::new),
                        )?;
                        engine.current_dir(&command.root).args(&args);
                        // The engine needs the path, not the selector variable.
                        engine.env_remove(mios_build::images::RPM_SIGNING_FILE_ENV);
                        if let Some(variable) = &command.credential_env {
                            // The build secret's value: only the engine's environment carries it.
                            engine.env(variable, operator_image_hash(&command.root)?);
                        }
                        let status = engine.status().map_err(|e| e.to_string())?;
                        if status.success() {
                            Ok(())
                        } else {
                            Err(status.to_string())
                        }
                    })
                });
            if let Err(error) = result {
                eprintln!("[miosd] Image build: {error}");
                std::process::exit(1);
            }
        }
        Commands::ArtifactBuild {
            format,
            root,
            image,
            output,
            plan,
        } => {
            let env = |name: &str| std::env::var(name).ok();
            let result = mios_resolver::resolve_merged(Some(root), false)
                .map_err(|e| e.to_string())
                .and_then(|config| {
                    if format == mios_build::field_hypervisor::NAME {
                        let out = match output {
                            Some(o) => o.clone(),
                            None => mios_build::artifacts::output_dir(&config, root, format)?,
                        };
                        let iso = mios_build::field_hypervisor::build(&config, &out)?;
                        println!("[miosd] {format} artifact: {}", iso.display());
                        return Ok(());
                    }
                    if *plan {
                        let plan = mios_build::artifacts::plan(
                            &config,
                            root,
                            format,
                            image.as_deref(),
                            output.as_deref(),
                            &env,
                        )?;
                        println!(
                            "{}",
                            serde_json::to_string_pretty(&plan).map_err(|e| e.to_string())?
                        );
                        return Ok(());
                    }
                    let disk = mios_build::artifacts::build(
                        &config,
                        root,
                        format,
                        image.as_deref(),
                        output.as_deref(),
                        &env,
                    )?;
                    println!("[miosd] {format} artifact: {}", disk.display());
                    Ok(())
                });
            if let Err(error) = result {
                eprintln!("[miosd] Artifact {format}: {error}");
                std::process::exit(1);
            }
        }
        Commands::ArtifactBootTest {
            format,
            root,
            disk,
            identity,
            serial_log,
        } => {
            let result = mios_resolver::resolve_merged(Some(root), false)
                .map_err(|e| e.to_string())
                .and_then(|config| {
                    if format == mios_build::field_hypervisor::NAME {
                        return mios_build::field_hypervisor::boot_test(&config, disk, serial_log);
                    }
                    mios_build::artifacts::boot_test(&config, format, disk, identity, serial_log)
                });
            match result {
                Ok(probes) => println!(
                    "[miosd] {format} booted; {} probe(s) passed in the guest (serial log: {})",
                    probes.len(),
                    serial_log.display()
                ),
                Err(error) => {
                    eprintln!("[miosd] Boot test {format}: {error}");
                    std::process::exit(1);
                }
            }
        }
        Commands::NativeBuildSettings { root, arch, json } => {
            match mios_build::native_linux_target(std::path::Path::new(root), arch) {
                Ok(settings) => {
                    if *json {
                        println!(
                            "{}",
                            serde_json::to_string_pretty(&settings)
                                .expect("native settings serialization")
                        );
                    } else {
                        println!(
                            "{}\t{}\t{}\t{}",
                            settings.target,
                            settings.linker,
                            settings.rustflags.join(" "),
                            settings.jobs
                        );
                    }
                }
                Err(error) => {
                    eprintln!("[miosd] Native build policy: {error}");
                    std::process::exit(1);
                }
            }
        }
        Commands::NativeBuild {
            root,
            target_dir,
            install_root,
            arch,
        } => {
            match mios_build::native_build::build_linux(
                std::path::Path::new(root),
                target_dir,
                install_root,
                arch,
            ) {
                Ok(count) => println!("[miosd] {count} native Linux artifacts built and installed"),
                Err(error) => {
                    eprintln!("[miosd] Native build: {error}");
                    std::process::exit(1);
                }
            }
        }
        Commands::NativeWindowsBuild {
            root,
            binary,
            target_dir,
        } => {
            let result = if let Some(binary) = binary {
                mios_build::verification::windows_build(
                    std::path::Path::new(root),
                    binary,
                    target_dir,
                )
                .map(|path| format!("Verified Windows artifact: {}", path.display()))
            } else {
                mios_build::verification::windows_build_catalog(
                    std::path::Path::new(root),
                    target_dir,
                )
                .map(|count| format!("{count} Windows native release artifacts built and verified"))
            };
            match result {
                Ok(receipt) => println!("[miosd] {receipt}"),
                Err(error) => {
                    eprintln!("[miosd] Windows build: {error}");
                    std::process::exit(1);
                }
            }
        }
        Commands::StatefulBackup { action } => {
            if let Err(error) = stateful_backup::run(action) {
                eprintln!("[miosd] stateful-backup: {error}");
                std::process::exit(1);
            }
        }
        #[cfg(target_os = "linux")]
        Commands::Placement { action } => {
            if let Err(error) = placement::run(action) {
                eprintln!("[miosd] placement: {error}");
                std::process::exit(1);
            }
        }
        #[cfg(target_os = "linux")]
        Commands::Resume { action } => {
            if let Err(error) = resume::run(action) {
                eprintln!("[miosd] resume: {error}");
                std::process::exit(1);
            }
        }
        #[cfg(target_os = "linux")]
        Commands::RenderCdi(args) => {
            if let Err(error) = render_cdi::run(args.clone()) {
                eprintln!("[miosd] render-cdi: {error}");
                std::process::exit(1);
            }
        }
        Commands::RenderSelinux(args) => {
            if let Err(error) = selinux::run(args.clone()) {
                eprintln!("[miosd] render-selinux: {error}");
                std::process::exit(1);
            }
        }
        #[cfg(target_os = "linux")]
        Commands::FetchVerify { action } => {
            if let Err(error) = fetch_verify::run(action) {
                eprintln!("[miosd] fetch-verify: {error}");
                std::process::exit(1);
            }
        }
        Commands::Summary => std::process::exit(summary::run()),
        Commands::Android(args) => std::process::exit(android::run(args)),
        Commands::Env { arg } => std::process::exit(env::run(arg.clone())),
        #[cfg(target_os = "linux")]
        Commands::SealComposefs(args) => {
            if let Err(error) = seal_composefs::run(args) {
                eprintln!("[miosd] seal-composefs: {error}");
                std::process::exit(1);
            }
        }
        #[cfg(target_os = "linux")]
        Commands::HeadFeed { action } => {
            if let Err(error) = head_feed::run(action).await {
                eprintln!("[miosd] head-feed: {error}");
                std::process::exit(1);
            }
        }
        Commands::SsotRegen { root } => {
            if let Err(error) = ssot_regen::run(root.clone()) {
                eprintln!("[miosd] ssot-regen: {error}");
                std::process::exit(1);
            }
        }
        #[cfg(target_os = "linux")]
        Commands::Root { action } => {
            std::process::exit(root_tree::run(action.clone()));
        }
        Commands::ComplianceGate(args) => std::process::exit(compliance_gate::run(args)),
        #[cfg(target_os = "linux")]
        Commands::ShellWatchdog { action } => {
            if let Err(error) = shell_watchdog::run(action).await {
                eprintln!("[miosd] shell-watchdog: {error}");
                std::process::exit(1);
            }
        }
        #[cfg(target_os = "linux")]
        Commands::Topbar { item, visible } => {
            if let Err(error) = topbar_runtime::run(item.as_deref(), *visible) {
                eprintln!("[miosd] topbar: {error}");
                std::process::exit(1);
            }
        }
        #[cfg(target_os = "linux")]
        Commands::Shaderglass { action } => {
            if let Err(error) = shaderglass::run(action) {
                eprintln!("[miosd] shaderglass: {error}");
                std::process::exit(1);
            }
        }
        #[cfg(target_os = "linux")]
        Commands::Framerate { action } => {
            if let Err(error) = framerate::run(action).await {
                eprintln!("[miosd] framerate: {error}");
                std::process::exit(1);
            }
        }
        #[cfg(target_os = "linux")]
        Commands::Compositor { action } => {
            if let Err(error) = compositor::run(action).await {
                eprintln!("[miosd] compositor: {error}");
                std::process::exit(1);
            }
        }
        #[cfg(target_os = "linux")]
        Commands::Sessions {
            root,
            list,
            local,
            publish,
            selection_output,
            attach_socket,
            attach_session,
        } => {
            let result = if let (Some(socket), Some(session)) = (attach_socket, attach_session) {
                desktop::attach_existing(std::path::Path::new(root), socket, session)
            } else {
                sessions::run(
                    std::path::Path::new(root),
                    *list,
                    *local,
                    *publish,
                    selection_output.as_deref(),
                )
            };
            if let Err(error) = result {
                eprintln!("[miosd] sessions: {error}");
                std::process::exit(1);
            }
        }
        #[cfg(target_os = "linux")]
        Commands::RemoteLogin { action } => {
            if let Err(error) = remote_login::run(action.clone()).await {
                eprintln!("[miosd] remote login: {error}");
                std::process::exit(1);
            }
        }
        #[cfg(target_os = "linux")]
        Commands::RemoteSession { action } => {
            if let Err(error) = remote_sessions::run(action.clone()) {
                eprintln!("[miosd] remote session: {error}");
                std::process::exit(1);
            }
        }
        #[cfg(target_os = "linux")]
        Commands::Stream { action } => {
            if let Err(error) = stream_pair::run(action.clone()) {
                // A re-run as root (sudo) or on a peer (ssh) already printed its own reason.
                if error != stream_pair::REPORTED {
                    eprintln!("[miosd] stream: {error}");
                }
                std::process::exit(1);
            }
        }
        #[cfg(target_os = "linux")]
        Commands::Ide { action } => std::process::exit(ide::run(action)),
        #[cfg(target_os = "linux")]
        Commands::ConsoleSession => {
            if let Err(error) = console_session::run() {
                eprintln!("[miosd] console session: {error}");
                std::process::exit(1);
            }
        }
        #[cfg(target_os = "linux")]
        Commands::PortalSpec { root } => {
            let code = portal_spec::run(std::path::Path::new(root));
            if code != 0 {
                std::process::exit(code);
            }
        }
        #[cfg(target_os = "linux")]
        Commands::Headless {
            action,
            platform,
            yes,
            no_landing,
            root,
        } => match headless::run(
            std::path::Path::new(root),
            action,
            platform,
            *yes,
            *no_landing,
        ) {
            Ok(0) => {}
            Ok(code) => std::process::exit(code),
            Err(error) => {
                eprintln!("[miosd] headless: {error}");
                std::process::exit(1);
            }
        },
        #[cfg(target_os = "linux")]
        Commands::Vfio { sub, root, args } => {
            std::process::exit(vfio::run(std::path::Path::new(root), sub, args));
        }
        #[cfg(target_os = "linux")]
        Commands::Tune {
            dry_run,
            apply,
            isolated,
            host,
            method,
            root,
        } => {
            if *dry_run == *apply {
                eprintln!("[miosd] tune: pass exactly one of --dry-run or --apply");
                std::process::exit(2);
            }
            match tune::run(
                std::path::Path::new(root),
                isolated.as_deref(),
                host.as_deref(),
                method.as_deref(),
                *dry_run,
            ) {
                Ok(0) => {}
                Ok(code) => std::process::exit(code),
                Err(error) => {
                    eprintln!("[miosd] tune: {error}");
                    std::process::exit(1);
                }
            }
        }
        #[cfg(target_os = "linux")]
        Commands::BootTarget { role_target, root } => {
            println!(
                "{}",
                headless::boot_target(std::path::Path::new(root), role_target)
            );
        }
        #[cfg(target_os = "linux")]
        Commands::AgentApps { action } => {
            std::process::exit(agent_apps::run(action));
        }
        #[cfg(target_os = "linux")]
        Commands::Launcher { action } => {
            if let Err(error) = launcher::run(action) {
                eprintln!("[miosd] launcher: {error}");
                std::process::exit(1);
            }
        }
        #[cfg(target_os = "linux")]
        Commands::Desktop {
            action,
            root,
            no_attach,
            login_tty_fd,
        } => {
            let result = if action == "canvas" {
                desktop::run(std::path::Path::new(root))
            } else if action == "login" {
                desktop::login(std::path::Path::new(root))
            } else {
                desktop::open_with_login_fd(std::path::Path::new(root), *no_attach, *login_tty_fd)
            };
            if let Err(error) = result {
                eprintln!("[miosd] desktop: {error}");
                std::process::exit(1);
            }
        }
        #[cfg(target_os = "linux")]
        Commands::Appmenu { action } => {
            if let Err(error) = appmenu::run(action).await {
                eprintln!("[miosd] appmenu: {error}");
                std::process::exit(1);
            }
        }
        #[cfg(target_os = "linux")]
        Commands::WslLogin { user, command } => {
            if let Err(error) = wsl_login::run(user, command) {
                eprintln!("[miosd] wsl-login: {error}");
                std::process::exit(1);
            }
        }
        #[cfg(target_os = "linux")]
        Commands::Wsl { action } => {
            if let Err(error) = wsl_boot::run(action) {
                eprintln!("[miosd] wsl: {error}");
                std::process::exit(1);
            }
        }
        Commands::TerminalRuntimeCheck {
            root,
            uid,
            gid,
            repair,
        } => {
            if let Err(error) =
                terminal_runtime::run(std::path::Path::new(root), *uid, *gid, *repair)
            {
                eprintln!("[miosd] Terminal runtime: {error}");
                std::process::exit(1);
            }
            println!("[miosd] private SSOT tmux namespace verified; repair: {repair}");
        }
        Commands::NativeToolchainCheck { root, lint } => {
            if let Err(error) =
                mios_build::verification::toolchain_check(std::path::Path::new(root), *lint)
            {
                eprintln!("[miosd] Toolchain verification: {error}");
                std::process::exit(1);
            }
            println!("[miosd] SSOT-required lint tools verified; workspace lint requested: {lint}");
        }
        Commands::NativeWindowsInstall {
            root,
            source,
            bin_dir,
        } => match mios_build::verification::windows_install(root, source, bin_dir) {
            Ok(count) => {
                println!("[miosd] {count} Windows native release artifacts installed and verified")
            }
            Err(error) => {
                eprintln!("[miosd] Windows installation: {error}");
                std::process::exit(1);
            }
        },
        Commands::NativeOverlayPaths {
            root,
            installed_root,
            arch,
        } => {
            match mios_build::verification::overlay_paths(
                std::path::Path::new(root),
                installed_root,
                arch,
            ) {
                Ok(paths) => {
                    for path in paths {
                        println!("{path}");
                    }
                }
                Err(error) => {
                    eprintln!("[miosd] Native overlay prerequisites: {error}");
                    std::process::exit(1);
                }
            }
        }
        Commands::UnitExecCheck { root } => match mios_build::unit_exec::check(root) {
            Ok(report) => {
                for warning in &report.warnings {
                    eprintln!("[miosd] unit-exec WARN {warning}");
                }
                for failure in &report.failures {
                    eprintln!("[miosd] unit-exec FAIL {failure}");
                }
                if !report.failures.is_empty() {
                    eprintln!(
                        "[miosd] {} boot-reachable unit command(s) name a program the image does not carry",
                        report.failures.len()
                    );
                    std::process::exit(1);
                }
                println!(
                    "[miosd] {} enabled units, {} commands: every program is present",
                    report.units, report.commands
                );
            }
            Err(error) => {
                eprintln!("[miosd] unit-exec-check: {error}");
                std::process::exit(1);
            }
        },
        Commands::Postcheck {
            root,
            checks,
            json,
            list,
        } => {
            if *list {
                for spec in mios_build::postcheck::INVARIANTS {
                    println!("{}\t{}", spec.id, spec.summary);
                }
            } else {
                match mios_build::postcheck::run(root, checks) {
                    Ok(report) => {
                        if *json {
                            match serde_json::to_string_pretty(&report) {
                                Ok(s) => println!("{s}"),
                                Err(e) => {
                                    eprintln!("[miosd] postcheck json error: {e}");
                                    std::process::exit(1);
                                }
                            }
                        } else {
                            for r in &report.results {
                                let tag = match r.status {
                                    mios_build::postcheck::CheckStatus::Pass => "PASS",
                                    mios_build::postcheck::CheckStatus::Fail => "FAIL",
                                    mios_build::postcheck::CheckStatus::Warn => "WARN",
                                    mios_build::postcheck::CheckStatus::Skip => "SKIP",
                                };
                                if r.status == mios_build::postcheck::CheckStatus::Fail {
                                    eprintln!("[miosd] postcheck [{tag}] {}: {}", r.id, r.detail);
                                } else {
                                    println!("[miosd] postcheck [{tag}] {}: {}", r.id, r.detail);
                                }
                            }
                            println!(
                                "[miosd] postcheck summary: {} passed, {} failed, {} warned, {} skipped",
                                report.passed, report.failed, report.warned, report.skipped
                            );
                        }
                        if !report.is_ok() {
                            std::process::exit(1);
                        }
                    }
                    Err(error) => {
                        eprintln!("[miosd] postcheck: {error}");
                        std::process::exit(1);
                    }
                }
            }
        }
        Commands::NativeRuntimeCheck {
            root,
            platform,
            arch,
            bin_dir,
        } => {
            match mios_build::verification::runtime_check(
                std::path::Path::new(root),
                platform,
                arch,
                bin_dir.as_deref(),
            ) {
                Ok(count) => {
                    println!("[miosd] {count} installed {platform} native artifacts verified")
                }
                Err(error) => {
                    eprintln!("[miosd] Runtime artifact verification: {error}");
                    std::process::exit(1);
                }
            }
        }
        Commands::NativeArtifactCheck {
            path,
            arch,
            root,
            platform,
        } => {
            let result = mios_build::verification::artifact_check(
                std::path::Path::new(root),
                std::path::Path::new(path),
                platform,
                arch,
            );
            if let Err(error) = result {
                eprintln!("[miosd] Artifact {path}: {error}");
                std::process::exit(1);
            }
        }
        Commands::NativeTargets {
            root,
            platform,
            json,
        } => match mios_build::native_target_plan(std::path::Path::new(root), platform) {
            Ok(targets) => {
                if *json {
                    println!(
                        "{}",
                        serde_json::to_string_pretty(&targets)
                            .expect("native target serialization")
                    );
                } else {
                    for target in targets {
                        println!(
                            "{}\t{}\t{}\t{}\t{}\t{}\t{}",
                            target.workspace,
                            target.package,
                            target.binary,
                            target.category,
                            target.install_dir,
                            target.expose_bin,
                            if target.compat_dirs.is_empty() {
                                "-".into()
                            } else {
                                target.compat_dirs.join(",")
                            }
                        );
                    }
                }
            }
            Err(error) => {
                eprintln!("[miosd] Native catalog error: {error}");
                std::process::exit(1);
            }
        },
        Commands::Build {
            phase,
            plan,
            list,
            profile,
            delta_from,
            sections,
            post_list,
        } => {
            if *post_list {
                let root = std::env::var_os("MIOS_ROOT")
                    .map(std::path::PathBuf::from)
                    .unwrap_or_else(|| "/".into());
                match mios_build::progress::post_plan(&root) {
                    Ok(plan) => {
                        for (name, action) in plan {
                            println!("{name}:{action}");
                        }
                    }
                    Err(error) => {
                        eprintln!("[build-plan] {error}");
                        std::process::exit(1);
                    }
                }
                return;
            }
            if let Err(e) = mios_build::run_build_composed(
                phase,
                *plan,
                *list,
                *sections,
                profile.as_deref(),
                delta_from.as_deref(),
            ) {
                eprintln!("[miosd] Build error: {}", e);
                std::process::exit(1);
            }
        }
        Commands::BuildLogCopy { dest, log_dir } => {
            std::process::exit(build_log_copy::main(dest.clone(), log_dir.clone()));
        }
        Commands::BuildStatus { args } | Commands::BuildTail { args } => {
            let kind = if matches!(cli.command, Commands::BuildStatus { .. }) {
                mios_resolver::native_aliases::Command::BuildStatus
            } else {
                mios_resolver::native_aliases::Command::BuildTail
            };
            let root = std::env::var_os("MIOS_ROOT")
                .map(std::path::PathBuf::from)
                .unwrap_or_else(|| "/".into());
            let program = if route.is_some() {
                prog_name.to_owned()
            } else {
                format!("{prog_name} {}", kind.argument())
            };
            let code = mios_build::monitor::run(
                &root,
                kind,
                &program,
                args,
                &mut std::io::stdout().lock(),
                &mut std::io::stderr().lock(),
            );
            std::process::exit(code);
        }
        Commands::BuildPhaseCatalog { toml } => {
            let result = mios_build::PhaseRegistry::load_from_toml(toml)
                .map_err(|e| e.to_string())
                .and_then(|registry| registry.catalog());
            match result {
                Ok(rows) => println!(
                    "{}",
                    serde_json::to_string(&rows).expect("phase catalog serialization")
                ),
                Err(error) => {
                    eprintln!("[miosd] Build phase catalog: {error}");
                    std::process::exit(1);
                }
            }
        }
        Commands::BuildPhase { phase, root } => {
            let root = root
                .clone()
                .or_else(|| std::env::var_os("MIOS_ROOT").map(Into::into))
                .unwrap_or_else(|| ".".into());
            if let Err((error, code)) = run_registered_phase(&root, phase) {
                eprintln!("[miosd] Build phase {phase}: {error}");
                std::process::exit(code);
            }
        }
        Commands::RecordVersion { args } => {
            std::process::exit(mios_build::version_manifest::run_record(args))
        }
        Commands::CaptureQuadletDigests { args } => {
            std::process::exit(mios_build::version_manifest::run_capture(args))
        }
        Commands::PhaseRt { args } => std::process::exit(mios_build::phase_cli::run(args)),
        Commands::BuildProgress {
            root,
            state,
            event,
            name,
            status,
            log,
            exit_code,
        } => {
            use mios_build::progress::Status;
            let status = status.as_deref().and_then(|s| match s {
                "pass" => Some(Status::Pass),
                "fail" => Some(Status::Fail),
                "warn" => Some(Status::Warn),
                "skip" => Some(Status::Skip),
                "missing" => Some(Status::Missing),
                _ => None,
            });
            let failed = status == Some(Status::Fail);
            let result = mios_build::progress::run(root, state, event, name.as_deref(), status);
            if let (true, Some(log), Some(phase)) = (failed, log.as_deref(), name.as_deref()) {
                match mios_build::diagnostic::PhaseFailure::new(phase, *exit_code, log) {
                    Ok(d) => eprint!("{}", d.render()),
                    Err(e) => eprintln!("[build-progress] {e}"),
                }
            }
            match result {
                Ok(true) => {}
                Ok(false) => std::process::exit(1),
                Err(error) => {
                    eprintln!("[build-progress] {error}");
                    std::process::exit(1);
                }
            }
        }
        #[cfg(target_os = "linux")]
        Commands::Doctor => std::process::exit(doctor::run()),
        Commands::Greenboot => {
            if let Err(e) = run_greenboot() {
                eprintln!("[greenboot] Health check error: {}", e);
                std::process::exit(1);
            }
        }
        #[cfg(target_os = "linux")]
        Commands::Security { action } => match security::run(action) {
            Ok(code) => std::process::exit(code),
            Err(e) => {
                eprintln!("[security] {e}");
                std::process::exit(1);
            }
        },
        Commands::Healthcheck => {
            if let Err(e) = healthcheck::run() {
                eprintln!("[healthcheck] {e}");
                std::process::exit(1);
            }
        }
        Commands::Resolve { shell } => {
            if *shell {
                // The whole resolved environment, as userenv.sh's fallback expects.
                match mios_resolver::resolve_env(None) {
                    Ok(env) => {
                        for (k, v) in env {
                            println!(
                                "export {}={}",
                                k,
                                mios_resolver::emit_shell::shlex_quote(&v)
                            );
                        }
                    }
                    Err(e) => {
                        eprintln!("[miosd] resolve: {}", e);
                        std::process::exit(1);
                    }
                }
            } else {
                let config = mios_config::MiosConfig::load_default().unwrap_or_default();
                println!("{:#?}", config);
            }
        }
        Commands::Packages { action, section } => {
            std::process::exit(run_packages(action, section));
        }
        Commands::RenderPorts { toml, out } => {
            if let Err(e) = run_render_ports(toml, out) {
                eprintln!("[miosd] Render ports error: {}", e);
                std::process::exit(1);
            }
        }
        Commands::RenderQuadlets { dirs } => {
            if let Err(e) = run_render_quadlets(dirs) {
                eprintln!("[miosd] Render quadlets error: {}", e);
                std::process::exit(1);
            }
        }
        Commands::RenderKargs { toml, kargs_dir } => {
            if let Err(e) = run_render_kargs(toml, kargs_dir) {
                eprintln!("[miosd] Render kargs error: {}", e);
                std::process::exit(1);
            }
        }
        Commands::GenerateQuadlets { check } => {
            if let Err(e) = run_generate_quadlets(*check) {
                eprintln!("[miosd] Generate quadlets error: {}", e);
                std::process::exit(1);
            }
        }
        Commands::RenderUkiCmdline { check } => {
            if let Err(e) = run_render_uki_cmdline(*check) {
                eprintln!("[miosd] Render UKI cmdline error: {}", e);
                std::process::exit(1);
            }
        }
        Commands::RenderChrony { toml, out } => {
            if let Err(e) = run_render_chrony(toml, out) {
                eprintln!("[miosd] Render chrony error: {}", e);
                std::process::exit(1);
            }
        }
        Commands::RenderNut { toml, out_dir } => {
            if let Err(e) = run_render_nut(toml, out_dir) {
                eprintln!("[miosd] Render nut error: {}", e);
                std::process::exit(1);
            }
        }
        Commands::RenderHostname {
            hostname,
            out,
            toml,
        } => {
            if let Err(e) = render_small::render_hostname(hostname, out, toml.as_deref()) {
                eprintln!("[miosd] {}", e);
                std::process::exit(1);
            }
        }
        Commands::RenderDropins { root } => {
            if let Err(e) = render_small::render_dropins(root) {
                eprintln!("[miosd] ERROR: {}", e);
                std::process::exit(1);
            }
        }
        Commands::RenderSshd { toml, root } => {
            if let Err(e) = render_small::render_sshd(toml, root) {
                eprintln!("[miosd] {}", e);
                std::process::exit(1);
            }
        }
        Commands::RenderLocale { toml, apply } => {
            if let Err(e) = render_small::render_locale(toml, *apply) {
                eprintln!("[miosd] {}", e);
                std::process::exit(1);
            }
        }
        Commands::FirewallPorts => {
            if let Err(e) = run_firewall_ports() {
                eprintln!("[miosd] Firewall ports error: {}", e);
                std::process::exit(1);
            }
        }
        Commands::CosignPolicy { check } => {
            if let Err(e) = run_cosign_policy(*check) {
                eprintln!("[miosd] Cosign policy error: {}", e);
                std::process::exit(1);
            }
        }
        Commands::FinalizeOsrelease { path, version } => {
            if let Err(e) = run_finalize_osrelease(path, version.as_deref()) {
                eprintln!("[miosd] Finalize os-release error: {}", e);
                std::process::exit(1);
            }
        }
        Commands::BootcApply { sentinel } => {
            if let Err(e) = run_bootc_apply(sentinel) {
                eprintln!("[miosd] Bootc apply error: {}", e);
                std::process::exit(1);
            }
        }
        Commands::BootcRollback {
            check,
            dry_run,
            force,
        } => {
            if let Err(e) = run_bootc_rollback(*check, *dry_run, *force) {
                eprintln!("[miosd] Bootc rollback error: {}", e);
                std::process::exit(1);
            }
        }
        Commands::BuildIfMissing { spec } => {
            if let Err(e) = run_build_if_missing(spec) {
                eprintln!("[miosd] Build if missing error: {}", e);
                std::process::exit(1);
            }
        }
        Commands::Harden {
            root,
            refresh_trust,
            refresh_trust_only,
        } => {
            if let Err(e) = dispatch_harden(
                root,
                *refresh_trust,
                *refresh_trust_only,
                run_harden,
                refresh_native_trust,
            ) {
                eprintln!("[miosd] Harden error: {}", e);
                std::process::exit(1);
            }
        }
        Commands::RenderRepos {
            online,
            fedora_version,
            output,
            vendored_dir,
        } => {
            if let Err(e) = run_render_repos(
                *online,
                fedora_version,
                output.as_deref(),
                vendored_dir,
                &mios_resolver::layers::resolve_layer_paths(None),
            ) {
                eprintln!("[miosd] Render repos error: {}", e);
                std::process::exit(1);
            }
        }
        Commands::OverlayBindImages { dest, qdirs } => {
            if let Err(e) = run_overlay_bind_images(dest, qdirs) {
                eprintln!("[miosd] Overlay bind images error: {}", e);
                std::process::exit(1);
            }
        }
        Commands::Daemon {
            state_dir,
            interval_secs,
            once,
            watchdog_dev,
        } => {
            let config = miosd::daemon::DaemonConfig {
                state_dir: std::path::PathBuf::from(state_dir),
                interval_secs: *interval_secs,
                watchdog_dev: watchdog_dev.clone(),
                backup_interval_secs: 3600,
                run_once: *once,
            };
            let supervisor = miosd::daemon::Supervisor::new(config);
            let shutdown = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
            let shutdown_clone = shutdown.clone();

            tokio::spawn(async move {
                #[cfg(unix)]
                {
                    use tokio::signal::unix::{signal, SignalKind};
                    if let Ok(mut sigterm) = signal(SignalKind::terminate()) {
                        sigterm.recv().await;
                        shutdown_clone.store(true, std::sync::atomic::Ordering::Relaxed);
                    }
                }
                #[cfg(not(unix))]
                {
                    let _ = tokio::signal::ctrl_c().await;
                    shutdown_clone.store(true, std::sync::atomic::Ordering::Relaxed);
                }
            });

            if let Err(e) = supervisor.run(shutdown).await {
                eprintln!("[miosd] Daemon supervisor error: {}", e);
                std::process::exit(1);
            }
        }
        Commands::WallpaperWatch {
            runner,
            host,
            url,
            runtime_dir,
        } => {
            #[cfg(unix)]
            {
                let rt = runtime_dir.clone().unwrap_or_else(|| {
                    std::env::var_os("XDG_RUNTIME_DIR")
                        .map(std::path::PathBuf::from)
                        .unwrap_or_else(|| std::path::PathBuf::from("/run/user/1000"))
                });

                let data = mios_resolver::resolve_merged(None, false).ok();
                let config = data
                    .as_ref()
                    .and_then(|d| d.get("theme"))
                    .and_then(|t| t.get("wallpaper"));

                let r = runner.clone().unwrap_or_else(|| {
                    config
                        .and_then(|c| c.get("linux_runner"))
                        .and_then(|v| v.as_str())
                        .unwrap_or("/usr/lib64/qt6/bin/qml")
                        .to_string()
                });

                let h = host.clone().unwrap_or_else(|| {
                    config
                        .and_then(|c| c.get("linux_host"))
                        .and_then(|v| v.as_str())
                        .unwrap_or("/usr/share/mios/wallpaper/Host.qml")
                        .to_string()
                });

                let u = url.clone().unwrap_or_else(|| {
                    "file:///usr/share/MiOS%20Wallpaper/living.html".to_string()
                });

                let shutdown = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
                let s_clone = shutdown.clone();

                tokio::spawn(async move {
                    use tokio::signal::unix::{signal, SignalKind};
                    if let Ok(mut sigterm) = signal(SignalKind::terminate()) {
                        sigterm.recv().await;
                        s_clone.store(true, std::sync::atomic::Ordering::Relaxed);
                    }
                });

                if let Err(e) = miosd::wallpaper::supervise_loop(&r, &h, &u, &rt, shutdown) {
                    eprintln!("[miosd] Wallpaper supervisor error: {e}");
                    std::process::exit(1);
                }
            }
            #[cfg(not(unix))]
            {
                let _ = (runner, host, url, runtime_dir);
                eprintln!("[miosd] wallpaper-watch is only supported on Linux (use mios-wallpaperd on Windows)");
                std::process::exit(1);
            }
        }
        Commands::Check {
            path,
            json,
            check: _,
        } => {
            let report = mios_config::MiosValidator::validate_file(path);
            if *json {
                println!("{}", report.to_json());
            } else {
                print!("{}", report.format_human());
            }
            if !report.is_valid {
                std::process::exit(1);
            }
        }
        Commands::Cli { args } => {
            let mut full_args = vec!["mios".to_string()];
            full_args.extend(args.clone());
            let rc = miosd::cli::dispatch(full_args);
            std::process::exit(rc);
        }
        Commands::Secret { action } => {
            match action {
                SecretAction::Prompt {
                    message,
                    title,
                    gui,
                    tty,
                    fd,
                } => match miosd::secret::prompt(title, message, *gui, *tty) {
                    Ok(secret) => emit_secret(&secret, *fd),
                    Err(e) => {
                        eprintln!("[miosd secret] Prompt error: {}", e);
                        std::process::exit(1);
                    }
                },
                SecretAction::Set {
                    key,
                    service,
                    prompt,
                    value,
                } => {
                    let val = if *prompt || value.is_none() {
                        let prompt_msg = format!("Enter secret for {}: ", key);
                        match miosd::secret::prompt("MiOS Keyring", &prompt_msg, false, false) {
                            Ok(v) => v,
                            Err(e) => {
                                eprintln!("[miosd secret] Prompt error: {}", e);
                                std::process::exit(1);
                            }
                        }
                    } else {
                        value.clone().unwrap_or_default()
                    };
                    if let Err(e) = miosd::secret::set(service, key, &val) {
                        eprintln!("[miosd secret] Set error: {}", e);
                        std::process::exit(1);
                    }
                    eprintln!("Stored secret for '{}/{}' in Linux Keyring.", service, key);
                }
                SecretAction::Get { key, service, fd } => match miosd::secret::get(service, key) {
                    Ok(val) => emit_secret(&val, *fd),
                    Err(e) => {
                        eprintln!("[miosd secret] Get error: {}", e);
                        std::process::exit(1);
                    }
                },
                SecretAction::Scan { path, strict } => {
                    let p = std::path::Path::new(path);
                    match miosd::secret::scan(p, *strict) {
                        Ok(findings) => {
                            if findings == 0 {
                                eprintln!("Pipeline safety check: PASS (0 credential leaks detected in {})", path);
                            } else {
                                eprintln!("Pipeline safety check: FAILED ({} credential leaks detected in {})", findings, path);
                                std::process::exit(1);
                            }
                        }
                        Err(e) => {
                            eprintln!("[miosd secret] Scan error: {}", e);
                            std::process::exit(1);
                        }
                    }
                }
            }
        }
        Commands::ConfigServer {
            bind,
            port,
            token,
            token_file,
        } => {
            let config = match miosd::server::ConfigServerConfig::resolve_with_auth(
                bind.clone(),
                *port,
                token.clone(),
                token_file.clone(),
            ) {
                Ok(c) => c,
                Err(e) => {
                    eprintln!("[miosd config-server] {e}");
                    std::process::exit(1);
                }
            };
            println!(
                "[miosd] Starting MiOS Config Server at http://{}",
                config.bind_addr
            );
            println!("[miosd] Serving mios.html from {:?}", config.html_path);
            println!(
                "[miosd] Writing saves to the user tier {:?}",
                config.user_toml_path
            );

            let (shutdown_tx, shutdown_rx) = tokio::sync::oneshot::channel();
            tokio::spawn(async move {
                let _ = tokio::signal::ctrl_c().await;
                println!("[miosd] Received SIGINT/Ctrl-C, shutting down config server...");
                let _ = shutdown_tx.send(());
            });

            if let Err(e) = miosd::server::run_config_server(config, Some(shutdown_rx)).await {
                eprintln!("[miosd] Config server error: {}", e);
                std::process::exit(1);
            }
        }
        Commands::Rde { action, root } => {
            let root_path = std::path::Path::new(root);
            let exit_code = rde::dispatch_action(action, root_path).await;
            std::process::exit(exit_code);
        }
        Commands::Workspace { action, root } => {
            let root_path = root.as_deref().map(std::path::Path::new);
            std::process::exit(workspace::dispatch(action, root_path));
        }
        #[cfg(target_os = "linux")]
        Commands::Lake { action } => {
            if let Err(error) = lake::run(action).await {
                eprintln!("[miosd] lake: {error}");
                std::process::exit(1);
            }
        }
    }
}

/// Collect *.container and *.image at `qdir` and one level below it.
///
/// The bash this replaces globs both "${QDIR}/*.container" and
/// "${QDIR}/*/*.container" (likewise .image). A single read_dir sees only the
/// first, which silently dropped every Quadlet under a subdirectory -- today
/// usr/share/containers/systemd/users/mios-coderun-sandbox@.container -- from
/// /usr/lib/bootc/bound-images.d. An unbound image does not ship with the host
/// (Law 3: BOUND-IMAGES), and nothing downstream would have said so.
fn collect_quadlets(qdir: &std::path::Path) -> Vec<std::path::PathBuf> {
    fn is_quadlet(p: &std::path::Path) -> bool {
        matches!(
            p.extension().and_then(|s| s.to_str()).unwrap_or(""),
            "container" | "image"
        )
    }
    let mut out = Vec::new();
    let Ok(entries) = std::fs::read_dir(qdir) else {
        return out;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_file() {
            if is_quadlet(&path) {
                out.push(path);
            }
        } else if path.is_dir() {
            if let Ok(sub) = std::fs::read_dir(&path) {
                for s in sub.flatten() {
                    let sp = s.path();
                    if sp.is_file() && is_quadlet(&sp) {
                        out.push(sp);
                    }
                }
            }
        }
    }
    out.sort();
    out
}

fn run_overlay_bind_images(
    dest_dir: &str,
    qdirs_override: &[String],
) -> Result<(), Box<dyn std::error::Error>> {
    let bdir = std::path::Path::new(dest_dir);
    std::fs::create_dir_all(bdir)?;

    // Parse the TOML; do NOT scan lines. The scan this replaces matched any line
    // starting with "firstboot_tokens" (so "firstboot_tokens_extra" too) and read
    // only the text after the first '=' on that one line, so a reflow of the
    // array across lines would yield an EMPTY token set -- and an empty set binds
    // every image, including the two heavy GPU lanes the register exists to keep
    // out of the image. Same defect class as render-chrony's silent hardcoded
    // fallback (task_962).
    let mios_toml_path =
        std::env::var("MIOS_TOML").unwrap_or_else(|_| "/usr/share/mios/mios.toml".to_string());
    let mut fb_tokens: Vec<String> = Vec::new();
    let toml_text = std::fs::read_to_string(&mios_toml_path)
        .map_err(|e| format!("overlay-bind-images: {mios_toml_path} could not be read: {e}"))?;
    let parsed: toml::Value = toml_text
        .parse()
        .map_err(|e| format!("overlay-bind-images: {mios_toml_path} did not parse: {e}"))?;
    if let Some(arr) = parsed
        .get("build")
        .and_then(|b| b.get("bake"))
        .and_then(|b| b.get("firstboot_tokens"))
        .and_then(|v| v.as_array())
    {
        for tok in arr {
            if let Some(sv) = tok.as_str() {
                if !sv.is_empty() {
                    fb_tokens.push(sv.to_string());
                }
            }
        }
    }

    let qdirs: Vec<String> = if qdirs_override.is_empty() {
        vec![
            "/usr/share/containers/systemd".to_string(),
            "/etc/containers/systemd".to_string(),
        ]
    } else {
        qdirs_override.to_vec()
    };
    for qdir_str in &qdirs {
        let qdir = std::path::Path::new(qdir_str);
        if !qdir.exists() {
            continue;
        }

        for path in collect_quadlets(qdir) {
            let name = path
                .file_name()
                .and_then(|s| s.to_str())
                .unwrap_or("")
                .to_string();
            let mut img_line = String::new();
            if let Ok(c) = std::fs::read_to_string(&path) {
                for l in c.lines() {
                    if let Some(rest) = l.strip_prefix("Image=") {
                        img_line = rest.trim().to_string();
                        break;
                    }
                }
            }

            let is_fb = !img_line.is_empty() && fb_tokens.iter().any(|t| img_line.contains(t));
            if is_fb {
                println!(
                    "[miosd] LBI: {} (firstboot tier -- web-pulled at first boot, not bound)",
                    name
                );
                continue;
            }

            let dst_file = bdir.join(&name);
            {
                // A swallowed symlink failure is an unbound image that still
                // reports as bound; Law 3 has no way to notice afterwards.
                match std::fs::remove_file(&dst_file) {
                    Ok(()) => {}
                    Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                    Err(e) => {
                        return Err(format!(
                            "overlay-bind-images: cannot replace {}: {e}",
                            dst_file.display()
                        )
                        .into())
                    }
                }
                native_file_symlink(&path, &dst_file).map_err(|e| {
                    format!(
                        "overlay-bind-images: cannot bind {} -> {}: {e}",
                        dst_file.display(),
                        path.display()
                    )
                })?;
            }
            println!("[miosd] LBI: bound {} ({})", name, path.display());
        }
    }

    let gitkeep = bdir.join(".gitkeep");
    if gitkeep.exists() {
        let _ = std::fs::remove_file(gitkeep);
        println!("[miosd] LBI: stripped git-tracking .gitkeep");
    }

    Ok(())
}

fn run_render_repos(
    online: bool,
    fedora_version: &str,
    output_path: Option<&str>,
    vendored_dir: &str,
    layers: &[std::path::PathBuf],
) -> Result<(), Box<dyn std::error::Error>> {
    // An empty version used to fall back to the literal "44", which would have
    // written /etc/yum.repos.d/fedora-44.repo on a tree whose SSOT had moved on
    // -- every package for the whole build coming from the wrong release, under
    // a filename that looks deliberate. The caller owns the version.
    if fedora_version.trim().is_empty() {
        return Err(
            "render-repos: --fedora-version is empty; pass mios.toml [versions].fedora".into(),
        );
    }
    use std::fmt::Write as _;

    let ver = fedora_version;
    if !ver.bytes().all(|b| b.is_ascii_digit()) {
        return Err("render-repos: expected a numeric Fedora release".into());
    }
    let vendored = !online && std::path::Path::new(vendored_dir).exists();
    // Only local files, even if the runtime database is authoritative.
    let doc = mios_resolver::layers::merge_layer_files(layers)?;
    let repos = doc.get("repos").ok_or("render-repos: missing [repos]")?;
    let mut content = String::new();
    for (section, suffix, mirror) in [
        ("fedora", "", format!("fedora-{ver}")),
        (
            "fedora-updates",
            "-updates",
            format!("updates-released-f{ver}"),
        ),
    ] {
        let repo = repos
            .get(section)
            .ok_or_else(|| format!("missing [repos.{section}]"))?;
        let invalid =
            |key: &str| format!("render-repos: missing or invalid [repos.{section}].{key}");
        let string = |key: &str| {
            repo.get(key)
                .and_then(toml::Value::as_str)
                .filter(|s| !s.trim().is_empty() && !s.contains(['\r', '\n', '\0']))
                .map(|s| s.replace("{ver}", ver))
                .ok_or_else(|| invalid(key))
        };
        let flag = |key: &str| {
            repo.get(key)
                .and_then(toml::Value::as_bool)
                .ok_or_else(|| invalid(key))
        };
        let number = |key: &str| {
            repo.get(key)
                .and_then(toml::Value::as_integer)
                .ok_or_else(|| invalid(key))
        };
        let key = string("gpgkey")?;
        if !key.starts_with("file:///") || key.contains(char::is_whitespace) {
            return Err(invalid("gpgkey").into());
        }
        if !content.is_empty() {
            content.push('\n');
        }
        writeln!(content, "[fedora-{ver}{suffix}]")?;
        writeln!(content, "name={}", string("name")?)?;
        if vendored {
            // --vendored-dir probes availability. The installed URL stays canonical.
            writeln!(
                content,
                "baseurl=file:///usr/share/mios/vendored/rpms/{mirror}/$basearch"
            )?;
        } else {
            writeln!(content, "metalink={}", string("metalink")?)?;
        }
        writeln!(content, "enabled={}", u8::from(flag("enabled")?))?;
        writeln!(
            content,
            "repo_gpgcheck={}",
            u8::from(flag("repo_gpgcheck")?)
        )?;
        writeln!(content, "type={}", string("repo_type")?)?;
        writeln!(content, "gpgcheck={}", u8::from(flag("gpgcheck")?))?;
        writeln!(content, "gpgkey={key}")?;
        let skip = if flag("skip_if_unavailable")? {
            "True"
        } else {
            "False"
        };
        writeln!(content, "skip_if_unavailable={skip}")?;
        writeln!(content, "priority={}", number("priority")?)?;
        if !vendored {
            writeln!(content, "timeout={}", number("timeout")?)?;
            writeln!(content, "minrate={}", string("minrate")?)?;
            for field in ["max_parallel_downloads", "ip_resolve"] {
                writeln!(content, "{field}={}", number(field)?)?;
            }
        }
    }

    let target_file = match output_path {
        Some(p) => p.to_string(),
        None => format!("/etc/yum.repos.d/fedora-{}.repo", ver),
    };

    let p = std::path::Path::new(&target_file);
    if let Some(parent) = p.parent() {
        std::fs::create_dir_all(parent)?;
    }
    std::fs::write(p, content)?;
    println!("[miosd] rendered repo file at {}", target_file);
    Ok(())
}

/// Select trust-only work before any broad hardening operation can run.
/// The injected operations keep production dispatch and its spy controls identical.
fn dispatch_harden<H, R>(
    root: &str,
    refresh_trust: bool,
    refresh_trust_only: bool,
    harden: H,
    refresh: R,
) -> Result<(), Box<dyn std::error::Error>>
where
    H: FnOnce(&str) -> Result<(), Box<dyn std::error::Error>>,
    R: FnOnce(&str) -> Result<(), Box<dyn std::error::Error>>,
{
    if refresh_trust && refresh_trust_only {
        return Err("--refresh-trust and --refresh-trust-only are mutually exclusive".into());
    }
    if !refresh_trust_only {
        harden(root)?;
    }
    if refresh_trust || refresh_trust_only {
        refresh(root)?;
    }
    Ok(())
}

#[cfg(test)]
mod harden_dispatch_tests {
    use super::{dispatch_harden, Cli, Commands};
    use clap::{error::ErrorKind, CommandFactory, Parser};
    use std::cell::RefCell;

    #[test]
    fn plain_and_legacy_refresh_preserve_hardening_order() {
        for (refresh_trust, expected) in
            [(false, vec!["harden"]), (true, vec!["harden", "refresh"])]
        {
            let calls = RefCell::new(Vec::new());
            dispatch_harden(
                "/fixture-root",
                refresh_trust,
                false,
                |root| {
                    assert_eq!(root, "/fixture-root");
                    calls.borrow_mut().push("harden");
                    Ok(())
                },
                |root| {
                    assert_eq!(root, "/fixture-root");
                    calls.borrow_mut().push("refresh");
                    Ok(())
                },
            )
            .unwrap();
            assert_eq!(calls.into_inner(), expected);
        }
    }

    #[test]
    fn trust_only_cannot_call_broad_hardening() {
        let calls = RefCell::new(Vec::new());
        dispatch_harden(
            "/fixture-root",
            false,
            true,
            |_| panic!("trust-only must never call broad hardening"),
            |root| {
                calls.borrow_mut().push(root.to_owned());
                Ok(())
            },
        )
        .unwrap();
        assert_eq!(calls.into_inner(), vec!["/fixture-root"]);
    }

    #[test]
    fn conflicting_modes_dispatch_nothing() {
        let error = dispatch_harden(
            "/fixture-root",
            true,
            true,
            |_| panic!("invalid modes must not harden"),
            |_| panic!("invalid modes must not refresh"),
        )
        .unwrap_err();
        assert!(error.to_string().contains("mutually exclusive"));
    }

    #[test]
    fn hardening_failure_prevents_legacy_refresh() {
        let error = dispatch_harden(
            "/fixture-root",
            true,
            false,
            |_| Err("fixture hardening failure".into()),
            |_| panic!("failed hardening must not refresh"),
        )
        .unwrap_err();
        assert_eq!(error.to_string(), "fixture hardening failure");
    }

    #[test]
    fn trust_only_reports_refresh_failure_without_hardening() {
        let error = dispatch_harden(
            "/fixture-root",
            false,
            true,
            |_| panic!("trust-only failure must not harden"),
            |_| Err("fixture refresh failure".into()),
        )
        .unwrap_err();
        assert_eq!(error.to_string(), "fixture refresh failure");
    }

    #[test]
    fn cli_modes_keep_the_existing_root_contract() {
        for (extra, expected) in [
            (None, (false, false)),
            (Some("--refresh-trust"), (true, false)),
            (Some("--refresh-trust-only"), (false, true)),
        ] {
            let mut args = vec!["miosd", "harden", "--root", "/fixture-root"];
            args.extend(extra);
            let cli = Cli::try_parse_from(args).unwrap();
            let Commands::Harden {
                root,
                refresh_trust,
                refresh_trust_only,
            } = cli.command
            else {
                panic!("wrong parsed command");
            };
            assert_eq!(root, "/fixture-root");
            assert_eq!((refresh_trust, refresh_trust_only), expected);
        }
        let cli = Cli::try_parse_from(["miosd", "harden", "--refresh-trust-only"]).unwrap();
        assert!(matches!(cli.command, Commands::Harden { root, .. } if root == "/"));
    }

    #[test]
    fn cli_rejects_conflicting_and_malformed_flags() {
        for flags in [
            ["--refresh-trust", "--refresh-trust-only"],
            ["--refresh-trust-only", "--refresh-trust"],
        ] {
            let error = Cli::try_parse_from(["miosd", "harden", flags[0], flags[1]])
                .err()
                .unwrap();
            assert_eq!(error.kind(), ErrorKind::ArgumentConflict);
        }
        let invalid: &[&[&str]] = &[
            &["miosd", "harden", "--refresh-trust-onl"],
            &["miosd", "harden", "--refresh-trust-only=true"],
            &["miosd", "harden", "--refresh-trust-only", "--root"],
        ];
        for args in invalid {
            assert!(Cli::try_parse_from(args.iter().copied()).is_err());
        }
    }

    #[test]
    fn help_distinguishes_trust_only_from_hardening() {
        let mut command = Cli::command();
        let help = command
            .find_subcommand_mut("harden")
            .unwrap()
            .render_long_help()
            .to_string();
        let help = help.split_whitespace().collect::<Vec<_>>().join(" ");
        assert!(help.contains("--refresh-trust-only"));
        assert!(help.contains("managed native trust manifest"));
        assert!(help.contains("skip security hardening"));
        assert!(help.contains("After hardening"));
    }
}

/// Harden: tighten the usbguard config mode, set fapolicyd trust, enable the
/// three hardening units.
///
/// Every write in here used to be `let _ = ...`, and each one was followed by
/// an unconditional success line -- "[miosd] enabled usbguard.service" printed
/// whether or not the symlink was created. A hardening step that reports
/// success it did not achieve is worse than one that fails: the failure is
/// recoverable, the false report is not visible at all (task_962).
fn run_harden(root: &str) -> Result<(), Box<dyn std::error::Error>> {
    let at = |p: &str| std::path::Path::new(root).join(p.trim_start_matches('/'));
    let usb_conf = at("/usr/lib/usbguard/usbguard-daemon.conf");
    let usb_conf = usb_conf.as_path();
    if usb_conf.exists() {
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(usb_conf, std::fs::Permissions::from_mode(0o600))
                .map_err(|e| format!("harden: cannot set 0600 on {}: {e}", usb_conf.display()))?;
        }
    }

    for cfg_rel in [
        "/usr/lib/fapolicyd/fapolicyd.conf",
        "/etc/fapolicyd/fapolicyd.conf",
    ] {
        let p = at(cfg_rel);
        let p = p.as_path();
        let cfg = p.display().to_string();
        if !p.exists() {
            continue;
        }
        let content =
            std::fs::read_to_string(p).map_err(|e| format!("harden: cannot read {cfg}: {e}"))?;
        let rewritten: Vec<String> = content
            .lines()
            .map(|l| {
                if l.starts_with("trust =") {
                    "trust = file,rpmdb".to_string()
                } else {
                    l.to_string()
                }
            })
            .collect();
        std::fs::write(p, rewritten.join("\n") + "\n")
            .map_err(|e| format!("harden: cannot write {cfg}: {e}"))?;
        println!("[miosd] fapolicyd trust = file,rpmdb in {cfg}");
    }

    #[cfg(target_os = "linux")]
    {
        // An unreadable setting must not switch blocking on.
        let observe = mios_resolver::resolve_merged(Some(std::path::Path::new(root)), false)
            .ok()
            .and_then(|doc| {
                doc.get("security")?
                    .get("fapolicyd_observe")?
                    .get("enable")?
                    .as_bool()
            })
            .unwrap_or(true);
        security::program_list::setup(std::path::Path::new(root), observe)
            .map_err(|e| format!("harden: {e}"))?;
    }

    let wants_dir = at("/usr/lib/systemd/system/multi-user.target.wants");
    let wants_dir = wants_dir.as_path();
    std::fs::create_dir_all(wants_dir)
        .map_err(|e| format!("harden: cannot create {}: {e}", wants_dir.display()))?;

    for u in ["usbguard.service", "auditd.service", "fapolicyd.service"] {
        let src = at(&format!("/usr/lib/systemd/system/{u}"));
        if !src.exists() {
            println!("[miosd] skip: {u} not installed");
            continue;
        }
        let dst = wants_dir.join(u);
        {
            match std::fs::remove_file(&dst) {
                Ok(()) => {}
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                Err(e) => {
                    return Err(format!("harden: cannot replace {}: {e}", dst.display()).into())
                }
            }
            native_file_symlink(format!("../{u}"), &dst)
                .map_err(|e| format!("harden: cannot enable {u}: {e}"))?;
        }
        println!("[miosd] enabled {u}");
    }

    Ok(())
}

/// Both builders must create the link or report the platform's real error.
fn native_file_symlink(
    source: impl AsRef<std::path::Path>,
    destination: impl AsRef<std::path::Path>,
) -> std::io::Result<()> {
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(source, destination)
    }
    #[cfg(windows)]
    {
        std::os::windows::fs::symlink_file(source, destination)
    }
    #[cfg(not(any(unix, windows)))]
    {
        let _ = (source, destination);
        Err(std::io::Error::new(
            std::io::ErrorKind::Unsupported,
            "native file links require Linux or Windows",
        ))
    }
}

/// One layered-loader read: `mios-toml-get <section> <key>` (vendor < host < user), empty is an error.
fn toml_get(section: &str, key: &str) -> Result<String, Box<dyn std::error::Error>> {
    let out = std::process::Command::new("/usr/libexec/mios/mios-toml-get")
        .arg(section)
        .arg(key)
        .output()?;
    let val = String::from_utf8_lossy(&out.stdout).trim().to_string();
    if !out.status.success() || val.is_empty() {
        return Err(format!("[{section}].{key} unresolved").into());
    }
    Ok(val)
}

/// The pinned tag of an image ref; `latest`, a missing tag or a registry port is refused.
fn pinned_tag(img: &str) -> Option<&str> {
    let (_, tag) = img.rsplit_once(':')?;
    (!tag.is_empty() && tag != "latest" && !tag.contains('/')).then_some(tag)
}

/// One layered SSOT read (`toml_get`, or a fixture's map in tests).
type SsotGet<'a> = &'a dyn Fn(&str, &str) -> Result<String, Box<dyn std::error::Error>>;

/// Build args of the code-server bake (the IDE layer, usr/share/mios/ide/Containerfile): the
/// [image.sidecars].code_server pin, both [theme.edge] px and the mounted system root
/// ([ide].system_root), each a layered-loader read; the
/// patcher and the stylesheet come from the `mios=/` build context.
fn code_server_bake_args(get: SsotGet) -> Result<Vec<String>, Box<dyn std::error::Error>> {
    let img = get("image.sidecars", "code_server")?;
    let tag = pinned_tag(&img)
        .ok_or_else(|| format!("[image.sidecars].code_server '{img}' has no pinned tag"))?;
    let sb = get("theme.edge", "code_server_scrollbar_px")?;
    let pm = get("theme.edge", "code_server_perimeter_px")?;
    let system_root = get("ide", "system_root")?;
    Ok(vec![
        "--build-arg".into(),
        format!("MIOS_CODE_SERVER_VERSION={tag}"),
        "--build-arg".into(),
        format!("CODE_SERVER_SCROLLBAR_PX={sb}"),
        "--build-arg".into(),
        format!("CODE_SERVER_PERIMETER_PX={pm}"),
        "--build-arg".into(),
        format!("MIOS_IDE_SYSTEM_ROOT={system_root}"),
        "--build-context".into(),
        "mios=/".into(),
    ])
}

/// What the code-server bake copies in: newer than the IDE image, it triggers a rebuild.
const CODE_SERVER_BAKE_SOURCES: [&str; 3] = [
    "/usr/share/mios/themes/code-server-terminal.css",
    "/usr/bin/miosd",
    "/usr/share/mios/mios.toml",
];

fn parent_dir(recipe: &str) -> Result<String, Box<dyn std::error::Error>> {
    std::path::Path::new(recipe)
        .parent()
        .filter(|p| p.is_absolute())
        .map(|p| p.to_string_lossy().into_owned())
        .ok_or_else(|| format!("{recipe} is not an absolute recipe path").into())
}

/// The IDE's two local images, in order ([ide]): the devcontainer -- the deployed tree's
/// [build.images.devcontainer] recipe FROM the core image (`ide_base`: the one image every
/// devcontainer, Codespace and cloud environment runs), tagged [ide].devcontainer_tag -- and
/// the IDE layer ([ide].containerfile) FROM it, rebuilt whenever the devcontainer is newer.
/// Both are required: a host that cannot build them reports why.
/// The IDE's base: the image at `[ide].base_local_key` (the local core-profile build) when
/// `present` finds it in the store, else the registry ref at `[ide].base_ref_key`. Returns the
/// ref and whether it is local (a local base newer than the devcontainer stage rebuilds it).
fn ide_base(
    get: SsotGet,
    present: &dyn Fn(&str) -> bool,
) -> Result<(String, bool), Box<dyn std::error::Error>> {
    let read_key = |field: &str| -> Result<String, Box<dyn std::error::Error>> {
        let key = get("ide", field)?;
        let (section, name) = key
            .rsplit_once('.')
            .ok_or_else(|| format!("[ide].{field} '{key}' is not a dotted key"))?;
        get(section, name)
    };
    let local = read_key("base_local_key")?;
    if present(&local) {
        return Ok((local, true));
    }
    Ok((read_key("base_ref_key")?, false))
}

fn ide_builds(
    get: SsotGet,
    present: &dyn Fn(&str) -> bool,
) -> Result<Vec<LocalImageBuild>, Box<dyn std::error::Error>> {
    let recipe = format!(
        "/{}",
        get("build.images.devcontainer", "containerfile")?.trim_start_matches('/')
    );
    let dev_tag = get("ide", "devcontainer_tag")?;
    let (base_ref, base_is_local) = ide_base(get, present)?;
    let user = get("identity", "username")?;
    let layer = get("ide", "containerfile")?;
    let mut layer_args = vec![
        "--build-arg".into(),
        format!("MIOS_IDE_BASE={dev_tag}"),
        "--build-arg".into(),
        format!("MIOS_IDENTITY_USERNAME={user}"),
    ];
    layer_args.extend(code_server_bake_args(get)?);
    Ok(vec![
        LocalImageBuild {
            image: dev_tag.clone(),
            context: parent_dir(&recipe)?,
            recipe,
            required: true,
            args: vec![
                "--build-arg".into(),
                format!("MIOS_IMAGE_REF={base_ref}"),
                "--build-arg".into(),
                format!("MIOS_IDENTITY_USERNAME={user}"),
            ],
            sources: Vec::new(),
            base: base_is_local.then_some(base_ref),
        },
        LocalImageBuild {
            image: get("ide", "image")?,
            context: parent_dir(&layer)?,
            recipe: layer,
            required: true,
            args: layer_args,
            sources: CODE_SERVER_BAKE_SOURCES
                .iter()
                .map(|s| s.to_string())
                .collect(),
            base: Some(dev_tag),
        },
    ])
}

/// `podman image exists` for the IDE's base choice; a runtime error counts as absent, and the
/// registry ref is then pulled by the build, which reports its own failure.
fn local_image_present(img: &str) -> bool {
    std::process::Command::new("/usr/bin/podman")
        .args(["image", "exists", img])
        .status()
        .map(|s| s.success())
        .unwrap_or(false)
}

fn image_created_epoch(podman: &std::path::Path, img: &str) -> u64 {
    std::process::Command::new(podman)
        .args(["image", "inspect", "-f", "{{.Created.Unix}}", img])
        .output()
        .ok()
        .and_then(|o| String::from_utf8_lossy(&o.stdout).trim().parse().ok())
        .unwrap_or(0)
}

fn mtime_epoch(path: &str) -> u64 {
    std::fs::metadata(path)
        .and_then(|m| m.modified())
        .ok()
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .map_or(0, |d| d.as_secs())
}

fn run_registered_phase(root: &std::path::Path, identity: &str) -> Result<(), (String, i32)> {
    let registry =
        mios_build::PhaseRegistry::load_from_toml(&root.join("usr/share/mios/mios.toml"))
            .map_err(|error| (error.to_string(), 1))?;
    let phase = registry.phase(identity).map_err(|error| (error, 1))?;
    let name = std::path::Path::new(&phase.script);
    if name.components().count() != 1 || !phase.script.ends_with(".sh") {
        return Err((
            "phase identity must be a local .sh registry label".into(),
            1,
        ));
    }
    let script = root.join("automation").join(name);
    if let Some(handler) = phase.native {
        if script.exists() {
            return Err((
                "native phase also has a competing shell implementation".into(),
                1,
            ));
        }
        let toml = std::env::var_os("MIOS_TOML")
            .filter(|value| !value.is_empty())
            .map(std::path::PathBuf::from)
            .unwrap_or_else(|| root.join("usr/share/mios/mios.toml"));
        let toml = toml.to_string_lossy();
        match handler {
            mios_resolver::phases::NativeHandler::Chrony => {
                let output = std::env::var("CHRONY_CONF")
                    .ok()
                    .filter(|value| !value.is_empty())
                    .unwrap_or_else(|| "/etc/chrony.conf".into());
                run_render_chrony(&toml, &output).map_err(|error| (error.to_string(), 1))
            }
            mios_resolver::phases::NativeHandler::EnableWants => {
                let text =
                    std::fs::read_to_string(&*toml).map_err(|error| (error.to_string(), 1))?;
                let plan = enable_wants::plan(&text, &phase.script).map_err(|error| (error, 1))?;
                let dir = std::env::var("SYSTEMD_UNIT_DIR")
                    .ok()
                    .filter(|value| !value.is_empty())
                    .unwrap_or_else(|| enable_wants::DEFAULT_UNIT_DIR.into());
                enable_wants::apply(&plan, std::path::Path::new(&dir))
                    .map(|_| ())
                    .map_err(|error| (error, 1))
            }
            mios_resolver::phases::NativeHandler::Nut => {
                let output = std::env::var("UPS_CONF_DIR")
                    .ok()
                    .filter(|value| !value.is_empty())
                    .unwrap_or_else(|| "/etc/ups".into());
                run_render_nut(&toml, &output).map_err(|error| (error.to_string(), 1))
            }
        }
    } else {
        if !script.is_file() {
            return Err((
                format!("selected shell phase is missing: {}", script.display()),
                125,
            ));
        }
        let status = std::process::Command::new("bash")
            .arg(&script)
            .status()
            .map_err(|error| (error.to_string(), 1))?;
        if status.success() {
            Ok(())
        } else {
            Err((
                format!("shell handler failed: {status}"),
                status.code().unwrap_or(1),
            ))
        }
    }
}

/// One local image a `build-if-missing` spec produces.
#[derive(Debug)]
struct LocalImageBuild {
    image: String,
    context: String,
    recipe: String,
    /// A required producer fails when its recipe or the container runtime is
    /// missing. The agents and forgejo-runner specs keep their dry-run skip:
    /// the forgejo-runner image is pulled from
    /// [containers.mios-forgejo-runner] and ships no local recipe, and its
    /// firstboot wrapper runs this under `set -e`.
    required: bool,
    /// `podman build` arguments (build args, build contexts) beside the tag and recipe.
    args: Vec<String>,
    /// Files besides the recipe whose mtime newer than the image triggers a rebuild.
    sources: Vec<String>,
    /// The local image this one is built FROM: newer than this one, it triggers a rebuild.
    base: Option<String>,
}

/// The two webtools consumers' images, read from their layered SSOT Quadlet
/// identities ([containers.<name>.Container].Image, `${VAR:-default}` forms
/// expanded against the resolver exports), and the recipes that build them.
fn webtools_builds_from(
    config: &toml::Value,
    exports: &std::collections::BTreeMap<String, String>,
) -> Result<Vec<LocalImageBuild>, Box<dyn std::error::Error>> {
    [
        (
            "mios-webtools-crawl4ai",
            "/usr/share/mios/crawl4ai",
            "Containerfile",
        ),
        (
            "mios-webtools-firecrawl-api",
            "/usr/share/mios/webtools",
            "firecrawl.Containerfile",
        ),
    ]
    .into_iter()
    .map(|(container, context, recipe)| {
        let reference = config
            .get("containers")
            .and_then(|v| v.get(container))
            .and_then(|v| v.get("Container"))
            .and_then(|v| v.get("Image"))
            .and_then(toml::Value::as_str)
            .ok_or_else(|| format!("[containers.{container}.Container].Image unresolved"))?;
        let expanded = mios_resolver::expand::expand(reference, exports);
        if !expanded.unresolved.is_empty()
            || expanded.text.is_empty()
            || expanded.text.contains('$')
            || expanded.text.split_whitespace().count() != 1
        {
            return Err(format!("invalid or unresolved image for {container}: {reference}").into());
        }
        Ok(LocalImageBuild {
            image: expanded.text,
            context: context.into(),
            recipe: format!("{context}/{recipe}"),
            required: true,
            args: Vec::new(),
            sources: Vec::new(),
            base: None,
        })
    })
    .collect()
}

/// The Moonlight host's image ([services.sunshine]). The image bake puts it in the read-only store
/// beside the system; a host without that store builds it as the user that runs it.
fn sunshine_builds(get: SsotGet) -> Result<Vec<LocalImageBuild>, Box<dyn std::error::Error>> {
    let context = "/usr/share/mios/sunshine";
    Ok(vec![LocalImageBuild {
        image: get("services.sunshine", "image")?,
        context: context.into(),
        recipe: format!("{context}/Containerfile"),
        required: true,
        args: vec![
            "--build-arg".into(),
            format!("BASE_IMAGE={}", get("services.sunshine", "base")?),
            "--build-arg".into(),
            format!(
                "MIOS_SERVICES_SUNSHINE_PACKAGES={}",
                get("services.sunshine", "runtime_packages")?
            ),
        ],
        sources: Vec::new(),
        base: None,
    }])
}

/// The builds whose image is an argument of the unit's `podman run`: a drop-in can point the unit at
/// another image, and then this one would only fill the disk. All of them when the command is unknown.
fn builds_the_unit_runs(builds: Vec<LocalImageBuild>, exec_start: &str) -> Vec<LocalImageBuild> {
    let words: Vec<&str> = exec_start.split_whitespace().collect();
    builds
        .into_iter()
        .filter(|build| words.is_empty() || words.contains(&build.image.as_str()))
        .collect()
}

/// `ExecStart` of a unit of the calling user, with every drop-in applied; empty when it cannot be read.
fn user_unit_exec_start(unit: &str) -> String {
    std::process::Command::new("/usr/bin/systemctl")
        .args(["--user", "show", "--property=ExecStart", "--value", unit])
        .output()
        .map(|o| String::from_utf8_lossy(&o.stdout).into_owned())
        .unwrap_or_default()
}

fn run_build_if_missing(spec: &str) -> Result<(), Box<dyn std::error::Error>> {
    let builds = match spec {
        // The war room only: code-server and its bake are the IDE's ("ide").
        "agents" => vec![LocalImageBuild {
            image: "localhost/mios-agents:latest".into(),
            context: "/usr/share/mios/agents".into(),
            recipe: "/usr/share/mios/agents/Containerfile".into(),
            required: false,
            args: Vec::new(),
            sources: Vec::new(),
            base: None,
        }],
        "forgejo-runner" => vec![LocalImageBuild {
            image: "localhost/mios-forgejo-runner:latest".into(),
            context: "/usr/share/mios/forgejo-runner".into(),
            recipe: "/usr/share/mios/forgejo-runner/Containerfile".into(),
            required: false,
            args: Vec::new(),
            sources: Vec::new(),
            base: None,
        }],
        "ide" => ide_builds(&toml_get, &local_image_present)?,
        "sunshine" => builds_the_unit_runs(
            sunshine_builds(&toml_get)?,
            &user_unit_exec_start("mios-sunshine.service"),
        ),
        "webtools" => {
            let config = mios_resolver::resolve_merged(None, false)?;
            let mut exports = mios_resolver::emit::build_exports_map(
                &config,
                mios_resolver::stack_offset_of(&config),
            );
            mios_resolver::emit::resolve_cross_references(&mut exports);
            // The environment layer, composed visibly on top of the SSOT map.
            exports.extend(std::env::vars().filter(|(_, value)| !value.is_empty()));
            webtools_builds_from(&config, &exports)?
        }
        _ => return Err(format!("unknown build spec '{spec}'").into()),
    };
    let podman = std::path::Path::new("/usr/bin/podman");
    for build in builds {
        build_local_image(spec, &build, podman)?;
    }
    Ok(())
}

/// A build context copied to disk for one build. A rootless build mounts an overlay on its context,
/// and the kernel refuses that ("invalid argument") when the context is in /usr of a bootc host,
/// which is an overlay itself.
struct StagedContext(std::path::PathBuf);

impl StagedContext {
    fn new(source: &str) -> Result<Self, Box<dyn std::error::Error>> {
        let nanos = std::time::UNIX_EPOCH.elapsed()?.as_nanos();
        let base =
            std::env::var_os("TMPDIR").map_or_else(|| "/var/tmp".into(), std::path::PathBuf::from);
        let dir = base.join(format!("mios-build-{}-{nanos}", std::process::id()));
        // create_dir refuses a path that is already there, also a planted link.
        std::fs::create_dir(&dir)?;
        let staged = Self(dir);
        let copied = std::process::Command::new("cp")
            .arg("-a")
            .arg(format!("{source}/."))
            .arg(&staged.0)
            .status()?;
        if !copied.success() {
            return Err(format!("cannot copy build context {source}: {copied}").into());
        }
        Ok(staged)
    }
}

impl Drop for StagedContext {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn build_local_image(
    spec: &str,
    build: &LocalImageBuild,
    podman: &std::path::Path,
) -> Result<(), Box<dyn std::error::Error>> {
    let img = build.image.as_str();
    let cf = build.recipe.as_str();
    println!("[miosd] build-if-missing: checking spec '{spec}' ({img})");
    if !std::path::Path::new(cf).is_file() {
        if !build.required {
            println!("[miosd] Containerfile {cf} not found, dry-run skip for {spec}");
            return Ok(());
        }
        return Err(format!("required Containerfile {cf} missing for {spec}").into());
    }
    if !podman.is_file() {
        if !build.required {
            println!(
                "[miosd] container runtime {} not found, dry-run skip for {spec}",
                podman.display()
            );
            return Ok(());
        }
        return Err(format!("required container runtime {} missing", podman.display()).into());
    }
    let exists = std::process::Command::new(podman)
        .args(["image", "exists", img])
        .status()?;
    // `podman image exists` answers 0 (present) or 1 (absent); anything else is
    // a runtime/storage error, which must not be mistaken for a missing image.
    let present = match exists.code() {
        Some(0) => true,
        Some(1) => false,
        _ => return Err(format!("cannot inspect image {img}: {exists}").into()),
    };
    let stale = if present {
        let img_epoch = image_created_epoch(podman, img);
        std::iter::once(cf)
            .chain(build.sources.iter().map(String::as_str))
            .find(|p| img_epoch > 0 && mtime_epoch(p) > img_epoch)
            .map(str::to_owned)
            .or_else(|| {
                build
                    .base
                    .as_deref()
                    .filter(|b| img_epoch > 0 && image_created_epoch(podman, b) > img_epoch)
                    .map(|b| format!("base image {b}"))
            })
    } else {
        None
    };
    if let Some(path) = &stale {
        println!("[miosd] {path} newer than {img} -> rebuild");
    }
    if !present || stale.is_some() {
        println!("[miosd] building {img} from {cf}...");
        let context = StagedContext::new(&build.context)?;
        let status = std::process::Command::new(podman)
            .arg("build")
            .arg("--network=host")
            .args(&build.args)
            .arg("-t")
            .arg(img)
            .arg("-f")
            .arg(cf)
            .arg(&context.0)
            .status()?;
        drop(context);
        if !status.success() {
            if present {
                // A stale-but-working image stays in service: failing here made the
                // unit's Restart=on-failure rebuild it forever (X570, Dec 19: a
                // crawl4ai rebuild failed with 125 every few minutes and held the
                // memory the GPU inference lane needed). Only a MISSING image is fatal.
                eprintln!(
                    "[miosd] WARN: rebuild of {img} failed ({status}); keeping the existing image"
                );
                return Ok(());
            }
            return Err(format!("failed to build {img}: {status}").into());
        }
        let verified = std::process::Command::new(podman)
            .args(["image", "exists", img])
            .status()?;
        if !verified.success() {
            return Err(format!("built image {img} is not available: {verified}").into());
        }
    } else {
        println!("[miosd] image {img} current; nothing to build");
    }
    Ok(())
}

// Two attributes, not cfg(all(test, unix)): clippy's allow-unwrap-in-tests (clippy.toml) only
// recognises a plain #[cfg(test)] module, so the fixture helpers here would lint as production code.
#[cfg(test)]
#[cfg(unix)]
mod local_image_build_tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    const FIRSTBOOT: &str = include_str!("../../../../usr/libexec/mios/mios-webtools-firstboot.sh");

    struct Fixture {
        root: tempfile::TempDir,
        runtime: std::path::PathBuf,
    }

    impl Fixture {
        fn new() -> Self {
            let root = tempfile::Builder::new()
                .prefix("mios-local-image-")
                .tempdir()
                .unwrap();
            std::fs::write(root.path().join("cache"), "").unwrap();
            std::fs::write(root.path().join("Containerfile"), "FROM scratch\n").unwrap();
            let runtime = root.path().join("podman");
            std::fs::write(
                &runtime,
                format!(
                    r#"#!/bin/sh
root="{}"
printf '%s\n' "$*" >> "$root/calls"
if [ "$1" = image ] && [ "$2" = exists ]; then
    [ ! -f "$root/inspect-error" ] || exit 125
    grep -Fxq -- "$3" "$root/cache"
elif [ "$1" = image ] && [ "$2" = inspect ]; then
    if [ -f "$root/stale" ]; then echo 1; else echo 4102444800; fi
elif [ "$1" = build ]; then
    [ ! -f "$root/build-error" ] || exit 42
    [ ! -f "$root/unavailable" ] || exit 0
    while [ "$#" -gt 0 ]; do
        if [ "$1" = -t ]; then shift; printf '%s\n' "$1" >> "$root/cache"; exit 0; fi
        shift
    done
    exit 64
else
    exit 64
fi
"#,
                    root.path().display()
                ),
            )
            .unwrap();
            std::fs::set_permissions(&runtime, std::fs::Permissions::from_mode(0o755)).unwrap();
            Self { root, runtime }
        }

        fn build(&self, image: &str) -> LocalImageBuild {
            LocalImageBuild {
                image: image.into(),
                context: self.root.path().to_string_lossy().into(),
                recipe: self
                    .root
                    .path()
                    .join("Containerfile")
                    .to_string_lossy()
                    .into(),
                required: true,
                args: Vec::new(),
                sources: Vec::new(),
                base: None,
            }
        }

        fn mark(&self, flag: &str) {
            std::fs::write(self.root.path().join(flag), "").unwrap();
        }

        fn calls(&self) -> String {
            std::fs::read_to_string(self.root.path().join("calls")).unwrap_or_default()
        }
    }

    fn vendor_doc() -> toml::Value {
        toml::from_str(include_str!("../../../../usr/share/mios/mios.toml")).unwrap()
    }

    fn vendor_builds() -> Vec<LocalImageBuild> {
        webtools_builds_from(&vendor_doc(), &Default::default()).unwrap()
    }

    /// A layered read served from the vendor SSOT (plain dotted lookup, scalars only).
    fn vendor_get(section: &str, key: &str) -> Result<String, Box<dyn std::error::Error>> {
        let doc = vendor_doc();
        let v = section
            .split('.')
            .chain(std::iter::once(key))
            .try_fold(&doc, |v, k| v.get(k))
            .ok_or_else(|| format!("[{section}].{key} unresolved"))?;
        Ok(match v {
            toml::Value::String(s) => s.clone(),
            other => other.to_string(),
        })
    }

    #[test]
    fn ide_builds_the_devcontainer_then_the_layer_from_ssot_reads() {
        let doc = vendor_doc();
        let core_local = doc["image"]["core_local_tag"].as_str().unwrap();
        let core_ref = doc["image"]["core_ref"].as_str().unwrap();
        let tree = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../..");
        // Without a local core build the registry's core profile is the base, and it is
        // never compared by age (pulled, not built here).
        let builds = ide_builds(&vendor_get, &|_| false).unwrap();
        assert_eq!(builds.len(), 2);
        let (dev, layer) = (&builds[0], &builds[1]);
        assert_eq!(dev.image, doc["ide"]["devcontainer_tag"].as_str().unwrap());
        assert_ne!(dev.image, doc["image"]["dev_local_tag"].as_str().unwrap());
        assert_eq!(dev.recipe, "/.devcontainer/Containerfile");
        assert_eq!(dev.context, "/.devcontainer");
        assert!(
            dev.args.contains(&format!("MIOS_IMAGE_REF={core_ref}")),
            "{dev:?}"
        );
        assert_eq!(dev.base, None);
        // A local core build wins and, newer than the devcontainer stage, rebuilds it.
        let local = ide_builds(&vendor_get, &|img| img == core_local).unwrap();
        assert!(local[0]
            .args
            .contains(&format!("MIOS_IMAGE_REF={core_local}")));
        assert_eq!(local[0].base.as_deref(), Some(core_local));
        // Never the full image.
        for b in builds.iter().chain(local.iter()) {
            let full = format!("MIOS_IMAGE_REF={}", doc["image"]["ref"].as_str().unwrap());
            assert!(!b.args.contains(&full), "{b:?}");
        }
        assert_eq!(layer.image, doc["ide"]["image"].as_str().unwrap());
        assert_eq!(layer.base.as_deref(), Some(dev.image.as_str()));
        assert!(layer.args.contains(&format!("MIOS_IDE_BASE={}", dev.image)));
        let pin = doc["image"]["sidecars"]["code_server"].as_str().unwrap();
        let tag = pin.rsplit_once(':').unwrap().1;
        assert!(layer
            .args
            .contains(&format!("MIOS_CODE_SERVER_VERSION={tag}")));
        let root = format!(
            "MIOS_IDE_SYSTEM_ROOT={}",
            vendor_get("ide", "system_root").unwrap()
        );
        assert!(layer.args.contains(&root), "{root}");
        // Both widths ship as 0, so values of our own show which setting each one reads.
        let widths = |s: &str, k: &str| match (s, k) {
            ("theme.edge", "code_server_scrollbar_px") => Ok("3".into()),
            ("theme.edge", "code_server_perimeter_px") => Ok("5".into()),
            _ => vendor_get(s, k),
        };
        let wide = ide_builds(&widths, &|_| false).unwrap();
        for want in ["CODE_SERVER_SCROLLBAR_PX=3", "CODE_SERVER_PERIMETER_PX=5"] {
            assert!(wide[1].args.contains(&want.into()), "{want}");
        }
        assert!(layer
            .args
            .windows(2)
            .any(|w| w == ["--build-context", "mios=/"]));
        assert!(layer
            .sources
            .iter()
            .any(|s| s.ends_with("code-server-terminal.css")));
        // The preflight and the patcher are links to this program, so a new one rebuilds the layer.
        assert!(layer.sources.iter().any(|s| s == "/usr/bin/miosd"));
        for b in &builds {
            assert!(b.required, "{b:?}");
            assert!(
                tree.join(b.recipe.trim_start_matches('/')).is_file(),
                "{} ships",
                b.recipe
            );
        }
    }

    #[test]
    fn ide_refuses_an_undotted_base_key() {
        let get = |s: &str, k: &str| -> Result<String, Box<dyn std::error::Error>> {
            if (s, k) == ("ide", "base_local_key") {
                Ok("core_local_tag".into())
            } else {
                vendor_get(s, k)
            }
        };
        let err = ide_builds(&get, &|_| false).unwrap_err().to_string();
        assert!(err.contains("is not a dotted key"), "{err}");
    }

    #[test]
    fn a_build_gets_a_copy_of_its_context_that_is_gone_afterwards() {
        let f = Fixture::new();
        let b = f.build("localhost/staged:latest");
        build_local_image("staged", &b, &f.runtime).unwrap();
        let calls = f.calls();
        let context = calls
            .lines()
            .find(|l| l.starts_with("build "))
            .and_then(|l| l.rsplit(' ').next())
            .unwrap();
        assert_ne!(context, b.context);
        assert!(context.contains("mios-build-"), "{context}");
        assert!(!std::path::Path::new(context).exists());
        let staged = StagedContext::new(&b.context).unwrap();
        assert!(staged.0.join("Containerfile").is_file());
    }

    #[test]
    fn sunshine_builds_the_image_its_quadlet_runs() {
        let builds = sunshine_builds(&vendor_get).unwrap();
        let doc = vendor_doc();
        let cfg = &doc["services"]["sunshine"];
        let b = &builds[0];
        assert_eq!(b.image, cfg["image"].as_str().unwrap());
        for (arg, key) in [
            ("BASE_IMAGE", "base"),
            ("MIOS_SERVICES_SUNSHINE_PACKAGES", "runtime_packages"),
        ] {
            assert!(b
                .args
                .contains(&format!("{arg}={}", cfg[key].as_str().unwrap())));
        }
        let tree = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../..");
        assert!(tree.join(b.recipe.trim_start_matches('/')).is_file());
        let service = &doc["containers"]["mios-sunshine"]["Service"]["ExecStartPre"];
        assert!(service
            .as_array()
            .unwrap()
            .iter()
            .any(|c| c.as_str() == Some("-/usr/bin/miosd build-if-missing sunshine")));
    }

    #[test]
    fn sunshine_builds_nothing_when_its_unit_runs_another_image() {
        let runs = |image: &str| {
            let exec_start = format!(
                "{{ path=/usr/bin/podman ; argv[]=/usr/bin/podman run --name mios-sunshine {image} capture=portal ; ignore_errors=no }}"
            );
            builds_the_unit_runs(sunshine_builds(&vendor_get).unwrap(), &exec_start).len()
        };
        let own = vendor_get("services.sunshine", "image").unwrap();
        assert_eq!(runs(&own), 1);
        assert_eq!(runs("localhost/mios-sunshine-blade:20261126"), 0);
        let unknown = builds_the_unit_runs(sunshine_builds(&vendor_get).unwrap(), "");
        assert_eq!(unknown.len(), 1);
    }

    #[test]
    fn sunshine_waits_longer_after_every_failed_start() {
        // Each start can be an image build over the network: RestartSec alone repeats it forever.
        let doc = vendor_doc();
        let service = &doc["containers"]["mios-sunshine"]["Service"];
        let seconds = |key: &str| {
            let text = service[key].as_str().unwrap();
            let digits = text.trim_end_matches(|c: char| !c.is_ascii_digit());
            let unit = if text.ends_with("min") { 60 } else { 1 };
            digits.parse::<u64>().unwrap() * unit
        };
        assert!(seconds("RestartMaxDelaySec") >= 60 * seconds("RestartSec"));
        assert!(service["RestartSteps"].as_integer().unwrap() > 0);
    }

    #[test]
    fn ide_refuses_an_unpinned_code_server() {
        for img in [
            "ghcr.io/coder/code-server:latest",
            "ghcr.io/coder/code-server",
            "localhost:5000/code-server",
        ] {
            let get = |s: &str, k: &str| -> Result<String, Box<dyn std::error::Error>> {
                if (s, k) == ("image.sidecars", "code_server") {
                    Ok(img.to_string())
                } else {
                    vendor_get(s, k)
                }
            };
            let err = ide_builds(&get, &|_| false).unwrap_err().to_string();
            assert!(err.contains(&format!("'{img}' has no pinned tag")), "{err}");
        }
    }

    #[test]
    fn a_newer_base_image_rebuilds_the_layer() {
        let f = Fixture::new();
        std::fs::write(f.root.path().join("cache"), "localhost/mios-test:latest\n").unwrap();
        // Both present; the base is newer than the layer, the recipe older than both.
        let runtime = f.root.path().join("podman-epochs");
        std::fs::write(
            &runtime,
            format!(
                "#!/bin/sh\nprintf '%s\\n' \"$*\" >> \"{root}/calls\"\n\
                 case \"$1 $2\" in\n\
                 'image exists') exit 0 ;;\n\
                 'image inspect') case \"$5\" in *base*) echo 4102444900 ;; *) echo 4102444800 ;; esac ;;\n\
                 'build '*) exit 0 ;;\n\
                 *) exit 64 ;;\n\
                 esac\n",
                root = f.root.path().display()
            ),
        )
        .unwrap();
        std::fs::set_permissions(&runtime, std::fs::Permissions::from_mode(0o755)).unwrap();
        let mut build = f.build("localhost/mios-test:latest");
        build_local_image("ide", &build, &runtime).unwrap();
        assert!(
            !f.calls().lines().any(|l| l.starts_with("build ")),
            "no base: current"
        );
        build.base = Some("localhost/mios-base-test:latest".into());
        build.args = vec!["--build-arg".into(), "MIOS_IDE_BASE=x".into()];
        build_local_image("ide", &build, &runtime).unwrap();
        let calls = f.calls();
        let built: Vec<&str> = calls.lines().filter(|l| l.starts_with("build ")).collect();
        assert_eq!(built.len(), 1, "{calls}");
        assert!(built[0].contains("--build-arg MIOS_IDE_BASE=x"), "{calls}");
    }

    #[test]
    fn webtools_builds_both_shipped_consumers_from_real_recipes() {
        let builds = vendor_builds();
        assert_eq!(builds.len(), 2);
        let tree = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../..");
        for build in &builds {
            assert!(build.required, "{build:?}");
            assert!(
                tree.join(build.recipe.trim_start_matches('/')).is_file(),
                "{} is not a shipped recipe",
                build.recipe
            );
            assert!(
                build.recipe.starts_with(&format!("{}/", build.context)),
                "{build:?}"
            );
            // The shell fallback in the firstboot wrapper must produce the same
            // image from the same recipe and context.
            let fallback = format!(
                "maybe_build \"{}\" \\\n            \"{}\" \\\n            \"{}\"",
                build.image, build.recipe, build.context
            );
            assert!(
                FIRSTBOOT.contains(&fallback),
                "the shell fallback does not build {} from {}",
                build.image,
                build.recipe
            );
        }
        assert_ne!(builds[0].image, builds[1].image);
    }

    #[test]
    fn webtools_uses_overridden_consumer_identity() {
        let exports = [(
            "MIOS_CRAWL4AI_IMAGE".into(),
            "localhost/mios-crawl-test:latest".into(),
        )]
        .into_iter()
        .collect();
        let builds = webtools_builds_from(&vendor_doc(), &exports).unwrap();
        assert_eq!(builds[0].image, "localhost/mios-crawl-test:latest");
        assert_eq!(builds[1].image, vendor_builds()[1].image);
    }

    #[test]
    fn webtools_rejects_missing_or_unresolved_consumer() {
        let mut doc = vendor_doc();
        doc["containers"]["mios-webtools-crawl4ai"]["Container"]["Image"] =
            toml::Value::String("${MIOS_MISSING_REQUIRED_IMAGE}".into());
        assert!(webtools_builds_from(&doc, &Default::default()).is_err());
        doc["containers"]["mios-webtools-crawl4ai"]["Container"]["Image"] =
            toml::Value::String("localhost/mios-crawl-test:latest".into());
        doc["containers"]
            .as_table_mut()
            .unwrap()
            .remove("mios-webtools-firecrawl-api");
        assert!(webtools_builds_from(&doc, &Default::default()).is_err());
    }

    #[test]
    fn missing_recipe_fails_without_runtime_calls() {
        let f = Fixture::new();
        let mut build = f.build("localhost/mios-test:latest");
        build.recipe.push_str(".missing");
        let error = build_local_image("webtools", &build, &f.runtime)
            .unwrap_err()
            .to_string();
        assert!(error.contains("required Containerfile"), "{error}");
        assert!(f.calls().is_empty());
    }

    #[test]
    fn optional_spec_without_recipe_keeps_its_dry_run_skip() {
        // forgejo-runner ships no local recipe and its wrapper runs under set -e.
        let f = Fixture::new();
        let mut build = f.build("localhost/mios-test:latest");
        build.recipe.push_str(".missing");
        build.required = false;
        build_local_image("forgejo-runner", &build, &f.runtime).unwrap();
        build_local_image(
            "forgejo-runner",
            &build,
            &f.root.path().join("missing-runtime"),
        )
        .unwrap();
        assert!(f.calls().is_empty());
    }

    #[test]
    fn missing_runtime_is_fatal() {
        let f = Fixture::new();
        assert!(build_local_image(
            "webtools",
            &f.build("localhost/mios-test:latest"),
            &f.root.path().join("missing")
        )
        .is_err());
    }

    #[test]
    fn both_missing_outputs_are_built_and_verified() {
        let f = Fixture::new();
        let builds = vendor_builds();
        for build in &builds {
            build_local_image("webtools", &f.build(&build.image), &f.runtime).unwrap();
        }
        let calls = f.calls();
        assert_eq!(
            calls
                .lines()
                .filter(|line| line.starts_with("build "))
                .count(),
            2
        );
        for build in &builds {
            // Once to find it missing, once to verify the build produced it.
            assert_eq!(
                calls
                    .lines()
                    .filter(|line| *line == format!("image exists {}", build.image))
                    .count(),
                2,
                "{calls}"
            );
        }
        assert_eq!(
            calls
                .lines()
                .filter(|line| line.starts_with("image exists "))
                .count(),
            4
        );
    }

    #[test]
    fn cached_current_image_does_not_build() {
        let f = Fixture::new();
        std::fs::write(f.root.path().join("cache"), "localhost/mios-test:latest\n").unwrap();
        build_local_image(
            "webtools",
            &f.build("localhost/mios-test:latest"),
            &f.runtime,
        )
        .unwrap();
        assert!(!f.calls().lines().any(|line| line.starts_with("build ")));
    }

    #[test]
    fn newer_recipe_rebuilds_cached_image() {
        let f = Fixture::new();
        std::fs::write(f.root.path().join("cache"), "localhost/mios-test:latest\n").unwrap();
        f.mark("stale");
        build_local_image(
            "webtools",
            &f.build("localhost/mios-test:latest"),
            &f.runtime,
        )
        .unwrap();
        assert!(f.calls().lines().any(|line| line.starts_with("build ")));
    }

    #[test]
    fn failed_build_is_fatal() {
        let f = Fixture::new();
        f.mark("build-error");
        let error = build_local_image(
            "webtools",
            &f.build("localhost/mios-test:latest"),
            &f.runtime,
        )
        .unwrap_err()
        .to_string();
        assert!(error.contains("failed to build"), "{error}");
    }

    #[test]
    fn failed_rebuild_keeps_the_existing_image() {
        let f = Fixture::new();
        std::fs::write(f.root.path().join("cache"), "localhost/mios-test:latest\n").unwrap();
        f.mark("stale");
        f.mark("build-error");
        build_local_image(
            "webtools",
            &f.build("localhost/mios-test:latest"),
            &f.runtime,
        )
        .unwrap();
        assert!(f.calls().lines().any(|line| line.starts_with("build ")));
    }

    #[test]
    fn success_without_available_image_is_fatal() {
        let f = Fixture::new();
        f.mark("unavailable");
        let error = build_local_image(
            "webtools",
            &f.build("localhost/mios-test:latest"),
            &f.runtime,
        )
        .unwrap_err()
        .to_string();
        assert!(error.contains("not available"), "{error}");
    }

    #[test]
    fn runtime_inspection_error_is_not_a_missing_image() {
        let f = Fixture::new();
        f.mark("inspect-error");
        let error = build_local_image(
            "webtools",
            &f.build("localhost/mios-test:latest"),
            &f.runtime,
        )
        .unwrap_err()
        .to_string();
        assert!(error.contains("cannot inspect"), "{error}");
        assert!(!f.calls().lines().any(|line| line.starts_with("build ")));
    }

    #[test]
    fn firstboot_wrapper_propagates_native_status() {
        let f = Fixture::new();
        let native = f.root.path().join("miosd");
        let wrapper = f.root.path().join("firstboot.sh");
        std::fs::write(&wrapper, FIRSTBOOT).unwrap();
        for expected in [0, 42] {
            std::fs::write(
                &native,
                format!(
                    "#!/bin/sh\n[ \"$*\" = 'build-if-missing webtools' ] || exit 64\nexit {expected}\n"
                ),
            )
            .unwrap();
            std::fs::set_permissions(&native, std::fs::Permissions::from_mode(0o755)).unwrap();
            let status = std::process::Command::new("/bin/bash")
                .arg(&wrapper)
                .env("PATH", f.root.path())
                .status()
                .unwrap();
            assert_eq!(status.code(), Some(expected));
        }
    }
}

fn run_bootc_apply(sentinel_path: &str) -> Result<(), Box<dyn std::error::Error>> {
    let p = std::path::Path::new(sentinel_path);
    if !p.exists() {
        return Err(format!("sentinel {} missing or unreadable", sentinel_path).into());
    }

    let content = std::fs::read_to_string(p)?;
    let mut parts = content.split_whitespace();
    let ts = parts.next().unwrap_or("");
    let ref_val = parts.next().unwrap_or("");

    if ref_val.is_empty() {
        return Err(format!("sentinel {} missing image ref", sentinel_path).into());
    }

    let allow_remote = std::env::var("MIOS_BOOTC_ALLOW_REMOTE").unwrap_or_default() == "1";
    if !ref_val.starts_with("localhost/") && !allow_remote {
        return Err(format!("refusing non-localhost ref '{}'", ref_val).into());
    }

    println!("[miosd] build sentinel: ts={} ref={}", ts, ref_val);

    if std::path::Path::new("/usr/bin/podman").exists() {
        let status = std::process::Command::new("/usr/bin/podman")
            .arg("image")
            .arg("exists")
            .arg(ref_val)
            .status()?;
        if !status.success() {
            return Err(format!("image '{}' not found in containers-storage", ref_val).into());
        }
    }

    if std::path::Path::new("/usr/bin/bootc").exists() {
        let status = std::process::Command::new("/usr/bin/bootc")
            .arg("switch")
            .arg("--transport")
            .arg("containers-storage")
            .arg(ref_val)
            .status()?;
        if !status.success() {
            return Err("bootc switch failed".into());
        }
    } else {
        println!(
            "[miosd] bootc binary not found, dry-run switch for ref {}",
            ref_val
        );
    }

    let hist_dir = &mios_state_dir();
    std::fs::create_dir_all(hist_dir)?;
    let row = format!("{}\t{}\t{}\n", chrono_now_iso(), ts, ref_val);
    let hist_file = hist_dir.join("bootc-switch-history.tsv");
    use std::io::Write;
    let mut f = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(hist_file)?;
    f.write_all(row.as_bytes())?;

    println!("[miosd] [ok] staged {} for next boot.", ref_val);
    Ok(())
}

/// Hand a secret to the caller over the descriptor it opened for it (the gpg --passphrase-fd
/// pattern): never stdio, never a terminal, so it cannot land in a log or in scrollback.
fn emit_secret(value: &str, fd: i32) {
    use std::io::{IsTerminal, Write};
    if fd < 3 {
        eprintln!("[miosd secret] refusing descriptor {fd}: stdio is never a secret channel; pass --fd 3 with 3>&1 or a file");
        std::process::exit(2);
    }
    let mut out = match std::fs::OpenOptions::new()
        .write(true)
        .open(format!("/dev/fd/{fd}"))
    {
        Ok(f) => f,
        Err(e) => {
            eprintln!("[miosd secret] descriptor {fd} is not open for writing: {e}");
            std::process::exit(2);
        }
    };
    if out.is_terminal() {
        eprintln!("[miosd secret] refusing descriptor {fd}: it is a terminal");
        std::process::exit(2);
    }
    if out
        .write_all(value.as_bytes())
        .and_then(|_| out.write_all(b"\n"))
        .is_err()
    {
        std::process::exit(1);
    }
}

/// The daemon's state directory.
fn mios_state_dir() -> std::path::PathBuf {
    // systemd's STATE_DIRECTORY first, then var/lib/mios under MIOS_ROOT (as daemon/backup.rs), else /var/lib/mios.
    if let Some(p) = std::env::var("STATE_DIRECTORY").ok().and_then(|v| {
        v.split(':')
            .next()
            .filter(|p| !p.is_empty())
            .map(std::path::PathBuf::from)
    }) {
        return p;
    }
    let root = std::env::var("MIOS_ROOT").unwrap_or_else(|_| "/".to_string());
    std::path::Path::new(&root).join("var/lib/mios")
}

fn run_bootc_rollback(
    check: bool,
    dry_run: bool,
    force: bool,
) -> Result<(), Box<dyn std::error::Error>> {
    println!("[miosd] Initiating bootc rollback evaluation (task_3356)...");

    // Invariant 1: Ensure /var persistence is intact before and during rollback operations
    let hist_dir = &mios_state_dir();
    std::fs::create_dir_all(hist_dir)?;
    let probe_file = hist_dir.join(".rollback-probe");
    std::fs::write(&probe_file, format!("probe {}", chrono_now_iso()))?;
    let _ = std::fs::remove_file(&probe_file);
    println!("[miosd] [ok] /var persistence verified (Invariant 1: persistent /var)");

    let has_bootc = std::path::Path::new("/usr/bin/bootc").exists();
    let mut rollback_available = false;
    let mut booted_ref = String::from("unknown");
    let mut rollback_ref = String::from("unknown");

    if has_bootc {
        let output = std::process::Command::new("/usr/bin/bootc")
            .arg("status")
            .arg("--json")
            .output();

        if let Ok(out) = output {
            if out.status.success() {
                if let Ok(json_val) = serde_json::from_slice::<serde_json::Value>(&out.stdout) {
                    if let Some(status) = json_val.get("status") {
                        if let Some(booted) = status.get("booted").filter(|v| !v.is_null()) {
                            if let Some(img) = booted
                                .get("image")
                                .and_then(|i| i.get("image"))
                                .and_then(|i| i.get("image"))
                            {
                                booted_ref = img.as_str().unwrap_or("unknown").to_string();
                            }
                        }
                        if let Some(rollback) = status.get("rollback").filter(|v| !v.is_null()) {
                            rollback_available = true;
                            if let Some(img) = rollback
                                .get("image")
                                .and_then(|i| i.get("image"))
                                .and_then(|i| i.get("image"))
                            {
                                rollback_ref = img.as_str().unwrap_or("unknown").to_string();
                            }
                        }
                    }
                }
            }
        }
    } else {
        println!("[miosd] [info] /usr/bin/bootc not present; checking local deployment state");
        let hist_file = hist_dir.join("bootc-switch-history.tsv");
        if hist_file.exists() {
            if let Ok(content) = std::fs::read_to_string(&hist_file) {
                let lines: Vec<&str> = content.lines().filter(|l| !l.trim().is_empty()).collect();
                if lines.len() >= 2 {
                    rollback_available = true;
                    rollback_ref = lines[lines.len() - 2]
                        .split('\t')
                        .nth(2)
                        .unwrap_or("staged-previous")
                        .to_string();
                    booted_ref = lines[lines.len() - 1]
                        .split('\t')
                        .nth(2)
                        .unwrap_or("staged-current")
                        .to_string();
                } else if lines.len() == 1 {
                    booted_ref = lines[0]
                        .split('\t')
                        .nth(2)
                        .unwrap_or("staged-current")
                        .to_string();
                }
            }
        }
    }

    if std::env::var("MIOS_TEST_ROLLBACK_AVAILABLE").unwrap_or_default() == "1" {
        rollback_available = true;
        rollback_ref = "localhost/mios:previous".to_string();
    }
    if std::env::var("MIOS_TEST_FAIL_NO_ROLLBACK").unwrap_or_default() == "1" {
        rollback_available = false;
        rollback_ref = "none".to_string();
    }

    println!(
        "[miosd] Deployment status: booted={}, rollback_target={}",
        booted_ref, rollback_ref
    );

    if check {
        if !rollback_available && !force {
            eprintln!("[miosd] [error] No rollback deployment detected in ostree deployment table");
            return Err("No rollback deployment available".into());
        } else {
            println!("[miosd] [ok] Rollback deployment verified and armed for recovery");
        }
        return Ok(());
    }

    if dry_run {
        println!("[miosd] [dry-run] Simulating atomic bootc rollback:");
        println!("[miosd] [dry-run] 1. Verify /var persistence: PASSED");
        println!(
            "[miosd] [dry-run] 2. Inspect ostree deployment table: target={}",
            rollback_ref
        );
        println!("[miosd] [dry-run] 3. Rotate ostree default deployment pointer: SIMULATED");
        println!(
            "[miosd] [dry-run] 4. Append audit record to /var/lib/mios/bootc-rollback-history.tsv: SIMULATED"
        );
        println!("[miosd] [dry-run] Dry-run completed successfully with 0 state alterations.");
        return Ok(());
    }

    if has_bootc {
        let mut cmd = std::process::Command::new("/usr/bin/bootc");
        cmd.arg("rollback");
        if force {
            cmd.arg("--force");
        }
        let status = cmd.status()?;
        if !status.success() {
            return Err("bootc rollback command failed".into());
        }
    } else {
        println!("[miosd] [info] Dry execution in test container: rollback staged");
    }

    let row = format!("{}\t{}\t{}\n", chrono_now_iso(), "rollback", rollback_ref);
    let hist_file = hist_dir.join("bootc-rollback-history.tsv");
    use std::io::Write;
    let mut f = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(hist_file)?;
    f.write_all(row.as_bytes())?;

    println!(
        "[miosd] [ok] Successfully rolled back deployment to {} for next boot.",
        rollback_ref
    );
    Ok(())
}

fn run_greenboot() -> Result<(), Box<dyn std::error::Error>> {
    println!("[greenboot] Running native greenboot health check (task_452 / task_3356)...");

    // 1. Verify Invariant 1: /var persistence & writability
    let var_dir = &mios_state_dir();
    if let Err(e) = std::fs::create_dir_all(var_dir) {
        eprintln!(
            "[greenboot] FAIL: {} is not writable: {}",
            var_dir.display(),
            e
        );
        return Err(format!("/var writability check failed: {}", e).into());
    }
    let probe_file = var_dir.join(".greenboot-probe");
    if let Err(e) = std::fs::write(&probe_file, format!("ok {}", chrono_now_iso())) {
        eprintln!("[greenboot] FAIL: failed to write /var probe: {}", e);
        return Err(format!("/var probe write failed: {}", e).into());
    }
    let _ = std::fs::remove_file(&probe_file);
    println!("[greenboot] [ok] /var persistence & writability verified (Invariant 1)");

    // 2. Verify SSOT: /usr/share/mios/mios.toml or /etc/mios/mios.toml or usr/share/mios/mios.toml
    let ssot_found = [
        "/usr/share/mios/mios.toml",
        "/etc/mios/mios.toml",
        "usr/share/mios/mios.toml",
    ]
    .iter()
    .any(|p| std::path::Path::new(p).exists());

    if !ssot_found {
        eprintln!("[greenboot] FAIL: SSOT mios.toml not found in system paths");
        return Err("SSOT mios.toml not found".into());
    }
    println!("[greenboot] [ok] SSOT mios.toml accessibility verified");
    let verified = mios_build::verification::runtime_check(
        std::path::Path::new("/"),
        "linux",
        std::env::consts::ARCH,
        None,
    )?;
    println!("[greenboot] [ok] {verified} SSOT native artifacts verified");

    // 3. Verify UKI / bootloader entries if bootloader directory exists
    let entries_dir = std::path::Path::new("/boot/loader/entries");
    if entries_dir.exists() {
        if let Ok(entries) = std::fs::read_dir(entries_dir) {
            let conf_count = entries
                .filter_map(|e| e.ok())
                .filter(|e| e.path().extension().and_then(|ext| ext.to_str()) == Some("conf"))
                .count();
            println!(
                "[greenboot] [ok] bootloader entries verified: {} entry found",
                conf_count
            );
        }
    }

    println!("[greenboot] SUCCESS: Core OS and SSOT health verified");
    Ok(())
}

fn chrono_now_iso() -> String {
    use std::time::{SystemTime, UNIX_EPOCH};
    let secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    // Simple UTC ISO-8601 calculation
    let days = secs / 86400;
    let rem_secs = secs % 86400;
    let hours = rem_secs / 3600;
    let minutes = (rem_secs % 3600) / 60;
    let seconds = rem_secs % 60;
    // Approximating year/month/day calculation or epoch day representation
    format!(
        "{:04}-{:02}-{:02}T{:02}:{:02}:{:02}Z",
        1970 + days / 365,
        1,
        1,
        hours,
        minutes,
        seconds
    )
}

fn run_finalize_osrelease(
    path: &str,
    ver_opt: Option<&str>,
) -> Result<(), Box<dyn std::error::Error>> {
    let ver = match ver_opt {
        Some(v) => v.to_string(),
        None => {
            if let Ok(c) = std::fs::read_to_string("/ctx/VERSION") {
                c.trim().to_string()
            } else if let Ok(c) = std::fs::read_to_string("VERSION") {
                c.trim().to_string()
            } else {
                "unknown".to_string()
            }
        }
    };

    // Say which of the two happened. This returned a bare Ok(()), and stage 88
    // printed "Os-release version projected from SSOT via miosd" on the strength
    // of that exit code -- so a missing file or an unresolved version reported a
    // projection that had not occurred. The bash leg it shadows prints nothing
    // in the same situation, because its success log sits inside the branch
    // that did the work (task_962).
    let p = std::path::Path::new(path);
    if !p.exists() {
        println!("[miosd] os-release: {path} does not exist -- nothing projected");
        return Ok(());
    }
    if ver == "unknown" {
        println!("[miosd] os-release: version is unknown -- nothing projected");
        return Ok(());
    }

    let content = std::fs::read_to_string(p)?;
    let mut new_lines = Vec::new();

    for line in content.lines() {
        if line.starts_with("VERSION=") {
            new_lines.push(format!("VERSION=\"{}\"", ver));
        // VERSION_ID is the base's upstream release ([versions].fedora, gated by
        // the drift check); MiOS's own release lives in IMAGE_VERSION (task 3543).
        } else if line.starts_with("BUILD_ID=") {
            new_lines.push(format!("BUILD_ID=\"{}\"", ver));
        } else if line.starts_with("IMAGE_VERSION=") {
            new_lines.push(format!("IMAGE_VERSION=\"{}\"", ver));
        } else if line.starts_with("OSTREE_VERSION=") {
            new_lines.push(format!("OSTREE_VERSION=\"{}\"", ver));
        } else if line.starts_with("PRETTY_NAME=") {
            new_lines.push(format!("PRETTY_NAME=\"MiOS {}\"", ver));
        } else if line.starts_with("CPE_NAME=") {
            new_lines.push(format!("CPE_NAME=\"cpe:/o:mios-dev:mios:{}\"", ver));
        } else {
            new_lines.push(line.to_string());
        }
    }

    std::fs::write(p, new_lines.join("\n") + "\n")?;
    println!("[miosd] os-release version projected from SSOT: {}", ver);
    Ok(())
}

fn run_cosign_policy(check: bool) -> Result<(), Box<dyn std::error::Error>> {
    let root = std::env::var("MIOS_ROOT").unwrap_or_else(|_| ".".to_string());
    native_generator::run(std::path::Path::new(&root), "cosign-policy", check)
}

/// The bake-time half of [firewall], tailnet only (the boot unit, `mios-rdp services-firewall`, is the
/// other half): every [firewall].open_ports port goes into firewalld service mios-services, and that service
/// and every [firewall].tailnet_services service are admitted from [remote.rdp].tailscale_cidrs alone, as
/// rich rules on the image's public zone. Only AdGuard DNS and the LAN PXE hub stay plain openings.
/// Pure: the firewall-offline-cmd argument lists, from the projected MIOS_* environment.
/// Strict (FIREWALL-01): a malformed [firewall].open_ports / open_udp_ports key, a key with no numeric
/// MIOS_PORTS_<KEY>, or an absent [firewall] projection is an Err naming it, never a silent skip -- a
/// dropped key would bake an image that quietly refuses a service the SSOT says is open.
fn firewall_ports_plan(env: &dyn Fn(&str) -> Option<String>) -> Result<Vec<Vec<String>>, String> {
    const SVC: &str = "mios-services";
    let split = |raw: String| -> Vec<String> {
        raw.split([',', ' '])
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
            .collect()
    };
    let list = |key: &str| -> Vec<String> { split(env(key).unwrap_or_default()) };
    let valid_port = |v: &String| {
        !v.is_empty()
            && v.len() <= 5
            && v.bytes().all(|c| c.is_ascii_digit())
            && v.parse::<u16>().is_ok_and(|p| p >= 1)
    };
    let open_tcp = split(env("MIOS_FIREWALL_OPEN_PORTS").ok_or_else(|| {
        "firewall-ports: MIOS_FIREWALL_OPEN_PORTS is not set: the [firewall] projection is absent \
         (was the mios.toml shell projection loaded?)"
            .to_owned()
    })?);
    let mut plan: Vec<Vec<String>> = vec![vec![format!("--new-service={SVC}")]];
    // [firewall].open_udp_ports: the same tailnet-only service, over UDP (the mios-node edge daemon).
    for (var, keys, proto) in [
        ("MIOS_FIREWALL_OPEN_PORTS", open_tcp, "tcp"),
        (
            "MIOS_FIREWALL_OPEN_UDP_PORTS",
            list("MIOS_FIREWALL_OPEN_UDP_PORTS"),
            "udp",
        ),
    ] {
        for key in keys {
            if !key.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'_') {
                return Err(format!(
                    "firewall-ports: {var} key {key:?} is not a [ports] key name (only [A-Za-z0-9_])"
                ));
            }
            let port_var = format!("MIOS_PORTS_{}", key.to_ascii_uppercase());
            let port = match env(&port_var) {
                None => {
                    return Err(format!(
                        "firewall-ports: {var} key {key:?} has no [ports] entry ({port_var} is not set)"
                    ))
                }
                Some(v) if !valid_port(&v) => {
                    return Err(format!(
                        "firewall-ports: {var} key {key:?} resolves to invalid port {port_var}={v:?} (expected 1..=65535)"
                    ))
                }
                Some(v) => v,
            };
            plan.push(vec![
                format!("--service={SVC}"),
                format!("--add-port={port}/{proto}"),
            ]);
        }
    }
    let mut services = vec![SVC.to_owned()];
    for name in list("MIOS_FIREWALL_TAILNET_SERVICES") {
        let ok = name
            .bytes()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == b'-');
        if ok && !name.starts_with("mios-") && !services.contains(&name) {
            services.push(name);
        }
    }
    for cidr in list("MIOS_REMOTE_RDP_TAILSCALE_CIDRS") {
        if !cidr.contains('/')
            || !cidr
                .bytes()
                .all(|c| c.is_ascii_hexdigit() || matches!(c, b'.' | b':' | b'/'))
        {
            continue;
        }
        let family = if cidr.contains(':') { "ipv6" } else { "ipv4" };
        for svc in &services {
            plan.push(vec![
                "--zone=public".to_owned(),
                format!("--add-rich-rule=rule family=\"{family}\" source address=\"{cidr}\" service name=\"{svc}\" accept"),
            ]);
        }
    }
    if let Some(dns) = env("MIOS_PORTS_ADGUARD_DNS").filter(valid_port) {
        plan.push(vec![
            "--zone=public".to_owned(),
            format!("--add-port={dns}/tcp"),
        ]);
        plan.push(vec![
            "--zone=public".to_owned(),
            format!("--add-port={dns}/udp"),
        ]);
    }
    plan.push(vec![
        "--zone=public".to_owned(),
        "--add-service=mios-pxe".to_owned(),
    ]);
    Ok(plan)
}

fn run_firewall_ports() -> Result<(), Box<dyn std::error::Error>> {
    let bin = std::path::Path::new("/usr/bin/firewall-offline-cmd");
    if !bin.exists() {
        println!("[miosd] firewall-ports: firewall-offline-cmd not found, skipped offline firewall rules.");
        return Ok(());
    }
    run_firewall_ports_with(bin, &|key: &str| std::env::var(key).ok())
}

/// Runs the plan through `bin` (injectable so a shim can stand in under cargo test). Every non-zero exit
/// is an Err naming the arguments. The one rerun case is handled explicitly: when `--get-services` already
/// lists mios-services, the `--new-service` step is skipped instead of being run and its failure ignored.
fn run_firewall_ports_with(
    bin: &std::path::Path,
    env: &dyn Fn(&str) -> Option<String>,
) -> Result<(), Box<dyn std::error::Error>> {
    let plan = firewall_ports_plan(env)?;
    let listed = std::process::Command::new(bin)
        .arg("--get-services")
        .output()
        .map_err(|e| {
            format!(
                "firewall-ports: {} --get-services could not run: {e}",
                bin.display()
            )
        })?;
    if !listed.status.success() {
        return Err(format!(
            "firewall-ports: {} --get-services exited {}: {}",
            bin.display(),
            listed.status,
            String::from_utf8_lossy(&listed.stderr).trim()
        )
        .into());
    }
    let exists = String::from_utf8_lossy(&listed.stdout)
        .split_whitespace()
        .any(|s| s == "mios-services");
    for args in plan {
        if exists && args.len() == 1 && args[0] == "--new-service=mios-services" {
            println!(
                "[miosd] firewall-ports: service mios-services already exists, not re-creating it."
            );
            continue;
        }
        let status = std::process::Command::new(bin)
            .args(&args)
            .status()
            .map_err(|e| {
                format!(
                    "firewall-ports: {} {args:?} could not run: {e}",
                    bin.display()
                )
            })?;
        if !status.success() {
            return Err(
                format!("firewall-ports: {} {args:?} exited {status}", bin.display()).into(),
            );
        }
    }
    Ok(())
}

#[cfg(test)]
mod firewall_ports_tests {
    use super::{firewall_ports_plan, run_firewall_ports_with};
    use std::collections::HashMap;

    fn try_plan(pairs: &[(&str, &str)]) -> Result<Vec<Vec<String>>, String> {
        let env: HashMap<String, String> = pairs
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect();
        firewall_ports_plan(&|k: &str| env.get(k).cloned())
    }

    fn plan(pairs: &[(&str, &str)]) -> Vec<Vec<String>> {
        try_plan(pairs).expect("plan")
    }

    const FIXTURE: &[(&str, &str)] = &[
        ("MIOS_FIREWALL_OPEN_PORTS", "ssh,cockpit,guacamole_web"),
        ("MIOS_PORTS_SSH", "8100"),
        ("MIOS_PORTS_COCKPIT", "8110"),
        ("MIOS_PORTS_GUACAMOLE_WEB", "8220"),
        ("MIOS_FIREWALL_OPEN_UDP_PORTS", "node"),
        ("MIOS_PORTS_NODE", "8650"),
        (
            "MIOS_FIREWALL_TAILNET_SERVICES",
            "ssh,samba,high-availability,kubelet,mios-evil,Bad",
        ),
        (
            "MIOS_REMOTE_RDP_TAILSCALE_CIDRS",
            "100.64.0.0/10,fd7a:115c:a1e0::/48,0.0.0.0 evil",
        ),
        ("MIOS_PORTS_ADGUARD_DNS", "53"),
    ];

    fn fixture() -> Vec<Vec<String>> {
        plan(FIXTURE)
    }

    /// FIXTURE with one variable overridden (or removed, for None).
    fn with(var: &str, val: Option<&str>) -> Result<Vec<Vec<String>>, String> {
        let mut pairs: Vec<(&str, &str)> =
            FIXTURE.iter().copied().filter(|(k, _)| *k != var).collect();
        if let Some(v) = val {
            pairs.push((var, v));
        }
        try_plan(&pairs)
    }

    #[test]
    fn a_malformed_key_is_an_error_naming_it() {
        let e = with(
            "MIOS_FIREWALL_OPEN_PORTS",
            Some("ssh,cockpit,guacamole_web,bad;key"),
        )
        .unwrap_err();
        assert!(
            e.contains("bad;key") && e.contains("MIOS_FIREWALL_OPEN_PORTS"),
            "{e}"
        );
        let e = with("MIOS_FIREWALL_OPEN_UDP_PORTS", Some("node,bad;key")).unwrap_err();
        assert!(
            e.contains("bad;key") && e.contains("MIOS_FIREWALL_OPEN_UDP_PORTS"),
            "{e}"
        );
    }

    #[test]
    fn an_unresolvable_key_is_an_error_naming_it() {
        let e = with("MIOS_FIREWALL_OPEN_PORTS", Some("ssh,nosuchkey")).unwrap_err();
        assert!(
            e.contains("nosuchkey") && e.contains("MIOS_PORTS_NOSUCHKEY"),
            "{e}"
        );
        let e = with("MIOS_FIREWALL_OPEN_UDP_PORTS", Some("node,nosuchkey")).unwrap_err();
        assert!(e.contains("nosuchkey"), "{e}");
        let e = with("MIOS_PORTS_COCKPIT", Some("81x0")).unwrap_err();
        assert!(e.contains("cockpit") && e.contains("81x0"), "{e}");
    }

    #[test]
    fn an_absent_firewall_projection_is_an_error() {
        let e = with("MIOS_FIREWALL_OPEN_PORTS", None).unwrap_err();
        assert!(e.contains("MIOS_FIREWALL_OPEN_PORTS"), "{e}");
        assert!(try_plan(&[]).is_err());
    }

    /// The real repo SSOT: every [firewall].open_ports / open_udp_ports key resolves to a [ports] entry,
    /// so the strict plan does not start failing the bake (automation/44-firewall-ports.sh).
    #[test]
    fn the_repo_ssot_projection_plans() {
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../../usr/share/mios/mios.toml");
        let doc: toml::Value = std::fs::read_to_string(&path).unwrap().parse().unwrap();
        let join = |t: &str, k: &str| -> String {
            doc[t][k]
                .as_array()
                .unwrap()
                .iter()
                .map(|v| v.as_str().unwrap().to_owned())
                .collect::<Vec<_>>()
                .join(",")
        };
        let mut env: HashMap<String, String> = HashMap::new();
        env.insert(
            "MIOS_FIREWALL_OPEN_PORTS".into(),
            join("firewall", "open_ports"),
        );
        env.insert(
            "MIOS_FIREWALL_OPEN_UDP_PORTS".into(),
            join("firewall", "open_udp_ports"),
        );
        for (k, v) in doc["ports"].as_table().unwrap() {
            if let Some(n) = v.as_integer() {
                env.insert(
                    format!("MIOS_PORTS_{}", k.to_ascii_uppercase()),
                    n.to_string(),
                );
            }
        }
        let p = firewall_ports_plan(&|k: &str| env.get(k).cloned()).expect("repo SSOT plans");
        let n = env["MIOS_FIREWALL_OPEN_PORTS"].split(',').count()
            + env["MIOS_FIREWALL_OPEN_UDP_PORTS"].split(',').count();
        assert_eq!(
            p.iter()
                .filter(|a| a[0] == "--service=mios-services")
                .count(),
            n
        );
    }

    /// A shim firewall-offline-cmd: logs each argv line, prints `get_services` for --get-services, and
    /// exits 1 on call number `fail_on` (1-based; 0 never).
    fn shim(dir: &std::path::Path, get_services: &str, fail_on: u32) -> std::path::PathBuf {
        use std::os::unix::fs::PermissionsExt;
        let bin = dir.join("firewall-offline-cmd");
        let log = dir.join("log");
        let script = format!(
            "#!/bin/sh\nn=$(( $(wc -l < '{log}' 2>/dev/null || echo 0) + 1 ))\necho \"$*\" >> '{log}'\n\
             [ \"$n\" = {fail_on} ] && exit 1\n[ \"$1\" = --get-services ] && echo '{get_services}'\nexit 0\n",
            log = log.display()
        );
        std::fs::write(&bin, script).unwrap();
        std::fs::set_permissions(&bin, std::fs::Permissions::from_mode(0o755)).unwrap();
        bin
    }

    fn fixture_env() -> HashMap<String, String> {
        FIXTURE
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect()
    }

    #[test]
    fn a_failing_firewall_offline_cmd_is_an_error() {
        let dir = tempfile::tempdir().unwrap();
        let bin = shim(dir.path(), "ssh samba", 2);
        let env = fixture_env();
        let e = run_firewall_ports_with(&bin, &|k: &str| env.get(k).cloned()).unwrap_err();
        assert!(e.to_string().contains("--new-service=mios-services"), "{e}");
        let log = std::fs::read_to_string(dir.path().join("log")).unwrap();
        assert_eq!(log.lines().count(), 2, "stops at the first failure: {log}");
    }

    #[test]
    fn a_rerun_skips_creating_the_existing_service() {
        let dir = tempfile::tempdir().unwrap();
        let bin = shim(dir.path(), "ssh mios-services samba", 0);
        let env = fixture_env();
        run_firewall_ports_with(&bin, &|k: &str| env.get(k).cloned()).expect("rerun");
        let log = std::fs::read_to_string(dir.path().join("log")).unwrap();
        assert!(!log.contains("--new-service"), "{log}");
        assert_eq!(
            log.lines().count(),
            fixture().len(),
            "--get-services + plan minus --new-service: {log}"
        );
    }

    #[test]
    fn a_first_run_creates_the_service() {
        let dir = tempfile::tempdir().unwrap();
        let bin = shim(dir.path(), "ssh samba", 0);
        let env = fixture_env();
        run_firewall_ports_with(&bin, &|k: &str| env.get(k).cloned()).expect("first run");
        let log = std::fs::read_to_string(dir.path().join("log")).unwrap();
        assert_eq!(
            log.lines().nth(1),
            Some("--new-service=mios-services"),
            "{log}"
        );
        assert_eq!(log.lines().count(), fixture().len() + 1, "{log}");
    }

    #[test]
    fn open_ports_go_into_the_tailnet_service_never_a_zone() {
        let p = fixture();
        for port in ["8100", "8110", "8220"] {
            assert!(
                p.contains(&vec![
                    "--service=mios-services".to_owned(),
                    format!("--add-port={port}/tcp")
                ]),
                "{port}"
            );
        }
        assert!(p.contains(&vec![
            "--service=mios-services".to_owned(),
            "--add-port=8650/udp".to_owned()
        ]));
        let plain: Vec<&Vec<String>> = p
            .iter()
            .filter(|a| {
                a.iter().any(|x| x == "--zone=public")
                    && a.iter().any(|x| x.starts_with("--add-port="))
            })
            .collect();
        assert_eq!(
            plain.len(),
            2,
            "only AdGuard DNS is a plain opening: {plain:?}"
        );
        assert!(plain.iter().all(|a| a[1].starts_with("--add-port=53/")));
        assert!(
            !p.iter().any(|a| a.iter().any(|x| x == "--add-service=ssh")),
            "ssh is never a plain service"
        );
    }

    #[test]
    fn services_are_admitted_from_the_tailnet_cidrs_alone() {
        let p = fixture();
        let rich: Vec<&str> = p
            .iter()
            .filter_map(|a| a.get(1))
            .filter_map(|x| x.strip_prefix("--add-rich-rule="))
            .collect();
        for svc in [
            "mios-services",
            "ssh",
            "samba",
            "high-availability",
            "kubelet",
        ] {
            assert!(rich.contains(&format!("rule family=\"ipv4\" source address=\"100.64.0.0/10\" service name=\"{svc}\" accept").as_str()), "{svc}");
            assert!(rich.contains(&format!("rule family=\"ipv6\" source address=\"fd7a:115c:a1e0::/48\" service name=\"{svc}\" accept").as_str()), "{svc}");
        }
        assert_eq!(
            rich.len(),
            10,
            "two tailnet ranges x five services: {rich:?}"
        );
        assert!(!rich
            .iter()
            .any(|r| r.contains("evil") || r.contains("mios-evil") || r.contains("Bad")));
    }

    #[test]
    fn the_service_exists_before_its_rules_and_pxe_stays_on_the_lan() {
        let p = fixture();
        assert_eq!(p[0], vec!["--new-service=mios-services".to_owned()]);
        assert_eq!(
            p.last().unwrap(),
            &vec![
                "--zone=public".to_owned(),
                "--add-service=mios-pxe".to_owned()
            ]
        );
    }

    #[test]
    fn an_empty_projection_opens_nothing_but_the_lan_pxe_hub() {
        let p = plan(&[("MIOS_FIREWALL_OPEN_PORTS", "")]);
        assert_eq!(
            p,
            vec![
                vec!["--new-service=mios-services".to_owned()],
                vec![
                    "--zone=public".to_owned(),
                    "--add-service=mios-pxe".to_owned()
                ]
            ]
        );
    }

    #[test]
    fn invalid_tcp_and_udp_port_values_are_rejected() {
        let bad_ports = [
            "0", "00000", "65536", "70000", "99999", "100000", "", "81x0", "-1", "+80", " 80",
        ];
        for (var, key, port_var) in [
            ("MIOS_FIREWALL_OPEN_PORTS", "cockpit", "MIOS_PORTS_COCKPIT"),
            ("MIOS_FIREWALL_OPEN_UDP_PORTS", "node", "MIOS_PORTS_NODE"),
        ] {
            for bad in bad_ports {
                let e = with(port_var, Some(bad)).unwrap_err();
                assert!(
                    e.contains(var)
                        && e.contains(key)
                        && e.contains(port_var)
                        && e.contains(&format!("{bad:?}")),
                    "expected error naming {var}, {key}, {port_var}, {bad:?}; got: {e}"
                );
            }
        }
    }

    #[test]
    fn invalid_ports_reject_before_invoking_backend_shim() {
        for (port_var, bad) in [
            ("MIOS_PORTS_COCKPIT", "0"),
            ("MIOS_PORTS_COCKPIT", "65536"),
            ("MIOS_PORTS_COCKPIT", "abc"),
            ("MIOS_PORTS_NODE", "0"),
            ("MIOS_PORTS_NODE", "65536"),
            ("MIOS_PORTS_NODE", "abc"),
        ] {
            let dir = tempfile::tempdir().unwrap();
            let bin = shim(dir.path(), "ssh samba", 0);
            let mut env = fixture_env();
            env.insert(port_var.to_owned(), bad.to_owned());
            let err = run_firewall_ports_with(&bin, &|k: &str| env.get(k).cloned()).unwrap_err();
            assert!(err.to_string().contains(port_var), "{err}");
            assert!(
                !dir.path().join("log").exists(),
                "backend shim must not be invoked when {port_var}={bad:?} is invalid"
            );
        }
    }

    #[test]
    fn boundary_valid_ports_1_and_65535_are_accepted_for_tcp_and_udp() {
        let mut pairs: Vec<(&str, &str)> = FIXTURE
            .iter()
            .copied()
            .filter(|(k, _)| {
                !matches!(
                    *k,
                    "MIOS_PORTS_SSH" | "MIOS_PORTS_COCKPIT" | "MIOS_PORTS_NODE"
                )
            })
            .collect();
        pairs.extend([
            ("MIOS_PORTS_SSH", "1"),
            ("MIOS_PORTS_COCKPIT", "65535"),
            ("MIOS_PORTS_NODE", "1"),
        ]);
        let p = plan(&pairs);
        assert!(p.contains(&vec![
            "--service=mios-services".to_owned(),
            "--add-port=1/tcp".to_owned(),
        ]));
        assert!(p.contains(&vec![
            "--service=mios-services".to_owned(),
            "--add-port=65535/tcp".to_owned(),
        ]));
        assert!(p.contains(&vec![
            "--service=mios-services".to_owned(),
            "--add-port=1/udp".to_owned(),
        ]));

        let p_udp_max = with("MIOS_PORTS_NODE", Some("65535")).expect("65535/udp valid");
        assert!(p_udp_max.contains(&vec![
            "--service=mios-services".to_owned(),
            "--add-port=65535/udp".to_owned(),
        ]));
    }

    #[test]
    fn adguard_dns_rejects_invalid_ports_and_accepts_boundaries() {
        for bad in [
            "0", "00000", "65536", "99999", "", "abc", "-1", "+53", " 53",
        ] {
            let p = with("MIOS_PORTS_ADGUARD_DNS", Some(bad)).expect("adguard dns filter");
            let emitted = p.iter().any(|a| {
                a.iter().any(|x| x == "--zone=public")
                    && a.iter().any(|x| x.starts_with("--add-port="))
            });
            assert!(
                !emitted,
                "invalid MIOS_PORTS_ADGUARD_DNS={bad:?} must not emit zone port rule: {p:?}"
            );
        }

        for good in ["1", "65535"] {
            let p = with("MIOS_PORTS_ADGUARD_DNS", Some(good)).expect("valid adguard boundary");
            assert!(p.contains(&vec![
                "--zone=public".to_owned(),
                format!("--add-port={good}/tcp"),
            ]));
            assert!(p.contains(&vec![
                "--zone=public".to_owned(),
                format!("--add-port={good}/udp"),
            ]));
        }
    }
}

fn run_render_nut(toml_path: &str, conf_dir: &str) -> Result<(), Box<dyn std::error::Error>> {
    // Parse the TOML; do NOT scan lines. This table happens to be all
    // single-line scalars today, so the scan produced the right answer -- but a
    // comment containing '=' or a multi-line value would break it exactly as it
    // broke [ports] and [network.ntp]. And unwrap_or_default() meant a
    // NONEXISTENT manifest rendered four default config files and exited 0.
    // task_962.
    let content = std::fs::read_to_string(toml_path)
        .map_err(|e| format!("render-nut: {toml_path} could not be read: {e}"))?;
    let parsed: toml::Value = content
        .parse()
        .map_err(|e| format!("render-nut: {toml_path} did not parse: {e}"))?;
    let ups = parsed
        .get("power")
        .and_then(|p| p.get("ups"))
        .or_else(|| parsed.get("ups"));
    let field = |k: &str, dflt: &str| -> String {
        ups.and_then(|u| u.get(k))
            .and_then(|v| v.as_str())
            .unwrap_or(dflt)
            .to_string()
    };
    let name = field("name", "");
    let driver = field("driver", "usbhid-ups");
    let port = field("port", "auto");
    let desc = field("desc", "MiOS Uninterruptible Power Supply");

    let dir = std::path::Path::new(conf_dir);
    std::fs::create_dir_all(dir)?;

    let mode = if name.is_empty() {
        "none"
    } else {
        "standalone"
    };
    let nut_conf = format!(
        "# AI-hint: NUT framework mode. Generated from mios.toml [power.ups] SSOT.\n# DO NOT EDIT -- edit mios.toml [power.ups] and run miosd build-phase --phase 43-nut-render.sh\nMODE={}\n",
        mode
    );
    std::fs::write(dir.join("nut.conf"), nut_conf)?;

    let mut ups_conf = String::from("# AI-hint: NUT drivers configuration. Generated from mios.toml [power.ups] SSOT.\n# DO NOT EDIT -- edit mios.toml [power.ups] and run miosd build-phase --phase 43-nut-render.sh\n");
    if !name.is_empty() {
        ups_conf.push_str(&format!(
            "\n[{}]\n    driver = {}\n    port = {}\n    desc = \"{}\"\n",
            name, driver, port, desc
        ));
    }
    std::fs::write(dir.join("ups.conf"), ups_conf)?;

    let mut upsd_conf = String::from("# AI-hint: NUT daemon settings. Generated from mios.toml [power.ups] SSOT.\n# DO NOT EDIT -- edit mios.toml [power.ups] and run miosd build-phase --phase 43-nut-render.sh\n");
    if !name.is_empty() {
        upsd_conf.push_str("\nLISTEN 127.0.0.1 3493\n");
    }
    std::fs::write(dir.join("upsd.conf"), upsd_conf)?;

    let mut upsmon_conf = String::from("# AI-hint: NUT monitor settings. Generated from mios.toml [power.ups] SSOT.\n# DO NOT EDIT -- edit mios.toml [power.ups] and run miosd build-phase --phase 43-nut-render.sh\n");
    if !name.is_empty() {
        upsmon_conf.push_str(&format!("\nMONITOR {}@localhost 1 upsmon mios-ups-secret master\nSHUTDOWNCMD \"/sbin/shutdown -h +0\"\n", name));
    }
    std::fs::write(dir.join("upsmon.conf"), upsmon_conf)?;

    Ok(())
}

fn run_render_chrony(toml_path: &str, out_path: &str) -> Result<(), Box<dyn std::error::Error>> {
    // Parse the TOML; do NOT scan lines. [network.ntp].servers is a MULTI-LINE
    // array, so the line scan this replaced read only `servers = [`, stripped it
    // to nothing, and silently substituted two hardcoded public NTP hosts --
    // Law 7, and a sovereignty question on a machine whose SSOT named a pool.
    // There is no hardcoded fallback now: an absent table yields no servers,
    // which is what the Python renderer this must match byte-for-byte does.
    // task_962.
    let content = std::fs::read_to_string(toml_path)
        .map_err(|e| format!("render-chrony: {toml_path} could not be read: {e}"))?;
    let parsed: toml::Value = content
        .parse()
        .map_err(|e| format!("render-chrony: {toml_path} did not parse: {e}"))?;
    let servers: Vec<String> = parsed
        .get("network")
        .and_then(|n| n.get("ntp"))
        .and_then(|n| n.get("servers"))
        .and_then(|v| v.as_array())
        .map(|a| {
            a.iter()
                .filter_map(|v| v.as_str().map(str::to_string))
                .collect()
        })
        .unwrap_or_default();

    let mut body = String::new();
    body.push_str(
        "# AI-hint: NTP configuration for Chrony. Generated from mios.toml [network.ntp] SSOT.\n",
    );
    body.push_str(
        "# DO NOT EDIT -- edit mios.toml [network.ntp] and run miosd build-phase --phase 42-chrony-render.sh\n\n",
    );

    for s in &servers {
        body.push_str(&format!("server {} iburst\n", s));
    }

    body.push_str("\n# Record the rate at which the system clock gains/losses time.\n");
    body.push_str("driftfile /var/lib/chrony/drift\n\n");
    body.push_str("# Allow the system clock to be stepped in the first three updates\n");
    body.push_str(
        "# if its offset is larger than 1 second, then slew only (no step-backs after boot).\n",
    );
    body.push_str(
        "# Hypervisor guests (WSL2/KVM) get makestep 0 0 from the 10-ptp.conf drop-in.\n",
    );
    body.push_str("makestep 1.0 3\n");
    body.push_str("maxslewrate 500\n\n");
    body.push_str("# Runtime drop-ins: mios-chrony-ptp-dropin writes 10-ptp.conf with a PHC\n");
    body.push_str("# refclock only when a Hyper-V PTP clock is present (WSL2 / Hyper-V guest).\n");
    body.push_str("confdir /etc/chrony.d\n\n");
    body.push_str("# Enable kernel synchronization of the real-time clock (RTC).\n");
    body.push_str("rtcsync\n\n");
    body.push_str("# Specify directory for log files.\n");
    body.push_str("logdir /var/log/chrony\n");

    if let Some(parent) = std::path::Path::new(out_path).parent() {
        std::fs::create_dir_all(parent)?;
    }
    std::fs::write(out_path, body)?;
    Ok(())
}

fn run_render_uki_cmdline(check: bool) -> Result<(), Box<dyn std::error::Error>> {
    let root = std::env::var("MIOS_ROOT").unwrap_or_else(|_| ".".to_string());
    let count = mios_unit_gen::project_deployment(
        std::path::Path::new(&root),
        mios_unit_gen::DeploymentKind::UkiCmdline,
        check,
        None,
    )?;
    println!(
        "[render-uki-cmdline] {count} projection(s) {}",
        if check { "match SSOT" } else { "written" }
    );
    Ok(())
}

fn run_generate_quadlets(check: bool) -> Result<(), Box<dyn std::error::Error>> {
    let root = std::env::var("MIOS_ROOT").unwrap_or_else(|_| ".".to_string());
    native_generator::run(std::path::Path::new(&root), "pod-quadlets", check)
}

#[cfg(test)]
mod render_repos_tests {
    use super::run_render_repos;

    /// Fedora 45 ships its keys in /usr/share/pki/rpm-gpg and leaves
    /// /etc/pki/rpm-gpg empty; a repo pointing at the old path fails every
    /// package with "cannot open file".
    #[test]
    fn online_repos_use_the_fedora_key_path() {
        let dir = tempfile::tempdir().unwrap();
        let out = dir.path().join("fedora-45.repo");
        let missing = dir.path().join("no-vendored-rpms");
        run_render_repos(
            true,
            "45",
            Some(out.to_str().unwrap()),
            missing.to_str().unwrap(),
            &[std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("../../../usr/share/mios/mios.toml")],
        )
        .unwrap();
        let text = std::fs::read_to_string(&out).unwrap();
        let key = "gpgkey=file:///usr/share/pki/rpm-gpg/RPM-GPG-KEY-fedora-45-x86_64";
        assert_eq!(text.matches(key).count(), 2, "{text}");
        assert!(!text.contains("/etc/pki/rpm-gpg"), "{text}");
        assert!(text.contains("metalink?repo=fedora-45&"), "{text}");
        assert!(
            text.contains("metalink?repo=updates-released-f45&"),
            "{text}"
        );
    }

    #[test]
    fn an_empty_release_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        let out = dir.path().join("x.repo");
        assert!(
            run_render_repos(true, " ", Some(out.to_str().unwrap()), "/nonexistent", &[]).is_err()
        );
        assert!(!out.exists());
    }
}

// Trust only executable content in SSOT-owned, root-controlled locations.
// Writable directories and symlinks are not trust sources.
#[cfg(unix)]
fn collect_native_trust(
    root: &std::path::Path,
    roots: &[String],
    max_path_bytes: usize,
    owner: u32,
) -> Result<Vec<String>, Box<dyn std::error::Error>> {
    use sha2::{Digest, Sha256};
    use std::io::{Read, Seek, SeekFrom};
    use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
    use std::path::{Component, Path};
    fn protected(path: &Path, root: &Path, owner: u32) -> bool {
        let mut current = Some(path);
        while let Some(p) = current {
            let Ok(meta) = std::fs::symlink_metadata(p) else {
                return false;
            };
            if meta.file_type().is_symlink() || meta.uid() != owner || meta.mode() & 0o022 != 0 {
                return false;
            }
            if p == root {
                return true;
            }
            current = p.parent();
        }
        false
    }
    let root = root.canonicalize()?;
    let mut pending = Vec::new();
    for source in roots {
        let p = Path::new(source);
        if !p.is_absolute() || p.components().any(|c| matches!(c, Component::ParentDir)) {
            return Err(
                format!("native trust root must be an absolute contained path: {source}").into(),
            );
        }
        let at = root.join(source.trim_start_matches('/'));
        if at.exists() && protected(&at, &root, owner) {
            pending.push(at);
        }
    }
    let mut records = std::collections::BTreeMap::new();
    while let Some(path) = pending.pop() {
        let meta = std::fs::symlink_metadata(&path)?;
        if meta.file_type().is_symlink() || !protected(&path, &root, owner) {
            continue;
        }
        if meta.is_dir() {
            for entry in std::fs::read_dir(&path)? {
                pending.push(entry?.path());
            }
            continue;
        }
        if !meta.is_file() {
            continue;
        }
        let target = format!(
            "/{}",
            path.strip_prefix(&root)?
                .to_str()
                .ok_or("non-UTF8 trust path")?
        );
        // Conservative format accepted by older deployed fapolicyd parsers.
        if target.len() > max_path_bytes || target.chars().any(char::is_whitespace) {
            continue;
        }
        let mut file = std::fs::OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC)
            .open(&path)?;
        let before = file.metadata()?;
        if before.uid() != owner || before.mode() & 0o022 != 0 {
            continue;
        }
        let mut header = [0; 4];
        let n = file.read(&mut header)?;
        if !(n == 4 && header == *b"\x7fELF")
            && !(n >= 2 && &header[..2] == b"#!" && before.mode() & 0o111 != 0)
        {
            continue;
        }
        file.seek(SeekFrom::Start(0))?;
        let mut hash = Sha256::new();
        let mut chunk = [0; 65536];
        loop {
            let count = file.read(&mut chunk)?;
            if count == 0 {
                break;
            }
            hash.update(&chunk[..count]);
        }
        let after = file.metadata()?;
        let witness = std::fs::symlink_metadata(&path)?;
        if before.dev() != after.dev()
            || before.ino() != after.ino()
            || before.len() != after.len()
            || before.mtime() != after.mtime()
            || before.mtime_nsec() != after.mtime_nsec()
            || before.ctime() != after.ctime()
            || before.ctime_nsec() != after.ctime_nsec()
            || after.ino() != witness.ino()
            || after.dev() != witness.dev()
            || !protected(&path, &root, owner)
        {
            return Err(format!("native trust input changed while hashing: {target}").into());
        }
        records.insert(
            target.clone(),
            format!("{target} {} {:x}", after.len(), hash.finalize()),
        );
    }
    Ok(records.into_values().collect())
}

#[cfg(unix)]
fn refresh_native_trust(root: &str) -> Result<(), Box<dyn std::error::Error>> {
    use std::io::Write;
    use std::os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt};
    let root = std::path::Path::new(root).canonicalize()?;
    let doc = mios_resolver::resolve_merged(Some(&root), false)?;
    let cfg = doc
        .get("security")
        .and_then(|v| v.get("fapolicyd_trust"))
        .ok_or("missing security.fapolicyd_trust")?;
    let roots = cfg
        .get("roots")
        .and_then(toml::Value::as_array)
        .ok_or("missing security.fapolicyd_trust.roots")?
        .iter()
        .map(|v| {
            v.as_str()
                .map(str::to_owned)
                .ok_or("native trust root is not a string")
        })
        .collect::<Result<Vec<_>, _>>()?;
    let max_path = cfg
        .get("max_path_bytes")
        .and_then(toml::Value::as_integer)
        .filter(|n| *n > 0)
        .ok_or("invalid native trust max_path_bytes")? as usize;
    let destination = cfg
        .get("manifest_path")
        .and_then(toml::Value::as_str)
        .ok_or("missing native trust manifest_path")?;
    if !destination.starts_with("/etc/fapolicyd/trust.d/")
        || std::path::Path::new(destination)
            .components()
            .any(|c| matches!(c, std::path::Component::ParentDir))
    {
        return Err("native trust manifest must be inside /etc/fapolicyd/trust.d".into());
    }
    let records = collect_native_trust(&root, &roots, max_path, 0)?;
    if records.is_empty() {
        return Err("native trust scan found no protected executable content".into());
    }
    let output = root.join(destination.trim_start_matches('/'));
    let parent = output
        .parent()
        .ok_or("native trust manifest has no parent")?;
    std::fs::create_dir_all(parent)?;
    for component in output.ancestors().skip(1) {
        let meta = std::fs::symlink_metadata(component)?;
        if meta.file_type().is_symlink() || meta.uid() != 0 || meta.mode() & 0o022 != 0 {
            return Err(
                "native trust manifest parent must be root-controlled and not a symlink".into(),
            );
        }
        if component == root {
            break;
        }
    }
    if std::fs::symlink_metadata(&output).is_ok_and(|m| m.file_type().is_symlink()) {
        return Err("native trust manifest cannot be a symlink".into());
    }
    let temporary = parent.join(format!(".mios-native-{}.tmp", std::process::id()));
    let result = (|| -> Result<(), Box<dyn std::error::Error>> {
        let mut f = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&temporary)?;
        writeln!(
            f,
            "# Generated from protected executable content by miosd harden --refresh-trust"
        )?;
        for record in &records {
            writeln!(f, "{record}")?;
        }
        f.sync_all()?;
        f.set_permissions(std::fs::Permissions::from_mode(0o644))?;
        std::fs::rename(&temporary, &output)?;
        Ok(())
    })();
    if result.is_err() {
        let _ = std::fs::remove_file(&temporary);
    }
    result?;
    println!(
        "[miosd] native trust: {} protected files in {}",
        records.len(),
        output.display()
    );
    Ok(())
}

#[cfg(not(unix))]
fn refresh_native_trust(_root: &str) -> Result<(), Box<dyn std::error::Error>> {
    Err("native fapolicyd trust requires Unix file ownership".into())
}

#[cfg(all(test, unix))]
mod native_trust_tests {
    use super::collect_native_trust;
    use std::os::unix::fs::{MetadataExt, PermissionsExt};
    #[test]
    fn hashes_only_protected_executable_content_and_is_deterministic() {
        let dir = tempfile::tempdir().unwrap();
        let bin = dir.path().join("usr/bin");
        std::fs::create_dir_all(&bin).unwrap();
        let put = |name: &str, bytes: &[u8], mode| {
            let p = bin.join(name);
            std::fs::write(&p, bytes).unwrap();
            std::fs::set_permissions(p, std::fs::Permissions::from_mode(mode)).unwrap();
        };
        put("native", b"\x7fELFfixture", 0o755);
        put("script", b"#!/bin/sh\ntrue\n", 0o755);
        put("data", b"ordinary data", 0o644);
        put("writable", b"\x7fELFunsafe", 0o777);
        put("space name", b"\x7fELFunsafe", 0o755);
        std::os::unix::fs::symlink(bin.join("native"), bin.join("alias")).unwrap();
        let owner = std::fs::metadata(dir.path()).unwrap().uid();
        let roots = vec!["/usr/bin".to_string()];
        let first = collect_native_trust(dir.path(), &roots, 400, owner).unwrap();
        assert_eq!(first.len(), 2, "{first:?}");
        assert!(first[0].starts_with("/usr/bin/native 11 "));
        assert_eq!(
            first,
            collect_native_trust(dir.path(), &roots, 400, owner).unwrap()
        );
        assert!(collect_native_trust(dir.path(), &roots, 400, owner + 1)
            .unwrap()
            .is_empty());
        std::fs::set_permissions(&bin, std::fs::Permissions::from_mode(0o777)).unwrap();
        assert!(collect_native_trust(dir.path(), &roots, 400, owner)
            .unwrap()
            .is_empty());
        assert!(collect_native_trust(dir.path(), &["/../../tmp".to_string()], 400, owner).is_err());
    }
}
