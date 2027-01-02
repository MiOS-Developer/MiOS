<!-- AI-hint: The frozen evaluation suite: task set, recorded trials, baseline and the gate that runs them. -->
# Frozen evaluation suite (task_927)

- `suite.json`: the frozen task set (`mios-bench run` format).
- `trials.json`: recorded per-trial results (3 trials/task) from a scored run.
- `baseline.json`: metrics recorded from `trials.json` (`mios-bench eval --record`).

CI runs `mios-bench eval` (config: `[eval]` in mios.toml); a task-set change, trial-count
change or any of pass@1 / pass@k / pass^k below baseline fails the tier. To refresh
trials from a live lane: `mios-bench run suite.json --k 3 --out trials.json`, then
re-record the baseline in a reviewed change.
