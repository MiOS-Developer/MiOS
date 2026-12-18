#!/usr/bin/env python3
"""Task 3417: [pgvector.tuning] is measurement-gated and matches the deployed pg18 lane."""
import re, tomllib, unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
KEYS = ("maintenance_work_mem", "max_parallel_maintenance_workers", "max_wal_size",
        "hnsw_m", "hnsw_ef_construction")
NEED = ("date", "server_version", "pgvector_version", "rows", "build_peak_rss_mb",
        "recall_at_10", "p95_ms", "wal_bytes_per_build")


def check(cfg, image):
    t = cfg.get("pgvector", {}).get("tuning")
    if t is None:
        return ["no [pgvector.tuning]"]
    err = []
    m = re.search(r":pg(\d+)$", image)
    if not m or t.get("image_major") != int(m.group(1)):
        err.append("image_major does not match the pgvector image tag")
    if t.get("wal_level_floor") not in ("replica", "logical"):
        err.append("wal_level floor below replica")
    if any(t.get(k) for k in KEYS):
        meas = t.get("measured") or {}
        if any(k not in meas for k in NEED):
            err.append("tuned value without a complete measurement")
    return err


class T(unittest.TestCase):
    def setUp(self):
        self.cfg = tomllib.loads((ROOT / "usr/share/mios/mios.toml").read_text())
        self.image = self.cfg["image"]["sidecars"]["pgvector"]

    def test_shipped(self):
        self.assertEqual(check(self.cfg, self.image), [])

    def test_wal_minimal_rejected(self):
        self.cfg["pgvector"]["tuning"]["wal_level_floor"] = "minimal"
        self.assertIn("wal_level floor below replica", check(self.cfg, self.image))

    def test_unmeasured_value_rejected(self):
        self.cfg["pgvector"]["tuning"]["max_wal_size"] = "8GB"
        self.assertTrue(check(self.cfg, self.image))

    def test_pg16_image_rejected(self):
        self.assertTrue(check(self.cfg, "docker.io/pgvector/pgvector:pg16"))


if __name__ == "__main__":
    unittest.main()
