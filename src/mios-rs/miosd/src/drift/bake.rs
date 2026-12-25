// AI-hint: Bake plan and capacity budget checks for miosd drift runner.
// AI-related: tools/native/mios-bake-plan, usr/lib/mios/bake/plan.d/

use super::{Check, DriftCtx, Verdict};

pub struct BakePlanCheck;
impl Check for BakePlanCheck {
    fn id(&self) -> &'static str {
        "check_bake_plan"
    }
    fn describe(&self) -> &'static str {
        "Assert OCI bake plan layers and budgets conform to SSOT limits"
    }
    fn run(&self, ctx: &DriftCtx) -> Verdict {
        super::audit::native(ctx, "mios-bake-plan", &["--check"])
    }
}

pub struct BakeBudgetCheck;
impl Check for BakeBudgetCheck {
    fn id(&self) -> &'static str {
        "check_bake_budget"
    }
    fn describe(&self) -> &'static str {
        "Assert OCI bake layer size budgets stay within runner constraints"
    }
    fn run(&self, ctx: &DriftCtx) -> Verdict {
        super::audit::verdict(budget(ctx))
    }
}

pub fn budget(ctx: &DriftCtx) -> super::audit::Audit {
    let doc = super::audit::ssot(ctx)?;
    let budget = super::audit::at(&doc, "build.bake.runner_disk_budget_gb")?;
    let budget = budget
        .as_float()
        .or_else(|| budget.as_integer().map(|n| n as f64))
        .filter(|v| v.is_finite() && *v > 0.0)
        .ok_or("Invalid SSOT build.bake.runner_disk_budget_gb")?;
    let text = super::audit::read(&ctx.root, "usr/share/mios/artifacts/sbom/bound-images.tsv")?
        .replace("\r\n", "\n")
        .replace('\r', "\n");
    let mut rows = text
        .lines()
        .enumerate()
        .filter(|(_, line)| !line.trim().is_empty() && !line.starts_with('#'))
        .map(|(index, line)| (index + 1, line.trim()));
    let (_, header) = rows.next().ok_or("Empty bound-images.tsv")?;
    let header: Vec<_> = header.split('\t').collect();
    let size_index = header
        .iter()
        .position(|key| *key == "size_gb")
        .ok_or("bound-images.tsv missing size_gb column")?;
    let group_index = header
        .iter()
        .position(|key| *key == "group")
        .ok_or("bound-images.tsv missing group column")?;
    let mut total = 0.0;
    let mut count = 0;
    for (line, row) in rows {
        let fields: Vec<_> = row.split('\t').collect();
        let group = fields
            .get(group_index)
            .ok_or_else(|| format!("bound-images.tsv:{line}: missing group"))?;
        // Pulled on the host, never baked, so its size is not a runner cost.
        if *group == "firstboot" {
            continue;
        }
        let size = fields
            .get(size_index)
            .ok_or_else(|| format!("bound-images.tsv:{line}: missing size"))?
            .trim()
            .parse::<f64>()
            .map_err(|e| format!("bound-images.tsv:{line}: invalid size: {e}"))?;
        if !size.is_finite() || size < 0.0 {
            return Err(format!(
                "bound-images.tsv:{line}: size must be finite and nonnegative"
            ));
        }
        total += size;
        count += 1;
    }
    if count == 0 {
        return Err("Bake budget: no Day-0 subjects examined".into());
    }
    if total > budget {
        return Err(format!(
            "Day-0 size {total:.2} GB exceeds SSOT budget {budget} GB ({count} images)"
        ));
    }
    Ok(format!(
        "Day-0 size {total:.2} GB <= SSOT budget {budget} GB ({count} images examined)"
    ))
}

#[cfg(test)]
mod tests {
    use super::super::security::fixture::*;
    use super::*;

    #[test]
    fn bake_budget_weighs_the_day_zero_rows_against_the_ssot() {
        const TOML: &str = "usr/share/mios/mios.toml";
        const TSV: &str = "usr/share/mios/artifacts/sbom/bound-images.tsv";
        const HEAD: &str = "image\tgroup\tsize_gb\n";
        let base = [
            put(TOML, "[build.bake]\nrunner_disk_budget_gb = 10\n"),
            put(
                TSV,
                format!("{HEAD}base\tcore\t8\noptional\tfirstboot\t200\n"),
            ),
        ];
        let check: &'static dyn Check = &BakeBudgetCheck;
        let eight = || pass("Day-0 size 8.00 GB <= SSOT budget 10 GB (1 images examined)");
        let mut rows = vec![
            row("firstboot images are not baked", check, vec![], eight()),
            row(
                "padding, CRLF, comments and an unmeasured firstboot image",
                check,
                vec![put(TSV, "# sizes\r\nimage\tgroup\tsize_gb \r\nbase\tcore\t 8 \r\noptional\tfirstboot\tunknown\r\n")],
                eight(),
            ),
            row(
                "exactly the budget, summed over groups",
                check,
                vec![put(TSV, format!("{HEAD}a\tcore\t8\nb\tsys\t2\n"))],
                pass("Day-0 size 10.00 GB <= SSOT budget 10 GB (2 images examined)"),
            ),
            row(
                "fractional budget",
                check,
                vec![swap(TOML, "= 10", "= 8.5")],
                pass("Day-0 size 8.00 GB <= SSOT budget 8.5 GB (1 images examined)"),
            ),
            row("SSOT does not parse", check, vec![put(TOML, "[build")], Want::Says(vec!["mios.toml: "])),
            row("SSOT absent", check, vec![gone(TOML)], fail(format!("{TOML}: {ABSENT}"))),
            row("sizes absent", check, vec![gone(TSV)], fail(format!("{TSV}: {ABSENT}"))),
            row(
                "budget key absent",
                check,
                vec![put(TOML, "[build.bake]\n")],
                fail("SSOT build.bake.runner_disk_budget_gb is missing"),
            ),
        ];
        for value in ["0", "-1", "\"10\"", "nan"] {
            rows.push(row(
                format!("budget {value}"),
                check,
                vec![swap(TOML, "= 10", format!("= {value}"))],
                fail("Invalid SSOT build.bake.runner_disk_budget_gb"),
            ));
        }
        for (name, table, want) in [
            (
                "half a gigabyte over",
                format!("{HEAD}base\tcore\t10.5\n"),
                "Day-0 size 10.50 GB exceeds SSOT budget 10 GB (1 images)",
            ),
            (
                "an added image goes over",
                format!("{HEAD}a\tcore\t8\nb\tsys\t10.0\n"),
                "Day-0 size 18.00 GB exceeds SSOT budget 10 GB (2 images)",
            ),
            (
                "size is not a number",
                format!("{HEAD}\n# note\nbase\tcore\tbig\n"),
                "bound-images.tsv:4: invalid size: invalid float literal",
            ),
            (
                "size is NaN",
                format!("{HEAD}base\tcore\tNaN\n"),
                "bound-images.tsv:2: size must be finite and nonnegative",
            ),
            (
                "size is negative",
                format!("{HEAD}base\tcore\t-1\n"),
                "bound-images.tsv:2: size must be finite and nonnegative",
            ),
            (
                "row without a size",
                format!("{HEAD}base\tcore\n"),
                "bound-images.tsv:2: missing size",
            ),
            (
                "row without a group",
                format!("{HEAD}base\n"),
                "bound-images.tsv:2: missing group",
            ),
            (
                "no size column",
                "image\tgroup\nbase\tcore\n".into(),
                "bound-images.tsv missing size_gb column",
            ),
            (
                "no group column",
                "image\tsize_gb\nbase\t8\n".into(),
                "bound-images.tsv missing group column",
            ),
            ("empty table", String::new(), "Empty bound-images.tsv"),
            (
                "header only",
                HEAD.into(),
                "Bake budget: no Day-0 subjects examined",
            ),
            (
                "firstboot images only",
                format!("{HEAD}a\tfirstboot\t1\n"),
                "Bake budget: no Day-0 subjects examined",
            ),
        ] {
            rows.push(row(name, check, vec![put(TSV, table)], fail(want)));
        }
        judge(&base, &rows);
    }
}
