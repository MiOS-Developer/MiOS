// AI-hint: Native port of mios_root_merge (installation/mios-common.sh): make <root> the Git worktree of <repo>@<branch>, then prove it.
// AI-related: automation/lib/root-merge.sh, installation/mios-common.sh
use std::path::Path;
use std::process::Command;

fn git(real: &Path, args: &[&str]) -> Result<String, String> {
    let safe = format!("safe.directory={}", real.display());
    let out = Command::new("git").arg("-c").arg(&safe).arg("-C").arg(real).args(args).output()
        .map_err(|e| format!("git {}: {e}", args.join(" ")))?;
    let text = String::from_utf8_lossy(&out.stdout).trim().to_string();
    if out.status.success() { Ok(text) } else {
        Err(format!("git {} failed: {}", args.join(" "), String::from_utf8_lossy(&out.stderr).trim()))
    }
}

/// Errors carry the same `[root-merge]` wording as the bash implementation.
pub fn root_merge(root: &str, repo: &str, branch: &str) -> Result<(), String> {
    if root.is_empty() { return Err("[root-merge] empty root".into()); }
    if repo.is_empty() { return Err("[root-merge] empty repository".into()); }
    let branch = if branch.is_empty() { "main" } else { branch };
    std::fs::create_dir_all(root).map_err(|e| format!("[root-merge] cannot create root {root}: {e}"))?;
    let real = std::fs::canonicalize(root).map_err(|e| format!("[root-merge] {e}"))?;
    if !real.join(".git").exists() {
        git(&real, &["init", "-q", "-b", branch]).map_err(|e| format!("[root-merge] git init {} failed: {e}", real.display()))?;
    }
    let top = git(&real, &["rev-parse", "--show-toplevel"]).unwrap_or_default();
    if Path::new(&top) != real {
        return Err(format!("[root-merge] {}/.git is not the Git top level of {} (resolved '{top}')", real.display(), real.display()));
    }
    let has_origin = git(&real, &["remote", "get-url", "origin"]).is_ok();
    git(&real, &["remote", if has_origin { "set-url" } else { "add" }, "origin", repo])?;
    git(&real, &["config", "core.autocrlf", "false"])?;
    git(&real, &["fetch", "-q", "--depth=1", "origin", branch])
        .map_err(|e| format!("[root-merge] fetch {branch} from {repo} failed: {e}"))?;
    git(&real, &["reset", "-q", "--hard", "FETCH_HEAD"])?;
    git(&real, &["checkout", "-q", "-B", branch])?;
    git(&real, &["config", &format!("branch.{branch}.remote"), "origin"])?;
    git(&real, &["config", &format!("branch.{branch}.merge"), &format!("refs/heads/{branch}")])?;
    if git(&real, &["rev-parse", "HEAD"])? != git(&real, &["rev-parse", "FETCH_HEAD"])? {
        return Err(format!("[root-merge] HEAD is not the fetched {branch}"));
    }
    if git(&real, &["symbolic-ref", "--short", "HEAD"])? != branch {
        return Err(format!("[root-merge] HEAD is not on {branch}"));
    }
    git(&real, &["diff", "--quiet", "--exit-code"])
        .map_err(|_| format!("[root-merge] tracked files differ from {branch} after the merge"))?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_empty_arguments() {
        assert!(root_merge("", "r", "main").unwrap_err().contains("empty root"));
        assert!(root_merge("/x", "", "main").unwrap_err().contains("empty repository"));
    }

    #[test]
    fn merges_a_scratch_repo() {
        let t = tempfile::tempdir().unwrap();
        let src = t.path().join("src");
        std::fs::create_dir(&src).unwrap();
        let g = |a: &[&str]| assert!(Command::new("git").arg("-C").arg(&src).args(a).status().unwrap().success());
        g(&["init", "-q", "-b", "main"]);
        std::fs::write(src.join("f"), "x").unwrap();
        g(&["add", "f"]);
        g(&["-c", "user.name=t", "-c", "user.email=t@t", "commit", "-qm", "c"]);
        let root = t.path().join("root");
        root_merge(root.to_str().unwrap(), src.to_str().unwrap(), "main").unwrap();
        assert!(root.join("f").is_file());
        assert!(root_merge(root.to_str().unwrap(), src.to_str().unwrap(), "nope").is_err());
    }
}
