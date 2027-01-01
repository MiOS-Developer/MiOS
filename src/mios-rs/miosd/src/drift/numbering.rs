// AI-hint: Pipeline, gate numbering, and DAG integrity checks for miosd drift runner.
// AI-related: automation/98-drift-checks.sh, ROADMAP.md

use super::{Check, DriftCtx, Verdict};
use std::collections::{BTreeMap, BTreeSet};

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

        // An absent index fails: a missing projection is what this check is for.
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

/// Whether the unit's image ships with the OS, so that no unit has to build it first. The generator
/// points only such a Quadlet at the OS image store; check_bound_image_store proves the image is bound.
fn ships_with_os(unit: &str) -> bool {
    unit.lines()
        .filter_map(|line| line.trim().strip_prefix("GlobalArgs="))
        .any(|value| value.contains("--storage-opt=additionalimagestore="))
}

pub struct DAGIntegrityCheck;
impl Check for DAGIntegrityCheck {
    fn id(&self) -> &'static str {
        "check_dag_integrity"
    }
    fn describe(&self) -> &'static str {
        "Assert units consuming local images are ordered after their firstboot builder, and no order runs in a circle"
    }
    fn run(&self, ctx: &DriftCtx) -> Verdict {
        super::audit::verdict((|| {
            let mut errors = Vec::new();
            let mut count = 0;
            // An edge from a to b: a starts before b.
            let mut edges = Order::new();
            for directory in ["usr/lib/systemd/system", "usr/share/containers/systemd"] {
                if !super::security::present(ctx, directory)? {
                    continue;
                }
                // System units only: a user unit
                // (containers/systemd/users/) cannot order after a system unit,
                // and its images are baked rather than built at firstboot.
                let prefix = format!("{directory}/");
                for path in super::security::walk(ctx, directory, false)? {
                    let Some(name) = path.strip_prefix(&prefix).filter(|n| !n.contains('/')) else {
                        continue;
                    };
                    let extension = name.rsplit_once('.').map_or("", |(_, e)| e);
                    let consumer = ["service", "container", "pod"].contains(&extension);
                    if !consumer && !["target", "socket"].contains(&extension) {
                        continue;
                    }
                    let bytes =
                        std::fs::read(ctx.root.join(&path)).map_err(|e| format!("{path}: {e}"))?;
                    let body = String::from_utf8_lossy(&bytes);
                    let unit = service_name(name);
                    let settings = body
                        .lines()
                        .filter_map(|s| s.trim().split_once('='))
                        .map(|(key, values)| (key.trim(), values));
                    let mut ordered = false;
                    for (key, values) in settings {
                        for other in values.split_whitespace() {
                            match key {
                                "After" => edges
                                    .entry(other.to_owned())
                                    .or_default()
                                    .insert(unit.clone()),
                                "Before" => edges
                                    .entry(unit.clone())
                                    .or_default()
                                    .insert(other.to_owned()),
                                _ => false,
                            };
                            ordered |=
                                matches!(key, "After" | "Requires") && other == FIRSTBOOT_BUILDER;
                        }
                    }
                    if !consumer {
                        continue;
                    }
                    count += 1;
                    let local = local_image(&body) && !ships_with_os(&body);
                    if (local || name == "mios-webtools.pod") && !ordered {
                        errors.push(format!(
                            "{path}: local image consumer lacks {FIRSTBOOT_BUILDER} ordering"
                        ));
                    }
                }
            }
            errors.extend(
                cycles(&edges).iter().map(|cycle| {
                    format!("systemd ordering cycle detected: {}", cycle.join(" -> "))
                }),
            );
            super::audit::finish(count, errors, "local image firstboot dependency coverage")
        })())
    }
}

/// The unit that builds the local images on the first boot.
const FIRSTBOOT_BUILDER: &str = "mios-webtools-firstboot.service";

/// Each unit and the units that start after it.
type Order = BTreeMap<String, BTreeSet<String>>;

/// The unit that systemd runs for a unit file: a Quadlet becomes a service.
fn service_name(file: &str) -> String {
    match file.rsplit_once('.') {
        Some((stem, "container")) => format!("{stem}.service"),
        Some((stem, "pod")) => format!("{stem}-pod.service"),
        _ => file.to_owned(),
    }
}

/// Every cycle that a walk of the order meets, its first unit repeated at its end.
fn cycles(edges: &Order) -> Vec<Vec<&str>> {
    let after = |unit: &str| edges.get(unit).into_iter().flatten().map(String::as_str);
    let mut done = BTreeSet::new();
    let mut found = Vec::new();
    for start in edges.keys() {
        if done.contains(start.as_str()) {
            continue;
        }
        // The units from `start` to the one in hand, each with those still to visit.
        let mut path = vec![(start.as_str(), after(start).collect::<Vec<_>>())];
        while let Some((unit, left)) = path.last_mut() {
            if left.is_empty() {
                done.insert(*unit);
                path.pop();
                continue;
            }
            let next = left.remove(0);
            if let Some(at) = path.iter().position(|(unit, _)| *unit == next) {
                let mut cycle: Vec<_> = path[at..].iter().map(|(unit, _)| *unit).collect();
                cycle.push(next);
                found.push(cycle);
            } else if !done.contains(next) {
                path.push((next, after(next).collect()));
            }
        }
    }
    found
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

#[cfg(all(test, unix))]
mod tests {
    use super::super::modules::table::*;
    use super::*;

    const QUADLETS: &str = "usr/share/containers/systemd";
    const UNITS: &str = "usr/lib/systemd/system";
    const GATE: &str = "automation/98-drift-checks.sh";
    const BUILD: &str = "automation/build.sh";
    const INDEX: &str = "usr/share/mios/reference/drift-gate-index.tsv";

    /// The numbering check as an image build runs it.
    struct InImage;
    impl Check for InImage {
        fn id(&self) -> &'static str {
            "check_pipeline_numbering in an image build"
        }
        fn describe(&self) -> &'static str {
            PipelineNumberingCheck.describe()
        }
        fn run(&self, ctx: &DriftCtx) -> Verdict {
            let mut ctx = DriftCtx::new(ctx.root.clone(), false);
            ctx.in_image = true;
            PipelineNumberingCheck.run(&ctx)
        }
    }

    fn numbering_rows() -> Vec<Row> {
        let clean = "[PASS] Pipeline numbering and ordinals verified dense";
        let index = |rows: &str| file(INDEX, format!("ordinal\tcheck\n{rows}"));
        let gap = |at: &str| format!("[FAIL] drift-gate-index.tsv ordinals not dense 1..N at {at}");
        let label = "# [98-drift-checks]   (99) colliding label\n";
        let recount = "echo \"Step count in chain: $(ls [0-9]*.sh | wc -l)\"\n";
        vec![
            row("dense ordinals", vec![], clean),
            row("a hand-written label", vec![file(GATE, label)], "[FAIL] 1 hand-written check label(s) reintroduced in 98-drift-checks.sh"),
            row("parentheses that are not a number", vec![file(GATE, "echo '[98-drift-checks] () (a) (7'\n[98-drift-checks] (7a)\n")], clean),
            row("a second step count", vec![file(BUILD, recount)], "[FAIL] build.sh re-counts the chain via ls|wc -l instead of $SCRIPT_COUNT"),
            row("a gap", vec![index("1\ta\n3\tb\n")], gap("3")),
            row("a repeated ordinal", vec![index("1\ta\n1\tb\n")], gap("1")),
            row("an ordinal too large to hold", vec![index("1\ta\n99999999999\tb\n")], gap("99999999999")),
            row("rows without an ordinal", vec![index("1\ta\n\tnote\nx\tnote\n2\tb\n")], clean),
            row("no ordinal at all", vec![index("")], "[FAIL] drift-gate-index.tsv carries no ordinals"),
            row("no gate script", vec![gone(GATE)], format!("[FAIL] {GATE} unreadable: *")),
            row("no build script", vec![gone(BUILD)], format!("[FAIL] {BUILD} unreadable: *")),
            row("no index", vec![gone(INDEX)], format!("[FAIL] {INDEX} unreadable: *")),
            row(
                "every defect at once",
                vec![file(GATE, label.repeat(2)), file(BUILD, recount), index("2\ta\n")],
                "[FAIL] 2 hand-written check label(s) reintroduced in 98-drift-checks.sh; build.sh re-counts the chain via ls|wc -l instead of $SCRIPT_COUNT; drift-gate-index.tsv ordinals not dense 1..N at 2",
            ),
        ]
    }

    fn ordering_rows() -> Vec<Row> {
        let label = "local image firstboot dependency coverage";
        let clean = |n: usize| format!("[PASS] {label}: {n} subject(s) examined");
        let unit = |name: &str, body: &str| file(format!("{QUADLETS}/{name}"), body);
        let unordered = |name: &str| {
            format!("[FAIL] {QUADLETS}/{name}: local image consumer lacks mios-webtools-firstboot.service ordering")
        };
        let image = "[Container]\nImage=localhost/z:1\n";
        let tracked = |change: Vec<Plant>| {
            let base = [
                unit("a.container", ""),
                file(
                    format!("{UNITS}/a.service"),
                    "[Service]\nExecStart=/bin/true\n",
                ),
                git(),
            ];
            base.into_iter().chain(change).collect::<Vec<_>>()
        };
        vec![
            row("no unit anywhere", vec![], format!("[FAIL] {label}: no subjects examined")),
            row(
                "ordered, remote, commented and user units",
                vec![
                    unit("a.container", "[Unit]\nAfter=x.service mios-webtools-firstboot.service\n[Container]\nImage=localhost/a:1\n"),
                    unit("b.container", "[Container]\n# Image=localhost/b:1\nImage=quay.io/b:1\n"),
                    unit("users/c.container", image),
                    unit("d.volume", image),
                ],
                clean(2),
            ),
            row("ordered by Requires", vec![unit("z.container", &format!("[Unit]\nRequires = mios-webtools-firstboot.service\n{image}"))], clean(1)),
            row("an image that ships with the OS", vec![unit("z.container", &format!("{image}GlobalArgs=--storage-opt=additionalimagestore=/s\n"))], clean(1)),
            row("an image store that is commented out", vec![unit("z.container", &format!("{image}#GlobalArgs=--storage-opt=additionalimagestore=/s\n"))], unordered("z.container")),
            row("no ordering", vec![unit("z.container", image)], unordered("z.container")),
            row("ordering that is commented out", vec![unit("z.container", &format!("[Unit]\n# After=mios-webtools-firstboot.service\n{image}"))], unordered("z.container")),
            row("ordering after something else", vec![unit("z.container", &format!("[Unit]\nAfter=network-online.target\n{image}"))], unordered("z.container")),
            row("spaces around the key", vec![unit("z.container", "[Container]\nImage = localhost/z:1\n")], unordered("z.container")),
            row("a pod's infra image", vec![unit("z.pod", "[Pod]\nInfraImage=localhost/z:1\n")], unordered("z.pod")),
            row("spaces around a pod's infra image", vec![unit("z.pod", "[Pod]\nInfraImage = localhost/z:1\n")], unordered("z.pod")),
            row("a service's root image", vec![unit("z.service", "[Service]\nRootImage=localhost/z\n")], unordered("z.service")),
            row("an image inside another directive", vec![unit("z.service", "[Service]\nExecStart=/bin/run --set Image=localhost/z\n")], unordered("z.service")),
            row("the webtools pod, which names no image", vec![unit("mios-webtools.pod", "[Pod]\nPodName=z\n")], unordered("mios-webtools.pod")),
            row("a system unit", vec![file(format!("{UNITS}/z.service"), "[Service]\nRootImage=localhost/z\n")], format!("[FAIL] {UNITS}/z.service: local image consumer lacks mios-webtools-firstboot.service ordering")),
            row("a unit that is a link", vec![file("usr/share/z", image), link(format!("{QUADLETS}/z.container"), "../../z")], unordered("z.container")),
            row(
                "two units that wait for each other",
                vec![
                    unit("a.container", "[Unit]\nAfter=b.service\n"),
                    file(format!("{UNITS}/b.service"), "[Unit]\nAfter=a.service\n"),
                ],
                "[FAIL] systemd ordering cycle detected: a.service -> b.service -> a.service",
            ),
            row(
                "a circle through a pod, a socket and a target",
                vec![
                    unit("a.pod", "[Unit]\nBefore = c.target\n"),
                    file(format!("{UNITS}/b.socket"), "[Unit]\nBefore=a-pod.service\n"),
                    file(format!("{UNITS}/c.target"), "[Unit]\nBefore=b.socket\n"),
                ],
                "[FAIL] systemd ordering cycle detected: a-pod.service -> c.target -> b.socket -> a-pod.service",
            ),
            row(
                "a unit that waits for itself",
                vec![unit("a.container", "[Unit]\nAfter=a.service\n")],
                "[FAIL] systemd ordering cycle detected: a.service -> a.service",
            ),
            row(
                "a chain, two ways to one unit, and a circle that is commented out",
                vec![
                    unit("a.container", "[Unit]\nBefore=b.service c.service\n# After=d.service\n"),
                    unit("b.container", "[Unit]\nBefore=d.service\n"),
                    unit("c.container", "[Unit]\nBefore=d.service\n"),
                    unit("d.container", "[Unit]\nRequires=a.service\n"),
                ],
                clean(4),
            ),
            row("a tracked tree in full", tracked(vec![]), clean(2)),
            row("a tracked unit directory is gone", tracked(vec![gone(UNITS)]), format!("[FAIL] {UNITS}: tracked directory is missing from the tree; restore it")),
            row("git cannot say whether it is tracked", tracked(vec![gone(UNITS), file(".git/index", "garbage")]), format!("[FAIL] cannot tell whether {UNITS} is tracked: git ls-files *")),
        ]
    }

    #[test]
    fn numbering_and_ordering_checks_report_exactly_the_planted_defects() {
        let numbered = || {
            vec![
                file(GATE, "echo \"[98-drift-checks]   fine\"\n"),
                file(
                    BUILD,
                    "_row \"  Step count in chain: ${SCRIPT_COUNT}\"\nls | wc -l\n",
                ),
                file(INDEX, "ordinal\tcheck\n1\ta\n2\tb\n"),
            ]
        };
        assert_rows(vec![
            (&PipelineNumberingCheck, numbered(), numbering_rows()),
            (
                &InImage,
                vec![],
                vec![row(
                    "an image build",
                    vec![],
                    "[SKIP] Skipping pipeline numbering check in OCI build context",
                )],
            ),
            (&DAGIntegrityCheck, vec![], ordering_rows()),
        ]);
    }
}
