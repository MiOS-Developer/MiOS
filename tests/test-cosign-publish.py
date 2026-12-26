#!/usr/bin/env python3
# AI-hint: Cosign signing and fail-closed verification CLI regression tests using isolated mock tools.
# AI-doc: usr/share/doc/mios/manual/ch18-supply-chain-and-image-integrity.md
from __future__ import annotations

import json
import os
from pathlib import Path
import shutil
import subprocess
import sys
import tempfile
import unittest

_ROOT = Path(__file__).resolve().parents[1]
_PUBLISH_BIN = _ROOT / "usr/libexec/mios/mios-cosign-publish"
_REGISTRY_SVC = _ROOT / "usr/lib/systemd/system/mios-registry.service"
_DIGEST = "sha256:" + "a" * 64
_OTHER_DIGEST = "sha256:" + "b" * 64
_IMAGE = "localhost:5000/mios:latest"
_SECRET_MARKER = "private-signer-output-must-not-escape"


def _payload(digest=_DIGEST):
    return {"critical": {"image": {"docker-manifest-digest": digest}}}


def _baked_unit(name: str) -> str:
    """A tracked unit as the image installs it.

    Tracked units keep the ${MIOS_*} bake placeholders; the bake renderer
    (automation/34-render-quadlets.sh, also run by mios-pull) resolves them from
    the vendor SSOT. It runs here over a copy, in a private HOME so no user tier
    takes part.
    """
    catalog = os.environ.get("MIOS_NATIVE_BIN_DIR", "")
    candidates = (os.environ.get("MIOS_RENDER_QUADLETS_BIN", ""),
                  os.path.join(catalog, "mios-render-quadlets") if catalog else "",
                  str(_ROOT / "tools/native/target/release/mios-render-quadlets"),
                  str(_ROOT / "tools/native/target/debug/mios-render-quadlets"),
                  "/usr/libexec/mios/mios-render-quadlets",
                  shutil.which("mios-render-quadlets") or "")
    tool = next((c for c in candidates if c and os.access(c, os.X_OK)), None)
    if tool is None:
        raise AssertionError("the bake renderer mios-render-quadlets is required to render " + name)
    with tempfile.TemporaryDirectory(prefix="mios-baked-unit-") as tmp:
        root = Path(tmp)
        (root / "usr/share/mios").mkdir(parents=True)
        shutil.copyfile(_ROOT / "usr/share/mios/mios.toml", root / "usr/share/mios/mios.toml")
        if (_ROOT / "usr/lib/mios/mios.d").is_dir():
            shutil.copytree(_ROOT / "usr/lib/mios/mios.d", root / "usr/lib/mios/mios.d")
        units = root / "usr/lib/systemd/system"
        units.mkdir(parents=True)
        shutil.copyfile(_ROOT / "usr/lib/systemd/system" / name, units / name)
        result = subprocess.run([tool, "--root", tmp], capture_output=True, text=True,
                                env={"PATH": os.defpath, "HOME": tmp, "LANG": "C.UTF-8"})
        if result.returncode != 0:
            raise AssertionError(f"{tool} failed on {name}: {result.stderr}")
        return (units / name).read_text()


class TestCosignPublish(unittest.TestCase):
    """Exercise the actual CLI and child-process failures without keys or registry access."""

    def setUp(self):
        self.temp = tempfile.TemporaryDirectory(prefix="mios-signature-test-")
        self.addCleanup(self.temp.cleanup)
        self.root = Path(self.temp.name)
        self.bin = self.root / "bin"
        self.bin.mkdir()
        self.key = self.root / "fixture.key"
        self.pubkey = self.root / "fixture.pub"
        self.key.write_text("non-secret fake signer fixture\n")
        self.pubkey.write_text("non-secret fake verifier fixture\n")
        self.calls = self.root / "calls.jsonl"
        self.env = {
            **os.environ,
            "PATH": str(self.bin),
            "MIOS_TEST_CALLS": str(self.calls),
            "MIOS_TEST_VERIFY_JSON": json.dumps([_payload()]),
            "MIOS_TEST_FAIL_ACTION": "",
            "MIOS_TEST_SECRET": _SECRET_MARKER,
        }

    def install_cosign(self):
        stub = (
            "#!" + sys.executable + "\n"
            "import json, os, sys\n"
            "with open(os.environ['MIOS_TEST_CALLS'], 'a') as f:\n"
            "    f.write(json.dumps(sys.argv[1:]) + '\\n')\n"
            "if sys.argv[1] == os.environ.get('MIOS_TEST_FAIL_ACTION'):\n"
            "    print(os.environ['MIOS_TEST_SECRET'])\n"
            "    print(os.environ['MIOS_TEST_SECRET'], file=sys.stderr)\n"
            "    raise SystemExit(7)\n"
            "if sys.argv[1] == 'verify':\n"
            "    print(os.environ['MIOS_TEST_VERIFY_JSON'])\n"
            "else:\n"
            "    print(os.environ['MIOS_TEST_SECRET'])\n"
        )
        executable = self.bin / "cosign"
        executable.write_text(stub)
        executable.chmod(0o755)
        return executable

    def invoke(self, *args, image=_IMAGE):
        return subprocess.run(
            [sys.executable, str(_PUBLISH_BIN), "--json", "--image", image,
             "--key", str(self.key), "--pubkey", str(self.pubkey), *args],
            env=self.env, capture_output=True, text=True,
        )

    def actions(self):
        if not self.calls.exists():
            return []
        return [json.loads(line) for line in self.calls.read_text().splitlines()]

    def rejected(self, result, verify_only=False):
        self.assertEqual(1, result.returncode, result.stdout + result.stderr)
        data = json.loads(result.stdout)
        proof = data if verify_only else data["verification"]
        self.assertIs(proof["verified"], False)
        self.assertIs(proof["permitted_for_switch"], False)
        self.assertIsNone(proof["digest"])
        if not verify_only:
            self.assertIs(data["ready_for_switch"], False)
        self.assertNotIn(_SECRET_MARKER, result.stdout + result.stderr)
        return data

    def test_binaries_and_units_exist(self):
        self.assertTrue(_PUBLISH_BIN.is_file())
        self.assertTrue(os.access(_PUBLISH_BIN, os.X_OK))
        self.assertTrue(_REGISTRY_SVC.is_file())

    def test_registry_service_syntax(self):
        content = _REGISTRY_SVC.read_text()
        for section in ("[Unit]", "[Service]", "[Install]"):
            self.assertIn(section, content)
        # Declared in [units."mios-registry.service"]. The tracked unit keeps the
        # bake placeholders (5c3344d6e); the installed render resolves the loopback
        # address (a missing value must never publish on every interface) and leaves
        # the ports to expand at start from install.env. The host port is
        # [ports].registry; the registry listens on [ports].registry_internal.
        import tomllib
        with open(_ROOT / "usr/share/mios/mios.toml", "rb") as fh:
            ssot = tomllib.load(fh)
        installed = _baked_unit(_REGISTRY_SVC.name)
        bind = "%s:${MIOS_PORTS_REGISTRY}:${MIOS_PORTS_REGISTRY_INTERNAL}" % ssot["network"]["loopback"]
        self.assertIn("-p " + bind, installed)
        self.assertIn("REGISTRY_HTTP_ADDR=0.0.0.0:${MIOS_PORTS_REGISTRY_INTERNAL}", installed)
        self.assertIn("EnvironmentFile=-/etc/mios/install.env", installed)
        self.assertNotIn(":-", installed.split("ExecStart=", 1)[1].split("\n\n", 1)[0])
        # The baked core image ([build.bake].core), found by mios-bake-plan in this unit.
        self.assertIn("docker.io/library/registry:3.1.2", content)
        self.assertIn("docker.io/library/registry:3.1.2", ssot["build"]["bake"]["core"])

    def test_real_tool_sign_then_verify_provides_manifest_proof(self):
        self.install_cosign()
        result = self.invoke()
        self.assertEqual(0, result.returncode, result.stdout + result.stderr)
        data = json.loads(result.stdout)
        self.assertIs(data["signing"]["success"], True)
        self.assertIs(data["signing"]["verified"], False)
        self.assertIs(data["signing"]["permitted_for_switch"], False)
        self.assertIsNone(data["signing"]["signature_ref"])
        self.assertIs(data["verification"]["verified"], True)
        self.assertIs(data["verification"]["permitted_for_switch"], True)
        self.assertEqual(_DIGEST, data["verification"]["digest"])
        self.assertIs(data["ready_for_switch"], True)
        calls = self.actions()
        self.assertEqual(["sign", "verify"], [c[0] for c in calls])
        self.assertIn("--tlog-upload=false", calls[0])
        self.assertEqual(["--output", "json"], calls[1][-3:-1])
        self.assertEqual(_IMAGE, calls[0][-1])
        self.assertEqual(_IMAGE, calls[1][-1])
        self.assertNotIn(_SECRET_MARKER, result.stdout + result.stderr)

        # A Field publication must bind the verified OCI manifest and both repo
        # heads before its directory becomes visible. Reuse the publisher fixture.
        import hashlib
        import io
        import runpy
        import tarfile
        from unittest.mock import patch

        publish = runpy.run_path(str(_PUBLISH_BIN))["publish_field"]
        env = publish.__globals__
        repo = self.root / "repo"
        repo.mkdir()
        app, boot = "a"*40, "b"*40
        release = f"{app} app\n{boot} bootstrap\n".encode()
        (repo / "RELEASE.txt").write_bytes(release)
        vendor = b'[field.data_partition]\nlabel="MiOS-Data"\nimage_archive="images/mios-latest.tar"\n'
        (repo / "mios.toml").write_bytes(vendor)
        for f in ("gitconfig", "install-mios.sh"):
            (repo / f).write_bytes(b"fixture")
        for name in ("MiOS.git", "mios-bootstrap.git"):
            (repo / "repos" / name).mkdir(parents=True)
        archive = self.root / "image.tar"
        with tarfile.open(archive, "w") as tar:
            def put(name, data):
                item = tarfile.TarInfo(name)
                item.size = len(data)
                tar.addfile(item, io.BytesIO(data))
            def blob(data):
                digest = hashlib.sha256(data).hexdigest()
                put("blobs/sha256/" + digest, data)
                return {"digest": "sha256:" + digest, "size": len(data)}
            config = blob(json.dumps({"os": "linux", "architecture": "amd64",
                          "config": {"Labels": {"org.opencontainers.image.revision": app}}}).encode())
            image = blob(json.dumps({"config": config, "layers": [blob(b"layer")]}).encode())
            put("index.json", json.dumps({"manifests": [image]}).encode())
            put("oci-layout", b'{"imageLayoutVersion":"1.0.0"}')
        signer = env["CosignPublisher"]("ghcr.io/mios-developer/mios@" + image["digest"], str(self.key))
        dest = self.root / "published"
        calls = []
        def command(argv, **kw):
            self.assertFalse(dest.exists())
            if argv[0] == "git":
                if "show" in argv:
                    return subprocess.CompletedProcess(argv, 0, vendor)
                head = app if Path(argv[3]).name == "MiOS.git" else boot
                return subprocess.CompletedProcess(argv, 0, head.encode())
            action = argv[1]
            calls.append(action)
            if action == "verify":
                return subprocess.CompletedProcess(argv, 0, json.dumps([_payload(image["digest"])]))
            bundle = Path(argv[argv.index("--bundle")+1])
            if action == "sign-blob":
                self.assertIn("--tlog-upload=true", argv)
                bundle.write_bytes(b"fixture")
            else:
                self.assertEqual(action, "verify-blob")
                self.assertIn("--offline", argv)
                self.assertEqual(bundle.read_bytes(), b"fixture")
                if reject:
                    raise subprocess.CalledProcessError(1, argv)
            return subprocess.CompletedProcess(argv, 0)
        with patch.dict(env, _FIELD_KEYS=(str(self.pubkey),)), patch.object(shutil, "which", return_value="fixture"), \
                patch.object(subprocess, "run", side_effect=command):
            reject = True
            with self.assertRaises(subprocess.CalledProcessError):
                publish(signer, repo, archive, dest)
            self.assertFalse(dest.exists())
            self.assertEqual(calls, ["verify", "sign-blob", "verify-blob"])
            reject = False
            (repo / "RELEASE.txt").write_bytes(release.replace(app.encode(), b"c"*40))
            with self.assertRaises(ValueError):
                publish(signer, repo, archive, dest)
            (repo / "RELEASE.txt").write_bytes(release)
            good = archive.read_bytes()
            archive.write_bytes(good.replace(b"layer\0", b"other\0", 1) if b"layer\0" in good else b"bad")
            with self.assertRaises((ValueError, tarfile.TarError)):
                publish(signer, repo, archive, dest)
            self.assertEqual(calls.count("sign-blob"), 1)
            archive.write_bytes(good)
            record = publish(signer, repo, archive, dest)
            self.assertEqual(record["release_commit"], app)
            self.assertEqual(record["bootstrap_commit"], boot)
            self.assertEqual(record["release_sha256"], hashlib.sha256(release).hexdigest())
            self.assertEqual((dest / record["oci_archive"]["path"]).read_bytes(), good)
            self.assertEqual(json.loads((dest / "MiOS-Data/manifest.json").read_bytes()), record)
            self.assertEqual((dest / "MiOS-Data/manifest.json.bundle").read_bytes(), b"fixture")
            # Exercise the actual restager with this publisher's output.
            code = (_PUBLISH_BIN.parent / "mios-stage-oci-archive").read_text(encoding="utf-8")
            code = code.split("<<'PY'\n", 1)[1].split("\nsource, data, target, label, repo =", 1)[0]
            scope = {}
            exec(compile(code, "stage-archive", "exec"), scope)
            scope["verify"] = lambda doc, sig: self.assertEqual((json.loads(doc), sig), (record, b"fixture"))
            target = dest / record["oci_archive"]["path"]
            target.write_bytes(b"incomplete")
            scope["stage"](archive, dest / "MiOS-Data", target, "MiOS-Data", dest / "MiOS-Repo")
            self.assertEqual(target.read_bytes(), good)
            (dest / "MiOS-Repo/RELEASE.txt").write_bytes(release.replace(boot.encode(), b"d"*40))
            with self.assertRaises(SystemExit):
                scope["stage"](archive, dest / "MiOS-Data", target, "MiOS-Data", dest / "MiOS-Repo")
            self.assertEqual(target.read_bytes(), good)
            with self.assertRaises(ValueError):
                publish(signer, repo, archive, dest)
            self.assertFalse(list(self.root.glob(".field-*")))

    def test_verify_only_does_not_require_private_signer(self):
        self.install_cosign()
        self.key.unlink()
        result = self.invoke("--verify-only", image="localhost:5000/unsigned-name@" + _DIGEST)
        self.assertEqual(0, result.returncode, result.stdout + result.stderr)
        self.assertIs(json.loads(result.stdout)["permitted_for_switch"], True)
        self.assertEqual(["verify"], [c[0] for c in self.actions()])

    def test_missing_cosign_rejects_sign_and_verify(self):
        for args in ((), ("--verify-only",)):
            with self.subTest(args=args):
                result = self.invoke(*args)
                data = self.rejected(result, bool(args))
                failure = data if args else data["signing"]
                self.assertIn("cosign is unavailable", failure["error"])
                self.assertEqual([], self.actions())

    def test_simulations_never_sign_verify_or_permit_switch(self):
        self.install_cosign()
        for flag in ("--mock", "--dry-run"):
            for args in ((), ("--verify-only",)):
                with self.subTest(flag=flag, args=args):
                    data = self.rejected(self.invoke(flag, *args), bool(args))
                    simulated = data if args else data["signing"]
                    self.assertIs(simulated["simulated"], True)
                    if not args:
                        self.assertIs(data["signing"]["success"], False)
        self.assertEqual([], self.actions())

    def test_missing_empty_directory_and_broken_signer_reject_without_tool_calls(self):
        self.install_cosign()
        for kind in ("missing", "empty", "directory", "broken"):
            with self.subTest(kind=kind):
                self.key.unlink(missing_ok=True)
                if kind == "empty":
                    self.key.touch()
                elif kind == "directory":
                    self.key.mkdir()
                elif kind == "broken":
                    self.key.symlink_to(self.root / "absent-key")
                data = self.rejected(self.invoke())
                self.assertIs(data["signing"]["success"], False)
                self.assertIn("readable, non-empty file", data["signing"]["error"])
                if kind == "directory":
                    self.key.rmdir()
        self.assertEqual([], self.actions())

    def test_missing_public_key_rejects_verification(self):
        self.install_cosign()
        self.pubkey.unlink()
        for args in ((), ("--verify-only",)):
            with self.subTest(args=args):
                data = self.rejected(self.invoke(*args), bool(args))
                proof = data if args else data["verification"]
                self.assertIn("readable, non-empty file", proof["error"])
        self.assertEqual(["sign"], [c[0] for c in self.actions()])

    def test_failed_signer_never_runs_verification_or_leaks_output(self):
        self.install_cosign()
        self.env["MIOS_TEST_FAIL_ACTION"] = "sign"
        data = self.rejected(self.invoke())
        self.assertIs(data["signing"]["success"], False)
        self.assertIn("exit 7", data["signing"]["error"])
        self.assertEqual(["sign"], [c[0] for c in self.actions()])

    def test_failed_verifier_after_sign_never_permits_switch(self):
        self.install_cosign()
        self.env["MIOS_TEST_FAIL_ACTION"] = "verify"
        data = self.rejected(self.invoke())
        self.assertIs(data["signing"]["success"], True)
        self.assertIn("exit 7", data["verification"]["error"])
        self.assertEqual(["sign", "verify"], [c[0] for c in self.actions()])

    def test_failed_verify_only_never_leaks_command_output(self):
        self.install_cosign()
        self.env["MIOS_TEST_FAIL_ACTION"] = "verify"
        self.rejected(self.invoke("--verify-only"), True)

    def test_executable_launch_error_is_bounded_json(self):
        executable = self.install_cosign()
        executable.write_text("invalid executable format\n")
        data = self.rejected(self.invoke())
        self.assertIn("could not run", data["signing"]["error"])
        self.assertEqual([], self.actions())

    def test_success_exit_without_valid_manifest_proof_is_rejected(self):
        self.install_cosign()
        for output in ("", "not-json", "null", "{}", "[]", "[null]", "[7]",
                       json.dumps([{}]), json.dumps([_payload("not-a-digest")]),
                       json.dumps([_payload(_DIGEST), _payload(_OTHER_DIGEST)])):
            with self.subTest(output=output):
                self.env["MIOS_TEST_VERIFY_JSON"] = output
                data = self.rejected(self.invoke("--verify-only"), True)
                self.assertIn("no unambiguous manifest proof", data["error"])

    def test_verified_digest_must_match_requested_digest(self):
        self.install_cosign()
        result = self.invoke("--verify-only", image="localhost:5000/mios@" + _OTHER_DIGEST)
        self.rejected(result, True)

    def test_multiple_signatures_for_one_digest_are_valid(self):
        self.install_cosign()
        self.env["MIOS_TEST_VERIFY_JSON"] = json.dumps([_payload(), _payload()])
        result = self.invoke("--verify-only")
        self.assertEqual(0, result.returncode, result.stdout + result.stderr)
        self.assertEqual(_DIGEST, json.loads(result.stdout)["digest"])


if __name__ == "__main__":
    unittest.main(verbosity=2)
