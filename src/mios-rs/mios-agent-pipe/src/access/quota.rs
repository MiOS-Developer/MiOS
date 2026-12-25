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
    fn limits_hold_per_person_and_window() {
        const FULL: &str = "rate limit: 3/3 req per 60s";
        const SPENT: &str = "budget exceeded: 0.8000+0.4000 > 1.0";
        // Requests per minute, spend per day; then who, when, at what cost, and why not.
        for (rpm, daily, steps) in [
            (
                3,
                0.0,
                &[
                    ("a", 1000.0, 999.0, ""),
                    ("a", 1001.0, 999.0, ""),
                    ("a", 1002.0, 999.0, ""),
                    ("a", 1003.0, 0.0, FULL),
                    ("b", 1003.0, 0.0, ""),
                    // The request at exactly the window's edge still counts.
                    ("a", 1060.0, 0.0, FULL),
                    ("a", 1060.5, 0.0, ""),
                    ("a", 1061.0, 0.0, FULL),
                ][..],
            ),
            (
                1,
                0.0,
                &[
                    ("a", 0.0, 0.0, ""),
                    ("a", 1.0, 0.0, "rate limit: 1/1 req per 60s"),
                    ("b", 1.0, 0.0, ""),
                    ("", 1.0, 9.0, ""),
                    ("", 1.0, 9.0, ""),
                ],
            ),
            (
                0,
                1.0,
                &[
                    ("a", 5.0, 0.4, ""),
                    ("a", 6.0, 0.4, ""),
                    ("a", 7.0, 0.4, SPENT),
                    // A refused request cost nothing, and a negative cost gives nothing back.
                    ("a", 8.0, -5.0, ""),
                    ("a", 9.0, 0.4, SPENT),
                    ("b", 9.0, 0.9, ""),
                    ("a", 86404.0, 0.4, SPENT),
                    ("a", 86405.0, 0.9, ""),
                    // The new day binds like the first.
                    ("a", 86406.0, 0.4, "budget exceeded: 0.9000+0.4000 > 1.0"),
                    ("a", 172804.0, 0.4, "budget exceeded: 0.9000+0.4000 > 1.0"),
                    ("a", 172805.0, 0.9, ""),
                ],
            ),
        ] {
            let mut quota = QuotaTracker::new(rpm, daily);
            for (user, now, cost, why) in steps {
                let got = quota.check(user, *now, *cost).err().unwrap_or_default();
                assert_eq!(got, *why, "{rpm} {daily}: {user:?} at {now}");
            }
        }
        let mut unlimited = QuotaTracker::new(0, 0.0);
        assert!((0..50).all(|at| unlimited.check("a", f64::from(at), 999.0).is_ok()));
    }

    #[test]
    fn only_an_open_window_is_restored() {
        let budget = |window_start, spent| Budget {
            window_start,
            spent,
        };
        let mut before = QuotaTracker::new(0, 10.0);
        for (user, now, cost) in [("a", 100.0, 3.0), ("a", 101.0, 2.0), ("b", 101.0, 1.0)] {
            assert_eq!(before.check(user, now, cost), Ok(()));
        }
        let stored = before.snapshot("a");
        assert_eq!(stored, budget(100.0, 5.0));
        assert_eq!(before.snapshot("b"), budget(101.0, 1.0));
        assert_eq!(before.snapshot("nobody"), Budget::default());

        let mut quota = QuotaTracker::new(0, 10.0);
        for (user, stored, now, held) in [
            ("a", stored, 200.0, stored),
            ("late", stored, 86499.0, stored),
            ("old", stored, 86500.0, Budget::default()),
            ("free", budget(100.0, 0.0), 200.0, Budget::default()),
            ("none", budget(0.0, 5.0), 200.0, Budget::default()),
            ("empty", Budget::default(), 100.0, Budget::default()),
            ("", stored, 200.0, Budget::default()),
        ] {
            quota.restore(user, stored, now);
            assert_eq!(quota.snapshot(user), held, "{user:?}");
        }
        assert!(quota.check("a", 200.0, 6.0).is_err(), "it still binds");
        assert_eq!(quota.check("a", 200.0, 4.0), Ok(()));
    }
}
