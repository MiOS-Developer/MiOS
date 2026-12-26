#!/usr/bin/env python3
# AI-hint: Task 213 (dock pane keys). Verifies, with a real offscreen quickshell (QT_QPA_PLATFORM=offscreen, private temp
# HOME, loopback mock Portal): (1) the dock's pane chips (Apps | Services | Swarm | Terminals) are in the Tab cycle between
# the windows row and the app grid, Left/Right move, Return/Space activate, Down goes to the grid and Escape closes the
# dock there too (the controller's Guide tap is Escape while the dock has the keyboard: PS5, Dec 22); (2) the Portal
# session is one shell-wide PortalData (PortalSession.qml) so ONE mock login makes two DockExpanded hosts both render data;
# (3) the password and token never reach the disk. Static negatives cover a private per-host PortalData and chips left
# out of the Tab order. Run: python3 tests/test-dock-pane-keys.py
# AI-related: usr/share/mios/quickshell/DockExpanded.qml, PortalSession.qml, tests/test-task-212-uishell-login-popup.py
import importlib.util
import pathlib
import re
import shutil
import subprocess
import tempfile
import unittest

ROOT = pathlib.Path(__file__).resolve().parent.parent
QML_DIR = ROOT / "usr/share/mios/quickshell"
HOST = QML_DIR / "DockExpanded.qml"
SESSION = QML_DIR / "PortalSession.qml"

_spec = importlib.util.spec_from_file_location("t212", ROOT / "tests/test-task-212-uishell-login-popup.py")
t212 = importlib.util.module_from_spec(_spec)
_spec.loader.exec_module(t212)
strip = t212.strip_qml_comments


def validate_host(text: str) -> list[str]:
    code = strip(text)
    errs = []
    if re.search(r"\bPortalData\s*\{", code):
        errs.append("host owns a private PortalData")
    if not re.search(r"portalData:\s*PortalSession\.portal\b", code):
        errs.append("host does not bind PortalSession.portal")
    m = re.search(r"sectionOrder:\s*\[([^\]]*)\]", code)
    if not m or [x.strip() for x in m.group(1).split(",")] != ["0", "1", "2", "4", "3"]:
        errs.append("pane chips (section 4) are not between windows and apps in the Tab order")
    for need in ("Keys.onReturnPressed: activate", "Keys.onSpacePressed: activate", "Keys.onDownPressed: ex.section = 3",
                 "paneRow.activeFocus && paneRow.currentIndex === index"):
        if need not in code:
            errs.append("missing: " + need)
    pane = re.search(r"id:\s*paneRow\b(.*?)\n\s*Row\s*\{", code, re.S)
    if not pane or "Keys.onEscapePressed" in pane.group(1):
        errs.append("the pane chips keep Escape from closing the dock")
    return errs


def run_qml(body: str, env: dict[str, str]) -> tuple[str, list[str]]:
    """Copy the shell dir to a temp HOME, run `body` inside ShellRoot offscreen; returns (output, leaked files)."""
    with tempfile.TemporaryDirectory(prefix="mios-dock-keys-") as tmp:
        home = pathlib.Path(tmp)
        (home / "run").mkdir(mode=0o700)
        qs = home / "qs"
        shutil.copytree(QML_DIR, qs)
        dlg = qs / "SecretPrompt.qml"
        t = re.sub(r"^    (WlrLayershell\.|exclusionMode|anchors \{ top).*\n", "", dlg.read_text(encoding="utf-8"), flags=re.M)
        dlg.write_text(t.replace("PanelWindow {", "FloatingWindow {\n    property alias input: passwordInput", 1), encoding="utf-8")
        (qs / "shell.qml").write_text("import QtQuick\nimport QtTest\nimport Quickshell as QS\nQS.ShellRoot {\n" + body + "\n}\n", encoding="utf-8")
        e = {"PATH": "/usr/bin", "HOME": tmp, "XDG_RUNTIME_DIR": str(home / "run"), "QT_QPA_PLATFORM": "offscreen",
             "QT_QUICK_BACKEND": "software", "USER": "mios", "MIOS_TOML_GET": "/bin/false", **env}
        r = subprocess.run(["timeout", "40", "quickshell", "--no-color", "-p", str(qs / "shell.qml")], env=e,
                           capture_output=True, text=True, timeout=60)
        leaks = []
        for p in home.rglob("*"):
            if p.is_file() and qs not in p.parents:
                raw = p.read_bytes().decode("utf-8", errors="ignore")
                leaks += [f"{p.name}" for s in env.get("_SECRETS", "").split(",") if s and s in raw]
        return r.stdout + r.stderr, leaks


HOST_QML = """
    Window {
        id: win; width: 500; height: 500; visible: true
        DockExpanded { id: hostA; property int closes: 0; anchors.fill: parent; theme: th; dockRoot: stub; open: true; focus: true
                       onCloseRequested: closes++ }
        TESTCASE
        Timer { id: quitTimer; interval: 50; onTriggered: Qt.quit() }
    }
    Window {
        id: win2; x: 600; width: 500; height: 500; visible: true
        DockExpanded { id: hostB; anchors.fill: parent; theme: th; dockRoot: stub; open: true }
    }
    Theme { id: th }
    QtObject { id: stub; property var applications: []; property var starredApplications: []; function launch() {} }
"""


class StaticContract(unittest.TestCase):
    def test_host_contract_holds(self):
        self.assertEqual(validate_host(HOST.read_text(encoding="utf-8")), [])
        self.assertEqual(len(re.findall(r"\bPortalData\s*\{", strip(SESSION.read_text(encoding="utf-8")))), 1)

    def test_negative_private_portal_data_per_host_fails(self):
        errs = validate_host(HOST.read_text(encoding="utf-8").replace("Loader {", "PortalData { id: own }\n        Loader {", 1))
        self.assertTrue(any("private PortalData" in e for e in errs), errs)

    def test_negative_chips_outside_tab_order_fails(self):
        errs = validate_host(HOST.read_text(encoding="utf-8").replace("[0, 1, 2, 4, 3]", "[0, 1, 2, 3]"))
        self.assertTrue(any("Tab order" in e for e in errs), errs)

    def test_negative_chips_that_swallow_escape_fail(self):
        errs = validate_host(HOST.read_text(encoding="utf-8").replace(
            "Keys.onUpPressed: ex.section = 2", "Keys.onEscapePressed: ex.section = 3\n            Keys.onUpPressed: ex.section = 2", 1))
        self.assertTrue(any("Escape" in e for e in errs), errs)

    def test_negative_missing_activation_key_fails(self):
        errs = validate_host(HOST.read_text(encoding="utf-8").replace("Keys.onSpacePressed: activate", "Keys.onTabPressed: activate"))
        self.assertTrue(any("Space" in e for e in errs), errs)


class OffscreenRuntime(unittest.TestCase):
    def test_tab_enter_escape_on_pane_chips(self):
        out, _ = run_qml(HOST_QML.replace("TESTCASE", """
            TestCase {
                name: "keys"; when: win.visible && hostA.visible
                function test_keys() {
                    wait(300)
                    hostA.section = 2; wait(100)
                    keyClick(Qt.Key_Tab); wait(100)
                    console.warn("TAB1 section=" + hostA.section + " focus=" + hostA.paneFocusIndex)
                    keyClick(Qt.Key_Right); keyClick(Qt.Key_Return); wait(100)
                    console.warn("ENTER pane=" + hostA.pane + " focus=" + hostA.paneFocusIndex)
                    keyClick(Qt.Key_Left); keyClick(Qt.Key_Space); wait(100)
                    console.warn("SPACE pane=" + hostA.pane)
                    keyClick(Qt.Key_Escape); wait(100)
                    console.warn("ESC closes=" + hostA.closes + " section=" + hostA.section)
                    keyClick(Qt.Key_Down); wait(100)
                    console.warn("DOWN section=" + hostA.section + " paneFocus=" + hostA.paneFocusIndex)
                    keyClick(Qt.Key_Tab); wait(100)
                    console.warn("TAB2 section=" + hostA.section)
                    keyClick(Qt.Key_Backtab); wait(100)
                    console.warn("BACKTAB section=" + hostA.section)
                    quitTimer.start()
                }
            }
        """), {})
        print(out)
        self.assertIn("TAB1 section=4 focus=0", out)
        self.assertIn("ENTER pane=services focus=1", out)
        self.assertIn("SPACE pane=apps", out)
        self.assertIn("ESC closes=1 section=4", out)
        self.assertIn("DOWN section=3 paneFocus=-1", out)
        self.assertIn("TAB2 section=0", out)
        self.assertIn("BACKTAB section=3", out)

    def test_one_login_feeds_two_hosts_and_stores_no_secret(self):
        state = t212._MockPortalState(valid_password="pw-dock-keys", issued_token="tok-dock-keys")
        with t212._MockPortalServer(state) as srv:
            out, leaks = run_qml(HOST_QML.replace("TESTCASE", """
                TestCase {
                    name: "shared"; when: win.visible && win2.visible
                    function test_shared() {
                        hostA.pane = "services"; hostB.pane = "services"; wait(300)
                        console.warn("SAME=" + (hostA.portalData === hostB.portalData))
                        console.warn("BEFORE a=" + hostA.paneItem.serviceRows.length + " b=" + hostB.paneItem.serviceRows.length)
                        hostA.portalData.login("pw-dock-keys")
                        for (let i = 0; i < 40 && !(hostB.paneItem.serviceRows.length > 0 && hostA.paneItem.serviceRows.length > 0); i++) wait(100)
                        console.warn("AFTER a=" + hostA.paneItem.serviceRows.length + " b=" + hostB.paneItem.serviceRows.length)
                        quitTimer.start()
                    }
                }
            """), {"MIOS_PORTS_AGENT_PIPE": str(srv.port), "_SECRETS": "pw-dock-keys,tok-dock-keys"})
        print(out)
        self.assertEqual(leaks, [])
        self.assertIn("SAME=true", out)
        self.assertIn("BEFORE a=0 b=0", out)
        self.assertIn("AFTER a=1 b=1", out)

    def test_negative_wrong_password_authenticates_nobody(self):
        state = t212._MockPortalState(valid_password="pw-dock-keys", issued_token="tok-dock-keys")
        with t212._MockPortalServer(state) as srv:
            out, _ = run_qml(HOST_QML.replace("TESTCASE", """
                TestCase {
                    name: "neg"; when: win.visible && win2.visible
                    function test_neg() {
                        hostA.pane = "services"; hostB.pane = "services"; wait(300)
                        hostA.portalData.login("wrong"); wait(1500)
                        console.warn("NEG authed=" + hostB.portalData.authed + " rows=" + hostB.paneItem.serviceRows.length)
                        quitTimer.start()
                    }
                }
            """), {"MIOS_PORTS_AGENT_PIPE": str(srv.port)})
        self.assertIn("NEG authed=false rows=0", out)


if __name__ == "__main__":
    unittest.main(verbosity=2)
