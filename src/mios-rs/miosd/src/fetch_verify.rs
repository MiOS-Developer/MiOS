// AI-hint: `miosd fetch-verify git|file|record`: fail-closed verification of what a network-fetch bake pulled (task_1645). `git` checks a checkout's HEAD against the commit(s) the remote names for the pinned ref (annotated tags peel); `file` checks a download's sha256 against a recorded value; every pass appends one line to the SBOM fetch-refs.tsv (ADR-0003: resolved refs are build output, never SSOT).
// AI-related: automation/66-bake-quickshell.sh, automation/69-bake-lookingglass-client.sh, automation/73-model-prep.sh, automation/68-bake-kvmfr.sh, usr/share/mios/mios.toml [build.fetch_verify]

use std::io::{Read, Write};
use std::path::Path;
use std::process::Command;

use clap::Subcommand;
use sha2::{Digest, Sha256};

#[derive(Subcommand, Debug, Clone)]
pub enum FetchVerifyCommand {
    /// Verify a git checkout's HEAD is a commit the remote names for the ref
    Git {
        #[arg(long)]
        name: String,
        #[arg(long)]
        url: String,
        #[arg(long = "ref")]
        git_ref: String,
        #[arg(long)]
        dir: String,
        #[arg(long)]
        sbom: String,
    },
    /// Verify a downloaded file's sha256 (when --expect is given) and record it
    File {
        #[arg(long)]
        name: String,
        #[arg(long)]
        url: String,
        #[arg(long, default_value = "")]
        rev: String,
        #[arg(long)]
        path: String,
        #[arg(long, default_value = "")]
        expect: String,
        #[arg(long)]
        sbom: String,
    },
    /// Append a resolved input (name kind source ref digest) to the SBOM
    Record {
        #[arg(long)]
        name: String,
        #[arg(long)]
        kind: String,
        #[arg(long)]
        source: String,
        #[arg(long = "ref")]
        git_ref: String,
        #[arg(long)]
        digest: String,
        #[arg(long)]
        sbom: String,
    },
}

fn is_sha(s: &str, len: usize) -> bool {
    s.len() == len && s.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

/// Commits a remote names for `r`: peeled tag, tag, branch, or the 40-hex value itself.
pub fn remote_commits(lines: &str, r: &str) -> Vec<String> {
    if is_sha(r, 40) {
        return vec![r.to_owned()];
    }
    let (peeled, tag, head) = (
        format!("refs/tags/{r}^{{}}"),
        format!("refs/tags/{r}"),
        format!("refs/heads/{r}"),
    );
    lines
        .lines()
        .filter_map(|l| {
            let mut p = l.split_whitespace();
            let (sha, name) = (p.next()?, p.next()?);
            (is_sha(sha, 40) && (name == peeled || name == tag || name == head))
                .then(|| sha.to_owned())
        })
        .collect()
}

pub fn sha256_file(p: &Path) -> Result<String, String> {
    let mut f = std::fs::File::open(p).map_err(|e| format!("{}: {e}", p.display()))?;
    let (mut h, mut buf) = (Sha256::new(), vec![0u8; 1 << 20]);
    loop {
        let n = f.read(&mut buf).map_err(|e| e.to_string())?;
        if n == 0 {
            break;
        }
        h.update(&buf[..n]);
    }
    Ok(h.finalize().iter().map(|b| format!("{b:02x}")).collect())
}

fn clean(s: &str) -> Result<String, String> {
    if s.contains(['\t', '\n', '\r']) {
        return Err("field contains a tab or newline".into());
    }
    Ok(s.to_owned())
}

fn record(sbom: &str, f: [&str; 5]) -> Result<(), String> {
    let f = f.iter().map(|s| clean(s)).collect::<Result<Vec<_>, _>>()?;
    if let Some(d) = Path::new(sbom).parent() {
        std::fs::create_dir_all(d).map_err(|e| format!("{}: {e}", d.display()))?;
    }
    let mut o = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(sbom)
        .map_err(|e| format!("{sbom}: {e}"))?;
    writeln!(o, "{}", f.join("\t")).map_err(|e| e.to_string())
}

pub fn run(cmd: &FetchVerifyCommand) -> Result<(), String> {
    match cmd {
        FetchVerifyCommand::Git {
            name,
            url,
            git_ref,
            dir,
            sbom,
        } => {
            let head = Command::new("git")
                .args(["-C", dir, "rev-parse", "HEAD"])
                .output()
                .map_err(|e| format!("git: {e}"))?;
            let head = String::from_utf8_lossy(&head.stdout).trim().to_owned();
            if !is_sha(&head, 40) {
                return Err(format!("{name}: no commit checked out in {dir}"));
            }
            let want = if is_sha(git_ref, 40) {
                vec![git_ref.clone()]
            } else {
                let o = Command::new("git")
                    .args(["ls-remote", url])
                    .output()
                    .map_err(|e| format!("git: {e}"))?;
                if !o.status.success() {
                    return Err(format!("{name}: ls-remote {url} failed"));
                }
                remote_commits(&String::from_utf8_lossy(&o.stdout), git_ref)
            };
            if !want.contains(&head) {
                return Err(format!(
                    "{name}: {git_ref} is {head}, remote names '{}'; refusing a tampered or moved source",
                    want.join(",")
                ));
            }
            record(sbom, [name, "git", url, git_ref, &head])
        }
        FetchVerifyCommand::File {
            name,
            url,
            rev,
            path,
            expect,
            sbom,
        } => {
            let got = sha256_file(Path::new(path))?;
            let want = expect.to_ascii_lowercase();
            if !want.is_empty() && (!is_sha(&want, 64) || want != got) {
                let _ = std::fs::remove_file(path);
                return Err(format!(
                    "{name}: sha256 {got} != recorded {want}; file removed"
                ));
            }
            record(sbom, [name, "http", url, rev, &got])
        }
        FetchVerifyCommand::Record {
            name,
            kind,
            source,
            git_ref,
            digest,
            sbom,
        } => record(sbom, [name, kind, source, git_ref, digest]),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn peels_and_rejects() {
        let l = format!(
            "{a}\trefs/tags/v1\n{b}\trefs/tags/v1^{{}}\n",
            a = "a".repeat(40),
            b = "b".repeat(40)
        );
        assert_eq!(remote_commits(&l, "v1").len(), 2);
        assert!(remote_commits(&l, "v2").is_empty());
    }

    #[test]
    fn a_file_is_kept_and_recorded_only_with_its_checksum() {
        const ABC: &str = "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad";
        let dir = tempfile::tempdir().unwrap();
        let (file, sbom) = (dir.path().join("m.gguf"), dir.path().join("new/refs.tsv"));
        let text = |path: &Path| path.display().to_string();
        for (name, expect, refused) in [
            ("plain", String::new(), None),
            ("known", ABC.to_uppercase(), None),
            ("wrong", "0".repeat(64), Some("!= recorded 0000")),
            ("short", ABC[..63].into(), Some("file removed")),
            ("a\tb", String::new(), Some("tab or newline")),
        ] {
            std::fs::write(&file, "abc").unwrap();
            let before = std::fs::read_to_string(&sbom).unwrap_or_default();
            let done = run(&FetchVerifyCommand::File {
                name: name.into(),
                url: "u".into(),
                rev: "r".into(),
                path: text(&file),
                expect,
                sbom: text(&sbom),
            });
            let after = std::fs::read_to_string(&sbom).unwrap_or_default();
            if let Some(why) = refused {
                assert!(done.unwrap_err().contains(why), "{name}");
                assert_eq!(after, before, "{name}");
                assert_eq!(file.exists(), name == "a\tb", "{name}");
            } else {
                done.unwrap();
                assert_eq!(after, format!("{before}{name}\thttp\tu\tr\t{ABC}\n"));
                assert!(file.exists(), "{name}");
            }
        }
    }
}
