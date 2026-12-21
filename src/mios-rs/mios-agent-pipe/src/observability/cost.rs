// AI-hint: Energy and dollar accounting for model dispatches: the rate model and the running ledger.
// AI-related: usr/lib/mios/agent-pipe/mios_pipe/observability/cost.py, src/mios-rs/mios-agent-pipe/src/observability/events.rs
use std::{collections::BTreeMap, sync::Mutex};

use serde_json::Value;

use super::events::CostRecord;
use crate::app::{App, Part};

/// The configured rates (server.py's _COST_MODEL).
pub struct CostModel {
    pub gpu_watts: f64,
    pub usd_per_kwh: f64,
    pub remote_usd_per_mtok: f64,
}

impl Part for CostModel {
    fn build(app: &App) -> Self {
        todo!("port")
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

    pub fn estimate(
        &self,
        lane: &str,
        elapsed_s: f64,
        prompt_tokens: i64,
        completion_tokens: i64,
        is_remote: bool,
    ) -> CostRecord {
        todo!("port")
    }
}

#[derive(Clone, Default)]
pub struct CostTotals {
    pub usd: f64,
    pub energy_wh: f64,
    pub tokens: i64,
    pub n: u64,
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
    pub fn record(&self, cost: &CostRecord) {
        todo!("port")
    }

    /// A budget of zero or less means no budget, which is never exceeded.
    pub fn over_budget(&self, budget_usd: f64) -> bool {
        todo!("port")
    }

    /// `{dispatches, usd, energy_wh, tokens, by_lane}`
    pub fn snapshot(&self) -> Value {
        todo!("port")
    }
}
