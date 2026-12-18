#!/usr/bin/env python3
"""Task 2269: the pushed state sheds the vendored k3s binary (66 MB), which the build fetches.

The build already downloads k3s when vendored/k3s/k3s is absent, verifies it against the upstream
sha256sum-amd64.txt and records it in the SBOM binaries.tsv; so the tracked bundle must not carry it,
and the size ceiling must follow the smaller tree. Run: python3 tests/test-task-2269-get-pushed-repo-state.py
"""
import io
import re
import subprocess
import tarfile
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
BIN_TAR = ROOT / "usr/share/mios/vendored/bin.tar"
K3S_SCRIPT = ROOT / "automation/36-ceph-k3s.sh"
SSOT = ROOT / "usr/share/mios/mios.toml"
FORBIDDEN = {"k3s/k3s"}            # members a fetch-at-build replaces
KEPT = {"k3s/sha256sum-amd64.txt", "k3s/k3s-selinux.tar.gz", "tmux-mcp/checksums.txt"}


def large_members(names_sizes, limit=20 * 1024 * 1024):
    return [n for n, s in names_sizes if s > limit]


def fetches_with_checksum(script_text):
    """True when the script downloads k3s, verifies it against the sums file and records it in the SBOM."""
    return all(re.search(p, script_text) for p in (
        r"releases/download/\$\{K3S_TAG\}/k3s\"", r"sha256sum -c", r"binaries\.tsv"))


def tracked_mib():
    out = subprocess.run(["git", "-C", str(ROOT), "ls-files", "-z"], capture_output=True, check=True).stdout
    total = 0
    for rel in out.decode().split("\0"):
        p = ROOT / rel
        if rel and p.is_file():
            total += p.stat().st_size
    return total / 1048576


class VendoredK3sIsFetched(unittest.TestCase):
    def test_bundle_has_no_k3s_binary_and_keeps_its_checksum_files(self):
        with tarfile.open(BIN_TAR) as t:
            names = {m.name for m in t.getmembers() if m.isfile()}
            sizes = [(m.name, m.size) for m in t.getmembers() if m.isfile()]
        self.assertFalse(names & FORBIDDEN, names & FORBIDDEN)
        self.assertEqual(large_members(sizes), [])
        self.assertTrue(KEPT <= names, KEPT - names)

    def test_build_fetches_and_checksums_k3s_when_not_vendored(self):
        self.assertTrue(fetches_with_checksum(K3S_SCRIPT.read_text()))

    def test_size_ceiling_follows_the_smaller_tree(self):
        m = re.search(r"^max_tracked_mb\s*=\s*(\d+)", SSOT.read_text(), re.M)
        self.assertIsNotNone(m)
        ceiling = int(m.group(1))
        self.assertLess(ceiling, 400)
        self.assertGreaterEqual(ceiling + 1, round(tracked_mib()) - 1 - 40)  # other lanes add files: loose lower bound

    # negative cases for the helpers
    def test_negative_a_bundle_still_holding_k3s_is_caught(self):
        buf = io.BytesIO()
        with tarfile.open(fileobj=buf, mode="w") as t:
            ti = tarfile.TarInfo("k3s/k3s"); ti.size = 3; t.addfile(ti, io.BytesIO(b"abc"))
        buf.seek(0)
        with tarfile.open(fileobj=buf) as t:
            names = {m.name for m in t.getmembers()}
        self.assertTrue(names & FORBIDDEN)
        self.assertEqual(large_members([("k3s/k3s", 66 * 1048576)]), ["k3s/k3s"])

    def test_negative_a_script_without_checksum_verification_is_caught(self):
        self.assertFalse(fetches_with_checksum("scurl -sfL releases/download/${K3S_TAG}/k3s\" -o k3s\n"))


if __name__ == "__main__":
    unittest.main()
