#!/usr/bin/env python3
# AI-hint: Checks the ramoops kernel arguments and the unit that starts mios-pstore at boot; the tool itself is tested in its Rust module.
# AI-doc: usr/share/doc/mios/manual/ch45-diagnostic-tools-and-profilers.md
# AI-related: usr/lib/systemd/system/mios-pstore.service, src/mios-rs/mios-runtime/src/port/mios_pstore.rs
from __future__ import annotations

import os
import sys
import unittest

_HERE = os.path.dirname(os.path.abspath(__file__))
_ROOT = os.path.normpath(os.path.join(_HERE, ".."))
_RAMOOPS_KARGS = os.path.join(_ROOT, "usr", "lib", "bootc", "kargs.d", "40-mios-ramoops.toml")
_PSTORE_SERVICE = os.path.join(_ROOT, "usr", "lib", "systemd", "system", "mios-pstore.service")


class TestPstoreCrash(unittest.TestCase):
    def test_kargs_configuration(self):
        self.assertTrue(os.path.isfile(_RAMOOPS_KARGS), f"Missing {_RAMOOPS_KARGS}")
        with open(_RAMOOPS_KARGS, "r") as f:
            content = f.read()
        self.assertIn("ramoops.mem_address=0x1f0000000", content)
        self.assertIn("ramoops.mem_size=0x1000000", content)
        self.assertIn("ramoops.record_size=262144", content)
        self.assertIn("ramoops.console_size=262144", content)

    def test_systemd_service(self):
        self.assertTrue(os.path.isfile(_PSTORE_SERVICE), f"Missing {_PSTORE_SERVICE}")
        with open(_PSTORE_SERVICE, "r") as f:
            content = f.read()
        self.assertIn("ExecStart=/usr/libexec/mios/mios-pstore --extract --purge", content)
        self.assertIn("Description=MiOS Persistent Kernel Crash Buffer Extractor", content)


def main() -> int:
    suite = unittest.TestLoader().loadTestsFromTestCase(TestPstoreCrash)
    result = unittest.TextTestRunner(verbosity=2).run(suite)
    return 0 if result.wasSuccessful() else 1


if __name__ == "__main__":
    sys.exit(main())
