// AI-hint: Counts each person's requests per minute and spend per day against their limits; the caller supplies the clock.
// AI-related: usr/lib/mios/agent-pipe/mios_pipe/access/quota.py, src/mios-rs/mios-agent-pipe/src/access/policy.rs
use mios_runtime::support::float_repr;
use std::collections::{HashMap, VecDeque};

const WINDOW_S: f64 = 60.0;
const BUDGET_WINDOW_S: f64 = 86400.0;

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
        if user.is_empty() {
            return Ok(());
        }
        let requests = self.requests.entry(user.to_owned()).or_default();
        while requests.front().is_some_and(|at| *at < now - WINDOW_S) {
            requests.pop_front();
        }
        let (used, limit) = (requests.len(), self.rpm_limit);
        if limit > 0 && used as i64 >= limit {
            return Err(format!("rate limit: {used}/{limit} req per {WINDOW_S:.0}s"));
        }
        let mut budget = match self.spend.get(user) {
            Some(open) if now - open.window_start < BUDGET_WINDOW_S => *open,
            _ => Budget {
                window_start: now,
                spent: 0.0,
            },
        };
        let (spent, limit) = (budget.spent, self.daily_budget);
        if limit > 0.0 && spent + cost.max(0.0) > limit {
            return Err(format!(
                "budget exceeded: {spent:.4}+{cost:.4} > {}",
                float_repr(limit)
            ));
        }
        requests.push_back(now);
        budget.spent += cost.max(0.0);
        self.spend.insert(user.to_owned(), budget);
        Ok(())
    }

    pub fn snapshot(&self, user: &str) -> Budget {
        self.spend.get(user).copied().unwrap_or_default()
    }

    /// Puts a stored window back unless it is empty or has rolled over.
    pub fn restore(&mut self, user: &str, stored: Budget, now: f64) {
        let open = stored.window_start > 0.0
            && stored.spent > 0.0
            && now - stored.window_start < BUDGET_WINDOW_S;
        if open && !user.is_empty() {
            self.spend.insert(user.to_owned(), stored);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn requests_are_limited_per_person_and_sliding_minute() {
        let mut quota = QuotaTracker::new(3, 0.0);
        for second in 0..3 {
            assert_eq!(quota.check("a", 1000.0 + f64::from(second), 999.0), Ok(()));
        }
        assert_eq!(
            quota.check("a", 1003.0, 0.0),
            Err("rate limit: 3/3 req per 60s".into())
        );
        assert_eq!(quota.check("b", 1003.0, 0.0), Ok(()));
        // The request at exactly the window's edge still counts.
        assert!(quota.check("a", 1060.0, 0.0).is_err());
        assert_eq!(quota.check("a", 1060.5, 0.0), Ok(()));
        assert!((0..9).all(|_| quota.check("", 0.0, 9.0).is_ok()));
    }

    #[test]
    fn spend_is_limited_per_day_and_refused_requests_cost_nothing() {
        let mut quota = QuotaTracker::new(0, 1.0);
        assert_eq!(quota.check("a", 5.0, 0.4), Ok(()));
        assert_eq!(quota.check("a", 6.0, 0.4), Ok(()));
        assert_eq!(
            quota.check("a", 7.0, 0.4),
            Err("budget exceeded: 0.8000+0.4000 > 1.0".into())
        );
        assert_eq!(quota.check("a", 8.0, -5.0), Ok(()));
        let held = quota.snapshot("a");
        assert_eq!((held.window_start, held.spent), (5.0, 0.8));
        assert_eq!(quota.check("a", 86405.0, 0.9), Ok(()));
        assert_eq!(quota.snapshot("a").window_start, 86405.0);
        assert_eq!(quota.snapshot("nobody"), Budget::default());
    }

    #[test]
    fn only_an_open_window_is_restored() {
        let stored = Budget {
            window_start: 100.0,
            spent: 5.0,
        };
        let mut quota = QuotaTracker::new(0, 10.0);
        quota.restore("a", stored, 200.0);
        assert!(quota.check("a", 200.0, 6.0).is_err());
        assert_eq!(quota.check("a", 200.0, 4.0), Ok(()));
        for (user, stored, now) in [
            ("b", stored, 86500.0),
            (
                "b",
                Budget {
                    spent: 0.0,
                    ..stored
                },
                200.0,
            ),
            (
                "b",
                Budget {
                    window_start: 0.0,
                    ..stored
                },
                200.0,
            ),
            ("", stored, 200.0),
        ] {
            quota.restore(user, stored, now);
            assert_eq!(quota.snapshot(user), Budget::default());
        }
    }
}
