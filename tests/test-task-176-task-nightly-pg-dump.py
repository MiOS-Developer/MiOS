#!/usr/bin/env python3
"""task_3236: [pgvector] credential policy in the SSOT and the off-loopback refusal in userenv.sh."""
import re, subprocess, tomllib, unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
USERENV = (ROOT / "tools/lib/userenv.sh").read_text()
TOML = tomllib.loads((ROOT / "usr/share/mios/mios.toml").read_text())


def bind(**env):
    """Run the bind-address block of userenv.sh with the given environment."""
    m = re.search(r'case "\$\{MIOS_PGVECTOR_LISTEN_LOOPBACK.*?\n(?=_mios_legacy_get)', USERENV, re.S)
    assert m, "bind block missing from userenv.sh"
    r = subprocess.run(["bash", "-c", m.group(0) + 'echo "$MIOS_PG_BIND_ADDR"'],
                       env={"PATH": "/usr/bin:/bin", **env}, capture_output=True, text=True)
    return r.stdout.strip(), r.stderr


class T(unittest.TestCase):
    def test_ssot_keys(self):
        pg = TOML["pgvector"]
        self.assertIs(pg["listen_loopback"], True)
        self.assertIs(pg["offbox_require_password"], True)
        self.assertIn("", pg["default_passwords"])
        self.assertEqual(pg["backup_dir"], "/var/lib/mios/backups")
        self.assertGreaterEqual(pg["backup_keep"], 1)

    def test_default_is_loopback(self):
        self.assertEqual(bind()[0], "127.0.0.1")

    def test_offbox_refused_without_password(self):
        for pw in ("", "postgres", "mios"):
            out, err = bind(MIOS_PGVECTOR_LISTEN_LOOPBACK="false", MIOS_PGVECTOR_PASS=pw,
                            MIOS_PGVECTOR_DEFAULT_PASSWORDS=",mios,postgres")
            self.assertEqual(out, "127.0.0.1", pw)
            self.assertIn("refusing", err)

    def test_offbox_allowed_with_real_password(self):
        out, _ = bind(MIOS_PGVECTOR_LISTEN_LOOPBACK="false", MIOS_PGVECTOR_PASS="s3cret-Xy",
                      MIOS_PGVECTOR_DEFAULT_PASSWORDS=",mios,postgres")
        self.assertEqual(out, "0.0.0.0")

    def test_waiver(self):
        out, _ = bind(MIOS_PGVECTOR_LISTEN_LOOPBACK="false", MIOS_PGVECTOR_OFFBOX_REQUIRE_PASSWORD="false")
        self.assertEqual(out, "0.0.0.0")


if __name__ == "__main__":
    unittest.main()
