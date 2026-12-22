// AI-hint: Asserts an image (or, with --allow-tree-only, a staged tree) holds every component [testing.smoke_components] names for its profile: the floor plus the section, phase and profile overlays the profile selects through mios_build Profiles/PhaseRegistry.
// AI-related: usr/share/mios/mios.toml, src/mios-rs/mios-build/src/lib.rs, tools/drift-checks.py, tests/test-image-equivalence.sh, tests/bake-smoke.sh
// AI-functions: check

use crate::Report;
use mios_build::{PhaseRegistry, Profiles};
use std::collections::{BTreeSet, VecDeque};
use std::path::{Path, PathBuf};
use std::process::Command;

const CHECK: &str = "image-equivalence";
const SSOT: &str = "usr/share/mios/mios.toml";
/// Where the image records the profile it was built as; the build writes both.
const RECORDS: [&str; 2] = ["usr/lib/mios/version", "usr/lib/os-release"];
const RECORD_KEY: &str = "MIOS_PROFILES_DEFAULT";
/// The directories a login PATH searches, relative to the asserted root.
const PATH_DIRS: [&str; 6] = [
    "usr/bin",
    "usr/sbin",
    "usr/local/bin",
    "usr/local/sbin",
    "bin",
    "sbin",
];
/// Where an rpm database lives under a root; neither present means no rpm query can answer.
const RPMDB_DIRS: [&str; 2] = ["usr/lib/sysimage/rpm", "var/lib/rpm"];
/// The keys of [testing.smoke_components] that hold overlays rather than probes.
const OVERLAYS: [&str; 3] = ["sections", "phases", "profiles"];

/// How one probe kind is asserted against the root.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum Kind {
    /// Present under the root, following symlinks inside it.
    Exists,
    /// A regular file under the root.
    File,
    /// An executable regular file in one of PATH_DIRS.
    Command,
    /// A package the root's rpm database provides.
    Rpm,
}

/// The probe-kind keys a manifest table may carry. Anything else is a typo,
/// and a typo is an assertion nobody runs.
const KINDS: [(&str, Kind); 7] = [
    ("shims", Kind::Exists),
    ("units", Kind::File),
    ("python_entries", Kind::File),
    ("manpages", Kind::File),
    ("paths", Kind::Exists),
    ("commands", Kind::Command),
    ("rpm_sections", Kind::Rpm),
];

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
struct Probe {
    kind: Kind,
    item: String,
    origin: String,
}

impl Probe {
    fn label(&self) -> String {
        match self.kind {
            Kind::Command => format!("command {}", self.item),
            Kind::Rpm => format!("rpm {}", self.item),
            Kind::Exists | Kind::File => self.item.clone(),
        }
    }
}

/// What the caller asked for. `ssot` defaults to the root's own baked SSOT.
pub struct Options {
    pub root: PathBuf,
    pub ssot: Option<PathBuf>,
    pub profile: Option<String>,
    pub allow_tree_only: bool,
}

fn cannot_run(why: impl Into<String>) -> Report {
    Report {
        check: CHECK.to_string(),
        ok: false,
        could_not_run: Some(why.into()),
        summary: String::new(),
        findings: Vec::new(),
    }
}

/// Resolve `rel` under `root` the way the image itself would: symlinks are
/// followed, an absolute target restarts at `root`, and `..` never climbs out.
/// None when any component is absent or the chain loops.
fn resolve_in_root(root: &Path, rel: &str) -> Option<PathBuf> {
    let split = |s: &str| -> Vec<String> {
        s.split('/')
            .filter(|c| !c.is_empty() && *c != ".")
            .map(str::to_string)
            .collect()
    };
    let mut pending: VecDeque<String> = split(rel).into();
    let mut cur = root.to_path_buf();
    let mut hops = 0u32;
    while let Some(c) = pending.pop_front() {
        if c == ".." {
            if cur != root {
                cur.pop();
            }
            continue;
        }
        let next = cur.join(&c);
        let md = std::fs::symlink_metadata(&next).ok()?;
        if md.file_type().is_symlink() {
            hops += 1;
            if hops > 40 {
                return None;
            }
            let target = std::fs::read_link(&next).ok()?;
            let target = target.to_string_lossy().to_string();
            if target.starts_with('/') {
                cur = root.to_path_buf();
            }
            for part in split(&target).into_iter().rev() {
                pending.push_front(part);
            }
        } else {
            cur = next;
        }
    }
    Some(cur)
}

fn is_executable(md: &std::fs::Metadata) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        md.is_file() && md.permissions().mode() & 0o111 != 0
    }
    #[cfg(not(unix))]
    {
        md.is_file()
    }
}

fn present(root: &Path, kind: Kind, item: &str) -> bool {
    match kind {
        Kind::Exists => resolve_in_root(root, item).is_some(),
        Kind::File => resolve_in_root(root, item)
            .and_then(|p| std::fs::metadata(p).ok())
            .is_some_and(|m| m.is_file()),
        Kind::Command => PATH_DIRS.iter().any(|d| {
            resolve_in_root(root, &format!("{d}/{item}"))
                .and_then(|p| std::fs::metadata(p).ok())
                .is_some_and(|m| is_executable(&m))
        }),
        // Rpm probes are answered in a batch by rpm_missing.
        Kind::Rpm => false,
    }
}

/// The value the root records for MIOS_PROFILES_DEFAULT, per record file. A
/// record that is there but cannot be read is an error, not "none recorded".
fn recorded_profiles(root: &Path) -> Result<Vec<(String, String)>, String> {
    let mut out = Vec::new();
    for rec in RECORDS {
        let Some(p) = resolve_in_root(root, rec) else {
            continue;
        };
        let text = std::fs::read_to_string(p)
            .map_err(|e| format!("{rec} could not be read for its {RECORD_KEY}: {e}"))?;
        for line in text.lines() {
            if let Some(v) = line.trim().strip_prefix(&format!("{RECORD_KEY}=")) {
                out.push((rec.to_string(), v.trim().trim_matches('"').to_string()));
            }
        }
    }
    Ok(out)
}

fn strings(v: &toml::Value, at: &str) -> Result<Vec<String>, String> {
    let arr = v
        .as_array()
        .ok_or_else(|| format!("[testing.smoke_components]{at} is not a list"))?;
    arr.iter()
        .map(|x| {
            x.as_str()
                .map(str::to_string)
                .ok_or_else(|| format!("[testing.smoke_components]{at} holds a non-string"))
        })
        .collect()
}

/// The probes one manifest table declares. Overlay keys are skipped only in
/// the floor table; everywhere else they, like any unknown key, are an error.
fn probes_of(
    table: &toml::value::Table,
    at: &str,
    origin: &str,
    packages: Option<&toml::value::Table>,
    is_floor: bool,
) -> Result<Vec<Probe>, String> {
    let mut out = Vec::new();
    for (key, val) in table {
        if is_floor && OVERLAYS.contains(&key.as_str()) {
            continue;
        }
        let Some((_, kind)) = KINDS.iter().find(|(k, _)| k == key) else {
            return Err(format!(
                "[testing.smoke_components]{at}.{key} is not a probe kind (one of {})",
                KINDS.iter().map(|(k, _)| *k).collect::<Vec<_>>().join(", ")
            ));
        };
        for item in strings(val, &format!("{at}.{key}"))? {
            if *kind != Kind::Rpm {
                out.push(Probe {
                    kind: *kind,
                    item,
                    origin: origin.to_string(),
                });
                continue;
            }
            let pkgs = packages
                .and_then(|p| p.get(&item))
                .and_then(|s| s.get("pkgs"))
                .ok_or_else(|| {
                    format!(
                        "[testing.smoke_components]{at}.rpm_sections names {item:?}, \
                         which declares no [packages.{item}].pkgs"
                    )
                })?;
            for pkg in strings(
                pkgs,
                &format!("{at}.rpm_sections -> [packages.{item}].pkgs"),
            )? {
                out.push(Probe {
                    kind: Kind::Rpm,
                    item: pkg,
                    origin: origin.to_string(),
                });
            }
        }
    }
    Ok(out)
}

/// The rpm probes whose package the root's database does not provide.
fn rpm_missing(root: &Path, probes: &[&Probe]) -> Result<Vec<String>, String> {
    let mut missing = Vec::new();
    for p in probes {
        let out = Command::new("rpm")
            .arg("--root")
            .arg(root)
            .args(["-q", "--whatprovides", &p.item])
            .output()
            .map_err(|e| format!("rpm could not be run: {e}"))?;
        if !out.status.success() {
            missing.push(p.item.clone());
        }
    }
    Ok(missing)
}

fn int_at(v: &toml::Value, path: &[&str]) -> Option<i64> {
    path.iter()
        .try_fold(v, |acc, k| acc.get(*k))
        .and_then(|x| x.as_integer())
}

pub fn check(opts: &Options) -> Report {
    let Some(profile) = opts.profile.as_deref() else {
        return cannot_run("--profile is required: equivalence is asserted for a named profile");
    };

    // An image is asserted from inside itself; anything else is a staged tree
    // and must say so, or a host's /usr would pass for the image's.
    let root = match std::fs::canonicalize(&opts.root) {
        Ok(r) => r,
        Err(e) => return cannot_run(format!("root {} is unreadable: {e}", opts.root.display())),
    };
    if root != Path::new("/") && !opts.allow_tree_only {
        return cannot_run(format!(
            "root {} is not / -- an image is asserted from inside itself; \
             pass --allow-tree-only to assert a staged tree",
            root.display()
        ));
    }

    let baked = root.join(SSOT);
    let ssot = opts.ssot.clone().unwrap_or_else(|| baked.clone());
    let Ok(text) = std::fs::read_to_string(&ssot) else {
        return cannot_run(format!("{} could not be read", ssot.display()));
    };
    let Ok(val) = text.parse::<toml::Value>() else {
        return cannot_run(format!("{} did not parse", ssot.display()));
    };

    let profiles = match Profiles::from_toml_str(&text) {
        Ok(p) => p,
        Err(e) => return cannot_run(e),
    };
    if !profiles.names().iter().any(|n| n == profile) {
        return cannot_run(format!("profile {profile:?} is not declared in [profiles]"));
    }
    let (resolved, closure) = match (profiles.resolve(profile), profiles.closure(profile)) {
        (Ok(r), Ok(c)) => (r, c),
        (Err(e), _) | (_, Err(e)) => return cannot_run(e),
    };
    let registry = match PhaseRegistry::load_from_toml(&ssot) {
        Ok(r) => r,
        Err(e) => return cannot_run(e.to_string()),
    };
    let phases: Vec<String> = match registry.for_profile(&resolved) {
        Ok(p) => p.into_iter().map(|x| x.name).collect(),
        Err(e) => return cannot_run(e),
    };
    let packages = val.get("packages").and_then(|v| v.as_table());
    let sections: BTreeSet<String> = if resolved.all {
        packages
            .map(|t| {
                t.iter()
                    .filter(|(_, v)| v.is_table())
                    .map(|(k, _)| k.clone())
                    .collect()
            })
            .unwrap_or_default()
    } else {
        resolved.package_sections.clone()
    };

    let empty = toml::value::Table::new();
    let manifest = val
        .get("testing")
        .and_then(|t| t.get("smoke_components"))
        .and_then(|t| t.as_table())
        .unwrap_or(&empty);
    let floor = match probes_of(manifest, "", "floor", packages, true) {
        Ok(f) => f,
        Err(e) => return cannot_run(e),
    };

    let mut overlays: Vec<(String, Vec<Probe>)> = Vec::new();
    let selected = [
        (
            "sections",
            "section",
            sections.iter().cloned().collect::<Vec<_>>(),
        ),
        ("phases", "phase", phases),
        ("profiles", "profile", closure.clone()),
    ];
    for (key, tag, names) in selected {
        let Some(group) = manifest.get(key) else {
            continue;
        };
        let Some(group) = group.as_table() else {
            return cannot_run(format!("[testing.smoke_components].{key} is not a table"));
        };
        for name in names {
            let Some(t) = group.get(&name) else { continue };
            let Some(t) = t.as_table() else {
                return cannot_run(format!(
                    "[testing.smoke_components.{key}.{name}] is not a table"
                ));
            };
            let origin = format!("{tag}:{name}");
            match probes_of(t, &format!(".{key}.{name}"), &origin, packages, false) {
                Ok(p) => overlays.push((origin, p)),
                Err(e) => return cannot_run(e),
            }
        }
    }

    let total = floor.len() + overlays.iter().map(|(_, p)| p.len()).sum::<usize>();
    if total == 0 {
        return cannot_run(format!(
            "no assertions in [testing.smoke_components] of {}",
            ssot.display()
        ));
    }

    // Grow-only, anchored twice: the caller's floor may not sit below the
    // caller's own minimum, and the caller's minimum may not sit below the one
    // the image baked -- a scratch SSOT cannot lower what the image promised.
    let Some(min) = int_at(&val, &["testing", "min_smoke_components"]) else {
        return cannot_run("[testing].min_smoke_components is absent; the floor has no minimum");
    };
    if ssot != baked {
        let Some(baked_min) = std::fs::read_to_string(&baked)
            .ok()
            .and_then(|t| t.parse::<toml::Value>().ok())
            .and_then(|v| int_at(&v, &["testing", "min_smoke_components"]))
        else {
            return cannot_run(format!(
                "{} carries no [testing].min_smoke_components to anchor the grow-only floor",
                baked.display()
            ));
        };
        if min < baked_min {
            return cannot_run(format!(
                "min_smoke_components {min} is below the floor {baked_min} (grow-only)"
            ));
        }
    }
    if (floor.len() as i64) < min {
        return cannot_run(format!(
            "the floor asserts {} component(s), below [testing].min_smoke_components {min} (grow-only)",
            floor.len()
        ));
    }

    // One probe per (kind, item): the first origin that names it owns it.
    let mut seen: BTreeSet<(Kind, String)> = BTreeSet::new();
    let all: Vec<Probe> = floor
        .iter()
        .chain(overlays.iter().flat_map(|(_, p)| p.iter()))
        .filter(|p| seen.insert((p.kind, p.item.clone())))
        .cloned()
        .collect();

    let mut findings = Vec::new();
    let rpm: Vec<&Probe> = all.iter().filter(|p| p.kind == Kind::Rpm).collect();
    let has_rpmdb = RPMDB_DIRS
        .iter()
        .any(|d| resolve_in_root(&root, d).is_some_and(|p| p.is_dir()));
    let mut deferred = 0usize;
    if has_rpmdb {
        match rpm_missing(&root, &rpm) {
            Ok(m) => {
                for p in rpm.iter().filter(|p| m.contains(&p.item)) {
                    findings.push(format!("{}: {} missing", p.origin, p.label()));
                }
            }
            Err(e) => return cannot_run(format!("{} rpm probe(s) cannot run: {e}", rpm.len())),
        }
    } else if opts.allow_tree_only {
        // A staged tree has no package database by construction; the
        // deferral is counted and printed, never folded into "clean".
        deferred = rpm.len();
    } else if !rpm.is_empty() {
        return cannot_run(format!(
            "{} rpm probe(s) cannot run: {} carries no rpm database ({})",
            rpm.len(),
            root.display(),
            RPMDB_DIRS.join(" or ")
        ));
    }
    for p in all.iter().filter(|p| p.kind != Kind::Rpm) {
        if !present(&root, p.kind, &p.item) {
            findings.push(format!("{}: {} missing", p.origin, p.label()));
        }
    }

    let records = match recorded_profiles(&root) {
        Ok(r) => r,
        Err(e) => return cannot_run(e),
    };
    for (file, rec) in &records {
        if rec != profile {
            findings.push(format!(
                "image declares {RECORD_KEY}={rec} ({file}), caller asserts {profile}"
            ));
        }
    }

    let overlay_text = if overlays.is_empty() {
        "none".to_string()
    } else {
        overlays
            .iter()
            .map(|(o, p)| format!("{o} {}", p.len()))
            .collect::<Vec<_>>()
            .join(", ")
    };
    let record_text = if records.is_empty() {
        format!("no {RECORD_KEY} recorded")
    } else {
        format!("{RECORD_KEY} recorded as {profile}")
    };
    let deferred_text = if deferred > 0 {
        format!("; {deferred} rpm probe(s) NOT run (tree-only root has no rpm database)")
    } else {
        String::new()
    };
    let verdict = if findings.is_empty() {
        "clean".to_string()
    } else {
        format!("{} finding(s)", findings.len())
    };
    Report {
        check: CHECK.to_string(),
        ok: findings.is_empty(),
        could_not_run: None,
        summary: format!(
            "{verdict} -- profile {profile} (closure {}): floor {} probe(s) (min {min}), overlays: {overlay_text}; \
             {} asserted of {} declared; {record_text}{deferred_text}",
            closure.join(" > "),
            floor.len(),
            all.len() - deferred,
            total,
        ),
        findings,
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests {
    use super::*;

    const SSOT_T: &str = r#"
[build.phases]
list = [
  { ordinal = "01", name = "overlay", script = "01-overlay.sh", fatal = true, apply_class = "universal" },
  { ordinal = "02", name = "gpu", script = "02-gpu.sh", fatal = true, apply_class = "universal" },
]
[packages.base]
pkgs = ["bash"]
[packages.devcontainer]
pkgs = ["just"]
[profiles]
default = "full"
[profiles.core]
floor = true
phases = ["overlay"]
package_sections = ["base"]
[profiles.dev]
extends = ["core"]
package_sections = ["devcontainer"]
[profiles.full]
all = true
[testing]
min_smoke_components = 3
[testing.smoke_components]
shims = ["usr/libexec/mios/mios-doctor"]
units = ["usr/lib/systemd/system/mios.service"]
commands = ["podman"]
[testing.smoke_components.profiles.dev]
paths = ["usr/share/dev-only"]
[testing.smoke_components.sections.devcontainer]
commands = ["just"]
[testing.smoke_components.phases.gpu]
paths = ["usr/share/gpu-only"]
"#;
    const DOCTOR: &str = "usr/libexec/mios/mios-doctor";
    const UNIT: &str = "usr/lib/systemd/system/mios.service";
    const RPM: (&str, &str) = (
        "commands = [\"podman\"]",
        "commands = [\"podman\"]\nrpm_sections = [\"base\"]",
    );

    fn write(root: &Path, rel: &str, text: &str) {
        let path = root.join(rel);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, text).unwrap();
    }

    fn remove(root: &Path, rel: &str) {
        std::fs::remove_file(root.join(rel)).unwrap();
    }

    #[cfg(unix)]
    fn mode(root: &Path, rel: &str, bits: u32) {
        use std::os::unix::fs::PermissionsExt;
        let bits = std::fs::Permissions::from_mode(bits);
        std::fs::set_permissions(root.join(rel), bits).unwrap();
    }

    #[cfg(unix)]
    fn link(root: &Path, target: &str, rel: &str) {
        std::os::unix::fs::symlink(target, root.join(rel)).unwrap();
    }

    /// A staged tree that holds everything SSOT_T names.
    #[cfg(unix)]
    fn staged() -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        for f in [DOCTOR, UNIT, "usr/share/dev-only", "usr/share/gpu-only"] {
            write(root, f, "x");
        }
        for f in ["usr/bin/podman", "usr/bin/just"] {
            write(root, f, "#!/bin/sh\n");
            mode(root, f, 0o755);
        }
        link(root, "usr/bin", "bin");
        write(root, SSOT, SSOT_T);
        dir
    }

    fn edited(edits: &[(&str, &str)]) -> String {
        let mut text = SSOT_T.to_string();
        for (from, to) in edits {
            assert!(text.contains(from), "nothing to edit: {from}");
            text = text.replacen(from, to, 1);
        }
        text
    }

    enum Want {
        /// The whole summary of a clean tree.
        Clean(&'static str),
        /// Every finding, in order.
        Findings(&'static [&'static str]),
        /// Why the check could not run, with the root written as ROOT.
        CannotRun(&'static str),
    }
    use Want::{CannotRun, Clean, Findings};

    type Change = fn(&Path);
    type Edits = &'static [(&'static str, &'static str)];
    /// Case, profile, edits to the image's own SSOT, edits to one the caller
    /// passes, change to the tree, and the wanted outcome.
    type Row = (
        &'static str,
        &'static str,
        Edits,
        Option<Edits>,
        Change,
        Want,
    );

    #[cfg(unix)]
    #[test]
    fn image_against_profile() {
        const CORE: &str = "clean -- profile core (closure core): floor 3 probe(s) (min 3), overlays: none; 3 asserted of 3 declared; no MIOS_PROFILES_DEFAULT recorded";
        const NONE: Change = |_| {};
        const MANIFEST: &str = "shims = [\"usr/libexec/mios/mios-doctor\"]\nunits = [\"usr/lib/systemd/system/mios.service\"]\ncommands = [\"podman\"]\n";
        let rows: &[Row] = &[
            ("core is the floor, no overlay", "core", &[], None, NONE, Clean(CORE)),
            (
                "dev adds its section and its own overlay",
                "dev",
                &[],
                None,
                NONE,
                Clean("clean -- profile dev (closure core > dev): floor 3 probe(s) (min 3), overlays: section:devcontainer 1, profile:dev 1; 5 asserted of 5 declared; no MIOS_PROFILES_DEFAULT recorded"),
            ),
            (
                "full adds every section and phase",
                "full",
                &[],
                None,
                NONE,
                Clean("clean -- profile full (closure full): floor 3 probe(s) (min 3), overlays: section:devcontainer 1, phase:gpu 1; 5 asserted of 5 declared; no MIOS_PROFILES_DEFAULT recorded"),
            ),
            (
                "each miss names its origin",
                "dev",
                &[],
                None,
                |r| {
                    remove(r, DOCTOR);
                    remove(r, "usr/share/dev-only");
                    remove(r, "usr/bin/just");
                },
                Findings(&[
                    "floor: usr/libexec/mios/mios-doctor missing",
                    "section:devcontainer: command just missing",
                    "profile:dev: usr/share/dev-only missing",
                ]),
            ),
            (
                "a command must be executable",
                "core",
                &[],
                None,
                |r| mode(r, "usr/bin/podman", 0o644),
                Findings(&["floor: command podman missing"]),
            ),
            (
                "an absolute link resolves inside the root",
                "core",
                &[],
                None,
                |r| {
                    remove(r, DOCTOR);
                    link(r, "/usr/lib/systemd/system/mios.service", DOCTOR);
                },
                Clean(CORE),
            ),
            (
                "an absolute link to a host file does not count",
                "core",
                &[],
                None,
                |r| {
                    remove(r, DOCTOR);
                    link(r, "/etc/passwd", DOCTOR);
                },
                Findings(&["floor: usr/libexec/mios/mios-doctor missing"]),
            ),
            (
                "the image records another profile",
                "core",
                &[],
                None,
                |r| write(r, "usr/lib/mios/version", "MIOS_VERSION=0.3.0\nMIOS_PROFILES_DEFAULT=full\n"),
                Findings(&["image declares MIOS_PROFILES_DEFAULT=full (usr/lib/mios/version), caller asserts core"]),
            ),
            (
                "the image records this profile",
                "core",
                &[],
                None,
                |r| write(r, "usr/lib/os-release", "MIOS_PROFILES_DEFAULT=\"core\"\n"),
                Clean("clean -- profile core (closure core): floor 3 probe(s) (min 3), overlays: none; 3 asserted of 3 declared; MIOS_PROFILES_DEFAULT recorded as core"),
            ),
            (
                "a profile record that cannot be read",
                "core",
                &[],
                None,
                |r| std::fs::create_dir_all(r.join("usr/lib/mios/version")).unwrap(),
                CannotRun("usr/lib/mios/version could not be read for its MIOS_PROFILES_DEFAULT: Is a directory (os error 21)"),
            ),
            ("an undeclared profile", "zz-planted", &[], None, NONE, CannotRun("profile \"zz-planted\" is not declared in [profiles]")),
            ("no SSOT", "core", &[], None, |r| remove(r, SSOT), CannotRun("ROOT/usr/share/mios/mios.toml could not be read")),
            ("an SSOT that does not parse", "core", &[(SSOT_T, "[build")], None, NONE, CannotRun("ROOT/usr/share/mios/mios.toml did not parse")),
            (
                "an emptied manifest",
                "core",
                &[],
                Some(&[
                    (MANIFEST, ""),
                    ("[testing.smoke_components.profiles.dev]\npaths = [\"usr/share/dev-only\"]\n", ""),
                    ("[testing.smoke_components.phases.gpu]\npaths = [\"usr/share/gpu-only\"]\n", ""),
                    ("[testing.smoke_components.sections.devcontainer]\ncommands = [\"just\"]\n", ""),
                ]),
                NONE,
                CannotRun("no assertions in [testing.smoke_components] of ROOT/passed.toml"),
            ),
            (
                "a lowered minimum",
                "core",
                &[],
                Some(&[("components = 3", "components = 2")]),
                NONE,
                CannotRun("min_smoke_components 2 is below the floor 3 (grow-only)"),
            ),
            (
                "a floor below its minimum",
                "core",
                &[],
                Some(&[("components = 3", "components = 4")]),
                NONE,
                CannotRun("the floor asserts 3 component(s), below [testing].min_smoke_components 4 (grow-only)"),
            ),
            (
                "a misspelled probe kind",
                "core",
                &[],
                Some(&[("units = [", "unit = [")]),
                NONE,
                CannotRun("[testing.smoke_components].unit is not a probe kind (one of shims, units, python_entries, manpages, paths, commands, rpm_sections)"),
            ),
            (
                "packages of a staged tree are deferred, and said to be",
                "core",
                &[RPM],
                None,
                NONE,
                Clean("clean -- profile core (closure core): floor 4 probe(s) (min 3), overlays: none; 3 asserted of 4 declared; no MIOS_PROFILES_DEFAULT recorded; 1 rpm probe(s) NOT run (tree-only root has no rpm database)"),
            ),
            (
                "a package section nothing declares",
                "core",
                &[(RPM.0, "commands = [\"podman\"]\nrpm_sections = [\"zz-planted\"]")],
                None,
                NONE,
                CannotRun("[testing.smoke_components].rpm_sections names \"zz-planted\", which declares no [packages.zz-planted].pkgs"),
            ),
        ];
        let mut failed = Vec::new();
        for (name, profile, baked, passed, change, want) in rows {
            let dir = staged();
            let root = std::fs::canonicalize(dir.path()).unwrap();
            write(&root, SSOT, &edited(baked));
            let ssot = passed.map(|edits| {
                write(&root, "passed.toml", &edited(edits));
                root.join("passed.toml")
            });
            change(&root);
            let report = check(&Options {
                root: root.clone(),
                ssot,
                profile: Some(profile.to_string()),
                allow_tree_only: true,
            });
            let why = report
                .could_not_run
                .as_deref()
                .map(|w| w.replace(root.to_str().unwrap(), "ROOT"));
            let (status, met) = match want {
                Clean(s) => ("clean", report.ok && report.summary == *s),
                Findings(f) => (
                    "violations",
                    report.findings == *f && !report.summary.starts_with("clean"),
                ),
                CannotRun(w) => ("could_not_run", why.as_deref() == Some(*w)),
            };
            let json: serde_json::Value = serde_json::from_str(&report.render_json()).unwrap();
            if !met || json["status"] != status {
                failed.push(format!(
                    "{name}: {why:?} {:?} {:#?}",
                    report.summary, report.findings
                ));
            }
        }
        assert!(failed.is_empty(), "{}", failed.join("\n"));
    }

    /// What the caller must say, how paths resolve, and a root whose package
    /// database is there but answers nothing.
    #[cfg(unix)]
    #[test]
    fn caller_paths_and_package_database() {
        let dir = staged();
        let root = dir.path();
        let run = |root: &Path, profile: Option<&str>, tree: bool| {
            check(&Options {
                root: root.to_path_buf(),
                ssot: None,
                profile: profile.map(str::to_string),
                allow_tree_only: tree,
            })
        };
        let refused = |r: Report, why: &str| {
            r.code() == crate::EXIT_CANNOT_RUN && r.could_not_run.is_some_and(|w| w.contains(why))
        };
        let mut rows = vec![
            (
                "no profile",
                refused(run(root, None, true), "--profile is required"),
            ),
            (
                "a staged tree not declared as one",
                refused(run(root, Some("core"), false), "pass --allow-tree-only"),
            ),
            (
                "no such root",
                refused(
                    run(&root.join("absent"), Some("core"), true),
                    "is unreadable",
                ),
            ),
            (
                "a linked directory resolves",
                resolve_in_root(root, "bin/podman").is_some(),
            ),
            (
                "climbing out stays in the root",
                resolve_in_root(root, "../../../etc/passwd").is_none(),
            ),
        ];
        write(root, SSOT, &edited(&[RPM]));
        std::fs::create_dir_all(root.join(RPMDB_DIRS[0])).unwrap();
        let r = run(root, Some("core"), true);
        rows.push((
            "an unanswered package database is never deferred",
            r.code() != crate::EXIT_CLEAN && !r.summary.contains("NOT run"),
        ));
        let failed: Vec<&str> = rows.iter().filter(|r| !r.1).map(|r| r.0).collect();
        assert!(failed.is_empty(), "{failed:?}");
    }
}
