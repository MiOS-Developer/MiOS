# AI-hint: For tests: what the Settings page offers a person. Runs the page's own code (usr/lib/mios/ts/portal/settings.ts) on this tree's mios.toml in node and reads the fields from the HTML it makes, so a setting the page does not show is a setting that is missing here.
# AI-related: /usr/lib/mios/ts/portal/settings.ts, /usr/lib/mios/ts/portal/toml.ts, /src/mios-rs/mios-tests/src/portal/settings_page.rs, /src/mios-rs/mios-tests/src/ssot_and_config/configurator.rs
# AI-functions: run_node, fields
"""Skips (unittest.SkipTest) where node is not installed."""
import json
import os
import shutil
import subprocess
import unittest

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))

_PRELUDE = r"""
import { readFileSync } from "node:fs";
const at = %s;
const toml = await import(at + "/usr/lib/mios/ts/portal/toml.ts");
const settings = await import(at + "/usr/lib/mios/ts/portal/settings.ts");
const input = JSON.parse(readFileSync(0, "utf8"));
const shipped = readFileSync(input.toml || at + "/usr/share/mios/mios.toml", "utf8");
const out = (v) => process.stdout.write(JSON.stringify(v));
"""

_FIELDS = r"""
const m = settings.makeModel(shipped, toml.parseToml(shipped), null);
const pages = new Map(), res = {};
for (const id of input.keys) {
  const path = settings.splitPath(id), home = toml.pathId(path.slice(0, -1));
  if (!pages.has(home)) pages.set(home, settings.settingsPage(m, "#", home, "", -1));
  const up = toml.pathId(path.slice(0, -2)); // a small table is shown on the page of the table above it
  if (up && !pages.has(up)) pages.set(up, settings.settingsPage(m, "#", up, "", -1));
  const mark = 'data-field="' + toml.pathId(path).replace(/"/g, "&quot;") + '"';
  if (![home, up].some((p) => (pages.get(p) || "").includes(mark))) continue;
  const f = settings.fieldOf(m, path);
  res[id] = { kind: f.kind, label: f.label, options: f.options, min: f.words.min, max: f.words.max };
}
out(res);
"""


def run_node(body, data=None, env=None):
    """body runs in node with toml, settings, shipped, input and out(value); returns what it gave to out."""
    if not shutil.which("node"):
        raise unittest.SkipTest("node is not installed")
    script = _PRELUDE % json.dumps(ROOT) + body
    run = subprocess.run(["node", "--no-warnings", "--input-type=module", "-e", script], input=json.dumps(data or {}), capture_output=True, text=True,
                         timeout=120, env={**os.environ, **(env or {})})
    if run.returncode:
        raise AssertionError(run.stderr[-3000:])
    return json.loads(run.stdout)


def fields(*keys, toml=None):
    """{setting: {kind, label, options, min, max}} of those the page shows; toml is another settings file."""
    return run_node(_FIELDS, {"keys": list(keys), "toml": toml})
