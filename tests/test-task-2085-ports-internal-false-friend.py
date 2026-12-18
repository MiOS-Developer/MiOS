#!/usr/bin/env python3
"""task_2085: [ports] *_internal false-friend keys resolve and are lint-whitelisted."""
import os, re, subprocess, sys, tomllib, unittest

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
TOML = os.path.join(ROOT, "usr/share/mios/mios.toml")
USERENVS = [os.path.join(ROOT, "tools/lib/userenv.sh"),
            os.path.join(ROOT, "usr/lib/mios/userenv.sh")]
NEW = {"cockpit_internal": 9090, "searxng_internal": 8888, "crawl4ai_internal": 11235,
       "firecrawl_internal": 3002, "igpu": 11436, "win_llm_light": 11450}
SIBLINGS = ("searxng", "crawl4ai", "firecrawl", "llm_light")


def load():
    with open(TOML, "rb") as f:
        return tomllib.load(f)


def emit():
    env = dict(os.environ, MIOS_TOML_ROOT=ROOT, MIOS_VENDOR_TOML=TOML, MIOS_RESOLVER_NATIVE="0",
               MIOS_HOST_TOML="/nonexistent", MIOS_USER_TOML="/nonexistent")
    out = subprocess.run([sys.executable, os.path.join(ROOT, "usr/lib/mios/mios_toml.py"),
                          "--emit=shell"], env=env, capture_output=True, text=True, check=True).stdout
    return dict(re.findall(r"^export (MIOS_PORTS_\w+)=(\S+)$", out, re.M))


class PortsInternal(unittest.TestCase):
    def test_values_and_distinct_from_published(self):
        ports = load()["ports"]
        for k, v in NEW.items():
            self.assertEqual(ports.get(k), v, k)
        for s in SIBLINGS:
            self.assertNotIn(ports[s], NEW.values(), s)

    def test_env_emitted(self):
        env = emit()
        for k, v in NEW.items():
            self.assertEqual(env.get("MIOS_PORTS_" + k.upper()), str(v), k)

    def test_lint_whitelist_both_twins(self):
        for p in USERENVS:
            txt = open(p).read()
            block = txt[txt.index("_ssot_lint_ports_dummy=("):]
            block = block[:block.index("\n)")]
            for k in NEW:
                self.assertIn('"MIOS_PORT_%s"' % k.upper(), block, (p, k))

    def test_negative_searxng_internal_not_published_value(self):
        # false-friend guard: the internal key must never collapse onto its sibling
        ports = load()["ports"]
        self.assertNotEqual(ports["searxng_internal"], ports["searxng"])
        self.assertNotIn("MIOS_PORT_NOPE_INTERNAL", emit())


if __name__ == "__main__":
    unittest.main()
