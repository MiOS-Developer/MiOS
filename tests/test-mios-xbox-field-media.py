#!/usr/bin/env python3
# AI-hint: Tests for MiOS-Xbox on the field drive: Microsoft's catalog check of the Windows download, the ESD image layout, install.cmd (nothing erased before the typed confirmation, cancel turns the machine off, the install media cannot be chosen), the two answer files (no disk configuration in the media's, local accounts only in the system's), the published-default credential rule, and `installation/field-image.sh xbox` end to end against a made-up Microsoft catalog and ESD (no network, no VM, fixture credentials only).
# AI-related: usr/libexec/mios/win/xbox/field_media.py, installation/field-image.sh, usr/libexec/mios/win/xbox/render_spec.py, usr/share/mios/mios.toml, tests/_mios_xbox_fixtures.py
"""MiOS-Xbox field media tests."""

from __future__ import annotations

import hashlib
import json
import os
import re
import shutil
import subprocess
import sys
import tempfile
import tomllib
import unittest
import xml.etree.ElementTree as ET

HERE = os.path.dirname(os.path.abspath(__file__))
ROOT = os.path.normpath(os.path.join(HERE, ".."))
VENDOR = os.path.join(ROOT, "usr", "share", "mios", "mios.toml")
IDENTITY = os.path.join(HERE, "fixtures", "mios-xbox", "fixture-identity.toml")
FIELD_IMAGE = os.path.join(ROOT, "installation", "field-image.sh")
sys.path.insert(0, HERE)
import _mios_xbox_fixtures as F  # noqa: E402

FM = F.load_module("field_media", os.path.join(F.XBOX_DIR, "field_media.py"))
RS = sys.modules["render_spec"]
NS = {"u": "urn:schemas-microsoft-com:unattend"}
FIX_PW = "Fixture-Only-Pw-7x!"
ESD_URL = "http://dl.delivery.mp.microsoft.com/filestreamingservice/files/x/windows_en-us.esd"
ESD_SHA = "ab" * 32

WIM_INFO = """WIM Information:
----------------
Path:           windows.esd
Image Count:    5
Compression:    LZMS
Boot Index:     3

Available Images:
-----------------
Index:                  1
Name:                   Windows Setup Media

Index:                  2
Name:                   Microsoft Windows PE (amd64)
Edition ID:             WindowsPE

Index:                  3
Name:                   Microsoft Windows Setup (amd64)
Edition ID:             WindowsPE

Index:                  4
Name:                   Windows 11 Home
Edition ID:             Core

Index:                  5
Name:                   Windows 11 Pro
Edition ID:             Professional
"""


def env_layers(user_toml: str) -> dict:
    return {"MIOS_VENDOR_TOML": VENDOR, "MIOS_VENDOR_TOML_D": "/nonexistent/vendor.d", "MIOS_HOST_TOML": "/nonexistent/host.toml",
            "MIOS_HOST_TOML_D": "/nonexistent/host.d", "MIOS_USER_TOML": user_toml, "MIOS_USER_TOML_D": "/nonexistent/user.d"}


class Layered:
    """field_media.merged() / layers() against this tree's mios.toml and the fixture identity."""

    def __init__(self, user_toml: str = IDENTITY):
        self.env = env_layers(user_toml)

    def __enter__(self):
        self.saved = {k: os.environ.get(k) for k in self.env}
        os.environ.update(self.env)
        return FM.merged()

    def __exit__(self, *a):
        for k, v in self.saved.items():
            if v is None:
                os.environ.pop(k, None)
            else:
                os.environ[k] = v


def catalog_xml(entries) -> str:
    files = "".join(
        "<File id=\"\">" + "".join(f"<{k}>{v}</{k}>" for k, v in e.items()) + "</File>" for e in entries)
    return f"<MCT><Catalogs><Catalog version=\"2.0\"><PublishedMedia><Files>{files}</Files></PublishedMedia></Catalog></Catalogs></MCT>"


def entry(**kw):
    e = {"FileName": "windows_en-us.esd", "LanguageCode": "en-us", "Edition": "Professional", "Architecture": "x64",
         "Size": "1", "Sha256": ESD_SHA, "FilePath": ESD_URL}
    e.update(kw)
    return e


def settings(**fx):
    base = {"catalog_url": "x", "catalog_sha256": "x", "esd_url": ESD_URL, "esd_sha256": ESD_SHA}
    base.update(fx)
    return {"field": {"xbox": base}, "locale": {"language": "en_US.UTF-8"},
            "windows": {"xbox": {"source": {"edition": "professional", "arch": "amd64", "language_ref": "locale.language"}}}}


class TestCatalog(unittest.TestCase):
    """The Windows download is the one Microsoft's catalog lists, with Microsoft's sha256."""

    def check(self, entries, m=None):
        with tempfile.NamedTemporaryFile("w", suffix=".xml", delete=False) as fh:
            fh.write(catalog_xml(entries))
        self.addCleanup(os.unlink, fh.name)
        return FM.check_catalog(fh.name, m or settings())

    def test_the_catalog_entry_is_found(self):
        hit = self.check([entry(Edition="Core"), entry()])
        self.assertEqual(hit["Edition"], "Professional")

    def test_refusals(self):
        cases = (([entry(Sha256="cd" * 32), entry(Edition="Core", Sha256="cd" * 32)], "sha256"),
                 ([entry(FilePath="http://other/x.esd")], "not in Microsoft's catalog"),
                 ([entry(LanguageCode="de-de")], "en-us"),
                 ([entry(Edition="Core")], "edition"),
                 ([entry(Architecture="arm64")], "x64"))
        for entries, words in cases:
            with self.subTest(words):
                with self.assertRaises(FM.MediaError) as cm:
                    self.check(entries)
                self.assertIn(words, str(cm.exception))

    def test_the_settings_name_microsofts_own_catalog(self):
        with open(VENDOR, "rb") as fh:
            fx = tomllib.load(fh)["field"]["xbox"]
        self.assertTrue(fx["catalog_url"].startswith("https://download.microsoft.com/"))
        self.assertTrue(fx["esd_url"].startswith("http://dl.delivery.mp.microsoft.com/"))
        for k in ("catalog_sha256", "esd_sha256"):
            self.assertRegex(fx[k], r"^[0-9a-f]{64}$")


class TestLayout(unittest.TestCase):
    def test_images_of_microsofts_esd(self):
        self.assertEqual(FM.image_layout(WIM_INFO, "professional"), (1, 2, 3, 5))

    def test_refusals(self):
        with self.assertRaises(FM.MediaError):
            FM.image_layout(WIM_INFO, "education")
        with self.assertRaises(FM.MediaError):
            FM.image_layout(WIM_INFO.replace("Boot Index:     3", "Boot Index:     5"), "professional")


class TestInstallCmd(unittest.TestCase):
    """install.cmd erases only the disk a person picks and confirms by typing; anything else erases nothing."""

    @classmethod
    def setUpClass(cls):
        with Layered() as m:
            cls.m = m
        cls.cmd = FM.render_install_cmd(cls.m).decode("ascii")
        cls.lines = [ln.strip() for ln in cls.cmd.split("\r\n")]

    def at(self, text: str) -> int:
        hits = [i for i, ln in enumerate(self.lines) if text in ln]
        self.assertEqual(len(hits), 1, f"{text!r} occurs {len(hits)} times")
        return hits[0]

    def test_crlf_ascii_and_no_placeholder(self):
        self.assertNotIn("@@", self.cmd)
        self.assertNotIn("\n", self.cmd.replace("\r\n", ""))

    def test_nothing_is_erased_before_the_typed_confirmation(self):
        confirm = self.at('if /i not "!ANSWER!"=="%WORD% !CHOICE!" goto cancel')
        word = self.m["field"]["xbox"]["confirm_word"]
        self.assertIn(f'set "WORD={word}"', self.lines)
        for danger in ("echo clean", 'diskpart /s "%T%\\part.txt"', "dism /Apply-Image", "bcdboot "):
            self.assertGreater(self.at(danger), confirm, danger)
        # every other diskpart run only reads: list disk, select + detail disk
        reads = [ln for ln in self.lines if ln.startswith("diskpart /s")]
        self.assertEqual(sorted(reads), sorted(['diskpart /s "%T%\\list.txt" >"%T%\\disks.txt"',
                                                'diskpart /s "%T%\\detail.txt" >"%T%\\d%N%.txt"',
                                                'diskpart /s "%T%\\part.txt" || goto failed']))
        self.assertEqual(self.at("echo select disk !CHOICE!") + 1, self.at("echo clean"))

    def test_empty_answer_and_cancel_turn_the_machine_off(self):
        self.assertEqual(self.lines[self.at('set /p "CHOICE=') + 1], "if not defined CHOICE goto cancel")
        cancel = self.at(":cancel")
        block = self.lines[cancel:self.at(":failed")]
        self.assertIn("wpeutil shutdown", block)
        self.assertFalse([ln for ln in block if "diskpart" in ln or "dism" in ln])
        # the script never returns to Windows Setup (which would go on by itself)
        self.assertEqual(self.lines[self.at(":halt"):self.at(":halt") + 3], [":halt", "pause >nul", "goto halt"])

    def test_the_install_media_cannot_be_chosen(self):
        for k in (("field", "image", "label"), ("field", "image", "ventoy_efi_label"), ("field", "repo_partition", "label"),
                  ("windows", "xbox", "build", "iso_label")):
            lb = self.m
            for p in k:
                lb = lb[p]
            self.assertIn(f'if "!L:~2,7!"=="Volume " if not "!L: {lb} =!"=="!L!" set "MINE=1"', self.lines)
        # the disk that holds this script's own volume (diskpart's Ltr column)
        self.assertIn('if "!L:~2,7!"=="Volume " if /i "!L:~15,1!"=="%MEDIA:~0,1%" set "MINE=1"', self.lines)
        blocked = self.at('for %%n in (!BLOCKED!) do if "%%n"=="!CHOICE!" (')
        self.assertLess(blocked, self.at('if /i not "!ANSWER!"'))

    def test_uses_only_programs_windows_setup_has(self):
        # Windows Setup's WinPE (boot.wim image 2) has find.exe but no findstr.exe: a listing through
        # findstr finds no disk, and the script cancels (seen in the VM test of 5 December 2026)
        self.assertNotIn("findstr", self.cmd.lower())
        self.assertIn('for /f "tokens=2,3,4,5" %%a in (\'type "%T%\\disks.txt" ^| find "  Disk "\') do (', self.lines)

    def test_shows_model_size_and_volumes(self):
        self.assertIn('echo   Disk %N%   !SIZE_%N%!   !MODEL!', self.lines)
        self.assertIn("echo          !L:~2!", self.lines)

    def test_unsafe_text_is_refused(self):
        m = json.loads(json.dumps(self.m))
        m["field"]["xbox"]["text"]["warn"] = "erase & go"
        with self.assertRaises(FM.MediaError) as cm:
            FM.render_install_cmd(m)
        self.assertIn("[field.xbox.text].warn", str(cm.exception))
        m = json.loads(json.dumps(self.m))
        m["field"]["xbox"]["windows_letter"] = "X"
        with self.assertRaises(FM.MediaError):
            FM.render_install_cmd(m)


class TestAnswerFiles(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        with Layered() as m:
            cls.doc = RS.render(m, FM.layers())
        auto, system = FM.render_answer_files(cls.doc, "MiOS-Xbox")
        cls.auto, cls.system = ET.fromstring(auto), ET.fromstring(system)
        cls.auto_text, cls.system_text = auto.decode(), system.decode()

    def test_media_answer_file_erases_nothing_by_itself(self):
        self.assertEqual([s.get("pass") for s in self.auto], ["windowsPE"])
        for tag in ("DiskConfiguration", "WillWipeDisk", "InstallTo", "ImageInstall", "Password", "AutoLogon"):
            self.assertIsNone(self.auto.find(f".//u:{tag}", NS), tag)
        path = self.auto.find(".//u:RunSynchronousCommand/u:Path", NS).text
        self.assertIn(r"%i:\MiOS-Xbox\install.cmd", path)
        self.assertIn('start "MiOS-Xbox" /wait', path)
        self.assertNotIn(FIX_PW, self.auto_text)

    def test_installed_system_local_accounts_only(self):
        self.assertEqual([s.get("pass") for s in self.system], ["specialize", "oobeSystem"])
        names = [e.text for e in self.system.findall(".//u:LocalAccount/u:Name", NS)]
        self.assertEqual(names[0], "mios-fixture")
        self.assertIn(FIX_PW, [e.text for e in self.system.findall(".//u:LocalAccount/u:Password/u:Value", NS)])
        self.assertEqual(self.system.find(".//u:OOBE/u:HideOnlineAccountScreens", NS).text, "true")
        self.assertNotRegex(self.system_text, r"MicrosoftAccount|<ProductKey>")
        self.assertEqual(self.system.find(".//u:GamingHomeApp", NS).text, self.doc["spec"]["xbox"]["home_app"])

    def test_registry_leaves_out_what_the_media_does_not_install(self):
        def owners(reg: bytes):
            return reg.decode("utf-16")
        full, part = owners(FM.answer.render_registry(self.doc)), owners(FM.render_registry(self.doc, ["settings.ssh"]))
        self.assertIn("sshd", full)
        self.assertNotIn("sshd", part)
        self.assertIn("HKEY_LOCAL_MACHINE\\MiOS_DEFU\\", part)


class TestPublishedDefault(unittest.TestCase):
    """Owner decision 2026-12-04: the field drive may use the published default as the one login password."""

    def test_refused_unless_asked(self):
        m = {"identity": {"default_password": "mios"}}
        with self.assertRaises(RS.SpecError):
            RS.resolve_ref(m, "users.desktop.password_ref", "identity.default_password", credential=True)
        self.assertEqual(RS.resolve_ref(m, "users.desktop.password_ref", "identity.default_password", credential=True,
                                        published_default_ok=True), "mios")


TOOLS = ("wimlib-imagex", "xorriso", "curl", "jq", "sfdisk", "mcopy")


@unittest.skipUnless(all(shutil.which(t, path=os.environ["PATH"] + ":/usr/sbin") for t in TOOLS), "wimlib-imagex/xorriso missing")
class TestFieldImageXbox(unittest.TestCase):
    """`field-image.sh xbox` against a made-up Microsoft catalog and ESD (file:// addresses)."""

    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.tmp = tmp.name

    def p(self, *parts):
        return os.path.join(self.tmp, *parts)

    def put(self, data, *parts):
        os.makedirs(os.path.dirname(self.p(*parts)), exist_ok=True)
        with open(self.p(*parts), "wb" if isinstance(data, bytes) else "w") as fh:
            fh.write(data)

    def run_cmd(self, *cmd, check=True, env=None):
        r = subprocess.run(cmd, capture_output=True, text=True, env=env, check=False)
        if check:
            self.assertEqual(r.returncode, 0, r.stdout + r.stderr)
        return r

    def sha(self, *parts):
        with open(self.p(*parts), "rb") as fh:
            return hashlib.sha256(fh.read()).hexdigest()

    def make_esd(self):
        """Microsoft's layout: setup media, WinPE, Windows Setup (boot image), two editions."""
        self.put(b"\0" * 2048, "media", "boot", "etfsboot.com")
        self.put(b"\0" * 4096, "media", "efi", "microsoft", "boot", "efisys.bin")
        self.put(b"setup", "media", "setup.exe")
        self.put(b"old", "media", "autounattend.xml")
        self.put(b"pe", "pe", "Windows", "System32", "winpe.txt")
        self.put(b"home", "home", "Windows", "edition.txt")
        self.put(b"pro", "pro", "Windows", "edition.txt")
        esd = self.p("site", "windows.esd")
        os.makedirs(os.path.dirname(esd))
        self.run_cmd("wimlib-imagex", "capture", self.p("media"), esd, "Windows Setup Media", "--compress=LZMS", "--solid")
        for d, name, ed in (("pe", "Microsoft Windows PE (amd64)", "WindowsPE"), ("pe", "Microsoft Windows Setup (amd64)", "WindowsPE"),
                            ("home", "Windows 11 Home", "Core"), ("pro", "Windows 11 Pro", "Professional")):
            self.run_cmd("wimlib-imagex", "append", self.p(d), esd, name)
            n = str(int(re.search(r"Image Count:\s+(\d+)", self.run_cmd("wimlib-imagex", "info", esd).stdout).group(1)))
            self.run_cmd("wimlib-imagex", "info", esd, n, "--image-property", f"WINDOWS/EDITIONID={ed}",
                         "--image-property", "WINDOWS/VERSION/BUILD=26200", "--image-property", "WINDOWS/VERSION/SPBUILD=1")
        self.run_cmd("wimlib-imagex", "info", esd, "3", "--boot")
        return esd

    def prepare(self, catalog_sha=None):
        esd = self.make_esd()
        esd_url = "file://" + esd
        self.put(catalog_xml([entry(FilePath=esd_url, Sha256=catalog_sha or self.sha("site", "windows.esd"))]), "site", "products.xml")
        with Layered() as m:
            doc = RS.render(m, FM.layers())
        cursor = F.cursor_archive_inputs(self.p("c"), doc)["cursor_archive"]
        with open(VENDOR, "rb") as fh:
            pin = tomllib.load(fh)["build"]["pins"]["bibata"]["assets"]["windows"]
        cache = self.p("cache")
        with open(cursor["path"], "rb") as fh:
            self.put(fh.read(), "cache", "xbox", pin["name"])
        with open(IDENTITY, encoding="utf-8") as fh:
            user = fh.read()
        user += f'''
[field.xbox]
catalog_url = "file://{self.p('site', 'products.xml')}"
catalog_sha256 = "{self.sha('site', 'products.xml')}"
esd_url = "{esd_url}"
esd_sha256 = "{self.sha('site', 'windows.esd')}"
threads = 1

[build.pins.bibata.assets.windows]
sha256 = "{cursor['sha256']}"
'''
        self.put(user, "home", ".config", "mios", "mios.toml")
        env = dict(os.environ, HOME=self.p("home"), MIOS_FIELD_CACHE=cache, MIOS_NO_COLOR="1",
                   MIOS_HOST_TOML="/nonexistent/host.toml", MIOS_HOST_TOML_D="/nonexistent/host.d",
                   MIOS_VENDOR_TOML_D="/nonexistent/vendor.d")
        env.pop("XDG_CONFIG_HOME", None)
        env.pop("MIOS_USER_TOML", None)
        env.pop("MIOS_VENDOR_TOML", None)
        return env

    def extract(self, iso, path):
        out = self.p("x", path.strip("/"))
        os.makedirs(os.path.dirname(out), exist_ok=True)
        self.run_cmd("xorriso", "-osirrox", "on", "-indev", iso, "-extract", path, out)
        return out

    def test_iso_from_microsofts_files_with_the_mios_part(self):
        env = self.prepare()
        iso = self.p("MiOS-Xbox.iso")
        self.run_cmd("bash", FIELD_IMAGE, "xbox", iso, env=env)
        listing = self.run_cmd("xorriso", "-indev", iso, "-find", "/", "-type", "f").stdout
        for f in ("/autounattend.xml", "/setup.exe", "/sources/boot.wim", "/sources/install.esd",
                  "/MiOS-Xbox/install.cmd", "/MiOS-Xbox/unattend.xml", "/MiOS-Xbox/registry.reg", "/MiOS-Xbox/manifest.json"):
            self.assertIn(f"'{f}'", listing)
        auto = ET.parse(self.extract(iso, "/autounattend.xml")).getroot()
        self.assertIsNone(auto.find(".//u:DiskConfiguration", NS))
        info = self.run_cmd("wimlib-imagex", "info", self.extract(iso, "/sources/install.esd")).stdout
        self.assertRegex(info, r"Image Count:\s+1\b")
        self.assertRegex(info, r"Edition ID:\s+Professional")
        boot = self.run_cmd("wimlib-imagex", "info", self.extract(iso, "/sources/boot.wim")).stdout
        self.assertRegex(boot, r"Image Count:\s+2\b")
        self.assertRegex(boot, r"Boot Index:\s+2\b")
        with open(self.extract(iso, "/MiOS-Xbox/manifest.json"), encoding="utf-8") as fh:
            man = json.load(fh)
        self.assertEqual(man["windows"]["esd_sha256"], self.sha("site", "windows.esd"))
        self.assertEqual(man["windows"]["build"], "26200.1")
        boot_rec = self.run_cmd("xorriso", "-indev", iso, "-report_el_torito", "plain").stdout
        self.assertIn("/boot/etfsboot.com", boot_rec)
        self.assertIn("/efi/microsoft/boot/efisys.bin", boot_rec)

    def test_a_download_microsoft_does_not_list_is_refused(self):
        env = self.prepare(catalog_sha="cd" * 32)
        r = self.run_cmd("bash", FIELD_IMAGE, "xbox", self.p("MiOS-Xbox.iso"), check=False, env=env)
        self.assertNotEqual(r.returncode, 0)
        self.assertIn("not the sha256 Microsoft's catalog gives", r.stderr)
        self.assertFalse(os.path.exists(self.p("MiOS-Xbox.iso")))
        self.assertFalse([f for f in os.listdir(self.p("cache", "xbox")) if f.endswith(".esd")])


if __name__ == "__main__":
    unittest.main(verbosity=2)
