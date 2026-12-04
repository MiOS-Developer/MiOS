#!/usr/bin/env python3
# AI-hint: The Portal's status and goals card: runs the served /portal/status.js and the Portal's own mount in node against hostile labels, old payloads and failed answers. The settings page has its own tests.
# AI-related: /usr/lib/mios/agent-pipe/mios_pipe/routing/portal_assets.py, /usr/lib/mios/ts/portal/app.ts, /tests/test-portal-settings.py
import json
import re
import subprocess
import time
import tomllib
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
STATUS_SOURCE = re.search(r'_PORTAL_STATUS_JS = r"""(.*?)"""', (ROOT / "usr/lib/mios/agent-pipe/mios_pipe/routing/portal_assets.py").read_text(encoding="utf-8"), re.S).group(1)
# As portal_status.status_js serves it: the first-poll retry cap is [portal.status].refresh_s.
STATUS_REFRESH_S = tomllib.loads((ROOT / "usr/share/mios/mios.toml").read_text())["portal"]["status"]["refresh_s"]
STATUS_JS = STATUS_SOURCE.replace("var RETRY_MAX_S=0;", f"var RETRY_MAX_S={STATUS_REFRESH_S};", 1)

STATUS_NODE = r'''
const fs = require('fs'), vm = require('vm');
const input = JSON.parse(fs.readFileSync(0, 'utf8'));
const home = fs.readFileSync(input.path, 'utf8');
const events = {fetch: [], timers: [], innerHTML: []};
function node(tag) {
  const n = {tag, children: [], className: '', style: {}, _t: '', appendChild(c) { this.children.push(c); return c; }};
  Object.defineProperty(n, 'textContent', {get() { return this._t + this.children.map(c => c.textContent).join(''); },
    set(v) { this._t = String(v); this.children = []; }});
  Object.defineProperty(n, 'innerHTML', {get() { return ''; }, set(v) { events.innerHTML.push(String(v)); }});
  return n;
}
const ids = {'[data-keep="status"]': node('section'), '[data-status-grid]': node('div'), '[data-status-note]': node('span')};
ids['[data-keep="status"]'].hidden = true;
const ctx = {q: sel => ids[sel] || null, Date, Math, String, JSON,
  document: {hidden: false, createElement: node, addEventListener() {}},
  setTimeout: (fn, ms) => { events.timers.push(ms); return 1; }, clearTimeout() {},
  fetch: async (url, options) => {
    events.fetch.push({url, options});
    if (input.networkError) throw new Error('transport interrupted');
    const status = input.status || 200;
    return {ok: status >= 200 && status < 300, status,
      json: async () => { if (input.badJson) throw new SyntaxError('bad response JSON'); return input.body; }};
  }};
ctx.window = ctx;
vm.createContext(ctx);
// The Portal's own mount, as it runs in the page.
vm.runInContext(home.match(/^function mountStatus\(\) *\{[\s\S]*?^}/m)[0], ctx);
(async () => {
  if (input.scriptLoads !== false) vm.runInContext(input.statusJs, ctx);
  vm.runInContext('mountStatus()', ctx);
  for (let i = 0; i < 6; i++) await new Promise(r => setImmediate(r));
  const grid = ids['[data-status-grid]'];
  process.stdout.write(JSON.stringify({events, shown: !ids['[data-keep="status"]'].hidden, text: grid.textContent,
    note: ids['[data-status-note]'].textContent, opacity: grid.style.opacity || '', cardClass: grid.children.length ? grid.children[0].className : null}));
})().catch(error => { console.error(error); process.exitCode = 1; });
'''

STATUS_FIXTURE = {
    "object": "mios.portal.status", "schema_version": "1", "ts": 1, "refresh_s": 15, "stale_after_s": 120,
    "node": "blade-a",
    "nodes": [{"name": "blade-a", "local": True, "state": "ok", "mios_version": "0.3.0", "image_ref": None,
               "image_branch": "main", "profile": "full", "os_version": None, "git_head": "0" * 40,
               "git_branch": "main", "git_dirty": 0, "bootc_state": "not-bootc", "booted_image": None,
               "booted_digest": None, "staged_image": None, "rollback_image": None, "spec_age_s": 3}],
    "agents": {"state": "ok", "age_s": 1, "total": 1, "online": 1, "pending": 0, "sources": [],
               "rows": [{"agent_id": "a", "kind": "claude", "label": "<img src=x onerror=1>", "online": True,
                         "pending": 0, "parent_agent_id": None, "node": None, "session_name": None,
                         "source": "local", "subagent": False}]},
    "goal": {"path": ".devloop/goal_state.json", "objective": "goal", "stopping_condition": "stop",
             "status": "IN_PROGRESS", "created_at": None, "completed_at": None, "evaluated": "recorded",
             "criteria": [{"id": "C-01", "criterion_type": "test", "description": "d", "passed": None,
                           "details": None}], "non_goals": []},
    "goals": [{"path": ".devloop/GOALS.md", "title": "T", "conditions": [{"id": "SC-1", "condition": "c"}]}],
    "tasks": {"state": "ok", "total": 1, "by_status": {"pending": 1, "in_progress": 0, "completed": 0,
              "incomplete": 0, "cancelled": 0, "other": 0}, "overrides": 0, "invalid_lines": 0,
              "in_progress": [], "ready": []},
    "services": [{"name": "agent-pipe", "unit": "mios-agent-pipe.service", "active": "active"}],
    "sources": [{"name": "agents", "state": "ok", "detail": "snapshot fresh", "age_s": 1}]}


class TestPortalStatusCard(unittest.TestCase):
    def _status_case(self, **case):
        payload = {"path": str(ROOT / "usr/share/mios/portal/home.js"), "body": STATUS_FIXTURE, "statusJs": STATUS_JS, **case}
        result = subprocess.run(["node", "-e", STATUS_NODE], input=json.dumps(payload), capture_output=True,
                                text=True, check=True, timeout=15)
        return json.loads(result.stdout)

    def test_status_card_mounts_the_portal_renderer_and_renders_text_only(self):
        output = self._status_case(body=dict(STATUS_FIXTURE, ts=int(time.time())))
        events = output["events"]
        self.assertEqual([(e["url"], e["options"]) for e in events["fetch"]],
                         [("/portal/status", {"credentials": "same-origin", "cache": "no-store"})])
        self.assertTrue(output["shown"])
        self.assertEqual(output["cardClass"], "mh-card", "mounted with this page's classes")
        self.assertIn("<img src=x onerror=1>", output["text"], "a hostile label is written as text")
        self.assertIn("C-01not evaluated", output["text"], "a never-evaluated criterion is not a failure")
        self.assertEqual(events["innerHTML"], [], "innerHTML never receives fixture data")
        self.assertEqual(events["timers"], [STATUS_FIXTURE["refresh_s"] * 1000], "cadence comes from the payload")
        self.assertNotIn("stale since", output["note"])

    def test_status_card_marks_an_old_payload_stale(self):
        output = self._status_case()  # STATUS_FIXTURE.ts is 1: far older than stale_after_s
        self.assertIn("stale since", output["note"])
        self.assertEqual(output["opacity"], "0.5")

    def test_status_card_stays_hidden_on_any_other_answer(self):
        self.assertEqual(STATUS_SOURCE.count("var RETRY_MAX_S=0;"), 1, "the served retry cap has one placeholder")
        cases = [{"scriptLoads": False}, {"status": 404}, {"status": 401},
                 {"networkError": True}, {"badJson": True}, {"body": {"object": "something.else"}}]
        for case in cases:
            with self.subTest(case):
                output = self._status_case(**case)
                self.assertFalse(output["shown"])
                quiet = case.get("scriptLoads") is False
                # A failed first poll schedules one bounded retry (1 s, doubling to refresh_s); without the script none.
                self.assertEqual(output["events"]["timers"], [] if quiet else [1000])
                self.assertEqual(len(output["events"]["fetch"]), 0 if quiet else 1)

    def test_status_card_unserved_script_retries_nothing(self):
        """Negative control: the retry above comes from the served cap; the unserved source stops."""
        output = self._status_case(networkError=True, statusJs=STATUS_SOURCE)
        self.assertEqual(output["events"]["timers"], [])


if __name__ == "__main__":
    unittest.main()
