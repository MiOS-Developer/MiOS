// AI-hint: Counts each person's requests per minute and spend per day against their limits; the caller supplies the clock.
// AI-related: usr/lib/mios/agent-pipe/mios_pipe/access/quota.py, src/mios-rs/mios-agent-pipe/src/access/policy.rs
use std::collections::{HashMap, VecDeque};

/// A person's budget window as it is stored: `window_start` in epoch seconds, 0 when none is open.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Budget {
    pub window_start: f64,
    pub spent: f64,
}

pub struct QuotaTracker {
    rpm_limit: i64,
    daily_budget: f64,
    requests: HashMap<String, VecDeque<f64>>,
    spend: HashMap<String, Budget>,
}

impl QuotaTracker {
    /// A limit of 0 or less is unlimited.
    pub fn new(rpm_limit: i64, daily_budget: f64) -> QuotaTracker {
        QuotaTracker {
            rpm_limit,
            daily_budget,
            requests: HashMap::new(),
            spend: HashMap::new(),
        }
    }

    /// Records the request when it is within the limits; otherwise the reason it is refused.
    pub fn check(&mut self, user: &str, now: f64, cost: f64) -> Result<(), String> {
        todo!("port")
    }

    pub fn snapshot(&self, user: &str) -> Budget {
        self.spend.get(user).copied().unwrap_or_default()
    }

    /// Puts a stored window back unless it is empty or has rolled over.
    pub fn restore(&mut self, user: &str, stored: Budget, now: f64) {
        todo!("port")
    }
}
