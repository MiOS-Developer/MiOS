#!/usr/bin/env python3
# AI-hint: Self-contained two-sided unittest for task_211 (UISHELL-01 Native QML
# Services & Swarm views replacing the web-Portal fallback). Verifies PortalData,
# ServicesView, and SwarmView model bindings, SSOT Theme/mios.toml color token
# usage, shared GlassSurface usage, and fail-closed negative controls (hardcoded
# URL/port, hardcoded color literals, missing model role, undeclared theme token,
# web-Portal fallback regression).
# AI-related: usr/share/mios/quickshell/PortalData.qml,
# usr/share/mios/quickshell/ServicesView.qml,
# usr/share/mios/quickshell/SwarmView.qml,
# usr/share/mios/quickshell/Theme.qml,
# usr/share/mios/mios.toml
"""Two-sided verification suite for task_211 (UISHELL-01 QML Services & Swarm views)."""

from pathlib import Path
import re
import tomllib
import unittest

ROOT = Path(__file__).resolve().parents[1]
QS_DIR = ROOT / "usr/share/mios/quickshell"
MIOS_TOML = ROOT / "usr/share/mios/mios.toml"

SERVICES_ROLES = ("id", "name", "unit", "state", "health", "summary")
SWARM_ROLES = ("id", "name", "role", "lane", "status", "load")

HARDCODED_URL_PORT_RE = re.compile(
    r"https?://|wss?://|\b(?:127\.0\.0\.1|localhost|0\.0\.0\.0)\b|:\d{4,5}\b",
    re.IGNORECASE,
)
HARDCODED_COLOR_RE = re.compile(
    r"#[0-9a-fA-F]{3,8}\b|\bQt\.(?:rgba|rgb|hsla|hsva|hsl|hsv)\s*\("
)
WEB_FALLBACK_RE = re.compile(
    r"\b(?:WebView|WebEngineView|WebEngineProfile|QtWebEngine|QtWebView|iframe)\b"
    r"|Qt\.openUrlExternally\s*\("
    r"|\bwebPortalFallback\b|\bxdg-open\b",
    re.IGNORECASE,
)
THEME_REF_RE = re.compile(r"\btheme\.([A-Za-z_]\w*)\b")


def strip_qml_comments(text: str) -> str:
    """Remove // and /* */ comments while preserving string literals and line count."""
    out = []
    i = 0
    n = len(text)
    in_quote = None
    while i < n:
        ch = text[i]
        if in_quote:
            out.append(ch)
            if ch == "\\" and i + 1 < n:
                out.append(text[i + 1])
                i += 2
                continue
            if ch == in_quote:
                in_quote = None
            i += 1
        elif ch in ('"', "'"):
            in_quote = ch
            out.append(ch)
            i += 1
        elif text.startswith("//", i):
            j = text.find("\n", i)
            if j < 0:
                break
            out.append("\n")
            i = j + 1
        elif text.startswith("/*", i):
            j = text.find("*/", i + 2)
            if j < 0:
                break
            out.append("\n" * text[i:j + 2].count("\n"))
            i = j + 2
        else:
            out.append(ch)
            i += 1
    return "".join(out)


def check_balanced_delimiters(text: str, label: str) -> list[str]:
    """Verify balanced {}, (), [] in comment-stripped QML source."""
    code = strip_qml_comments(text)
    pairs = {"}": "{", ")": "(", "]": "["}
    stack = []
    in_quote = None
    i = 0
    while i < len(code):
        ch = code[i]
        if in_quote:
            if ch == "\\" and i + 1 < len(code):
                i += 2
                continue
            if ch == in_quote:
                in_quote = None
        elif ch in ('"', "'"):
            in_quote = ch
        elif ch in "{([":
            stack.append(ch)
        elif ch in "})]":
            if not stack or stack[-1] != pairs[ch]:
                return [f"{label}: unbalanced closing delimiter '{ch}'"]
            stack.pop()
        i += 1
    if in_quote:
        return [f"{label}: unterminated string literal"]
    if stack:
        return [f"{label}: unclosed delimiter(s): {''.join(stack)}"]
    return []


def extract_theme_properties(theme_qml: str) -> set[str]:
    """Extract all declared property and function names from Theme.qml."""
    code = strip_qml_comments(theme_qml)
    props = set(re.findall(r"\bproperty\s+[\w<>.:]+\s+([A-Za-z_]\w*)\s*:", code))
    funcs = set(re.findall(r"\bfunction\s+([A-Za-z_]\w*)\s*\(", code))
    return props | funcs


def validate_portal_data(text: str) -> list[str]:
    """Validate PortalData.qml native view contract and fail-closed invariants."""
    errors = check_balanced_delimiters(text, "PortalData.qml")
    code = strip_qml_comments(text)
    if not re.search(r"\bproperty\s+var\s+services\s*:\s*\[\]", code):
        errors.append("PortalData.qml missing 'property var services: []'")
    if not re.search(r"\bproperty\s+var\s+swarmNodes\s*:\s*\[\]", code):
        errors.append("PortalData.qml missing 'property var swarmNodes: []'")
    if not re.search(r'nativeViews\s*:\s*\[[^\]]*"ServicesView"[^\]]*"SwarmView"[^\]]*\]', code):
        errors.append("PortalData.qml must declare nativeViews containing ServicesView and SwarmView")
    if WEB_FALLBACK_RE.search(code):
        errors.append("PortalData.qml contains forbidden web-Portal fallback construct")
    if "/portal/stats" not in code or "/portal/swarm" not in code:
        errors.append("PortalData.qml must poll /portal/stats and /portal/swarm")
    if "function restartService(" not in code or "/portal/service/" not in code:
        errors.append("PortalData.qml missing restartService() /portal/service/ dispatch")
    if not re.search(r'Quickshell\.env\(\s*"MIOS_PORTS_AGENT_PIPE"\s*\)', code):
        errors.append("PortalData.qml must resolve agent-pipe port from MIOS_PORTS_AGENT_PIPE")
    return errors


def validate_native_view(
    text: str,
    *,
    view_name: str,
    portal_binding: str,
    required_roles: tuple[str, ...],
    required_signal: str,
    theme_props: set[str],
) -> list[str]:
    """Validate a native QML view (ServicesView.qml or SwarmView.qml)."""
    errors = check_balanced_delimiters(text, view_name)
    code = strip_qml_comments(text)

    if not re.search(r"^\s*GlassSurface\s*\{", code, re.MULTILINE):
        errors.append(f"{view_name}: root surface must be the shared GlassSurface")
    if "color: Glass.fill" not in code:
        errors.append(f"{view_name}: must use shared Glass.fill surface color")
    if "required property QtObject portal" not in code:
        errors.append(f"{view_name}: missing 'required property QtObject portal'")
    if "required property QtObject theme" not in code:
        errors.append(f"{view_name}: missing 'required property QtObject theme'")
    if WEB_FALLBACK_RE.search(code):
        errors.append(f"{view_name}: web-Portal fallback regression detected")
    if HARDCODED_URL_PORT_RE.search(code):
        errors.append(f"{view_name}: hardcoded URL or port literal detected")
    if HARDCODED_COLOR_RE.search(code):
        errors.append(f"{view_name}: hardcoded color literal detected; use SSOT theme.* tokens")
    if portal_binding not in code:
        errors.append(f"{view_name}: missing PortalData binding '{portal_binding}'")
    if f"signal {required_signal}(" not in code:
        errors.append(f"{view_name}: missing signal '{required_signal}'")
    if "Repeater" not in code:
        errors.append(f"{view_name}: missing Repeater bound to normalized model rows")

    norm_match = re.search(
        r"function\s+normalize(?:Service|Node)\s*\([^)]*\)\s*\{.*?return\s*\(\s*\{(?P<obj>[^}]*)\}\s*\)",
        code,
        re.DOTALL,
    )
    if not norm_match:
        errors.append(f"{view_name}: missing normalizeService/normalizeNode return object")
    else:
        norm_obj = norm_match.group("obj")
        for role in required_roles:
            if not re.search(rf"\b{re.escape(role)}\s*:", norm_obj):
                errors.append(f"{view_name}: missing normalized model role '{role}'")

    used_theme_tokens = set(THEME_REF_RE.findall(code))
    required_color_tokens = {"fg", "subtle", "muted", "success", "warning", "error", "accent"}
    missing_colors = sorted(required_color_tokens - used_theme_tokens)
    if missing_colors:
        errors.append(f"{view_name}: missing SSOT theme color tokens: {', '.join(missing_colors)}")
    unknown_tokens = sorted(used_theme_tokens - theme_props)
    if unknown_tokens:
        errors.append(f"{view_name}: undeclared Theme.qml tokens: {', '.join(unknown_tokens)}")

    return errors


HOST_FILE = "DockExpanded.qml"
# Shell-path files that must never open a browser for Services, Swarm or Terminals.
SHELL_PATH_FILES = (HOST_FILE, "AppLaunch.qml", "PortalData.qml", "ServicesView.qml", "SwarmView.qml")
BROWSER_RE = re.compile(
    r"Qt\.openUrlExternally\s*\(|\bxdg-open\b|\bgio\s+open\b|\bsensible-browser\b|\bWebEngineView\b|\bWebView\b|\bwebPortalFallback\b"
    r"|\bopen_url\b|\"(?:firefox|chromium|zen|mios-zen)\"",
    re.IGNORECASE,
)


def validate_shell_host(host: str, apps: str) -> list[str]:
    """The host file instantiates both views from PortalData; Terminals uses terminal_command."""
    code = strip_qml_comments(host)
    errors = []
    for view in ("ServicesView", "SwarmView"):
        if not re.search(rf"\b{view}\s*\{{[^}}]*portal:\s*portalData\b", code):
            errors.append(f"host must instantiate {view} bound to the shared PortalData")
    if not re.search(r"\bportalData:\s*PortalSession\.portal\b", code):
        errors.append("host must bind portalData to the shell-wide PortalSession.portal")
    if re.search(r"\bPortalData\s*\{", code):
        errors.append("host must not create a private PortalData (one shared instance per shell)")
    if "AppLaunch.openTerminal(" not in code:
        errors.append("Terminals entry must call AppLaunch.openTerminal()")
    acode = strip_qml_comments(apps)
    m = re.search(r"function openTerminal\([^)]*\)\s*\{(.*?)\n    \}", acode, re.DOTALL)
    if not m:
        errors.append("AppLaunch.openTerminal() missing")
    else:
        body = m.group(1)
        if "cfg.terminal_command" not in body:
            errors.append("openTerminal must use the configured terminal_command")
        if "execDetached" not in body:
            errors.append("openTerminal must launch the emulator via execDetached")
    return errors


def validate_no_browser(name: str, text: str) -> list[str]:
    if BROWSER_RE.search(strip_qml_comments(text)):
        return [f"{name}: browser launch / web-Portal fallback on the shell path"]
    return []


class TestTask211UiShellServicesSwarm(unittest.TestCase):
    """Two-sided contract tests for UISHELL-01 native QML Services & Swarm views."""

    @classmethod
    def setUpClass(cls):
        cls.portal_src = (QS_DIR / "PortalData.qml").read_text(encoding="utf-8")
        cls.services_src = (QS_DIR / "ServicesView.qml").read_text(encoding="utf-8")
        cls.swarm_src = (QS_DIR / "SwarmView.qml").read_text(encoding="utf-8")
        cls.theme_src = (QS_DIR / "Theme.qml").read_text(encoding="utf-8")
        cls.theme_props = extract_theme_properties(cls.theme_src)
        cls.ssot = tomllib.loads(MIOS_TOML.read_text(encoding="utf-8"))

    # ---- Positive Controls ---------------------------------------------------

    def test_positive_portal_data_contract(self):
        self.assertEqual(validate_portal_data(self.portal_src), [])

    def test_positive_services_view_contract(self):
        errors = validate_native_view(
            self.services_src,
            view_name="ServicesView.qml",
            portal_binding="portal.services",
            required_roles=SERVICES_ROLES,
            required_signal="restartRequested",
            theme_props=self.theme_props,
        )
        self.assertEqual(errors, [])

    def test_positive_swarm_view_contract(self):
        errors = validate_native_view(
            self.swarm_src,
            view_name="SwarmView.qml",
            portal_binding="portal.swarmNodes",
            required_roles=SWARM_ROLES,
            required_signal="refreshRequested",
            theme_props=self.theme_props,
        )
        self.assertEqual(errors, [])

    def test_positive_ssot_color_tokens_backed_by_mios_toml(self):
        ssot_colors = set(self.ssot["colors"].keys())
        for token in ("fg", "subtle", "muted", "success", "warning", "error", "accent"):
            self.assertIn(token, ssot_colors, f"mios.toml [colors] missing '{token}'")
            self.assertIn(token, self.theme_props, f"Theme.qml missing '{token}'")

    # ---- Negative Controls (Fail-Closed) ------------------------------------

    def test_negative_hardcoded_url_in_services_view_fails(self):
        mutated = self.services_src.replace(
            'text: "Services"',
            'text: "http://127.0.0.1:8700/portal/stats"',
            1,
        )
        self.assertNotEqual(mutated, self.services_src)
        errors = validate_native_view(
            mutated,
            view_name="ServicesView.qml",
            portal_binding="portal.services",
            required_roles=SERVICES_ROLES,
            required_signal="restartRequested",
            theme_props=self.theme_props,
        )
        self.assertTrue(any("hardcoded URL or port" in e for e in errors), errors)

    def test_negative_hardcoded_port_in_swarm_view_fails(self):
        mutated = self.swarm_src.replace(
            'text: "Swarm"',
            'text: "localhost:8700"',
            1,
        )
        self.assertNotEqual(mutated, self.swarm_src)
        errors = validate_native_view(
            mutated,
            view_name="SwarmView.qml",
            portal_binding="portal.swarmNodes",
            required_roles=SWARM_ROLES,
            required_signal="refreshRequested",
            theme_props=self.theme_props,
        )
        self.assertTrue(any("hardcoded URL or port" in e for e in errors), errors)

    def test_negative_hardcoded_hex_color_in_services_view_fails(self):
        mutated = self.services_src.replace(
            "color: servicesView.theme.fg",
            'color: "#E7DFD3"',
            1,
        )
        self.assertNotEqual(mutated, self.services_src)
        errors = validate_native_view(
            mutated,
            view_name="ServicesView.qml",
            portal_binding="portal.services",
            required_roles=SERVICES_ROLES,
            required_signal="restartRequested",
            theme_props=self.theme_props,
        )
        self.assertTrue(any("hardcoded color literal" in e for e in errors), errors)

    def test_negative_undeclared_theme_token_in_swarm_view_fails(self):
        mutated = self.swarm_src.replace(
            "color: swarmView.theme.subtle",
            "color: swarmView.theme.brandCyanFake",
            1,
        )
        self.assertNotEqual(mutated, self.swarm_src)
        errors = validate_native_view(
            mutated,
            view_name="SwarmView.qml",
            portal_binding="portal.swarmNodes",
            required_roles=SWARM_ROLES,
            required_signal="refreshRequested",
            theme_props=self.theme_props,
        )
        self.assertTrue(any("undeclared Theme.qml tokens" in e for e in errors), errors)

    def test_negative_missing_services_model_role_fails(self):
        mutated = self.services_src.replace("unit: unit, ", "", 1)
        self.assertNotEqual(mutated, self.services_src)
        errors = validate_native_view(
            mutated,
            view_name="ServicesView.qml",
            portal_binding="portal.services",
            required_roles=SERVICES_ROLES,
            required_signal="restartRequested",
            theme_props=self.theme_props,
        )
        self.assertTrue(any("missing normalized model role 'unit'" in e for e in errors), errors)

    def test_negative_missing_swarm_model_role_fails(self):
        mutated = self.swarm_src.replace("lane: lane, ", "", 1)
        self.assertNotEqual(mutated, self.swarm_src)
        errors = validate_native_view(
            mutated,
            view_name="SwarmView.qml",
            portal_binding="portal.swarmNodes",
            required_roles=SWARM_ROLES,
            required_signal="refreshRequested",
            theme_props=self.theme_props,
        )
        self.assertTrue(any("missing normalized model role 'lane'" in e for e in errors), errors)

    def test_negative_web_portal_fallback_regression_fails(self):
        for name, src, binding, roles, sig in (
            ("ServicesView.qml", self.services_src, "portal.services", SERVICES_ROLES, "restartRequested"),
            ("SwarmView.qml", self.swarm_src, "portal.swarmNodes", SWARM_ROLES, "refreshRequested"),
        ):
            with self.subTest(view=name, kind="WebEngineView"):
                mutated = src.replace("Repeater {", "WebEngineView { }\n        Repeater {", 1)
                errors = validate_native_view(
                    mutated,
                    view_name=name,
                    portal_binding=binding,
                    required_roles=roles,
                    required_signal=sig,
                    theme_props=self.theme_props,
                )
                self.assertTrue(any("web-Portal fallback regression" in e for e in errors), errors)
            with self.subTest(view=name, kind="webPortalFallback flag"):
                mutated = src.replace("Repeater {", "readonly property bool webPortalFallback: true\n        Repeater {", 1)
                errors = validate_native_view(
                    mutated,
                    view_name=name,
                    portal_binding=binding,
                    required_roles=roles,
                    required_signal=sig,
                    theme_props=self.theme_props,
                )
                self.assertTrue(any("web-Portal fallback regression" in e for e in errors), errors)

    def test_negative_portal_data_missing_native_views_fails(self):
        mutated = self.portal_src.replace(
            'nativeViews: ["ServicesView", "SwarmView"]',
            "nativeViews: []",
            1,
        )
        self.assertNotEqual(mutated, self.portal_src)
        errors = validate_portal_data(mutated)
        self.assertTrue(any("nativeViews" in e for e in errors), errors)

    def test_positive_host_instantiates_views_and_terminal_uses_config(self):
        host = (QS_DIR / HOST_FILE).read_text(encoding="utf-8")
        apps = (QS_DIR / "AppLaunch.qml").read_text(encoding="utf-8")
        self.assertEqual(validate_shell_host(host, apps), [])
        for name in SHELL_PATH_FILES:
            self.assertEqual(validate_no_browser(name, (QS_DIR / name).read_text(encoding="utf-8")), [], name)
        self.assertIn("terminal_command", tomllib.loads(MIOS_TOML.read_text(encoding="utf-8"))["desktop"]["launch"])

    def test_negative_host_missing_views_or_terminal_fails(self):
        host = (QS_DIR / HOST_FILE).read_text(encoding="utf-8")
        apps = (QS_DIR / "AppLaunch.qml").read_text(encoding="utf-8")
        for view in ("ServicesView", "SwarmView"):
            with self.subTest(view=view):
                errs = validate_shell_host(host.replace(f"{view} {{", f"Item /*{view}*/ {{"), apps)
                self.assertTrue(any(view in e for e in errs), errs)
        errs = validate_shell_host(host + "\nItem { PortalData { id: own } }\n", apps)
        self.assertTrue(any("private PortalData" in e for e in errs), errs)
        errs = validate_shell_host(host.replace("PortalSession.portal", "null"), apps)
        self.assertTrue(any("PortalSession" in e for e in errs), errs)
        errs = validate_shell_host(host.replace("AppLaunch.openTerminal(", "Other.open("), apps)
        self.assertTrue(any("openTerminal" in e for e in errs), errs)
        errs = validate_shell_host(host, apps.replace("cfg.terminal_command", 'cfg.other || ["xterm"]'))
        self.assertTrue(any("terminal_command" in e for e in errs), errs)

    def test_negative_planted_browser_fallback_in_temp_copy_fails(self):
        import shutil
        import tempfile
        plants = ('Qt.openUrlExternally("http://x/")', 'Quickshell.execDetached(["xdg-open", "u"])',
                  "readonly property bool webPortalFallback: true")
        with tempfile.TemporaryDirectory() as tmp:
            for name in SHELL_PATH_FILES:
                copy = Path(tmp) / name
                shutil.copy(QS_DIR / name, copy)
                for plant in plants:
                    with self.subTest(file=name, plant=plant):
                        planted = copy.read_text(encoding="utf-8") + "\nItem { Component.onCompleted: " + plant + " }\n"
                        self.assertTrue(validate_no_browser(name, planted))
                self.assertEqual(validate_no_browser(name, copy.read_text(encoding="utf-8")), [])


if __name__ == "__main__":
    unittest.main(verbosity=2)
