#!/usr/bin/env python3
# AI-hint: Contract tests for windows of remote displays ([desktop.remote_windows], miosd placement): SSOT keys, the dock's launch record, both kinds of desktop and the guide hold here and fail before the change; MIOS_CARGO_TESTS=1 also runs the Rust decisions (a remote dock's app opens on the remote display, its windows go to the main display on disconnect and back on reconnect).
# AI-related: src/mios-rs/miosd/src/remote_windows.rs, src/mios-rs/miosd/src/placement.rs, usr/share/mios/mios.toml, usr/share/mios/quickshell/DockLamp.qml, usr/share/mios/quickshell/AppLaunch.qml, usr/share/mios/quickshell/Search.qml, usr/share/doc/mios/remote-desktop.md
import os, re, shutil, subprocess, sys, tomllib, unittest

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
RUST = "src/mios-rs/miosd/src/remote_windows.rs"
NEG_REF = os.environ.get("NEG_REF") or "f1828f58"


def read(rel, ref=None):
    if ref is None:
        p = os.path.join(ROOT, rel)
        if not os.path.exists(p):
            return ""
        with open(p) as f:
            return f.read()
    r = subprocess.run(["git", "-C", ROOT, "show", f"{ref}:{rel}"], capture_output=True, text=True)
    return r.stdout if r.returncode == 0 else ""


def ssot(ref=None):
    return tomllib.loads(read("usr/share/mios/mios.toml", ref))


def contract_table(ref=None):
    t = ssot(ref).get("desktop", {}).get("remote_windows")
    assert isinstance(t, dict), "[desktop.remote_windows] missing"
    assert t.get("enabled") is True
    assert isinstance(t.get("launch_match_ms"), int) and t["launch_match_ms"] >= 10000, "slow apps start in seconds"
    assert isinstance(t.get("return_settle_ms"), int) and 0 < t["return_settle_ms"] <= 10000
    # The owner, 5 December 04:40: windows return to a phone's RDP display only when it reconnects within 24 h.
    assert t.get("return_within_min") == 1440, "return_within_min: a day"
    rust = read(RUST, ref)
    for key in t:
        assert f'"{key}"' in rust, f"{key} is not read by {RUST}"


def contract_launch_record(ref=None):
    """miosd reads the record the dock writes: same file, the display the launch came from, the classes."""
    t = ssot(ref).get("desktop", {}).get("remote_windows", {})
    lamp = read("usr/share/mios/quickshell/DockLamp.qml", ref)
    assert t.get("launch_file") and f'"/{t["launch_file"]}"' in lamp, "launch_file is not the dock's launch record"
    for field in ("output:", "classes:", "time_ms:", "app_id:"):
        assert field in lamp.split("function recordLaunch", 1)[1].split("launchWriter.setText", 1)[0], field
    rust = read(RUST, ref)
    for field in ('"pending"', '"output"', '"classes"', '"time_ms"', '"app_id"', "MIOS_LAMP_LAUNCH_JSON"):
        assert field in rust + read("src/mios-rs/miosd/src/placement.rs", ref), f"{field} not read"
    # the dock and the app menu pass the display they are on
    assert re.search(r"AppLaunch\.launch\(entry, outName", read("usr/share/mios/quickshell/Sidebar.qml", ref))
    assert re.search(r"AppLaunch\.launch\(row\.entry, searchWindow\.outputName", read("usr/share/mios/quickshell/Search.qml", ref))
    assert "DockLamp.recordLaunch(entry, targetOutput" in read("usr/share/mios/quickshell/AppLaunch.qml", ref)


def contract_both_desktops(ref=None):
    """One service decides in the live session and in a desktop of one's own; remote displays are named once."""
    d = ssot(ref)["desktop"]
    assert "mios-placement.service" in d["nested"]["targets"]["headless"]["services"]
    out = d["nested"]["targets"]["headless"]["output"]
    rdp = ssot(ref)["remote"]["rdp"]["virtual_output"]
    prefixes = d["mobile"]["remote_name_prefixes"]
    assert any(out.startswith(p) for p in prefixes) and any(rdp.startswith(p) for p in prefixes)
    placement = read("src/mios-rs/miosd/src/placement.rs", ref)
    assert "remote_event" in placement and "remote_due" in placement and "remote_load" in placement
    assert "mod remote_windows;" in read("src/mios-rs/miosd/src/main.rs", ref)
    rust = read(RUST, ref)
    for event in ("monitorremoved", "monitoradded", "openwindow", "movewindowv2", "closewindow"):
        assert f'"{event}"' in placement, event
    for test in ("an_app_started_from_the_remote_dock_opens_on_the_remote_display",
                 "windows_go_to_the_main_display_on_disconnect_and_come_back_on_reconnect",
                 "a_desktop_of_ones_own_keeps_its_windows_on_its_one_display",
                 "windows_come_back_only_to_a_display_that_returns_within_the_set_time"):
        assert f"fn {test}" in rust, test


def contract_guide(ref=None):
    g = read("usr/share/doc/mios/remote-desktop.md", ref)
    assert "[desktop.remote_windows]" in g
    assert "move to the main" in g and "go back to its display" in g
    assert "return_within_min" in g


CONTRACTS = [contract_table, contract_launch_record, contract_both_desktops, contract_guide]


class RemoteWindows(unittest.TestCase):
    def test_contracts_hold(self):
        for c in CONTRACTS:
            with self.subTest(c.__name__):
                c()

    def test_contracts_fail_before_the_change(self):
        if subprocess.run(["git", "-C", ROOT, "cat-file", "-e", f"{NEG_REF}^{{commit}}"], capture_output=True).returncode:
            self.skipTest(f"{NEG_REF} is not in this clone")
        for c in CONTRACTS:
            with self.subTest(c.__name__):
                with self.assertRaises((AssertionError, KeyError)):
                    c(NEG_REF)

    @unittest.skipUnless(os.environ.get("MIOS_CARGO_TESTS") == "1" and shutil.which("cargo"),
                         "set MIOS_CARGO_TESTS=1 to run the Rust decisions (builds miosd)")
    def test_rust_decisions(self):
        r = subprocess.run(["cargo", "test", "--offline", "-q", "-p", "miosd", "--bin", "miosd", "remote_windows"],
                           cwd=os.path.join(ROOT, "src/mios-rs"), capture_output=True, text=True)
        self.assertEqual(r.returncode, 0, r.stdout[-4000:] + r.stderr[-4000:])
        self.assertRegex(r.stdout, r"test result: ok\. (1[0-9]|[2-9][0-9]) passed")


if __name__ == "__main__":
    unittest.main()
