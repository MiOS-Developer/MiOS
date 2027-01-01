#!/usr/bin/env python3
import copy
import pathlib
import runpy
import tempfile
import tarfile
import io
import hashlib
import tomllib
import unittest

ROOT = pathlib.Path(__file__).resolve().parents[1]
PLAN = runpy.run_path(str(ROOT / "tools/mios-agent-apps-plan.py"))["plan"]
BUILD = runpy.run_path(str(ROOT / "tools/mios-agent-apps-build.py"))
LAUNCH = runpy.run_path(str(ROOT / "tools/mios-agent-apps-launch.py"))
CFG = tomllib.loads((ROOT / "usr/share/mios/mios.toml").read_text())


class AgentAppsTests(unittest.TestCase):
    def test_default_is_absent(self):
        self.assertFalse(PLAN(CFG, "none", "amd64")["selected"])
        self.assertNotIn("build-agent-apps", (ROOT / "Justfile").read_text().split("build: preflight flight-status", 1)[1].split("build-core:", 1)[0])

    def test_all_native_and_fail_closed(self):
        p = PLAN(CFG, "all", "x86_64")
        self.assertEqual(len(p["apps"]), 11)
        self.assertFalse(p["auto_start"])
        self.assertEqual(p["distribution"], "local-private-only")
        self.assertTrue(p["blocked"])

    def test_admitted_leaves_out_the_quarantined(self):
        for arch in ("x86_64", "aarch64"):
            p = PLAN(CFG, "admitted", arch)
            self.assertEqual(p["blocked"], [])
            self.assertEqual(len(p["apps"]), 9)
            self.assertFalse({"vibe", "zcode"} & {a["id"] for a in p["apps"]})

    def test_fetch_keeps_only_a_file_with_the_pinned_checksum(self):
        with tempfile.TemporaryDirectory() as name:
            store = pathlib.Path(name)
            app = {"id": "x", "asset": {"filename": "x.deb", "url": "https://example.com/x.deb",
                                        "sha256": hashlib.sha256(b"good").hexdigest()}}
            served = {"data": b"bad"}
            scope = BUILD["fetch"].__globals__
            real = scope["run"]
            scope["run"] = lambda *a, **k: pathlib.Path(a[a.index("--output") + 1]).write_bytes(served["data"])
            try:
                with self.assertRaisesRegex(ValueError, "pinned checksum"):
                    BUILD["fetch"]([app], store)
                self.assertEqual(list(store.iterdir()), [])
                served["data"] = b"good"
                BUILD["fetch"]([app], store)
                self.assertEqual((store / "x.deb").read_bytes(), b"good")
            finally:
                scope["run"] = real

    def test_aliases_deduplicate(self):
        p = PLAN(CFG, "cursor,grok,grok-build,copilot,gh-agent-task,codex,codex-cloud", "amd64")
        self.assertEqual([a["id"] for a in p["apps"]], ["grok-build", "copilot", "chatgpt"])

    def test_arm64_vibe_rejected(self):
        p = PLAN(CFG, "all", "aarch64")
        self.assertIn("vibe: unsupported architecture arm64", p["blocked"])

    def test_non_native_rejected(self):
        for app in ("aider", "gemini", "agy", "jules", "unknown", "opencode,"):
            with self.subTest(app=app), self.assertRaises(ValueError):
                PLAN(CFG, app, "amd64")

    def test_opencode_pin(self):
        p = PLAN(CFG, "opencode", "amd64")
        self.assertFalse(p["blocked"])
        self.assertRegex(p["base"], r"@sha256:[a-f0-9]{64}$")
        self.assertEqual(p["apps"][0]["package"], "opencode")
        self.assertEqual(p["apps"][0]["license"], "MIT")

    def test_missing_or_malformed_receipt_blocks(self):
        c = copy.deepcopy(CFG)
        c["agent_cli"]["desktop_apps"]["apps"]["opencode"]["assets"]["amd64"]["sha256"] = "latest"
        self.assertTrue(PLAN(c, "opencode", "amd64")["blocked"])
        c = copy.deepcopy(CFG)
        c["agent_cli"]["desktop_apps"]["base_digests"]["amd64"] = ""
        self.assertTrue(PLAN(c, "opencode", "amd64")["blocked"])

    def test_signed_subset_and_arch_specific_version(self):
        p = PLAN(CFG, "claude,chatgpt,antigravity-app,cursor,grok-bot", "amd64")
        self.assertFalse(p["blocked"])
        self.assertEqual(len(p["apps"]), 5)
        q = PLAN(CFG, "cursor", "arm64")
        self.assertFalse(q["blocked"])
        self.assertNotEqual(q["apps"][0]["version"], p["apps"][3]["version"])
        c = copy.deepcopy(CFG)
        del c["agent_cli"]["desktop_apps"]["apps"]["grok-build"]["assets"]["amd64"]["signing_fingerprint"]
        self.assertTrue(PLAN(c, "cursor", "amd64")["blocked"])

    def test_hermes_hash_and_size(self):
        for arch in ("amd64", "arm64"):
            p = PLAN(CFG, "hermes", arch)
            self.assertFalse(p["blocked"])
            self.assertEqual(len(p["apps"][0]["asset"]["sha512"]), 128)
            self.assertTrue(p["apps"][0]["asset"]["size"] > 0)
        c = copy.deepcopy(CFG)
        c["agent_cli"]["desktop_apps"]["apps"]["hermes"]["assets"]["arm64"]["size"] = 0
        self.assertTrue(PLAN(c, "hermes", "arm64")["blocked"])

    def test_cursor_assets_are_exact_and_contained(self):
        stage = LAUNCH["stage_cursor_theme"]
        with tempfile.TemporaryDirectory() as d:
            root = pathlib.Path(d)
            theme = root / "Theme"
            cursor = theme / "cursors"
            cursor.mkdir(parents=True)
            payload = b"Xcur" + b"cursor-canary"
            (cursor / "left_ptr").write_bytes(payload)
            (cursor / "arrow").symlink_to("left_ptr")
            result = stage(theme, root / "icons", "Theme")
            self.assertEqual(result["left_ptr"], hashlib.sha256(payload).hexdigest())
            self.assertEqual((root / "icons/Theme/cursors/arrow").read_bytes(), payload)
            (cursor / "escape").symlink_to("/etc/passwd")
            with self.assertRaises(ValueError):
                stage(theme, root / "unsafe", "Theme")

    def test_gui_scope_does_not_mount_raw_display(self):
        args = LAUNCH["launch_args"]("sha256:"+"0"*64, "antigravity-app",
            pathlib.Path("/tmp/app"), pathlib.Path("/run/user/1000/wayland-0"),
            pathlib.Path("/tmp/runtime"), pathlib.Path("/tmp/icons"), "Bibata-Modern-Classic", "24", True)
        self.assertIn("--preserve-fds=1", args)
        self.assertIn("WAYLAND_SOCKET=3", args)
        self.assertIn("XCURSOR_THEME=Bibata-Modern-Classic", args)
        self.assertIn("XCURSOR_SIZE=24", args)
        self.assertIn("--network=none", args)
        self.assertIn("--read-only", args)
        self.assertIn("--userns=host", args)
        self.assertNotIn("--userns=keep-id", args)
        for destination in ("/home/app", "/run/user/1000"):
            self.assertIn(f"type=tmpfs,destination={destination},tmpfs-mode=0700,tmpfs-size=128M,U=true,notmpcopyup", args)
        self.assertFalse(any(x.startswith("/tmp/app:") or x.startswith("/tmp/runtime:") for x in args))
        self.assertIn("--cap-drop=all", args)
        self.assertIn("--security-opt=no-new-privileges", args)
        self.assertNotIn("--no-sandbox", args)
        self.assertFalse(any("/run/user/1000/wayland-" in x for x in args))

    def test_all_admitted_canary_entrypoints_and_native_flags(self):
        entries = LAUNCH["catalog_entries"]()
        self.assertEqual(set(entries), {"chatgpt", "claude", "antigravity-app", "antigravity-ide",
            "grok-build", "grok-bot", "copilot", "opencode", "hermes"})
        for app in ("copilot", "opencode"):
            args = LAUNCH["launch_args"]("sha256:"+"0"*64, app,
                pathlib.Path("/tmp/app"), pathlib.Path("/run/user/1000/wayland-0"),
                pathlib.Path("/tmp/runtime"), pathlib.Path("/tmp/icons"), "Bibata-Modern-Classic", "24", True)
            self.assertNotIn("--disable-gpu", args)
            self.assertNotIn("--ozone-platform=wayland", args)
            self.assertIn("--network=none", args)

    def test_readonly_dock_projection_never_admits_launch(self):
        project = runpy.run_path(str(ROOT / "tools/mios-agent-apps-dock-catalog.py"))["projection"]
        image = "sha256:" + "a"*64
        meta = {"Id":"a"*64,"Digest":"sha256:"+"b"*64,"Architecture":"amd64",
            "Labels":{"io.mios.agent-apps.distribution":"local-private-only",
            "io.mios.agent-apps.recipe":"c"*64,"io.mios.agent-apps.members":"chatgpt,grok-build"}}
        doc = project(CFG,image,meta,"amd64")
        self.assertEqual(doc["apps"][1]["native_aliases"],["cursor.desktop"])
        self.assertTrue(all(a["payload_present"] and not a["launch_admitted"] for a in doc["apps"]))
        self.assertTrue(all("entrypoint" not in a and "url" not in a for a in doc["apps"]))
        for members in ("chatgpt,vibe","chatgpt,chatgpt","cursor","../bad"):
            meta["Labels"]["io.mios.agent-apps.members"] = members
            with self.assertRaises(ValueError): project(CFG,image,meta,"amd64")

    def test_nine_apps_admitted_two_quarantined(self):
        p = PLAN(CFG, "all", "amd64")
        self.assertEqual([x.split(":")[0] for x in p["blocked"]], ["vibe", "zcode"])
        subset = PLAN(CFG, "chatgpt,claude,antigravity-app,antigravity-ide,grok-build,grok-bot,copilot,opencode,hermes", "amd64")
        self.assertFalse(subset["blocked"])
        self.assertEqual(BUILD["policy_packages"](CFG, subset), ["qt6-wayland", *CFG["agent_cli"]["desktop_apps"]["ide"]["client_packages"]])

    def test_legacy_parent_recipe_stable(self):
        p = PLAN(CFG, "claude,chatgpt,antigravity-app,cursor", "amd64")
        self.assertEqual(BUILD["recipe_hash"](CFG, p, legacy=True),
                         "8f9745fe3590602269a61c3b9d0ddd9fb76c47e69af01b7e40b79dc07b2de859")
        self.assertNotEqual(BUILD["recipe_hash"](CFG, p), BUILD["recipe_hash"](CFG, p, legacy=True))

    def test_vendor_archive_validation(self):
        with tempfile.TemporaryDirectory() as d:
            path = pathlib.Path(d) / "good.tar.gz"
            with tarfile.open(path, "w:gz") as a:
                root = tarfile.TarInfo("Antigravity IDE")
                root.type = tarfile.DIRTYPE
                a.addfile(root)
                f = tarfile.TarInfo("Antigravity IDE/program")
                f.size = 3
                a.addfile(f, io.BytesIO(b"abc"))
                link = tarfile.TarInfo("Antigravity IDE/link")
                link.type = tarfile.SYMTYPE
                link.linkname = "program"
                a.addfile(link)
            BUILD["validate_tar"](path, "Antigravity IDE")
            path = pathlib.Path(d) / "escape.tar.gz"
            with tarfile.open(path, "w:gz") as a:
                root = tarfile.TarInfo("Antigravity IDE")
                root.type = tarfile.DIRTYPE
                a.addfile(root)
                link = tarfile.TarInfo("Antigravity IDE/link")
                link.type = tarfile.SYMTYPE
                link.linkname = "../../outside"
                a.addfile(link)
            with self.assertRaises(ValueError):
                BUILD["validate_tar"](path, "Antigravity IDE")

    def test_all_architecture_locks_are_well_formed(self):
        import re
        apps = CFG["agent_cli"]["desktop_apps"]
        for arch, value in apps["base_digests"].items():
            self.assertIn(arch, ("amd64", "arm64"))
            self.assertRegex(value, r"^[a-f0-9]{64}$")
        admitted = set(apps["default_apps"]) - {"vibe", "zcode"}
        for appid, app in apps["apps"].items():
            for arch, asset in app.get("assets", {}).items():
                self.assertIn(arch, app["architectures"])
                for field, length in (("sha256",64),("sha512",128),("index_sha256",64)):
                    if field in asset:
                        self.assertRegex(asset[field], rf"^[a-f0-9]{{{length}}}$")
                if "signing_fingerprint" in asset:
                    self.assertRegex(asset["signing_fingerprint"], r"^[A-F0-9]{40}$")
                if "size" in asset:
                    self.assertGreater(asset["size"], 0)
            if appid in admitted:
                for arch in app["architectures"]:
                    q = PLAN(CFG, appid, arch)
                    self.assertFalse(q["blocked"], (appid,arch,q["blocked"]))
        for appid,length in (("vibe",128),("zcode",64)):
            spec=apps["apps"][appid]
            q=spec["quarantine"]["amd64"]
            field="candidate_sha512" if length==128 else "candidate_sha256"
            self.assertRegex(q[field],rf"^[a-f0-9]{{{length}}}$")
            self.assertNotIn("assets",spec)
            self.assertTrue(PLAN(CFG,appid,"amd64")["blocked"])

    def test_alias_conflict_rejected(self):
        c = copy.deepcopy(CFG)
        c["agent_cli"]["desktop_apps"]["apps"]["opencode"]["aliases"] = ["cursor"]
        with self.assertRaises(ValueError):
            PLAN(c, "opencode", "amd64")


if __name__ == "__main__":
    unittest.main()
