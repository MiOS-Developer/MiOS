#!/usr/bin/env python3
# AI-hint: Hermetic positive and negative controls for mios-portal-winpack (the Windows repack lane of the MiOS Portal): a SYNTHETIC Mozilla release (MAR of xz entries, browser/omni.ja in both the optimized and the plain zip layout) served from file:// product-details and archive URLs and a fake tailscale CLI on PATH; build+verify pass, brand strings/icons/chrome CSS rebranded, every untouched omni.ja entry byte-identical, the rendered install overlay (with the tree's Mica/Acrylic prefs) present, the identity files (browser/application.ini from [desktop.portal.gecko] with crash reporting off and no update URL, distribution.ini, channel-prefs.js = brand) and the manifest's -app-first arguments, the omit list absent, the Windows home URL derived from the MagicDNS suffix and written over every home_url pref and policy, manifest complete; negatives: tampered or extra app file, a planted [desktop.portal.gecko.windows].omit file (updater.exe), tampered identity files (browser/application.ini, distribution.ini, channel-prefs.js) or manifest arguments without -app, a release branding pref the MiOS branding file lacks (and a mutant that drops one), tampered manifest, recorded home or kept package, SHA256SUMS mismatch, product-details failure, missing Pillow, no tailscale CLI, an http --home-url, and mutants that leave the upstream brand strings or the local home in policies.json.
# AI-related: usr/libexec/mios/mios-portal-winpack, usr/libexec/mios/mios-portal-tree, usr/share/mios/mios.toml
# AI-functions: Release, Root, TestBuild, TestOptimizedLayout, TestNegatives, TestHome, TestBrandMutant, TestPolicyMutant, TestBrandingPrefsMutant
"""Builds go to throwaway directories; the repository is only read (the SSOT host layer is a temp file)."""

import hashlib
import importlib.machinery
import importlib.util
import io
import json
import lzma
import os
import re
import shutil
import struct
import subprocess
import sys
import tempfile
import tomllib
import unittest
import zipfile

HERE = os.path.dirname(os.path.abspath(__file__))
REPO = os.environ.get("MIOS_ROOT") or os.path.normpath(os.path.join(HERE, ".."))
TOOL = os.path.join(REPO, "usr/libexec/mios/mios-portal-winpack")
TREE = os.path.join(REPO, "src/mios-portal")
VERSION = "1.0"   # the synthetic release; never a real Firefox version

with open(os.path.join(REPO, "usr/share/mios/mios.toml"), "rb") as _fh:
    SSOT = tomllib.load(_fh)
GECKO = SSOT["desktop"]["portal"]["gecko"]
WIN = GECKO["windows"]
APP_NAME = SSOT["desktop"]["portal"]["builder"]["artifact_app_name"]
PKG_REL = WIN["package"].format(app=APP_NAME, version=VERSION)
UPSTREAM_WORDS = re.compile(r"Firefox|Mozilla")
SUFFIX = "tail0000.ts.net"          # the fake tailnet's MagicDNS suffix; never a real one
HOME = WIN["home_url_form"].format(label=WIN["home_service"], suffix=SUFFIX)
LOCAL_HOME = "http://localhost:%d/" % SSOT["ports"]["agent_pipe"]
POLICIES = "distribution/policies.json"
PREFS_JS = "browser/defaults/preferences/mios-portal.js"
APP_INI = "browser/application.ini"
DIST_INI = "distribution/distribution.ini"
CHANNEL_PREFS = "defaults/pref/channel-prefs.js"
MIOS_BRANDING = os.path.join(TREE, "src/browser/branding", GECKO["brand"], "pref/firefox-branding.js")
PREF_NAME = re.compile(r'^\s*pref\(\s*"([^"]+)"', re.M)


def sha(b):
    return hashlib.sha256(b).hexdigest()


def readb(path):
    with open(path, "rb") as fh:
        return fh.read()


def manifest(out):
    with open(os.path.join(out, "manifest.json"), encoding="utf-8") as fh:
        return json.load(fh)


def load_tree():
    os.environ["MIOS_THEME_ROOT"] = REPO
    loader = importlib.machinery.SourceFileLoader("mios_portal_tree_t", os.path.join(REPO, "usr/libexec/mios/mios-portal-tree"))
    spec = importlib.util.spec_from_loader("mios_portal_tree_t", loader)
    mod = importlib.util.module_from_spec(spec)
    loader.exec_module(mod)
    return mod


def png(w, h, colour):
    from PIL import Image
    buf = io.BytesIO()
    Image.new("RGBA", (w, h), colour).save(buf, format="PNG")
    return buf.getvalue()


FTL = (b"# upstream brand\n\n-brand-shorter-name = Firefox\n-brand-short-name = Firefox\n"
       b"-brand-shortcut-name = Firefox\n-brand-full-name = Mozilla Firefox\n-brand-product-name = Firefox\n"
       b"-vendor-short-name = Mozilla\ntrademarkInfo = Firefox and the Firefox logos are trademarks.\n")
PROPS = b"\nbrandShorterName=Firefox\nbrandShortName=Firefox\nbrandFullName=Mozilla Firefox\n"
# The release's firefox-branding.js as the package carries it (preprocessed): the pref names Firefox's official branding
# file defines; the values and URLs are placeholders.
UPSTREAM_BRANDING = "".join(f'pref("{n}", {v});\n' for n, v in (
    ("startup.homepage_override_url", '""'), ("startup.homepage_welcome_url", '"about:welcome"'),
    ("startup.homepage_welcome_url.additional", '""'), ("app.update.interval", "1"), ("app.update.promptWaitTime", "1"),
    ("app.update.url.manual", '"https://upstream.example/manual"'), ("app.update.url.details", '"https://upstream.example/notes"'),
    ("app.releaseNotesURL", '"https://upstream.example/rn"'), ("app.releaseNotesURL.aboutDialog", '"https://upstream.example/rn"'),
    ("app.releaseNotesURL.prompt", '"https://upstream.example/rn"'), ("app.update.checkInstallTime.days", "1"),
    ("app.update.badgeWaitTime", "1"), ("devtools.selfxss.count", "0"))).encode()
UPSTREAM_INI = (b"; This file is not used. If you modify it and want the application to use\n"
                b"; your modifications, move it under the browser/ subdirectory and start with\n"
                b"; the \"-app /path/to/browser/application.ini\" argument.\n"
                b"[App]\nVendor=Mozilla\nName=Firefox\nRemotingName=firefox\nVersion=1.0\nBuildID=20200101000000\n"
                b"SourceRepository=https://upstream.example/src\nID={00000000-0000-0000-0000-000000000000}\n\n"
                b"[Gecko]\nMinVersion=1.0\nMaxVersion=1.0\n\n[XRE]\nEnableProfileMigrator=1\n\n"
                b"[Crash Reporter]\nEnabled=1\nServerURL=https://upstream.example/submit\n\n"
                b"[AppUpdate]\nURL=https://upstream.example/update.xml\n")
UPSTREAM_CHANNEL = b'/* upstream */\n\npref("app.update.channel", "release");\n'
CSS = (b"/* upstream */\n\n@import url(\"chrome://browser/skin/a.css\");\n@import url(\"chrome://browser/skin/b.css\");\n\n"
       b":root,\nbody {\n  height: 100%;\n}\n")


def omni_entries():
    """(name, payload, compress) in file order: brand files, branding assets, chrome CSS and untouched entries."""
    return [
        ("chrome/browser/content/browser/browser.js", b"// untouched, deflated\n" * 200, zipfile.ZIP_DEFLATED),
        ("localization/en-US/branding/brand.ftl", FTL, zipfile.ZIP_STORED),
        ("localization/de/branding/brand.ftl", FTL, zipfile.ZIP_DEFLATED),
        ("chrome/en-US/locale/branding/brand.properties", PROPS, zipfile.ZIP_STORED),
        ("defaults/preferences/firefox-branding.js", UPSTREAM_BRANDING, zipfile.ZIP_STORED),
        ("chrome/browser/skin/classic/browser/browser-shared.css", CSS, zipfile.ZIP_DEFLATED),
        ("chrome/browser/content/branding/icon16.png", png(16, 16, (255, 113, 57, 255)), zipfile.ZIP_STORED),
        ("chrome/browser/content/branding/icon32.png", png(32, 32, (255, 113, 57, 255)), zipfile.ZIP_STORED),
        ("chrome/browser/content/branding/about.png", png(30, 20, (255, 113, 57, 255)), zipfile.ZIP_STORED),
        ("chrome/browser/content/branding/about-logo.svg",
         b'<svg xmlns="http://www.w3.org/2000/svg" width="512" height="512"><circle r="9"/></svg>', zipfile.ZIP_STORED),
        ("chrome/browser/content/branding/about-wordmark.svg",
         b'<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 172 42"><path d="M0 0"/></svg>', zipfile.ZIP_STORED),
        ("chrome/browser/content/branding/aboutDialog.css", b"#rightBox { margin: 0 }\n", zipfile.ZIP_STORED),
        ("chrome/browser/content/branding/document.ico", b"\x00\x00\x01\x00upstream-ico", zipfile.ZIP_STORED),
        ("modules/untouched.sys.mjs", b"export const x = 1;\n", zipfile.ZIP_STORED),
        ("res/untouched.bin", bytes(range(256)) * 64, zipfile.ZIP_DEFLATED),
    ]


def plain_zip(branding=None):
    buf = io.BytesIO()
    with zipfile.ZipFile(buf, "w") as z:
        for name, data, comp in omni_entries():
            if branding is not None and name == "defaults/preferences/firefox-branding.js":
                data = branding
            info = zipfile.ZipInfo(name, date_time=(2020, 1, 1, 0, 0, 0))
            info.compress_type = comp
            z.writestr(info, data)
    return buf.getvalue()


def optimize(data, preloaded):
    """Mozilla's optimized jar layout from a plain zip, written independently of the tool: u32 readahead,
    central directory (offsets shifted), end record with cdir offset 4, then the local entries."""
    e = data.rfind(b"PK\x05\x06")
    n, cd_size, cd_off = struct.unpack("<HII", data[e + 10:e + 20])
    cd, p, out, offs = data[cd_off:cd_off + cd_size], 0, io.BytesIO(), []
    shift = 4 + cd_size + 22
    while p < len(cd):
        nl, el, cl = struct.unpack("<HHH", cd[p + 28:p + 34])
        off = struct.unpack("<I", cd[p + 42:p + 46])[0]
        offs.append(off)
        out.write(cd[p:p + 42] + struct.pack("<I", off + shift) + cd[p + 46:p + 46 + nl + el + cl])
        p += 46 + nl + el + cl
    offs.sort()
    readahead = shift + offs[preloaded]
    eocd = struct.pack("<4sHHHHIIH", b"PK\x05\x06", 0, 0, n, n, cd_size, 4, 0)
    return struct.pack("<I", readahead) + out.getvalue() + eocd + data[:cd_off]


def deoptimize(data):
    """An optimized jar as a plain zip, so zipfile can open it: locals unchanged, the central directory
    appended at the end (offsets shifted back to the appended copy's frame)."""
    assert data[4:8] == b"PK\x01\x02", "not an optimized jar"
    p, cd, n = 4, io.BytesIO(), 0
    while data[p:p + 4] == b"PK\x01\x02":
        nl, el, cl = struct.unpack("<HHH", data[p + 28:p + 34])
        cd.write(data[p:p + 46 + nl + el + cl])
        p += 46 + nl + el + cl
        n += 1
    cdb = cd.getvalue()
    return data + cdb + struct.pack("<4sHHHHIIH", b"PK\x05\x06", 0, 0, n, n, len(cdb), len(data), 0)


def local_spans(zdata):
    """{name: local header + data bytes} of a plain zip, by its own central directory."""
    z = zipfile.ZipFile(io.BytesIO(zdata))
    infos = sorted(z.infolist(), key=lambda i: i.header_offset)
    e = zdata.rfind(b"PK\x05\x06")
    cd_off = struct.unpack("<I", zdata[e + 16:e + 20])[0]
    out = {}
    for k, i in enumerate(infos):
        end = infos[k + 1].header_offset if k + 1 < len(infos) else cd_off
        out[i.filename] = zdata[i.header_offset:end]
    return out


def mar(files):
    """A MAR (modules/libmar): "MAR1", BE index offset, xz entries, index of offset/length/flags/name."""
    body, index, off = io.BytesIO(), io.BytesIO(), 8
    for name, data in files:
        blob = lzma.compress(data, format=lzma.FORMAT_XZ)
        body.write(blob)
        index.write(struct.pack(">III", off, len(blob), 0o644) + name.encode() + b"\0")
        off += len(blob)
    idx = index.getvalue()
    return b"MAR1" + struct.pack(">I", off) + body.getvalue() + struct.pack(">I", len(idx)) + idx


class Release:
    """A synthetic release tree on disk, served as file:// product-details and archive URLs."""

    def __init__(self, base, omni, sums_ok=True, details=True):
        self.base = base
        self.files = [
            ("updatev3.manifest", b'type "complete"\nadd "firefox.exe"\n'),
            (APP_NAME + ".exe", b"MZ synthetic executable"),
            ("application.ini", UPSTREAM_INI),
            (CHANNEL_PREFS, UPSTREAM_CHANNEL),
            ("omni.ja", plain_zip()),
            ("browser/omni.ja", omni),
            ("xul.dll", os.urandom(4096)),
        ] + [(o, b"upstream " + o.encode()) for o in WIN["omit"]]
        self.package = mar(self.files)
        pd = os.path.join(base, "pd")
        os.makedirs(pd)
        if details:
            with open(os.path.join(pd, "firefox_versions.json"), "w") as fh:
                json.dump({"LATEST_FIREFOX_VERSION": VERSION}, fh)
        rel = os.path.join(base, "archive", "releases", VERSION)
        pkg = os.path.join(rel, *PKG_REL.split("/"))
        os.makedirs(os.path.dirname(pkg))
        with open(pkg, "wb") as fh:
            fh.write(self.package)
        digest = sha(self.package) if sums_ok else sha(b"something else")
        with open(os.path.join(rel, "SHA256SUMS"), "w") as fh:
            fh.write(f"{sha(b'x')}  linux-x86_64/other.tar.xz\n{digest}  {PKG_REL}\n")
        self.host = os.path.join(base, "host.toml")
        self.write_host()
        # PATH holds only a fake tailscale CLI (the real one on this machine is never asked); bin-none holds nothing.
        self.bin = fake_tailscale(os.path.join(base, "bin"), {"MagicDNSSuffix": SUFFIX + "."})
        self.no_bin = os.path.join(base, "bin-none")
        os.makedirs(self.no_bin)

    def write_host(self, extra=""):
        with open(self.host, "w") as fh:
            fh.write("[desktop.portal.builder]\n"
                     f"product_details_url = {json.dumps('file://' + os.path.join(self.base, 'pd'))}\n"
                     f"archive_url = {json.dumps('file://' + os.path.join(self.base, 'archive'))}\n"
                     "[tailscale.status]\n"
                     f"windows_cli = {json.dumps(os.path.join(self.base, 'no-windows-host', 'tailscale.exe'))}\n"
                     + extra)

    def env(self, **extra):
        env = {k: v for k, v in os.environ.items() if not k.startswith("MIOS_") and k.upper() != "PROGRAMFILES"}
        env.update(MIOS_VENDOR_TOML=os.path.join(REPO, "usr/share/mios/mios.toml"), MIOS_HOST_TOML=self.host,
                   MIOS_USER_TOML=os.path.join(self.base, "nonexistent-user.toml"), MIOS_RESOLVER_NATIVE="0",
                   PATH=self.bin)
        env.update(extra)
        return env

    def run(self, *args, tool=TOOL, python=("-I",), **extra):
        return subprocess.run([sys.executable, *python, tool, *args, "--root", REPO], capture_output=True,
                              text=True, env=self.env(**extra), timeout=600)


def fake_tailscale(d, status, rc=0):
    """A tailscale CLI that answers `status --json` with `status` (and nothing else)."""
    os.makedirs(d, exist_ok=True)
    p = os.path.join(d, "tailscale")
    with open(p, "w") as fh:
        fh.write(f"#!{sys.executable}\nimport sys\n"
                 f"if sys.argv[1:] != ['status', '--json']: sys.exit(9)\n"
                 f"sys.stdout.write({json.dumps(json.dumps(status))})\nsys.exit({rc})\n")
    os.chmod(p, 0o755)
    return d


def assert_windows_home(tc, app, url):
    """Every home_url pref and policy of the Windows app folder says url; nothing there is left on the local home."""
    with open(os.path.join(app, "browser/defaults/preferences", WIN["prefs_file"]), encoding="utf-8") as fh:
        prefs = fh.read()
    tc.assertIn(f'pref("browser.startup.homepage", {json.dumps(url)});', prefs)
    with open(os.path.join(TREE, "src/browser/branding", GECKO["brand"], "pref/firefox-branding.js"),
              encoding="utf-8") as fh:
        for name in re.findall(r'pref\("([^"]+)", ' + re.escape(json.dumps(LOCAL_HOME)) + r"\);", fh.read()):
            tc.assertIn(f'pref({json.dumps(name)}, {json.dumps(url)});', prefs)
    with open(os.path.join(app, POLICIES), encoding="utf-8") as fh:
        pol = json.load(fh)
    tc.assertEqual(pol["policies"]["Homepage"]["URL"], url)
    if url != LOCAL_HOME:
        tc.assertNotIn(json.dumps(LOCAL_HOME), json.dumps(pol), "policies.json still points at the local home")
    return prefs, pol


def assert_backdrop(tc, prefs):
    """The tree's mios-portal.js carries the Windows backdrop prefs from [desktop.portal.gecko.windows]."""
    tc.assertIn(f'pref("widget.windows.mica", {str(WIN["mica"]).lower()});', prefs)
    tc.assertIn(f'pref("widget.windows.mica.toplevel-backdrop", {WIN["backdrop"]});', prefs)


def parse_ini(data):
    """{section: {key: value}} of an INI file, independently of the tool (configparser, case kept, no interpolation)."""
    import configparser
    cp = configparser.ConfigParser(interpolation=None, strict=True, comment_prefixes=(";", "#"))
    cp.optionxform = str
    cp.read_string(data.decode("utf-8") if isinstance(data, bytes) else data)
    return {sec: dict(cp[sec]) for sec in cp.sections()}


def assert_identity_ini(tc, data):
    """browser/application.ini: the SSOT identity, crash reporting off, no update URL, the release's ID/versions kept."""
    ini, up = parse_ini(data), parse_ini(UPSTREAM_INI)
    tc.assertEqual(ini["App"]["Vendor"], GECKO["vendor"])
    tc.assertEqual(ini["App"]["Name"], GECKO["name"])
    tc.assertEqual(ini["App"]["RemotingName"], GECKO["binary"])
    for k in ("ID", "Version", "BuildID", "SourceRepository"):
        tc.assertEqual(ini["App"][k], up["App"][k], k)
    tc.assertEqual(ini["Gecko"], up["Gecko"])
    tc.assertEqual(ini["XRE"], up["XRE"])
    tc.assertEqual(ini["Crash Reporter"], {"Enabled": "0"})
    tc.assertNotIn("AppUpdate", ini)


def assert_arguments(tc, args):
    """-app <install_dir>\\browser\\application.ini FIRST (nsBrowserApp.cpp reads -app only as argv[1]), then the profile."""
    tc.assertEqual(args, ["-app", WIN["install_dir"] + "\\browser\\application.ini", "-profile", WIN["profile_dir"]])


def assert_distribution(tc, data, version):
    tc.assertEqual(parse_ini(data), {"Global": {"id": GECKO["app_id"], "version": version, "about": GECKO["name"]}})


def assert_channel(tc, data):
    text = data.decode("utf-8")
    tc.assertEqual(re.findall(r'^pref\("([^"]+)",\s*"([^"]*)"\);$', text, re.M), [("app.update.channel", GECKO["brand"])])


def assert_omitted(tc, app):
    for o in WIN["omit"]:
        tc.assertFalse(os.path.lexists(os.path.join(app, *o.split("/"))), f"{o} is in the app folder")


def read_omni(path):
    with open(path, "rb") as fh:
        data = fh.read()
    plain = deoptimize(data) if data[4:8] == b"PK\x01\x02" else data
    return data, plain, zipfile.ZipFile(io.BytesIO(plain))


def assert_rebranded(tc, z):
    """The brand files say the SSOT's name/short_name/vendor and never the upstream's."""
    want = {"-brand-shorter-name": GECKO["short_name"], "-brand-short-name": GECKO["name"],
            "-brand-full-name": GECKO["name"], "-vendor-short-name": GECKO["vendor"]}
    for name in ("localization/en-US/branding/brand.ftl", "localization/de/branding/brand.ftl"):
        text = z.read(name).decode()
        tc.assertIsNone(UPSTREAM_WORDS.search(text), f"{name} still names the upstream: {text}")
        for term, value in want.items():
            tc.assertIn(f"{term} = {value}\n", text)
    props = z.read("chrome/en-US/locale/branding/brand.properties").decode()
    tc.assertIsNone(UPSTREAM_WORDS.search(props), props)
    tc.assertIn(f"brandShorterName={GECKO['short_name']}\n", props)
    tc.assertIn(f"brandFullName={GECKO['name']}\n", props)


class Base(unittest.TestCase):
    optimized = False

    @classmethod
    def setUpClass(cls):
        cls.tmp = tempfile.mkdtemp(prefix="winpack-test-")
        omni = plain_zip()
        cls.source_omni = optimize(omni, 3) if cls.optimized else omni
        cls.rel = Release(os.path.join(cls.tmp, "rel"), cls.source_omni)
        cls.out = os.path.join(cls.tmp, "out")
        cls.build = cls.rel.run("build", "--out", cls.out)

    @classmethod
    def tearDownClass(cls):
        shutil.rmtree(cls.tmp, ignore_errors=True)


class TestBuild(Base):
    def test_build_and_verify_pass(self):
        self.assertEqual(self.build.returncode, 0, self.build.stderr)
        v = self.rel.run("verify", "--dir", self.out)
        self.assertEqual(v.returncode, 0, v.stderr)
        self.assertIn("verify:", v.stdout)

    def test_package_files_and_layout(self):
        app = os.path.join(self.out, "app")
        for name, data in self.rel.files:
            p = os.path.join(app, *name.split("/"))
            if name == "updatev3.manifest" or name in WIN["omit"]:
                self.assertFalse(os.path.exists(p), f"{name} is not an install file of the Portal")
            elif name not in ("browser/omni.ja", CHANNEL_PREFS):
                with open(p, "rb") as fh:
                    self.assertEqual(fh.read(), data, name)
        self.assertTrue(os.path.isfile(os.path.join(self.out, "package", PKG_REL.rsplit("/", 1)[-1])))
        self.assertEqual(sorted(os.listdir(self.out)), ["app", "manifest.json", "package"])

    def test_brand_strings_icons_css(self):
        _raw, _plain, z = read_omni(os.path.join(self.out, "app/browser/omni.ja"))
        self.assertIsNone(z.testzip())
        assert_rebranded(self, z)
        tree = load_tree()
        icons = tree.derive_icons(os.path.join(REPO, GECKO["icon_source"]))
        self.assertEqual(z.read("chrome/browser/content/branding/icon16.png"), icons["logo16.png"])
        self.assertEqual(z.read("chrome/browser/content/branding/icon32.png"), icons["logo32.png"])
        about = z.read("chrome/browser/content/branding/about.png")
        self.assertEqual(struct.unpack(">II", about[16:24]), (30, 20))
        self.assertNotEqual(about, dict((n, d) for n, d, _ in omni_entries())["chrome/browser/content/branding/about.png"])
        self.assertIn(b"data:image/png;base64,", z.read("chrome/browser/content/branding/about-logo.svg"))
        self.assertIn(GECKO["name"].encode(), z.read("chrome/browser/content/branding/about-wordmark.svg"))
        self.assertEqual(z.read("chrome/browser/content/branding/document.ico"), icons["firefox.ico"])
        with open(os.path.join(TREE, "src/browser/branding", GECKO["brand"], "pref/firefox-branding.js"), "rb") as fh:
            self.assertEqual(z.read("defaults/preferences/firefox-branding.js"), fh.read())
        css = z.read("chrome/browser/skin/classic/browser/browser-shared.css").decode()
        with open(os.path.join(TREE, "src/browser/themes/custom/shared/shared.inc.css"), encoding="utf-8") as fh:
            inc = fh.read().rstrip("\n")
        self.assertIn(inc, css)
        self.assertLess(css.index('@import url("chrome://browser/skin/b.css");'), css.index(inc))
        self.assertLess(css.index(inc), css.index(":root,"))
        for size in (16, 32, 48):
            with open(os.path.join(self.out, f"app/browser/chrome/icons/default/default{size}.png"), "rb") as fh:
                self.assertEqual(fh.read(), icons[f"logo{size}.png"])
        with open(os.path.join(self.out, f"app/browser/chrome/icons/default/{WIN['window_icon']}.ico"), "rb") as fh:
            self.assertEqual(fh.read(), icons["firefox.ico"])

    def test_untouched_entries_byte_identical(self):
        raw, plain, z = read_omni(os.path.join(self.out, "app/browser/omni.ja"))
        src_plain = deoptimize(self.source_omni) if self.optimized else self.source_omni
        before, after = local_spans(src_plain), local_spans(plain)
        self.assertEqual(list(before), list(after), "entry order changed")
        man = manifest(self.out)
        replaced = set(man["omni"]["browser/omni.ja"]["replaced"])
        self.assertEqual(replaced & {"chrome/browser/content/browser/browser.js", "modules/untouched.sys.mjs"}, set())
        for name in before:
            if name not in replaced:
                self.assertEqual(after[name], before[name], f"{name} changed bytes")
        src_z = zipfile.ZipFile(io.BytesIO(src_plain))
        for i in src_z.infolist():
            self.assertEqual(z.getinfo(i.filename).compress_type, i.compress_type, i.filename)
        self.assertEqual(man["omni"]["browser/omni.ja"]["untouched"], len(before) - len(replaced))

    def test_overlay_and_windows_prefs(self):
        app = os.path.join(self.out, "app")
        inst = os.path.join(TREE, "install")
        n = 0
        for d, _ds, fs in os.walk(inst):
            for f in fs:
                rel = os.path.relpath(os.path.join(d, f), inst).replace(os.sep, "/")
                if rel == POLICIES:
                    continue   # its home_url values move to the Windows home (test_windows_home)
                with open(os.path.join(d, f), "rb") as a, open(os.path.join(app, rel), "rb") as b:
                    self.assertEqual(a.read(), b.read(), rel)
                n += 1
        self.assertGreaterEqual(n, 2)
        # The backdrop comes from the tree's mios-portal.js (one source for every Windows build), never twice.
        with open(os.path.join(app, PREFS_JS), encoding="utf-8") as fh:
            assert_backdrop(self, fh.read())
        with open(os.path.join(app, "browser/defaults/preferences", WIN["prefs_file"]), encoding="utf-8") as fh:
            self.assertNotIn("widget.windows.mica", fh.read())
        # Gecko reads a folder's pref files in reverse name order: the Windows file must sort first to be read last.
        self.assertLess(WIN["prefs_file"], os.path.basename(PREFS_JS))

    def test_windows_home(self):
        app = os.path.join(self.out, "app")
        self.assertTrue(HOME.startswith("https://" + WIN["home_service"] + "." + SUFFIX))
        _prefs, pol = assert_windows_home(self, app, HOME)
        with open(os.path.join(TREE, "install", POLICIES), encoding="utf-8") as fh:
            tree = json.load(fh)
        tree["policies"]["Homepage"]["URL"] = HOME
        self.assertEqual(pol, tree, "policies.json changed anything but its home_url values")
        self.assertEqual(manifest(self.out)["windows"]["home"],
                         {"url": HOME, "resolved_by": "tailscale (tailscale): MagicDNSSuffix"})

    def test_verify_uses_the_recorded_home_offline(self):
        # No tailscale on PATH, then one naming ANOTHER tailnet: verify re-derives from the manifest's home either way.
        other = fake_tailscale(os.path.join(self.tmp, "other-bin"), {"MagicDNSSuffix": "tail9999.ts.net"})
        for path in (self.rel.no_bin, other):
            v = self.rel.run("verify", "--dir", self.out, PATH=path)
            self.assertEqual(v.returncode, 0, v.stderr)
            self.assertIn(HOME, v.stdout)

    def test_manifest_complete(self):
        man = manifest(self.out)
        self.assertEqual(man["firefox_version"], VERSION)
        self.assertEqual(man["package"]["sha256"], sha(self.rel.package))
        self.assertEqual(man["executable"], APP_NAME + ".exe")
        app = os.path.join(self.out, "app")
        on_disk = {}
        for d, _ds, fs in os.walk(app):
            for f in fs:
                p = os.path.join(d, f)
                on_disk[os.path.relpath(p, app).replace(os.sep, "/")] = sha(readb(p))
        self.assertEqual(man["files"], on_disk)
        for rel, h in man["overlay"].items():
            self.assertEqual(on_disk[rel], h)
        w = man["windows"]
        for k in ("install_dir", "profile_dir", "app_user_model_id"):
            self.assertEqual(w[k], WIN[k])
        self.assertEqual(w["shortcut_name"], GECKO["name"])
        # WinTaskbar reads Software\\Mozilla\\<appinfo name>\\TaskBarIDs: the name browser/application.ini gives.
        self.assertEqual(w["taskbar_ids"], {"key": "Software\\Mozilla\\" + GECKO["name"] + "\\TaskBarIDs",
                                            "value_name": WIN["install_dir"], "data": WIN["app_user_model_id"]})
        assert_arguments(self, w["arguments"])
        self.assertEqual(man["omitted"], sorted(WIN["omit"]))
        self.assertEqual(man["identity"], {
            "application_ini": APP_INI, "vendor": GECKO["vendor"], "name": GECKO["name"], "remoting_name": GECKO["binary"],
            "app_id": parse_ini(UPSTREAM_INI)["App"]["ID"], "distribution_id": GECKO["app_id"],
            "update_channel": GECKO["brand"], "crash_reporter": False, "update_url": None})
        self.assertEqual(set(man["replaced"]), {CHANNEL_PREFS})
        self.assertEqual(man["replaced"][CHANNEL_PREFS]["from"], sha(UPSTREAM_CHANNEL))
        self.assertIn("source_commit", man)

    def test_identity_files(self):
        app = os.path.join(self.out, "app")
        assert_identity_ini(self, readb(os.path.join(app, APP_INI)))
        self.assertEqual(readb(os.path.join(app, "application.ini")), UPSTREAM_INI, "the release's own copy stays")
        assert_distribution(self, readb(os.path.join(app, DIST_INI)), VERSION)
        assert_channel(self, readb(os.path.join(app, CHANNEL_PREFS)))
        assert_omitted(self, app)
        # distribution.ini sits beside the rendered policies.json without changing it beyond its home values.
        self.assertTrue(os.path.isfile(os.path.join(app, POLICIES)))

    def test_controls_reject_the_upstream_identity(self):
        # The controls above are falsifiable: each fails on what the release ships.
        with self.assertRaises(AssertionError):
            assert_identity_ini(self, UPSTREAM_INI)
        with self.assertRaises(AssertionError):
            assert_arguments(self, ["-profile", WIN["profile_dir"]])
        with self.assertRaises(AssertionError):
            assert_arguments(self, ["-profile", WIN["profile_dir"], "-app", WIN["install_dir"] + "\\browser\\application.ini"])
        with self.assertRaises(AssertionError):
            assert_distribution(self, b"[Global]\nid=other\nversion=1.0\nabout=x\n", VERSION)
        with self.assertRaises(AssertionError):
            assert_channel(self, UPSTREAM_CHANNEL)
        planted = os.path.join(self.tmp, "omit-control")
        os.makedirs(planted)
        with open(os.path.join(planted, WIN["omit"][0]), "wb") as fh:
            fh.write(b"x")
        with self.assertRaises(AssertionError):
            assert_omitted(self, planted)

    def test_mios_branding_defines_every_upstream_pref(self):
        text = readb(MIOS_BRANDING).decode("utf-8")
        missing = set(PREF_NAME.findall(UPSTREAM_BRANDING.decode())) - set(PREF_NAME.findall(text))
        self.assertEqual(missing, set())
        pol = GECKO["policies"]
        self.assertIn(f'pref("app.update.checkInstallTime", {str(pol["check_install_time"]).lower()});', text)
        self.assertFalse(pol["check_install_time"], "the image/installer is the updater: no build-age update check")
        self.assertIn(f'pref("app.update.checkInstallTime.days", {pol["check_install_time_days"]});', text)
        self.assertEqual(manifest(self.out)["omni"]["browser/omni.ja"]["branding_prefs"],
                         sorted(PREF_NAME.findall(UPSTREAM_BRANDING.decode())))


class TestOptimizedLayout(TestBuild):
    """The same controls on Mozilla's optimized jar layout (central directory first, readahead header)."""
    optimized = True

    def test_readahead_still_ends_on_an_entry(self):
        raw, plain, z = read_omni(os.path.join(self.out, "app/browser/omni.ja"))
        readahead = struct.unpack("<I", raw[:4])[0]
        n_cd = len(z.infolist())
        offs = sorted(i.header_offset for i in z.infolist())
        # The source preloaded its first 3 entries; the repack must preload the same 3, now resized.
        self.assertEqual(readahead, offs[3])
        self.assertEqual(n_cd, len(omni_entries()))


class TestNegatives(Base):
    def test_tampered_overlay_file_fails_verify(self):
        work = os.path.join(self.tmp, "tamper")
        shutil.copytree(self.out, work)
        with open(os.path.join(work, "app/mios-autoconfig.cfg"), "ab") as fh:
            fh.write(b"\n// planted\n")
        v = self.rel.run("verify", "--dir", work)
        self.assertNotEqual(v.returncode, 0)
        self.assertIn("mios-autoconfig.cfg", v.stderr)

    def test_extra_file_fails_verify(self):
        work = os.path.join(self.tmp, "extra")
        shutil.copytree(self.out, work)
        with open(os.path.join(work, "app/planted.dll"), "wb") as fh:
            fh.write(b"x")
        v = self.rel.run("verify", "--dir", work)
        self.assertNotEqual(v.returncode, 0)
        self.assertIn("planted.dll", v.stderr)

    def test_tampered_manifest_fails_verify(self):
        work = os.path.join(self.tmp, "manifest")
        shutil.copytree(self.out, work)
        man = manifest(work)
        man["windows"]["install_dir"] = "C:\\planted"
        with open(os.path.join(work, "manifest.json"), "w", encoding="utf-8") as fh:
            json.dump(man, fh)
        v = self.rel.run("verify", "--dir", work)
        self.assertNotEqual(v.returncode, 0)
        self.assertIn("manifest.json: windows", v.stderr)

    def test_planted_omitted_file_fails_verify(self):
        work = os.path.join(self.tmp, "omitted")
        shutil.copytree(self.out, work)
        with open(os.path.join(work, "app", "updater.exe"), "wb") as fh:
            fh.write(b"upstream updater.exe")
        v = self.rel.run("verify", "--dir", work)
        self.assertNotEqual(v.returncode, 0)
        self.assertIn("updater.exe: [desktop.portal.gecko.windows].omit leaves it out", v.stderr)

    def test_tampered_identity_files_fail_verify(self):
        for rel, data in ((APP_INI, UPSTREAM_INI), (DIST_INI, b"[Global]\nid=other\n"), (CHANNEL_PREFS, UPSTREAM_CHANNEL)):
            with self.subTest(rel=rel):
                work = os.path.join(self.tmp, "identity-" + rel.replace("/", "-"))
                shutil.copytree(self.out, work)
                with open(os.path.join(work, "app", *rel.split("/")), "wb") as fh:
                    fh.write(data)
                v = self.rel.run("verify", "--dir", work)
                self.assertNotEqual(v.returncode, 0)
                self.assertIn(rel, v.stderr)

    def test_manifest_arguments_without_app_fail_verify(self):
        work = os.path.join(self.tmp, "args")
        shutil.copytree(self.out, work)
        man = manifest(work)
        man["windows"]["arguments"] = ["-profile", WIN["profile_dir"]]
        with open(os.path.join(work, "manifest.json"), "w", encoding="utf-8") as fh:
            json.dump(man, fh)
        v = self.rel.run("verify", "--dir", work)
        self.assertNotEqual(v.returncode, 0)
        self.assertIn("manifest.json: windows", v.stderr)

    def test_upstream_pref_the_mios_branding_lacks_fails_build(self):
        extra = "app.update.mios-test-only"
        rel = Release(os.path.join(self.tmp, "newpref"), plain_zip(UPSTREAM_BRANDING + f'pref("{extra}", 1);\n'.encode()))
        out = os.path.join(self.tmp, "newpref-out")
        r = rel.run("build", "--out", out)
        self.assertNotEqual(r.returncode, 0)
        self.assertIn(f"omits pref(s) that browser/omni.ja!defaults/preferences/firefox-branding.js defines: {extra}",
                      r.stderr)
        self.assertFalse(os.path.exists(out))

    def test_tampered_recorded_home_fails_verify(self):
        for url, needle in (("https://portal.tail9999.ts.net/", "mios-portal-windows.js"),
                            (LOCAL_HOME, "not an https URL")):
            with self.subTest(url=url):
                work = os.path.join(self.tmp, "home-" + str(len(url)))
                shutil.copytree(self.out, work)
                man = manifest(work)
                man["windows"]["home"]["url"] = url
                with open(os.path.join(work, "manifest.json"), "w", encoding="utf-8") as fh:
                    json.dump(man, fh)
                v = self.rel.run("verify", "--dir", work)
                self.assertNotEqual(v.returncode, 0)
                self.assertIn(needle, v.stderr)

    def test_tampered_package_fails_verify(self):
        work = os.path.join(self.tmp, "package")
        shutil.copytree(self.out, work)
        with open(os.path.join(work, "package", PKG_REL.rsplit("/", 1)[-1]), "ab") as fh:
            fh.write(b"planted")   # past every MAR entry: the derivation alone would not notice
        v = self.rel.run("verify", "--dir", work)
        self.assertNotEqual(v.returncode, 0)
        self.assertIn("package", v.stderr)

    def test_rebranded_entry_reverted_fails_verify(self):
        work = os.path.join(self.tmp, "revert")
        shutil.copytree(self.out, work)
        with open(os.path.join(work, "app/browser/omni.ja"), "wb") as fh:
            fh.write(self.source_omni)
        v = self.rel.run("verify", "--dir", work)
        self.assertNotEqual(v.returncode, 0)
        self.assertIn("browser/omni.ja", v.stderr)

    def test_sha256sums_mismatch_fails_build(self):
        rel = Release(os.path.join(self.tmp, "badsums"), plain_zip(), sums_ok=False)
        out = os.path.join(self.tmp, "badsums-out")
        r = rel.run("build", "--out", out)
        self.assertNotEqual(r.returncode, 0)
        self.assertIn("sha256", r.stderr)
        self.assertFalse(os.path.exists(out))

    def test_product_details_failure_fails_build(self):
        rel = Release(os.path.join(self.tmp, "nodetails"), plain_zip(), details=False)
        out = os.path.join(self.tmp, "nodetails-out")
        r = rel.run("build", "--out", out)
        self.assertNotEqual(r.returncode, 0)
        self.assertIn("firefox_versions.json", r.stderr)
        self.assertFalse(os.path.exists(out))

    def test_without_pillow_fails_closed(self):
        block = os.path.join(self.tmp, "nopil", "PIL")
        os.makedirs(block)
        with open(os.path.join(block, "__init__.py"), "w") as fh:
            fh.write("raise ImportError('blocked by the test')\n")
        out = os.path.join(self.tmp, "nopil-out")
        r = self.rel.run("build", "--out", out, python=(), PYTHONPATH=os.path.dirname(block))
        self.assertNotEqual(r.returncode, 0)
        self.assertIn("pillow", r.stderr.lower())
        self.assertFalse(os.path.exists(out))


class TestHome(unittest.TestCase):
    """How the Windows home URL resolves: --home-url, home_url_windows, the MagicDNS suffix, or a closed failure."""

    @classmethod
    def setUpClass(cls):
        cls.tmp = tempfile.mkdtemp(prefix="winpack-home-")
        cls.rel = Release(os.path.join(cls.tmp, "rel"), plain_zip())

    @classmethod
    def tearDownClass(cls):
        shutil.rmtree(cls.tmp, ignore_errors=True)

    def build(self, name, *args, host="", **env):
        self.rel.write_host(host)
        try:
            out = os.path.join(self.tmp, name)
            return out, self.rel.run("build", "--out", out, *args, **env)
        finally:
            self.rel.write_host()

    def test_no_tailscale_cli_fails_closed(self):
        out, r = self.build("none", PATH=self.rel.no_bin)
        self.assertNotEqual(r.returncode, 0)
        self.assertIn("no Windows home URL", r.stderr)
        self.assertIn("--allow-local-home", r.stderr)
        self.assertFalse(os.path.exists(out))

    def test_logged_out_tailscale_fails_closed(self):
        bin_ = fake_tailscale(os.path.join(self.tmp, "nosuffix-bin"), {"BackendState": "NeedsLogin"})
        out, r = self.build("nosuffix", PATH=bin_)
        self.assertNotEqual(r.returncode, 0)
        self.assertIn("no MagicDNSSuffix", r.stderr)
        self.assertFalse(os.path.exists(out))

    def test_ssot_cli_path_is_found_off_path(self):
        # A tailscale_cli entry with a %VAR% path (as %ProgramFiles%\Tailscale\tailscale.exe on Windows).
        d = fake_tailscale(os.path.join(self.tmp, "programfiles", "Tailscale"), {"CurrentTailnet": {"MagicDNSSuffix": SUFFIX}})
        out, r = self.build("pf", PATH=self.rel.no_bin, MIOS_TEST_PF=os.path.dirname(d),
                            host='[desktop.portal.gecko.windows]\ntailscale_cli = ["tailscale", "%MIOS_TEST_PF%/Tailscale/tailscale"]\n')
        self.assertEqual(r.returncode, 0, r.stderr)
        self.assertEqual(manifest(out)["windows"]["home"]["url"], HOME)

    def test_allow_local_home_keeps_home_url(self):
        out, r = self.build("local", "--allow-local-home", PATH=self.rel.no_bin)
        self.assertEqual(r.returncode, 0, r.stderr)
        self.assertEqual(manifest(out)["windows"]["home"], {"url": LOCAL_HOME, "resolved_by": "--allow-local-home"})
        with open(os.path.join(TREE, "install", POLICIES), "rb") as a, open(os.path.join(out, "app", POLICIES), "rb") as b:
            self.assertEqual(a.read(), b.read())
        assert_windows_home(self, os.path.join(out, "app"), LOCAL_HOME)
        v = self.rel.run("verify", "--dir", out, PATH=self.rel.no_bin)
        self.assertEqual(v.returncode, 0, v.stderr)

    def test_home_url_flag_wins(self):
        url = "https://portal.example.ts.net/"
        out, r = self.build("flag", "--home-url", url, host='[desktop.portal.gecko]\nhome_url_windows = "https://other.example/"\n')
        self.assertEqual(r.returncode, 0, r.stderr)
        self.assertEqual(manifest(out)["windows"]["home"], {"url": url, "resolved_by": "--home-url"})
        assert_windows_home(self, os.path.join(out, "app"), url)

    def test_host_home_url_windows_wins_over_tailscale(self):
        url = "https://portal.host-layer.example/"
        out, r = self.build("hostlayer", host=f'[desktop.portal.gecko]\nhome_url_windows = "{url}"\n')
        self.assertEqual(r.returncode, 0, r.stderr)
        self.assertEqual(manifest(out)["windows"]["home"],
                         {"url": url, "resolved_by": "[desktop.portal.gecko].home_url_windows"})
        assert_windows_home(self, os.path.join(out, "app"), url)

    def test_http_home_url_is_refused(self):
        out, r = self.build("http", "--home-url", LOCAL_HOME)
        self.assertNotEqual(r.returncode, 0)
        self.assertIn("not an https URL", r.stderr)
        self.assertFalse(os.path.exists(out))

    def test_unknown_home_service_is_refused(self):
        out, r = self.build("svc", host='[desktop.portal.gecko.windows]\nhome_service = "no-such-service"\n')
        self.assertNotEqual(r.returncode, 0)
        self.assertIn("[tailscale.services]", r.stderr)


class TestPolicyMutant(unittest.TestCase):
    """A tool that leaves policies.json on the local home must make the Windows-home control fail."""

    def test_mutant_is_caught(self):
        tmp = tempfile.mkdtemp(prefix="winpack-polmutant-")
        try:
            with open(TOOL, encoding="utf-8") as fh:
                src = fh.read()
            target = 'overlay[POLICIES] = windows_policies(ctx, overlay[POLICIES], home["url"])'
            self.assertEqual(src.count(target), 1, "mutation site moved; update the mutant")
            mutant = os.path.join(tmp, "mios-portal-winpack")
            with open(mutant, "w", encoding="utf-8") as fh:
                fh.write(src.replace(target, "pass"))
            rel = Release(os.path.join(tmp, "rel"), plain_zip())
            out = os.path.join(tmp, "out")
            r = rel.run("build", "--out", out, tool=mutant)
            self.assertEqual(r.returncode, 0, r.stderr)
            with self.assertRaises(AssertionError):
                assert_windows_home(self, os.path.join(out, "app"), HOME)
            # and the backdrop control fails on a mios-portal.js without the mica pref
            with open(os.path.join(out, "app", PREFS_JS), encoding="utf-8") as fh:
                prefs = fh.read()
            with self.assertRaises(AssertionError):
                assert_backdrop(self, re.sub(r'pref\("widget\.windows\.mica", [a-z]+\);\n', "", prefs))
        finally:
            shutil.rmtree(tmp, ignore_errors=True)


class TestBrandingPrefsMutant(unittest.TestCase):
    """A MiOS branding file that drops a pref the release's defines fails the build, naming the pref."""

    def test_dropped_pref_fails_build(self):
        tmp = tempfile.mkdtemp(prefix="winpack-prefmutant-")
        try:
            with open(TOOL, encoding="utf-8") as fh:
                src = fh.read()
            target = "check_branding_prefs(ctx, jar.read(BRANDING_PREFS), replace[BRANDING_PREFS],"
            self.assertEqual(src.count(target), 1, "mutation site moved; update the mutant")
            mutant = os.path.join(tmp, "mios-portal-winpack")
            with open(mutant, "w", encoding="utf-8") as fh:
                fh.write(src.replace(target, "check_branding_prefs(ctx, jar.read(BRANDING_PREFS), re.sub("
                                             "rb'pref\\(\"app\\.update\\.badgeWaitTime\".*\\n', b'', replace[BRANDING_PREFS]),"))
            rel = Release(os.path.join(tmp, "rel"), plain_zip())
            out = os.path.join(tmp, "out")
            r = rel.run("build", "--out", out, tool=mutant)
            self.assertNotEqual(r.returncode, 0)
            self.assertIn("omits pref(s)", r.stderr)
            self.assertIn("app.update.badgeWaitTime", r.stderr)
            self.assertFalse(os.path.exists(out))
        finally:
            shutil.rmtree(tmp, ignore_errors=True)


class TestBrandMutant(unittest.TestCase):
    """A tool that leaves the upstream brand strings must make the brand control fail."""

    def test_mutant_is_caught(self):
        tmp = tempfile.mkdtemp(prefix="winpack-mutant-")
        try:
            with open(TOOL, encoding="utf-8") as fh:
                src = fh.read()
            target = "replace[name] = brand.ftl(jar.read(name), f\"{label}!{name}\")"
            self.assertEqual(src.count(target), 1, "mutation site moved; update the mutant")
            mutant = os.path.join(tmp, "mios-portal-winpack")
            with open(mutant, "w", encoding="utf-8") as fh:
                fh.write(src.replace(target, "replace[name] = jar.read(name)"))
            rel = Release(os.path.join(tmp, "rel"), plain_zip())
            out = os.path.join(tmp, "out")
            r = rel.run("build", "--out", out, tool=mutant)
            self.assertEqual(r.returncode, 0, r.stderr)
            _raw, _plain, z = read_omni(os.path.join(out, "app/browser/omni.ja"))
            with self.assertRaises(AssertionError):
                assert_rebranded(self, z)
        finally:
            shutil.rmtree(tmp, ignore_errors=True)


if __name__ == "__main__":
    unittest.main(verbosity=2)
