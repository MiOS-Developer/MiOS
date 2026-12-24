// AI-hint: Pipeline, gate numbering, and DAG integrity checks for miosd drift runner.
// AI-related: automation/98-drift-checks.sh, ROADMAP.md

use super::{Check, DriftCtx, Verdict};

pub struct PipelineNumberingCheck;
impl Check for PipelineNumberingCheck {
    fn id(&self) -> &'static str {
        "check_pipeline_numbering"
    }
    fn describe(&self) -> &'static str {
        "Assert dense 1..N ordinal numbering across pipeline stages and drift checks"
    }
    fn run(&self, ctx: &DriftCtx) -> Verdict {
        if ctx.in_image {
            return Verdict::Skip(
                "Skipping pipeline numbering check in OCI build context".to_string(),
            );
        }
        // task_980. This used to read ctx.in_image for the early skip above and
        // then return a constant Pass -- "ordinals verified dense" about a tree
        // it never opened. Naming the parameter `ctx` was the only thing that
        // made it look implemented. Ported from the bash twin's three assertions.
        let mut bad: Vec<String> = Vec::new();

        let gate = ctx.root.join("automation/98-drift-checks.sh");
        match std::fs::read_to_string(&gate) {
            Ok(text) => {
                // A hand-written "[98-drift-checks] (7)" label competes with the
                // SSOT ordinal in drift-gate-index.tsv for being the check number.
                let n = text
                    .lines()
                    .filter(|l| {
                        let Some(i) = l.find("[98-drift-checks]") else {
                            return false;
                        };
                        let rest = l[i + "[98-drift-checks]".len()..].trim_start();
                        rest.starts_with('(')
                            && rest[1..]
                                .split(')')
                                .next()
                                .map(|d| !d.is_empty() && d.chars().all(|c| c.is_ascii_digit()))
                                .unwrap_or(false)
                    })
                    .count();
                if n > 0 {
                    bad.push(format!(
                        "{n} hand-written check label(s) reintroduced in 98-drift-checks.sh"
                    ));
                }
            }
            Err(e) => bad.push(format!("automation/98-drift-checks.sh unreadable: {e}")),
        }

        let build = ctx.root.join("automation/build.sh");
        match std::fs::read_to_string(&build) {
            Ok(text) => {
                if text.contains("Step count in chain: $(ls") && text.contains("wc -l") {
                    bad.push(
                        "build.sh re-counts the chain via ls|wc -l instead of $SCRIPT_COUNT"
                            .to_string(),
                    );
                }
            }
            Err(e) => bad.push(format!("automation/build.sh unreadable: {e}")),
        }

        // The bash twin skips this when the index is absent, which is an
        // Empty-Set Pass. A missing SSOT projection is exactly what this suite
        // exists to catch, so here it fails.
        let idx = ctx
            .root
            .join("usr/share/mios/reference/drift-gate-index.tsv");
        match std::fs::read_to_string(&idx) {
            Ok(text) => {
                let mut n = 0u32;
                let mut gap: Option<String> = None;
                for line in text.lines().skip(1) {
                    let Some(first) = line.split('\t').next() else {
                        continue;
                    };
                    if first.is_empty() || !first.chars().all(|c| c.is_ascii_digit()) {
                        continue;
                    }
                    n += 1;
                    if first.parse::<u32>().ok() != Some(n) {
                        gap = Some(first.to_string());
                        break;
                    }
                }
                if n == 0 {
                    bad.push("drift-gate-index.tsv carries no ordinals".to_string());
                } else if let Some(g) = gap {
                    bad.push(format!(
                        "drift-gate-index.tsv ordinals not dense 1..N at {g}"
                    ));
                }
            }
            Err(e) => bad.push(format!(
                "usr/share/mios/reference/drift-gate-index.tsv unreadable: {e}"
            )),
        }

        if bad.is_empty() {
            Verdict::Pass("Pipeline numbering and ordinals verified dense".to_string())
        } else {
            Verdict::Fail(bad.join("; "))
        }
    }
}

/// Whether a unit names a locally built image, in any image key (a pod's
/// `InfraImage=` too) or embedded in another directive. Comments do not count.
fn local_image(unit: &str) -> bool {
    unit.lines()
        .map(str::trim)
        .filter(|line| !line.starts_with(['#', ';']))
        .any(|line| {
            line.contains("Image=localhost/")
                || line.split_once('=').is_some_and(|(key, value)| {
                    key.trim_end().ends_with("Image")
                        && value.trim_start().starts_with("localhost/")
                })
        })
}

pub struct DAGIntegrityCheck;
impl Check for DAGIntegrityCheck {
    fn id(&self) -> &'static str {
        "check_dag_integrity"
    }
    fn describe(&self) -> &'static str {
        "Assert units consuming local images are ordered after their firstboot builder"
    }
    fn run(&self, ctx: &DriftCtx) -> Verdict {
        super::audit::verdict((|| {
            let mut errors = Vec::new();
            let mut count = 0;
            for directory in ["usr/lib/systemd/system", "usr/share/containers/systemd"] {
                if !super::security::present(ctx, directory)? {
                    continue;
                }
                // System units only: a user unit
                // (containers/systemd/users/) cannot order after a system unit,
                // and its images are baked rather than built at firstboot.
                let prefix = format!("{directory}/");
                for path in super::security::walk(ctx, directory, false)?
                    .iter()
                    .filter(|p| {
                        p.strip_prefix(&prefix)
                            .is_some_and(|rest| !rest.contains('/'))
                    })
                    .filter(|p| {
                        [".service", ".container", ".pod"]
                            .iter()
                            .any(|ext| p.ends_with(ext))
                    })
                {
                    count += 1;
                    let bytes =
                        std::fs::read(ctx.root.join(path)).map_err(|e| format!("{path}: {e}"))?;
                    let body = String::from_utf8_lossy(&bytes);
                    if local_image(&body) || path.ends_with("/mios-webtools.pod") {
                        let required = "mios-webtools-firstboot.service";
                        let ordered = body
                            .lines()
                            .filter_map(|s| s.trim().split_once('='))
                            .filter(|(key, _)| matches!(key.trim(), "After" | "Requires"))
                            .any(|(_, values)| values.split_whitespace().any(|v| v == required));
                        if !ordered {
                            errors.push(format!(
                                "{path}: local image consumer lacks {required} ordering"
                            ));
                        }
                    }
                }
            }
            super::audit::finish(count, errors, "local image firstboot dependency coverage")
        })())
    }
}

pub struct RoadmapIndexCheck;
impl Check for RoadmapIndexCheck {
    fn id(&self) -> &'static str {
        "check_roadmap_index"
    }
    fn describe(&self) -> &'static str {
        "Assert ROADMAP.md task index matches the tasks.jsonl SSOT"
    }
    fn run(&self, ctx: &DriftCtx) -> Verdict {
        super::audit::native(ctx, "mios-gen", &["roadmap-index", "--check"])
    }
}

#[cfg(test)]
mod dag_tests {
    use super::*;
    use std::path::Path;

    const QUADLETS: &str = "usr/share/containers/systemd";

    fn put(root: &Path, rel: &str, body: &str) {
        let path = root.join(rel);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, body).unwrap();
    }

    fn run(root: &Path) -> Verdict {
        DAGIntegrityCheck.run(&DriftCtx::new(root.into(), false))
    }

    #[test]
    fn every_local_image_consumer_must_be_ordered_after_its_builder() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path();
        assert!(matches!(run(root), Verdict::Fail(_)));
        // No system unit directory at all is fine when nothing says it should be there.
        put(root, &format!("{QUADLETS}/a.container"), "[Unit]\nAfter=x.service mios-webtools-firstboot.service\n[Container]\nImage=localhost/a:1\n");
        put(
            root,
            &format!("{QUADLETS}/b.container"),
            "[Container]\n# Image=localhost/b:1\nImage=quay.io/b:1\n",
        );
        put(
            root,
            &format!("{QUADLETS}/users/c.container"),
            "[Container]\nImage=localhost/c:1\n",
        );
        assert!(matches!(run(root), Verdict::Pass(_)), "{:?}", run(root));
        for (name, body) in [
            ("z.container", "[Container]\nImage = localhost/z:1\n"),
            ("z.pod", "[Pod]\nInfraImage=localhost/z:1\n"),
            ("z.service", "[Service]\nRootImage=localhost/z\n"),
            ("mios-webtools.pod", "[Pod]\nPodName=z\n"),
        ] {
            let rel = format!("{QUADLETS}/{name}");
            put(root, &rel, body);
            assert_eq!(
                run(root),
                Verdict::Fail(format!(
                    "{rel}: local image consumer lacks mios-webtools-firstboot.service ordering"
                ))
            );
            std::fs::remove_file(root.join(rel)).unwrap();
        }
    }

    #[test]
    fn a_tracked_unit_directory_missing_from_the_worktree_fails() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path();
        put(
            root,
            &format!("{QUADLETS}/a.container"),
            "[Container]\nImage=quay.io/a:1\n",
        );
        put(
            root,
            "usr/lib/systemd/system/a.service",
            "[Service]\nExecStart=/bin/true\n",
        );
        for args in [["init", "-q"], ["add", "."]] {
            let git = std::process::Command::new("git")
                .arg("-C")
                .arg(root)
                .args(args)
                .status();
            assert!(git.unwrap().success());
        }
        assert!(matches!(run(root), Verdict::Pass(_)));
        std::fs::remove_dir_all(root.join("usr/lib/systemd/system")).unwrap();
        assert!(
            matches!(run(root), Verdict::Fail(ref t) if t.contains("tracked directory is missing"))
        );
        std::fs::write(root.join(".git/index"), "garbage").unwrap();
        assert!(matches!(run(root), Verdict::Fail(ref t) if t.contains("cannot tell whether")));
    }
}
