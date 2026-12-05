#!/usr/bin/env python3
# AI-hint: Tests for the MiOS-Field toolkit (mios.toml [field.toolkit]): every tool names its publisher, pinned version, checksum, licence, place and menu text; the drive plan fits the owner's stick; `field-image.sh toolkit` fetches, checks and lays out the tools, and refuses wrong checksums, tools larger than declared, a toolkit over budget and a drive that is too small.
# AI-related: installation/field-image.sh, usr/share/mios/mios.toml, tests/test-usb-format.py
"""MiOS-Field toolkit: the SSOT list and the `toolkit` stage of installation/field-image.sh."""

from __future__ import annotations

import hashlib
import os
import shutil
import subprocess
import sys
import tempfile
import tomllib
import unittest
import zipfile

_ROOT = os.path.normpath(os.path.join(os.path.dirname(os.path.abspath(__file__)), ".."))
FIELD_IMAGE = os.path.join(_ROOT, "installation", "field-image.sh")
with open(os.path.join(_ROOT, "usr", "share", "mios", "mios.toml"), "rb") as _fh:
    SSOT = tomllib.load(_fh)
FIELD = SSOT["field"]
KIT = FIELD["toolkit"]
FETCHED = ("nsis", "zip", "copy")


class TestToolkitSsot(unittest.TestCase):
    """The list in mios.toml [field.toolkit]."""

    def test_every_tool_says_where_it_comes_from_and_where_it_goes(self):
        for name, tool in KIT["tools"].items():
            with self.subTest(name):
                for key in ("name", "category", "platform", "publisher", "source", "version", "licence", "path", "menu", "unpack"):
                    self.assertTrue(str(tool.get(key, "")).strip(), f"[field.toolkit.tools.{name}] has no {key}")
                self.assertIn(tool["platform"], ("windows", "linux", "boot"))
                self.assertIn(tool["unpack"], FETCHED + ("in_image",))
                if tool["unpack"] in FETCHED:
                    self.assertTrue(tool["url"].startswith("https://"), tool["url"])
                    self.assertRegex(tool["sha256"], r"^[0-9a-f]{64}$")
                    self.assertTrue(tool["sha256_from"].strip())
                    self.assertGreater(tool["size_mb"], 0)
                else:
                    self.assertIn(tool["in_image"], FIELD["image"]["files"])
                    self.assertTrue(tool["package"].strip())
                    self.assertTrue(FIELD["image"]["files"][tool["in_image"]]["packages"].strip())
                if tool["unpack"] == "zip":
                    self.assertTrue(tool["check"].strip())
                if tool["platform"] == "boot":
                    self.assertEqual(tool["unpack"], "copy", "a start entry is a file Ventoy starts")

    def test_the_spec_categories_all_have_a_tool(self):
        used = {t["category"] for t in KIT["tools"].values()}
        self.assertEqual(used, set(KIT["categories"]), "a category without a tool, or a tool without a category")

    def test_the_old_drives_programs_are_kept(self):
        names = {t["name"] for t in KIT["tools"].values()}
        for wanted in ("PortableApps.com Platform", "7-Zip", "Notepad++", "Everything", "CrystalDiskInfo", "CrystalDiskMark"):
            self.assertIn(wanted, names)
        self.assertTrue(any(t["publisher"] == "Microsoft Sysinternals" for t in KIT["tools"].values()))

    def test_nothing_comes_from_a_repackaged_archive(self):
        for name, tool in KIT["tools"].items():
            with self.subTest(name):
                self.assertNotIn("medicat", tool.get("url", "").lower())
                self.assertNotIn("tcbl.dev", tool.get("url", "").lower())
        self.assertIn("medicat_archive", KIT["left_out"])

    def test_what_is_left_out_says_why(self):
        self.assertTrue(KIT["left_out"])
        for name, entry in KIT["left_out"].items():
            with self.subTest(name):
                self.assertTrue(entry["name"].strip())
                self.assertTrue(entry["reason"].strip())
        if not KIT["winpe"]["built"]:
            self.assertTrue(KIT["winpe"]["reason"].strip())

    def test_the_toolkit_fits_its_budget(self):
        total = sum(t.get("size_mb", 0) for t in KIT["tools"].values())
        self.assertLessEqual(total, KIT["budget_mb"])

    def test_the_drive_is_the_owners_stick_and_everything_fits(self):
        image = FIELD["image"]
        self.assertEqual(image["size_mb"], 14800, "the owner's 14.5 GB stick")
        volume = image["size_mb"] - image["repo_mb"] - 32 - 1  # Ventoy's 32 MB partition, 1 MB before the first
        files = sum(f["size_mb"] for f in image["files"].values())
        self.assertLessEqual(files + KIT["budget_mb"] + KIT["reserve_mb"] + 1, volume)


def _sha(path):
    with open(path, "rb") as fh:
        return hashlib.sha256(fh.read()).hexdigest()


@unittest.skipUnless(all(shutil.which(c) for c in ("curl", "unzip", "sha256sum", "find", "awk")), "tools missing")
class TestToolkitStage(unittest.TestCase):
    """installation/field-image.sh toolkit, against a publisher made here (no network)."""

    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.tmp = tmp.name
        os.makedirs(self.path("site"))
        os.makedirs(self.path("home"))
        # The tools a publisher offers: a zip with a folder and debugging files, a plain zip, an ISO.
        with zipfile.ZipFile(self.path("site", "scan.zip"), "w") as z:
            z.writestr("scan-1.0/scan.exe", b"x" * 100_000)
            z.writestr("scan-1.0/scan.pdb", b"x" * 900_000)
            z.writestr("scan-1.0/manual/index.html", b"x")
        with zipfile.ZipFile(self.path("site", "util.zip"), "w") as z:
            z.writestr("util.exe", b"u" * 1000)
            z.writestr("Eula.txt", b"terms")
        with open(self.path("site", "rescue.iso"), "wb") as fh:
            fh.write(b"\0" * 300_000)
        with open(self.path("site", "start.iso"), "wb") as fh:
            fh.write(b"\1" * 1000)
        self.sizes = {"scan": 1, "util": 1, "rescue": 1}
        self.budget, self.reserve, self.drive_mb = 10, 5, 2200
        self.scan_sha = _sha(self.path("site", "scan.zip"))

    def path(self, *parts):
        return os.path.join(self.tmp, *parts)

    def url(self, name):
        return "file://" + self.path("site", name)

    def ssot(self):
        """A mios.toml with one start entry and three tools, as the checkout this script runs from."""
        tools = {
            "scan": dict(category="malware", platform="windows", url=self.url("scan.zip"), sha256=self.scan_sha,
                         path="Programs/Scan", zip_root="scan-1.0", exclude="*.pdb manual/*", check="scan.exe", unpack="zip",
                         menu="Scan: viruses"),
            "util": dict(category="repair", platform="windows", url=self.url("util.zip"), sha256=_sha(self.path("site", "util.zip")),
                         path="Programs/Util", check="util.exe", unpack="zip", menu="Util: repairs"),
            "rescue": dict(category="backup", platform="boot", url=self.url("rescue.iso"), sha256=_sha(self.path("site", "rescue.iso")),
                           path="Live_Operating_Systems/Rescue/Rescue.iso", unpack="copy", menu="Rescue (disk images)"),
        }
        text = [f"""[image]
branch = "main"
[field.memtest]
version = "0.0"
[field.repo_partition]
label = "MiOS-Repo"
[field.image]
size_mb = {self.drive_mb}
repo_mb = 2048
label = "MiOS-Field"
[field.image.files.start]
path = "Live_Operating_Systems/Start.iso"
url = "{self.url('start.iso')}"
sha256 = "{_sha(self.path('site', 'start.iso'))}"
size_mb = 1
title = "Start"
[field.toolkit]
budget_mb = {self.budget}
reserve_mb = {self.reserve}
readme = "Toolkit.txt"
title = "Test toolkit"
[field.toolkit.categories]
repair = "Repair"
backup = "Backups"
malware = "Malware scan"
"""]
        for name, tool in tools.items():
            text.append(f"[field.toolkit.tools.{name}]")
            tool = dict(name=name.title(), publisher="P", source="https://example.org", version="1.0",
                        sha256_from="publisher", licence=f"Licence-{name}", size_mb=self.sizes[name], **tool)
            text += [f'{k} = {v}' if isinstance(v, int) else f'{k} = "{v}"' for k, v in tool.items()]
        text.append('[field.toolkit.left_out.big]\nname = "Big Suite"\nreason = "too big for the stick"')
        text.append('[field.toolkit.winpe]\nbuilt = false\nreason = "needs Windows"')
        os.makedirs(self.path("mios", "usr", "share", "mios"), exist_ok=True)
        with open(self.path("mios", "usr", "share", "mios", "mios.toml"), "w", encoding="utf-8") as fh:
            fh.write("\n".join(text) + "\n")

    def run_toolkit(self, check=True):
        self.ssot()
        env = dict(os.environ, HOME=self.path("home"), MIOS_ROOT=self.path("mios"), MIOS_FIELD_CACHE=self.path("cache"),
                   MIOS_NO_COLOR="1")
        r = subprocess.run(["bash", FIELD_IMAGE, "toolkit", self.path("stage")], capture_output=True, text=True, env=env, check=False)
        if check:
            self.assertEqual(r.returncode, 0, r.stdout + r.stderr)
        return r

    def test_the_tools_are_laid_out_as_on_the_drive(self):
        r = self.run_toolkit()
        stage = self.path("stage")
        self.assertTrue(os.path.isfile(os.path.join(stage, "Programs", "Scan", "scan.exe")))
        self.assertFalse(os.path.exists(os.path.join(stage, "Programs", "Scan", "scan.pdb")), "excluded files were copied")
        self.assertFalse(os.path.exists(os.path.join(stage, "Programs", "Scan", "manual")))
        self.assertTrue(os.path.isfile(os.path.join(stage, "Programs", "Util", "util.exe")))
        with open(os.path.join(stage, "Live_Operating_Systems", "Rescue", "Rescue.iso"), "rb") as a, \
                open(self.path("site", "rescue.iso"), "rb") as b:
            self.assertEqual(a.read(), b.read())
        # Ventoy lists every image on the drive: it skips the folders without a start entry.
        self.assertTrue(os.path.exists(os.path.join(stage, "Programs", ".ventoyignore")))
        self.assertFalse(os.path.exists(os.path.join(stage, "Live_Operating_Systems", ".ventoyignore")))
        with open(os.path.join(stage, "Toolkit.txt"), encoding="utf-8") as fh:
            readme = fh.read()
        for text in ("Test toolkit", "Malware scan", "Scan: viruses", "Licence-scan", "Programs/Scan",
                     "Rescue (disk images)", "Big Suite: too big for the stick", "Windows PE: needs Windows"):
            self.assertIn(text, readme)
        self.assertLess(readme.index("Repair"), readme.index("Backups"), "categories keep their order")
        self.assertIn("together", r.stderr)

    def test_a_wrong_checksum_is_refused(self):
        self.scan_sha = "0" * 64
        r = self.run_toolkit(check=False)
        self.assertNotEqual(r.returncode, 0)
        self.assertIn("wrong checksum", r.stderr)
        self.assertFalse(os.path.exists(self.path("cache", "toolkit", "scan", "scan.zip")), "a file with a wrong checksum was kept")

    def test_a_tool_that_grew_is_noticed(self):
        self.sizes["rescue"] = 0
        r = self.run_toolkit(check=False)
        self.assertNotEqual(r.returncode, 0)
        self.assertIn("more than [field.toolkit.tools.rescue].size_mb = 0", r.stderr)

    def test_a_toolkit_over_its_budget_is_refused(self):
        self.budget = 0  # the stage takes whole clusters, so at least 1 MB
        r = self.run_toolkit(check=False)
        self.assertNotEqual(r.returncode, 0)
        self.assertIn("more than [field.toolkit].budget_mb = 0", r.stderr)

    def test_a_drive_that_is_too_small_is_refused(self):
        self.drive_mb = 2048 + 32 + 1 + 6  # the toolkit and the reserve need more
        r = self.run_toolkit(check=False)
        self.assertNotEqual(r.returncode, 0)
        self.assertIn("the drive needs", r.stderr)

    @unittest.skipUnless(shutil.which("7z") and shutil.which("xorriso"), "7z or xorriso missing")
    def test_a_tool_inside_a_start_entry_is_checked_in_its_package_list(self):
        os.makedirs(self.path("iso", "sysresccd"))
        with open(self.path("iso", "sysresccd", "pkglist.txt"), "w", encoding="utf-8") as fh:
            fh.write("chntpw 140201-5\nethtool 1:7.2-1\n")
        subprocess.run(["xorriso", "-as", "mkisofs", "-quiet", "-o", self.path("site", "start.iso"), self.path("iso")], check=True)
        for version, ok in (("7.2", True), ("7.3", False)):
            with self.subTest(version):
                shutil.rmtree(self.path("stage"), ignore_errors=True)
                shutil.rmtree(self.path("cache"), ignore_errors=True)
                self.ssot()
                with open(self.path("mios", "usr", "share", "mios", "mios.toml"), "a", encoding="utf-8") as fh:
                    fh.write('[field.image.files.start]\npackages = "sysresccd/pkglist.txt"\n'
                             f'[field.toolkit.tools.eth]\nname = "ethtool"\ncategory = "repair"\nplatform = "linux"\n'
                             f'version = "{version}"\nlicence = "GPL"\nin_image = "start"\npackage = "ethtool"\n'
                             'path = "Live_Operating_Systems/Start.iso"\nmenu = "ethtool"\nunpack = "in_image"\n')
                env = dict(os.environ, HOME=self.path("home"), MIOS_ROOT=self.path("mios"), MIOS_FIELD_CACHE=self.path("cache"),
                           MIOS_NO_COLOR="1")
                r = subprocess.run(["bash", FIELD_IMAGE, "toolkit", self.path("stage")], capture_output=True, text=True, env=env, check=False)
                self.assertEqual(r.returncode == 0, ok, r.stderr)
                if not ok:
                    self.assertIn("holds version 7.2", r.stderr)


def main() -> int:
    suite = unittest.TestLoader().loadTestsFromModule(sys.modules[__name__])
    result = unittest.TextTestRunner(verbosity=2).run(suite)
    return 0 if result.wasSuccessful() else 1


if __name__ == "__main__":
    sys.exit(main())
