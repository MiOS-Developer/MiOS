#!/usr/bin/env python3
# AI-hint: Two-sided verification test suite for task_212 (UISHELL-02):
# PortalLoginPopup.qml + PortalLogin.qml + PortalData.qml native Quickshell login popup.
# Exercises real offscreen Quickshell execution against a loopback mock Portal
# HTTP server alongside static + planted-defect negative controls for
# credential persistence leaks, hardcoded endpoints, and unhandled empty passwords.
# AI-related: usr/share/mios/quickshell/PortalLoginPopup.qml,
# usr/share/mios/quickshell/PortalData.qml,
# usr/share/mios/quickshell/SecretPrompt.qml,
# usr/share/mios/quickshell/Config.qml

import http.server
import json
import os
import pathlib
import re
import shutil
import socketserver
import subprocess
import tempfile
import threading
import unittest
import urllib.parse

ROOT = pathlib.Path(__file__).resolve().parents[1]
QML_DIR = ROOT / "usr/share/mios/quickshell"
PORTAL_DATA_QML = QML_DIR / "PortalData.qml"
PORTAL_POPUP_QML = QML_DIR / "PortalLoginPopup.qml"
PORTAL_LOGIN_QML = QML_DIR / "PortalLogin.qml"
CONFIG_QML = QML_DIR / "Config.qml"
DOCK_QML = QML_DIR / "DockExpanded.qml"
VIEWS = ("ServicesView.qml", "SwarmView.qml")
SECRET_FILES = (PORTAL_POPUP_QML, PORTAL_DATA_QML, PORTAL_LOGIN_QML)

PERSISTENCE_PATTERNS = (
    ("FileView", re.compile(r"\bFileView\b")),
    ("Settings object", re.compile(r"\bSettings\s*\{")),
    ("localStorage", re.compile(r"\blocalStorage\b")),
    ("openDatabaseSync", re.compile(r"\bopenDatabaseSync\b")),
    ("Qt.labs.settings import", re.compile(r"Qt\.labs\.settings")),
    ("secret-tool / keyring CLI", re.compile(r"\b(?:secret-tool|gnome-keyring|kwallet)\b", re.I)),
    ("file write call", re.compile(r"\b(?:setText|writeFile|write_text)\s*\(")),
    ("stored password property", re.compile(r"\bproperty\s+\w+\s+(?:saved|stored)?password\b", re.I)),
    ("console secret leak", re.compile(r"console\.\w+\([^)]*\b(?:password|token|secret)\b", re.I)),
)

HARDCODED_ENDPOINT_PATTERNS = (
    ("hardcoded loopback port", re.compile(r"(?:127\.0\.0\.1|localhost):\d{2,5}")),
    ("hardcoded default port fallback", re.compile(r"""\|\|\s*["']\d{4,5}["']""")),
    ("vendor cloud URL", re.compile(r"https?://(?:api\.openai\.com|generativelanguage\.googleapis\.com|api\.anthropic\.com)", re.I)),
)


def strip_qml_comments(text: str) -> str:
    text = re.sub(r"/\*.*?\*/", "", text, flags=re.S)
    return re.sub(r"(?<!:)//[^\n]*", "", text)


def find_persistence_violations(qml_text: str) -> list[str]:
    cleaned = strip_qml_comments(qml_text)
    return [label for label, pat in PERSISTENCE_PATTERNS if pat.search(cleaned)]


def find_hardcoded_endpoint_violations(qml_text: str) -> list[str]:
    cleaned = strip_qml_comments(qml_text)
    return [label for label, pat in HARDCODED_ENDPOINT_PATTERNS if pat.search(cleaned)]


class _MockPortalState:
    def __init__(self, valid_password: str = "correct-horse-battery", issued_token: str = "tok-ephemeral-9f2a"):
        self.valid_password = valid_password
        self.issued_token = issued_token
        self.expire_next_stats = False
        self.server_error_on_login = False
        self.requests: list[dict] = []
        self.lock = threading.Lock()


class _MockPortalServer:
    def __init__(self, state: _MockPortalState):
        self.state = state
        self._server: socketserver.TCPServer | None = None
        self._thread: threading.Thread | None = None
        self.port: int = 0

    def __enter__(self):
        state = self.state

        class Handler(http.server.BaseHTTPRequestHandler):
            def log_message(self, format, *args):
                pass

            def _send_json(self, code: int, payload: dict):
                raw = json.dumps(payload).encode("utf-8")
                self.send_response(code)
                self.send_header("Content-Type", "application/json")
                self.send_header("Content-Length", str(len(raw)))
                self.end_headers()
                self.wfile.write(raw)

            def do_POST(self):
                length = int(self.headers.get("Content-Length", "0"))
                raw_body = self.rfile.read(length).decode("utf-8", errors="replace")
                form = urllib.parse.parse_qs(raw_body, keep_blank_values=True)
                pw = form.get("password", [""])[0]
                with state.lock:
                    state.requests.append({"method": "POST", "path": self.path, "password_len": len(pw)})
                    if self.path != "/portal/login":
                        self._send_json(404, {"error": "not found"})
                        return
                    if state.server_error_on_login:
                        self._send_json(503, {"error": "portal backend unavailable"})
                        return
                    if pw == state.valid_password:
                        self._send_json(200, {"token": state.issued_token})
                    else:
                        self._send_json(401, {"error": "Invalid portal credentials"})

            def do_GET(self):
                auth = self.headers.get("Authorization", "")
                with state.lock:
                    state.requests.append({"method": "GET", "path": self.path, "auth": auth})
                    if auth != f"Bearer {state.issued_token}":
                        self._send_json(401, {"error": "unauthorized"})
                        return
                    if self.path == "/portal/stats":
                        if state.expire_next_stats:
                            state.expire_next_stats = False
                            self._send_json(401, {"error": "session expired"})
                            return
                        self._send_json(200, {"cpu": 12, "services_up": 7, "services": [{"name": "mios-agent-pipe", "state": "active"}]})
                        return
                    if self.path == "/portal/swarm":
                        self._send_json(200, {"nodes": [{"name": "blade-1", "online": True}]})
                        return
                    self._send_json(404, {"error": "not found"})

        class ReusableTCPServer(socketserver.TCPServer):
            allow_reuse_address = True

        self._server = ReusableTCPServer(("127.0.0.1", 0), Handler)
        self.port = self._server.server_address[1]
        self._thread = threading.Thread(target=self._server.serve_forever, daemon=True)
        self._thread.start()
        return self

    def __exit__(self, exc_type, exc, tb):
        if self._server is not None:
            self._server.shutdown()
            self._server.server_close()
        if self._thread is not None:
            self._thread.join(timeout=5)


def run_offscreen_quickshell(body: str, env_overrides: dict[str, str] | None = None,
                             forbidden_disk_substrings: tuple[str, ...] = ()) -> tuple[str, list[str]]:
    """Run a Quickshell offscreen harness copying usr/share/mios/quickshell into a temp dir.

    Returns (combined_output, disk_leaks_found).
    """
    with tempfile.TemporaryDirectory(prefix="mios-portal-login-") as tmp:
        home = pathlib.Path(tmp)
        runtime = home / "4242"
        runtime.mkdir(mode=0o700)
        qs_dir = home / "qs"
        shutil.copytree(QML_DIR, qs_dir)

        # Convert SecretPrompt from LayerShell PanelWindow to offscreen-compatible FloatingWindow,
        # matching tests/test-desktop-session-features.py.
        dialog = qs_dir / "SecretPrompt.qml"
        text = re.sub(r"^    (WlrLayershell\.|exclusionMode|anchors \{ top).*\n", "", dialog.read_text(encoding="utf-8"), flags=re.M)
        text = text.replace("PanelWindow {", "FloatingWindow {\n    property alias input: passwordInput", 1)
        dialog.write_text(text, encoding="utf-8")

        shell_qml = qs_dir / "shell.qml"
        shell_qml.write_text(
            "import QtQuick\nimport Quickshell as QS\nQS.ShellRoot {\n" + body + "\n}\n",
            encoding="utf-8",
        )

        env = {
            "PATH": "/usr/bin",
            "HOME": tmp,
            "XDG_RUNTIME_DIR": str(runtime),
            "QT_QPA_PLATFORM": "offscreen",
            "QT_QUICK_BACKEND": "software",
            "USER": "mios",
            "MIOS_TOML_GET": "/bin/false",
        }
        if env_overrides:
            env.update(env_overrides)

        result = subprocess.run(
            ["timeout", "15", "quickshell", "--no-color", "-p", str(shell_qml)],
            env=env,
            capture_output=True,
            text=True,
            timeout=25,
        )

        # Scan everything outside the copied QML source tree for leaked secrets/tokens.
        leaks: list[str] = []
        if forbidden_disk_substrings:
            for p in home.rglob("*"):
                if not p.is_file():
                    continue
                if qs_dir in p.parents:
                    continue
                raw = p.read_bytes().decode("utf-8", errors="ignore")
                for secret in forbidden_disk_substrings:
                    if secret and secret in raw:
                        leaks.append(f"{p.relative_to(home)} contains forbidden secret")

        return result.stdout + result.stderr, leaks


class PortalLoginPopupStaticControls(unittest.TestCase):
    """Static and negative controls for shell wiring, zero persistence, and zero hardcoded endpoints."""

    def test_shell_wiring_and_reachability(self):
        config = strip_qml_comments(CONFIG_QML.read_text(encoding="utf-8"))
        self.assertRegex(config, r'IpcHandler\s*\{\s*target:\s*"portal"')
        for fn in ("login", "toggle", "close", "logout"):
            self.assertRegex(config, rf"function {fn}\(\)")
        parts = {p.stem: strip_qml_comments(p.read_text(encoding="utf-8")) for p in QML_DIR.glob("*.qml")}
        seen, queue = set(), ["Config"]
        while queue:
            name = queue.pop()
            if name not in seen and name in parts:
                seen.add(name)
                queue.extend(other for other in parts if re.search(rf"\b{other}\b", parts[name]))
        for need in ("PortalLoginPopup", "PortalData", "PortalLogin"):
            self.assertIn(need, seen)

    def test_popup_binds_the_shared_portal_instance(self):
        dock = strip_qml_comments(DOCK_QML.read_text(encoding="utf-8"))
        self.assertEqual(len(re.findall(r"\bPortalData\s*\{", dock)), 0, "host must not own a PortalData")
        self.assertRegex(dock, r"portalData:\s*PortalSession\.portal\b")
        session = strip_qml_comments((QML_DIR / "PortalSession.qml").read_text(encoding="utf-8"))
        self.assertEqual(len(re.findall(r"\bPortalData\s*\{", session)), 1, "PortalSession owns the one PortalData")
        self.assertRegex(dock, r"PortalLoginPopup\s*\{[^}]*portal:\s*portalData\b")
        popup = strip_qml_comments(PORTAL_POPUP_QML.read_text(encoding="utf-8"))
        self.assertRegex(popup, r"required property QtObject portal")
        self.assertNotRegex(popup, r"\bPortalData\s*\{", "popup must not create a private PortalData")
        # negative: a private instance in the popup is detected
        self.assertRegex(popup + "\nproperty QtObject p: PortalData {}\n", r"\bPortalData\s*\{")

    def test_login_posts_to_a_route_agent_pipe_serves(self):
        """The dock's sign-in POST must hit a POST route of the real agent-pipe router, not the GET-only /login page."""
        portal_py = (ROOT / "usr/lib/mios/agent-pipe/mios_pipe/routing/portal.py").read_text(encoding="utf-8")
        posts = set(re.findall(r'@portal_router\.post\("([^"]+)"\)', portal_py))
        data = strip_qml_comments(PORTAL_DATA_QML.read_text(encoding="utf-8"))
        path = re.search(r'loginPath:\s*"([^"]+)"', data)
        self.assertIsNotNone(path, "PortalData names its sign-in route once")
        self.assertIn(path.group(1), posts)
        self.assertRegex(data, r'_request\("POST",\s*portal\.loginPath')
        # negative: the old GET-only page path is not a POST route
        self.assertNotIn("/login", posts)

    def test_dock_keeps_the_prompt_inside_its_focus_grab(self):
        """Focusing the prompt must not clear the dock's grab (which closed the drawer and unloaded the prompt)."""
        side = strip_qml_comments((QML_DIR / "Sidebar.qml").read_text(encoding="utf-8"))
        grab = re.search(r"HyprlandFocusGrab\s*\{(.*?)\n\s*\}", side, re.S).group(1)
        self.assertRegex(grab, r"windows:[^\n]*expandedPanel\.loginWindow")
        self.assertRegex(side, r"keyboardFocus:\s*expanded\s*&&\s*!expandedPanel\.loginWindow")
        dock = strip_qml_comments(DOCK_QML.read_text(encoding="utf-8"))
        self.assertRegex(dock, r"loginWindow:\s*loginPopup\.promptWindow")
        # negative: the old dock-only grab is detected
        self.assertNotRegex("windows: [dock]", r"windows:[^\n]*expandedPanel\.loginWindow")

    def test_sign_in_hints_open_the_popup(self):
        for name in VIEWS:
            text = strip_qml_comments((QML_DIR / name).read_text(encoding="utf-8"))
            self.assertIn("PortalLogin.request()", text, name)
            self.assertNotIn("sign in via PortalData", text, name)
        bad = strip_qml_comments((QML_DIR / VIEWS[0]).read_text(encoding="utf-8")).replace("PortalLogin.request()", "")
        self.assertNotIn("PortalLogin.request()", bad)

    def test_negative_control_planted_qt_labs_settings_password_write_fails(self):
        planted = PORTAL_POPUP_QML.read_text(encoding="utf-8") + (
            '\nimport Qt.labs.settings\nSettings { property string password: "x" }\n')
        found = find_persistence_violations(planted)
        self.assertIn("Qt.labs.settings import", found)
        self.assertIn("Settings object", found)

    def test_negative_control_no_credential_persistence_in_sources(self):
        for path in SECRET_FILES:
            with self.subTest(file=path.name):
                self.assertEqual(find_persistence_violations(path.read_text(encoding="utf-8")), [])

    def test_negative_control_planted_persistence_leak_is_detected(self):
        planted_fileview = PORTAL_POPUP_QML.read_text(encoding="utf-8") + '\nFileView { path: "/tmp/token" }\n'
        self.assertIn("FileView", find_persistence_violations(planted_fileview))

        planted_storage = PORTAL_DATA_QML.read_text(encoding="utf-8") + '\nfunction save() { localStorage.setItem("token", portal.token) }\n'
        self.assertIn("localStorage", find_persistence_violations(planted_storage))

    def test_negative_control_no_hardcoded_endpoints_in_sources(self):
        for path in SECRET_FILES:
            with self.subTest(file=path.name):
                self.assertEqual(find_hardcoded_endpoint_violations(path.read_text(encoding="utf-8")), [])

    def test_negative_control_planted_hardcoded_endpoint_is_detected(self):
        planted_port = PORTAL_DATA_QML.read_text(encoding="utf-8") + '\nproperty string bad: "http://127.0.0.1:8700"\n'
        self.assertIn("hardcoded loopback port", find_hardcoded_endpoint_violations(planted_port))

        planted_vendor = PORTAL_POPUP_QML.read_text(encoding="utf-8") + '\nproperty string bad: "https://api.openai.com/v1"\n'
        self.assertIn("vendor cloud URL", find_hardcoded_endpoint_violations(planted_vendor))


@unittest.skipUnless(shutil.which("quickshell"), "Quickshell is not installed")
class PortalLoginPopupRuntimeControls(unittest.TestCase):
    """Real offscreen Quickshell runtime tests (positive and negative controls)."""

    def test_positive_valid_login_flow_and_zero_disk_persistence(self):
        state = _MockPortalState(valid_password="operator-pass-212", issued_token="tok-live-212-memonly")
        with _MockPortalServer(state) as srv:
            said, leaks = run_offscreen_quickshell(
                """
                PortalData { id: pd }
                PortalLoginPopup {
                    portal: pd
                    id: popup
                    onAuthenticated: console.warn("EVENT authenticated")
                }
                property int stage: 0
                Timer {
                    running: true; repeat: true; interval: 150
                    onTriggered: {
                        if (stage === 0) {
                            popup.openPopup()
                            stage = 1
                            return
                        }
                        if (stage === 1) {
                            const dlg = popup.dialogLoader.item
                            if (!dlg) return
                            console.warn("MASKED " + dlg.showTyping + " STANDALONE " + dlg.standalone)
                            dlg.input.text = "operator-pass-212"
                            dlg.submitSecret()
                            console.warn("CLEARED_LEN " + dlg.input.text.length)
                            stage = 2
                            return
                        }
                        if (stage === 2 && popup.portal.authed && popup.portal.swarmNodes.length > 0) {
                            console.warn("RESULT open=" + PortalLogin.open + " authed=" + popup.portal.authed
                                + " hasToken=" + (popup.portal.token.length > 0)
                                + " statsCpu=" + popup.portal.stats.cpu
                                + " swarmCount=" + popup.portal.swarmNodes.length
                                + " err=" + popup.activeError)
                            PortalLogin.logout()
                            console.warn("AFTER_LOGOUT authed=" + popup.portal.authed
                                + " tokenLen=" + popup.portal.token.length)
                            Qt.quit()
                        }
                    }
                }
                """,
                env_overrides={"MIOS_PORTS_AGENT_PIPE": str(srv.port)},
                forbidden_disk_substrings=(state.valid_password, state.issued_token),
            )

        self.assertEqual(leaks, [], f"Secret or token leaked to disk: {leaks}")
        self.assertIn("MASKED false STANDALONE false", said)
        self.assertIn("CLEARED_LEN 0", said)
        self.assertIn("EVENT authenticated", said)
        self.assertIn("RESULT open=false authed=true hasToken=true statsCpu=12 swarmCount=1 err=", said)
        self.assertIn("AFTER_LOGOUT authed=false tokenLen=0", said)
        paths = [r["path"] for r in state.requests]
        self.assertIn("/portal/login", paths)
        self.assertIn("/portal/stats", paths)
        self.assertIn("/portal/swarm", paths)

    def test_positive_shared_consumers_render_after_mock_login(self):
        state = _MockPortalState(valid_password="pw-consumer", issued_token="tok-consumer")
        with _MockPortalServer(state) as srv:
            said, leaks = run_offscreen_quickshell(
                """
                PortalData { id: pd }
                PortalLoginPopup { id: popup; portal: pd }
                QS.FloatingWindow {
                    width: 600; height: 600; visible: true
                    ServicesView { id: sv; portal: pd; theme: Theme {}
                        width: 600 }
                }
                property int stage: 0
                Timer {
                    running: true; repeat: true; interval: 150
                    onTriggered: {
                        if (stage === 0) {
                            console.warn("BEFORE rows=" + sv.serviceRows.length)
                            popup.openPopup(); stage = 1; return
                        }
                        if (stage === 1) {
                            const dlg = popup.dialogLoader.item
                            if (!dlg) return
                            dlg.input.text = "pw-consumer"
                            dlg.submitSecret()
                            stage = 2; return
                        }
                        if (stage === 2 && pd.authed && pd.swarmNodes.length > 0) {
                            console.warn("AFTER shared=" + (popup.portal === pd) + " rows=" + sv.serviceRows.length
                                + " name=" + (sv.serviceRows.length ? sv.serviceRows[0].name : "") + " open=" + PortalLogin.open)
                            Qt.quit()
                        }
                    }
                }
                """,
                env_overrides={"MIOS_PORTS_AGENT_PIPE": str(srv.port)},
                forbidden_disk_substrings=(state.valid_password, state.issued_token),
            )
        self.assertEqual(leaks, [])
        self.assertIn("BEFORE rows=0", said)
        self.assertIn("AFTER shared=true rows=1 name=mios-agent-pipe open=false", said)

    def test_positive_error_state_and_retry_recovery(self):
        state = _MockPortalState(valid_password="good-pass", issued_token="tok-retry-ok")
        with _MockPortalServer(state) as srv:
            said, leaks = run_offscreen_quickshell(
                """
                PortalData { id: pd }
                PortalLoginPopup {
                    portal: pd
                    id: popup
                    onLoginRejected: reason => console.warn("REJECTED " + reason)
                    onAuthenticated: console.warn("EVENT authenticated")
                }
                property int stage: 0
                Timer {
                    running: true; repeat: true; interval: 150
                    onTriggered: {
                        if (stage === 0) {
                            popup.openPopup()
                            stage = 1
                            return
                        }
                        if (stage === 1) {
                            const dlg = popup.dialogLoader.item
                            if (!dlg) return
                            dlg.input.text = "wrong-pass"
                            dlg.submitSecret()
                            stage = 2
                            return
                        }
                        if (stage === 2 && !popup.portal.loading && popup.activeError.length > 0) {
                            const dlg = popup.dialogLoader.item
                            console.warn("ERROR_STATE open=" + PortalLogin.open + " authed=" + popup.portal.authed
                                + " problem=[" + (dlg ? dlg.problem : "") + "]")
                            dlg.input.text = "good-pass"
                            dlg.submitSecret()
                            stage = 3
                            return
                        }
                        if (stage === 3 && popup.portal.authed) {
                            console.warn("RECOVERED open=" + PortalLogin.open + " authed=" + popup.portal.authed
                                + " err=[" + popup.activeError + "]")
                            Qt.quit()
                        }
                    }
                }
                """,
                env_overrides={"MIOS_PORTS_AGENT_PIPE": str(srv.port)},
                forbidden_disk_substrings=("wrong-pass", state.valid_password, state.issued_token),
            )

        self.assertEqual(leaks, [])
        self.assertIn("REJECTED Invalid portal credentials", said)
        self.assertIn("ERROR_STATE open=true authed=false problem=[Invalid portal credentials]", said)
        self.assertIn("EVENT authenticated", said)
        self.assertIn("RECOVERED open=false authed=true err=[]", said)

    def test_positive_session_expiry_reprompts_and_cancel_dismisses(self):
        state = _MockPortalState(valid_password="pw-exp", issued_token="tok-exp")
        state.expire_next_stats = True
        with _MockPortalServer(state) as srv:
            said, _ = run_offscreen_quickshell(
                """
                PortalData { id: pd }
                PortalLoginPopup {
                    portal: pd
                    id: popup
                }
                property int stage: 0
                Timer {
                    running: true; repeat: true; interval: 150
                    onTriggered: {
                        if (stage === 0) {
                            popup.submitPassword("pw-exp")
                            stage = 1
                            return
                        }
                        if (stage === 1 && !popup.portal.authed && PortalLogin.open) {
                            const dlg = popup.dialogLoader.item
                            if (!dlg) return
                            console.warn("REPROMPT open=" + PortalLogin.open + " authed=" + popup.portal.authed
                                + " tokenLen=" + popup.portal.token.length
                                + " problem=[" + dlg.problem + "]")
                            dlg.cancelPrompt()
                            console.warn("AFTER_CANCEL open=" + PortalLogin.open)
                            Qt.quit()
                        }
                    }
                }
                """,
                env_overrides={"MIOS_PORTS_AGENT_PIPE": str(srv.port)},
            )

        self.assertIn("REPROMPT open=true authed=false tokenLen=0 problem=[session expired]", said)
        self.assertIn("AFTER_CANCEL open=false", said)

    def test_negative_control_unhandled_empty_password_rejected_without_http(self):
        state = _MockPortalState(valid_password="pw-never-used")
        with _MockPortalServer(state) as srv:
            said, _ = run_offscreen_quickshell(
                """
                PortalData { id: pd }
                PortalLoginPopup {
                    portal: pd
                    id: popup
                    onLoginRejected: reason => console.warn("REJECTED [" + reason + "]")
                }
                property int stage: 0
                Timer {
                    running: true; repeat: true; interval: 150
                    onTriggered: {
                        if (stage === 0) {
                            popup.openPopup()
                            stage = 1
                            return
                        }
                        if (stage === 1) {
                            const dlg = popup.dialogLoader.item
                            if (!dlg) return
                            // Empty submission through SecretPrompt UI
                            dlg.input.text = ""
                            dlg.submitSecret()
                            // Direct empty & whitespace controller calls
                            const r1 = popup.submitPassword("")
                            const r2 = popup.submitPassword("   ")
                            const r3 = popup.portal.login("")
                            console.warn("EMPTY_RESULTS r1=" + r1 + " r2=" + r2 + " r3=" + r3
                                + " open=" + PortalLogin.open + " authed=" + popup.portal.authed
                                + " problem=[" + dlg.problem + "]")
                            Qt.quit()
                        }
                    }
                }
                """,
                env_overrides={"MIOS_PORTS_AGENT_PIPE": str(srv.port)},
            )

        self.assertIn("EMPTY_RESULTS r1=false r2=false r3=false open=true authed=false problem=[Password cannot be empty.]", said)
        self.assertIn("REJECTED [Password cannot be empty.]", said)
        self.assertEqual(state.requests, [], f"Empty password must not trigger any HTTP call, got: {state.requests}")

    def test_negative_control_missing_endpoint_env_fails_without_hardcoded_fallback(self):
        said, _ = run_offscreen_quickshell(
            """
            PortalData { id: pd }
            PortalLoginPopup {
                portal: pd
                id: popup
                onLoginRejected: reason => console.warn("REJECTED [" + reason + "]")
            }
            Timer {
                running: true; interval: 150
                onTriggered: {
                    const ok = popup.submitPassword("some-pass")
                    console.warn("NO_ENDPOINT ok=" + ok + " baseUrl=[" + popup.portal.baseUrl
                        + "] authed=" + popup.portal.authed
                        + " err=[" + popup.activeError + "]")
                    Qt.quit()
                }
            }
            """,
            env_overrides={},
        )

        self.assertIn("NO_ENDPOINT ok=false baseUrl=[] authed=false", said)
        self.assertIn("Portal port unavailable", said)


if __name__ == "__main__":
    unittest.main(verbosity=2)
