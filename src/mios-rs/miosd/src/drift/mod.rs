// AI-hint: Native Rust drift-check harness and Check trait registry for miosd.
// AI-related: automation/98-drift-checks.sh, tools/native/mios-drift-runner
use regex::Regex;
use std::collections::{BTreeSet, HashSet};
use std::fmt;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Verdict {
    Pass(String),
    Fail(String),
    Skip(String),
}

impl fmt::Display for Verdict {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Verdict::Pass(msg) => write!(f, "[PASS] {}", msg),
            Verdict::Fail(msg) => write!(f, "[FAIL] {}", msg),
            Verdict::Skip(msg) => write!(f, "[SKIP] {}", msg),
        }
    }
}

pub struct DriftCtx {
    pub root: PathBuf,
    pub soft: bool,
    pub in_image: bool,
    pub git_ok: bool,
    pub incomplete_tree: bool,
    /// Where `audit::native` looks for a tool, and only there. `None` (every
    /// host run) keeps the normal resolution; a test points it at its fixture
    /// root so a workspace build of the real tool cannot shadow the stand-in.
    pub tool_dir: Option<PathBuf>,
}

impl DriftCtx {
    pub fn new(root: PathBuf, soft: bool) -> Self {
        let in_image = std::env::var("CTX").is_ok()
            || root.to_string_lossy().starts_with("/tmp/build")
            || root.to_string_lossy().starts_with("C:\\tmp\\build");

        let is_repo_root = root.join(".git").exists()
            || match Command::new("git")
                .arg("-C")
                .arg(&root)
                .args(["rev-parse", "--show-toplevel"])
                .output()
            {
                Ok(output) if output.status.success() => {
                    let toplevel = String::from_utf8_lossy(&output.stdout)
                        .trim()
                        .replace('\\', "/");
                    let root_str = root.to_string_lossy().replace('\\', "/");
                    toplevel
                        .trim_end_matches('/')
                        .eq_ignore_ascii_case(root_str.trim_end_matches('/'))
                }
                _ => false,
            };

        let (git_ok, incomplete_tree) = if is_repo_root {
            match Command::new("git")
                .arg("-C")
                .arg(&root)
                .arg("status")
                .arg("--porcelain")
                .output()
            {
                Ok(output) if output.status.success() => {
                    let stdout = String::from_utf8_lossy(&output.stdout);
                    let has_deleted = stdout
                        .lines()
                        .any(|l| l.starts_with(" D") || l.starts_with("D "));
                    (true, has_deleted)
                }
                _ => (false, false),
            }
        } else {
            (false, false)
        };

        Self {
            root,
            soft,
            in_image,
            git_ok,
            incomplete_tree,
            tool_dir: None,
        }
    }
}

pub trait Check: Send + Sync {
    fn id(&self) -> &'static str;
    fn describe(&self) -> &'static str;
    fn run(&self, ctx: &DriftCtx) -> Verdict;
}

pub struct SSOTParseCheck;
impl Check for SSOTParseCheck {
    fn id(&self) -> &'static str {
        "check_ssot_parse"
    }
    fn describe(&self) -> &'static str {
        "Assert usr/share/mios/mios.toml exists and parses as valid TOML"
    }
    fn run(&self, ctx: &DriftCtx) -> Verdict {
        let p = ctx.root.join("usr/share/mios/mios.toml");
        if !p.exists() {
            return Verdict::Fail(format!("SSOT file not found at {}", p.display()));
        }
        match fs::read_to_string(&p) {
            Ok(content) => match content.parse::<toml::Value>() {
                // An empty file is valid TOML, but an SSOT with no tables is not an SSOT.
                Ok(v) => match v.as_table().map(|t| t.len()).unwrap_or(0) {
                    0 => Verdict::Fail(format!(
                        "SSOT TOML at {} parses but declares no tables",
                        p.display()
                    )),
                    n => Verdict::Pass(format!(
                        "SSOT TOML at {} parses successfully ({} top-level tables)",
                        p.display(),
                        n
                    )),
                },
                Err(e) => Verdict::Fail(format!("SSOT TOML parse error: {}", e)),
            },
            Err(e) => Verdict::Fail(format!("Failed to read SSOT file: {}", e)),
        }
    }
}

pub struct BackfillCoverageCheck;
impl Check for BackfillCoverageCheck {
    fn id(&self) -> &'static str {
        "check_backfill_coverage"
    }
    fn describe(&self) -> &'static str {
        "Assert all schema emb vector tables are covered in embed_backfill.py"
    }
    fn run(&self, ctx: &DriftCtx) -> Verdict {
        audit::verdict(backfill_coverage(&ctx.root))
    }
}

/// The quoted names in the literal that `opening` starts, one a line, up to the line that holds
/// `close`. One that closes on its first line has none: the lines after it are another literal's.
fn literal_names(
    source: &str,
    opening: &Regex,
    close: char,
    name: &Regex,
) -> Option<HashSet<String>> {
    let mut lines = source.lines().skip_while(|line| !opening.is_match(line));
    let first = lines.next()?;
    let body = opening.replace(first, "");
    if body.contains(close) {
        return Some(HashSet::new());
    }
    let names = lines
        .take_while(|line| !line.contains(close))
        .filter_map(|line| Some(name.captures(line)?[1].to_owned()));
    Some(names.collect())
}

fn backfill_coverage(root: &Path) -> audit::Audit {
    const SCHEMA: &str = "usr/share/mios/postgres/schema-init.sql";
    const BACKFILL: &str = "usr/lib/mios/agent-pipe/mios_pipe/memory/embed_backfill.py";
    let regex = |pattern: &str| Regex::new(pattern).map_err(|e| e.to_string());
    let schema = audit::read(root, SCHEMA)?;
    let backfill = audit::read(root, BACKFILL)?;

    let table_re = regex(r"(?i)CREATE\s+TABLE\s+(?:IF\s+NOT\s+EXISTS\s+)?([a-zA-Z0-9_.]+)")?;
    let emb_re = regex(r"(?i)emb\s+vector\s*\(")?;
    let alter_re = regex(
        r"(?i)ALTER\s+TABLE\s+([a-zA-Z0-9_]+)\s+ADD\s+COLUMN\s+(?:IF\s+NOT\s+EXISTS\s+)?emb\s+vector",
    )?;
    let mut emb_tables = BTreeSet::new();
    let mut current_table = String::new();
    for line in schema.lines() {
        if let Some(caps) = table_re.captures(line) {
            current_table = caps[1].to_string();
        }
        if let Some(caps) = alter_re.captures(line) {
            emb_tables.insert(caps[1].to_string());
        } else if emb_re.is_match(line) && !current_table.is_empty() && !current_table.contains('.')
        {
            emb_tables.insert(current_table.clone());
        }
    }
    // The shipped schema always has them: finding none means the scan failed.
    if emb_tables.is_empty() {
        return Err(format!(
            "no 'emb vector' table found in {SCHEMA} -- nothing was compared"
        ));
    }

    // Either may carry a type annotation.
    let mut known = HashSet::new();
    for (label, opening, close, name) in [
        (
            "PK_MAP",
            r"^PK_MAP\s*(?::[^=]*)?=\s*\{",
            '}',
            r#"^\s*"([a-zA-Z0-9_]+)"\s*:"#,
        ),
        (
            "_BACKFILL_EXEMPT",
            r"^_BACKFILL_EXEMPT\s*(?::[^=]*)?=\s*\[",
            ']',
            r#"^\s*"([a-zA-Z0-9_]+)""#,
        ),
    ] {
        let names = literal_names(&backfill, &regex(opening)?, close, &regex(name)?);
        known.extend(names.ok_or_else(|| format!("{BACKFILL}: no {label} literal"))?);
    }
    let missing: Vec<String> = emb_tables
        .iter()
        .filter(|table| !known.contains(*table))
        .map(|table| {
            format!("Table '{table}' has 'emb vector' but is not in PK_MAP or _BACKFILL_EXEMPT")
        })
        .collect();
    if missing.is_empty() {
        Ok(format!(
            "all {} emb vector table(s) covered",
            emb_tables.len()
        ))
    } else {
        Err(missing.join("\n"))
    }
}

pub mod aiplane;
pub mod audit;
pub mod bake;
pub mod boot;
pub mod converge;
pub mod db;
pub mod deploy;
pub mod governance;
pub mod hardcode;
// The projectors it calls exist only in the unix build; elsewhere asking for these checks fails.
#[cfg(unix)]
pub mod k3s;
pub mod laws;
pub mod modules;
pub mod names;
pub mod numbering;
pub mod ports;
pub mod postcheck_laws;
pub mod projections;
pub mod regen;
pub mod resolver;
pub mod security;
pub mod selftest;
pub mod ssot_lint;
pub mod supply_chain;
pub mod templates;
pub mod version;

use aiplane::{
    AgentPipeBudgetsCheck, CapabilityManifestCheck, HintCoverageCheck, StructuredAIManifestCheck,
    VLLMNameCanonicalCheck,
};
use bake::{BakeBudgetCheck, BakePlanCheck};
use boot::{FirstbootDegradeOpenCheck, GreenbootEnablementCheck};
use converge::{ConvergeSSOTCheck, GuacamoleConsistencyCheck, RouterParityCheck};
use db::{
    CLISQLSafetyCheck, DBSeedCoverageCheck, DriftBuildCatalogCheck, DriftProjectionCheck,
    RBACTiersCheck,
};
use deploy::{
    BIBConfigCheck, DeployPlaneCheck, InstallerRolesCheck, OCIArchivePathCheck,
    OfflineInstallCheck, Win11VMTemplateCheck,
};
use governance::{LintIsFinalCheck, TargetLanguagesCheck};
use hardcode::{HardcodeLintCheck, HardcodeVersionCheck, HardcodedSSOTLiteralCheck};
use laws::{
    CouncilGateSSOTCheck, EtcDuplicatesCheck, LawEnforcersCheck, NoMkdirInVarCheck,
    QuadletPrivilegeCheck, UsrOverEtcCheck, VarClosureCheck,
};
use modules::{ModuleBoundaryCheck, ModuleLengthCheck, UnwiredModulesCheck};
use names::NamesRegistryCheck;
use numbering::{DAGIntegrityCheck, PipelineNumberingCheck, RoadmapIndexCheck};
use ports::{BarePortLiteralsCheck, ContainerPortsCheck};
use postcheck_laws::BoundImagesCheck;
use projections::{
    BladeDropinsCheck, BootcInstallProjectionCheck, ChronyProjectionCheck, CockpitProjectionCheck,
    EgressFirewallCheck, IPAEnrollProjectionCheck, KargsProjectionCheck, NutProjectionCheck,
    PodQuadletsCheck, UKICmdlineProjectionCheck,
};
use resolver::{GlobalsImageParityCheck, GlobalsPortsCheck, ResolverParityCheck};
use security::{CLIEvalSafetyCheck, PythonCompileLintCheck, ShellcheckLintCheck};
use selftest::{NegativeTestCoverageCheck, SoftModeNotCommittedCheck};
use ssot_lint::SSOTLintEquivalenceCheck;
use supply_chain::{
    BakeRefDefaultsCheck, ContainerfilePinnedClonesCheck, SBOMMetadataCheck, VendorURLsCheck,
    VendoredAssetsNonStubCheck,
};
use templates::{TemplateConformanceCheck, VerbBackendsCheck, VerbTemplatesCheck};
use version::{RootTomlSubsetCheck, VersionSSOTCheck};

pub struct Registry {
    pub checks: Vec<Box<dyn Check>>,
}

impl Default for Registry {
    fn default() -> Self {
        Self::new()
    }
}

impl Registry {
    pub fn new() -> Self {
        #[cfg_attr(not(unix), allow(unused_mut))]
        let mut checks: Vec<Box<dyn Check>> = vec![
            Box::new(SSOTParseCheck),
            Box::new(BackfillCoverageCheck),
            Box::new(PodQuadletsCheck),
            Box::new(EgressFirewallCheck),
            Box::new(BladeDropinsCheck),
            Box::new(KargsProjectionCheck),
            Box::new(ChronyProjectionCheck),
            Box::new(NutProjectionCheck),
            Box::new(IPAEnrollProjectionCheck),
            Box::new(BootcInstallProjectionCheck),
            Box::new(UKICmdlineProjectionCheck),
            Box::new(CockpitProjectionCheck),
            Box::new(LawEnforcersCheck),
            Box::new(QuadletPrivilegeCheck),
            Box::new(BoundImagesCheck),
            Box::new(CouncilGateSSOTCheck),
            Box::new(UsrOverEtcCheck),
            Box::new(EtcDuplicatesCheck),
            Box::new(NoMkdirInVarCheck),
            Box::new(VarClosureCheck),
            Box::new(ContainerfilePinnedClonesCheck),
            Box::new(SBOMMetadataCheck),
            Box::new(VendoredAssetsNonStubCheck),
            Box::new(BakeRefDefaultsCheck),
            Box::new(VendorURLsCheck),
            Box::new(NamesRegistryCheck),
            Box::new(ResolverParityCheck),
            Box::new(GlobalsPortsCheck),
            Box::new(GlobalsImageParityCheck),
            Box::new(PipelineNumberingCheck),
            Box::new(DAGIntegrityCheck),
            Box::new(RoadmapIndexCheck),
            Box::new(InstallerRolesCheck),
            Box::new(OfflineInstallCheck),
            Box::new(BIBConfigCheck),
            Box::new(DeployPlaneCheck),
            Box::new(OCIArchivePathCheck),
            Box::new(Win11VMTemplateCheck),
            Box::new(TemplateConformanceCheck),
            Box::new(VerbTemplatesCheck),
            Box::new(VerbBackendsCheck),
            Box::new(HardcodeLintCheck),
            Box::new(HardcodeVersionCheck),
            Box::new(HardcodedSSOTLiteralCheck),
            Box::new(ContainerPortsCheck),
            Box::new(BarePortLiteralsCheck),
            Box::new(VersionSSOTCheck),
            Box::new(RootTomlSubsetCheck),
            Box::new(ConvergeSSOTCheck),
            Box::new(GuacamoleConsistencyCheck),
            Box::new(RouterParityCheck),
            Box::new(DBSeedCoverageCheck),
            Box::new(RBACTiersCheck),
            Box::new(CLISQLSafetyCheck),
            Box::new(DriftProjectionCheck),
            Box::new(DriftBuildCatalogCheck),
            Box::new(ModuleBoundaryCheck),
            Box::new(ModuleLengthCheck),
            Box::new(UnwiredModulesCheck),
            Box::new(AgentPipeBudgetsCheck),
            Box::new(VLLMNameCanonicalCheck),
            Box::new(HintCoverageCheck),
            Box::new(StructuredAIManifestCheck),
            Box::new(CapabilityManifestCheck),
            Box::new(CLIEvalSafetyCheck),
            Box::new(ShellcheckLintCheck),
            Box::new(PythonCompileLintCheck),
            Box::new(TargetLanguagesCheck),
            Box::new(LintIsFinalCheck),
            Box::new(FirstbootDegradeOpenCheck),
            Box::new(GreenbootEnablementCheck),
            Box::new(BakePlanCheck),
            Box::new(BakeBudgetCheck),
            Box::new(SSOTLintEquivalenceCheck),
            Box::new(NegativeTestCoverageCheck),
            Box::new(SoftModeNotCommittedCheck),
        ];
        #[cfg(unix)]
        {
            checks.push(Box::new(k3s::TailnetPublishersCheck));
            checks.push(Box::new(k3s::K3sClusterCheck));
        }
        Self { checks }
    }

    pub fn list(&self) {
        println!("[miosd:drift] Registered checks ({}):", self.checks.len());
        for (i, c) in self.checks.iter().enumerate() {
            println!("  {:3}. {:<35} - {}", i + 1, c.id(), c.describe());
        }
    }

    pub fn run_all(&self, ctx: &DriftCtx, filter: Option<&str>) -> bool {
        println!(
            "[miosd:drift] Running native drift checks at root: {}",
            ctx.root.display()
        );
        let mut failed = 0;
        let mut passed = 0;
        let mut skipped = 0;
        let mut executed = 0;
        let mut missing = 0;
        let started = std::time::Instant::now();
        let total = self
            .checks
            .iter()
            .filter(|check| filter.is_none_or(|f| check.id() == f || check.id().contains(f)))
            .count();

        for check in &self.checks {
            if let Some(f) = filter {
                if check.id() != f && !check.id().contains(f) {
                    continue;
                }
            }
            executed += 1;

            let verdict = check.run(ctx);
            match &verdict {
                Verdict::Pass(msg) => {
                    println!(
                        "[miosd:drift] [{executed}/{total} PASS +{}s] {}: {}",
                        started.elapsed().as_secs(),
                        check.id(),
                        msg.replace('\n', "\n    ")
                    );
                    passed += 1;
                }
                Verdict::Fail(msg) => {
                    eprintln!(
                        "[miosd:drift] [{executed}/{total} FAIL +{}s] {}: {}",
                        started.elapsed().as_secs(),
                        check.id(),
                        msg.replace('\n', "\n    ")
                    );
                    failed += 1;
                }
                Verdict::Skip(msg) => {
                    if msg.starts_with("NOT IMPLEMENTED:") {
                        eprintln!(
                            "[miosd:drift] [{executed}/{total} MISSING +{}s] {}: {}",
                            started.elapsed().as_secs(),
                            check.id(),
                            msg
                        );
                        missing += 1;
                    } else {
                        println!(
                            "[miosd:drift] [{executed}/{total} SKIP +{}s] {}: {}",
                            started.elapsed().as_secs(),
                            check.id(),
                            msg
                        );
                        skipped += 1;
                    }
                }
            }
        }

        if let Some(f) = filter {
            if executed == 0 {
                eprintln!(
                    "[miosd:drift] [FAIL] Filter '{}' matched 0 registered checks",
                    f
                );
                return false;
            }
        }

        println!(
            "[miosd:drift] Summary: {executed}/{total} | PASS {passed} FAIL {failed} MISSING {missing} SKIP {skipped} | elapsed {}s | {}",
            started.elapsed().as_secs(), if failed + missing > 0 { if ctx.soft { "ADVISORY: INCOMPLETE/FAILED" } else { "INCOMPLETE/FAILED" } } else if skipped > 0 { "COMPLETE WITH EXCLUSIONS" } else { "COMPLETE" }
        );

        ctx.soft || (failed == 0 && missing == 0 && executed != 0)
    }
}

pub fn run_checks_cli(root: &str, soft: bool, list: bool, only: Option<&str>, parity: bool) {
    let ctx = DriftCtx::new(PathBuf::from(root), soft);
    let reg = Registry::new();

    if list {
        reg.list();
        return;
    }

    if parity {
        eprintln!("[miosd:drift] [MISSING] Differential parity requires comparing independent check receipts; running one implementation cannot certify parity");
        std::process::exit(2);
    }

    if !reg.run_all(&ctx, only) && !soft {
        std::process::exit(1);
    }
}

#[cfg(test)]
mod tests {
    // Test code: unwrap() is the intended failure mode -- a panic here IS the
    // assertion. Scoped to this module so production unwraps stay lint errors.
    #![allow(clippy::unwrap_used)]

    use super::*;
    use tempfile::TempDir;

    struct Fixed(&'static str, Verdict);
    impl Check for Fixed {
        fn id(&self) -> &'static str {
            self.0
        }
        fn describe(&self) -> &'static str {
            "Fixed outcome for unit tests"
        }
        fn run(&self, _ctx: &DriftCtx) -> Verdict {
            self.1.clone()
        }
    }

    #[test]
    fn a_run_succeeds_only_when_every_chosen_check_did() {
        let pass = || Fixed("dummy_pass", Verdict::Pass("all good".into()));
        let fail = || Fixed("dummy_fail", Verdict::Fail("broken".into()));
        let skip = || Fixed("dummy_skip", Verdict::Skip("skipped".into()));
        let missing = || {
            Fixed(
                "dummy_missing",
                Verdict::Skip("NOT IMPLEMENTED: control".into()),
            )
        };
        let unknown = Some("nonexistent_check_id_12345");
        // (name, checks, soft, filter, success)
        type Row = (&'static str, Vec<Fixed>, bool, Option<&'static str>, bool);
        let rows: Vec<Row> = vec![
            ("one pass", vec![pass()], false, None, true),
            ("a skip", vec![pass(), skip()], false, None, true),
            ("one failure", vec![pass(), fail()], false, None, false),
            ("soft failure", vec![fail()], true, None, true),
            ("not implemented", vec![missing()], false, None, false),
            ("no checks", vec![], false, None, false),
            ("unknown name", vec![pass()], false, unknown, false),
            ("unknown name, soft", vec![pass()], true, unknown, false),
            (
                "the passing one chosen",
                vec![pass(), fail()],
                false,
                Some("dummy_pass"),
                true,
            ),
            (
                "the failing one chosen",
                vec![pass(), fail()],
                false,
                Some("dummy_fail"),
                false,
            ),
        ];
        let temp = TempDir::new().unwrap();
        let mut failed = Vec::new();
        for (name, checks, soft, filter, want) in rows {
            let ctx = DriftCtx::new(temp.path().to_path_buf(), soft);
            if ctx.root != temp.path() || ctx.soft != soft {
                failed.push(format!("{name}: the context lost its root or mode"));
            }
            let checks = checks
                .into_iter()
                .map(|check| Box::new(check) as Box<dyn Check>)
                .collect();
            let got = Registry { checks }.run_all(&ctx, filter);
            if got != want {
                failed.push(format!("{name}: wanted {want}, got {got}"));
            }
        }
        for (check, want) in [
            (pass(), "[PASS] all good"),
            (fail(), "[FAIL] broken"),
            (skip(), "[SKIP] skipped"),
        ] {
            let got = check.1.to_string();
            if got != want {
                failed.push(format!("display: wanted {want}, got {got}"));
            }
        }
        assert!(failed.is_empty(), "\n{}", failed.join("\n"));
    }

    #[test]
    fn the_checks_defined_here_name_what_is_wrong() {
        const SSOT: &str = "usr/share/mios/mios.toml";
        const SCHEMA: &str = "usr/share/mios/postgres/schema-init.sql";
        const BACKFILL: &str = "usr/lib/mios/agent-pipe/mios_pipe/memory/embed_backfill.py";
        const TABLES: &str =
            "CREATE TABLE IF NOT EXISTS skill (\n  id bigint,\n  emb vector(768)\n);\n\
            CREATE TABLE plain (id bigint);\nCREATE TABLE app.skipped (emb vector(768));\n\
            ALTER TABLE notes ADD COLUMN IF NOT EXISTS emb vector(768);\n";
        const TYPED: &str = "PK_MAP: dict[str, PrimaryKey] = {\n    \"skill\": \"id\",\n    # \"ghost\": \"id\"\n}\n\
            _BACKFILL_EXEMPT: list[str] = [\n    \"notes\",\n]\nOTHER = [\n    \"late\",\n]\n";
        const PLAIN: &str =
            "PK_MAP = {\n    \"skill\": \"id\",\n}\n_BACKFILL_EXEMPT = [\n    \"notes\",\n]\n";
        // (name, check, files, verdict)
        type Row<'a> = (&'a str, &'a dyn Check, &'a [(&'a str, &'a str)], &'a str);
        let more = |sql: &str| format!("{TABLES}{sql}");
        let ghost = more("CREATE TABLE ghost (emb vector(768));\n");
        let late = more("CREATE TABLE late (emb vector(768));\nCREATE TABLE b (emb vector(8));\n");
        let rows: &[Row] = &[
            ("no SSOT", &SSOTParseCheck, &[], "[FAIL] SSOT file not found at usr/share/mios/mios.toml"),
            (
                "an SSOT",
                &SSOTParseCheck,
                &[(SSOT, "[meta]\nmios_version = \"0.3.0\"\n")],
                "[PASS] SSOT TOML at usr/share/mios/mios.toml parses successfully (1 top-level tables)",
            ),
            (
                "an empty SSOT",
                &SSOTParseCheck,
                &[(SSOT, "")],
                "[FAIL] SSOT TOML at usr/share/mios/mios.toml parses but declares no tables",
            ),
            ("a broken SSOT", &SSOTParseCheck, &[(SSOT, "invalid_toml = [[[")], "[FAIL] SSOT TOML parse error"),
            (
                "typed literals",
                &BackfillCoverageCheck,
                &[(SCHEMA, TABLES), (BACKFILL, TYPED)],
                "[PASS] all 2 emb vector table(s) covered",
            ),
            (
                "plain literals",
                &BackfillCoverageCheck,
                &[(SCHEMA, TABLES), (BACKFILL, PLAIN)],
                "[PASS] all 2 emb vector table(s) covered",
            ),
            (
                "a table named only in a comment",
                &BackfillCoverageCheck,
                &[(SCHEMA, &ghost), (BACKFILL, TYPED)],
                "[FAIL] Table 'ghost' has 'emb vector' but is not in PK_MAP or _BACKFILL_EXEMPT",
            ),
            (
                "two tables, one named in another list",
                &BackfillCoverageCheck,
                &[(SCHEMA, &late), (BACKFILL, TYPED)],
                "[FAIL] Table 'b' has 'emb vector' but is not in PK_MAP or _BACKFILL_EXEMPT\n\
                 Table 'late' has 'emb vector' but is not in PK_MAP or _BACKFILL_EXEMPT",
            ),
            (
                "a list closed on its first line",
                &BackfillCoverageCheck,
                &[(SCHEMA, TABLES), (BACKFILL, "PK_MAP = {\n    \"skill\": \"id\",\n}\n_BACKFILL_EXEMPT: list[str] = []\nOTHER = [\n    \"notes\",\n]\n")],
                "[FAIL] Table 'notes' has 'emb vector' but is not in PK_MAP or _BACKFILL_EXEMPT",
            ),
            (
                "a schema with no vector",
                &BackfillCoverageCheck,
                &[(SCHEMA, "CREATE TABLE plain (id bigint);\n"), (BACKFILL, TYPED)],
                "[FAIL] no 'emb vector' table found in usr/share/mios/postgres/schema-init.sql -- nothing was compared",
            ),
            (
                "no exemption list",
                &BackfillCoverageCheck,
                &[(SCHEMA, TABLES), (BACKFILL, "PK_MAP = {\n    \"skill\": \"id\",\n}\n")],
                "[FAIL] usr/lib/mios/agent-pipe/mios_pipe/memory/embed_backfill.py: no _BACKFILL_EXEMPT literal",
            ),
            (
                "no schema",
                &BackfillCoverageCheck,
                &[(BACKFILL, TYPED)],
                "[FAIL] usr/share/mios/postgres/schema-init.sql: No such file",
            ),
            (
                "no backfill",
                &BackfillCoverageCheck,
                &[(SCHEMA, TABLES)],
                "[FAIL] usr/lib/mios/agent-pipe/mios_pipe/memory/embed_backfill.py: No such file",
            ),
        ];
        let mut failed = Vec::new();
        for (name, check, files, want) in rows {
            let temp = TempDir::new().unwrap();
            for (file, text) in *files {
                let path = temp.path().join(file);
                fs::create_dir_all(path.parent().unwrap()).unwrap();
                fs::write(path, text).unwrap();
            }
            let ctx = DriftCtx::new(temp.path().to_path_buf(), false);
            let root = format!("{}{}", temp.path().display(), std::path::MAIN_SEPARATOR);
            let got = check.run(&ctx).to_string().replace(&root, "");
            // The system and the parser word the end of their own errors.
            let open = want.ends_with("No such file") || want.ends_with("parse error");
            if got != *want && !(open && got.starts_with(want)) {
                failed.push(format!("{name}: wanted {want:?}, got {got:?}"));
            }
        }
        assert!(failed.is_empty(), "\n{}", failed.join("\n"));
    }
}
