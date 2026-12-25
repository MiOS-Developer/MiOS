// AI-hint: Rust port of usr/libexec/mios/flatpaks-manage.sh; every flatpak call is an explicit argv vector, never an interpolated string.
// AI-related: usr/libexec/mios/flatpaks-manage.sh, usr/libexec/mios/mios-flatpak-install
// AI-functions: main, plan, run_plan, exec_flatpak
use std::env;
use std::os::unix::process::CommandExt;
use std::path::Path;
use std::process::{Command, ExitCode, Stdio};

const INSTALL_HELPER: &str = "/usr/libexec/mios/mios-flatpak-install";
const BAKE_STATE: &str = "/usr/lib/mios/state/flatpak-bake.env";
const SYS_NI: [&str; 3] = ["--system", "--noninteractive", "--assumeyes"];
const USAGE: &str = "mios-flatpaks: operator wrapper over the system-wide Flatpak surface\n\
  list|ls [flatpak-list-args]     installed system apps\n\
  add|install [remote] <ref>...   install (remote:ref or a leading remote name)\n\
  remove|uninstall|rm <ref>...    uninstall\n\
  update|upgrade                  update everything\n\
  search <term>                   search remotes\n\
  bake-state                      show the image-bake flatpak state\n";

/// One external command to run, in order; the first non-zero status stops the plan.
#[derive(Debug, PartialEq)]
pub enum Step {
    Flatpak(Vec<String>),
    Helper(String),
}

fn s(v: &[&str]) -> Vec<String> {
    v.iter().map(|x| x.to_string()).collect()
}

fn with(prefix: &[&str], rest: &[String]) -> Vec<String> {
    let mut a = s(prefix);
    a.extend_from_slice(rest);
    a
}

pub fn list_argv(rest: &[String]) -> Vec<String> {
    with(
        &[
            "list",
            "--system",
            "--app",
            "--columns=application,version,branch,origin",
        ],
        rest,
    )
}

pub fn install_argv(remote: &str, refs: &[String]) -> Vec<String> {
    let mut a = s(&["install"]);
    a.extend(s(&SYS_NI));
    a.push(remote.to_string());
    a.extend_from_slice(refs);
    a
}

pub fn remove_argv(refs: &[String]) -> Vec<String> {
    let mut a = s(&["uninstall"]);
    a.extend(s(&SYS_NI));
    a.extend(
        refs.iter()
            .map(|r| r.split_once(':').map_or(r.as_str(), |(_, p)| p).to_string()),
    );
    a
}

pub fn update_argv(rest: &[String]) -> Vec<String> {
    let mut a = s(&["update"]);
    a.extend(s(&SYS_NI));
    a.extend_from_slice(rest);
    a
}

/// Install plan; `is_remote` answers whether a name is a configured remote, `helper` whether the install helper exists.
pub fn add_plan(args: &[String], is_remote: &dyn Fn(&str) -> bool, helper: bool) -> Vec<Step> {
    if args.len() > 1 && is_remote(&args[0]) {
        return vec![Step::Flatpak(install_argv(&args[0], &args[1..]))];
    }
    args.iter()
        .map(|a| match a.split_once(':') {
            Some((r, p)) => Step::Flatpak(install_argv(r, &[p.to_string()])),
            None if helper => Step::Helper(a.clone()),
            None => Step::Flatpak(install_argv("flathub", std::slice::from_ref(a))),
        })
        .collect()
}

fn remote_exists(name: &str) -> bool {
    Command::new("flatpak")
        .args(["remotes", "--columns=name"])
        .stderr(Stdio::null())
        .output()
        .map(|o| {
            String::from_utf8_lossy(&o.stdout)
                .lines()
                .any(|l| l == name)
        })
        .unwrap_or(false)
}

fn is_root() -> bool {
    // SAFETY-free: read the effective uid from /proc rather than calling libc.
    std::fs::read_to_string("/proc/self/status")
        .ok()
        .and_then(|t| {
            t.lines()
                .find(|l| l.starts_with("Uid:"))
                .and_then(|l| l.split_whitespace().nth(2).map(|u| u == "0"))
        })
        .unwrap_or(false)
}

fn sanitize_runtime_dir() {
    if !is_root() {
        return;
    }
    if let Ok(d) = env::var("XDG_RUNTIME_DIR") {
        if !d.is_empty() {
            use std::os::unix::fs::MetadataExt;
            let owner = std::fs::metadata(&d).map(|m| m.uid()).ok();
            if owner != Some(0) {
                env::remove_var("XDG_RUNTIME_DIR");
                if Path::new("/run/user/0").is_dir() {
                    env::set_var("XDG_RUNTIME_DIR", "/run/user/0");
                }
            }
        }
    }
}

fn status_code(st: std::io::Result<std::process::ExitStatus>) -> u8 {
    match st {
        Ok(s) => s.code().map(|c| c as u8).unwrap_or(1),
        Err(e) => {
            eprintln!("mios-flatpaks: {e}");
            127
        }
    }
}

fn run_plan(plan: Vec<Step>) -> u8 {
    for step in plan {
        let st = match &step {
            Step::Flatpak(a) => Command::new("flatpak").args(a).status(),
            Step::Helper(r) => Command::new(INSTALL_HELPER).arg(r).status(),
        };
        let c = status_code(st);
        if c != 0 {
            return c;
        }
    }
    0
}

fn sudo_reexec(verb: &str, rest: &[String]) -> ExitCode {
    let me = mios_resolver::folded::own_path()
        .map(|p| p.to_string_lossy().into_owned())
        .unwrap_or_else(|_| "mios-flatpaks".into());
    let sudo = env::var("MIOS_FLATPAKS_SUDO").unwrap_or_else(|_| "sudo".into());
    let e = Command::new(sudo)
        .arg("-E")
        .arg(me)
        .arg(verb)
        .args(rest)
        .exec();
    eprintln!("mios-flatpaks: sudo: {e}");
    ExitCode::from(127)
}

pub fn main() -> ExitCode {
    let argv: Vec<String> = env::args().skip(1).collect();
    sanitize_runtime_dir();
    let cmd = argv.first().map(String::as_str).unwrap_or("list");
    let rest: &[String] = if argv.is_empty() { &[] } else { &argv[1..] };
    let code = match cmd {
        "list" | "ls" => run_plan(vec![Step::Flatpak(list_argv(rest))]),
        "add" | "install" => {
            if rest.is_empty() {
                eprintln!("Usage: mios-flatpaks add [remote] <ref>... OR mios-flatpaks add <remote:ref>...");
                return ExitCode::from(2);
            }
            if !is_root() {
                return sudo_reexec("add", rest);
            }
            run_plan(add_plan(
                rest,
                &remote_exists,
                Path::new(INSTALL_HELPER).is_file() && is_exec(INSTALL_HELPER),
            ))
        }
        "remove" | "uninstall" | "rm" => {
            if rest.is_empty() {
                eprintln!("Mios-flatpaks remove <ref>");
                return ExitCode::from(2);
            }
            if !is_root() {
                return sudo_reexec("remove", rest);
            }
            run_plan(vec![Step::Flatpak(remove_argv(rest))])
        }
        "update" | "upgrade" => {
            if !is_root() {
                return sudo_reexec("update", rest);
            }
            run_plan(vec![Step::Flatpak(update_argv(rest))])
        }
        "search" => {
            if rest.is_empty() {
                eprintln!("Mios-flatpaks search <term>");
                return ExitCode::from(2);
            }
            run_plan(vec![Step::Flatpak(with(&["search"], rest))])
        }
        "bake-state" => {
            match std::fs::read_to_string(BAKE_STATE) {
                Ok(t) => print!("{t}"),
                Err(_) => println!("No bake state recorded"),
            }
            0
        }
        "--help" | "-h" | "help" => {
            print!("{USAGE}");
            0
        }
        other => {
            eprintln!("Mios-flatpaks: unknown verb '{other}'");
            2
        }
    };
    ExitCode::from(code)
}

fn is_exec(p: &str) -> bool {
    use std::os::unix::fs::PermissionsExt;
    std::fs::metadata(p)
        .map(|m| m.permissions().mode() & 0o111 != 0)
        .unwrap_or(false)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn remote_prefix_batches() {
        let a: Vec<String> = s(&["flathub", "a.b", "c.d"]);
        let p = add_plan(&a, &|r| r == "flathub", true);
        assert_eq!(
            p,
            vec![Step::Flatpak(s(&[
                "install",
                "--system",
                "--noninteractive",
                "--assumeyes",
                "flathub",
                "a.b",
                "c.d"
            ]))]
        );
    }
    #[test]
    fn colon_refs_split() {
        let p = add_plan(&s(&["r:x"]), &|_| false, true);
        assert_eq!(p, vec![Step::Flatpak(install_argv("r", &s(&["x"])))]);
    }
    #[test]
    fn plain_refs_and_the_other_verbs() {
        let flathub = |r: &str| Step::Flatpak(install_argv("flathub", &s(&[r])));
        assert_eq!(
            add_plan(&s(&["a.b", "c.d"]), &|_| false, false),
            [flathub("a.b"), flathub("c.d")]
        );
        assert_eq!(
            add_plan(&s(&["a.b"]), &|_| false, true),
            [Step::Helper("a.b".into())]
        );
        let ni = "--system --noninteractive --assumeyes";
        assert_eq!(
            remove_argv(&s(&["flathub:a.b", "c.d"])).join(" "),
            format!("uninstall {ni} a.b c.d")
        );
        assert_eq!(
            update_argv(&s(&["--appstream"])).join(" "),
            format!("update {ni} --appstream")
        );
    }
}
