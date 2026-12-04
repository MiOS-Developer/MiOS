#!/usr/bin/env python3
# AI-hint: An image, an overlay on an existing Fedora, a package installation and Windows must make the same files for the shared login database.
# AI-related: usr/libexec/mios/db/mios-login-db.py, usr/share/mios/mios.toml [shared_login], automation/install-fhs.sh, installation/mios-common.sh, Containerfile
import os
import pathlib
import shutil
import subprocess
import sys
import tempfile

ROOT = pathlib.Path(__file__).resolve().parent.parent
NEEDS = ["usr/share/mios/mios.toml", "usr/lib/mios/mios_toml.py", "usr/libexec/mios/db/mios-login-db.py", "usr/lib/mios/agent-pipe/mios_pipe/shared_login.py"]
failed = []


def check(name, ok, detail=""):
    print(f"[{'PASS' if ok else 'FAIL'}] {name}" + (f" -- {detail}" if not ok else ""))
    failed.extend([] if ok else [name])


def made(root, **env):
    """The files this installation makes."""
    out = pathlib.Path(tempfile.mkdtemp())
    env = {"PATH": os.environ["PATH"], "HOME": str(out), "MIOS_TOML": str(root / NEEDS[0]), "MIOS_HOST_TOML": "/none", **env}
    done = subprocess.run([sys.executable, root / NEEDS[2], "files", out], capture_output=True, text=True, env=env)
    return {f.name: f.read_bytes() for f in sorted(out.iterdir()) if f.is_file()} or done.stderr


def main():
    tmp = pathlib.Path(tempfile.mkdtemp())
    tracked = subprocess.run(["git", "-C", ROOT, "ls-files", *NEEDS], capture_output=True, text=True).stdout.split()
    check("every file it needs is in the repository, which is all an overlay gets", set(tracked) == set(NEEDS), tracked)

    # How each kind of installation brings these files onto a machine.
    def copy(kind, change=lambda data: data):
        for name in NEEDS:
            to = tmp / kind / name
            to.parent.mkdir(parents=True, exist_ok=True)
            to.write_bytes(change((ROOT / name).read_bytes()))
        return tmp / kind
    kinds = {
        "image": made(copy("image"), container="oci"),
        "overlay": made(copy("overlay")),
        "package": made(copy("package"), MIOS_LIVE_APPLY="1"),
        "Windows": made(copy("windows", lambda data: data.replace(b"\r\n", b"\n").replace(b"\n", b"\r\n")), WSL_DISTRO_NAME="MiOS"),
    }
    check("the files are made", isinstance(kinds["image"], dict) and set(kinds["image"]) == {"tables.sql", "pg_hba.conf", "postgresql.conf"}, kinds["image"])
    for kind, result in kinds.items():
        check(f"{kind}: the same files, byte for byte", result == kinds["image"], result)
    for script, text in (("automation/install-fhs.sh", "for d in usr etc var srv; do"), ("installation/mios-install.sh", "mios_root_merge / "),
                         ("Containerfile", "automation/01-system-files-overlay.sh")):
        check(f"{script} still brings all of usr/", text in (ROOT / script).read_text(), text)

    (tmp / "overlay" / NEEDS[0]).write_text((ROOT / NEEDS[0]).read_text().replace("certificate_days = 365", "certificate_days = 365\nextra = 1")
                                            .replace('"hostssl  login  +portal   all  cert"', '"hostssl  login  +portal   all  scram-sha-256"'))
    check("negative control: another mios.toml makes other files", made(tmp / "overlay") != kinds["image"])
    shutil.rmtree(tmp)
    print(f"{len(failed)} failed")
    return bool(failed)


if __name__ == "__main__":
    sys.exit(main())
