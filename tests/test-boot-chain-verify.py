#!/usr/bin/env python3
# AI-hint: Two-sided tests for the boot-chain verifier and its greenboot gate: fixture hosts per boundary, a real corrupted-object control and a real wrong-key control (task_3245).
# AI-doc: usr/share/doc/mios/manual/ch71-composefs-sealing.md
"""Boot-chain verification tests: a fixture tier (synthetic host roots, with a
SIMULATED kernel fs-verity probe where named) and a live tier (real mkcomposefs,
ukify, sbsign and sbverify on unprivileged files). Exit 77 when a live tier
lacks a tool; [ci.fedora].packages provides them.
"""

from __future__ import annotations

import glob
import importlib.machinery
import importlib.util
import json
import os
import shutil
import subprocess
import sys
import tempfile

_HERE = os.path.dirname(os.path.abspath(__file__))
_ROOT = os.path.normpath(os.path.join(_HERE, ".."))
_TOOL = os.path.join(_ROOT, "usr/libexec/mios/mios-boot-chain-verify")
_GREENBOOT = os.path.join(_ROOT, "usr/lib/greenboot/check/required.d/52-mios-composefs.sh")
_COMMIT = "ab" * 32
_EMPTY_FILE_DIGEST = "3d248ca542a24fc62d1c43b916eae5016878e2533c88238480b26128a1f1af95"  # fs-verity sha256, 4K blocks
_SKIPS: list = []


def _load():
    loader = importlib.machinery.SourceFileLoader("mios_boot_chain_verify", _TOOL)
    spec = importlib.util.spec_from_loader(loader.name, loader)
    mod = importlib.util.module_from_spec(spec)
    loader.exec_module(mod)
    return mod


bcv = _load()


def _tool(*args, env=None):
    res = subprocess.run([sys.executable, _TOOL, *args], capture_output=True, text=True, env=env)
    return res.returncode, res.stdout, res.stderr


def _write(path, data, mode="w"):
    os.makedirs(os.path.dirname(path), exist_ok=True)
    with open(path, mode) as fh:
        fh.write(data)


def _efivar(root, name, guid, payload):
    _write(os.path.join(root, "sys/firmware/efi/efivars", "%s-%s" % (name, guid)), b"\x07\x00\x00\x00" + payload, "wb")


def _booted_blob(keys):
    """A real a{sv} when GLib is here, else bytes the fallback scan reads."""
    try:
        from gi.repository import GLib
        return GLib.Variant("a{sv}", {k: GLib.Variant("b", True) for k in keys}).get_data_as_bytes().get_data() or b""
    except Exception:  # noqa: BLE001
        return b"".join(k.encode() + b"\0" for k in keys)


def _make_image(tmp, corrupt=False):
    """A real composefs image with a digest store; None without mkcomposefs."""
    if not (shutil.which("mkcomposefs") and shutil.which("composefs-info")):
        return None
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


def _fixture(tmp, *, booted=True, mode="verity", keypath="", mounted="verity", secure_boot=True, stub=True,
             require=("composefs", "fsverity"), strict=False, booted_keys=("composefs",), osrelease="6.12.0-test",
             image=None):
    """A synthetic host root. `image` is (cfs, objects dir) to deploy."""
    root = os.path.join(tmp, "root")
    conf = "[composefs]\nenabled = %s\n" % mode + ("keypath = %s\n" % keypath if keypath else "")
    _write(os.path.join(root, "usr/lib/ostree/prepare-root.conf"), conf)
    _write(os.path.join(root, "usr/share/mios/mios.toml"),
           "[security.boot_chain]\nrequire = %s\nstrict = %s\nobject_sample = 0\n" % (json.dumps(list(require)), str(strict).lower()))
    _write(os.path.join(root, "proc/sys/kernel/osrelease"), osrelease + "\n")
    _write(os.path.join(root, "proc/cmdline"), "ostree=/ostree/boot.1/default/%s/0 rw quiet\n" % ("cd" * 32))
    line = {"verity": "30 1 0:27 / / ro,relatime - overlay composefs ro,lowerdir+=/run/ostree/.private/cfsroot-lower,verity=require",
            "plain": "30 1 0:27 / / ro,relatime - overlay composefs ro,lowerdir+=/run/ostree/.private/cfsroot-lower",
            "xfs": "30 1 253:0 / / rw,relatime - xfs /dev/mapper/root rw,seclabel"}[mounted]
    _write(os.path.join(root, "proc/self/mountinfo"), line + "\n")
    if booted:
        _write(os.path.join(root, "run/ostree-booted"), _booted_blob(booted_keys), "wb")
    if secure_boot is not None:
        _efivar(root, "SecureBoot", bcv.EFI_GLOBAL, b"\x01" if secure_boot else b"\x00")
        _efivar(root, "SetupMode", bcv.EFI_GLOBAL, b"\x00")
        if stub:
            _efivar(root, "StubInfo", bcv.EFI_LOADER, "systemd-stub 257\0".encode("utf-16-le"))
    if image:
        deploy = os.path.join(root, "sysroot/ostree/deploy/default/deploy", _COMMIT + ".0")
        os.makedirs(deploy)
        shutil.copy(image[0], os.path.join(deploy, ".ostree.cfs"))
        shutil.copytree(image[1], os.path.join(root, "sysroot/ostree/repo/objects"))
        link = os.path.join(root, "sysroot/ostree/boot.1/default", "cd" * 32, "0")
        os.makedirs(os.path.dirname(link))
        os.symlink(os.path.relpath(deploy, os.path.dirname(link)), link)
    return root


class _Patched:
    """Replace the kernel fs-verity probe and the commit lookup in-process."""

    def __init__(self, kernel=None, expected=None):
        self.kernel, self.expected = kernel, expected

    def __enter__(self):
        self.saved = (bcv.fsverity_measure_kernel, bcv._expected_cfs_digest)
        if self.kernel is not None:
            bcv.fsverity_measure_kernel = self.kernel
        if self.expected is not None:
            bcv._expected_cfs_digest = lambda host, deploy: self.expected
        return self

    def __exit__(self, *exc):
        bcv.fsverity_measure_kernel, bcv._expected_cfs_digest = self.saved


def _sim_kernel(path):
    """SIMULATED kernel: every file is fs-verity enabled and honest."""
    return bcv.fsverity_digest_userspace(path), "kernel"


def _sim_kernel_unsealed(path):
    return None, "not-enabled"


def _status(rep, name):
    return rep["boundaries"][name]["status"]


# ---------------------------------------------------------------------------
# fixture tier
# ---------------------------------------------------------------------------

def test_digest_known_vector():
    with tempfile.TemporaryDirectory() as tmp:
        empty = os.path.join(tmp, "empty")
        open(empty, "wb").close()
        assert bcv.fsverity_digest_userspace(empty) == _EMPTY_FILE_DIGEST
        one = os.path.join(tmp, "one")
        _write(one, b"\0", "wb")
        assert bcv.fsverity_digest_userspace(one) != _EMPTY_FILE_DIGEST, "a one-byte file measured like an empty one"


def test_substrate_only_never_enforces():
    """Off a bootc host the ostree boundaries are not-applicable and --enforce passes, labeled."""
    with tempfile.TemporaryDirectory() as tmp:
        root = _fixture(tmp, booted=False, mounted="xfs", osrelease="6.6.87.2-microsoft-standard-WSL2")
        rc, out, _ = _tool("report", "--root", root, "--enforce", "--json")
        rep = json.loads(out)
        assert rc == 0 and rep["verdict"] == "substrate-only" and rep["substrate"] == "wsl", out
        assert rep["substrate_only"] and "SUBSTRATE-ONLY" in rep["label"], rep["label"]
        assert _status(rep, "composefs") == "not-applicable"
        assert rep["boundaries"]["composefs"]["evidence"]["substrate_status"] == "fail"
        rc, text, _ = _tool("report", "--root", root)
        assert text.startswith("[boot-chain] SUBSTRATE-ONLY OBSERVATION (wsl)"), text
    # RED: the same broken root on a booted ostree host must fail.
    with tempfile.TemporaryDirectory() as tmp:
        root = _fixture(tmp, booted=True, mounted="xfs")
        rc, out, _ = _tool("report", "--root", root, "--enforce", "--json")
        assert rc == 1 and "composefs" in json.loads(out)["required_failed"], out


def test_composefs_mode_boundary():
    cases = [  # (configured, mounted, expected status)
        ("verity", "verity", "pass"), ("verity", "plain", "fail"), ("verity", "xfs", "fail"),
        ("yes", "plain", "pass"), ("yes", "xfs", "fail"), ("off", "xfs", "inactive"), ("signed", "plain", "fail"),
    ]
    for mode, mounted, want in cases:
        with tempfile.TemporaryDirectory() as tmp:
            rep = bcv.build_report(bcv.Host(_fixture(tmp, mode=mode, mounted=mounted, require=("composefs",))))
            assert _status(rep, "composefs") == want, (mode, mounted, rep["boundaries"]["composefs"])
            # A required boundary that is switched off is a failure, not a pass by absence.
            assert (rep["verdict"] == "fail") == (want in ("fail", "inactive")), (mode, mounted, rep["verdict"])


def test_secure_boot_and_uki_boundaries():
    with tempfile.TemporaryDirectory() as tmp:
        rep = bcv.build_report(bcv.Host(_fixture(tmp, require=("secure_boot", "uki"))))
        assert _status(rep, "secure_boot") == "pass" and _status(rep, "uki") == "pass" and rep["verdict"] == "pass", rep
    with tempfile.TemporaryDirectory() as tmp:
        rep = bcv.build_report(bcv.Host(_fixture(tmp, secure_boot=False, require=("secure_boot",))))
        assert _status(rep, "secure_boot") == "fail" and rep["required_failed"] == ["secure_boot"]
    with tempfile.TemporaryDirectory() as tmp:  # Secure Boot on, but booted without a UKI
        rep = bcv.build_report(bcv.Host(_fixture(tmp, stub=False, require=("secure_boot", "uki"))))
        assert _status(rep, "secure_boot") == "pass" and _status(rep, "uki") == "fail"
        assert rep["required_failed"] == ["uki"], "a signed-boot pass must not stand in for the UKI boundary"
    with tempfile.TemporaryDirectory() as tmp:  # no EFI at all: unmeasurable, fails only under strict
        rep = bcv.build_report(bcv.Host(_fixture(tmp, secure_boot=None, require=("secure_boot",))))
        assert _status(rep, "secure_boot") == "unmeasurable" and rep["verdict"] == "degraded"
    with tempfile.TemporaryDirectory() as tmp:
        rep = bcv.build_report(bcv.Host(_fixture(tmp, secure_boot=None, require=("secure_boot",), strict=True)))
        assert rep["verdict"] == "fail"


def test_commit_signature_boundary():
    with tempfile.TemporaryDirectory() as tmp:  # default image: verity without a signed commit
        rep = bcv.build_report(bcv.Host(_fixture(tmp, require=("composefs",))))
        b = rep["boundaries"]["commit_signature"]
        assert b["status"] == "inactive" and "not bound to a signed OSTree commit" in b["detail"], b
    with tempfile.TemporaryDirectory() as tmp:  # required but not configured: fails
        rep = bcv.build_report(bcv.Host(_fixture(tmp, require=("commit_signature",))))
        assert rep["verdict"] == "fail"
    with tempfile.TemporaryDirectory() as tmp:  # configured, and the boot recorded it
        rep = bcv.build_report(bcv.Host(_fixture(tmp, mode="signed", keypath="/etc/ostree/key.pub",
                                                 booted_keys=("composefs", "composefs.signed"), require=("commit_signature",))))
        assert _status(rep, "commit_signature") == "pass" and rep["verdict"] == "pass"
    with tempfile.TemporaryDirectory() as tmp:  # RED: configured, the boot recorded none
        rep = bcv.build_report(bcv.Host(_fixture(tmp, mode="signed", keypath="/etc/ostree/key.pub", require=("commit_signature",))))
        assert _status(rep, "commit_signature") == "fail" and rep["verdict"] == "fail"


def test_unknown_required_boundary_fails():
    with tempfile.TemporaryDirectory() as tmp:
        rep = bcv.build_report(bcv.Host(_fixture(tmp, require=("composefs", "fs-verity"))))
        assert rep["unknown_required"] == ["fs-verity"] and rep["verdict"] == "fail", rep["verdict"]


def test_probe_defect_is_unmeasurable_not_pass():
    with tempfile.TemporaryDirectory() as tmp:
        root = _fixture(tmp, require=("composefs",))
        saved = bcv.check_composefs
        bcv.check_composefs = lambda host, conf: (_ for _ in ()).throw(RuntimeError("planted"))
        try:
            rep = bcv.build_report(bcv.Host(root))
        finally:
            bcv.check_composefs = saved
        assert _status(rep, "composefs") == "unmeasurable" and rep["verdict"] == "degraded", rep["verdict"]


def test_fsverity_boundary_simulated_kernel():
    """Verdict logic over a real composefs image, with a SIMULATED kernel probe."""
    with tempfile.TemporaryDirectory() as tmp:
        made = _make_image(tmp)
        if made is None:
            _SKIPS.append("fsverity fixture: mkcomposefs/composefs-info not installed")
            return
        image, objs, digest = made
        root = _fixture(tmp, image=(image, objs))
        host = bcv.Host(root)
        with _Patched(kernel=_sim_kernel, expected=(digest, "commit metadata")):
            rep = bcv.build_report(host)
            fv = rep["boundaries"]["fsverity"]
            assert fv["status"] == "pass" and rep["verdict"] == "pass", fv
            assert fv["evidence"]["image_digest"] == digest and fv["evidence"]["objects"]["checked"] == 3, fv
        # RED: the commit records a different digest than the booted image has.
        with _Patched(kernel=_sim_kernel, expected=("00" * 32, "commit metadata")):
            rep = bcv.build_report(host)
            assert _status(rep, "fsverity") == "fail" and rep["required_failed"] == ["fsverity"]
            assert "does not match" in rep["boundaries"]["fsverity"]["detail"]
        # RED: the image has no fs-verity state at all.
        with _Patched(kernel=_sim_kernel_unsealed, expected=(digest, "commit metadata")):
            rep = bcv.build_report(host)
            assert _status(rep, "fsverity") == "fail" and "not kernel-verified" in rep["boundaries"]["fsverity"]["detail"]
        # RED: a backing object altered under an intact image.
        victim = sorted(glob.glob(os.path.join(root, "sysroot/ostree/repo/objects/*/*")))[0]
        os.chmod(victim, 0o644)
        with open(victim, "r+b") as fh:
            fh.write(b"\xff")
        with _Patched(kernel=_sim_kernel, expected=(digest, "commit metadata")):
            rep = bcv.build_report(host)
            fv = rep["boundaries"]["fsverity"]
            assert fv["status"] == "fail" and fv["detail"].startswith("backing objects:"), fv
        # A userspace recompute is never reported as a pass, and the real (absent) kernel is unmeasurable.
        os.remove(victim)
        shutil.copy(os.path.join(objs, os.path.relpath(victim, os.path.join(root, "sysroot/ostree/repo/objects"))), victim)
        with _Patched(expected=(digest, "commit metadata")):
            for userspace in (False, True):
                rep = bcv.build_report(host, userspace=userspace)
                if rep["boundaries"]["fsverity"]["evidence"].get("method") == "kernel-ioctl":
                    continue  # this test host really has fs-verity on its temp dir
                assert _status(rep, "fsverity") == "unmeasurable" and rep["verdict"] == "degraded", rep["boundaries"]["fsverity"]


# ---------------------------------------------------------------------------
# live tier: real tools, unprivileged
# ---------------------------------------------------------------------------

def test_live_corrupted_object_control():
    with tempfile.TemporaryDirectory() as tmp:
        made = _make_image(tmp)
        if made is None:
            _SKIPS.append("corrupted-object control: mkcomposefs/composefs-info not installed")
            return
        image, objs, digest = made
        # The userspace digest is the one mkcomposefs itself computed for the image.
        assert bcv.fsverity_digest_userspace(image) == digest, "userspace fs-verity digest disagrees with mkcomposefs"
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
    kernels = sorted(glob.glob("/usr/lib/modules/*/vmlinuz"))
    need = [t for t in ("ukify", "sbsign", "sbverify", "openssl") if not shutil.which(t)]
    if need or not kernels or not glob.glob("/usr/lib/systemd/boot/efi/linux*.efi.stub"):
        _SKIPS.append("wrong-key control: needs ukify, sbsign, sbverify, openssl, the systemd EFI stub and a kernel image"
                      + (" (missing: %s)" % ", ".join(need) if need else ""))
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


def test_policy_ships_in_ssot():
    """The shipped SSOT names only known boundaries, and the tool reads it."""
    policy = bcv.load_policy(bcv.Host(_ROOT))
    assert policy["source"] == "/usr/share/mios/mios.toml", policy
    assert policy["require"] and set(policy["require"]) <= set(bcv.BOUNDARIES), policy["require"]
    with open(os.path.join(_ROOT, "usr/lib/ostree/prepare-root.conf"), encoding="utf-8") as fh:
        assert "enabled = verity" in fh.read(), "the shipped policy requires fsverity; prepare-root.conf must request verity"


def main() -> int:
    tests = [v for k, v in sorted(globals().items()) if k.startswith("test_") and callable(v)]
    for test in tests:
        test()
        print("[test-boot-chain-verify] ok: %s" % test.__name__)
    if _SKIPS:
        for why in _SKIPS:
            print("[test-boot-chain-verify] SKIP: %s" % why)
        print("[test-boot-chain-verify] exit 77: a live tier did not run; provide the tool ([ci.fedora].packages)")
        return 77
    print("[test-boot-chain-verify] PASS: %d tests, fixture and live tiers" % len(tests))
    return 0


if __name__ == "__main__":
    sys.exit(main())
