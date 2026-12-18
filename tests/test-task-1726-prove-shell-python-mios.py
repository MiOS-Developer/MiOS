#!/usr/bin/env python3
# AI-hint: Task 1726 differential property oracle. Generates random layered mios.toml documents (vendor < vendor.d < host < host.d < user < user.d, empty-string-never-overrides), runs userenv.sh (shell twin) and mios_toml.py (Python twin) on each, asserts identical MIOS_* projections, and shrinks any divergence to a minimal document. Negative cases plant a divergent key mapping in a copy of the Python twin and require it caught and shrunk.
# AI-related: usr/lib/mios/userenv.sh, usr/lib/mios/mios_toml.py, tests/test-resolver-dropin-parity.py, usr/share/mios/mios.toml [drift.resolver_parity]
import importlib.util, json, os, random, shutil, subprocess, sys, tempfile, tomllib, unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
spec = importlib.util.spec_from_file_location("dropin_parity", ROOT / "tests/test-resolver-dropin-parity.py")
dp = importlib.util.module_from_spec(spec)
spec.loader.exec_module(dp)

KNOBS = tomllib.loads((ROOT / "usr/share/mios/mios.toml").read_text(encoding="utf-8")) \
    .get("drift", {}).get("resolver_parity", {})


def project_shell(fx, stage):
    return {k: v for k, v in dp.bash_leg(fx, None, stage).items()}


def project_py(fx, lib):
    old = dp.LIB
    dp.LIB = lib
    try:
        return dp.python_leg([fx])[0]["exports"]
    finally:
        dp.LIB = old


def divergence(fx, stage, lib):
    return dp.diff(project_shell(fx, stage), project_py(fx, lib), "shell", "python", limit=50)


def write_fixture(base, name, docs):
    """docs: list of (tier, doc) -> Fixture on disk, vendor/host/user monoliths."""
    fx = dp.Fixture.__new__(dp.Fixture)
    d = Path(base) / name
    fx.dir = d
    fx.vendor, fx.vendor_d = d / "usr/share/mios/mios.toml", d / "usr/lib/mios/mios.d"
    fx.host, fx.host_d = d / "etc/mios/mios.toml", d / "etc/mios/mios.d"
    fx.config = d / "home/.config"
    fx.user, fx.user_d = fx.config / "mios/mios.toml", fx.config / "mios/mios.d"
    paths = {"vendor": fx.vendor, "host": fx.host, "user": fx.user}
    for p in paths.values():
        p.parent.mkdir(parents=True, exist_ok=True)
    for tier, doc in docs:
        paths[tier].write_text(dp.render(doc))
    return fx


def shrink(base, docs, stage, lib, rounds):
    """Greedy delta-debug: drop layers, sections, keys while a divergence persists."""
    n = [0]

    def bad(cand):
        n[0] += 1
        return bool(divergence(write_fixture(base, "shrink-%d" % n[0], cand), stage, lib))

    cur = [(t, json.loads(json.dumps(d))) for t, d in docs]
    for _ in range(rounds):
        changed = False
        for i in range(len(cur)):
            tier, doc = cur[i]
            for sec in list(doc):
                cand = cur[:i] + [(tier, {k: v for k, v in doc.items() if k != sec})] + cur[i + 1:]
                if bad(cand):
                    cur, changed = cand, True
                    break
                if isinstance(doc[sec], dict):
                    for key in list(doc[sec]):
                        body = {k: v for k, v in doc[sec].items() if k != key}
                        cand = cur[:i] + [(tier, dict(doc, **{sec: body}))] + cur[i + 1:]
                        if bad(cand):
                            cur, changed = cand, True
                            break
                    if changed:
                        break
            if changed:
                break
        if not changed:
            break
    return [(t, d) for t, d in cur if d]


def generate(rng):
    docs = []
    for tier in ("vendor", "host", "user"):
        if rng.random() < 0.9:
            doc = dp.random_layer(rng, tier)
            if rng.random() < 0.5:  # exercise the short-vs-long alias path
                doc["ai"] = dict(doc.get("ai", {}), vllm={"gpu_util": rng.random(), "v1_engine": rng.random() < .5,
                                                          "served_name": rng.choice(["", "m-%d" % rng.randrange(9)])})
            docs.append((tier, doc))
    return docs


class ResolverPropertyOracle(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.resolver = dp.native_resolver()
        if not cls.resolver:
            raise unittest.SkipTest("no mios-resolver binary")
        cls.base = tempfile.mkdtemp(prefix="mios-t1726-")
        cls.stage = os.path.join(cls.base, "bin")
        os.mkdir(cls.stage)
        os.symlink(cls.resolver, os.path.join(cls.stage, "mios-resolver"))

    @classmethod
    def tearDownClass(cls):
        shutil.rmtree(cls.base, ignore_errors=True)

    def test_knobs_are_in_the_ssot(self):
        self.assertGreaterEqual(KNOBS.get("cases", 0), 100, "[drift.resolver_parity].cases must be >= 100")
        self.assertIsInstance(KNOBS.get("seed"), int)
        self.assertGreater(KNOBS.get("shrink_rounds", 0), 0)

    def test_random_documents_project_identically(self):
        rng = random.Random(KNOBS.get("seed", 1726))
        failures = []
        for i in range(max(KNOBS.get("cases", 0), 100)):
            docs = generate(rng)
            d = divergence(write_fixture(self.base, "gen-%d" % i, docs), self.stage, dp.LIB)
            if d:
                mini = shrink(self.base, docs, self.stage, dp.LIB, KNOBS.get("shrink_rounds", 50))
                failures.append("case %d shrunk to %s\n%s" % (i, json.dumps(mini), "\n".join(d[:4])))
                if len(failures) >= 3:
                    break
        self.assertFalse(failures, "\n".join(failures))

    def test_planted_divergent_mapping_is_caught_and_shrunk(self):
        lib = Path(self.base) / "planted-lib"
        shutil.copytree(dp.LIB, lib, ignore=shutil.ignore_patterns("__pycache__"))
        src = (lib / "mios_toml.py").read_text()
        needle = 'aliases.append(f"MIOS_VLLM_{suffix}")'
        self.assertIn(needle, src)
        (lib / "mios_toml.py").write_text(src.replace(needle, 'aliases.append(f"MIOS_AI_VLLM_{suffix}")'))
        docs = [("vendor", {"alpha": {"k1": "a", "k2": "b"}, "units": {"k1": 1}}),
                ("user", {"ai": {"vllm": {"gpu_util": 0.5}}, "beta": {"k3": "z"}})]
        d = divergence(write_fixture(self.base, "planted", docs), self.stage, lib)
        self.assertTrue(any("VLLM_GPU_UTIL" in line for line in d), "planted divergence not reported: %r" % d)
        mini = shrink(self.base, docs, self.stage, lib, 50)
        self.assertEqual(mini, [("user", {"ai": {"vllm": {"gpu_util": 0.5}}})])

    def test_unplanted_copy_agrees_on_the_same_documents(self):
        docs = [("user", {"ai": {"vllm": {"gpu_util": 0.5}}, "alpha": {"k1": ""}}),
                ("vendor", {"alpha": {"k1": "v"}})]
        self.assertEqual(divergence(write_fixture(self.base, "clean", docs), self.stage, dp.LIB), [])


if __name__ == "__main__":
    unittest.main()
