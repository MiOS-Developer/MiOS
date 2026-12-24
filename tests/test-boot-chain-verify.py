#!/usr/bin/env python3
# AI-hint: Runs mios-boot-chain-verify on real composefs and UKI files (corrupted-object and wrong-key controls) and its greenboot gate on fixture hosts; its unit tests are in the Rust module (task_3245).
# AI-doc: usr/share/doc/mios/manual/ch71-composefs-sealing.md
# AI-related: src/mios-rs/mios-runtime/src/port/mios_boot_chain_verify.rs, tools/lib/miosd.sh, usr/lib/greenboot/check/required.d/52-mios-composefs.sh
"""Boot-chain verification on real files: a live tier (mkcomposefs, ukify, sbsign and sbverify,
unprivileged) and the greenboot gate. Exit 77 when a live tier lacks miosd or a tool;
[ci.fedora].packages provides the tools.
"""

from __future__ import annotations

import glob
import json
import os
import shutil
import subprocess
import sys
import tempfile

_HERE = os.path.dirname(os.path.abspath(__file__))
_ROOT = os.path.normpath(os.path.join(_HERE, ".."))
_GREENBOOT = os.path.join(_ROOT, "usr/lib/greenboot/check/required.d/52-mios-composefs.sh")
_SKIPS: list = []


def _tool(*args):
    res = subprocess.run([os.path.join(_ROOT, "tools/lib/miosd.sh"), "mios-boot-chain-verify", *args],
                         capture_output=True, text=True)
    return res.returncode, res.stdout, res.stderr


def _ready(control, *tools):
    """Whether the live tier can run; what is missing goes on the skip list."""
    rc, _, err = _tool("--help")
    missing = [err.strip()] if rc == 127 else []
    missing += ["%s not installed" % t for t in tools if not shutil.which(t)]
    _SKIPS.extend("%s: %s" % (control, why) for why in missing)
    return not missing


def _write(path, data, mode="w"):
    os.makedirs(os.path.dirname(path), exist_ok=True)
    with open(path, mode) as fh:
        fh.write(data)


def _make_image(tmp, corrupt=False):
    """A real composefs image with a digest store."""
    src = os.path.join(tmp, "src")
    os.makedirs(os.path.join(src, "usr/bin"))
    for name, fill in (("a", b"A"), ("b", b"B"), ("c", b"C")):
        _write(os.path.join(src, "usr/bin", name), fill * 9000, "wb")  # large enough to live outside the image
    objs, image = os.path.join(tmp, "objects"), os.path.join(tmp, "image.cfs")
    out = subprocess.run(["mkcomposefs", "--digest-store=" + objs, "--print-digest", src, image],
                         capture_output=True, text=True, check=True)
    digest = out.stdout.strip().splitlines()[-1]
    if corrupt:
        victim = sorted(glob.glob(os.path.join(objs, "*", "*")))[0]
        os.chmod(victim, 0o644)
        with open(victim, "r+b") as fh:
            fh.seek(4500)
            fh.write(b"\xff")
    return image, objs, digest


# ---------------------------------------------------------------------------
# live tier: real tools, unprivileged
# ---------------------------------------------------------------------------

def test_live_corrupted_object_control():
    if not _ready("corrupted-object control", "mkcomposefs", "composefs-info"):
        return
    with tempfile.TemporaryDirectory() as tmp:
        image, objs, digest = _make_image(tmp)
        # The digest is the one mkcomposefs itself computed for the image.
        rc, out, _ = _tool("digest", "--userspace-digest", image)
        assert rc == 0 and out.split()[0] == digest, "the fs-verity digest disagrees with mkcomposefs: %s" % out
        rc, out, _ = _tool("objects", "--image", image, "--basedir", objs, "--userspace-digest", "--json")
        good = json.loads(out)
        assert rc == 0 and good["status"] == "pass" and good["checked"] == 3 and not good["bad"], out
    with tempfile.TemporaryDirectory() as tmp:
        image, objs, _ = _make_image(tmp, corrupt=True)
        rc, out, _ = _tool("objects", "--image", image, "--basedir", objs, "--userspace-digest", "--json")
        bad = json.loads(out)
        assert rc == 1 and bad["status"] == "fail" and bad["boundary"] == "backing-objects", out
        assert len(bad["bad"]) == 1 and bad["bad"][0]["reason"] == "digest mismatch", bad["bad"]
        assert bad["bad"][0]["expected"] != bad["bad"][0]["measured"]
        # A removed object fails at the same boundary.
        os.remove(os.path.join(objs, bad["bad"][0]["object"]))
        rc, out, _ = _tool("objects", "--image", image, "--basedir", objs, "--userspace-digest", "--json")
        assert rc == 1 and json.loads(out)["bad"][0]["reason"] == "missing", out
    print("[test-boot-chain-verify] live: corrupted-object control failed at backing-objects (userspace recompute)")


def _keypair(tmp, name):
    key, crt = os.path.join(tmp, name + ".key"), os.path.join(tmp, name + ".crt")
    subprocess.run(["openssl", "req", "-new", "-x509", "-newkey", "rsa:2048", "-nodes", "-days", "2",
                    "-subj", "/CN=MiOS test %s/" % name, "-keyout", key, "-out", crt], check=True, capture_output=True)
    return key, crt


def _ukify(output, kernel, initrd, cmdline, key=None, crt=None):
    """Build a UKI with the system ukify, signed when a key pair is given. The
    fixture is a file under the test's temp dir; nothing is staged or installed."""
    cmd = [shutil.which("ukify"), "build", "--linux=" + kernel, "--initrd=" + initrd,
           "--cmdline=" + cmdline, "--output=" + output]
    if key and crt:
        cmd += ["--secureboot-private-key=" + key, "--secureboot-certificate=" + crt]
    res = subprocess.run(cmd, capture_output=True, text=True)
    return res.returncode, res.stdout + res.stderr


def test_live_wrong_key_control():
    if not _ready("wrong-key control", "ukify", "sbsign", "sbverify", "openssl"):
        return
    kernels = sorted(glob.glob("/usr/lib/modules/*/vmlinuz"))
    if not kernels or not glob.glob("/usr/lib/systemd/boot/efi/linux*.efi.stub"):
        _SKIPS.append("wrong-key control: needs the systemd EFI stub and a kernel image")
        return
    with tempfile.TemporaryDirectory() as tmp:
        key, crt = _keypair(tmp, "signer")
        _other_key, other_crt = _keypair(tmp, "stranger")
        initrd, cmdline = os.path.join(tmp, "initrd.img"), os.path.join(tmp, "cmdline")
        _write(initrd, b"\0" * 4096, "wb")
        _write(cmdline, "console=tty0 mios.test=1\n")
        signed, unsigned = os.path.join(tmp, "signed.efi"), os.path.join(tmp, "unsigned.efi")
        rc, log = _ukify(signed, kernels[-1], initrd, "console=tty0 mios.test=1", key, crt)
        assert rc == 0 and os.path.isfile(signed), "ukify could not build the signed fixture UKI: %s" % log
        rc, log = _ukify(unsigned, kernels[-1], initrd, "console=tty0 mios.test=1")
        assert rc == 0 and os.path.isfile(unsigned), "ukify could not build the unsigned fixture UKI: %s" % log

        # GREEN: the right certificate, and the baked command line.
        rc, out, _ = _tool("uki-verify", "--uki", signed, "--cert", crt, "--expect-cmdline-file", cmdline, "--json")
        good = json.loads(out)
        assert rc == 0 and good["status"] == "pass", out
        assert {k: v["status"] for k, v in good["checks"].items()} == {
            "uki-structure": "pass", "uki-cmdline": "pass", "uki-signature": "pass"}, good["checks"]
        # RED: a certificate that did not sign it fails at the signature, and only there.
        rc, out, _ = _tool("uki-verify", "--uki", signed, "--cert", other_crt, "--expect-cmdline-file", cmdline, "--json")
        assert rc == 1 and json.loads(out)["failed_boundaries"] == ["uki-signature"], out
        # RED: an unsigned UKI fails at the signature too.
        rc, out, _ = _tool("uki-verify", "--uki", unsigned, "--cert", crt, "--json")
        assert rc == 1 and json.loads(out)["failed_boundaries"] == ["uki-signature"], out
        # RED: a different command line fails at the command line, with the signature still good.
        _write(cmdline, "console=tty0 mios.test=1 init=/bin/sh\n")
        rc, out, _ = _tool("uki-verify", "--uki", signed, "--cert", crt, "--expect-cmdline-file", cmdline, "--json")
        assert rc == 1 and json.loads(out)["failed_boundaries"] == ["uki-cmdline"], out
        # RED: one flipped byte in the signed image breaks the signature.
        with open(signed, "r+b") as fh:
            fh.seek(os.path.getsize(signed) // 2)
            byte = fh.read(1)
            fh.seek(-1, os.SEEK_CUR)
            fh.write(bytes([byte[0] ^ 0xFF]))
        rc, out, _ = _tool("uki-verify", "--uki", signed, "--cert", crt, "--json")
        assert rc == 1 and "uki-signature" in json.loads(out)["failed_boundaries"], out
        # RED: a file that is not a UKI fails at the structure.
        rc, out, _ = _tool("uki-verify", "--uki", initrd, "--cert", crt, "--json")
        assert rc == 1 and json.loads(out)["failed_boundaries"] == ["uki-structure"], out
    print("[test-boot-chain-verify] live: wrong-key control failed at uki-signature (real ukify + sbsign + sbverify)")


# ---------------------------------------------------------------------------
# greenboot gate
# ---------------------------------------------------------------------------

def _run_greenboot(text, booted, verifier_rc):
    """(exit status, stdout) of the gate over one fixture host; verifier_rc None = verifier absent."""
    with tempfile.TemporaryDirectory(prefix="mios-bootchain-gb-") as tmp:
        booted_path, verifier = os.path.join(tmp, "ostree-booted"), os.path.join(tmp, "verify")
        if booted:
            open(booted_path, "w").close()
        if verifier_rc is not None:
            _write(verifier, '#!/usr/bin/bash\necho "[boot-chain] probed $*"\nexit %d\n' % verifier_rc)
            os.chmod(verifier, 0o755)
        for real, fake in (("/run/ostree-booted", booted_path), ("/usr/libexec/mios/mios-boot-chain-verify", verifier)):
            assert real in text, "52-mios-composefs.sh no longer reads %s" % real
            text = text.replace(real, fake)
        # The interpreter reads the fixture verifier so a host exec policy cannot decide the result.
        text = text.replace('"$verify" report --enforce', 'bash "$verify" report --enforce')
        text = text.replace('[[ ! -x "$verify" ]]', '[[ ! -f "$verify" ]]')
        script = os.path.join(tmp, "check.sh")
        _write(script, text)
        res = subprocess.run([shutil.which("bash"), script], capture_output=True, text=True,
                             env={"PATH": os.path.dirname(shutil.which("bash"))})
        return res.returncode, res.stdout


def _greenboot_defects(text):
    defects = []
    for booted in (False, True):
        for vrc in (None, 0, 1, 3):
            rc, out = _run_greenboot(text, booted, vrc)
            want_fail = booted and vrc in (None, 1)
            if not booted:
                marker = "substrate-only"
            else:
                marker = {None: "verifier missing", 0: "SUCCESS", 1: "FAILURE", 3: "could not measure"}[vrc]
            if (rc != 0) != want_fail or marker not in out:
                defects.append("booted=%s verifier=%s: exit %d, wanted %s and %r" % (
                    booted, vrc, rc, "failure" if want_fail else "success", marker))
            if booted and vrc is not None and "probed report --enforce" not in out:
                defects.append("booted=%s verifier=%s: the verifier was not run with report --enforce" % (booted, vrc))
    return defects


def test_greenboot_gate_two_sided():
    with open(_GREENBOOT, encoding="utf-8") as fh:
        text = fh.read()
    assert os.access(_GREENBOOT, os.X_OK), "52-mios-composefs.sh is not executable"
    defects = _greenboot_defects(text)
    assert defects == [], "\n".join(defects)
    planted = {
        "measured breach passes": ('does not hold"; exit 1 ;;', 'does not hold" ;;'),
        "breach swallowed": ("report --enforce || rc=$?", "report --enforce || true"),
        "missing verifier passes": ('missing at $verify"; exit 1; fi', 'missing at $verify"; exit 0; fi'),
        "enforcement dropped": ("report --enforce", "report"),
        "measurement failure rolls back": ('boundaries unverified" ;;', 'boundaries unverified"; exit 1 ;;'),
    }
    for name, (old, new) in planted.items():
        assert text.count(old) == 1, "planted %s: %r not found once" % (name, old)
        assert _greenboot_defects(text.replace(old, new)), "planted %s passed the gate test" % name


def test_greenboot_gate_lints_clean():
    shellcheck = shutil.which("shellcheck")
    if not shellcheck:
        assert os.environ.get("MIOS_DRIFT_REQUIRE_TOOLS") != "1", "shellcheck is required under MIOS_DRIFT_REQUIRE_TOOLS=1"
        print("[test-boot-chain-verify] SKIP: shellcheck is not installed; the greenboot gate was not linted")
        return
    res = subprocess.run([shellcheck, "--severity=warning", _GREENBOOT], capture_output=True, text=True)
    assert res.returncode == 0, res.stdout + res.stderr


def main() -> int:
    tests = [v for k, v in sorted(globals().items()) if k.startswith("test_") and callable(v)]
    for test in tests:
        test()
        print("[test-boot-chain-verify] ok: %s" % test.__name__)
    if _SKIPS:
        for why in _SKIPS:
            print("[test-boot-chain-verify] SKIP: %s" % why)
        print("[test-boot-chain-verify] exit 77: a live tier did not run; provide miosd and the tools ([ci.fedora].packages)")
        return 77
    print("[test-boot-chain-verify] PASS: %d tests" % len(tests))
    return 0


if __name__ == "__main__":
    sys.exit(main())
