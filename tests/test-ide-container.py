#!/usr/bin/env python3
# AI-hint: Two-sided contract tests for the ONE IDE (mios-ide): the [ide] SSOT and its role gate, the generated user Quadlet (rootless keep-id as the operator, loopback bind, the SSOT cgroup bounds, the deployed root as the primary workspace), the tmpfiles home, the tailnet route, the availability row, and the code_server login (the IDE home, a generated login while the operator credential is the published default, the root-only report that never echoes an operator login, user-scope restarts).
# AI-related: usr/share/mios/mios.toml, usr/lib/tmpfiles.d/50-mios.conf, usr/lib/mios/mios_credentials.py, usr/libexec/mios/mios-credential, src/mios-rs/miosd/src/ide.rs
# AI-doc: usr/share/doc/mios/guides/ide.md
import json
import os
import re
import stat
import sys
import tempfile
import tomllib
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
SSOT = ROOT / "usr/share/mios/mios.toml"
QUADLET = ROOT / "usr/share/containers/systemd/users/mios-ide.container"
sys.path.insert(0, str(ROOT / "usr/lib/mios"))

import mios_credentials as mc  # noqa: E402


def ssot() -> dict:
    with open(SSOT, "rb") as fh:
        return tomllib.load(fh)


def quadlet() -> dict:
    """{section: {key: [values]}} of the generated Quadlet."""
    out, cur = {}, None
    for line in QUADLET.read_text(encoding="utf-8").splitlines():
        if line.startswith("[") and line.endswith("]"):
            cur = out.setdefault(line[1:-1], {})
        elif "=" in line and cur is not None and not line.startswith("#"):
            k, _, v = line.partition("=")
            cur.setdefault(k, []).append(v)
    return out


class IdeSsot(unittest.TestCase):
    def test_the_ide_is_the_one_editor_unit_and_role_gated(self):
        d = ssot()
        ide = d["ide"]
        self.assertTrue(ide["enabled"])
        self.assertEqual(d["units"]["code_server"], ide["unit"], "[units].code_server is the IDE's unit")
        self.assertIn("mios-ide", d["quadlets"]["scope"]["user"], "the IDE is a rootless user Quadlet")
        caps = d["blade"]["requires"]["mios-ide"]
        # Every Blade and node archetype that serves anything grants it; only a seat does not.
        for archetype, granted in d["blade"]["archetypes"].items():
            self.assertEqual(all(c in granted for c in caps), bool(granted), archetype)
        self.assertIn("mios-ide", d["build"]["bake"]["firstboot_tokens"], "the host-built IDE image is never bound")
        self.assertFalse(d["quadlets"]["enable"].get("mios-code-server", False), "mios-code-server stays retired")

    def test_the_tailnet_reaches_it_through_its_login(self):
        d = ssot()
        route = d["tailscale"]["serve"]["routes"]["code_server"]
        self.assertTrue(route["enabled"])
        self.assertEqual((route["upstream"], route["require_auth"], route.get("credential")),
                         ("code_server", True, None), "its login is the MiOS sign-in, not a password of its own")
        self.assertNotIn("code_server", d["security"]["credential_apply"]["surfaces"])
        self.assertEqual(d["tailscale"]["services"]["code-server"]["routes"], ["code_server"])
        t = d["remote"]["transports"]["code-server"]
        # The transport names the IDE's unit by reference, so the two can never drift.
        self.assertEqual(t["unit"], "${MIOS_IDE_UNIT}")
        import mios_toml  # noqa: E402
        self.assertEqual((t["port"], mios_toml.expand_refs(d, t["unit"]), t["scope"], t["provided_by"]),
                         ("code_server", d["ide"]["unit"], "user", "ide"))
        self.assertEqual(d["remote"]["apps"]["order"], ["ide"])
        self.assertEqual(d["remote"]["apps"]["ide"]["transport"], "code-server")
        self.assertNotIn("ide", d["remote"]["sessions"]["order"], "the IDE is no desktop session type")

    def test_the_accounts_home_outlives_the_container(self):
        """Recreating the container must not lose the agents' sign-in, sessions and worktrees."""
        d = ssot()
        ide = d["ide"]
        self.assertEqual(ide["home"], "/var/home/${MIOS_IDENTITY_USERNAME}",
                         "the home of the image's own account ([identity].username)")
        # A bare name is a named volume: podman fills it from the image's home when it is empty
        # and keeps it when the container is recreated. A path would be a bind mount that hides
        # the image's home and is never filled.
        self.assertRegex(ide["home_volume"], r"^[a-z][a-z0-9-]*$")
        vols = d["containers"]["mios-ide"]["Container"]["Volume"]
        self.assertIn("${MIOS_IDE_HOME_VOLUME}:${MIOS_IDE_HOME}", vols)
        homes = [v for v in vols if v.split(":")[1] == "${MIOS_IDE_HOME}"]
        self.assertEqual(len(homes), 1, "one mount holds the home")

    def test_tmpfiles_declares_the_home_for_the_operator(self):
        d = ssot()
        home = d["paths"]["var_ide_dir"].replace("${MIOS_VAR_DIR}", d["paths"]["var_dir"])
        decl = [ln.split() for ln in (ROOT / "usr/lib/tmpfiles.d/50-mios.conf").read_text().splitlines()
                if ln.startswith("d ") and ln.split()[1] == home]
        self.assertEqual(len(decl), 1, f"{home} is not declared once")
        self.assertEqual(decl[0][2:5], ["0750", "1000", "1000"])


class IdeQuadlet(unittest.TestCase):
    def setUp(self):
        self.q = quadlet()
        self.d = ssot()

    def test_rootless_as_the_operator_with_keep_id(self):
        c = self.q["Container"]
        self.assertEqual(c["UserNS"], ["keep-id"])
        self.assertEqual((c["User"], c["Group"]), (["%U"], ["%G"]))
        self.assertEqual(c["Image"], [self.d["ide"]["image"]])
        self.assertEqual(c["Pull"], ["never"])
        self.assertEqual(self.q["Service"]["Delegate"], ["yes"])
        self.assertFalse((ROOT / "usr/share/containers/systemd/mios-ide.container").exists(),
                         "a system-scope copy would run it rootful")

    def test_only_the_portal_reaches_it_and_the_workspace(self):
        exec_ = self.q["Container"]["Exec"][0].split()
        web = self.d["ide"]["web_dir"]
        self.assertEqual(exec_[exec_.index("--socket") + 1], f"{web}/code-server.sock")
        self.assertEqual((exec_[exec_.index("--auth") + 1], exec_[exec_.index("--socket-mode") + 1]), ("none", "660"))
        self.assertNotIn("--bind-addr", exec_, "without a login of its own it may listen on no port")
        self.assertIn(f"{web}:{web}", self.q["Container"]["Volume"])
        decl = [ln.split()[2:5] for ln in (ROOT / "usr/lib/tmpfiles.d/50-mios.conf").read_text().splitlines()
                if ln.startswith(f"d {web} ")]
        self.assertEqual(decl, [["2750", "1000", "mios-agent-pipe"]], "the operator's, open to the Portal's process alone")
        members = [ln for ln in (ROOT / "usr/lib/sysusers.d/50-mios.conf").read_text().splitlines()
                   if ln.startswith("m ") and ln.split()[2] == "mios-agent-pipe"]
        self.assertEqual(members, [], "no account is in the group that opens the IDE")
        units = self.d["units"]
        self.assertIn("mios-ide-web.socket", units["mios-agent-pipe.service"]["Service"]["Sockets"].split())
        self.assertNotIn("mios-ide-web.socket", units["mios-agent-pipe.service"]["Unit"]["Requires"].split(),
                         "a taken port must not stop the Portal")
        self.assertIn("MIOS_PORTS_CODE_SERVER", units["mios-ide-web.socket"]["Socket"]["ListenStream"])
        home = self.d["paths"]["var_ide_dir"].replace("${MIOS_VAR_DIR}", self.d["paths"]["var_dir"])
        self.assertEqual(exec_[exec_.index("--config") + 1], f"{home}/.config/code-server/config.yaml")
        ws = self.d["workspace"]
        primary = f"{ws['root']}/{ws['primary']}"
        self.assertEqual(exec_[-1], f"{ws['root']}/{ws['code_workspace']}")
        vols = self.q["Container"]["Volume"]
        system = self.d["ide"]["system_root"].replace("${MIOS_WORKSPACE_ROOT}", ws["root"])
        self.assertIn(f"/:{system}:ro,rslave", vols, "the deployed root is there to read")
        self.assertFalse([v for v in vols if v.split(":")[1] == primary],
                         "the primary is the operator's own checkout: nothing may cover it")
        self.assertIn(f"{home}:{home}", vols)
        self.assertIn(f"{home}/workspaces:{ws['root']}", vols)
        self.assertNotIn("${", QUADLET.read_text(), "every non-runtime SSOT reference is rendered")

    def test_podman_in_the_ide_is_the_operators_own(self):
        c, unit = self.q["Container"], self.q["Unit"]
        sock = f"unix://{self.d['ide']['podman_dir']}/podman.sock"
        self.assertIn(f"%t/podman:{self.d['ide']['podman_dir']}", c["Volume"], "the socket of the operator's manager")
        env = " ".join(c["Environment"])
        self.assertIn(f"CONTAINER_HOST={sock}", env)
        self.assertIn(f"DOCKER_HOST={sock}", env)
        for key in ("Wants", "After"):
            self.assertIn("podman.socket", " ".join(unit[key]).split(), key)
        self.assertNotIn("/run/podman", "\n".join(c["Volume"]), "never root's podman")
        self.assertNotIn("privileged", QUADLET.read_text())

    def test_cgroup_bounds_and_gates_come_from_the_ssot(self):
        s, ide = self.q["Service"], self.d["ide"]
        cpu_quota = self.d["containers"]["mios-ide"]["Service"]["CPUQuota"]
        self.assertRegex(cpu_quota, r"^[1-9][0-9]*%$")
        self.assertEqual(s.get("CPUQuota"), [cpu_quota],
                         "the generated rootless IDE must have a hard CPU ceiling")
        for key, field in (("MemoryHigh", "memory_high"), ("MemoryMax", "memory_max"),
                           ("CPUWeight", "cpu_weight"), ("IOWeight", "io_weight"),
                           ("TimeoutStartSec", "build_timeout")):
            self.assertEqual(s[key], [str(ide[field])], key)
        self.assertEqual(s["ExecCondition"], ["/usr/bin/miosd ide allowed"])
        self.assertEqual(s["ExecStartPre"], ["/usr/bin/miosd ide prepare", "/usr/bin/miosd build-if-missing ide"])


class IdeLogin(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory(prefix="mios-ide-login-")
        self.ledger = mc.Ledger(os.path.join(self.tmp.name, "ledger"))
        self._vendor = mc._vendor_tier
        mc._vendor_tier = lambda: {"identity": {"default_password": "fixture-vendor-pw"}}

    def tearDown(self):
        mc._vendor_tier = self._vendor
        self.tmp.cleanup()

    def test_a_published_default_becomes_a_generated_root_only_login(self):
        got = {"value": "fixture-vendor-pw", "tier": "[identity].default_password", "shadowed": False}
        gen = mc._generated_for_default("code_server", got, self.ledger, create=True)
        self.assertEqual(gen["tier"], mc.OWN_GENERATED)
        self.assertGreaterEqual(len(gen["value"]), 24)
        path = os.path.join(self.ledger.dir, "code_server.generated")
        self.assertEqual(stat.S_IMODE(os.stat(path).st_mode), 0o600)
        again = mc._generated_for_default("code_server", got, self.ledger, create=True)
        self.assertEqual(again["value"], gen["value"], "made once, then kept")
        # Negative controls: an operator login stands, and no other surface is touched.
        own = {"value": "fixture-op-pw", "tier": "MIOS_OPERATOR_PASSWORD (secrets.env)", "shadowed": False}
        self.assertIs(mc._generated_for_default("code_server", own, self.ledger, create=True), own)
        self.assertIs(mc._generated_for_default("portal", got, self.ledger, create=True), got)
        # --check before the first apply makes nothing.
        fresh = mc.Ledger(os.path.join(self.tmp.name, "fresh"))
        self.assertEqual(mc._generated_for_default("code_server", got, fresh, create=False)["value"], "")

    def _data(self, password: str) -> dict:
        return {"identity": {"username": "fixop", "default_password": password},
                "paths": {"var_credential_apply_dir": self.ledger.dir}}

    def test_the_report_prints_a_generated_login_only_on_request_and_never_the_operators(self):
        env = {}
        lines = mc.login_report("code_server", self._data("fixture-vendor-pw"), env=env)
        self.assertIn("user: fixop", lines)
        self.assertTrue(any("not made yet" in ln for ln in lines), lines)
        gen = self.ledger.own_secret("code_server", create=True)
        hidden = mc.login_report("code_server", self._data("fixture-vendor-pw"), env=env)
        self.assertNotIn(gen, "\n".join(hidden))
        self.assertIn("password: not shown (add --reveal)", hidden)
        self.assertIn(f"password: {gen}", mc.login_report("code_server", self._data("fixture-vendor-pw"),
                                                           reveal=True, env=env))
        operator = mc.login_report("code_server", self._data("fixture-op-pw"), reveal=True, env=env)
        self.assertNotIn("fixture-op-pw", "\n".join(operator), "an operator login is never echoed")
        self.assertTrue(any("your mios.html login" in ln for ln in operator), operator)
        with self.assertRaises(mc.CredentialError):
            mc.login_report("portal", self._data("x"), env=env)

    def test_the_surface_writes_the_ide_home_and_restarts_it_in_the_user_manager(self):
        src = Path(mc.__file__).read_text(encoding="utf-8")
        body = src.split("def _apply_code_server(", 1)[1].split("\ndef ", 1)[0]
        self.assertIn('_paths(data, "var_ide_dir")', body)
        self.assertNotIn("var_agents_dir", body)
        data = {"identity": {"username": "fixop"}, "quadlets": {"scope": {"user": ["mios-sunshine", "mios-ide"]}}}
        ctx = {"user_units": mc._user_units(data)}
        self.assertEqual(mc._systemctl(ctx, "mios-ide.service"), ["systemctl", "--user", "--machine=fixop@.host"])
        self.assertEqual(mc._systemctl(ctx, "mios-agent-pipe.service"), ["systemctl"])
        self.assertEqual(mc._user_units({"quadlets": {"scope": {"user": ["mios-ide"]}}}), {},
                         "no operator, no user-manager address")

    def test_the_shipped_reconciler_may_write_the_ide_home(self):
        rw = ssot()["units"]["mios-credential-apply.service"]["Service"]["ReadWritePaths"].split()
        self.assertIn("-/var/lib/mios/ide", rw)
        self.assertNotIn("-/var/lib/mios/agents", rw, "the war-room home holds no login any more")


class IdeWorkspaceHydration(unittest.TestCase):
    def test_core_workspace_repos_are_the_four_ssot_checkouts(self):
        d = ssot()
        repos = d["workspace"]["repos"]
        names = [row["name"] for row in repos]
        self.assertEqual(names, ["MiOS", "mios-bootstrap", "-dev-loop", "mios-micro"])
        by_name = {row["name"]: row for row in repos}
        self.assertEqual(by_name["-dev-loop"]["label"], "-dev-loop (engineering loop)")
        self.assertEqual(by_name["-dev-loop"]["url"], "${MIOS_URLS_DEV_LOOP_REPO}")
        self.assertEqual(d["urls"]["dev_loop_repo"], "https://github.com/mios-developer/-dev-loop.git")
        self.assertNotIn("NanoKVM", names)
        self.assertNotIn("nanokvm", [n.lower() for n in names])
        self.assertEqual(d["ide"]["open"], "${MIOS_WORKSPACE_ROOT}/${MIOS_WORKSPACE_CODE_WORKSPACE}")
        self.assertEqual(d["workspace"]["code_workspace"], "mios.code-workspace")
        folders = json_workspace_folders(ROOT / "mios.code-workspace")
        self.assertEqual([f["path"] for f in folders], [".", "../mios-bootstrap", "../-dev-loop", "../mios-micro"])
        self.assertEqual(folders[2]["name"], "-dev-loop (engineering loop)")

    def test_overlay_checkout_and_live_root_stay_distinct(self):
        d = ssot()
        vols = d["containers"]["mios-ide"]["Container"]["Volume"]
        self.assertIn("/:${MIOS_IDE_SYSTEM_ROOT}:ro,rslave", vols)
        self.assertIn("${MIOS_IDE_WORKSPACES_DIR}:${MIOS_WORKSPACE_ROOT}", vols)
        self.assertFalse(any(v.split(":")[0] in {"/", "/usr", "/etc"} and not v.endswith(":ro,rslave")
                             and ":ro" not in v.split(":")[-1] for v in vols))
        self.assertEqual(d["workspace"]["overlay"]["repo"], "MiOS")
        self.assertEqual(d["workspace"]["overlay"]["trees"], ["usr", "etc"])
        self.assertEqual(d["ide"]["system_root"], "/workspaces/system")
        self.assertNotEqual(d["workspace"]["root"], "/")
        self.assertNotIn("/:/workspaces:rw", "\n".join(vols))
        self.assertNotIn("/:/:rw", "\n".join(vols))

    def test_startup_page_activates_on_the_hydrated_workspace(self):
        ext = (ROOT / "usr/share/mios/extensions/mios-workspace/extension.js").read_text()
        home = (ROOT / "usr/share/mios/extensions/mios-workspace/home.html").read_text()
        pkg = json.loads((ROOT / "usr/share/mios/extensions/mios-workspace/package.json").read_text())
        self.assertIn("mios.code-workspace", ext)
        self.assertIn("workspace.workspaceFile", ext)
        self.assertNotIn("workspace.isTrusted", ext)
        self.assertIn("HEADS", home)
        self.assertIn("catalogHeads", ext)
        self.assertNotIn("tools.split(']')", ext)
        self.assertIn("tools = [", ext)
        self.assertIn("mios agent", ext)
        self.assertTrue(pkg["capabilities"]["untrustedWorkspaces"]["supported"])
        self.assertFalse(pkg["contributes"]["configuration"]["properties"]["mios.startInTerminal"]["default"])
        prepare = (ROOT / "src/mios-rs/miosd/src/ide.rs").read_text()
        self.assertIn("seed_workspace_extension", prepare)
        self.assertIn("merge_keybindings", prepare)

    def test_browser_terminal_bake_requires_the_nerd_webfont(self):
        import importlib.machinery
        import importlib.util
        bake = (ROOT / "usr/libexec/mios/mios-vscode-custom-css").read_text()
        self.assertIn("GeistMonoNerdFontMono-Regular.otf", bake)
        self.assertIn("terminal webfont missing", bake)
        self.assertIn("{{WORKBENCH_WEB_BASE_URL}}/out/vs/code/browser/workbench/", bake)
        self.assertNotIn("mios-webfonts", bake)
        loader = importlib.machinery.SourceFileLoader(
            "mios_vscode_custom_css", str(ROOT / "usr/libexec/mios/mios-vscode-custom-css"))
        spec = importlib.util.spec_from_loader(loader.name, loader)
        mod = importlib.util.module_from_spec(spec)
        loader.exec_module(mod)
        font = Path("/usr/share/fonts/geist-nerd/GeistMonoNerdFontMono-Regular.otf")
        if font.is_file():
            fonts = mod.web_fonts()
            block = mod.build_block("/* css */", 4, fonts)
            self.assertIn("@font-face", block)
            self.assertIn("GeistMono Nerd Font Mono", block)
            self.assertIn(mod.WEB_FONT_URL + fonts[0][0], block)
            self.assertIn("monospace", block)
            self.assertNotIn("data:font/otf;base64,", block)
            self.assertNotIn("mios-webfonts/", block)
            self.assertEqual([weight for _name, weight, _data in fonts], [400, 700])
        original = mod.os.path.isfile
        mod.os.path.isfile = lambda path: False if str(path).endswith(".otf") else original(path)
        try:
            with self.assertRaises(mod.BakeError):
                mod.web_fonts()
        finally:
            mod.os.path.isfile = original

    def test_global_workspace_keys_are_projected_without_terminal_focus(self):
        keys = json.loads((ROOT / "etc/skel/.local/share/code-server/User/keybindings.json").read_text())
        for chord, command in (("ctrl+alt+h", "mios.home"), ("ctrl+alt+t", "mios.terminal"),
                               ("ctrl+alt+n", "mios.newTerminal")):
            rows = [row for row in keys if row["key"] == chord]
            self.assertTrue(rows, chord)
            # The global row leads; any later row for the same chord is a
            # fallback that applies only while the workspace is not ready.
            self.assertEqual(rows[0]["command"], command)
            self.assertNotIn("when", rows[0])
            for later in rows[1:]:
                self.assertEqual(later.get("when"), "!mios.workspaceReady", chord)
        self.assertEqual(ssot()["keybindings"]["vscode_workspace"][0]["key"], "ctrl+alt+h")


def json_workspace_folders(path):
    import json
    return json.loads(path.read_text())["folders"]


if __name__ == "__main__":
    sys.exit(0 if unittest.main(exit=False, verbosity=2).result.wasSuccessful() else 1)
