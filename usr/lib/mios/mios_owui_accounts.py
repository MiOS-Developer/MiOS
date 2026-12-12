# AI-hint: Open WebUI's accounts are the MiOS accounts: who they are (the people in PostgreSQL and the owner), their address and role in Open WebUI, the plan that makes Open WebUI follow them, and Open WebUI's own API to carry it out.
# AI-related: usr/libexec/mios/mios-owui-accounts, usr/libexec/mios/mios-owui-signin, usr/lib/mios/mios_access.py, usr/share/mios/mios.toml, usr/lib/mios/agent-pipe/mios_pipe/access/policy.py, usr/lib/mios/test_mios_owui_accounts.py
# AI-functions: settings, email_for, role_for, people, plan, OpenWebUI, backup, write_people_map, read_people_map, read_header_name
"""Open WebUI's accounts are the MiOS accounts.

A person of MiOS is an enabled row of the `account` table in PostgreSQL (mios_access's signed copy while PostgreSQL
does not answer); the owner ([identity].username, UID 1000) always is one. In Open WebUI each person is
<name>@[owui.accounts].email_domain, an administrator only when MiOS says so (the owner, or account.is_admin), else
[owui.accounts].role. An account of Open WebUI that is no MiOS account gets [owui.accounts].others_role and keeps its
chats. The owner's account from before, [identity].email, becomes the owner's: same account, same chats.

People sign in through MiOS (mios-owui-signin), which sends Open WebUI its trusted header. The header's name is a secret
of this machine ([owui.accounts].signin_secret), so no client can set it, and nobody has a password of Open WebUI.
"""
from __future__ import annotations

import datetime
import json
import os
import secrets
import sqlite3
import subprocess
import sys
import urllib.error
import urllib.request

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import mios_access  # noqa: E402
import mios_toml  # noqa: E402

OWNER_UID = mios_access.OWNER_UID
SQL = ("SELECT coalesce(jsonb_agg(jsonb_build_object('name', name, 'uid', uid, 'is_admin', is_admin) ORDER BY name), "
       "'[]') FROM account WHERE kind = 'user' AND enabled AND name NOT LIKE 'mios-cli-%'")
# Rows named mios-cli-<id> are the memory of a chat of the `mios` command (usr/bin/mios), not a person: like
# mios-login-account, Open WebUI gets no account for them, from PostgreSQL or from the signed copy.
CHAT_PREFIX = "mios-cli-"
ROLES = ("admin", "user", "pending")


def settings(data: dict | None = None) -> dict:
    """[owui.accounts] with what it needs from [identity], [network] and [ports]. Root decides who is an administrator,
    so only the vendor and host tiers count (mios_toml.load_host), never a person's own."""
    data = mios_toml.load_host() if data is None else data
    cfg = dict(mios_toml.section(data, "owui.accounts"))
    ident = mios_toml.section(data, "identity")
    cfg["owner"] = str(ident.get("username") or "").strip().lower()
    cfg["legacy_owner_email"] = str(ident.get("email") or "").strip().lower()
    cfg["url"] = f"http://{data['network']['loopback']}:{data['ports']['open_webui_app']}"
    cfg["listen"] = mios_toml.expand_refs(data, cfg.get("listen") or data["network"]["loopback"])
    # This machine's own names: only a browser that asked one of them may be signed in by the kernel's answer.
    cfg["local_hosts"] = [str(h).lower() for h in mios_toml.section(data, "security").get("allowlist_hosts") or ()]
    for key in ("role", "others_role", "default_role"):
        if cfg.get(key) not in ROLES:
            raise ValueError(f"[owui.accounts].{key} must be one of {', '.join(ROLES)}")
    if cfg["role"] == "admin" or cfg["default_role"] == "admin":
        raise ValueError("[owui.accounts]: only MiOS makes an administrator (the owner, or account.is_admin)")
    return cfg


def email_for(name: str, cfg: dict) -> str:
    return f"{name.strip().lower()}@{cfg['email_domain']}"


def role_for(person: dict, cfg: dict) -> str:
    owner = person.get("uid") == OWNER_UID or person["name"] == cfg["owner"]
    return "admin" if owner or person.get("is_admin") is True else cfg["role"]


def people(cfg: dict, query=None, signed_copy=None) -> tuple[list[dict], bool]:
    """([{name, uid, is_admin}], complete). complete is False when neither PostgreSQL nor the signed copy answered:
    then only the owner is known, and nobody else may lose anything."""
    query = query or _query
    signed_copy = signed_copy or mios_access.load
    rows = query()
    if rows is None:
        rows = signed_copy()
    complete = rows is not None
    out, seen = [], set()
    for row in rows or []:
        name = str(row.get("name") or "")
        if (not mios_access._NAME.fullmatch(name) or row.get("enabled") is False or name in seen
                or name.startswith(CHAT_PREFIX)):
            continue
        seen.add(name)
        uid = row.get("uid")
        out.append({"name": name, "uid": uid if isinstance(uid, int) else 0, "is_admin": row.get("is_admin") is True})
    if cfg["owner"] and cfg["owner"] not in seen:
        out.append({"name": cfg["owner"], "uid": OWNER_UID, "is_admin": True})
    return out, complete


def _query():
    """The people from PostgreSQL, or None while it does not answer or does not know the owner yet."""
    try:
        done = subprocess.run([mios_access.PG_QUERY, SQL], capture_output=True, text=True, timeout=15)
        rows = json.loads(done.stdout) if done.returncode == 0 else None
    except (OSError, ValueError, subprocess.TimeoutExpired):
        return None
    if not isinstance(rows, list) or not any(isinstance(r, dict) and r.get("uid") == OWNER_UID for r in rows):
        return None
    return rows


def plan(persons: list[dict], users: list[dict], cfg: dict, complete: bool = True) -> tuple[list[tuple], list[str]]:
    """(steps, notes) that make Open WebUI's accounts follow the people of MiOS.

    A step is ("rename", user, email, name), ("create", email, name, role) or ("role", user, role). Nothing is ever
    deleted: an account that is no MiOS account only gets others_role and keeps its chats."""
    steps, notes = [], []
    by_email = {str(u.get("email") or "").strip().lower(): u for u in users}
    owner_email = email_for(cfg["owner"], cfg)
    legacy = cfg["legacy_owner_email"] if cfg["legacy_owner_email"] != owner_email else ""
    if legacy in by_email:
        if owner_email in by_email:
            notes.append(f"Open WebUI has two accounts of the owner, {legacy} and {owner_email}; the chats of {legacy} "
                         "stay with it. Nothing is changed there: move them by hand, then remove one of the two.")
        else:
            user = by_email.pop(legacy)
            steps.append(("rename", user, owner_email, cfg["owner"]))
            by_email[owner_email] = {**user, "email": owner_email, "name": cfg["owner"]}
    wanted = {}
    for person in persons:
        wanted[email_for(person["name"], cfg)] = (person["name"], role_for(person, cfg))
    for email, (name, role) in sorted(wanted.items()):
        user = by_email.get(email)
        if user is None:
            steps.append(("create", email, name, role))
        elif user.get("role") != role:
            steps.append(("role", user, role))
    if not complete:
        notes.append("PostgreSQL does not answer and there is no signed copy of its people: only the owner is known, "
                     "so no other account of Open WebUI is changed")
        return steps, notes
    for email, user in sorted(by_email.items()):
        if email in wanted or email == legacy or user.get("role") == cfg["others_role"]:
            continue
        steps.append(("role", user, cfg["others_role"]))
    return steps, notes


def describe(step: tuple) -> str:
    kind = step[0]
    if kind == "rename":
        return f"make {step[1].get('email')} the owner's account {step[2]} (its chats stay with it)"
    if kind == "create":
        return f"create {step[1]} ({step[3]})"
    return f"give {step[1].get('email')} the role {step[2]}"


class Refused(Exception):
    """Open WebUI refused or did not answer."""


class NotAnswering(Refused):
    """Open WebUI did not answer at all (not started yet, or restarting): a pass waits for the next one."""


class OpenWebUI:
    """Open WebUI's own API on this machine, signed in through the trusted header like a person."""

    def __init__(self, url: str, header: str, timeout: float = 15.0):
        self.url, self.header, self.timeout, self.token, self.session = url.rstrip("/"), header, timeout, "", {}
        self.open = urllib.request.build_opener(urllib.request.ProxyHandler({})).open

    def call(self, method: str, path: str, body=None, headers=None):
        data = None if body is None else json.dumps(body).encode()
        request = urllib.request.Request(self.url + path, data=data, method=method,
                                         headers={"Content-Type": "application/json", "Accept": "application/json",
                                                  **({"Authorization": f"Bearer {self.token}"} if self.token else {}),
                                                  **(headers or {})})
        try:
            with self.open(request, timeout=self.timeout) as answer:
                text = answer.read().decode("utf-8", "replace")
                return answer.status, (json.loads(text) if text.strip() else None)
        except urllib.error.HTTPError as refused:
            try:
                detail = json.loads(refused.read().decode("utf-8", "replace")).get("detail")
            except (ValueError, AttributeError):
                detail = ""
            return refused.code, {"detail": detail}
        except (OSError, ValueError) as exc:
            raise NotAnswering(f"Open WebUI does not answer at {self.url}: {type(exc).__name__}") from None

    def ready(self) -> None:
        """Open WebUI must take the trusted header, and must not let anyone sign up: a sign-in through the header for an
        address it does not know would then make a new account."""
        status, body = self.call("GET", "/api/config")
        features = (body or {}).get("features") if status == 200 and isinstance(body, dict) else None
        if not isinstance(features, dict):
            raise Refused("Open WebUI did not show its settings (/api/config)")
        if features.get("auth_trusted_header") is not True:
            raise Refused("Open WebUI does not take the MiOS sign-in yet (WEBUI_AUTH_TRUSTED_EMAIL_HEADER is not set)")
        if features.get("enable_signup") is True:
            raise Refused("Open WebUI lets anyone sign up: switch that off in its admin settings first, else a sign-in "
                          "through MiOS could make accounts")

    def sign_in(self, *emails: str, admins: set) -> str:
        """Signs in as the first of these that Open WebUI already has as an administrator (`admins`, from its database:
        admins_in); returns its address. Open WebUI makes an account for any name that signs in through the trusted
        header, with its default role, so a name it does not have yet is never tried: that would make the account."""
        for email in emails:
            if not email or email.lower() not in admins:
                continue
            status, body = self.call("POST", "/api/v1/auths/signin", {"email": "", "password": ""}, {self.header: email})
            if status == 200 and isinstance(body, dict) and body.get("token") and body.get("role") == "admin":
                self.token, self.session = body["token"], body
                return email
        raise Refused("Open WebUI signs in none of " + ", ".join(e for e in emails if e)
                      + " as an administrator through MiOS (is its trusted header set?)")

    def users(self) -> list[dict]:
        for path in ("/api/v1/users/all", "/api/v1/users/?skip=0&limit=100000"):
            status, body = self.call("GET", path)
            if status == 200:
                found = body.get("users") if isinstance(body, dict) else body
                if isinstance(found, list):
                    return [u for u in found if isinstance(u, dict) and u.get("id")]
        raise Refused("Open WebUI did not list its accounts")

    def apply(self, step: tuple) -> None:
        kind = step[0]
        if kind == "create":
            _kind, email, name, role = step
            status, body = self.call("POST", "/api/v1/auths/add", {
                "name": name, "email": email, "role": role, "profile_image_url": "/user.png",
                # Nobody signs in with it: Open WebUI only asks for one.
                "password": secrets.token_urlsafe(32)})
        else:
            user = step[1]
            form = {"role": user.get("role"), "name": user.get("name") or "", "email": user.get("email"),
                    "profile_image_url": user.get("profile_image_url") or "/user.png"}
            if kind == "rename":
                form.update(email=step[2], name=step[3], role="admin")
            else:
                form["role"] = step[2]
            status, body = self.call("POST", f"/api/v1/users/{user['id']}/update", form)
        if status != 200:
            raise Refused(f"Open WebUI refused to {describe(step)}: {status} {(body or {}).get('detail') or ''}".strip())

    def keep_defaults(self, default_role: str) -> list[str]:
        """Open WebUI keeps ENABLE_SIGNUP and DEFAULT_USER_ROLE in its own database once they were saved, and then no
        longer reads them from its environment. Sets them back to what MiOS says, with Open WebUI's own form."""
        status, form = self.call("GET", "/api/v1/auths/admin/config")
        if status != 200 or not isinstance(form, dict):
            return ["Open WebUI did not show its sign-up settings"]
        wrong = {k: v for k, v in (("ENABLE_SIGNUP", False), ("DEFAULT_USER_ROLE", default_role)) if form.get(k) != v}
        if not wrong:
            return []
        status, _body = self.call("POST", "/api/v1/auths/admin/config", {**form, **wrong})
        if status != 200:
            return [f"Open WebUI refused to set {', '.join(wrong)}"]
        return ["set " + ", ".join(f"{k} = {v}" for k, v in wrong.items())]


def admins_in(database: str) -> set:
    """The addresses of Open WebUI's administrators, read from its database without changing it. Refused when it cannot
    be read: nobody is signed in by guess."""
    try:
        db = sqlite3.connect(f"file:{database}?mode=ro", uri=True, timeout=30)
        try:
            return {str(e).strip().lower() for (e,) in db.execute("SELECT email FROM user WHERE role = 'admin'") if e}
        finally:
            db.close()
    except sqlite3.Error as wrong:
        raise Refused(f"Open WebUI's database {database} cannot be read ({wrong}): nobody is signed in") from wrong


def admin_session(password_sign_in):
    """(Open WebUI's address, a session of its administrator) for MiOS's own programs that configure Open WebUI
    (install-tools, apply-system-prompt, ...; they run as root). While Open WebUI takes the MiOS sign-in, a password
    signs nobody in: they sign in as the owner through the trusted header, straight at Open WebUI on loopback. Without
    it, password_sign_in() -> (address, session) as before."""
    try:
        cfg = settings()
    except Exception:  # noqa: BLE001 -- no settings of the MiOS sign-in here: Open WebUI takes the password
        return password_sign_in()
    # Open WebUI takes the header whenever this machine has it (its Quadlet reads the file), [owui.accounts].enabled or
    # not; until Open WebUI runs with it (the update restarts it later), the password still signs in.
    header = read_header_name(cfg["signin_secret"])
    if not header:
        return password_sign_in()
    client = OpenWebUI(cfg["url"], header)
    try:
        status, body = client.call("GET", "/api/config")
    except Refused:
        return password_sign_in()
    features = (body or {}).get("features") if status == 200 and isinstance(body, dict) else None
    if not isinstance(features, dict) or features.get("auth_trusted_header") is not True:
        return password_sign_in()
    client.ready()
    client.sign_in(email_for(cfg["owner"], cfg), cfg["legacy_owner_email"], admins=admins_in(cfg["database"]))
    return cfg["url"], client.session


def backup(database: str, folder: str, keep: int) -> str:
    """A consistent copy of Open WebUI's database (SQLite's own backup, safe while Open WebUI writes), private to root.
    Returns its path; the newest `keep` copies are kept."""
    os.makedirs(folder, mode=0o700, exist_ok=True)
    os.chmod(folder, 0o700)
    stamp = datetime.datetime.now(datetime.timezone.utc).strftime("%Y%m%dT%H%M%S%fZ")
    target = os.path.join(folder, f"webui.db.{stamp}")
    source = sqlite3.connect(f"file:{database}?mode=ro", uri=True, timeout=30)
    fd = os.open(target, os.O_WRONLY | os.O_CREAT | os.O_EXCL | getattr(os, "O_NOFOLLOW", 0), 0o600)
    os.close(fd)
    try:
        copy = sqlite3.connect(target)
        with copy:
            source.backup(copy)
        copy.close()
    finally:
        source.close()
    old = sorted(n for n in os.listdir(folder) if n.startswith("webui.db."))
    for name in old[:-keep] if keep > 0 else ():
        os.unlink(os.path.join(folder, name))
    return target


def write_people_map(path: str, persons: list[dict], cfg: dict) -> None:
    """{uid: address} for mios-owui-signin: whom the kernel's answer about a caller on this machine names."""
    mapping = {str(p["uid"]): email_for(p["name"], cfg) for p in persons if p["uid"] >= OWNER_UID}
    os.makedirs(os.path.dirname(path), mode=0o755, exist_ok=True)
    mios_toml.write_atomic(path, json.dumps(mapping, indent=1, sort_keys=True) + "\n", mode=0o644)


def read_people_map(path: str) -> dict:
    try:
        with open(path, encoding="utf-8") as f:
            found = json.load(f)
        return {int(k): str(v) for k, v in found.items()} if isinstance(found, dict) else {}
    except (OSError, ValueError, TypeError):
        return {}


def read_header_name(path: str) -> str:
    """The secret header's name, from its KEY=value file; "" when there is none."""
    try:
        with open(path, encoding="utf-8") as f:
            for line in f:
                key, _, value = line.strip().partition("=")
                if key == "WEBUI_AUTH_TRUSTED_EMAIL_HEADER" and value.strip():
                    return value.strip()
    except OSError:
        pass
    return ""
