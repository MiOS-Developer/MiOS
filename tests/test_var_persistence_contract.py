#!/usr/bin/env python3
# AI-hint: Offline fixture for the bootc runtime-state retention contract.
# AI-doc: usr/share/doc/mios/manual/ch16-immutable-root-and-composefs-sealing.md
"""Check tracked state declarations and model image replacement without a host update."""
from pathlib import Path
import re
import shutil
import tempfile
import unittest


ROOT = Path(__file__).resolve().parents[1]


def tmpfiles_targets(path: Path) -> set[str]:
    targets = set()
    for line in path.read_text(encoding="utf-8").splitlines():
        fields = line.split("#", 1)[0].split()
        if len(fields) > 1 and fields[0] in {"d", "D", "v", "f", "F", "L+"}:
            targets.add(fields[1])
    return targets


def unit_value(path: Path, key: str) -> str:
    match = re.search(rf"^{re.escape(key)}=(.+)$", path.read_text(encoding="utf-8"), re.M)
    if not match:
        raise AssertionError(f"{path.relative_to(ROOT)} has no {key} directive")
    return match.group(1).strip()


def path_root(path: str) -> str:
    if path == "%h" or path.startswith("%h/") or path == "~" or path.startswith("~/"):
        return "/home"
    if path == "%t" or path.startswith("%t/"):
        return "/run"
    if path == "/":
        return "/"
    return "/" + path.lstrip("/").split("/", 1)[0]


def retention_class(path: str) -> str | None:
    if path == "%h" or path.startswith("%h/") or path == "~" or path.startswith("~/"):
        return "persistent-home"
    if path == "%t" or path.startswith("%t/"):
        return "transient"
    if path == "/var/run" or path.startswith("/var/run/"):
        return "transient"
    return {
        "/var": "persistent",
        "/home": "persistent",
        "/nix": "persistent",
        "/etc": "merged-config",
        "/usr": "image-replaced",
        "/run": "transient",
        "/tmp": "transient",
        "/dev": "device-runtime",
        "/sys": "kernel-runtime",
        "/mnt": "external-mount",
        "/srv": "unverified-target-backing",
        "/": "inherits-host-path",
    }.get(path_root(path))


class VarPersistenceContractTests(unittest.TestCase):
    def test_tracked_tmpfiles_units_and_quadlets_match_documented_path_classes(self):
        manual = (ROOT / "usr/share/doc/mios/manual/ch16-immutable-root-and-composefs-sealing.md").read_text()
        tmpfiles = set()
        for path in (ROOT / "usr/lib/tmpfiles.d").glob("*.conf"):
            tmpfiles.update(tmpfiles_targets(path))
        roots = set()
        classes = set()
        for path in tmpfiles:
            expected = retention_class(path)
            self.assertIsNotNone(expected, f"unclassified tracked tmpfiles target: {path}")
            roots.add(path_root(path))
            classes.add(expected)

        directory_roots = {
            "StateDirectory": "/var/lib",
            "CacheDirectory": "/var/cache",
            "LogsDirectory": "/var/log",
            "RuntimeDirectory": "/run",
        }
        units = []
        for base in ("usr/lib/systemd/system", "usr/lib/systemd/user", "usr/share/containers/systemd"):
            units.extend(p for p in (ROOT / base).rglob("*") if p.is_file()
                         and p.suffix in {".service", ".container"})
        for unit in units:
            for directive, prefix in directory_roots.items():
                for value in re.findall(rf"^{directive}=(.+)$", unit.read_text(errors="replace"), re.M):
                    for entry in value.split():
                        entry = entry.lstrip("-").split(":", 1)[0]
                        location = entry if entry.startswith("/") else f"{prefix}/{entry}"
                        self.assertTrue(location == prefix or location.startswith(prefix + "/"),
                                        f"{unit.relative_to(ROOT)} {directive} has unexpected path {location}")
                        self.assertIsNotNone(retention_class(location), f"unclassified unit path {location}")
                        roots.add(path_root(location))
                        classes.add(retention_class(location))

            if unit.suffix == ".container":
                for value in re.findall(r"^Volume=(.+)$", unit.read_text(errors="replace"), re.M):
                    source = value.split(":", 1)[0]
                    if source.startswith(("/", "%h", "%t", "~/")):
                        expected = retention_class(source)
                        self.assertIsNotNone(expected,
                                             f"unclassified Quadlet host volume {source} in {unit.name}")
                        roots.add(path_root(source))
                        classes.add(expected)

        for path in (
            "/var/lib/mios/agent-pipe",
            "/var/lib/mios/llamacpp/slots",
            "/var/lib/mios/pgvector",
            "/var/cache/mios/crawl4ai",
            "/var/log/mios/forge",
            "/var/home",
            "/var/nix",
        ):
            self.assertIn(path, tmpfiles)
            self.assertTrue(path.startswith("/var/"))

        home_mount = (ROOT / "usr/lib/systemd/system/var-home.mount").read_text()
        self.assertIn("Where=/var/home", home_mount)
        self.assertIn("What=mios@.cephfs=/home", home_mount)

        state = unit_value(ROOT / "usr/lib/systemd/system/mios-open-terminal.service", "StateDirectory")
        cache = unit_value(ROOT / "usr/lib/systemd/system/mios-finetune-serve.service", "CacheDirectory")
        runtime = unit_value(ROOT / "usr/lib/systemd/system/mios-agent-pipe.service", "RuntimeDirectory")
        self.assertEqual("/var/lib/" + state, "/var/lib/mios/open-terminal")
        self.assertEqual("/var/cache/" + cache, "/var/cache/mios/finetune")
        self.assertEqual("/run/" + runtime, "/run/mios-agent-pipe")

        pgvector = (ROOT / "usr/share/containers/systemd/mios-pgvector.container").read_text()
        llamacpp = (ROOT / "usr/share/containers/systemd/mios-llm-light.container").read_text()
        self.assertIn("Volume=/var/lib/mios/pgvector:/var/lib/postgresql/data:Z", pgvector)
        self.assertIn("Volume=/var/lib/mios/llamacpp/slots:/var/lib/mios/llamacpp/slots:Z", llamacpp)
        self.assertIn("Volume=/usr/share/mios/llamacpp/models:/models:ro", llamacpp)

        for fact in ("/var/lib/mios/pgvector", "/run", "/tmp", "/srv/mios/forge",
                     "controlled bootc update cycle"):
            self.assertIn(fact, manual)
        for root in roots:
            needle = "`/` bind-mounted" if root == "/" else f"`{root}/"
            self.assertIn(needle, manual, f"manual omits tracked write-path class {root}")
        documented_expectations = {
            "persistent": "Persists when the image deployment is replaced",
            "persistent-home": "Maps to `/var/home`",
            "merged-config": "three-way merge rules",
            "image-replaced": "replaced by the selected deployment",
            "transient": "do not expect it to survive reboot or image replacement",
            "device-runtime": "device",
            "kernel-runtime": "kernel",
            "external-mount": "External mount lifetime is controlled",
            "unverified-target-backing": "Retention is unverified",
            "inherits-host-path": "inherits the host path's rule",
        }
        for expectation in classes:
            self.assertIn(documented_expectations[expectation], manual,
                          f"manual omits retention expectation {expectation}")

    def test_offline_image_replacement_fixture_preserves_var_and_clears_runtime(self):
        with tempfile.TemporaryDirectory(prefix="mios-var-persistence-") as temp:
            root = Path(temp)
            current = root / "current"
            next_image = root / "next-image"
            var = root / "var"
            run = root / "run"

            (current / "usr/share/mios").mkdir(parents=True)
            (current / "usr/share/mios/release").write_text("old image", encoding="utf-8")
            image_marker = current / "usr/share/mios/runtime-write-marker"
            image_marker.write_text("image-tree state", encoding="utf-8")
            (next_image / "usr/share/mios").mkdir(parents=True)
            (next_image / "usr/share/mios/release").write_text("new image", encoding="utf-8")
            state_markers = (
                "lib/mios/pgvector/persistence-marker",
                "cache/mios/crawl4ai/persistence-marker",
                "log/mios/forge/persistence-marker",
                "home/mios/persistence-marker",
            )
            for relative in state_markers:
                marker = var / relative
                marker.parent.mkdir(parents=True, exist_ok=True)
                marker.write_text("retained state", encoding="utf-8")
            runtime_marker = run / "mios-agent-pipe/session-marker"
            runtime_marker.parent.mkdir(parents=True)
            runtime_marker.write_text("transient session", encoding="utf-8")
            temp_marker = root / "tmp/mios-temp-marker"
            temp_marker.parent.mkdir(parents=True)
            temp_marker.write_text("temporary state", encoding="utf-8")

            # Model bootc replacing the image tree and reboot recreating /run.
            shutil.rmtree(current / "usr")
            shutil.copytree(next_image / "usr", current / "usr")
            shutil.rmtree(run)
            run.mkdir()
            shutil.rmtree(root / "tmp")
            (root / "tmp").mkdir()

            for relative in state_markers:
                self.assertEqual("retained state", (var / relative).read_text(encoding="utf-8"))
            self.assertEqual("new image", (current / "usr/share/mios/release").read_text())
            self.assertFalse(image_marker.exists())
            self.assertFalse(runtime_marker.exists())
            self.assertFalse(temp_marker.exists())


if __name__ == "__main__":
    unittest.main()
