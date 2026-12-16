import os
from pathlib import Path
import runpy
import tempfile
import unittest
from unittest.mock import patch
mod = runpy.run_path(str(Path(__file__).resolve().parents[1]/"usr/libexec/mios/mios-build-journal"))

class Journal(unittest.TestCase):
    def test_redactions(self):
        r = mod["Redactor"]()
        for text in ("TOKEN=hidden", "Authorization: Bearer abc", "git https://user:secret@host",
                     "-----BEGIN PRIVATE KEY-----", "raw material", "-----END PRIVATE KEY-----"):
            self.assertEqual(list(r.render(text)),["[sensitive line redacted]"])
        self.assertEqual(list(r.render("\x1b[31mCompiling miosd\x1b[0m\nnext")),["Compiling miosd","next"])

    def test_backfill(self):
        with tempfile.TemporaryDirectory() as root, patch.dict(os.environ,XDG_STATE_HOME=root):
            data=[f"line {n}\n".encode() for n in range(2000)]
            mod["save"]("build",data)
            f=mod["directory"]()/"build.log"
            self.assertEqual(f.read_bytes(),b"".join(data))
            self.assertEqual(f.stat().st_mode&0o077,0)

if __name__=="__main__":
    unittest.main()
