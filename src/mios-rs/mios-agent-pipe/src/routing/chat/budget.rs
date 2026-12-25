// AI-hint: The token budget of conversations and of unattended turns: a rolling window per key, and a limit on unattended turns at the same time.
// AI-related: usr/lib/mios/agent-pipe/mios_pipe/routing/chat.py, usr/share/mios/mios.toml
use crate::{
    app::{App, Part},
    kernel::config::{cfg_num, env_str, toml_section, Config},
    py,
};
use std::{
    collections::VecDeque,
    sync::{Arc, Mutex, PoisonError},
    time::Instant,
};

#[derive(Default)]
struct State {
    /// What each key was charged in the window, the least recently charged key first.
    ledger: VecDeque<(String, VecDeque<(Instant, i64)>)>,
    /// The unattended turns that are running.
    unattended: Vec<(String, Instant)>,
}

/// `[budget]`; a ceiling of 0 or less does not limit.
pub struct Budget {
    enabled: bool,
    conversation_ceil: i64,
    unattended_ceil: i64,
    max_unattended: i64,
    window_s: f64,
    /// What a turn is charged when it starts.
    per_turn: i64,
    /// A running turn older than this was abandoned.
    inflight_ttl_s: f64,
    max_keys: usize,
    state: Mutex<State>,
}

impl Part for Budget {
    fn build(app: &App) -> Self {
        let table = toml_section(app, "budget");
        let whole = |env, key, default| cfg_num::<i64>(app, &table, env, key, default);
        let seconds = |env, key, default| cfg_num::<f64>(app, &table, env, key, default);
        let enable = table.get("enable").map_or("true".into(), py::str);
        let enable = env_str(app, "MIOS_BUDGET_ENABLE", &enable);
        Budget {
            enabled: !["0", "false", "no"].contains(&enable.trim().to_lowercase().as_str()),
            conversation_ceil: whole(
                "MIOS_BUDGET_CONV_TOKEN_CEIL",
                "conversation_token_ceil",
                2_000_000,
            ),
            unattended_ceil: whole(
                "MIOS_BUDGET_AUTO_TOKEN_CEIL",
                "autonomous_token_ceil",
                400_000,
            ),
            max_unattended: whole(
                "MIOS_BUDGET_AUTO_MAX_INFLIGHT",
                "autonomous_max_inflight",
                1,
            ),
            window_s: seconds("MIOS_BUDGET_WINDOW_S", "window_s", 3600.0),
            per_turn: whole("MIOS_BUDGET_PER_TURN_ESTIMATE", "per_turn_estimate", 8192),
            inflight_ttl_s: seconds("MIOS_BUDGET_INFLIGHT_TTL_S", "inflight_ttl_s", 900.0),
            max_keys: app.part::<Config>().budget_ledger_max.max(16) as usize,
            state: Mutex::default(),
        }
    }
}

impl State {
    /// What `key` was charged since `window_s` ago.
    fn spent(&mut self, key: &str, now: Instant, window_s: f64) -> i64 {
        let Some((_, charges)) = self.ledger.iter_mut().find(|(have, _)| have == key) else {
            return 0;
        };
        charges.retain(|(at, _)| now.duration_since(*at).as_secs_f64() <= window_s);
        charges.iter().map(|(_, tokens)| tokens).sum()
    }

    fn charge(&mut self, key: &str, now: Instant, tokens: i64, max_keys: usize) {
        if tokens <= 0 {
            return;
        }
        let at = self.ledger.iter().position(|(have, _)| have == key);
        let (_, mut charges) = at.and_then(|at| self.ledger.remove(at)).unwrap_or_default();
        charges.push_back((now, tokens));
        self.ledger.push_back((key.to_owned(), charges));
        while self.ledger.len() > max_keys {
            self.ledger.pop_front();
        }
    }
}

/// A turn that was let in; an unattended one counts as running until this is dropped.
#[must_use = "the turn counts as over when this is dropped"]
pub struct Admitted {
    budget: Arc<Budget>,
    turn: Option<String>,
}

impl Drop for Admitted {
    fn drop(&mut self) {
        if let Some(turn) = &self.turn {
            let mut state = self.budget.lock();
            state.unattended.retain(|(have, _)| have != turn);
        }
    }
}

impl Budget {
    fn lock(&self) -> std::sync::MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn admit(&self, conversation: &str, source: Option<&str>, turn: &str) -> Result<(), String> {
        let now = Instant::now();
        let window = self.window_s as i64;
        let conversation = format!("conv:{conversation}");
        let mut state = self.lock();
        let (used, ceil) = (
            state.spent(&conversation, now, self.window_s),
            self.conversation_ceil,
        );
        if ceil > 0 && used >= ceil {
            return Err(format!(
                "conversation token budget exhausted ({used}/{ceil} in {window}s)"
            ));
        }
        if let Some(source) = source {
            let source = format!("auto:{source}");
            state
                .unattended
                .retain(|(_, at)| now.duration_since(*at).as_secs_f64() <= self.inflight_ttl_s);
            let (used, ceil) = (
                state.spent(&source, now, self.window_s),
                self.unattended_ceil,
            );
            if ceil > 0 && used >= ceil {
                return Err(format!(
                    "autonomous token budget exhausted ({used}/{ceil} in {window}s)"
                ));
            }
            let running = state.unattended.len();
            if self.max_unattended > 0 && running as i64 >= self.max_unattended {
                return Err(format!(
                    "autonomous concurrency limit reached ({running}/{} in flight)",
                    self.max_unattended
                ));
            }
            state.charge(&source, now, self.per_turn, self.max_keys);
            state.unattended.push((turn.to_owned(), now));
        }
        state.charge(&conversation, now, self.per_turn, self.max_keys);
        Ok(())
    }
}

/// Charge a turn to its conversation, and to `source` when a schedule or rule started it. Err says which limit is reached.
pub fn admit(
    app: &Arc<App>,
    conversation: &str,
    source: Option<&str>,
    turn: &str,
) -> Result<Admitted, String> {
    let budget = app.part::<Budget>();
    let turn = source.filter(|_| budget.enabled).map(|_| turn.to_owned());
    if budget.enabled {
        budget.admit(conversation, source, turn.as_deref().unwrap_or_default())?;
    }
    Ok(Admitted { budget, turn })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_turn_is_refused_over_a_limit_until_there_is_room() {
        const ON: Result<(), &str> = Ok(());
        /// A step with this source ends the unattended turns that run.
        const END: Option<&str> = Some("end");
        type Step = (&'static str, Option<&'static str>, Result<(), &'static str>);
        /// Its name, the `[budget]` table, the environment and the turns.
        type Case<'a> = (&'a str, &'a str, &'a [(&'a str, &'a str)], Vec<Step>);
        let (cron, rule) = (Some("cron"), Some("rule"));
        let mut old_keys: Vec<Step> = vec![
            ("a", rule, ON),
            ("", END, ON),
            (
                "b",
                rule,
                Err("autonomous token budget exhausted (8192/8192 in 3600s)"),
            ),
        ];
        // At least 16 keys are kept, and after these "a" is not among them.
        const NEW: [&str; 16] = [
            "n0", "n1", "n2", "n3", "n4", "n5", "n6", "n7", "n8", "n9", "n10", "n11", "n12", "n13",
            "n14", "n15",
        ];
        old_keys.extend(NEW.map(|key| (key, None, ON)));
        old_keys.push(("a", None, ON));
        let cases: [Case; 4] = [
            (
                "ceilings",
                "per_turn_estimate = 10\nconversation_token_ceil = 20\nautonomous_token_ceil = 0",
                &[("MIOS_BUDGET_WINDOW_S", "60")],
                vec![
                    ("a", None, ON),
                    ("a", None, ON),
                    (
                        "a",
                        None,
                        Err("conversation token budget exhausted (20/20 in 60s)"),
                    ),
                    ("b", cron, ON),
                    (
                        "c",
                        cron,
                        Err("autonomous concurrency limit reached (1/1 in flight)"),
                    ),
                    ("c", None, ON),
                    ("", END, ON),
                    ("c", cron, ON),
                ],
            ),
            (
                "unattended tokens and old keys",
                "autonomous_token_ceil = 8192\nconversation_token_ceil = 1",
                &[("MIOS_BUDGET_LEDGER_MAX", "2")],
                old_keys,
            ),
            (
                "one unattended turn at a time, whatever started it",
                "per_turn_estimate = 100\nconversation_token_ceil = 100\nautonomous_token_ceil = 10_000_000",
                &[],
                vec![
                    ("k", None, ON),
                    (
                        "k",
                        None,
                        Err("conversation token budget exhausted (100/100 in 3600s)"),
                    ),
                    ("c1", Some("src-alpha"), ON),
                    (
                        "c2",
                        Some("src-beta"),
                        Err("autonomous concurrency limit reached (1/1 in flight)"),
                    ),
                    ("", END, ON),
                    ("c3", Some("src-gamma"), ON),
                ],
            ),
            (
                "switched off",
                "enable = false\nconversation_token_ceil = 1",
                &[],
                vec![("a", None, ON), ("a", None, ON)],
            ),
        ];
        for (label, toml, env, steps) in cases {
            let app = App::for_test(&format!("[budget]\n{toml}"), env);
            let mut running = Vec::new();
            for (at, (conversation, source, wanted)) in steps.into_iter().enumerate() {
                if source == END {
                    running.clear();
                    continue;
                }
                let got = admit(&app, conversation, source, &at.to_string());
                let got = got.map(|turn| running.push(turn));
                assert_eq!(got, wanted.map_err(String::from), "{label}, step {at}");
            }
        }
    }
}
