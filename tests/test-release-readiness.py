#!/usr/bin/env python3
# AI-hint: Release prep must fail before any build on stale, dirty, unverified or space-starved input.
import copy
from datetime import datetime, timezone
import importlib.util
import json
from pathlib import Path
import tempfile
import unittest
from unittest.mock import patch


ROOT = Path(__file__).resolve().parents[1]
spec = importlib.util.spec_from_file_location("release_preflight", ROOT / "tools/check-release-readiness.py")
prep = importlib.util.module_from_spec(spec)
spec.loader.exec_module(prep)
REV = "a" * 40
NOW = datetime(2026, 12, 20, 18, tzinfo=timezone.utc)
REQUIRED = {"ps5", "b550"}
EVIDENCE = {
    "source_commit": REV,
    "required_work_committed": True,
    "reviewed_by": "fixture reviewer",
    "reviewed_at": "2026-12-20T17:55:00Z",
    "expires_at": "2026-12-20T18:30:00Z",
    "live": {
        host: {"status": "verified", "running_revision": REV,
               "checked_at": "2026-12-20T17:45:00Z", "evidence_ref": "fixture"}
        for host in REQUIRED
    },
}


class ReleasePrep(unittest.TestCase):
    def test_exact_canonical_remote_main_and_clean_full_clone(self):
        with tempfile.TemporaryDirectory() as d:
            root = Path(d)
            (root / ".git").mkdir()
            good = ["https://github.com/MiOS-Developer/MiOS.git", REV, f"{REV}\trefs/heads/main", "", "H Containerfile\0"]
            with patch.object(prep, "command", side_effect=good) as query:
                self.assertEqual(prep.release_revision(root), REV)
                self.assertIn("--untracked-files=all", query.call_args_list[3].args)
            for i, value in ((0, "https://example.invalid/mios.git"),
                             (2, f"{'b' * 40}\trefs/heads/main"),
                             (3, "?? pending-feature"), (4, "S Containerfile\0"), (4, "h Containerfile\0")):
                bad = good.copy()
                bad[i] = value
                with self.subTest(i=i), patch.object(prep, "command", side_effect=bad):
                    with self.assertRaises(prep.Refused):
                        prep.release_revision(root)
            (root / ".staged-portal").mkdir()
            with patch.object(prep, "command", side_effect=good):
                with self.assertRaisesRegex(prep.Refused, "staged-portal"):
                    prep.release_revision(root)

    def test_linked_worktree_refused_without_querying_git(self):
        with tempfile.TemporaryDirectory() as d:
            root = Path(d)
            (root / ".git").write_text("gitdir: /owned/worktree")
            with patch.object(prep, "command") as query:
                with self.assertRaisesRegex(prep.Refused, "full MiOS clone"):
                    prep.release_revision(root)
                query.assert_not_called()

    def test_evidence_requires_exact_revision_all_hosts_and_fresh_review(self):
        prep.check_evidence(EVIDENCE, REV, REQUIRED, NOW)
        variations = (
            lambda e: e.update(required_work_committed=False),
            lambda e: e.update(source_commit="b" * 40),
            lambda e: e.update(expires_at="2026-12-20T17:59:00Z"),
            lambda e: e.update(reviewed_at="2026-12-20T18:01:00Z"),
            lambda e: e["live"].pop("ps5"),
            lambda e: e["live"]["ps5"].update(running_revision="b" * 40),
            lambda e: e["live"]["ps5"].update(evidence_ref=""),
            lambda e: e["live"]["ps5"].update(checked_at="2026-12-20T18:01:00Z"),
            lambda e: e["live"]["ps5"].update(status="failed"),
        )
        for mutate in variations:
            bad = copy.deepcopy(EVIDENCE)
            mutate(bad)
            with self.assertRaises(prep.Refused):
                prep.check_evidence(bad, REV, REQUIRED, NOW)

    def test_remote_mount_rejects_missing_mount_wrong_uuid_readonly_and_nested_mount(self):
        expected = "aaaaaaaa-aaaa-4aaa-8aaa-aaaaaaaaaaaa"
        with tempfile.TemporaryDirectory() as d:
            root = Path(d)
            mount = root / "vault"
            graph = mount / "graph"
            images = mount / "images"
            graph.mkdir(parents=True)
            images.mkdir()
            stores = {"Podman graph root": graph, "Podman imagestore": images}
            good = {"target": str(mount), "fstype": "ext4", "uuid": expected,
                    "options": "rw,relatime"}
            def data(row):
                return json.dumps({"filesystems": [row]})
            with patch.object(prep, "command", side_effect=[data(good)] * 3) as query:
                prep.checked_remote_mount(root, mount, expected, stores)
                self.assertIn("--mountpoint", query.call_args_list[0].args)
                self.assertIn("--target", query.call_args_list[1].args)
            for row in ({"target": str(root), "fstype": "ext4", "uuid": expected, "options": "rw"},
                        {**good, "uuid": "11111111-1111-1111-1111-111111111111"},
                        {**good, "fstype": "cifs"}, {**good, "options": "ro,relatime"}):
                with self.subTest(row=row), patch.object(prep, "command", return_value=data(row)):
                    with self.assertRaisesRegex(prep.Refused, "wrong mount, filesystem UUID or access"):
                        prep.checked_remote_mount(root, mount, expected, stores)
            with patch.object(prep, "command", side_effect=prep.Refused("could not verify findmnt")):
                with self.assertRaisesRegex(prep.Refused, "not verifiable"):
                    prep.checked_remote_mount(root, mount, expected, stores)
            with patch.object(prep, "command", side_effect=[data(good), data({**good, "target": str(graph)})]):
                with self.assertRaisesRegex(prep.Refused, "wrong mount"):
                    prep.checked_remote_mount(root, mount, expected, stores)
            with patch.object(prep, "command", return_value=data(good)):
                with self.assertRaisesRegex(prep.Refused, "outside"):
                    prep.checked_remote_mount(root, mount, expected, {"Podman graph root": root})
            for path, identifier in ((mount, None), (None, expected)):
                with self.assertRaisesRegex(prep.Refused, "requires both"):
                    prep.checked_remote_mount(root, path, identifier, stores)

    def test_graphroot_and_host_volume_are_separate_gates(self):
        with tempfile.TemporaryDirectory() as d:
            root = Path(d)
            (root / "usr/share/mios").mkdir(parents=True)
            (root / "usr/share/mios/mios.toml").write_text("[preflight.build]\nmin_disk_free_gb=20\n")
            graph, tmp, images, host = (root / s for s in ("graph", "tmp", "images", "host"))
            for directory in (graph, tmp, images, host):
                directory.mkdir()
            store = json.dumps({"graphRoot": str(graph), "imageCopyTmpDir": str(tmp),
                                "imageStore": {"number": 5}, "graphOptions": {"imagestore": str(images)}})
            with patch.object(prep.platform, "release", return_value="generic"), \
                    patch.object(prep, "command", return_value=store), patch.dict(prep.os.environ, {}, clear=True):
                for tight in (graph, tmp, images, host, None):
                    with patch.object(prep.shutil, "disk_usage") as usage:
                        usage.side_effect = lambda p: type("Disk", (), {"free": (19 if p == tight else 20) * prep.GIB})
                        if tight is None:
                            prep.check_headroom(root, host)
                            self.assertEqual([c.args[0] for c in usage.call_args_list], [root, graph, tmp, images, host])
                        else:
                            with self.assertRaisesRegex(prep.Refused, "below the 20 GiB working floor"):
                                prep.check_headroom(root, host)
            with patch.object(prep.platform, "release", return_value="microsoft-standard-WSL2"), \
                    patch.object(prep, "command") as query:
                with self.assertRaisesRegex(prep.Refused, "requires --backing-store"):
                    prep.check_headroom(root, None)
                query.assert_not_called()


if __name__ == "__main__":
    unittest.main()
