#!/usr/bin/env python3
# AI-hint: Unit test for the diff-bake greenboot gate: failing service queues rollback and saves /etc; healthy service leaves state untouched.
# AI-doc: usr/share/doc/mios/manual/tests.md
"""Two-sided test of 60-mios-diff-bake-verify.sh and fail.d/60-mios-diff-rollback.sh."""
import json, os, subprocess, tempfile

_ROOT = os.path.normpath(os.path.join(os.path.dirname(os.path.abspath(__file__)), ".."))
_CHECK = os.path.join(_ROOT, "usr/lib/greenboot/check/required.d/60-mios-diff-bake-verify.sh")
_FAIL = os.path.join(_ROOT, "usr/lib/greenboot/fail.d/60-mios-diff-rollback.sh")


def _env(tmp, active):
    # Shell functions via BASH_ENV stand in for systemctl/bootc (no executable stubs needed).
    rc = os.path.join(tmp, "rc.sh")
    with open(rc, "w") as fh:
        fh.write('systemctl() { [[ "${@: -1}" == "%s" ]]; }\n' % active)
        fh.write('bootc() { echo "$*" >> "%s/bootc.log"; if [[ "$1" == status ]]; then echo '
                 "'{\"status\":{\"booted\":{\"image\":{\"imageDigest\":\"sha256:bad\"}},"
                 "\"rollback\":{\"image\":{\"imageDigest\":\"sha256:good\"}}}}'; fi; }\n" % tmp)
    toml = os.path.join(tmp, "m.toml")
    with open(toml, "w") as fh:
        fh.write('[greenboot]\ncritical_services=["alpha"]\n[greenboot.probe]\nalpha={unit="alpha.service"}\n')
    os.makedirs(os.path.join(tmp, "etc")); os.makedirs(os.path.join(tmp, "st", "etc-restore")); open(os.path.join(tmp, "etc/edit.conf"), "w").write("x")
    os.makedirs(os.path.join(tmp, "diff", "quarantine")); open(os.path.join(tmp, "diff/pending-1"), "w").write("d")
    e = dict(os.environ, BASH_ENV=rc, GREENBOOT_FORCE="1", MIOS_GB_STATE_DIR=os.path.join(tmp, "st"),
             MIOS_GB_TOML=toml, MIOS_GB_OVERLAYS=os.path.join(tmp, "none.toml"), MIOS_GB_ETC=os.path.join(tmp, "etc"),
             MIOS_GB_DIFF_DIR=os.path.join(tmp, "diff"))
    return e


def test_failing_service_queues_rollback():
    with tempfile.TemporaryDirectory(dir=os.environ.get("MIOS_TEST_TMP")) as tmp:
        e = _env(tmp, "other.service")
        assert subprocess.run(["bash", _CHECK], env=e).returncode == 1
        assert subprocess.run(["bash", _FAIL], env=e).returncode == 0
        assert "rollback" in open(os.path.join(tmp, "bootc.log")).read().split()
        ev = json.loads(open(os.path.join(tmp, "st/rollback-events.jsonl")).read().splitlines()[-1])
        assert ev["rollback_queued"] and ev["etc_saved"] and os.path.isfile(ev["etc_restore_archive"])
        assert ev["failed_deployment"] == "sha256:bad" and ev["restore_deployment"] == "sha256:good"
        assert ev["quarantined"] == ["pending-1"] and "alpha" in ev["reason"]


def test_healthy_service_changes_nothing():
    with tempfile.TemporaryDirectory(dir=os.environ.get("MIOS_TEST_TMP")) as tmp:
        e = _env(tmp, "alpha.service")
        assert subprocess.run(["bash", _CHECK], env=e).returncode == 0
        assert not os.path.exists(os.path.join(tmp, "st/diff-bake-failure"))
        assert not os.path.exists(os.path.join(tmp, "bootc.log"))


def test_no_pending_diff_never_gates_the_boot():
    with tempfile.TemporaryDirectory(dir=os.environ.get("MIOS_TEST_TMP")) as tmp:
        e = _env(tmp, "other.service")
        os.remove(os.path.join(tmp, "diff/pending-1"))
        r = subprocess.run(["bash", _CHECK], env=e, capture_output=True, text=True)
        assert r.returncode == 0 and "no pending diff-bake" in r.stdout, r.stdout + r.stderr
        assert not os.path.exists(os.path.join(tmp, "st/diff-bake-failure"))


if __name__ == "__main__":
    test_failing_service_queues_rollback(); test_healthy_service_changes_nothing()
    test_no_pending_diff_never_gates_the_boot(); print("ok")
