# AI-hint: The people in PostgreSQL and what each of them may reach. mios-account-sync reads them and keeps a signed copy for the Tailscale rules, image builds and while PostgreSQL is down.
# AI-related: usr/libexec/mios/mios-account-sync, usr/libexec/mios/mios-tailscale-sync, usr/libexec/mios/mios-ai-firstboot, account (pgvector table)
# AI-functions: _meta, _shared_links, _shared_rows, from_database, save, load, people, image_list
"""The people in PostgreSQL and what each of them may reach. Nobody else has access.

A person is an enabled row of the `account` table with a password, a service or a Tailscale login, or one that
mios-people made from a [users.<name>] entry of mios.toml (meta.source "mios.toml"; a person without a password yet):
  os_targets  'both' or 'linux' gives a Linux login, 'none' gives none
  groups      extra Linux groups, only the ones [accounts].groups allows
  meta        {"services": ["open-webui"], "tailscale": "anna@example.com"}: the names under
              [tailscale.services] this person may reach, and the login they have on the tailnet

`mios_access.py image` prints the list for an image that is being built."""
from __future__ import annotations

import json
import os
import re
import subprocess
import sys

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import mios_toml  # noqa: E402

OWNER_UID = 1000  # the owner's login on every machine; smaller numbers are system accounts
DECLARED = "mios.toml"  # meta.source of a row mios-people made (mios_people.SOURCE)
FOLDER = "/var/lib/mios/access"
IMAGE_LIST = "/usr/share/mios/access/people.json"
PG_QUERY = os.environ.get("MIOS_PG_QUERY_BIN", "/usr/libexec/mios/mios-pg-query")
SQL = ("SELECT coalesce(jsonb_agg(to_jsonb(a) - 'id' - 'created_at' ORDER BY a.name), '[]') "
       "FROM account a WHERE a.kind = 'user' AND a.enabled")
_NAME = re.compile(r"[a-z_][a-z0-9_-]{0,30}")
_PASSWORD = re.compile(r"\$[0-9a-z]+\$[A-Za-z0-9./$=,+-]+")  # a hash; a line break would change other logins too
_TAILSCALE = re.compile(r"[^\s@\"]+@[A-Za-z0-9.-]+")


def _meta(row: dict) -> dict:
    """The column takes any JSON, and one wrong row must not stop everyone else's."""
    return row["meta"] if isinstance(row.get("meta"), dict) else {}


def _shared_links(folder: str | None = None) -> list[str]:
    """Connection texts of the shared login database [shared_login], this machine's own copy first, or [] when the
    machines share none or this program cannot read the machine's key (only root can)."""
    import mios_db_login
    folder = folder or mios_db_login.SHARED
    try:
        view = mios_toml.derive_ports(mios_toml.base_view())
    except Exception:  # noqa: BLE001 -- a broken layer must not take anyone's access away
        return []
    links = mios_db_login.shared(view, folder)
    if not links or not os.access(os.path.join(folder, "key"), os.R_OK):
        return []
    me = (view.get("shared_login") or {}).get("machine")
    order = sorted(links, key=lambda name: name != me)       # sorted() is stable: the others keep their order
    return [f"{links[name]} sslkey={folder}/key connect_timeout=3" for name in order]


def _shared_rows(links: list[str]) -> list | None:
    """The account rows of the first server of the shared login database that answers. A copy answers as well as the
    one in charge: it reads, it does not save. None when none answers."""
    try:
        import psycopg2
    except ImportError:
        return None
    for link in links:
        try:
            conn = psycopg2.connect(link)
        except psycopg2.Error:
            continue
        try:
            with conn.cursor() as cur:
                cur.execute(SQL)
                rows = cur.fetchone()[0]
            return json.loads(rows) if isinstance(rows, str) else rows
        except psycopg2.Error:
            continue
        finally:
            conn.close()
    return None


def from_database() -> list[dict] | None:
    """The rows of the people, or None while PostgreSQL does not answer or does not know the owner
    yet: a database that is being set up must not take anyone's access away.

    When the machines share a login database [shared_login], the people live there: every machine reads them from its
    own copy (then the other machines'), so a copy machine knows everyone its local pgvector never saw."""
    links = _shared_links()
    if links:
        rows = _shared_rows(links)
        if rows is None:
            return None
    else:
        try:
            done = subprocess.run([PG_QUERY, SQL], capture_output=True, text=True, timeout=15)
            rows = json.loads(done.stdout) if done.returncode == 0 else []
        except (OSError, ValueError, subprocess.TimeoutExpired):
            return None
    if not any(row.get("uid") == OWNER_UID for row in rows):
        return None
    return [row for row in rows if row.get("password_hash") or _meta(row).get("services") or _meta(row).get("tailscale")
            or _meta(row).get("source") == DECLARED]


def _ssh_keygen(*args: str, text: str) -> str:
    return subprocess.run(["ssh-keygen", "-Y", *args, "-n", "mios-access"], input=text, capture_output=True,
                          text=True, check=True, timeout=15).stdout


def load() -> list[dict] | None:
    """The rows of the signed copy, or None when there is none or its signature does not fit."""
    path = os.path.join(FOLDER, "people.json")
    try:
        with open(path, encoding="utf-8") as f:
            text = f.read()
        _ssh_keygen("verify", "-f", os.path.join(FOLDER, "signers"), "-I", "mios", "-s", path + ".sig", text=text)
        return json.loads(text)
    except (OSError, ValueError, subprocess.SubprocessError):
        return None


def save(rows: list[dict]) -> None:
    """Keeps a signed copy of the rows, without the passwords."""
    rows = [{k: v for k, v in row.items() if k != "password_hash"} for row in rows]
    if load() == rows:
        return
    os.makedirs(FOLDER, exist_ok=True)
    path, key = os.path.join(FOLDER, "people.json"), os.path.join(FOLDER, "key")
    if not os.path.exists(key):
        subprocess.run(["ssh-keygen", "-q", "-t", "ed25519", "-N", "", "-C", "", "-f", key], check=True, timeout=15)
    with open(key + ".pub", encoding="utf-8") as f:
        mios_toml.write_atomic(os.path.join(FOLDER, "signers"), "mios " + f.read(), mode=0o644)
    text = json.dumps(rows, indent=1, sort_keys=True) + "\n"
    mios_toml.write_atomic(path + ".sig", _ssh_keygen("sign", "-f", key, text=text), mode=0o644)
    mios_toml.write_atomic(path, text, mode=0o644)


def people(rows: list[dict]) -> list[dict]:
    """What the rows say, reduced to values that cannot do anything else."""
    out = []
    for row in rows:
        meta, uid = _meta(row), row.get("uid")
        services = meta.get("services")
        groups = [g.strip() for g in (row.get("groups") or "").split(",")] + ["wheel"] * bool(row.get("is_admin"))
        if not _NAME.fullmatch(str(row.get("name"))):
            continue
        out.append({
            "name": row["name"],
            "uid": uid if isinstance(uid, int) else 0,
            "display": re.sub(r"[^\w .'-]", "", row.get("display") or ""),
            "linux": row.get("os_targets") in ("both", "linux"),
            "admin": row.get("is_admin") is True,
            "groups": {g for g in groups if _NAME.fullmatch(g)},
            "services": {str(s) for s in services} if isinstance(services, list) else set(),
            "tailscale": meta["tailscale"] if _TAILSCALE.fullmatch(str(meta.get("tailscale"))) else "",
            "password": row["password_hash"] if _PASSWORD.fullmatch(str(row.get("password_hash"))) else "",
        })
    return out


def image_list() -> str:
    """The list an image carries for the first start of a new machine. An image can be published, so
    it stays out until the owner adds "image" to [accounts].apply."""
    others = [row for row in load() or [] if (row.get("uid") or 0) > OWNER_UID]
    if not others:
        return ""
    if "image" in mios_toml.base_view()["accounts"].get("apply", []):
        return json.dumps(others)
    print("[accounts].apply does not name \"image\": the image would also carry "
          + ", ".join(row["name"] for row in others), file=sys.stderr)
    return ""


if __name__ == "__main__":
    if sys.argv[1:] != ["image"]:
        sys.exit(__doc__)
    sys.stdout.write(image_list())
