// AI-hint: Hermetic fake-root + recorded-invocation oracle. A port under test runs with PATH pointing at shims that append their argv to a log and exit with a scripted status; the test then compares the ordered argv sequence and the fake root's file tree with what the bash original produced.
// AI-related: tools/native/mios-fakeroot/Cargo.toml, usr/libexec/mios/mios-ai-firstboot
//! Usage:
//! ```no_run
//! let fr = mios_fakeroot::FakeRoot::new("hermes-worker").unwrap();
//! fr.write("usr/share/mios/hermes/config-worker.yaml", "port: ${MIOS_PORTS_HERMES}\n").unwrap();
//! let status = fr.command("my-port").arg("--root").arg(fr.root()).status().unwrap();
//! assert!(status.success());
//! fr.assert_invocations(&[&["systemctl", "daemon-reload"]]);
//! ```
use std::collections::BTreeMap;
use std::ffi::OsString;
use std::fs;
use std::io;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};

/// External commands every firstboot orchestrator shells out to.
pub const DEFAULT_SHIMS: &[&str] = &["podman", "systemctl", "bootc", "flatpak", "mokutil"];

static COUNTER: AtomicU64 = AtomicU64::new(0);

pub struct FakeRoot {
    base: PathBuf,
}

impl FakeRoot {
    /// Fresh scratch tree `<tmp>/mios-fakeroot-<label>-<pid>-<n>/{root,bin,calls.log}` with the default shims installed.
    pub fn new(label: &str) -> io::Result<Self> {
        let n = COUNTER.fetch_add(1, Ordering::Relaxed);
        let tmp = std::env::var_os("CARGO_TARGET_TMPDIR")
            .map(PathBuf::from)
            .unwrap_or_else(std::env::temp_dir);
        let base = tmp.join(format!("mios-fakeroot-{label}-{}-{n}", std::process::id()));
        if base.exists() {
            fs::remove_dir_all(&base)?;
        }
        fs::create_dir_all(base.join("root"))?;
        fs::create_dir_all(base.join("bin"))?;
        fs::write(base.join("calls.log"), "")?;
        let fr = FakeRoot { base };
        for name in DEFAULT_SHIMS {
            fr.shim(name, 0, "")?;
        }
        Ok(fr)
    }

    pub fn root(&self) -> PathBuf {
        self.base.join("root")
    }

    pub fn bin_dir(&self) -> PathBuf {
        self.base.join("bin")
    }

    pub fn path(&self, rel: &str) -> PathBuf {
        self.root().join(rel.trim_start_matches('/'))
    }

    pub fn write(&self, rel: &str, content: &str) -> io::Result<()> {
        let p = self.path(rel);
        if let Some(d) = p.parent() {
            fs::create_dir_all(d)?;
        }
        fs::write(p, content)
    }

    /// Install (or replace) a recording shim. It logs `name` plus argv, prints `stdout`, exits `status`.
    pub fn shim(&self, name: &str, status: i32, stdout: &str) -> io::Result<()> {
        let log = self.base.join("calls.log");
        let script = format!(
            "#!/bin/sh\n# recorded-invocation shim\n\
             {{ printf '%s' '{name}'; for a in \"$@\"; do printf '\\t%s' \"$(printf '%s' \"$a\" | sed ':a;N;$!ba;s/\\\\/\\\\\\\\/g;s/\\n/\\\\n/g;s/\\t/\\\\t/g')\"; done; printf '\\n'; }} >> '{}'\n\
             printf '%s' '{}'\nexit {status}\n",
            log.display(),
            stdout.replace('\'', "'\\''"),
        );
        let p = self.bin_dir().join(name);
        fs::write(&p, script)?;
        fs::set_permissions(&p, fs::Permissions::from_mode(0o755))
    }

    /// A command with the shims first on PATH, HOME and TMPDIR inside the fake root, and the root named in `MIOS_FAKE_ROOT`.
    pub fn command(&self, program: impl AsRef<std::ffi::OsStr>) -> Command {
        let mut path = OsString::from(self.bin_dir());
        if let Some(old) = std::env::var_os("PATH") {
            path.push(":");
            path.push(old);
        }
        let mut c = Command::new(program);
        c.env("PATH", path)
            .env("HOME", self.path("home/mios"))
            .env("TMPDIR", self.path("tmp"))
            .env("MIOS_FAKE_ROOT", self.root());
        let _ = fs::create_dir_all(self.path("home/mios"));
        let _ = fs::create_dir_all(self.path("tmp"));
        c
    }

    /// Ordered argv of every shim call so far, `[name, arg, ...]`.
    pub fn invocations(&self) -> Vec<Vec<String>> {
        let text = fs::read_to_string(self.base.join("calls.log")).unwrap_or_default();
        text.lines()
            .map(|l| l.split('\t').map(unescape).collect())
            .collect()
    }

    /// Panic with a readable diff unless the recorded calls equal `expected` in order.
    pub fn assert_invocations(&self, expected: &[&[&str]]) {
        let got = self.invocations();
        let want: Vec<Vec<String>> = expected
            .iter()
            .map(|e| e.iter().map(|s| s.to_string()).collect())
            .collect();
        assert!(
            got == want,
            "external-command sequence differs\n  expected: {want:?}\n  recorded: {got:?}"
        );
    }

    /// Relative path -> content (`<dir>` for directories, `<symlink>` for links, `<mode>` suffix as octal) for the whole fake root.
    pub fn tree(&self) -> BTreeMap<String, String> {
        let mut out = BTreeMap::new();
        walk(&self.root(), &self.root(), &mut out);
        out
    }

    /// Panic unless the fake root holds exactly `expected` (path, content) entries, ignoring `<dir>` nodes and the scratch HOME/TMPDIR.
    pub fn assert_files(&self, expected: &[(&str, &str)]) {
        let got: BTreeMap<String, String> = self
            .tree()
            .into_iter()
            .filter(|(k, v)| {
                v != "<dir>" && !k.starts_with("tmp/") && !k.starts_with("home/mios/.")
            })
            .collect();
        let want: BTreeMap<String, String> = expected
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect();
        assert!(
            got == want,
            "filesystem effects differ\n  expected: {want:?}\n  actual:   {got:?}"
        );
    }
}

impl Drop for FakeRoot {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.base);
    }
}

fn unescape(s: &str) -> String {
    let mut out = String::new();
    let mut it = s.chars();
    while let Some(c) = it.next() {
        if c == '\\' {
            match it.next() {
                Some('n') => out.push('\n'),
                Some('t') => out.push('\t'),
                Some(o) => out.push(o),
                None => out.push('\\'),
            }
        } else {
            out.push(c);
        }
    }
    out
}

fn walk(root: &Path, dir: &Path, out: &mut BTreeMap<String, String>) {
    let Ok(rd) = fs::read_dir(dir) else { return };
    for e in rd.flatten() {
        let p = e.path();
        let rel = p.strip_prefix(root).unwrap().to_string_lossy().into_owned();
        let Ok(md) = fs::symlink_metadata(&p) else {
            continue;
        };
        if md.is_symlink() {
            out.insert(rel, "<symlink>".into());
        } else if md.is_dir() {
            out.insert(rel, "<dir>".into());
            walk(root, &p, out);
        } else {
            out.insert(
                rel,
                fs::read_to_string(&p).unwrap_or_else(|_| "<binary>".into()),
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn records_ordered_argv_with_awkward_arguments() {
        let fr = FakeRoot::new("order").unwrap();
        let st = fr
            .command("sh")
            .args([
                "-c",
                "podman build -t a 'b c'; systemctl enable --now x.service; bootc status",
            ])
            .status()
            .unwrap();
        assert!(st.success());
        fr.assert_invocations(&[
            &["podman", "build", "-t", "a", "b c"],
            &["systemctl", "enable", "--now", "x.service"],
            &["bootc", "status"],
        ]);
    }

    #[test]
    fn scripted_status_and_fs_effects_are_observed() {
        let fr = FakeRoot::new("fs").unwrap();
        fr.shim("mokutil", 3, "").unwrap();
        let st = fr
            .command("sh")
            .args(["-c", "mokutil --sb-state; echo ok > \"$MIOS_FAKE_ROOT/var/lib/done\" 2>/dev/null || { mkdir -p \"$MIOS_FAKE_ROOT/var/lib\"; echo ok > \"$MIOS_FAKE_ROOT/var/lib/done\"; }; exit 0"])
            .status()
            .unwrap();
        assert!(st.success());
        fr.assert_invocations(&[&["mokutil", "--sb-state"]]);
        fr.assert_files(&[("var/lib/done", "ok\n")]);
    }

    #[test]
    #[should_panic(expected = "sequence differs")]
    fn a_skipped_command_is_caught() {
        let fr = FakeRoot::new("skip").unwrap();
        fr.command("sh")
            .args(["-c", "systemctl daemon-reload"])
            .status()
            .unwrap();
        fr.assert_invocations(&[&["podman", "build"], &["systemctl", "daemon-reload"]]);
    }

    #[test]
    #[should_panic(expected = "filesystem effects differ")]
    fn a_write_to_the_wrong_path_is_caught() {
        let fr = FakeRoot::new("wrong").unwrap();
        fr.write("etc/wrong", "x").unwrap();
        fr.assert_files(&[("var/lib/right", "x")]);
    }
}
