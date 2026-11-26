# AI-hint: Isolated mutable release transactions and negative controls; never targets the running root.
# AI-related: usr/libexec/mios/mios-mutable-deploy.py, usr/share/doc/mios/concepts/deploy-model.md
import copy
import importlib.util
from pathlib import Path
import shutil
import subprocess
import tempfile
import unittest
from unittest.mock import patch

ROOT = Path(__file__).resolve().parents[4]
SPEC = importlib.util.spec_from_file_location("mutable", ROOT / "usr/libexec/mios/mios-mutable-deploy.py")
M = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(M)
PACKAGES = [{"name": "bash", "arch": "x86_64", "evr": "0:5.3-1.fc45"},
            {"name": "fedora-release-common", "arch": "noarch", "evr": "0:45-1"}]


class MutableRelease(unittest.TestCase):
    def setUp(self):
        self.temporary = tempfile.TemporaryDirectory(prefix="mios-mutable-fixture-")
        self.addCleanup(self.temporary.cleanup)
        self.base = Path(self.temporary.name)
        self.artifact = self.base / "artifact"
        self.root = self.base / "host"
        self.source = self.base / "source"
        self.image = self.artifact / "rootfs"
        for path in (self.root, self.source, self.image):
            path.mkdir(parents=True)
        self.write(self.source, "README.md", "release source\n")
        self.write(self.source, "usr/share/mios/payload", "new payload\n")
        self.write(self.source, "etc/mios/operator.toml", "vendor placeholder\n")
        self.cmd("git", "init", "--initial-branch=main", str(self.source))
        self.cmd("git", "-C", str(self.source), "config", "user.name", "Isolated Test")
        self.cmd("git", "-C", str(self.source), "config", "user.email", "fixture@example.invalid")
        self.cmd("git", "-C", str(self.source), "add", "README.md", "usr", "etc")
        self.cmd("git", "-C", str(self.source), "commit", "-m", "fixture release")
        self.commit = self.cmd("git", "-C", str(self.source), "rev-parse", "HEAD").strip()
        self.cmd("git", "-C", str(self.source), "bundle", "create", str(self.artifact / "source.bundle"), "HEAD")
        for name in ("README.md", "usr/share/mios/payload", "etc/mios/operator.toml"):
            self.write(self.image, name, (self.source / name).read_text())
        self.write(self.image, "usr/lib/os-release", 'ID="fedora"\nVERSION_ID="45"\n')
        self.write(self.root, "usr/lib/os-release", 'ID="fedora"\nVERSION_ID="45"\n')
        self.write(self.root, "etc/mios/operator.toml", "operator secret, never staged\n")
        self.write(self.root, "home/person/project", "private project\n")
        self.write(self.root, "usr/local/sbin/ps5-control", "custom hardware\n")
        self.write(self.root, "boot/kernel", "custom kernel\n")
        self.rpm = patch.object(M, "rpm_inventory", return_value=copy.deepcopy(PACKAGES))
        self.rpm.start()
        self.addCleanup(self.rpm.stop)
        real_run = M.run
        def runner(argv, **kwargs):
            if argv[0] == "rpm":
                return "/usr/lib/os-release\tfedora-release\t" + M.sha(self.image / "usr/lib/os-release") + "\t\t33188\t8\t\n"
            return real_run(argv, **kwargs)
        self.run_patch = patch.object(M, "run", side_effect=runner)
        self.run_patch.start()
        self.addCleanup(self.run_patch.stop)
        self.manifest = M.seal(self.artifact, self.commit, "sha256:" + "a" * 64)

    def cmd(self, *args):
        return subprocess.run(args, text=True, capture_output=True, check=True).stdout

    def write(self, root, name, value):
        path = root / name
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_text(value)
        return path

    def inventory(self):
        return M.inventory(self.root, self.manifest)

    def plan(self, baseline=None, reviews=None):
        return M.plan(self.manifest, self.inventory(), baseline, reviews)

    def test_seal_excludes_state_hardware_and_requires_exact_bundle(self):
        for name in self.manifest["files"]:
            self.assertFalse(M.preserved(name))
        self.assertNotIn("etc/mios/operator.toml", self.manifest["files"])
        with self.assertRaisesRegex(M.Refusal, "does not match"):
            M.seal(self.artifact, "b" * 40, "sha256:" + "a" * 64)

    def test_seal_refuses_missing_full_source_payload(self):
        (self.image / "README.md").unlink()
        with self.assertRaisesRegex(M.Refusal, "source-tracked payload missing"):
            M.seal(self.artifact, self.commit, "sha256:" + "a" * 64)

    def test_artifact_tamper_and_preserved_path_are_rejected(self):
        self.write(self.image, "usr/share/mios/payload", "tampered")
        with self.assertRaisesRegex(M.Refusal, "payload changed"):
            M.validate_artifact(self.artifact)
        self.write(self.image, "usr/share/mios/payload", "new payload\n")
        bad = copy.deepcopy(self.manifest)
        bad["files"]["etc/passwd"] = bad["files"]["README.md"]
        M.atomic_json(self.artifact / "release.json", bad)
        with self.assertRaisesRegex(M.Refusal, "preserved"):
            M.validate_artifact(self.artifact)

    def test_unknown_existing_file_is_conflict_not_overwrite(self):
        self.write(self.root, "usr/share/mios/payload", "live manual fix")
        result = self.plan()
        self.assertFalse(result["ready"])
        self.assertTrue(any("live change" in item for item in result["blockers"]))

    def test_matching_baseline_or_exact_review_allows_replace(self):
        self.write(self.root, "usr/share/mios/payload", "reviewed live fix")
        live = self.inventory()
        baseline = {"files": {"usr/share/mios/payload": live["files"]["usr/share/mios/payload"]}}
        self.assertTrue(self.plan(baseline=baseline)["ready"])
        self.assertTrue(self.plan(reviews=baseline)["ready"])
        self.write(self.root, "usr/share/mios/payload", "changed again")
        self.assertFalse(self.plan(reviews=baseline)["ready"])

    def test_package_and_fedora_mismatch_block_apply(self):
        with patch.object(M, "rpm_inventory", return_value=PACKAGES[1:]):
            self.assertFalse(self.plan()["ready"])
        older = [dict(p, evr="0:44-1") if p["name"] == "fedora-release-common" else p for p in PACKAGES]
        with patch.object(M, "rpm_inventory", return_value=older):
            self.assertTrue(any("Fedora" in item for item in self.plan()["blockers"]))

    def test_kernel_firmware_package_preservation(self):
        manifest = copy.deepcopy(self.manifest)
        manifest["packages"] += [{"name": "linux-ps5", "arch": "x86_64", "evr": "0:8.0-1"},
                                 {"name": "linux-firmware", "arch": "noarch", "evr": "0:new-1"},
                                 {"name": "kernel-core", "arch": "x86_64", "evr": "0:new-1"}]
        self.assertEqual(M.package_plan(manifest, self.inventory()), [])

    def test_rpm_bytes_cannot_be_overwritten_by_payload_update(self):
        self.write(self.root, "usr/lib/os-release", "locally modified RPM file")
        result = self.plan()
        self.assertTrue(any("RPM-owned bytes differ" in item for item in result["blockers"]))

    def test_symlink_ancestor_and_path_traversal_are_blocked(self):
        shutil.rmtree(self.root / "usr/share", ignore_errors=True)
        (self.root / "usr/share").symlink_to(self.base)
        self.assertTrue(self.inventory()["errors"])
        for name in ("../escape", "/etc/passwd", "usr/../etc/passwd", "usr//bin/a"):
            with self.subTest(path=name), self.assertRaises(M.Refusal):
                M.relative(name)

    def test_apply_exact_parity_git_without_staging_state_and_rollback(self):
        transaction = self.base / "transaction"
        result = self.plan()
        self.assertTrue(result["ready"])
        receipt = M.apply(self.artifact, self.root, result, transaction)
        self.assertFalse(receipt["activation_complete"])
        self.assertEqual(receipt["release_commit"], self.commit)
        self.assertEqual(M.git(self.root / ".git", self.root, "rev-parse", "HEAD").strip(), self.commit)
        self.assertEqual(M.git(self.root / ".git", self.root, "diff", "--cached", "--name-only"), "")
        self.assertEqual(M.git(self.root / ".git", self.root, "show", ":etc/mios/operator.toml"), "vendor placeholder\n")
        self.assertEqual((self.root / "etc/mios/operator.toml").read_text(), "operator secret, never staged\n")
        self.assertEqual((self.root / "home/person/project").read_text(), "private project\n")
        self.assertEqual((self.root / "boot/kernel").read_text(), "custom kernel\n")
        self.assertEqual((self.root / "usr/local/sbin/ps5-control").read_text(), "custom hardware\n")
        self.assertFalse(result["deletions"])
        self.assertFalse(result["restarts"])
        M.rollback(transaction, self.root)
        self.assertFalse((self.root / ".git").exists())
        self.assertFalse((self.root / "usr/share/mios/payload").exists())
        self.assertTrue((self.root / "home/person/project").exists())

    def test_backup_restores_preexisting_live_payload(self):
        self.write(self.root, "usr/share/mios/payload", "old owned")
        live = self.inventory()
        baseline = {"files": live["files"]}
        transaction = self.base / "transaction"
        M.apply(self.artifact, self.root, self.plan(baseline=baseline), transaction)
        M.rollback(transaction, self.root)
        self.assertEqual((self.root / "usr/share/mios/payload").read_text(), "old owned")

    def test_stale_plan_cannot_start_transaction(self):
        result = self.plan()
        self.write(self.root, "README.md", "new operator edit")
        transaction = self.base / "transaction"
        with self.assertRaisesRegex(M.Refusal, "stale"):
            M.apply(self.artifact, self.root, result, transaction)
        self.assertFalse(transaction.exists())

    def test_post_apply_edit_blocks_entire_rollback(self):
        transaction = self.base / "transaction"
        M.apply(self.artifact, self.root, self.plan(), transaction)
        self.write(self.root, "README.md", "edited after deployment")
        with self.assertRaisesRegex(M.Refusal, "post-deploy edits"):
            M.rollback(transaction, self.root)
        self.assertTrue((self.root / ".git").exists())
        self.assertTrue((self.root / "usr/share/mios/payload").exists())

    def test_injected_copy_failure_rolls_back_already_written_leaves(self):
        original = M.copy_leaf
        calls = []
        def failing(source, dest, expected, **kwargs):
            if str(dest).startswith(str(self.root)):
                calls.append(str(dest))
                if len(calls) == 2:
                    raise OSError("injected second-file failure")
            return original(source, dest, expected, **kwargs)
        transaction = self.base / "transaction"
        with patch.object(M, "copy_leaf", side_effect=failing), self.assertRaises(OSError):
            M.apply(self.artifact, self.root, self.plan(), transaction)
        self.assertEqual(M.document(transaction / "journal.json")["state"], "rolled-back")
        self.assertFalse((self.root / "README.md").exists())
        self.assertFalse((self.root / ".git").exists())

    def test_existing_git_needs_exact_review_and_is_restored(self):
        shutil.copytree(self.source / ".git", self.root / ".git")
        before = M.git_state(self.root)
        self.assertFalse(self.plan()["ready"])
        result = self.plan(reviews={"git": before})
        self.assertTrue(result["ready"])
        transaction = self.base / "transaction"
        M.apply(self.artifact, self.root, result, transaction)
        M.rollback(transaction, self.root)
        self.assertEqual(M.git_state(self.root), before)

    def test_rollback_recovers_git_rename_gap(self):
        shutil.copytree(self.source / ".git", self.root / ".git")
        before = M.git_state(self.root)
        transaction = self.base / "transaction"
        result = self.plan(reviews={"git": before})
        M.apply(self.artifact, self.root, result, transaction)
        journal = M.document(transaction / "journal.json")
        # Emulate interruption after old metadata moved, before new metadata installed.
        shutil.rmtree(self.root / ".git")
        journal["git_installed"] = False
        M.atomic_json(transaction / "journal.json", journal)
        M.rollback(transaction, self.root)
        self.assertEqual(M.git_state(self.root), before)

    def test_untracked_obsolete_owned_name_is_never_deleted(self):
        self.write(self.root, "usr/share/mios/old-payload", "keep until explicit separate retirement")
        transaction = self.base / "transaction"
        M.apply(self.artifact, self.root, self.plan(), transaction)
        self.assertTrue((self.root / "usr/share/mios/old-payload").is_file())

    def test_staged_index_or_active_other_branch_blocks_even_reviewed_git(self):
        shutil.copytree(self.source / ".git", self.root / ".git")
        self.write(self.root, "README.md", "staged operator edit")
        self.cmd("git", "-C", str(self.root), "add", "README.md")
        state = M.git_state(self.root)
        self.assertTrue(state["staged"])
        self.assertFalse(self.plan(reviews={"git": state})["ready"])
        self.cmd("git", "-C", str(self.root), "read-tree", self.commit)
        self.cmd("git", "-C", str(self.root), "symbolic-ref", "HEAD", "refs/heads/operator-work")
        self.cmd("git", "-C", str(self.root), "update-ref", "refs/heads/operator-work", self.commit)
        self.assertFalse(self.plan(reviews={"git": M.git_state(self.root)})["ready"])

    def test_existing_refs_config_and_hooks_remain_usable(self):
        shutil.copytree(self.source / ".git", self.root / ".git")
        self.cmd("git", "-C", str(self.root), "branch", "operator-work")
        self.cmd("git", "-C", str(self.root), "config", "remote.operator.url", "ssh://example.invalid/private")
        hook = self.root / ".git/hooks/post-checkout"
        hook.write_text("#!/bin/sh\nexit 99\n")
        hook.chmod(0o755)
        original_config = (self.root / ".git/config").read_bytes()
        state = M.git_state(self.root)
        M.apply(self.artifact, self.root, self.plan(reviews={"git": state}), self.base / "transaction")
        self.assertEqual((self.root / ".git/config").read_bytes(), original_config)
        self.assertEqual(hook.read_text(), "#!/bin/sh\nexit 99\n")
        self.assertEqual(M.git(self.root / ".git", self.root, "rev-parse", "operator-work").strip(), self.commit)
        self.assertIn("refs/mios/deploy-backup/", M.git(self.root / ".git", self.root, "show-ref"))

    def test_complete_image_is_required_even_for_readonly_plan(self):
        incomplete = copy.deepcopy(self.manifest)
        incomplete["scope"] = "source-only-probe"
        self.assertFalse(M.plan(incomplete, self.inventory())["ready"])

    def test_shallow_bundle_preserves_explicit_boundary_and_imports_tree(self):
        self.write(self.source, "README.md", "next release")
        self.cmd("git", "-C", str(self.source), "add", "README.md")
        self.cmd("git", "-C", str(self.source), "commit", "-m", "next release")
        commit = self.cmd("git", "-C", str(self.source), "rev-parse", "HEAD").strip()
        clone = self.base / "shallow"
        self.cmd("git", "clone", "--depth=1", self.source.as_uri(), str(clone))
        (self.artifact / "source.bundle").unlink()
        self.cmd("git", "-C", str(clone), "bundle", "create", str(self.artifact / "source.bundle"), "HEAD")
        (self.artifact / "source.shallow").write_text(commit + "\n")
        self.write(self.image, "README.md", "next release")
        self.manifest = M.seal(self.artifact, commit, "sha256:" + "b" * 64)
        M.apply(self.artifact, self.root, self.plan(), self.base / "transaction")
        self.assertEqual((self.root / ".git/shallow").read_text(), commit + "\n")
        self.assertEqual(M.git(self.root / ".git", self.root, "show", "HEAD:README.md"), "next release")

    def test_concurrent_update_lock_refuses_second_writer(self):
        with M.update_lock(self.root):
            with self.assertRaisesRegex(M.Refusal, "another mutable"):
                M.apply(self.artifact, self.root, self.plan(), self.base / "transaction")

    def test_branding_does_not_replace_fedora_abi_detection(self):
        self.write(self.root, "usr/lib/os-release", 'ID="mios"\nVERSION_ID="0.3.0"\n')
        live = self.inventory()
        self.assertEqual(live["abi"], {"family": "fedora", "release": "45"})
        self.assertFalse(any("Fedora userspace" in item for item in self.plan()["blockers"]))

    def test_image_authored_rpm_change_is_explicit_overlay_not_pristine_rpm(self):
        path = self.image / "usr/lib/os-release"
        item = M.describe(path)
        pristine = ["fedora-release", item["sha256"], "", str(path.stat().st_mode), "8", ""]
        self.assertEqual(M.rpm_payload_owner(path, item, pristine), "rpm:fedora-release")
        changed = dict(item, sha256="c" * 64)
        self.assertEqual(M.rpm_payload_owner(path, changed, pristine), "mios-overlay:fedora-release")

    def test_machine_identity_change_makes_plan_stale(self):
        self.write(self.root, "etc/machine-id", "first")
        saved = self.plan()
        self.write(self.root, "etc/machine-id", "second")
        with self.assertRaisesRegex(M.Refusal, "stale"):
            M.apply(self.artifact, self.root, saved, self.base / "transaction")

    def test_seal_derives_bundle_from_sanitized_seed_and_rejects_private_metadata(self):
        clone = self.base / "bare"
        self.cmd("git", "clone", "--bare", "--depth=1", self.source.as_uri(), str(clone))
        seed = self.image / "usr/share/mios/source/git-seed"
        (seed / "refs/heads").mkdir(parents=True)
        (seed / "objects/pack").mkdir(parents=True)
        (seed / "HEAD").write_text("ref: refs/heads/main\n")
        (seed / "refs/heads/main").write_text(self.commit + "\n")
        (seed / "shallow").write_text(self.commit + "\n")
        packs = {}
        for path in (clone / "objects/pack").iterdir():
            if path.suffix not in (".pack", ".idx"):
                continue
            shutil.copyfile(path, seed / "objects/pack" / path.name)
            packs[path.name] = M.sha(path)
        tree = self.cmd("git", "-C", str(self.source), "rev-parse", "HEAD^{tree}").strip()
        M.atomic_json(seed.parent / "revision.json", {"schema": 1, "commit": self.commit,
                                                    "tree": tree, "pack_sha256": packs})
        (self.artifact / "source.bundle").unlink()
        manifest = M.seal(self.artifact, self.commit, "sha256:" + "a" * 64)
        self.assertEqual(manifest["source_shallow_sha256"], M.sha(self.artifact / "source.shallow"))
        self.assertEqual(M.validate_artifact(self.artifact), manifest)
        (seed / "config").write_text("[remote \"private\"]\nurl=ssh://example.invalid/private\n")
        with self.assertRaisesRegex(M.Refusal, "non-release metadata"):
            M.verified_seed(self.image, self.commit)

    def test_bootc_root_is_refused(self):
        self.write(self.root, "run/ostree-booted", "")
        self.assertFalse(self.plan()["ready"])


if __name__ == "__main__":
    unittest.main()
