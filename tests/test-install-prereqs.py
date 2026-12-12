#!/usr/bin/env python3
# AI-hint: Checks that the installer's target prerequisites never ask for a Rust toolchain on 'bootc' and never run dnf on an image-mode host.
# AI-related: installation/mios-install.sh, tests/test-install-fhs.py
"""resolve_target_prereqs regression tests, run under bash against stub rpm/dnf."""

from __future__ import annotations
import os
import re
import subprocess
import sys
import tempfile

_HERE = os.path.dirname(os.path.abspath(__file__))
_ROOT = os.path.normpath(os.path.join(_HERE, ".."))
_INSTALLER = os.path.join(_ROOT, "installation", "mios-install.sh")


def _function(source, name):
    match = re.search(r"^" + name + r"\(\) \{.*?^}", source, re.M | re.S)
    assert match, name
    return match.group(0) + "\n"


_STUBS = {
    # Reports a package as installed unless it is named in RPM_MISSING.
    "rpm": '#!/bin/bash\nfor p in $RPM_MISSING; do [[ "$p" == "${@: -1}" ]] && exit 1; done\nexit 0\n',
    "dnf": '#!/bin/bash\nprintf "%s\\n" "$*" >> "$DNF_LOG"\nexit 0\n',
    "id": "#!/bin/bash\necho 0\n",
    "sudo": '#!/bin/bash\nexec "$@"\n',
}


def _run(target, *, marker, rpm_missing=""):
    """Run resolve_target_prereqs with PATH holding only the stubs (no cargo/rustup)."""
    body = _function(open(_INSTALLER, encoding="utf-8").read(), "resolve_target_prereqs")
    harness = (
        'log_info() { printf "%s\\n" "$*"; }\n'
        'log_err() { printf "%s\\n" "$*" >&2; }\n'
        'die() { log_err "$*"; exit 1; }\n' + body + 'resolve_target_prereqs "$1"\n'
    )
    with tempfile.TemporaryDirectory() as tmp:
        stubs = os.path.join(tmp, "bin")
        os.mkdir(stubs)
        for name, text in _STUBS.items():
            path = os.path.join(stubs, name)
            with open(path, "w", encoding="utf-8") as fh:
                fh.write(text)
            os.chmod(path, 0o755)
        marker_path = os.path.join(tmp, "ostree-booted")
        if marker:
            open(marker_path, "w").close()
        dnf_log = os.path.join(tmp, "dnf.log")
        env = {
            "PATH": stubs,
            "RPM_MISSING": rpm_missing,
            "DNF_LOG": dnf_log,
            "MIOS_OSTREE_BOOTED_MARKER": marker_path,
        }
        proc = subprocess.run(
            ["/bin/bash", "-c", harness, "harness", target],
            capture_output=True,
            text=True,
            env=env,
            timeout=30,
        )
        dnf_calls = open(dnf_log, encoding="utf-8").read() if os.path.exists(dnf_log) else ""
    return proc, dnf_calls


def test_bootc_target_needs_no_rust_toolchain():
    proc, dnf_calls = _run("bootc", marker=True)
    assert "cargo" not in proc.stdout + proc.stderr, (
        "target bootc demanded a Rust toolchain (bootc arm in the cargo condition): "
        + proc.stdout
        + proc.stderr
    )
    assert not dnf_calls, "dnf invoked on image-mode host: " + dnf_calls
    assert proc.returncode == 0, proc.stdout + proc.stderr


def test_image_mode_host_names_missing_packages_instead_of_dnf():
    proc, dnf_calls = _run("bootc", marker=True, rpm_missing="git")
    assert not dnf_calls, "dnf invoked on image-mode host: " + dnf_calls
    assert proc.returncode != 0, "image-mode host with git missing did not stop"
    assert "image-mode host lacks git" in proc.stderr, proc.stderr
    assert "layer them into the image" in proc.stderr, proc.stderr


def test_package_mode_host_still_installs_with_dnf():
    proc, dnf_calls = _run("fedora", marker=False, rpm_missing="git")
    assert proc.returncode == 0, proc.stdout + proc.stderr
    assert dnf_calls.startswith("install -y git"), "package-mode fedora did not call dnf: " + repr(
        dnf_calls
    )
    assert "cargo rust" in dnf_calls, (
        "fedora target no longer resolves its Rust toolchain: " + dnf_calls
    )


def main():
    tests = [v for k, v in sorted(globals().items()) if k.startswith("test_") and callable(v)]
    failed = 0
    for test in tests:
        try:
            test()
            print("PASS", test.__name__)
        except AssertionError as exc:
            failed += 1
            print("FAIL", test.__name__ + ":", exc)
    print(f"{len(tests) - failed}/{len(tests)} passed")
    return 1 if failed else 0


if __name__ == "__main__":
    sys.exit(main())
