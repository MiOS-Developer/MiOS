#!/usr/bin/env python3
# AI-hint: Two-sided tests for the MiOS-Xbox inbox-app integration (round-1 debug boot of build-20261023T224037Z,
#   xbox-m1/boot-round-1.md): the edition-filtered UUP list carries no app package, so the image had 3 provisioned apps,
#   no Microsoft Store, no App Installer (winget) for the Hydrate stage and a GamingHomeApp naming an absent Xbox app.
#   windows.xbox.source.apps now selects the update's own IPA_<group>_* apps + every framework from the full list
#   (resolve_latest), fetch places them in the UUP set under UUP Dump's names and renders [Store_Apps] CustomList=1 +
#   CustomAppsList.txt for the converter, render_spec refuses a home app / Hydrate path the image cannot satisfy, and
#   the image gate (conform) requires every family under Program Files\WindowsApps. Each positive control has a negative
#   control (the round-1 inputs). No network, no VM. The gaming home is the MiOS Portal home package
#   ([windows.xbox.portal_home]): publisher id vectors, home_app derived from it, the register script's manifest and its
#   Developer Mode refusal (pwsh), the launcher's breakaway + no-argv contract, staging and the payload's fail-closed pack.
# AI-related: usr/libexec/mios/win/xbox/resolve_latest.py, usr/libexec/mios/win/xbox/fetch.py,
#   usr/libexec/mios/win/xbox/render_spec.py, usr/libexec/mios/win/xbox/spec_items.py, usr/libexec/mios/win/xbox/conform.py,
#   usr/share/mios/mios.toml ([windows.xbox.source].apps / app_frameworks, [windows.xbox.build.converter].store_apps,
#   [windows.xbox.portal_home]), usr/share/mios/windows/portal/Register-MiOSPortalHome.ps1, usr/share/mios/windows/portal/mios-portal-home.cs
"""Run: python3 -I tests/test-mios-xbox-inbox-apps.py -v   (temp dirs only; no network, no VM)"""

from __future__ import annotations

import base64
import copy
import hashlib
import importlib.util
import json
import os
import shutil
import socket
import sys
import subprocess
import tempfile
import unittest

sys.dont_write_bytecode = True
HERE = os.path.dirname(os.path.abspath(__file__))
_spec = importlib.util.spec_from_file_location("mios_xbox_provisioning_tests_apps", os.path.join(HERE, "test-mios-xbox-provisioning.py"))
P = importlib.util.module_from_spec(_spec)
_spec.loader.exec_module(P)   # shares the fixture SSOT layers (vendor + fixture identity) and the module imports
R, F, RL, S, C = P.R, P.F, P.RL, P.S, P.C

UUID = "9775f6a3-8aa9-43c2-a875-e0fed7c1e81c"
API = "https://api.example.invalid"
FW_RE = P.Fixture.get()[0]["windows"]["xbox"]["source"]["app_frameworks"]
# Upstream ConvertConfig.ini (abbodi1406/BatUtil uup-converter-wimlib at 4c02e02d, the commit build-20261023T224037Z
# resolved): its [convert-UUP] and [Store_Apps] keys, the two sections fetch.py edits.
_UP_KEYS = ("AutoStart AddUpdates Cleanup ResetBase NetFx3 StartVirtual wim2esd wim2swm SkipISO SkipWinRE LCUwinre "
            "LCUmsuExpand UpdtBootFiles ForceDism RefESD SkipLCUmsu SkipEdge AutoExit DisableUpdatingUpgrade AddDrivers").split()
UPSTREAM_INI = ("[convert-UUP]\r\n" + "".join(f"{k:<13}=0\r\n" for k in _UP_KEYS) + "Drv_Source   =\\Drivers\r\n\r\n"
                "[Store_Apps]\r\nSkipApps     =0\r\nAppsLevel    =0\r\nStubAppsFull =1\r\nCustomList   =0\r\n\r\n"
                "[create_virtual_editions]\r\nvUseDism     =1\r\n")
# The 3 packages the round-1 image provisioned (Program Files\WindowsApps folder names).
ROUND1_WINDOWSAPPS = [
    "/Program Files/WindowsApps/Microsoft.MicrosoftEdge.Stable_156.0.4314.42_neutral__8wekyb3d8bbwe",
    "/Program Files/WindowsApps/Microsoft.OneDriveSync_25087.506.1.0_neutral__8wekyb3d8bbwe",
    "/Program Files/WindowsApps/Microsoft.OutlookForWindows_1.2026.1013.100_x64__8wekyb3d8bbwe/AppxManifest.xml",
]


def _uupfile(payload: bytes) -> dict:
    sha1 = hashlib.sha1(payload).digest()
    return {"sha1": sha1.hex(), "sha256": hashlib.sha256(payload).hexdigest(), "size": str(len(payload)),
            "url": "https://tlu.dl.delivery.mp.microsoft.com/filestreamingservice/files/x?P1=1&P4=SIGNED",
            "debug": f"<FileLocation><FileDigest>{base64.b64encode(sha1).decode()}</FileDigest></FileLocation>"}


def full_list(apps, extra=None) -> dict:
    """An update's full UUP list: per app its IPA group's bundle + stub + resource pack, the frameworks (one inside a
    selected group, one in another app's group, one in the frameworks group), an unrelated app and an edition file."""
    out = {"MetadataESD_professional_en-us.esd": _uupfile(b"esd"),
           "IPA_Paint_Microsoft.Paint_8wekyb3d8bbwe.msixbundle": _uupfile(b"paint (not selected)"),
           "IPA_Paint_Microsoft.WindowsAppRuntime.x64.1.8.appx": _uupfile(b"war 1.8 framework"),
           "IPA_frameworks_Microsoft.UI.Xaml.x64.2.7.appx": _uupfile(b"xaml 2.7 framework")}
    for pfn in apps:
        g = "G" + pfn.split("_")[0].replace(".", "")
        out[f"IPA_{g}_{pfn}.msixbundle"] = _uupfile(f"bundle {pfn}".encode())
        out[f"IPA_{g}_AppxMetadata_Stub_{g}_x64_stub.msix"] = _uupfile(f"stub {pfn}".encode())
        out[f"IPA_{g}_App_1.0.0.0_language-de.msix"] = _uupfile(f"lang {pfn}".encode())
    first = "G" + apps[0].split("_")[0].replace(".", "")
    out[f"IPA_{first}_Microsoft.VCLibs.x64.14.00.appx"] = _uupfile(b"vclibs framework in a selected group")
    out.update(extra or {})
    return out


def cfg(apps) -> dict:
    return {"app_packages": list(apps), "app_frameworks": FW_RE}


class FakeHttp:
    def __init__(self, files):
        self.files = files
        self.calls = []

    def request(self, url, method="GET", follow=True, headers=None, limit=None):
        self.calls.append(url)
        return RL.Response(200, {}, json.dumps({"response": {"files": self.files}}).encode())


class FakeDl:
    """Downloader stand-in: serves the payload bytes registered per URL."""
    tries = 1

    def __init__(self, payloads):
        self.payloads = payloads
        self.got = []

    @staticmethod
    def sleep(_s):
        return None

    def get(self, url, dest, size=None):
        self.got.append(url)
        with open(dest, "wb") as fh:
            fh.write(self.payloads[url])


def _no_network(*a, **k):
    raise AssertionError("network access in an offline test")


class Base(unittest.TestCase):
    def setUp(self):
        self._sock = socket.socket
        socket.socket = _no_network  # type: ignore[assignment]
        self.tmp = tempfile.mkdtemp(prefix="mios-xbox-apps.")
        self.merged, self.doc = P.Fixture.get()
        self.apps = list(self.doc["spec"]["source"]["apps"])

    def tearDown(self):
        socket.socket = self._sock  # type: ignore[assignment]
        shutil.rmtree(self.tmp, ignore_errors=True)


# ---------------------------------------------------------------------------
# 1. resolve_latest: the SSOT apps + every framework from the SAME update's full list
# ---------------------------------------------------------------------------

class TestResolveApps(Base):
    def test_positive_every_group_file_and_every_framework(self):
        allf = full_list(self.apps)
        rows = RL.resolve_apps(cfg(self.apps), allf, UUID)
        by = {r["name"]: r for r in rows}
        self.assertEqual(sorted({r["pfn"] for r in rows if r["role"] == "app"}), sorted(self.apps))
        for pfn in self.apps:   # bundle + stub + resource pack of each app's group
            g = "G" + pfn.split("_")[0].replace(".", "")
            for n in (f"IPA_{g}_{pfn}.msixbundle", f"IPA_{g}_AppxMetadata_Stub_{g}_x64_stub.msix", f"IPA_{g}_App_1.0.0.0_language-de.msix"):
                self.assertEqual((by[n]["role"], by[n]["pfn"], by[n]["group"]), ("app", pfn, g), n)
        fws = sorted(n for n, r in by.items() if r["role"] == "framework")
        self.assertEqual(len(fws), 3, fws)   # in a selected group, in an unselected app's group, in the frameworks group
        self.assertNotIn("pfn", by["IPA_Paint_Microsoft.WindowsAppRuntime.x64.1.8.appx"])
        self.assertNotIn("IPA_Paint_Microsoft.Paint_8wekyb3d8bbwe.msixbundle", by)   # an unselected app stays out
        self.assertNotIn("MetadataESD_professional_en-us.esd", by)
        for r in rows:
            self.assertEqual(r["sha256"], allf[r["name"]]["sha256"])
        # verify_file accepts a downloaded app file against the manifest's app_files (and only those)
        man = {"artifacts": {"windows_uup": {"integrity": {"kind": "sha256-per-file"}, "files": [], "app_files": rows}}}
        name = f"IPA_G{self.apps[0].split('_')[0].replace('.', '')}_{self.apps[0]}.msixbundle"
        p = os.path.join(self.tmp, name)
        with open(p, "wb") as fh:
            fh.write(f"bundle {self.apps[0]}".encode())
        self.assertEqual(RL.verify_file(man, "windows_uup", p), "sha256")
        with open(p, "wb") as fh:
            fh.write(b"tampered")
        with self.assertRaises(RL.ResolveError):
            RL.verify_file(man, "windows_uup", p)

    def test_negative_missing_ambiguous_or_no_framework_aborts(self):
        allf = full_list(self.apps[1:])   # the round-1 situation for one app: the update does not offer it
        with self.assertRaisesRegex(RL.ResolveError, "offers no inbox app " + self.apps[0]):
            RL.resolve_apps(cfg(self.apps), allf, UUID)
        twice = full_list(self.apps, {f"IPA_Other_{self.apps[0]}.appx": _uupfile(b"second copy")})
        with self.assertRaisesRegex(RL.ResolveError, "more than one inbox app"):
            RL.resolve_apps(cfg(self.apps), twice, UUID)
        nofw = {n: v for n, v in full_list(self.apps).items() if "VCLibs" not in n and "AppRuntime" not in n and "Xaml" not in n}
        with self.assertRaisesRegex(RL.ResolveError, "no framework package"):
            RL.resolve_apps(cfg(self.apps), nofw, UUID)
        bad = full_list(self.apps, {"IPA_frameworks_Microsoft.VCLibs.x64.14.00 evil$.appx": _uupfile(b"x")})
        with self.assertRaisesRegex(RL.ResolveError, "unsafe inbox app file name"):
            RL.resolve_apps(cfg(self.apps), bad, UUID)

    def test_load_config_reads_and_checks_the_ssot_apps(self):
        c = RL.load_config(self.merged)
        self.assertEqual(c["app_packages"], self.apps)
        self.assertEqual(c["app_frameworks"], FW_RE)
        for bad in (["Microsoft.WindowsStore"], ["Microsoft.WindowsStore_8wekyb3d8bbwe"] * 2, "Microsoft.WindowsStore_8wekyb3d8bbwe"):
            m = copy.deepcopy(self.merged)
            m["windows"]["xbox"]["source"]["apps"] = bad
            with self.assertRaisesRegex(RL.ResolveError, "source.apps"):
                RL.load_config(m)
        m = copy.deepcopy(self.merged)
        m["windows"]["xbox"]["source"]["app_frameworks"] = "(["
        with self.assertRaisesRegex(RL.ResolveError, "app_frameworks"):
            RL.load_config(m)
        # negative control: the round-1 SSOT (no source.apps) resolved no app at all
        m = copy.deepcopy(self.merged)
        del m["windows"]["xbox"]["source"]["apps"]
        self.assertEqual(RL.load_config(m)["app_packages"], [])

    def test_resolve_uup_records_app_files_with_one_full_list_call(self):
        c = RL.load_config(self.merged)
        allf = {**full_list(self.apps), "cabs_OpenSSH-Server-Package-amd64.cab": _uupfile(b"sshd fod"),
                "FoDMetadata_Client.cab": _uupfile(b"fod meta")}
        http = FakeHttp(allf)
        rows_fod = RL.resolve_fod(c, http, API, UUID, "amd64", sleep=lambda s: None, full=allf)
        self.assertEqual(http.calls, [], "the shared full list is not fetched again")
        self.assertTrue(rows_fod)
        rows = RL.resolve_apps(c, allf, UUID)
        digest = hashlib.sha256(json.dumps(rows, sort_keys=True, separators=(",", ":")).encode()).hexdigest()
        self.assertRegex(digest, r"^[0-9a-f]{64}$")


# ---------------------------------------------------------------------------
# 2. fetch: apps into the UUP set; [Store_Apps] + CustomAppsList.txt for the converter
# ---------------------------------------------------------------------------

class TestFetchAndConverter(Base):
    def _manifest(self, rows):
        return {"artifacts": {"windows_uup": {"uuid": UUID, "integrity": {"kind": "sha256-per-file"}, "files": [], "app_files": rows}}}

    def test_positive_apps_land_in_the_uup_set_verified(self):
        allf = full_list(self.apps)
        rows = RL.resolve_apps(cfg(self.apps), allf, UUID)
        live = {n: {**v, "url": f"https://cdn.example.invalid/{n}"} for n, v in allf.items()}
        payloads = {}
        for n in allf:
            g = n.split("_")[1] if n.startswith("IPA_") else ""
            pfn = next((p for p in self.apps if n.endswith(f"_{p}.msixbundle")), None)
            body = {"IPA_Paint_Microsoft.WindowsAppRuntime.x64.1.8.appx": b"war 1.8 framework",
                    "IPA_frameworks_Microsoft.UI.Xaml.x64.2.7.appx": b"xaml 2.7 framework"}.get(n)
            if body is None and pfn:
                body = f"bundle {pfn}".encode()
            if body is None and "Stub" in n:
                body = f"stub {next(p for p in self.apps if 'G' + p.split('_')[0].replace('.', '') == g)}".encode()
            if body is None and "language-de" in n:
                body = f"lang {next(p for p in self.apps if 'G' + p.split('_')[0].replace('.', '') == g)}".encode()
            if body is None and "VCLibs" in n:
                body = b"vclibs framework in a selected group"
            if body is not None:
                payloads[live[n]["url"]] = body
        uup = os.path.join(self.tmp, "uup")
        dl = FakeDl(payloads)
        names = F.fetch_apps(self._manifest(rows), self.doc, uup, dl, FakeHttp(live))
        self.assertEqual(sorted(names), sorted(r["name"] for r in rows))
        self.assertEqual(sorted(os.listdir(uup)), sorted(r["name"] for r in rows))   # UUP Dump's IPA_ names, flat
        # an already verified file is kept (an interrupted fetch resumes)
        dl.got.clear()
        F.fetch_apps(self._manifest(rows), self.doc, uup, dl, FakeHttp(live))
        self.assertEqual(dl.got, [])

    def test_negative_tampered_live_list_or_stale_manifest_refused(self):
        allf = full_list(self.apps)
        rows = RL.resolve_apps(cfg(self.apps), allf, UUID)
        live = {n: {**v, "url": f"https://cdn.example.invalid/{n}"} for n, v in allf.items()}
        first = rows[0]["name"]
        live[first] = {**live[first], "sha256": "0" * 64}
        with self.assertRaisesRegex(F.FetchError, "live sha256 differs"):
            F.fetch_apps(self._manifest(rows), self.doc, os.path.join(self.tmp, "u1"), FakeDl({}), FakeHttp(live))
        # negative control: the round-1 manifest resolved no app; the spec now wants them -> re-resolve, never a silent skip
        with self.assertRaisesRegex(F.FetchError, "differ from windows.xbox.source.apps"):
            F.fetch_apps(self._manifest([]), self.doc, os.path.join(self.tmp, "u2"), FakeDl({}), FakeHttp(live))
        doc = copy.deepcopy(self.doc)
        doc["spec"]["source"]["apps"] = []
        self.assertEqual(F.fetch_apps(self._manifest([]), doc, os.path.join(self.tmp, "u3"), FakeDl({}), FakeHttp(live)), [])

    def test_converter_store_apps_and_custom_list(self):
        store, text = F.converter_store_apps(self.doc)
        self.assertEqual(store, {"StubAppsFull": 1, "SkipApps": 0, "CustomList": 1})
        lines = text.split("\r\n")
        self.assertTrue(lines[0].startswith("###"))
        self.assertEqual([ln for ln in lines[1:] if ln], self.apps)
        self.assertTrue(text.endswith("\r\n"))
        ini = F.render_converter_config(UPSTREAM_INI, {"AutoStart": 1, "SkipEdge": 0}, {"Store_Apps": store})
        sec = ini.split("[Store_Apps]")[1].split("[create_virtual_editions]")[0]
        self.assertIn("CustomList   =1", sec)
        self.assertIn("SkipApps     =0", sec)
        self.assertIn("AutoStart    =1", ini.split("[Store_Apps]")[0])
        self.assertIn("SkipEdge     =0", ini.split("[Store_Apps]")[0])
        # negative control: the round-1 render touched [convert-UUP] only -> CustomList stayed 0 (and no apps were staged)
        old = F.render_converter_config(UPSTREAM_INI, {"AutoStart": 1})
        self.assertIn("CustomList   =0", old.split("[Store_Apps]")[1])
        # negatives: an SSOT override of a derived key, an unknown [Store_Apps] key
        doc = copy.deepcopy(self.doc)
        doc["spec"]["build"]["converter"]["store_apps"]["CustomList"] = 0
        with self.assertRaisesRegex(F.FetchError, "derived from windows.xbox.source.apps"):
            F.converter_store_apps(doc)
        with self.assertRaisesRegex(F.FetchError, r"store_apps: upstream ConvertConfig.ini has no \[Store_Apps\] key\(s\) NoSuchKey"):
            F.render_converter_config(UPSTREAM_INI, {}, {"Store_Apps": {"NoSuchKey": 1}})
        doc["spec"]["source"]["apps"] = []
        del doc["spec"]["build"]["converter"]["store_apps"]["CustomList"]
        self.assertEqual(F.converter_store_apps(doc), ({"StubAppsFull": 1, "SkipApps": 1, "CustomList": 0}, None))

    def test_fetch_converter_writes_only_our_list(self):
        conv = os.path.join(self.tmp, "converter")
        os.makedirs(conv)
        for n, body in (("ConvertConfig.ini", UPSTREAM_INI), ("convert-UUP.cmd", "@echo off\r\n"),
                        ("CustomAppsList.txt", "Microsoft.WindowsStore_8wekyb3d8bbwe\r\n# Microsoft.Paint_8wekyb3d8bbwe\r\n"),
                        ("CustomAppsList2.txt", "Microsoft.Paint_8wekyb3d8bbwe\r\n")):
            with open(os.path.join(conv, n), "w", newline="") as fh:
                fh.write(body)
        saved = (F._safe_extract, F.RL.verify_tree)
        man = {"artifacts": {"uup_converter": {"integrity": {"kind": "git-tree"}, "fetch": "https://example.invalid/t.tgz",
                                               "subdir": "uup-converter-wimlib"}}}
        try:
            F._safe_extract = lambda *a, **k: conv
            F.RL.verify_tree = lambda *a, **k: None
            out = F.fetch_converter(man, self.doc, self.tmp, FakeDl({"https://example.invalid/t.tgz": b""}))
        finally:
            F._safe_extract, F.RL.verify_tree = saved
        self.assertEqual(out, conv)
        self.assertFalse(os.path.exists(os.path.join(conv, "CustomAppsList2.txt")), "the converter would prefer it")
        with open(os.path.join(conv, "CustomAppsList.txt"), newline="") as fh:
            listed = [ln for ln in fh.read().split("\r\n") if ln and not ln.startswith("#")]
        self.assertEqual(listed, self.apps)
        with open(os.path.join(conv, "ConvertConfig.ini"), newline="") as fh:
            self.assertIn("CustomList   =1", fh.read().split("[Store_Apps]")[1])


# ---------------------------------------------------------------------------
# 3. render_spec: what other SSOT values rely on must be integrated
# ---------------------------------------------------------------------------

class TestRenderChecks(Base):
    def render(self, m):
        return R.render(m, P.LAYERS)

    def test_positive_vendor_ssot_renders_with_apps(self):
        doc = self.render(copy.deepcopy(self.merged))
        self.assertEqual(doc["spec"]["source"]["apps"], self.apps)
        home = doc["spec"]["xbox"]["home_app"].split("!")[0]
        # the gaming home is the MiOS Portal home package (registered, not integrated); the Xbox app stays integrated
        self.assertEqual(home, doc["portal_home"]["family"])
        self.assertIn("Microsoft.GamingApp_8wekyb3d8bbwe", self.apps)
        for r in R.HYDRATE_REQUIRES:
            self.assertIn(r, self.apps)

    def test_negative_home_app_hydrate_and_derived_keys(self):
        m = copy.deepcopy(self.merged)
        m["windows"]["xbox"]["xbox"]["home_app"] = "Microsoft.GamingApp_8wekyb3d8bbwe!Microsoft.Xbox.App"
        self.assertTrue(self.render(copy.deepcopy(m)))   # the Xbox app as the home still renders while integrated
        m["windows"]["xbox"]["source"]["apps"].remove("Microsoft.GamingApp_8wekyb3d8bbwe")
        with self.assertRaisesRegex(R.SpecError, "xbox.home_app"):
            self.render(m)
        m = copy.deepcopy(self.merged)
        m["windows"]["xbox"]["source"]["apps"] = ["Microsoft.GamingApp_8wekyb3d8bbwe"]   # no Store, no winget
        with self.assertRaisesRegex(R.SpecError, "store_hydrate.packages"):
            self.render(m)
        m = copy.deepcopy(self.merged)
        m["windows"]["xbox"]["source"]["apps"].append("NotAFamily")
        with self.assertRaisesRegex(R.SpecError, r"source.apps\[\d+\]"):
            self.render(m)
        m = copy.deepcopy(self.merged)
        m["windows"]["xbox"]["build"]["converter"]["store_apps"]["SkipApps"] = 0
        with self.assertRaisesRegex(R.SpecError, "store_apps.SkipApps"):
            self.render(m)
        # negative control: the round-1 SSOT (no source.apps) no longer renders
        m = copy.deepcopy(self.merged)
        del m["windows"]["xbox"]["source"]["apps"]
        with self.assertRaisesRegex(R.SpecError, "source.apps"):
            self.render(m)
        # an empty list is a valid choice only without a gaming home and without Store-hydrated packages
        m = copy.deepcopy(self.merged)
        m["windows"]["xbox"]["source"]["apps"] = []
        m["windows"]["xbox"]["xbox"]["home_app"] = ""
        m["windows"]["xbox"]["store_hydrate"]["packages"] = []
        self.assertEqual(self.render(m)["spec"]["source"]["apps"], [])


# ---------------------------------------------------------------------------
# 4. image gate + probe items: every integrated family is provisioned in install.wim
# ---------------------------------------------------------------------------

def _windowsapps_listing(apps):
    out = []
    for pfn in apps:
        name, pub = pfn.rsplit("_", 1)
        out += [f"/Program Files/WindowsApps/{name}_1.0.0.0_neutral_~_{pub}",
                f"/Program Files/WindowsApps/{name}_1.0.0.0_x64__{pub}",
                f"/Program Files/WindowsApps/{name}_1.0.0.0_x64__{pub}/AppxManifest.xml",
                f"/Program Files/WindowsApps/{name}_1.0.0.0_neutral_split.scale-100_{pub}"]
    return out + ["/Program Files/WindowsApps/Deleted", "/Program Files/WindowsApps/MovedPackages"]


class TestImageGate(Base):
    def items(self):
        return [it for it in S.items_from_rendered(self.doc, P.ROOT) if it["kind"] == "appx"]

    def test_items_carry_every_family(self):
        inbox = [it for it in self.items() if it.get("inbox")]
        self.assertEqual(sorted(it["pfn"] for it in inbox), sorted(self.apps))
        self.assertIn({"id": "source.apps.Microsoft.Xbox.TCUI_8wekyb3d8bbwe", "kind": "appx", "name": "Microsoft.Xbox.TCUI",
                       "pfn": "Microsoft.Xbox.TCUI_8wekyb3d8bbwe", "present": True, "inbox": True}, inbox)
        self.assertTrue(any(it["id"] == "store_hydrate.Microsoft.GamingServices" for it in self.items()))

    def test_windowsapps_families_parser(self):
        fams = C.windowsapps_families(_windowsapps_listing(self.apps))
        self.assertEqual(fams, {a.lower() for a in self.apps})
        self.assertEqual(C.windowsapps_families(ROUND1_WINDOWSAPPS),
                         {"microsoft.microsoftedge.stable_8wekyb3d8bbwe", "microsoft.onedrivesync_8wekyb3d8bbwe",
                          "microsoft.outlookforwindows_8wekyb3d8bbwe"})
        self.assertEqual(C.windowsapps_families(["/Program Files/WindowsApps/Deleted", "Microsoft.Bad_x64"]), set())

    def _eval(self, provisioned, mode="image"):
        obs = C.Observations()
        obs.provisioned_apps = provisioned
        results, findings = C.evaluate(self.items(), obs, mode)
        return {r["id"]: r["status"] for r in results}, {f.id for f in findings}

    def test_positive_and_round1_negative(self):
        status, findings = self._eval(C.windowsapps_families(_windowsapps_listing(self.apps)))
        for pfn in self.apps:
            self.assertEqual(status[f"source.apps.{pfn}"], "pass", pfn)
        self.assertEqual(status["store_hydrate.Microsoft.GamingServices"], "skipped")   # the probe's job
        # negative control: the round-1 image (Edge, OneDrive, Outlook only) fails every family
        status, findings = self._eval(C.windowsapps_families(ROUND1_WINDOWSAPPS))
        for pfn in self.apps:
            self.assertEqual(status[f"source.apps.{pfn}"], "fail", pfn)
            self.assertIn(f"missing:source.apps.{pfn}", findings)
        # one family missing is named; a listing that failed is a finding too, never a pass
        some = C.windowsapps_families(_windowsapps_listing(self.apps[1:]))
        status, findings = self._eval(some)
        self.assertEqual(status[f"source.apps.{self.apps[0]}"], "fail")
        self.assertEqual(status[f"source.apps.{self.apps[1]}"], "pass")
        status, _ = self._eval(None)
        self.assertEqual(status[f"source.apps.{self.apps[0]}"], "fail")
        # the rendered gate cannot see install.wim: skipped there, decided by the image gate and the probe
        status, _ = self._eval(None, mode="rendered")
        self.assertEqual(status[f"source.apps.{self.apps[0]}"], "skipped")


# ---------------------------------------------------------------------------
# 5. the MiOS Portal as the Xbox mode home ([windows.xbox.portal_home])
# ---------------------------------------------------------------------------

PORTAL_DIR = os.path.join(P.ROOT, "usr", "share", "mios", "windows", "portal")
REGISTER_PS1 = os.path.join(PORTAL_DIR, "Register-MiOSPortalHome.ps1")
LAUNCHER_CS = os.path.join(PORTAL_DIR, "mios-portal-home.cs")
PWSH = shutil.which("pwsh")
APPX = "{http://schemas.microsoft.com/appx/manifest/foundation/windows10}"
UAP3 = "{http://schemas.microsoft.com/appx/manifest/uap/windows10/3}"
UAP4 = "{http://schemas.microsoft.com/appx/manifest/uap/windows10/4}"
RESCAP = "{http://schemas.microsoft.com/appx/manifest/foundation/windows10/restrictedcapabilities}"
DESKTOP6 = "{http://schemas.microsoft.com/appx/manifest/desktop/windows10/6}"


def launcher_problems(src: str) -> list:
    """The launcher contract: breakaway from the package context through STARTUPINFOEX, and no argv passthrough."""
    import re
    bad = []
    for need in ("PROC_THREAD_ATTRIBUTE_DESKTOP_APP_POLICY = new IntPtr(0x00020012)",
                 "PROCESS_CREATION_DESKTOP_APP_BREAKAWAY_ENABLE_PROCESS_TREE = 0x00000001",
                 "UpdateProcThreadAttribute(attrs, 0, PROC_THREAD_ATTRIBUTE_DESKTOP_APP_POLICY",
                 "EXTENDED_STARTUPINFO_PRESENT", "STARTUPINFOEX", "new Mutex(", "private static int Main()"):
        if need not in src:
            bad.append(f"missing {need}")
    for deny in (r"Main\s*\(\s*string\s*\[\]", r"GetCommandLineArgs", r"Environment\.CommandLine\b", r"GetCommandLine[AW]?\b"):
        if re.search(deny, src):
            bad.append(f"argv passthrough {deny}")
    return bad


def run_pwsh(args):
    import subprocess
    return subprocess.run([PWSH, "-NoProfile", "-NonInteractive", "-File", REGISTER_PS1, *args],
                          capture_output=True, text=True, timeout=120)


class TestPortalHome(Base):
    def render(self, m):
        return R.render(m, P.LAYERS)

    def config(self, **over):
        pack = P.FX.portal_pack_inputs(self.tmp)
        cfg = R.portal_home_config(self.doc["portal_home"], R.read_portal_pack(pack), language="en-US")
        cfg.update(over)
        path = os.path.join(self.tmp, "portal-home.json")
        with open(path, "w", encoding="utf-8") as fh:
            json.dump(cfg, fh)
        return path, cfg

    def test_positive_publisher_id_vectors_and_negative(self):
        ms = "CN=Microsoft Corporation, O=Microsoft Corporation, L=Redmond, S=Washington, C=US"
        self.assertEqual(R.publisher_id(ms), "8wekyb3d8bbwe")   # the documented Microsoft family suffix
        self.assertEqual(R.publisher_id("CN=MiOS"), "7z5ea2byeaa8p")
        self.assertEqual(R.package_family("MiOS.PortalHome", "CN=MiOS"), "MiOS.PortalHome_7z5ea2byeaa8p")
        # negative: a different publisher (even by case or a space) is a different family; UTF-8 hashing is wrong
        self.assertNotEqual(R.publisher_id("CN=mios"), "7z5ea2byeaa8p")
        self.assertNotEqual(R.publisher_id(ms + " "), "8wekyb3d8bbwe")
        n = int.from_bytes(hashlib.sha256(ms.encode("utf-8")).digest()[:8], "big") << 1
        self.assertNotEqual("".join(R.PUBLISHER_ID_ALPHABET[(n >> (5 * (12 - i))) & 31] for i in range(13)), "8wekyb3d8bbwe")
        for ch in "ilou":
            self.assertNotIn(ch, R.PUBLISHER_ID_ALPHABET)

    def test_positive_home_app_is_the_derived_aumid(self):
        ph = self.doc["portal_home"]
        self.assertTrue(ph["enable"] and ph["is_home"])
        self.assertEqual(ph["aumid"], R.portal_home_aumid(self.doc["spec"]["portal_home"]))
        self.assertEqual(self.doc["spec"]["xbox"]["home_app"], ph["aumid"])
        self.assertEqual(ph["family"], f"{ph['name']}_{R.publisher_id(ph['publisher'])}")
        # Portal shell mode (Kabu 2026-12-13): the Portal replaces the Windows shell, so Xbox mode never starts at boot
        self.assertTrue(ph["portal_shell"])
        self.assertFalse(self.doc["spec"]["xbox"]["start_on_startup"])
        self.assertEqual(ph["profile_dir"], self.merged["desktop"]["portal"]["gecko"]["windows"]["profile_dir"])
        reg = [r for r in self.doc["registry"] if r["owner"] == "xbox.home_app"]
        self.assertEqual([r["data"] for r in reg], [ph["aumid"]])   # GamingHomeApp in the Default user hive too

    def test_negative_home_app_family_publisher_and_switches(self):
        def bad(mut, pattern):
            m = copy.deepcopy(self.merged)
            mut(m["windows"]["xbox"])
            with self.assertRaisesRegex(R.SpecError, pattern):
                self.render(m)
        bad(lambda x: x["xbox"].__setitem__("home_app", "MiOS.PortalHome_0000000000000!App"), r"xbox\.home_app")
        bad(lambda x: x["xbox"].__setitem__("home_app", "Contoso.Home_abcdefghjkmnp!App"), r"xbox\.home_app")
        bad(lambda x: x["xbox"].__setitem__("home_app", "MiOS.PortalHome_7z5ea2byeaa8p!Other"), r"is not its AUMID")
        bad(lambda x: x["portal_home"].__setitem__("publisher", "CN=Someone Else"), r"xbox\.home_app")
        bad(lambda x: x["portal_home"].__setitem__("enable", False), r"xbox\.home_app")
        bad(lambda x: x["portal_home"].__setitem__("developer_mode", False), r"portal_home\.developer_mode")
        bad(lambda x: x["settings"]["enablements"].__setitem__("developer_mode", 0), r"enablements\.developer_mode")
        bad(lambda x: x["portal_home"].__setitem__("home_dir", "C:\\Users\\Public\\Home"), r"portal_home\.home_dir")
        bad(lambda x: (x["portal_home"].__setitem__("name", "M"),
                       x["xbox"].__setitem__("home_app", f"M_{R.publisher_id('CN=MiOS')}!App")), r"portal_home\.name")
        bad(lambda x: x["portal_home"].__setitem__("launcher_source", "usr/share/mios/windows/portal/absent.cs"), r"launcher_source")
        # positive control of the switch: disabled AND the Xbox app as the home renders, with no portal staging
        m = copy.deepcopy(self.merged)
        m["windows"]["xbox"]["portal_home"]["enable"] = False
        m["windows"]["xbox"]["xbox"]["home_app"] = "Microsoft.GamingApp_8wekyb3d8bbwe!Microsoft.Xbox.App"
        doc = self.render(m)
        self.assertEqual(doc["portal_home"], {"enable": False})
        self.assertFalse(any(it["id"].startswith("portal_home.") for it in S.items_from_rendered(doc, P.ROOT)))

    def test_positive_config_and_items(self):
        _, cfg = self.config()
        self.assertEqual(cfg["portal_exe"], cfg["portal_dir"] + "\\firefox.exe")
        self.assertEqual(cfg["portal_args"], ["-app", cfg["portal_dir"] + "\\browser\\application.ini", "-profile",
                                              self.doc["portal_home"]["profile_dir"], "--kiosk"])
        self.assertTrue(cfg["portal_icon"].endswith("\\browser\\chrome\\icons\\default\\main-window.ico"))
        live = R.portal_home_config(self.doc["portal_home"], R.read_portal_pack(P.FX.portal_pack_inputs(self.tmp)),
                                    portal_dir="%LOCALAPPDATA%\\Programs\\MiOS Portal")
        self.assertEqual(live["portal_exe"], "%LOCALAPPDATA%\\Programs\\MiOS Portal\\firefox.exe")
        items = {it["id"]: it for it in S.items_from_rendered(self.doc, P.ROOT)}
        self.assertEqual(items["portal_home.package"], {"id": "portal_home.package", "kind": "appx", "name": "MiOS.PortalHome",
                                                        "pfn": self.doc["portal_home"]["family"], "present": True})
        self.assertEqual(items["portal_home.launcher_source"]["path"], "Program Files/MiOS/PortalHome/mios-portal-home.cs")
        with open(LAUNCHER_CS, "rb") as fh:
            self.assertEqual(items["portal_home.launcher_source"]["sha256"], hashlib.sha256(fh.read()).hexdigest())
        # negative: a pack that is not winpack output, and a launch line that is not -app/-profile
        with self.assertRaisesRegex(R.SpecError, "portal_home.pack_dir"):
            R.portal_home_config(self.doc["portal_home"], {"executable": "firefox.exe"})
        with self.assertRaisesRegex(R.SpecError, "windows.arguments"):
            R.portal_home_config(self.doc["portal_home"], {"executable": "firefox.exe", "windows": {
                "install_dir": "C:\\P", "arguments": ["-url", "x"]}})

    def test_positive_pack_dir_is_absolute_on_any_host_and_negative_relative(self):
        # the build-host pack_dir is a POSIX path; Python 3.13 on Windows says os.path.isabs("/var/...") is False,
        # and a live Windows host passes a drive path: both are absolute, a relative one is not
        for good in ("/var/lib/mios-build/artifacts/mios-portal-windows", "C:\\Users\\u\\pack"):
            m = copy.deepcopy(self.merged)
            m["windows"]["xbox"]["portal_home"]["pack_dir"] = good
            self.render(m)
        m = copy.deepcopy(self.merged)
        m["windows"]["xbox"]["portal_home"]["pack_dir"] = "relative/pack"
        with self.assertRaisesRegex(R.SpecError, r"portal_home\.pack_dir"):
            self.render(m)

    def test_positive_payload_stages_the_portal_and_negative_missing_or_changed_pack(self):
        inputs = P.fake_inputs(os.path.join(self.tmp, "in"), self.doc)
        pay = os.path.join(self.tmp, "payload")
        summ = P.A.render_payload(self.doc, inputs, pay, P.ROOT, os.path.join(self.tmp, "in", "native"))
        names = {c["name"]: c for c in summ["components"]}
        for n in ("portal:firefox.exe", "portal:browser/application.ini", "portal-home:register", "portal-home:launcher",
                  "portal-home:config"):
            self.assertIn(n, names)
            self.assertTrue(os.path.isfile(os.path.join(pay, names[n]["path"])), n)
        self.assertEqual(names["portal:firefox.exe"]["path"], "Program Files/MiOS/Portal/firefox.exe")
        self.assertEqual(names["portal-home:register"]["path"], "Program Files/MiOS/windows/Register-MiOSPortalHome.ps1")
        with open(os.path.join(pay, "ProgramData", "MiOS", "portal-home.json"), encoding="utf-8") as fh:
            cfg = json.load(fh)
        self.assertEqual((cfg["aumid"], cfg["language"]), (self.doc["portal_home"]["aumid"], self.doc["region"]["ui_language"]))
        with open(os.path.join(pay, "Windows", "Setup", "Scripts", P.A.SETUP_SCRIPT), encoding="utf-8") as fh:
            stage = fh.read()
        self.assertIn("Invoke-MiOSStep 'portal_home_layout'", stage)
        self.assertIn("Register-MiOSPortalHome.ps1' -ConfigPath 'C:\\ProgramData\\MiOS\\portal-home.json' -LayoutOnly", stage)
        self.assertIn("Invoke-MiOSStep 'store_hydrate_task'", stage)
        # negative: no winpack output -> no payload, naming the input and the build step that produces it
        gone = dict(inputs, portal_pack_dir=os.path.join(self.tmp, "absent"))
        with self.assertRaisesRegex(P.A.PayloadError, r"portal_home\.pack_dir.*mios-portal-winpack build"):
            P.A.render_payload(self.doc, gone, os.path.join(self.tmp, "p2"), P.ROOT, os.path.join(self.tmp, "in", "native"))
        with open(os.path.join(inputs["portal_pack_dir"], "app", "firefox.exe"), "ab") as fh:
            fh.write(b"tampered")
        with self.assertRaisesRegex(P.A.PayloadError, r"firefox\.exe differs"):
            P.A.render_payload(self.doc, inputs, os.path.join(self.tmp, "p3"), P.ROOT, os.path.join(self.tmp, "in", "native"))

    def test_positive_cli_writes_the_live_config_and_negative_without_pack(self):
        import subprocess
        rs = os.path.join(P.ROOT, "usr", "libexec", "mios", "win", "xbox", "render_spec.py")
        out = os.path.join(self.tmp, "live.json")
        pack = P.FX.portal_pack_inputs(self.tmp)
        r = subprocess.run([sys.executable, rs, "--layers", *P.LAYERS, "--portal-home-config", out, "--pack", pack,
                            "--portal-dir", "%LOCALAPPDATA%\\Programs\\MiOS Portal"], capture_output=True, text=True)
        self.assertEqual(r.returncode, 0, r.stderr)
        with open(out, encoding="utf-8") as fh:
            self.assertEqual(json.load(fh)["portal_dir"], "%LOCALAPPDATA%\\Programs\\MiOS Portal")
        r = subprocess.run([sys.executable, rs, "--portal-home-config", out], capture_output=True, text=True)
        self.assertEqual(r.returncode, 2)
        self.assertIn("needs --pack", r.stderr)

    def test_launcher_breakaway_and_no_argv_both_sides(self):
        with open(LAUNCHER_CS, encoding="utf-8") as fh:
            src = fh.read()
        self.assertEqual(launcher_problems(src), [])
        self.assertTrue(src.startswith("// AI-hint: "))
        # negative controls: argv passthrough and a dropped breakaway attribute are both caught
        self.assertTrue(launcher_problems(src.replace("private static int Main()", "private static int Main(string[] args)")))
        self.assertTrue(launcher_problems(src.replace("PROC_THREAD_ATTRIBUTE_DESKTOP_APP_POLICY, policy", "IntPtr.Zero, policy")
                                          .replace("UpdateProcThreadAttribute(attrs, 0, PROC_THREAD_ATTRIBUTE_DESKTOP_APP_POLICY", "X")))
        self.assertTrue(launcher_problems(src + "\nstatic string L() { return Environment.CommandLine; }\n"))
        mcs = shutil.which("mcs")
        if mcs:   # the same C# 5 the inbox .NET Framework csc compiles (Mono's compiler, language version pinned)
            import subprocess
            r = subprocess.run([mcs, "-langversion:5", "-target:winexe", "-r:System.Runtime.Serialization.dll",
                                "-out:" + os.path.join(self.tmp, "h.exe"), LAUNCHER_CS], capture_output=True, text=True)
            self.assertEqual(r.returncode, 0, r.stdout + r.stderr)

    @unittest.skipUnless(PWSH, "pwsh not on PATH")
    def test_scripts_parse(self):
        import subprocess
        prov = os.path.join(P.ROOT, "usr", "share", "mios", "windows", "build", "MiOS-Xbox.Provision.ps1")
        for f in (REGISTER_PS1, prov):
            cmd = ("$e=$null;$t=$null;[void][System.Management.Automation.Language.Parser]::ParseFile('%s',[ref]$t,[ref]$e);"
                   "$e | ForEach-Object { $_.ToString() }; exit $e.Count") % f
            r = subprocess.run([PWSH, "-NoProfile", "-NonInteractive", "-Command", cmd], capture_output=True, text=True, timeout=120)
            self.assertEqual(r.returncode, 0, f + ": " + r.stdout)

    @unittest.skipUnless(PWSH, "pwsh not on PATH")
    def test_positive_manifest_renders_the_home_app_contract(self):
        import xml.etree.ElementTree as ET
        path, cfg = self.config()
        out = os.path.join(self.tmp, "AppxManifest.xml")
        r = run_pwsh(["-ConfigPath", path, "-RenderManifestTo", out])
        self.assertEqual(r.returncode, 0, r.stdout + r.stderr)
        root = ET.parse(out).getroot()
        ident = root.find(f"{APPX}Identity")
        self.assertEqual((ident.get("Name"), ident.get("Publisher")), (cfg["name"], cfg["publisher"]))
        self.assertEqual(R.package_family(ident.get("Name"), ident.get("Publisher")), cfg["family"])
        app = root.find(f"{APPX}Applications/{APPX}Application")
        self.assertEqual((app.get("Id"), app.get("EntryPoint"), app.get("Executable")),
                         (cfg["app_id"], "Windows.FullTrustApplication", "mios-portal-home.exe"))
        ext = app.find(f"{APPX}Extensions/{UAP3}Extension")
        self.assertEqual(ext.get("Category"), "windows.appExtension")
        ae = ext.find(f"{UAP3}AppExtension")
        self.assertEqual((ae.get("Name"), ae.get("Id"), ae.get("PublicFolder")), ("windows.gamingApp", cfg["app_id"], "Public"))
        caps = root.find(f"{APPX}Capabilities")
        self.assertEqual([(c.tag, c.get("Name")) for c in caps],
                         [(f"{RESCAP}Capability", "runFullTrust"), (f"{RESCAP}Capability", "unvirtualizedResources"),
                          (f"{UAP4}CustomCapability", "Microsoft.appCategory.gamingHome_8wekyb3d8bbwe")])
        props = root.find(f"{APPX}Properties")
        self.assertEqual(props.findtext(f"{DESKTOP6}FileSystemWriteVirtualization"), "disabled")
        # Add-AppxPackage refuses the custom capability without CustomCapability.SCCD in the package root, even in
        # Developer Mode (measured 0x80073CF6 on the X570): the dev-catalog SCCD sits beside the manifest
        sccd = ET.parse(os.path.join(self.tmp, "CustomCapability.SCCD")).getroot()
        ns = "{http://schemas.microsoft.com/appx/2018/sccd}"
        self.assertEqual(sccd.tag, f"{ns}CustomCapabilityDescriptor")
        self.assertEqual([c.get("Name") for c in sccd.find(f"{ns}CustomCapabilities")], ["Microsoft.appCategory.gamingHome_8wekyb3d8bbwe"])
        self.assertEqual(sccd.find(f"{ns}AuthorizedEntities").get("AllowAny"), "true")
        self.assertEqual(sccd.findtext(f"{ns}Catalog"), "FFFF")
        self.assertEqual(props.findtext(f"{DESKTOP6}RegistryWriteVirtualization"), "disabled")
        self.assertEqual(root.find(f"{APPX}Resources/{APPX}Resource").get("Language"), "en-US")
        # negative: a config missing a field, or not the schema, is refused (exit 2) and writes no manifest
        os.remove(out)
        for over in ({"aumid": ""}, {"schema": "other/1"}):
            path, _ = self.config(**over)
            r = run_pwsh(["-ConfigPath", path, "-RenderManifestTo", out])
            self.assertEqual(r.returncode, 2, r.stdout + r.stderr)
            self.assertFalse(os.path.exists(out))

    def test_positive_config_makes_the_portal_the_gaming_home_and_negative(self):
        _, cfg = self.config()
        self.assertTrue(cfg["set_home"])
        self.assertTrue(cfg["portal_shell"])
        self.assertFalse(cfg["start_on_startup"])
        # without the Portal shell, the home can boot into Xbox mode
        m = copy.deepcopy(self.merged)
        m["windows"]["xbox"]["portal_home"]["portal_shell"] = False
        m["windows"]["xbox"]["xbox"]["start_on_startup"] = True
        framed = R.portal_home_config(self.render(m)["portal_home"], R.read_portal_pack(P.FX.portal_pack_inputs(self.tmp)))
        self.assertTrue(framed["start_on_startup"])
        self.assertFalse(framed["portal_shell"])
        # negative: the Portal shell together with booting into Xbox mode is refused (Xbox mode would cover the shell)
        m["windows"]["xbox"]["portal_home"]["portal_shell"] = True
        with self.assertRaises(R.SpecError):
            self.render(m)
        # negative: with the Xbox app as the home, the package is still registered but never made the home
        m = copy.deepcopy(self.merged)
        m["windows"]["xbox"]["xbox"]["home_app"] = "Microsoft.GamingApp_8wekyb3d8bbwe!Microsoft.Xbox.App"
        doc = self.render(m)
        other = R.portal_home_config(doc["portal_home"], R.read_portal_pack(P.FX.portal_pack_inputs(self.tmp)))
        self.assertFalse(other["set_home"])
        self.assertFalse(other["start_on_startup"])
        m["windows"]["xbox"]["xbox"]["start_on_startup"] = False
        m["windows"]["xbox"]["xbox"]["home_app"] = self.doc["portal_home"]["aumid"]
        quiet = R.portal_home_config(self.render(m)["portal_home"], R.read_portal_pack(P.FX.portal_pack_inputs(self.tmp)))
        self.assertTrue(quiet["set_home"])
        self.assertFalse(quiet["start_on_startup"])

    def test_positive_home_is_a_bare_kiosk_portal_with_the_palette_and_negative(self):
        _, cfg = self.config()
        self.assertEqual(cfg["portal_args"][-1], "--kiosk")
        self.assertEqual(cfg["companions"], [{"aumid": "Microsoft.CommandPalette.Dev_8wekyb3d8bbwe!App", "args": "--mios-primary"}])
        self.assertTrue(cfg["xbox_autostart_off"])
        pack = lambda: R.read_portal_pack(P.FX.portal_pack_inputs(self.tmp))
        # negative: kiosk off keeps the framed Portal; the Xbox app as home never removes its autostart
        m = copy.deepcopy(self.merged)
        m["windows"]["xbox"]["portal_home"]["kiosk"] = False
        self.assertNotIn("--kiosk", R.portal_home_config(self.render(m)["portal_home"], pack())["portal_args"])
        m["windows"]["xbox"]["xbox"]["home_app"] = "Microsoft.GamingApp_8wekyb3d8bbwe!Microsoft.Xbox.App"
        self.assertFalse(R.portal_home_config(self.render(m)["portal_home"], pack())["xbox_autostart_off"])
        # negative: a companion that is not an AUMID is refused
        m = copy.deepcopy(self.merged)
        m["windows"]["xbox"]["portal_home"]["companions"] = [{"aumid": "notepad.exe"}]
        with self.assertRaises(R.SpecError):
            self.render(m)

    def test_positive_launcher_and_guard_keep_the_home_and_negative(self):
        with open(REGISTER_PS1, encoding="utf-8") as fh:
            src = fh.read()
        # the launcher config carries the companions; the home activates them after starting or focusing the Portal
        self.assertIn("companions = $companions", src)
        cs = open(os.path.join(os.path.dirname(REGISTER_PS1), "mios-portal-home.cs"), encoding="utf-8").read()
        main = cs[cs.index("private static int Main()"):cs.index("private static Config Load()")]
        self.assertLess(main.index("Start(cfg);"), main.index("StartCompanions(cfg);"))
        self.assertLess(main.index("StartCompanions(cfg);"), main.index("WaitForPortal(cfg.Exe);"))
        # the user guard watches for the session; the Xbox autostart goes only when the config says so
        guard = src[src.index("function Install-HomeGuard"):src.index("$cfg = Read-Config")]
        self.assertIn('"--headless powershell.exe $arg -Watch"', guard)
        self.assertIn("-Execute $conhost", guard)
        # every desktop-session task in the image runs PowerShell under conhost --headless (Windows Terminal as the
        # default console turns -WindowStyle Hidden into a maximized window over the Portal home); SYSTEM tasks do not
        ans = open(os.path.join(P.ROOT, "usr", "libexec", "mios", "win", "xbox", "answer.py"), encoding="utf-8").read()
        self.assertIn("-Stage Hydrate' -f $PsExe, $Prov)", ans)
        self.assertIn("New-ScheduledTaskAction -Execute $ConhostExe -Argument ('--headless", ans)
        self.assertIn('if target.lower().endswith(".ps1") and tk["run_as"] == "desktop":', ans)
        self.assertIn("ExecutionTimeLimit ([TimeSpan]::Zero)", guard)
        rx = src[src.index("function Remove-XboxAutostart"):src.index("function Install-HomeGuard")]
        self.assertLess(rx.index("xbox_autostart_off"), rx.index("Remove-ItemProperty"))
        self.assertLess(rx.index("xbox-autostart-removed.json"), rx.index("Remove-ItemProperty"))
        tail = src[src.rindex("if ($HomeOnly)"):]
        self.assertLess(tail.index("while ($Watch)"), tail.index("exit 0"))

    def test_positive_portal_shell_overrides_a_policy_shell_and_negative(self):
        with open(REGISTER_PS1, encoding="utf-8") as fh:
            src = fh.read()
        fn = src[src.index("function Set-PortalShell"):src.index("# The MiOS command palette as the only palette")]
        # the per-user Winlogon Shell runs the shell script from home_dir under conhost --headless
        self.assertIn("Set-ItemProperty -LiteralPath $wk -Name Shell -Value $cmd", fn)
        self.assertIn("--headless", src[src.index("function Get-PortalShellCommand"):src.index("function Set-PortalShell")])
        # a per-user policy Shell wins over Winlogon\Shell (it kept the X570 on Explorer): recorded, then removed
        self.assertLess(fn.index("policy-shell-removed.json"), fn.index("Remove-ItemProperty -LiteralPath $pk -Name Shell"))
        self.assertIn("Software\\Microsoft\\Windows\\CurrentVersion\\Policies\\System", src)
        self.assertIn("StartupToGamingHome -Value 0", fn)
        # negative: an admin run for the desktop user never writes the admin's own HKCU; SYSTEM writes no user shell
        hive = src[src.index("function Get-DesktopHive"):src.index("function Get-PortalShellCommand")]
        self.assertLess(hive.index("HKEY_USERS"), hive.index("return 'HKCU:'"))
        self.assertLess(hive.index("IsSystem"), hive.index("return 'HKCU:'"))
        # the shell script: HKCU Run first, the Portal home in a loop, Explorer only after three quick exits
        body = src[src.index("$ShellScriptBody = @'"):src.index("'@", src.index("$ShellScriptBody = @'"))]
        self.assertLess(body.index("CurrentVersion\\Run"), body.index("while ($true)"))
        self.assertLess(body.index("$fails -ge 3"), body.index("explorer.exe"))
        # it runs only once per run (never every watch cycle) and Unregister gives Explorer back
        self.assertIn("Set-MiOSPalette $c; Set-PortalShell $c", src)
        self.assertIn("([string]$item.Shell).Contains($ShellScriptName)", src)

    def test_negative_registry_keys_are_never_recreated_empty(self):
        # New-Item -Force on an existing registry key deletes every value and subkey (measured on the X570: HKCU
        # GamingConfiguration emptied). Every registry New-Item is guarded by Test-Path and never forced.
        import re as _re
        with open(REGISTER_PS1, encoding="utf-8") as fh:
            src = fh.read()
        for line in src.splitlines():
            if _re.search(r"\bNew-Item\s", line) and "-ItemType Directory" not in line and not line.lstrip().startswith("#"):
                self.assertNotIn("-Force", line, line)
                self.assertIn("if (-not (Test-Path -LiteralPath", line, line)
        body = src[src.index("function Set-GamingHome"):src.index("function Remove-XboxAutostart")]
        self.assertIn("PSObject.Properties['GamingHomeApp']", body)
        self.assertIsNone(_re.search(r"Get-ItemProperty[^\n]*-Name GamingHomeApp", body))

    def test_positive_xbox_startup_task_and_guard_user_and_negative(self):
        with open(REGISTER_PS1, encoding="utf-8") as fh:
            src = fh.read()
        rx = src[src.index("function Remove-XboxAutostart"):src.index("function Install-HomeGuard")]
        # only an enabled (State 2) startup task is turned off, after it is recorded
        self.assertIn("[int]$st.State -ne 2) { continue }", rx)
        self.assertLess(rx.index("xbox-autostart-removed.json", rx.index("SystemAppData")), rx.index("-Name State -Value 1"))
        guard = src[src.index("function Install-HomeGuard"):src.index("$cfg = Read-Config")]
        self.assertIn("$user = Resolve-GuardUser", guard)
        # the SYSTEM guard runs an administrators-only copy, never the caller's (possibly user-writable) script
        sysblk = guard[guard.index("if (Test-Elevated)"):]
        self.assertLess(sysblk.index("Copy-Item -LiteralPath $self"), sysblk.index("-User 'SYSTEM'"))
        self.assertIn("-File \"{0}\" -ConfigPath \"{1}\" -HomeOnly' -f $sysScript, $sysConfig", sysblk)
        self.assertNotIn("$self, $ConfigPath", sysblk)
        # -GuardOnly sets the home and the guards and exits before any layout or registration
        tail = src[src.rindex("$cfg = Read-Config"):]
        self.assertLess(tail.index("if ($GuardOnly)"), tail.index("Install-Layout $cfg"))
        self.assertLess(tail.index("if ($GuardOnly)"), tail.index("Register-Package $cfg"))

    def _run_guard(self, args, elevated=True, existing="S-1-5-21-1000", caller="S-1-5-21-2000", body=None):
        # Execute the real dispatch and task construction with OS boundaries mocked. No registry, packages,
        # scheduled tasks or Windows profile files are touched; the temporary script runs under Linux pwsh too.
        with open(REGISTER_PS1, encoding="utf-8") as fh:
            src = fh.read()
        head, tail = src.rsplit("$cfg = Read-Config", 1)
        mocks = r"""
$env:SystemRoot = '/fixture/windows'
$env:ProgramFiles = '/fixture/programs'
function Test-Elevated { return __ELEVATED__ }
function Get-CallerIdentity { return [pscustomobject]@{ Name = 'fixture-caller'; IsSystem = $false; User = [pscustomobject]@{ Value = '__CALLER__' } } }
function Get-AccountSid([string]$Account) { if ($Account -eq 'fixture-caller') { return '__CALLER__' }; return $Account }
function Get-ScheduledTask { param($TaskPath, $TaskName, $ErrorAction)
    if ('__EXISTING__') { return [pscustomobject]@{ Principal = [pscustomobject]@{ UserId = '__EXISTING__' } } }
}
function Read-Config { return [pscustomobject]@{ name = 'MiOS.PortalHome'; aumid = 'fixture!App'; home_dir = '/fixture/home'; set_home = $true; xbox_autostart_off = $true; palette = [pscustomobject]@{ stock_packages = @('fixture-stock') }; portal_shell = $false } }
function Assert-DeveloperMode { 'DEVELOPER' }
function Install-Layout($c) { 'LAYOUT' }
function Register-Package($c) { 'PACKAGE' }
function Set-GamingHome($c) { 'HOME-CALLER=' + (Test-DesktopCaller) }
function New-ScheduledTaskAction { param($Execute, $Argument) return [pscustomobject]@{ Execute = $Execute; Argument = $Argument } }
function New-ScheduledTaskSettingsSet { param($ExecutionTimeLimit, $MultipleInstances, [switch]$AllowStartIfOnBatteries, [switch]$DontStopIfGoingOnBatteries) return @{} }
function New-ScheduledTaskTrigger { param([switch]$AtLogOn, [switch]$AtStartup, $User) return [pscustomobject]@{ User = $User } }
function Register-ScheduledTask { param($TaskPath, $TaskName, $Action, $Settings, [switch]$Force, $Trigger, $User, $RunLevel)
    if ($User -ne 'SYSTEM' -and $Trigger.User -ne $User) { throw 'trigger principal mismatch' }
    if ($Action.Argument -notmatch '-HomeOnly' -or $Action.Argument -match '-GuardUser') { throw 'guard must run in its own user context' }
    [Console]::WriteLine('TASK=' + $User + ':' + $RunLevel)
}
function New-Item { param($ItemType, [switch]$Force, $Path) }
function Copy-Item { param($LiteralPath, $Destination, [switch]$Force) }
""".replace("__ELEVATED__", "$true" if elevated else "$false").replace("__EXISTING__", existing).replace("__CALLER__", caller)
        if body is not None:
            # For the per-user-effects check, use the real Set-GamingHome too.
            mocks = mocks.replace("function Set-GamingHome($c) { 'HOME-CALLER=' + (Test-DesktopCaller) }", "")
        script = os.path.join(self.tmp, "mios-guard-test.ps1")
        with open(script, "w", encoding="utf-8") as fh:
            fh.write(head + mocks + (body if body is not None else "$cfg = Read-Config" + tail))
        return subprocess.run([PWSH, "-NoProfile", "-NonInteractive", "-File", script,
                               "-ConfigPath", "/fixture/config.json", *args], capture_output=True, text=True, timeout=30)

    @unittest.skipUnless(PWSH, "pwsh not on PATH")
    def test_guard_maintenance_preserves_desktop_and_refuses_ambiguous_admin(self):
        for args in (["-InstallGuard"], ["-RegisterOnly", "-SetHome", "-InstallGuard"]):
            with self.subTest(args=args):
                out = self._run_guard(args)
                self.assertEqual(out.returncode, 2, out.stdout + out.stderr)
                self.assertIn("Use -GuardOnly", out.stderr)
                for mutation in ("LAYOUT", "PACKAGE", "HOME-CALLER=", "TASK="):
                    self.assertNotIn(mutation, out.stdout)
        # Maintenance preserves the prior desktop SID; explicit selection works without an existing guard.
        for args, existing, want in [(["-GuardOnly"], "S-1-5-21-1000", "S-1-5-21-1000"),
                                      (["-GuardOnly", "-GuardUser", "S-1-5-21-3000"], "", "S-1-5-21-3000")]:
            out = self._run_guard(args, existing=existing)
            self.assertEqual(out.returncode, 0, out.stdout + out.stderr)
            self.assertIn("TASK=" + want + ":Limited", out.stdout)
            self.assertIn("TASK=SYSTEM:Highest", out.stdout)
            self.assertIn("HOME-CALLER=False", out.stdout)
            self.assertNotIn("PACKAGE", out.stdout)
            self.assertNotIn("LAYOUT", out.stdout)
        for existing in ("", "S-1-5-18"):
            out = self._run_guard(["-GuardOnly"], existing=existing)
            self.assertEqual(out.returncode, 2, out.stdout + out.stderr)
            self.assertNotIn("TASK=", out.stdout)
            self.assertNotIn("HOME-CALLER=", out.stdout)

    @unittest.skipUnless(PWSH, "pwsh not on PATH")
    def test_guard_desktop_hydration_and_other_user_refusal(self):
        out = self._run_guard(["-RegisterOnly", "-SetHome", "-InstallGuard"], elevated=False, caller="S-1-5-21-1000")
        self.assertEqual(out.returncode, 0, out.stdout + out.stderr)
        self.assertIn("PACKAGE", out.stdout)
        self.assertIn("HOME-CALLER=True", out.stdout)
        self.assertIn("TASK=S-1-5-21-1000:Limited", out.stdout)
        self.assertNotIn("TASK=SYSTEM", out.stdout)
        self.assertNotIn("LAYOUT", out.stdout)
        out = self._run_guard(["-GuardOnly", "-GuardUser", "S-1-5-21-3000"], elevated=False)
        self.assertEqual(out.returncode, 2, out.stdout + out.stderr)
        self.assertNotIn("TASK=", out.stdout)
        self.assertNotIn("HOME-CALLER=", out.stdout)

    @unittest.skipUnless(PWSH, "pwsh not on PATH")
    def test_guard_admin_leaves_own_profile_alone(self):
        # Actual per-user helpers must return before any profile or AppX access for a different desktop principal.
        # Gaming home maintenance may inspect HKLM; it must not even read the admin's HKCU.
        body = r"""
function Test-HomeHealthy($c, [bool]$Machine) { if (-not $Machine) { throw 'wrong-user package probe' }; return $true }
function Test-Path { param($LiteralPath) return $true }
function Get-ItemProperty { param($LiteralPath, $ErrorAction)
    if ($LiteralPath -notlike 'HKLM:*') { throw 'wrong-user registry read' }
    return [pscustomobject]@{ GamingHomeApp = 'fixture!App' }
}
function Get-AppxPackage { throw 'wrong-user package access' }
function Get-Content { throw 'wrong-user profile access' }
$GuardUser = Resolve-GuardUser
Set-GamingHome (Read-Config)
'PROFILE-UNTOUCHED'
"""
        out = self._run_guard([], body=body)
        self.assertEqual(out.returncode, 0, out.stdout + out.stderr)
        self.assertIn("PROFILE-UNTOUCHED", out.stdout)
        # Control: the same path must reach HKCU when the caller actually owns the desktop guard.
        out = self._run_guard([], caller="S-1-5-21-1000", body=body)
        self.assertNotEqual(out.returncode, 0)
        self.assertIn("wrong-user package probe", out.stderr)

    def _run_palette(self, cfg_palette, stock, extra_pt=None):
        src = open(REGISTER_PS1, encoding="utf-8").read()
        fn = src[src.index("function Set-MiOSPalette"):src.index("# The Xbox app's sign-in autostart")]
        root = tempfile.mkdtemp(dir=self.tmp)
        fam = cfg_palette["family"] if cfg_palette else "Microsoft.CommandPalette.Dev_8wekyb3d8bbwe"
        os.makedirs(os.path.join(root, "Packages", fam, "LocalState"))
        os.makedirs(os.path.join(root, "Microsoft", "PowerToys"))
        with open(os.path.join(root, "Microsoft", "PowerToys", "settings.json"), "w") as f:
            json.dump(extra_pt or {"enabled": {"CmdPal": True, "FancyZones": True}, "theme": "dark"}, f)
        with open(os.path.join(root, "Packages", fam, "LocalState", "settings.json"), "w") as f:
            json.dump({"Hotkey": {"win": True, "ctrl": False, "alt": True, "shift": False, "code": 32, "key": ""}, "Other": 7}, f)
        cfgjson = json.dumps({"palette": cfg_palette}).replace("'", "''")
        ps = "$ErrorActionPreference = 'Stop'\nSet-StrictMode -Version 2.0\nfunction Test-DesktopCaller { return $true }\n$removed = [Collections.Generic.List[string]]::new()\n" + \
            "function Get-AppxPackage { param([string]$Name, $ErrorAction) foreach ($p in $script:stock) { if ($p.n -eq $Name) { [pscustomobject]@{ PackageFullName = $p.full; PackageFamilyName = $p.fam } } } }\n" + \
            "function Remove-AppxPackage { param([string]$Package, $ErrorAction) $removed.Add($Package) }\n" + \
            "$script:stock = ConvertFrom-Json '" + json.dumps(stock).replace("'", "''") + "'\n" + fn + \
            "\n$env:LOCALAPPDATA = '" + root + "'\n$c = ConvertFrom-Json '" + cfgjson + "'\nSet-MiOSPalette $c\n'REMOVED=' + ($removed -join ',')\n"
        script = os.path.join(root, "t.ps1")
        open(script, "w").write(ps)
        out = subprocess.run([PWSH, "-NoProfile", "-File", script], capture_output=True, text=True, timeout=120)
        pt = json.load(open(os.path.join(root, "Microsoft", "PowerToys", "settings.json")))
        pal = json.load(open(os.path.join(root, "Packages", fam, "LocalState", "settings.json")))
        return out, pt, pal

    @unittest.skipUnless(PWSH, "pwsh not on PATH")
    def test_positive_mios_palette_is_the_only_palette_and_negative(self):
        _, cfg = self.config()
        pal_cfg = cfg["palette"]
        self.assertEqual(pal_cfg["hotkey"], {"win": True, "ctrl": False, "alt": False, "shift": False, "code": 32})
        stock = [{"n": "Microsoft.CommandPalette", "full": "Microsoft.CommandPalette_0.14_x64__8wekyb3d8bbwe", "fam": "Microsoft.CommandPalette_8wekyb3d8bbwe"},
                 {"n": "Microsoft.CommandPalette", "full": "Microsoft.CommandPalette.Dev_0.0.1.0_x64__8wekyb3d8bbwe", "fam": pal_cfg["family"]}]
        out, pt, pal = self._run_palette(pal_cfg, stock)
        self.assertEqual(out.returncode, 0, out.stderr)
        # the stock package goes, the MiOS palette's own family never does
        self.assertIn("REMOVED=Microsoft.CommandPalette_0.14_x64__8wekyb3d8bbwe\n", out.stdout)
        self.assertNotIn("Dev_0.0.1.0", out.stdout.split("REMOVED=")[1])
        self.assertIs(pt["enabled"]["CmdPal"], False)
        self.assertIs(pt["enabled"]["FancyZones"], True)
        self.assertEqual(pt["theme"], "dark")
        self.assertEqual(pal["Hotkey"], {"win": True, "ctrl": False, "alt": False, "shift": False, "code": 32, "key": ""})
        self.assertIs(pal["UseLowLevelGlobalHotkey"], True)
        self.assertEqual(pal["Other"], 7)
        # negative: no palette block (the Xbox app as home) changes nothing
        out, pt, pal = self._run_palette(None, stock)
        self.assertIn("REMOVED=\n", out.stdout)
        self.assertIs(pt["enabled"]["CmdPal"], True)
        self.assertIs(pal["Hotkey"]["alt"], True)
        # negative: the stock list may never name the MiOS palette's own package
        m = copy.deepcopy(self.merged)
        m["windows"]["xbox"]["portal_home"]["palette_stock_packages"] = ["Microsoft.CommandPalette.Dev"]
        with self.assertRaises(R.SpecError):
            self.render(m)
        m["windows"]["xbox"]["xbox"]["home_app"] = "Microsoft.GamingApp_8wekyb3d8bbwe!Microsoft.Xbox.App"
        m["windows"]["xbox"]["portal_home"]["palette_stock_packages"] = ["Microsoft.CommandPalette"]
        self.assertIsNone(R.portal_home_config(self.render(m)["portal_home"], R.read_portal_pack(P.FX.portal_pack_inputs(self.tmp)))["palette"])

    def test_positive_register_script_guards_the_home_and_negative(self):
        with open(REGISTER_PS1, encoding="utf-8") as fh:
            src = fh.read()
        body = src[src.index("function Set-GamingHome"):src.index("function Install-HomeGuard")]
        # the home is written only when the config makes this package the home and the package is healthy,
        # HKLM only from an elevated process, and never into SYSTEM's own HKCU
        self.assertLess(body.index("set_home"), body.index("Set-ItemProperty"))
        self.assertLess(body.index("Test-HomeHealthy"), body.index("Set-ItemProperty"))
        self.assertIn("if ($elevated) { $hives += 'HKLM' }", body)
        self.assertIn("IsSystem", body)
        guard = src[src.index("function Install-HomeGuard"):src.index("$cfg = Read-Config")]
        self.assertIn("-HomeOnly", guard)
        self.assertLess(guard.index("Test-Elevated"), guard.index("-User 'SYSTEM'"))
        tail = src[src.rindex("$cfg = Read-Config"):]
        # -HomeOnly returns before any layout or registration; -SetHome/-InstallGuard run after registering
        self.assertLess(tail.index("if ($HomeOnly)"), tail.index("Install-Layout $cfg"))
        self.assertLess(tail.index("Register-Package $cfg"), tail.index("if ($SetHome -and -not $LayoutOnly) { Set-GamingHome"))
        with open(os.path.join(P.ROOT, "usr", "share", "mios", "windows", "build", "MiOS-Xbox.Provision.ps1"), encoding="utf-8") as fh:
            self.assertIn("-RegisterOnly -SetHome -InstallGuard", fh.read())

    @unittest.skipUnless(PWSH, "pwsh not on PATH")
    def test_negative_register_refuses_without_developer_mode(self):
        path, cfg = self.config(home_dir=os.path.join(self.tmp, "home"))
        for extra in ([], ["-RegisterOnly"], ["-EnableDeveloperMode"]):   # no AppModelUnlock here; never elevated
            r = run_pwsh(["-ConfigPath", path, *extra])
            self.assertEqual(r.returncode, 3, r.stdout + r.stderr)
            self.assertIn("Developer Mode", r.stdout + r.stderr)
            self.assertFalse(os.path.exists(cfg["home_dir"]), "nothing is laid out before the refusal")
        with open(REGISTER_PS1, encoding="utf-8") as fh:
            src = fh.read()
        # static side: -EnableDeveloperMode writes the switch only when elevated, and the default path refuses first
        body = src[src.index("function Assert-DeveloperMode"):src.index("function Save-Logos")]
        self.assertLess(body.index("Test-Elevated"), body.index("New-ItemProperty"))
        tail = src[src.rindex("$cfg = Read-Config"):]
        self.assertLess(tail.index("Assert-DeveloperMode"), tail.index("Install-Layout $cfg"))
        self.assertTrue(src.startswith("# AI-hint: "))


if __name__ == "__main__":
    unittest.main()
