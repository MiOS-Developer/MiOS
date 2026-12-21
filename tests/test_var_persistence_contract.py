#!/usr/bin/env python3
# AI-hint: Offline two-sided fixture for the bootc runtime-state persistence contract (task_2506): classifies all shipped systemd service and tmpfiles.d write locations and rejects writes into immutable /usr.
# AI-doc: usr/share/doc/mios/manual/ch16-immutable-root-and-composefs-sealing.md
"""Check tracked state declarations, enforce immutable /usr boundaries, and model image replacement."""
from pathlib import Path
import re
import shutil
import tempfile
import tomllib
import unittest


ROOT = Path(__file__).resolve().parents[1]
VAR_DEFAULT_RE = re.compile(r"\$\{[A-Za-z0-9_]+:-([^}]+)\}")

# Narrow Type=oneshot chmod-only permission-repair units allowed ReadWritePaths under /usr.
USR_PERMISSION_REPAIR_UNITS = frozenset({
    "mios-additionalimagestores-perms.service",
    "mios-libexec-perms.service",
})

DIRECTORY_ROOTS = {
    "StateDirectory": "/var/lib",
    "CacheDirectory": "/var/cache",
    "LogsDirectory": "/var/log",
    "RuntimeDirectory": "/run",
}


def resolve_var_default(value: str) -> str:
    return VAR_DEFAULT_RE.sub(r"\1", value)


def tmpfiles_entries(text: str) -> list[tuple[int, str, str]]:
    out = []
    for lineno, line in enumerate(text.splitlines(), 1):
        fields = line.split("#", 1)[0].split()
        if len(fields) > 1 and fields[0] in {"d", "D", "v", "f", "F", "L", "L+", "w", "w+", "z", "Z"}:
            out.append((lineno, fields[0], fields[1]))
    return out


def tmpfiles_targets(path: Path) -> set[str]:
    return {target for _ln, kind, target in tmpfiles_entries(path.read_text(encoding="utf-8"))
            if kind in {"d", "D", "v", "f", "F", "L", "L+"}}


def unit_value(path: Path, key: str) -> str:
    match = re.search(rf"^{re.escape(key)}=(.+)$", path.read_text(encoding="utf-8"), re.M)
    if not match:
        raise AssertionError(f"{path.relative_to(ROOT)} has no {key} directive")
    return match.group(1).strip()


def path_root(path: str) -> str:
    path = resolve_var_default(path)
    if path == "%h" or path.startswith("%h/") or path == "~" or path.startswith("~/"):
        return "/home"
    if path == "%t" or path.startswith("%t/"):
        return "/run"
    if path == "/usr/local" or path.startswith("/usr/local/"):
        return "/usr/local"
    if path == "/.git" or path.startswith("/.git/"):
        return "/.git"
    if path == "/":
        return "/"
    return "/" + path.lstrip("/").split("/", 1)[0]


def retention_class(path: str) -> str | None:
    path = resolve_var_default(path)
    if path == "%h" or path.startswith("%h/") or path == "~" or path.startswith("~/"):
        return "persistent-home"
    if path == "%t" or path.startswith("%t/"):
        return "transient"
    if path == "/var/run" or path.startswith("/var/run/"):
        return "transient"
    if path == "/usr/local" or path.startswith("/usr/local/"):
        return "local-overlay"
    if path == "/.git" or path.startswith("/.git/"):
        return "git-root-optional"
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


def audit_service_text(unit_name: str, text: str) -> tuple[set[str], set[str], list[str]]:
    """Audit one systemd service unit's runtime write paths.

    Returns (roots, classes, violations). Persistent state or write directives targeting
    immutable /usr (outside the explicit chmod-only permission-repair oneshots) fail.
    """
    roots: set[str] = set()
    classes: set[str] = set()
    violations: list[str] = []

    is_oneshot = bool(re.search(r"^Type=oneshot\s*$", text, re.M))
    runs_chmod_only = bool(re.search(r"^ExecStart=/usr/bin/chmod\b", text, re.M))

    for directive, prefix in DIRECTORY_ROOTS.items():
        for value in re.findall(rf"^{directive}=(.+)$", text, re.M):
            for raw in value.split():
                entry = resolve_var_default(raw.lstrip("-+!").split(":", 1)[0])
                if not entry:
                    continue
                location = entry if entry.startswith("/") else f"{prefix}/{entry}"
                if not (location == prefix or location.startswith(prefix + "/")):
                    violations.append(f"{unit_name}: {directive}={raw} resolves outside {prefix} ({location})")
                cls = retention_class(location)
                if cls is None:
                    violations.append(f"{unit_name}: unclassified {directive} path {location}")
                else:
                    roots.add(path_root(location))
                    classes.add(cls)
                if path_root(location) == "/usr":
                    violations.append(f"{unit_name}: {directive}={raw} targets immutable /usr ({location})")

    for directive in ("ReadWritePaths", "WorkingDirectory"):
        for value in re.findall(rf"^{directive}=(.+)$", text, re.M):
            for raw in value.split():
                entry = resolve_var_default(raw.lstrip("-+!").split(":", 1)[0])
                if not entry:
                    continue
                cls = retention_class(entry)
                if cls is None:
                    violations.append(f"{unit_name}: unclassified {directive} path {entry}")
                    continue
                rt = path_root(entry)
                roots.add(rt)
                classes.add(cls)
                if rt == "/usr":
                    if directive == "WorkingDirectory":
                        violations.append(f"{unit_name}: WorkingDirectory={raw} targets immutable /usr")
                    elif not (unit_name in USR_PERMISSION_REPAIR_UNITS and is_oneshot and runs_chmod_only):
                        violations.append(
                            f"{unit_name}: ReadWritePaths={raw} writes under immutable /usr"
                        )

    return roots, classes, violations


def audit_tmpfiles_text(filename: str, text: str) -> tuple[set[str], set[str], list[str]]:
    """Audit one tmpfiles.d config; reject file-write rules (f/F/w/w+) targeting immutable /usr."""
    roots: set[str] = set()
    classes: set[str] = set()
    violations: list[str] = []
    for lineno, kind, target in tmpfiles_entries(text):
        cls = retention_class(target)
        if cls is None:
            violations.append(f"{filename}:{lineno}: unclassified tmpfiles target {target}")
            continue
        rt = path_root(target)
        roots.add(rt)
        classes.add(cls)
        if rt == "/usr" and kind in {"f", "F", "w", "w+"}:
            violations.append(f"{filename}:{lineno}: tmpfiles rule '{kind} {target}' writes into immutable /usr")
    return roots, classes, violations


def audit_quadlet_volumes(name: str, volumes: list[str]) -> tuple[set[str], set[str], list[str]]:
    """Audit Quadlet Volume= specs; any /usr host mount (outside /usr/local) must be :ro."""
    roots: set[str] = set()
    classes: set[str] = set()
    violations: list[str] = []
    for raw in volumes:
        resolved = resolve_var_default(raw)
        parts = resolved.split(":")
        source = parts[0]
        opts = set(parts[2].split(",")) if len(parts) > 2 and parts[2] else set()
        if not source.startswith(("/", "%h", "%t", "~/")):
            continue
        cls = retention_class(source)
        if cls is None:
            violations.append(f"{name}: unclassified Quadlet host volume {source}")
            continue
        rt = path_root(source)
        roots.add(rt)
        classes.add(cls)
        if rt == "/usr" and "ro" not in opts:
            violations.append(f"{name}: Quadlet volume {raw!r} mounts immutable /usr without :ro")
    return roots, classes, violations


class VarPersistenceContractTests(unittest.TestCase):
    def test_tracked_tmpfiles_units_and_quadlets_match_documented_path_classes(self):
        manual = (ROOT / "usr/share/doc/mios/manual/ch16-immutable-root-and-composefs-sealing.md").read_text(
            encoding="utf-8"
        )
        ssot = tomllib.loads((ROOT / "usr/share/mios/mios.toml").read_text(encoding="utf-8"))

        tmpfiles: set[str] = set()
        roots: set[str] = set()
        classes: set[str] = set()
        violations: list[str] = []

        for path in sorted((ROOT / "usr/lib/tmpfiles.d").glob("*.conf")):
            text = path.read_text(encoding="utf-8", errors="replace")
            tmpfiles.update(tmpfiles_targets(path))
            r, c, v = audit_tmpfiles_text(path.name, text)
            roots.update(r)
            classes.update(c)
            violations.extend(v)

        service_count = 0
        for base in ("usr/lib/systemd/system", "usr/lib/systemd/user"):
            for unit in sorted((ROOT / base).rglob("*.service")):
                if not unit.is_file():
                    continue
                service_count += 1
                r, c, v = audit_service_text(unit.name, unit.read_text(encoding="utf-8", errors="replace"))
                roots.update(r)
                classes.update(c)
                violations.extend(v)
        self.assertGreater(service_count, 50, "expected shipped systemd services to be audited")

        # Audit tracked .container Quadlets (e.g. user Quadlets) and SSOT [containers.*] definitions.
        for unit in sorted((ROOT / "usr/share/containers/systemd").rglob("*.container")):
            if not unit.is_file():
                continue
            vols = re.findall(r"^Volume=(.+)$", unit.read_text(encoding="utf-8", errors="replace"), re.M)
            r, c, v = audit_quadlet_volumes(unit.name, vols)
            roots.update(r)
            classes.update(c)
            violations.extend(v)

        containers = ssot.get("containers") or {}
        self.assertIn("mios-pgvector", containers)
        self.assertIn("mios-llm-light", containers)
        for name, tbl in sorted(containers.items()):
            if not isinstance(tbl, dict):
                continue
            vols = (tbl.get("Container") or {}).get("Volume") or []
            if isinstance(vols, str):
                vols = [vols]
            r, c, v = audit_quadlet_volumes(f"mios.toml:[containers.{name}]", list(vols))
            roots.update(r)
            classes.update(c)
            violations.extend(v)

        self.assertEqual(violations, [], "\n".join(violations))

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

        home_mount = (ROOT / "usr/lib/systemd/system/var-home.mount").read_text(encoding="utf-8")
        self.assertIn("Where=/var/home", home_mount)
        self.assertIn("What=mios@.cephfs=/home", home_mount)

        state = unit_value(ROOT / "usr/lib/systemd/system/mios-open-terminal.service", "StateDirectory")
        cache = unit_value(ROOT / "usr/lib/systemd/system/mios-finetune-serve.service", "CacheDirectory")
        runtime = unit_value(ROOT / "usr/lib/systemd/system/mios-agent-pipe.service", "RuntimeDirectory")
        self.assertEqual("/var/lib/" + state, "/var/lib/mios/open-terminal")
        self.assertEqual("/var/cache/" + cache, "/var/cache/mios/finetune")
        self.assertEqual("/run/" + runtime, "/run/mios-agent-pipe")

        pg_vols = [resolve_var_default(v) for v in containers["mios-pgvector"]["Container"]["Volume"]]
        llm_vols = [resolve_var_default(v) for v in containers["mios-llm-light"]["Container"]["Volume"]]
        self.assertIn("/var/lib/mios/pgvector:/var/lib/postgresql/data:Z", pg_vols)
        self.assertIn("/var/lib/mios/llamacpp/slots:/var/lib/mios/llamacpp/slots:Z", llm_vols)
        self.assertIn("/usr/share/mios/llamacpp/models:/models:ro", llm_vols)

        for fact in (
            "/var/lib/mios/pgvector",
            "/run",
            "/tmp",
            "/srv/mios/forge",
            "controlled bootc update cycle",
            "mios-additionalimagestores-perms.service",
            "mios-libexec-perms.service",
        ):
            self.assertIn(fact, manual)
        for root in roots:
            if root == "/":
                needle = "`/` bind-mounted"
            elif root == "/.git":
                needle = "`/.git`"
            else:
                needle = f"`{root}/"
            self.assertIn(needle, manual, f"manual omits tracked write-path class {root}")
        documented_expectations = {
            "persistent": "Persists when the image deployment is replaced",
            "persistent-home": "Maps to `/var/home`",
            "merged-config": "three-way merge rules",
            "local-overlay": "/var/usrlocal",
            "image-replaced": "replaced by the selected deployment",
            "transient": "do not expect it to survive reboot or image replacement",
            "device-runtime": "device",
            "kernel-runtime": "kernel",
            "external-mount": "External mount lifetime is controlled",
            "unverified-target-backing": "Retention is unverified",
            "git-root-optional": "git-root FHS",
            "inherits-host-path": "inherits the host path's rule",
        }
        for expectation in classes:
            self.assertIn(
                documented_expectations[expectation],
                manual,
                f"manual omits retention expectation {expectation}",
            )

    def test_negative_service_writing_persistent_state_under_usr_fails(self):
        cases = [
            (
                "mios-bad-rw.service",
                "[Service]\nType=simple\nExecStart=/usr/bin/true\nReadWritePaths=/usr/share/mios/state\n",
                "/usr/share/mios/state",
            ),
            (
                "mios-bad-state.service",
                "[Service]\nType=simple\nExecStart=/usr/bin/true\nStateDirectory=/usr/lib/mios-bad\n",
                "StateDirectory=",
            ),
            (
                "mios-bad-cache.service",
                "[Service]\nType=simple\nExecStart=/usr/bin/true\nCacheDirectory=/usr/cache/mios-bad\n",
                "CacheDirectory=",
            ),
            (
                "mios-bad-workdir.service",
                "[Service]\nType=simple\nExecStart=/usr/bin/true\nWorkingDirectory=/usr/share/mios\n",
                "WorkingDirectory=",
            ),
        ]
        for unit_name, body, needle in cases:
            with self.subTest(unit=unit_name):
                _roots, _classes, violations = audit_service_text(unit_name, body)
                self.assertTrue(violations, f"planted immutable /usr write in {unit_name} must fail")
                self.assertTrue(any(needle in v for v in violations), violations)

    def test_negative_tmpfiles_and_quadlet_writes_under_usr_fail(self):
        _r, _c, tf_viol = audit_tmpfiles_text(
            "99-bad.conf",
            "f /usr/share/mios/runtime.db 0644 root root -\n",
        )
        self.assertTrue(tf_viol)
        self.assertIn("/usr/share/mios/runtime.db", tf_viol[0])

        _r, _c, q_viol = audit_quadlet_volumes(
            "mios-bad.container",
            ["/usr/share/mios/data:/data:Z"],
        )
        self.assertTrue(q_viol)
        self.assertIn("without :ro", q_viol[0])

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
            self.assertEqual("new image", (current / "usr/share/mios/release").read_text(encoding="utf-8"))
            self.assertFalse(image_marker.exists())
            self.assertFalse(runtime_marker.exists())
            self.assertFalse(temp_marker.exists())


if __name__ == "__main__":
    unittest.main()
