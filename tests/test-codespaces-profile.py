"""Check that the Fedora source profile does not replace the local MiOS IDE."""
import json
import os
from pathlib import Path
import subprocess
import tempfile
import tomllib
import unittest


ROOT = Path(__file__).resolve().parents[1]
PROFILE = ROOT / ".devcontainer/codespaces"


class TestCodespacesProfile(unittest.TestCase):
    def setUp(self):
        self.config = json.loads((PROFILE / "devcontainer.json").read_text())
        self.settings = self.config["customizations"]["vscode"]["settings"]
        self.startup = (PROFILE / "startup.sh").read_text()
        self.container = (PROFILE / "Containerfile").read_text()
        self.vendor = tomllib.loads((ROOT / "usr/share/mios/mios.toml").read_text())

    def test_local_profile_retains_published_image_and_identity_contract(self):
        ws = self.vendor["workspace"]
        local = json.loads((ROOT / ws["devcontainer"]).read_text())
        self.assertEqual(local["build"]["dockerfile"], "Containerfile")
        self.assertEqual(local["build"]["args"]["MIOS_IDENTITY_USERNAME"], self.vendor["identity"]["username"])
        self.assertEqual(local["workspaceFolder"], ws["root"])
        self.assertNotIn("remoteUser", local)
        self.assertIn("boot-mios-systems.sh start", local["postStartCommand"])

    def test_codespaces_selection_resolves_fedora_image_and_hook(self):
        build = self.config["build"]
        self.assertEqual((PROFILE / build["context"] / build["dockerfile"]).resolve(), PROFILE / "Containerfile")
        self.assertIn("ARG MIOS_CODESPACES_BASE=registry.fedoraproject.org/fedora:45\nFROM ${MIOS_CODESPACES_BASE}", self.container)
        self.assertEqual(build["args"]["MIOS_CODESPACES_BASE"], "ghcr.io/mios-developer/mios-base:latest")
        self.assertIn('USER 0\nWORKDIR /\nENTRYPOINT []\nCMD ["/bin/bash"]', self.container)
        self.assertRegex(self.container, r"(?m)^USER user$")
        self.assertNotIn("remoteUser", self.config)
        workspace = "/workspaces/MiOS"
        self.assertEqual(self.config["workspaceFolder"], workspace)
        self.assertIn(f"target={workspace}", self.config["workspaceMount"])
        self.assertEqual(self.config["postStartCommand"], f"bash {workspace}/.devcontainer/codespaces/startup.sh")
        self.assertEqual(self.config["waitFor"], "postStartCommand")
        subprocess.run(["bash", "-n", str(PROFILE / "startup.sh")], check=True)
        self.assertIn("install-root-overlay.sh", self.startup)
        self.assertIn("terminal-runtime-check --root /", self.startup)
        self.assertIn("opencode-ai@", self.container)

    def test_shared_base_preflight(self):
        # Exercise only the preflight RUN, with an isolated fake OS and tools.
        preflight = self.container.split("\nRUN ", 2)[1]
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            for name in ("grep", "dnf5"):
                (root / name).symlink_to("/usr/bin/grep" if name == "grep" else "/bin/true")
            release = root / "os-release"
            release.write_text("ID=fedora\n")
            script = preflight.replace("/etc/os-release", str(release)).replace("/usr/", tmp + "/usr/")

            def check(image="localhost/mios-base:latest"):
                result = subprocess.run(
                    ["/bin/sh", "-c", script], capture_output=True, text=True,
                    env={"PATH": tmp, "MIOS_CODESPACES_BASE": image},
                )
                return result.returncode

            self.assertEqual(check("registry.fedoraproject.org/fedora:45"), 0)
            for tool in ("libexec/mios/mios-mcp-server", "lib/mios/mcp/.venv/bin/python3", "libexec/mios/tmux-mcp"):
                self.assertNotEqual(check(), 0, tool)
                dest = root / "usr" / tool
                dest.parent.mkdir(parents=True, exist_ok=True)
                dest.symlink_to("/bin/true")
            self.assertEqual(check(), 0)
            release.write_text("ID=debian\n")
            self.assertNotEqual(check(), 0)
            release.write_text("ID=fedora\n")
            (root / "dnf5").unlink()
            self.assertNotEqual(check(), 0)

    def test_shared_overlay_refreshes_inherited_config(self):
        start = self.startup.index("if [[ -x /usr/libexec/mios/tmux-mcp")
        block = self.startup[start:self.startup.index("\nfi", start) + 3]
        with tempfile.TemporaryDirectory() as tmp:
            tree = Path(tmp) / "repo"
            image = Path(tmp) / "image"
            conf = Path("usr/share/mios/mios.toml")
            for prefix in (tree, image):
                (prefix / conf).parent.mkdir(parents=True)
                (prefix / conf).write_text(prefix.name)
            block = block.replace("/usr/libexec/mios/tmux-mcp", "/bin/true")
            block = block.replace("sudo -n ln", "ln").replace('"${src#', '"$image${src#')
            for _ in range(2):
                subprocess.run(["bash", "-ec", block], env={"root": str(tree), "image": str(image)}, check=True)
                self.assertTrue((image / conf).samefile(tree / conf))

    def test_startup_refuses_to_overlay_a_non_codespace_host(self):
        env = dict(os.environ, CODESPACES="")
        result = subprocess.run(
            ["bash", str(PROFILE / "startup.sh")], cwd=ROOT, env=env, capture_output=True, text=True
        )
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("only runs inside a GitHub Codespace", result.stderr)

    def test_fresh_tmux_client_and_installed_python(self):
        self.assertEqual(self.settings["python.defaultInterpreterPath"], "/usr/bin/python3.13")
        self.assertRegex(self.container, r"\bpython3\.13\b")
        self.assertIn("/usr/bin/python3.13 -c", self.startup)
        self.assertFalse(self.settings["terminal.integrated.enablePersistentSessions"])
        default = self.settings["terminal.integrated.defaultProfile.linux"]
        terminal = self.settings["terminal.integrated.profiles.linux"][default]
        self.assertEqual(terminal["path"], "/usr/libexec/mios/mios-terminal")
        self.assertEqual(terminal["args"], ["--action", "terminal"])
        for var in ("TMUX", "TMUX_PANE"):
            self.assertIn(var, terminal["env"])
            self.assertIsNone(terminal["env"][var])
        self.assertEqual(self.settings["workbench.secondarySideBar.defaultVisibility"], "hidden")
        self.assertFalse(self.settings["mistral-vibe-code.openOnStartup"])

    def test_existing_workspace_has_one_checkout_per_repo(self):
        workspace = json.loads((ROOT / "mios.code-workspace").read_text())
        folders = [entry["path"] for entry in workspace["folders"]]
        self.assertEqual(folders, ["."] + [f'../{repo["name"]}' for repo in self.vendor["workspace"]["repos"][1:]])
        self.assertRegex(self.startup, r'if \[\[ ! -e "\$destination" && ! -L "\$destination" \]\]; then')


if __name__ == "__main__":
    unittest.main()
