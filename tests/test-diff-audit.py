#!/usr/bin/env python3
# AI-hint: Suite for the operator diff auditor (task_3213): the `mios diff audit` entry point and verb wiring, the engine's fail-closed rules (unknown path refused, unreadable ledger is an error, rejection recorded, stale decisions dropped, secrets redacted in patches), the scripted terminal session (high-risk needs a typed yes; quit/EOF write nothing) and DiffReview.qml -- statically (linked into the shell, loaded by Config.qml, calls only flags the back-end accepts) and, where cage and quickshell exist, driven for real in a headless compositor against the real back-end. The back-end is compiled into miosd and is started through tools/lib/miosd.sh. Negative controls: the pre-fix path normaliser and a back-end that cannot start.
# AI-related: tools/lib/miosd.sh, usr/libexec/mios/mios-diff-audit, usr/libexec/mios/ux/diff_auditor.py, usr/share/mios/shell/components/DiffReview.qml, usr/share/mios/quickshell/Config.qml, usr/bin/mios
"""Unit, integration and live tests of the accrued-diff auditor (CLI and Quickshell)."""

import json
import os
import re
import shutil
import subprocess
import tempfile
import unittest

ROOT = os.path.abspath(os.path.join(os.path.dirname(os.path.abspath(__file__)), ".."))
MIOSD = os.path.join(ROOT, "tools", "lib", "miosd.sh")
TOOL = [MIOSD, "mios-diff-audit"]
QML = os.path.join(ROOT, "usr", "share", "mios", "shell", "components", "DiffReview.qml")
QS_DIR = os.path.join(ROOT, "usr", "share", "mios", "quickshell")


def setUpModule():
    probe = subprocess.run([*TOOL, "--help"], capture_output=True, text=True, timeout=60)
    if probe.returncode == 127:
        raise unittest.SkipTest(probe.stderr.strip())


LEDGER = {
    "schema_version": "1.0",
    "status": "ready_for_review",
    "entries": [
        {"path": "etc/skel/.bashrc", "status": "M ", "type": "modified", "size_bytes": 40, "risk": "safe", "last_observed": "t1"},
        {"path": ".config/mios/theme.toml", "status": "??", "type": "untracked", "size_bytes": 9, "risk": "safe", "last_observed": "t1"},
        {"path": "etc/pam.d/system-auth", "status": "M ", "type": "modified", "size_bytes": 28, "risk": "high-risk", "last_observed": "t1"},
        {"path": "srv/x.conf", "status": "??", "type": "untracked", "size_bytes": 4, "risk": "review", "last_observed": "t1"},
    ],
}


class Sandbox:
    """A scratch system root with a ledger; never the host's /var/run/mios."""

    def __init__(self):
        self.dir = tempfile.mkdtemp(prefix="mios-diff-audit-")
        self.ledger = os.path.join(self.dir, "ledger.json")
        self.staged = os.path.join(self.dir, "staged.json")
        self.write_ledger(LEDGER)
        for rel, body in (
            ("etc/skel/.bashrc", 'alias ll="ls -l"\npassword = hunter2\n'),
            ("etc/pam.d/system-auth", "auth required pam_permit.so\n"),
            ("srv/x.conf", "a=1\n"),
        ):
            target = os.path.join(self.dir, rel)
            os.makedirs(os.path.dirname(target), exist_ok=True)
            with open(target, "w", encoding="utf-8") as f:
                f.write(body)

    def write_ledger(self, ledger):
        with open(self.ledger, "w", encoding="utf-8") as f:
            json.dump(ledger, f)

    def argv(self, *args):
        # `mios diff audit ...` passes the subcommand first; the sandbox paths follow it.
        sub, rest = (["audit"], args[1:]) if args[:1] == ("audit",) else ([], args)
        return [*TOOL, *sub, "--ledger", self.ledger, "--staged-out", self.staged, "--root", self.dir, *rest]

    def run(self, *args, stdin=""):
        return subprocess.run(self.argv(*args), capture_output=True, text=True, timeout=60, input=stdin)

    def json(self, *args):
        """The JSON reply of a call that must succeed."""
        result = self.run(*args, "--json")
        if result.returncode != 0:
            raise AssertionError(f"{args} exited {result.returncode}: {result.stdout}{result.stderr}")
        return json.loads(result.stdout)

    def decide(self, *args):
        return self.json(*args)["staged_manifest"]

    def decisions(self):
        """The earlier decisions that still stand."""
        return {e["path"]: e["audit_state"] for e in self.json("--list")["entries"] if e["audit_state"] != "pending"}

    def patch(self, path):
        return self.json("--show", path)

    def staged_manifest(self):
        with open(self.staged, "r", encoding="utf-8") as f:
            return json.load(f)

    def close(self):
        shutil.rmtree(self.dir, ignore_errors=True)


class SandboxCase(unittest.TestCase):
    def setUp(self):
        self.box = Sandbox()
        self.addCleanup(self.box.close)


class TestEngine(SandboxCase):
    def assert_unknown(self, paths, *args):
        result = self.box.run(*args, "--json")
        self.assertEqual(result.returncode, 2, result.stdout + result.stderr)
        self.assertEqual(json.loads(result.stdout)["unknown_paths"], paths)

    def test_review_order_is_high_risk_first_and_all_pending(self):
        entries = self.box.json("--list")["entries"]
        self.assertEqual([e["risk"] for e in entries], ["high-risk", "review", "safe", "safe"])
        self.assertEqual({e["audit_state"] for e in entries}, {"pending"})

    def test_unknown_path_is_refused_and_nothing_is_written(self):
        self.assert_unknown(["usr/bin/not-accrued"], "--approve", "etc/skel/.bashrc", "usr/bin/not-accrued")
        self.assertFalse(os.path.exists(self.box.staged))

    def test_dotted_path_is_matched(self):
        manifest = self.box.decide("--approve", "./.config/mios/theme.toml")
        self.assertEqual([d["path"] for d in manifest["approved_diffs"]], [".config/mios/theme.toml"])

    def test_negative_control_old_normaliser_loses_the_dotted_path(self):
        # The normaliser this suite replaced: str.lstrip("./") strips the leading dot of a dotfile directory,
        # so the same approval named a path that is not in the ledger and was silently dropped.
        old = "./.config/mios/theme.toml".replace("\\", "/").lstrip("./").lstrip("/")
        self.assertNotIn(old, {e["path"] for e in LEDGER["entries"]})
        self.assert_unknown([old], "--approve", old)

    def test_rejection_alone_is_recorded_and_not_bake_ready(self):
        manifest = self.box.decide("--reject", "etc/pam.d/system-auth")
        self.assertFalse(manifest["bake_ready"])
        self.assertEqual([d["path"] for d in self.box.staged_manifest()["rejected_diffs"]], ["etc/pam.d/system-auth"])

    def test_rejection_wins_over_approval(self):
        manifest = self.box.decide("--approve-all", "--reject", "etc/pam.d/system-auth")
        self.assertNotIn("etc/pam.d/system-auth", [d["path"] for d in manifest["approved_diffs"]])
        self.assertEqual(manifest["total_rejected"], 1)

    def test_approve_safe_never_approves_other_tiers(self):
        manifest = self.box.decide("--approve-safe")
        self.assertEqual({d["risk"] for d in manifest["approved_diffs"]}, {"safe"})
        self.assertEqual(manifest["total_pending"], 2)

    def test_dry_run_writes_nothing(self):
        self.box.decide("--approve-all", "--dry-run")
        self.assertFalse(os.path.exists(self.box.staged))

    def test_prior_decision_is_dropped_when_the_diff_was_observed_again(self):
        self.box.decide("--approve", "etc/skel/.bashrc", "--reject", "srv/x.conf")
        self.assertEqual(self.box.decisions(), {"etc/skel/.bashrc": "approved", "srv/x.conf": "rejected"})
        changed = json.loads(json.dumps(LEDGER))
        changed["entries"][0]["last_observed"] = "t2"   # the approved file changed after the approval
        self.box.write_ledger(changed)
        self.assertEqual(self.box.decisions(), {"srv/x.conf": "rejected"})

    def test_keep_prior_keeps_only_what_this_call_does_not_decide(self):
        self.box.decide("--approve", "etc/skel/.bashrc", "--reject", "srv/x.conf")
        manifest = self.box.decide("--approve", "srv/x.conf", "--keep-prior")
        self.assertEqual(sorted(d["path"] for d in manifest["approved_diffs"]), ["etc/skel/.bashrc", "srv/x.conf"])
        without = self.box.decide("--approve", "srv/x.conf")
        self.assertEqual([d["path"] for d in without["approved_diffs"]], ["srv/x.conf"])

    def test_reset_withdraws_every_decision(self):
        self.box.decide("--approve-all")
        self.assertTrue(self.box.json("--reset")["reset"]["removed"])
        self.assertFalse(os.path.exists(self.box.staged))
        self.assertEqual(self.box.decisions(), {})

    def test_unreadable_ledger_is_an_error_not_an_empty_review(self):
        with open(self.box.ledger, "w", encoding="utf-8") as f:
            f.write("{ not json")
        result = self.box.run("--list", "--json")
        self.assertEqual(result.returncode, 1)
        self.assertEqual(json.loads(result.stdout)["status"], "error")
        os.remove(self.box.ledger)
        self.assertEqual(self.box.json("--list")["entries"], [])   # absent: nothing accrued yet

    def test_patch_is_redacted(self):
        patch = self.box.patch("etc/skel/.bashrc")
        self.assertTrue(patch["available"])
        self.assertIn('+alias ll="ls -l"', patch["patch"])
        self.assertNotIn("hunter2", patch["patch"])
        self.assertIn("[REDACTED]", patch["patch"])

    def test_patch_redacts_wifi_keyfile_secret(self):
        rel = "etc/NetworkManager/system-connections/home.nmconnection"
        ledger = json.loads(json.dumps(LEDGER))
        ledger["entries"].append({"path": rel, "status": "??", "risk": "safe", "size_bytes": 1, "last_observed": "t1"})
        self.box.write_ledger(ledger)
        target = os.path.join(self.box.dir, rel)
        os.makedirs(os.path.dirname(target))
        with open(target, "w", encoding="utf-8") as f:
            f.write("[wifi-security]\nkey-mgmt=wpa-psk\npsk=correct horse battery\n")
        patch = self.box.patch(rel)["patch"]
        self.assertNotIn("correct horse", patch)
        self.assertIn("key-mgmt=wpa-psk", patch)

    def test_patch_of_tracked_file_is_the_git_diff(self):
        git = ["git", "-C", self.box.dir, "-c", "user.name=t", "-c", "user.email=t@mios.local"]
        subprocess.run(["git", "-C", self.box.dir, "init", "-q"], check=True)
        subprocess.run(git + ["add", "etc/pam.d/system-auth"], check=True)
        subprocess.run(git + ["commit", "-q", "-m", "init"], check=True)
        with open(os.path.join(self.box.dir, "etc/pam.d/system-auth"), "a", encoding="utf-8") as f:
            f.write("auth sufficient pam_rootok.so\n")
        patch = self.box.patch("etc/pam.d/system-auth")["patch"]
        self.assertIn("+auth sufficient pam_rootok.so", patch)
        self.assertNotIn("+auth required pam_permit.so", patch)   # unchanged line is context, not an addition

    def test_patch_refuses_a_path_outside_the_ledger(self):
        with open(os.path.join(self.box.dir, "secret.txt"), "w", encoding="utf-8") as f:
            f.write("not accrued\n")
        for path in ("secret.txt", "../../etc/shadow", "/etc/shadow"):
            self.assert_unknown([path.lstrip("/")], "--show", path)

    def test_binary_file_has_no_patch(self):
        with open(os.path.join(self.box.dir, "srv/x.conf"), "wb") as f:
            f.write(b"\x00\x01\x02")
        patch = self.box.patch("srv/x.conf")
        self.assertFalse(patch["available"])
        self.assertEqual(patch["reason"], "binary file")


class TestInteractiveSession(SandboxCase):
    def session(self, answers):
        """A review that is given these answers, then a closed terminal."""
        result = self.box.run("--interactive", stdin="".join(f"{answer}\n" for answer in answers))
        return result.returncode, result.stdout

    def test_full_review_stages_the_decisions(self):
        # order: pam (high-risk), srv/x.conf (review), .config (safe), .bashrc (safe)
        rc, text = self.session(["a", "yes", "r", "s", "a", "y"])
        self.assertEqual(rc, 0, text)
        manifest = self.box.staged_manifest()
        self.assertEqual(sorted(d["path"] for d in manifest["approved_diffs"]), ["etc/pam.d/system-auth", "etc/skel/.bashrc"])
        self.assertEqual([d["path"] for d in manifest["rejected_diffs"]], ["srv/x.conf"])
        self.assertEqual([d["path"] for d in manifest["pending_diffs"]], [".config/mios/theme.toml"])

    def test_high_risk_is_not_approved_without_the_typed_yes(self):
        rc, text = self.session(["a", "y", "s", "s", "s", "a", "y"])   # "y" is not "yes": asked again, then skipped
        self.assertEqual(rc, 0, text)
        self.assertIn("not approved", text)
        self.assertEqual([d["path"] for d in self.box.staged_manifest()["approved_diffs"]], ["etc/skel/.bashrc"])

    def test_quit_writes_nothing(self):
        rc, _ = self.session(["a", "yes", "r", "q"])
        self.assertEqual(rc, 1)
        self.assertFalse(os.path.exists(self.box.staged))

    def test_closed_terminal_writes_nothing(self):
        rc, _ = self.session(["a", "yes", "r"])   # input ends mid-review
        self.assertEqual(rc, 1)
        self.assertFalse(os.path.exists(self.box.staged))

    def test_declined_confirmation_writes_nothing(self):
        rc, _ = self.session(["r", "r", "a", "a", "n"])
        self.assertEqual(rc, 1)
        self.assertFalse(os.path.exists(self.box.staged))

    def test_diff_is_shown_redacted_on_request(self):
        rc, text = self.session(["s", "s", "s", "d", "s"])
        self.assertEqual(rc, 0)
        self.assertIn('+alias ll="ls -l"', text)
        self.assertNotIn("hunter2", text)
        self.assertFalse(os.path.exists(self.box.staged))   # no decision made

    def test_skip_keeps_and_undecide_withdraws_an_earlier_decision(self):
        self.box.decide("--approve", "etc/skel/.bashrc", "--reject", "srv/x.conf")
        rc, text = self.session(["s", "u", "s", "s", "y"])   # srv/x.conf back to pending, .bashrc kept
        self.assertEqual(rc, 0, text)
        manifest = self.box.staged_manifest()
        self.assertEqual([d["path"] for d in manifest["approved_diffs"]], ["etc/skel/.bashrc"])
        self.assertEqual(manifest["total_rejected"], 0)

    def test_nothing_accrued(self):
        os.remove(self.box.ledger)
        rc, text = self.session([])
        self.assertEqual(rc, 0)
        self.assertIn("No accrued diffs", text)


class TestCli(SandboxCase):
    def test_audit_subcommand_lists_json(self):
        result = self.box.run("audit", "--list", "--json")
        self.assertEqual(result.returncode, 0, result.stderr)
        reply = json.loads(result.stdout)
        self.assertEqual(reply["total"], 4)
        self.assertEqual(reply["entries"][0]["path"], "etc/pam.d/system-auth")

    def test_subcommand_is_optional_and_unknown_one_is_refused(self):
        self.assertEqual(self.box.run("--list").returncode, 0)
        bogus = subprocess.run([*TOOL, "bake"], capture_output=True, text=True, timeout=60)
        self.assertEqual(bogus.returncode, 2)
        self.assertIn("unknown subcommand", bogus.stderr)

    def test_unknown_path_exits_2_with_json_error(self):
        result = self.box.run("--approve", "usr/bin/not-accrued", "--json")
        self.assertEqual(result.returncode, 2)
        self.assertEqual(json.loads(result.stdout)["unknown_paths"], ["usr/bin/not-accrued"])
        self.assertFalse(os.path.exists(self.box.staged))

    def test_stage_then_list_shows_state_then_reset(self):
        staged = self.box.run("--approve", "etc/skel/.bashrc", "--reject", "srv/x.conf", "--json")
        self.assertEqual(staged.returncode, 0, staged.stdout + staged.stderr)
        states = {e["path"]: e["audit_state"] for e in json.loads(self.box.run("--list", "--json").stdout)["entries"]}
        self.assertEqual(states["etc/skel/.bashrc"], "approved")
        self.assertEqual(states["srv/x.conf"], "rejected")
        self.assertEqual(states["etc/pam.d/system-auth"], "pending")
        self.assertEqual(self.box.run("--reset", "--json").returncode, 0)
        self.assertFalse(os.path.exists(self.box.staged))

    def test_without_a_terminal_no_session_starts(self):
        # Not a tty: the default is the listing, never a prompt that would block a service or a pipe.
        result = subprocess.run(self.box.argv("audit"), capture_output=True, text=True, timeout=60, stdin=subprocess.DEVNULL)
        self.assertEqual(result.returncode, 0)
        self.assertIn("Accrued Modifications (4 items)", result.stdout)

    def test_show_json(self):
        reply = json.loads(self.box.run("--show", "etc/skel/.bashrc", "--json").stdout)
        self.assertEqual(reply["status"], "ok")
        self.assertNotIn("hunter2", reply["patch"])

    def test_verb_is_wired_into_the_dispatcher(self):
        with open(os.path.join(ROOT, "usr", "bin", "mios"), "r", encoding="utf-8") as f:
            source = f.read()
        self.assertRegex(source, r'"diff":\s*\["/usr/libexec/mios/mios-diff-audit"\]')
        self.assertIn("mios diff audit", source)
        link = os.path.join(ROOT, "usr", "libexec", "mios", "mios-diff-audit")
        self.assertEqual(os.path.normpath(os.path.join(os.path.dirname(link), os.readlink(link))),
                         os.path.join(ROOT, "usr", "bin", "miosd"), "mios-diff-audit must start miosd")


def cli_flags():
    """Every long option the back-end's parser accepts."""
    text = subprocess.run([*TOOL, "--help"], capture_output=True, text=True, timeout=60, check=True).stdout
    return {flag for line in re.findall(r"^  (-.*)", text, re.M) for flag in re.findall(r"--[a-z][a-z-]*", line.split("  ")[0])}


class TestQuickshellComponent(unittest.TestCase):
    def setUp(self):
        with open(QML, "r", encoding="utf-8") as f:
            self.qml = f.read()

    def test_component_is_linked_into_the_shell_and_loaded(self):
        link = os.path.join(QS_DIR, "DiffReview.qml")
        self.assertTrue(os.path.islink(link), "the shell loads the component through a link in its config directory")
        self.assertEqual(os.readlink(link), "../shell/components/DiffReview.qml")
        self.assertEqual(os.path.realpath(link), os.path.realpath(QML))
        with open(os.path.join(QS_DIR, "Config.qml"), "r", encoding="utf-8") as f:
            self.assertIn('Qt.resolvedUrl("DiffReview.qml")', f.read())

    def test_component_calls_only_flags_the_backend_accepts(self):
        used = set(re.findall(r'"(--[a-z][a-z-]*)"', self.qml))
        self.assertTrue({"--list", "--show", "--approve", "--reject", "--reset", "--json"} <= used, used)
        self.assertEqual(used - cli_flags(), set(), "DiffReview.qml passes a flag mios-diff-audit does not define")

    def test_negative_control_flag_check_catches_an_undefined_flag(self):
        used = set(re.findall(r'"(--[a-z][a-z-]*)"', self.qml.replace('"--reset"', '"--clear-all"')))
        self.assertEqual(used - cli_flags(), {"--clear-all"})

    def test_patch_is_rendered_as_plain_text(self):
        self.assertIn("textFormat: Text.PlainText", self.qml)

    def test_ipc_target(self):
        self.assertRegex(self.qml, r'IpcHandler\s*\{\s*target:\s*"diffreview"')


HARNESS = r"""
import QtQuick
import Quickshell
import Quickshell.Io
ShellRoot {
    id: root
    property int step: 0
    property string acc: ""
    readonly property string st: Quickshell.env("PROBE_STATE")
    DiffReview {
        id: r
        backend: Quickshell.env("PROBE_BAD") ? ["/nonexistent/mios-diff-audit"]
            : [Quickshell.env("PROBE_MIOSD"), "mios-diff-audit", "--ledger", root.st + "/ledger.json",
               "--staged-out", root.st + "/staged.json", "--root", root.st]
    }
    Process { id: out; onRunningChanged: if (!running && root.step >= 5) Qt.quit() }
    function report(key, value) {
        acc += JSON.stringify([key, value]) + "\n"
        out.command = ["sh", "-c", "printf '%s' \"$1\" > \"$2\"", "sh", acc, st + "/probe.txt"]
        out.running = true
    }
    Timer {
        interval: 1500; running: true; repeat: true
        onTriggered: {
            root.step++
            if (root.step === 1) r.open = true
            else if (root.step === 2) {
                const loaded = { entries: r.entries.map(e => e.path), failed: r.failed, status: r.status }
                r.decide("etc/pam.d/system-auth", "approved")
                const first = { armed: r.armed, decisions: r.decisions }
                r.decide("etc/pam.d/system-auth", "approved")
                r.approveSafe(); r.decide("srv/x.conf", "rejected"); r.decide("not/in/ledger", "approved")
                r.select("etc/skel/.bashrc")
                root.report("loaded", loaded); root.report("first_press", first)
                root.report("decided", { decisions: r.decisions, dirty: r.dirty })
                r.stage()
            } else if (root.step === 3) {
                root.report("staged", { failed: r.failed, dirty: r.dirty, staged: r.staged, patch: r.patch })
                r.decisions = ({}); r.stage()
            } else if (root.step === 4) {
                root.report("reset", { failed: r.failed, dirty: r.dirty, staged: r.staged })
            } else if (root.step === 5) root.report("done", true)
            else if (root.step > 6) Qt.quit()
        }
    }
}
"""


@unittest.skipUnless(shutil.which("cage") and shutil.which("quickshell"), "needs cage and quickshell (headless compositor run)")
class TestQuickshellLive(SandboxCase):
    """The real component, in a private headless compositor, driving the real back-end."""

    def drive(self, bad=False):
        config = os.path.join(self.box.dir, "qs")
        os.makedirs(config)
        for name in os.listdir(QS_DIR):
            if name.endswith(".qml") and name != "Config.qml":
                os.symlink(os.path.join(QS_DIR, name), os.path.join(config, name))
        with open(os.path.join(config, "shell.qml"), "w", encoding="utf-8") as f:
            f.write(HARNESS)
        env = {k: v for k, v in os.environ.items() if k not in ("WAYLAND_DISPLAY", "DISPLAY", "HYPRLAND_INSTANCE_SIGNATURE")}
        env.update(WLR_BACKENDS="headless", WLR_LIBINPUT_NO_DEVICES="1", WLR_RENDERER="pixman",
                   PROBE_STATE=self.box.dir, PROBE_MIOSD=MIOSD)
        if bad:
            env["PROBE_BAD"] = "1"
        try:
            run = subprocess.run(["cage", "--", "quickshell", "-p", os.path.join(config, "shell.qml")],
                                 env=env, capture_output=True, text=True, timeout=60)
        except subprocess.TimeoutExpired as exc:
            self.fail(f"headless shell did not finish: {exc}")
        log = run.stdout + run.stderr
        probe = os.path.join(self.box.dir, "probe.txt")
        if not os.path.isfile(probe):
            if "DiffReview" in log:
                self.fail(f"component did not load:\n{log[-2000:]}")
            self.skipTest("no headless compositor session could be started here")
        self.assertNotRegex(log, r"DiffReview\.qml\[\d+:-?\d+\]: \w*Error", "a binding in DiffReview.qml failed")
        with open(probe, "r", encoding="utf-8") as f:
            return dict(json.loads(line) for line in f.read().splitlines() if line)

    def test_review_stage_and_reset_through_the_component(self):
        seen = self.drive()
        self.assertIn("done", seen)
        self.assertEqual(seen["loaded"]["entries"][0], "etc/pam.d/system-auth")
        self.assertEqual(len(seen["loaded"]["entries"]), 4)
        self.assertFalse(seen["loaded"]["failed"])
        # first press on a high-risk row arms it and decides nothing
        self.assertEqual(seen["first_press"], {"armed": "etc/pam.d/system-auth", "decisions": {}})
        self.assertEqual(seen["decided"]["decisions"], {
            "etc/pam.d/system-auth": "approved", "etc/skel/.bashrc": "approved",
            ".config/mios/theme.toml": "approved", "srv/x.conf": "rejected"})
        self.assertTrue(seen["decided"]["dirty"])
        self.assertFalse(seen["staged"]["failed"])
        self.assertFalse(seen["staged"]["dirty"])
        self.assertEqual(seen["staged"]["staged"], seen["decided"]["decisions"])   # read back from the back-end
        self.assertIn('+alias ll="ls -l"', seen["staged"]["patch"])
        self.assertNotIn("hunter2", seen["staged"]["patch"])
        self.assertEqual(seen["reset"]["staged"], {})
        self.assertFalse(os.path.exists(self.box.staged))

    def test_negative_control_missing_backend_is_reported_not_awaited(self):
        seen = self.drive(bad=True)
        self.assertTrue(seen["loaded"]["failed"])
        self.assertIn("no answer", seen["loaded"]["status"])
        self.assertEqual(seen["decided"]["decisions"], {})
        self.assertFalse(os.path.exists(self.box.staged))


if __name__ == "__main__":
    unittest.main(verbosity=2)
