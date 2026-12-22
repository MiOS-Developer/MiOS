#!/usr/bin/env python3
# AI-hint: Gives the uid-1000 login of a Fedora installation the MiOS login name ([identity].username) during the conversion; home, password, groups and files stay.
# AI-related: /usr/share/mios/mios.toml, usr/lib/sysusers.d/50-mios.conf, automation/11-user.sh, installation/mios-install.sh
# AI-functions: read_table, write_table, claim_login, main
"""uid_enforce.py <login> [--root DIR]

Every MiOS machine has the same two accounts: the person's login with uid 1000, and the system
account "mios". A machine installed as plain Fedora already has a uid-1000 login under another
name. `usermod -l` refuses to rename the account the installer was started from, so the account
files are edited here. A machine without a uid-1000 login gets it from automation/11-user.sh.
"""
import fcntl
import os
import re
import shutil
import sys

# The fields that hold account names, and whether the first field is one.
TABLES = {"passwd": (), "shadow": (), "group": (3,), "gshadow": (2, 3), "subuid": (), "subgid": ()}
# Files named after the login.
STATE = ("var/lib/systemd/linger", "var/lib/AccountsService/users", "var/lib/AccountsService/icons", "var/spool/cron", "var/spool/mail")


def read_table(path: str) -> list[list[str]]:
    with open(path, encoding="utf-8") as handle:
        return [line.split(":") for line in handle.read().splitlines()]


def write_table(path: str, rows: list[list[str]]) -> None:
    """Replace the file whole, with the owner, mode and SELinux label it had."""
    temporary = path + ".mios-new"
    old = os.stat(path)
    with open(os.open(temporary, os.O_WRONLY | os.O_CREAT | os.O_TRUNC | os.O_NOFOLLOW, 0o600), "w", encoding="utf-8") as handle:
        handle.write("".join(":".join(row) + "\n" for row in rows))
        handle.flush()
        os.fsync(handle.fileno())
    os.chown(temporary, old.st_uid, old.st_gid)
    shutil.copystat(path, temporary)
    os.replace(temporary, path)


def claim_login(new: str, root: str = "/") -> str:
    """The name uid 1000 had ("" when the machine has none). ValueError: nothing was changed."""
    if not re.fullmatch(r"[a-z_][a-z0-9_-]{0,31}", new) or new in ("root", "mios", "core"):
        raise ValueError(f"{new!r} cannot be the MiOS login: it is not a login name or belongs to the system")
    etc = os.path.join(root, "etc")
    accounts = read_table(os.path.join(etc, "passwd"))
    login = next((row for row in accounts if row[2:3] == ["1000"]), None)
    if login is None or login[0] == new:
        return login[0] if login else ""
    old, home = login[0], login[5]
    taken = next((row for row in accounts if row[0] == new), None)
    if taken:
        raise ValueError(f"uid 1000 is {old!r} and {new!r} already exists with uid {taken[2]}: remove or rename one of them")

    groups = [row[0] for row in read_table(os.path.join(etc, "group"))]
    for name, members in TABLES.items():
        path = os.path.join(etc, name)
        if not os.path.exists(path):
            continue
        rows = read_table(path)
        for row in rows:
            if row[0] == old and not (name in ("group", "gshadow") and new in groups):
                row[0] = new
            for field in members:
                if len(row) > field:
                    row[field] = ",".join(new if member == old else member for member in row[field].split(","))
        write_table(path, rows)
    for directory in STATE:
        source, target = (os.path.join(root, directory, name) for name in (old, new))
        if os.path.exists(source) and not os.path.exists(target):
            os.rename(source, target)
    # Files keep the old home path in them; the new name finds the same directory.
    link = os.path.join(root, os.path.dirname(home).lstrip("/"), new)
    if os.path.isdir(os.path.dirname(link)) and not os.path.lexists(link):
        os.symlink(home, link)
    return old


def main(argv: list[str]) -> int:
    if len(argv) not in (1, 3) or (len(argv) == 3 and argv[1] != "--root"):
        print(__doc__, file=sys.stderr)
        return 2
    root = argv[2] if len(argv) == 3 else "/"
    # The lock useradd, usermod and passwd take (lckpwdf).
    with open(os.path.join(root, "etc", ".pwd.lock"), "w", encoding="utf-8") as lock:
        fcntl.lockf(lock, fcntl.LOCK_EX)
        try:
            old = claim_login(argv[0], root)
        except ValueError as exc:
            print(f"uid_enforce: {exc}", file=sys.stderr)
            return 1
    if old and old != argv[0]:
        print(f"The login {old} (uid 1000) is now {argv[0]}; its home, files and password are unchanged")
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
