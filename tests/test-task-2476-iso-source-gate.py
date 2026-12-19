#!/usr/bin/env python3
# AI-hint: Task 2476 -- `installation/field-image.sh build` stops at an image source that is unreachable or has the wrong SHA-256, naming the URL and the expected digest; a local HTTP server stands in for the publisher (no network, no real ISO).
# AI-related: installation/field-image.sh, usr/share/mios/mios.toml, src/mios-rs/mios-build/src/field_hypervisor.rs, tests/test-usb-format.py
"""Task 2476: an unreachable or mismatched image source fails the build naming the URL and expected digest."""
import functools, hashlib, http.server, os, re, shutil, subprocess, tempfile, threading, tomllib, unittest

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
SCRIPT = os.path.join(ROOT, "installation", "field-image.sh")
with open(os.path.join(ROOT, "usr/share/mios/mios.toml"), "rb") as _fh:
    CFG = tomllib.load(_fh)
with open(SCRIPT, encoding="utf-8") as _fh:
    SOURCE = _fh.read()
# The line of `build` that checks each start entry: the source gate.
GATE = 'fetch "$(setting "field.image.files.$n" url)" "$(setting "field.image.files.$n" sha256)"'
ISO = b"stand-in for an installer ISO"


def function(name):
    """The text of a shell function of field-image.sh (one line, or up to its closing brace)."""
    head = rf"^{re.escape(name)}\(\) \{{"
    return (re.search(head + r".*\}$", SOURCE, re.M) or re.search(head + r".*?^\}", SOURCE, re.M | re.S)).group()


def programs_asked_for():
    """Every program `build` and the functions it calls before the source gate ask for with `need`.

    They get a stand-in that does nothing, because the build stops before it uses them. The
    download and the checksum are the real ones: curl is left out, sha256sum is never asked for.
    """
    before = function("cmd_build").split(GATE)[0]
    called = [n for n in re.findall(r"(?m)^(\w+)\(\) \{", SOURCE) if n != "cmd_build" and re.search(rf"\b{n}\b", before)]
    asked = {p for body in [before] + [function(n) for n in called]
             for line in re.findall(r"(?m)^\s*need (.+)$", body) for p in line.split()}
    return sorted(asked - {"curl"})


def sha(data):
    return hashlib.sha256(data).hexdigest()


class Quiet(http.server.SimpleHTTPRequestHandler):
    def log_message(self, *args):
        pass


class DeclaredSources(unittest.TestCase):
    def test_every_start_entry_declares_a_url_and_a_digest(self):
        files = CFG["field"]["image"]["files"]
        self.assertTrue(files, "mios.toml declares no [field.image.files.*] start entry")
        for name, entry in files.items():
            with self.subTest(entry=name):
                self.assertRegex(entry["url"], r"^https://\S+$")
                self.assertRegex(entry["sha256"], r"^[0-9a-f]{64}$")

    def test_build_checks_every_source_before_it_writes_the_image(self):
        build = function("cmd_build")
        self.assertLess(build.index(GATE), build.index('truncate -s'))

    def test_stand_ins_follow_the_programs_the_script_asks_for(self):
        asked = programs_asked_for()
        self.assertTrue(asked)
        self.assertNotIn("curl", asked)
        for body in (function("cmd_build"), function("memtest_efi")):
            for program in re.search(r"(?m)^\s*need (.+)$", body).group(1).split():
                if program != "curl":
                    self.assertIn(program, asked)


@unittest.skipUnless(shutil.which("curl") and shutil.which("sha256sum"), "curl or sha256sum missing")
class SourceGate(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.tmp = tmp.name
        for d in ("site", "bin", "cache", "home/.config/mios", "root/usr/share/mios"):
            os.makedirs(self.path(d))
        for name in programs_asked_for():
            with open(self.path("bin", name), "w", encoding="utf-8") as fh:
                fh.write("#!/bin/sh\nexit 0\n")
            os.chmod(self.path("bin", name), 0o755)
        for name, data in (("memtest.zip", b"zip"), ("ca.cer", b"cer"), ("good.iso", ISO), ("other.iso", b"not it")):
            with open(self.path("site", name), "wb") as fh:
                fh.write(data)
        os.makedirs(self.path("site", "v1"))
        os.rename(self.path("site", "memtest.zip"), self.path("site", "v1", "mt86plus_1.binaries.zip"))
        server = http.server.ThreadingHTTPServer(
            ("127.0.0.1", 0), functools.partial(Quiet, directory=self.path("site")))
        threading.Thread(target=server.serve_forever, daemon=True).start()
        self.addCleanup(server.server_close)
        self.addCleanup(server.shutdown)
        self.site = f"http://127.0.0.1:{server.server_address[1]}"
        self.ventoy = f"{self.site}/ventoy/v0/ventoy-0-linux.tar.gz"   # never published

    def path(self, *parts):
        return os.path.join(self.tmp, *parts)

    def build(self, url, digest):
        """Runs the real `field-image.sh build` with one start entry that comes from `url`."""
        config = f"""[field.memtest]
version = "1"
url = "{self.site}"
sha256 = "{sha(b'zip')}"
ca_url = "{self.site}/ca.cer"
ca_sha256 = "{sha(b'cer')}"

[field.image]
ventoy_version = "0"
ventoy_url = "{self.site}/ventoy"
ventoy_sha256 = "{'0' * 64}"

[field.image.files.fedora_server]
path = "Live_Operating_Systems/Fedora-Server.iso"
url = "{url}"
sha256 = "{digest}"
title = "stand-in"
"""
        # The same settings as the checkout's file and as the user's layer, so no host file is read first.
        for target in (self.path("root/usr/share/mios/mios.toml"), self.path("home/.config/mios/mios.toml")):
            with open(target, "w", encoding="utf-8") as fh:
                fh.write(config)
        env = dict(os.environ, HOME=self.path("home"), MIOS_ROOT=self.path("root"), MIOS_NO_COLOR="1",
                   MIOS_FIELD_CACHE=self.path("cache"), PATH=self.path("bin") + os.pathsep + os.environ["PATH"])
        env.pop("XDG_CACHE_HOME", None)
        r = subprocess.run(["bash", SCRIPT, "build", self.path("drive.img")],
                           capture_output=True, text=True, env=env, check=False, timeout=120)
        self.assertFalse(os.path.exists(self.path("drive.img")), "the image was started before the sources were checked")
        return r

    def refused(self, r, words, url, digest):
        self.assertEqual(r.returncode, 1, r.stdout + r.stderr)
        self.assertIn(words, r.stderr)
        self.assertIn(url, r.stderr)
        self.assertIn(f"expected SHA-256 {digest}", r.stderr)
        self.assertNotIn(self.ventoy, r.stdout + r.stderr, "the build went on past the bad source")

    def test_good_source_passes_the_gate(self):
        r = self.build(f"{self.site}/good.iso", sha(ISO))
        with open(self.path("cache/files/fedora_server"), "rb") as fh:
            self.assertEqual(fh.read(), ISO)
        # The next source (Ventoy, not published here) is where this build stops, not the ISO.
        self.assertEqual(r.returncode, 1, r.stdout + r.stderr)
        self.assertIn(f"download failed: {self.ventoy}", r.stderr)
        self.assertNotIn("good.iso (expected", r.stderr)

    def test_unreachable_source_fails_naming_url_and_digest(self):
        url = f"{self.site}/gone.iso"
        self.refused(self.build(url, sha(ISO)), "download failed", url, sha(ISO))
        self.assertEqual(os.listdir(self.path("cache/files")), [])

    def test_mismatched_source_fails_naming_url_and_digest(self):
        url = f"{self.site}/other.iso"
        self.refused(self.build(url, sha(ISO)), "wrong checksum", url, sha(ISO))
        self.assertEqual(os.listdir(self.path("cache/files")), [])

    def test_stale_cached_copy_is_refused_not_used(self):
        os.makedirs(self.path("cache/files"))
        with open(self.path("cache/files/fedora_server"), "wb") as fh:
            fh.write(b"last year's ISO")
        url = f"{self.site}/good.iso"
        self.refused(self.build(url, sha(ISO)), "wrong checksum", url, sha(ISO))
        with open(self.path("cache/files/fedora_server"), "rb") as fh:
            self.assertEqual(fh.read(), b"last year's ISO")


if __name__ == "__main__":
    unittest.main()
