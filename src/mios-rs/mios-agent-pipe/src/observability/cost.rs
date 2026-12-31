// AI-hint: Energy and dollar accounting for model dispatches: the rate model and the running ledger.
// AI-related: usr/lib/mios/agent-pipe/mios_pipe/observability/cost.py, src/mios-rs/mios-agent-pipe/src/observability/events.rs
use std::{
    collections::BTreeMap,
    sync::{Mutex, MutexGuard, PoisonError},
};

use serde_json::{json, Value};

use super::events::{round, CostRecord};
use crate::{
    app::{App, Part},
    kernel::config::toml_section,
    py,
};

/// The configured rates (server.py's _COST_MODEL).
pub struct CostModel {
    pub gpu_watts: f64,
    pub usd_per_kwh: f64,
    pub remote_usd_per_mtok: f64,
}

impl Part for CostModel {
    fn build(app: &App) -> Self {
        let cost = toml_section(app, "cost");
        // A rate of 0 means the default, as in Python.
        let rate = |key: &str, default: f64| {
            cost.get(key)
                .filter(|value| py::truthy(value))
                .and_then(py::float)
                .unwrap_or(default)
        };
        Self::new(
            rate("gpu_watts", 350.0),
            rate("usd_per_kwh", 0.0),
            rate("remote_usd_per_mtok", 0.0),
        )
    }
}

impl CostModel {
    /// Negative rates count as zero.
    pub fn new(gpu_watts: f64, usd_per_kwh: f64, remote_usd_per_mtok: f64) -> Self {
        Self {
            gpu_watts: gpu_watts.max(0.0),
            usd_per_kwh: usd_per_kwh.max(0.0),
            remote_usd_per_mtok: remote_usd_per_mtok.max(0.0),
        }
    }

    /// A local dispatch costs its energy at the electricity price; a remote one costs its tokens at
    /// the provider's price and uses no energy here.
    pub fn estimate(
        &self,
        lane: &str,
        elapsed_s: f64,
        prompt_tokens: i64,
        completion_tokens: i64,
        is_remote: bool,
    ) -> CostRecord {
        let tokens = prompt_tokens
            .max(0)
            .saturating_add(completion_tokens.max(0));
        let elapsed_s = elapsed_s.max(0.0);
        let (energy_wh, usd) = if is_remote {
            (0.0, tokens as f64 / 1e6 * self.remote_usd_per_mtok)
        } else {
            let energy_wh = self.gpu_watts * elapsed_s * (1.0 / 3600.0);
            (energy_wh, energy_wh / 1000.0 * self.usd_per_kwh)
        };
        CostRecord {
            lane: lane.to_owned(),
            energy_wh: round(energy_wh, 4),
            usd: round(usd, 6),
            tokens,
            elapsed_s: round(elapsed_s, 3),
            remote: is_remote,
        }
    }
}

#[derive(Clone, Default)]
pub struct CostTotals {
    pub usd: f64,
    pub energy_wh: f64,
    pub tokens: i64,
    pub n: u64,
}

impl CostTotals {
    fn add(&mut self, cost: &CostRecord) {
        self.usd += cost.usd;
        self.energy_wh += cost.energy_wh;
        self.tokens = self.tokens.saturating_add(cost.tokens);
        self.n += 1;
    }
}

/// Cost so far, in total and per lane (server.py's _COST_LEDGER).
#[derive(Default)]
pub struct CostLedger {
    totals: Mutex<(CostTotals, BTreeMap<String, CostTotals>)>,
}

impl Part for CostLedger {
    fn build(_app: &App) -> Self {
        Self::default()
    }
}

impl CostLedger {
    fn held(&self) -> MutexGuard<'_, (CostTotals, BTreeMap<String, CostTotals>)> {
        self.totals.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub fn record(&self, cost: &CostRecord) {
        let lane = if cost.lane.is_empty() {
            "?"
        } else {
            &cost.lane
        };
        let mut held = self.held();
        held.0.add(cost);
        held.1.entry(lane.to_owned()).or_default().add(cost);
    }

    /// A budget of zero or less means no budget, which is never exceeded.
    pub fn over_budget(&self, budget_usd: f64) -> bool {
        budget_usd > 0.0 && self.held().0.usd >= budget_usd
    }

    /// `{dispatches, usd, energy_wh, tokens, by_lane}`
    pub fn snapshot(&self) -> Value {
        let held = self.held();
        let (all, lanes) = &*held;
        let by_lane: Value = lanes
            .iter()
            .map(|(lane, sum)| {
                let sum = json!({"usd": round(sum.usd, 6), "energy_wh": round(sum.energy_wh, 3),
                                 "tokens": sum.tokens, "n": sum.n});
                (lane.clone(), sum)
            })
            .collect();
        json!({"dispatches": all.n, "usd": round(all.usd, 6), "energy_wh": round(all.energy_wh, 3),
               "tokens": all.tokens, "by_lane": by_lane})
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dispatches_are_priced_at_the_configured_rates_and_add_up_per_lane() {
        type Dispatch = ((&'static str, f64, i64, i64, bool), [f64; 3], i64);
        type Case = (
            &'static str,
            [f64; 3],
            &'static [Dispatch],
            &'static str,
            [&'static [f64]; 2],
        );
        // The [cost] section, the rates read from it, dispatches with their energy, price, seconds
        // and tokens, the ledger, and budgets that are used up and that are not.
        #[rustfmt::skip]
        let cases: [Case; 6] = [
            ("gpu_watts = 360\nusd_per_kwh = 0.3\nremote_usd_per_mtok = 5", [360.0, 0.3, 5.0], &[
                (("dgpu", 10.0, 100, 50, false), [1.0, 0.0003, 10.0], 150),
                (("dgpu", 12.34567, -5, 70, false), [1.2346, 0.00037, 12.346], 70),
                (("", -1.0, 0, 10, false), [0.0, 0.0, 0.0], 10),
                (("far", 2.0005, 600_001, 400_000, true), [0.0, 5.000005, 2.001], 1_000_001),
            ], r#"{"dispatches":4,"usd":5.000675,"energy_wh":2.235,"tokens":1000231,"by_lane":{"?":{"usd":0.0,"energy_wh":0.0,"tokens":10,"n":1},"dgpu":{"usd":0.00067,"energy_wh":2.235,"tokens":220,"n":2},"far":{"usd":5.000005,"energy_wh":0.0,"tokens":1000001,"n":1}}}"#,
                [&[5.0], &[5.1, 0.0, -1.0]]),
            ("gpu_watts = 360\nusd_per_kwh = 1", [360.0, 1.0, 0.0], &[
                (("dgpu", 10.0, 0, 50, false), [1.0, 0.001, 10.0], 50),
                (("dgpu", 20.0, 0, 70, false), [2.0, 0.002, 20.0], 70),
                (("cpu", 5.0, 0, 10, false), [0.5, 0.0005, 5.0], 10),
            ], r#"{"dispatches":3,"usd":0.0035,"energy_wh":3.5,"tokens":130,"by_lane":{"cpu":{"usd":0.0005,"energy_wh":0.5,"tokens":10,"n":1},"dgpu":{"usd":0.003,"energy_wh":3.0,"tokens":120,"n":2}}}"#,
                [&[0.0001, 0.0035], &[0.004, 1.0, 0.0]]),
            ("gpu_watts = 350\nusd_per_kwh = 0.2\nremote_usd_per_mtok = 3", [350.0, 0.2, 3.0], &[
                (("a", 12.3456, 10, 5, false), [1.2003, 0.00024, 12.346], 15),
                (("r", 1.0, 1000, 500, true), [0.0, 0.0045, 1.0], 1_500),
            ], r#"{"dispatches":2,"usd":0.00474,"energy_wh":1.2,"tokens":1515,"by_lane":{"a":{"usd":0.00024,"energy_wh":1.2,"tokens":15,"n":1},"r":{"usd":0.0045,"energy_wh":0.0,"tokens":1500,"n":1}}}"#,
                [&[0.004], &[1.0]]),
            ("gpu_watts = 360\nremote_usd_per_mtok = 5", [360.0, 0.0, 5.0], &[
                (("local", 10.0, 0, 0, false), [1.0, 0.0, 10.0], 0),
                (("remote-gpt", 0.0, 600_000, 400_000, true), [0.0, 5.0, 0.0], 1_000_000),
            ], r#"{"dispatches":2,"usd":5.0,"energy_wh":1.0,"tokens":1000000,"by_lane":{"local":{"usd":0.0,"energy_wh":1.0,"tokens":0,"n":1},"remote-gpt":{"usd":5.0,"energy_wh":0.0,"tokens":1000000,"n":1}}}"#,
                [&[5.0], &[5.1]]),
            // A wattage of 0 is the default; a negative price is none.
            ("gpu_watts = 0\nusd_per_kwh = -1", [350.0, 0.0, 0.0], &[
                (("a", 10.0, 0, 0, false), [0.9722, 0.0, 10.0], 0),
            ], r#"{"dispatches":1,"usd":0.0,"energy_wh":0.972,"tokens":0,"by_lane":{"a":{"usd":0.0,"energy_wh":0.972,"tokens":0,"n":1}}}"#,
                [&[], &[0.0001]]),
            ("", [350.0, 0.0, 0.0], &[], r#"{"dispatches":0,"usd":0.0,"energy_wh":0.0,"tokens":0,"by_lane":{}}"#, [&[], &[0.0]]),
        ];
        for (toml, rates, dispatches, total, [spent, left]) in cases {
            let app = App::for_test(&format!("[cost]\n{toml}"), &[]);
            let (model, ledger) = (app.part::<CostModel>(), app.part::<CostLedger>());
            let read = [
                model.gpu_watts,
                model.usd_per_kwh,
                model.remote_usd_per_mtok,
            ];
            assert_eq!(read, rates, "{toml}");
            for ((lane, elapsed, prompt, completion, remote), [wh, usd, took], tokens) in dispatches
            {
                let cost = model.estimate(lane, *elapsed, *prompt, *completion, *remote);
                let record = format!(
                    r#"{{"lane":"{lane}","energy_wh":{wh:?},"usd":{usd:?},"tokens":{tokens},"elapsed_s":{took:?},"remote":{remote}}}"#
                );
                assert_eq!(json!(cost).to_string(), record, "{toml}");
                ledger.record(&cost);
            }
            assert_eq!(ledger.snapshot().to_string(), total, "{toml}");
            for (budgets, over) in [(spent, true), (left, false)] {
                for budget in budgets {
                    assert_eq!(ledger.over_budget(*budget), over, "{toml}: {budget}");
                }
            }
        }
    }
}
