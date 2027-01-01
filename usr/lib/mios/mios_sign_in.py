# AI-hint: ADR-0033 D2: the second factor of every MiOS sign-in, built from [security.sign_in]. It checks the settings, renders the PAM substack mios-second-factor and switches the listed services' stacks to it (reversibly), and renders the root-only TOTP files PAM reads from the store the Portal keeps. system-auth, password-auth, sudo and sshd are never touched.
# AI-related: usr/share/mios/mios.toml [security.sign_in], usr/libexec/mios/mios-credential (sign-in), usr/lib/pam.d/mios-second-factor, usr/lib/mios/pam/pam_mios_approve.c, usr/lib/mios/agent-pipe/mios_pipe/approvals.py, src/mios-rs/mios-tests/src/security_accounts/sign_in.rs, usr/share/doc/mios/adr/0033-one-password-second-factor-and-trusted-keys.md
# AI-functions: settings, substack, switch_service, totp_file, render, own_logins, cli, SignInError
"""The second factor of a MiOS sign-in: the FIDO2 key touched here, a code of the owner's authenticator app, or the
owner's yes on another MiOS screen. Always after the password, which pam_unix checks first (requisite), so no prompt
appears anywhere before the password is right.

One substack, usr/lib/pam.d/mios-second-factor, decides by the calling service (PAM_SERVICE, which an `include` keeps):
  * a service that is not listed gets the password alone, as today;
  * a service whose client has one field (RDP, VNC) reads "password followed by the code" first
    (pam_google_authenticator forward_pass), hands the password part to pam_unix use_first_pass, and otherwise checks the
    whole field as the password before it asks the other screens without a number;
  * every other listed service: password, then the key, then the code (an empty code asks the other screens), then the
    approval with a two-digit number.
mode "dry-run" asks the same and lets in, logging "this sign-in would have been refused"; mode "on" refuses; mode "off"
leaves every service as it was. The service files keep their old line as a comment, so switching back is exact.

The values here that are not in mios.toml are facts, not choices: where PAM looks for things, and which clients have one
field only.
"""

from __future__ import annotations

import base64
import json
import os
import re
import stat

SUBSTACK = "mios-second-factor"
MARK = "# mios-sign-in"                 # a line this file added
WAS = "#mios-sign-in was: "             # a line this file replaced, as it was
AUTHFILE = "/etc/mios/sign-in/u2f_keys"         # root-owned 0644: credential IDs and public keys, no secret (mios-keys enrol)
TOTP_DIR = "/etc/mios/sign-in/totp"             # root 0700, one 0400 file per person, rendered from STORE_DIR
SOCKET = "/run/mios-sign-in/sign-in.sock"       # the Portal's root-only socket (mios-sign-in.socket)
HELPER_SOCKET = "/run/mios-sign-in-person/helper.sock"  # the root helper for services that run as the person
HELPER = "usr/libexec/mios/mios-sign-in-helper"
STORE_DIR = "/var/lib/mios/agent-pipe/second-factor/totp"   # the TOTP secrets: only the Portal's account, until mios-home keeps them
MODULE = "pam_mios_approve.so"
MODULE_DIRS = ("/usr/lib64/security", "/usr/lib/security")
# The module each method needs. Under "on" a missing one would be skipped without a word (the "-" of its line), and the
# code is the only factor the console and the NanoKVM can give.
METHOD_MODULES = {"fido2": "pam_u2f.so", "totp": "pam_google_authenticator.so", "approval": MODULE}
OWNER_UID = 1000                        # the owner's login on every machine, as in mios_pipe/auth.py

MODES = ("off", "dry-run", "on")
METHODS = ("fido2", "totp", "approval")
# The PAM services MiOS knows, and what their clients can do. one_field: the client sends one password field and shows no
# text (so no number and no separate code prompt). as_person: the program runs as the person, not as root, so it can
# reach neither the root-only TOTP file nor the root-only socket: pam_mios_approve.so asks the root helper
# (mios-sign-in-helper) there, which answers only for the caller's own account and only with its right password.
PAM_SERVICES = {
    "login":             {"file": "etc/pam.d/login", "one_field": False, "as_person": False},
    "greetd":            {"file": "etc/pam.d/greetd", "one_field": False, "as_person": False},
    "hyprlock":          {"file": "etc/pam.d/hyprlock", "one_field": False, "as_person": True},
    "cockpit":           {"file": "etc/pam.d/cockpit", "one_field": False, "as_person": False},
    "mios-rdp":          {"file": "usr/lib/pam.d/mios-rdp", "one_field": True, "as_person": False},
    "wayvnc":            {"file": "usr/lib/pam.d/wayvnc", "one_field": True, "as_person": True},
    "mios-remote-login": {"file": "usr/lib/pam.d/mios-remote-login", "one_field": False, "as_person": False},
}
OTHER_SERVICES = ("portal", "guacamole")        # no PAM: the Portal asks itself (approvals.py); Guacamole see notes()
NEVER = ("system-auth", "password-auth", "sudo", "sudo-i", "su", "su-l", "sshd", "runuser", "runuser-l", "crond", "passwd")
# The line of each service's stack that asks for the password today, and what it becomes. hyprlock includes login.
_PASSWORD_LINE = re.compile(r"^(-?auth)\s+(include|substack)\s+(system-auth|password-auth|login)\s*$")


class SignInError(ValueError):
    """[security.sign_in] does not say something MiOS can build. Nothing is rendered then."""


def settings(data: dict) -> dict:
    """[security.sign_in], checked. Raises SignInError naming the key: a sign-in setting MiOS cannot read never falls back
    to a guess."""
    s = ((data.get("security") or {}).get("sign_in"))
    if not isinstance(s, dict):
        raise SignInError("[security.sign_in] is missing")
    out = dict(s)

    def need(key, kind, check=lambda v: True, why=""):
        v = s.get(key)
        if not isinstance(v, kind) or isinstance(v, bool) and kind is int or not check(v):
            raise SignInError(f"[security.sign_in].{key}: {why or 'wrong type'}")
        return v
    need("mode", str, lambda v: v in MODES, f"one of {', '.join(MODES)}")
    services = need("services", list, lambda v: all(isinstance(x, str) for x in v), "a list of service names")
    unknown = [x for x in services if x not in PAM_SERVICES and x not in OTHER_SERVICES]
    if unknown:
        never = [x for x in unknown if x in NEVER]
        raise SignInError(f"[security.sign_in].services: {', '.join(never)} never get a second factor (ADR-0033 D2)" if never
                          else f"[security.sign_in].services: unknown {', '.join(unknown)}")
    methods = need("methods", list, lambda v: v and all(x in METHODS for x in v) and len(set(v)) == len(v),
                   f"a non-empty list of {', '.join(METHODS)}")
    need("ssh_password", bool)
    if s["ssh_password"]:
        raise SignInError("[security.sign_in].ssh_password = true is not built: SSH keeps public keys only (ADR-0033 D2), "
                          "and sshd is never changed by MiOS's sign-in")
    need("approval_timeout_s", int, lambda v: 10 <= v <= 600, "whole seconds from 10 to 600")
    need("approval_max_pending", int, lambda v: 1 <= v <= 20, "from 1 to 20")
    need("approval_without_number", bool)
    need("notify_connections", bool)
    totp = need("totp", dict)
    if totp.get("digits") != 6:
        raise SignInError("[security.sign_in].totp.digits: PAM's code module checks 6 digits only")
    if not isinstance(totp.get("period_s"), int) or isinstance(totp.get("period_s"), bool) or not 15 <= totp["period_s"] <= 120:
        raise SignInError("[security.sign_in].totp.period_s: whole seconds from 15 to 120")
    if not isinstance(totp.get("window"), int) or isinstance(totp.get("window"), bool) or not 0 <= totp["window"] <= 4:
        raise SignInError("[security.sign_in].totp.window: from 0 to 4 periods on each side")
    fido2 = need("fido2", dict)
    if not (isinstance(fido2.get("origin"), str) and re.fullmatch(r"pam://[a-z0-9.-]+", fido2["origin"])):
        raise SignInError("[security.sign_in].fido2.origin: pam://<name>, the same on every machine")
    if not isinstance(fido2.get("user_presence"), bool) or not isinstance(fido2.get("pin"), bool):
        raise SignInError("[security.sign_in].fido2.user_presence and .pin: true or false")
    if s["mode"] == "on":
        if "totp" not in methods:
            raise SignInError("[security.sign_in].mode = \"on\" needs \"totp\" in methods: the console and the NanoKVM "
                              "can type a code, nothing else (ADR-0033 D6.6)")
    out["pam_services"] = [x for x in services if x in PAM_SERVICES]
    out["person_services"] = [x for x in out["pam_services"] if PAM_SERVICES[x]["as_person"]]
    return out


def _u2f(s: dict) -> str:
    f = s["fido2"]
    return (f"pam_u2f.so origin={f['origin']} appid={f['origin']} authfile={AUTHFILE} "
            f"userpresence={int(f['user_presence'])} pinverification={int(f['pin'])} cue")


def _totp(forward: bool) -> str:
    return f"pam_google_authenticator.so {'forward_pass ' if forward else ''}secret={TOTP_DIR}/${{USER}} user=root"


def _person(s: dict) -> list:
    """The arguments that send the person's own services (hyprlock, wayvnc) to the root helper."""
    person = [x for x in s["pam_services"] if PAM_SERVICES[x]["as_person"]]
    return [f"person={':'.join(person)}", f"person_socket={HELPER_SOCKET}"] if person else []


def _person_code(s: dict, forward: bool) -> str:
    """The code of the person's app, for services that run as the person: pam_google_authenticator cannot read the
    root-only file there, so the root helper checks it. For every other service the line does nothing."""
    return f"{MODULE} code {'forward_pass ' if forward else ''}{' '.join(_person(s))}"


def _approve(s: dict, numbers: bool, ask: bool = True) -> str:
    args = [f"socket={SOCKET}", f"timeout={s['approval_timeout_s']}", f"numbers={int(numbers)}", *_person(s)]
    if not ask:
        args.append("ask=0")
    if s["mode"] == "dry-run":
        args.append("dry_run")
    return f"{MODULE} {' '.join(args)}"


def _row(control: str, module: str, optional: bool = False) -> str:
    return f"{'-' if optional else ''}auth".ljust(6) + f" {control:<36} {module}"


def substack(s: dict) -> str:
    """usr/lib/pam.d/mios-second-factor for these settings."""
    mode, methods = s["mode"], s["methods"]
    head = ["#%PAM-1.0",
            "# GENERATED by `mios-credential sign-in render` from mios.toml [security.sign_in] (ADR-0033 D2). Do not edit: re-render.",
            f"# mode = {mode}. Only services that include this substack AND are listed in services get a second factor;",
            "# every other caller gets the password alone, as from system-auth. The first rule is always the password."]
    listed = s["pam_services"] if mode != "off" else []
    multi_rows, one_rows = [], []
    dry = mode == "dry-run"
    # A refusal at the end: "on" refuses; a dry run says so, logs and lets in (the module, or pam_permit when it is missing).
    # PAM counts a missing module as a failure (the "-" only keeps the log quiet), so a dry run ignores one explicitly.
    maybe = "[success=done module_unknown=ignore default=die]" if dry else "[success=done default=die]"
    end = ([_row(maybe, _approve(s, True, ask=False), optional=True),
            _row("[success=done default=die]", "pam_permit.so")] if dry else [_row("requisite", "pam_deny.so")])
    # several factors: the first that succeeds ends the substack
    multi_rows.append(_row("requisite", "pam_unix.so try_first_pass"))
    if "fido2" in methods:
        multi_rows.append(_row("[success=done default=ignore]", _u2f(s), optional=True))
    person = bool(_person(s)) and "totp" in methods
    # The person's own services never reach pam_google_authenticator: it cannot read root's file there, and may still ask.
    skip = _row("[success=1 default=ignore]", f"pam_succeed_if.so quiet service in {':'.join(s['person_services'])}")
    if person:
        multi_rows.append(skip)
    if "totp" in methods:
        multi_rows.append(_row("[success=done default=ignore]", _totp(False), optional=True))
    if person:
        multi_rows.append(_row("[success=done default=ignore]", _person_code(s, False), optional=True))
    if "approval" in methods:
        multi_rows.append(_row(maybe, _approve(s, True), optional=dry))
    multi_rows += end
    # one field: "password123456", or the password alone and then the approval without a number
    asks = "approval" in methods and s["approval_without_number"]
    middle = [_row("requisite", "pam_unix.so try_first_pass"),
              _row(maybe, _approve(s, False, ask=asks), optional=dry)]
    if dry:
        middle.append(_row("[success=done default=die]", "pam_permit.so"))
    if person:
        one_rows.append(skip)
    if "totp" in methods:       # a right code jumps over the middle to the password part
        one_rows.append(_row(f"[success={len(middle) + person} default=ignore]", _totp(True), optional=True))
    if person:
        one_rows.append(_row(f"[success={len(middle)} default=ignore]", _person_code(s, True), optional=True))
    one_rows += middle
    if "totp" in methods:
        one_rows += [_row("requisite", "pam_unix.so use_first_pass"), _row("[success=done default=die]", "pam_permit.so")]
    one = [x for x in listed if PAM_SERVICES[x]["one_field"]]
    many = [x for x in listed if not PAM_SERVICES[x]["one_field"]]
    rows = []
    if not listed:
        rows.append(_row("[success=done default=die]", "pam_unix.so try_first_pass nullok"))
    else:
        rows.append(_row("[success=1 default=ignore]", f"pam_succeed_if.so quiet service in {':'.join(listed)}"))
        rows.append(_row("[success=done default=die]", "pam_unix.so try_first_pass nullok"))
        if one and many:
            rows.append(_row(f"[success={len(multi_rows)} default=ignore]", f"pam_succeed_if.so quiet service in {':'.join(one)}"))
            rows += multi_rows + one_rows
        elif one:
            rows += one_rows
        else:
            rows += multi_rows
    return "\n".join(head + rows) + "\n"


def _restore(text: str) -> str:
    """A service file as it was before any mios-sign-in change."""
    out = []
    for line in text.splitlines():
        if line.startswith(WAS):
            out.append(line[len(WAS):])
        elif not line.rstrip().endswith(MARK):
            out.append(line)
    return "\n".join(out) + ("\n" if text.endswith("\n") else "")


def switch_service(name: str, text: str, s: dict) -> str:
    """The service's PAM file with its password line pointed at the substack when it is listed and mode is not "off";
    else exactly as it was. Raises SignInError when the file has no password line MiOS knows."""
    plain = _restore(text)
    if s["mode"] == "off" or name not in s["pam_services"]:
        return plain
    out, done = [], False
    for line in plain.splitlines():
        m = _PASSWORD_LINE.match(line.strip())
        if m and not done:
            out.append(f"{'auth':<10} {'required':<12} pam_env.so  {MARK}")
            out.append(f"{'auth':<10} {'substack':<12} {SUBSTACK}  {MARK}")
            if m.group(3) == "login":      # hyprlock: login's own second auth rule
                out.append(f"{'auth':<10} {'include':<12} postlogin  {MARK}")
            out.append(WAS + line)
            done = True
        else:
            out.append(line)
    if done and s["notify_connections"] and any(x.split()[:1] in (["session"], ["-session"]) for x in out):
        out.append(f"{'-session':<10} {'optional':<12} {MODULE} notify socket={SOCKET}  {MARK}")
    if not done:
        raise SignInError(f"{name}: its PAM file has no password line MiOS knows (auth include/substack "
                          "system-auth, password-auth or login); nothing was changed")
    return "\n".join(out) + "\n"


def totp_file(secret: str, s: dict) -> str:
    """The file pam_google_authenticator reads (0400 root): the secret and the options of [security.sign_in].totp."""
    if not re.fullmatch(r"[A-Z2-7]{16,128}", secret or ""):
        raise SignInError("a TOTP secret in the store is not base32")
    t = s["totp"]
    return (f"{secret}\n\" TOTP_AUTH\n\" STEP_SIZE {t['period_s']}\n\" WINDOW_SIZE {2 * t['window'] + 1}\n"
            "\" DISALLOW_REUSE\n\" RATE_LIMIT 3 30\n")


# pam_google_authenticator writes its own state into the file after a sign-in: the time steps already used (DISALLOW_REUSE)
# and the recent attempts (RATE_LIMIT). That is not drift, and rendering over it would let a used code open again.
_TOTP_STATE = re.compile(r'^(" (?:DISALLOW_REUSE|RATE_LIMIT \d+ \d+))(?: \d+)*$')


def _totp_same(have: str, want: str) -> bool:
    """Whether a TOTP file says what `want` says, whatever state PAM wrote into it since."""
    def norm(text):
        return [_TOTP_STATE.sub(r"\1", line) for line in text.splitlines()]
    return norm(have) == norm(want)


def new_secret() -> str:
    return base64.b32encode(os.urandom(20)).decode("ascii")


def _store(store_dir: str) -> dict:
    """{person: secret} from the Portal's store. A file that is a link, not a regular file or open to others is skipped."""
    found = {}
    try:
        names = sorted(os.listdir(store_dir))
    except OSError:
        return found
    for name in names:
        if not re.fullmatch(r"[a-z_][a-z0-9_-]{0,30}\.json", name):
            continue
        try:
            fd = os.open(os.path.join(store_dir, name), os.O_RDONLY | os.O_NOFOLLOW)
        except OSError:
            continue
        with os.fdopen(fd, encoding="utf-8") as fh:
            st = os.fstat(fh.fileno())
            if not stat.S_ISREG(st.st_mode) or st.st_mode & 0o077:
                continue
            try:
                secret = json.load(fh).get("secret", "")
            except (ValueError, AttributeError):
                continue
        found[name[:-5]] = secret
    return found


def _write(path: str, text: str, mode: int) -> bool:
    """True when the file changed. Atomic, never through a link."""
    try:
        with open(path, encoding="utf-8") as fh:
            if fh.read() == text and stat.S_IMODE(os.lstat(path).st_mode) == mode:
                return False
    except OSError:
        pass
    os.makedirs(os.path.dirname(path), exist_ok=True)
    tmp = f"{path}.mios-sign-in.tmp"
    fd = os.open(tmp, os.O_WRONLY | os.O_CREAT | os.O_TRUNC | os.O_NOFOLLOW, mode)
    with os.fdopen(fd, "w", encoding="utf-8") as fh:
        os.fchmod(fh.fileno(), mode)
        fh.write(text)
    os.replace(tmp, path)
    return True


def _owner(root: str) -> str:
    """The account name of the owner (uid OWNER_UID) in root's own user database, or ""."""
    try:
        with open(os.path.join(root, "etc/passwd"), encoding="utf-8") as fh:
            for line in fh:
                f = line.rstrip("\n").split(":")
                if len(f) > 2 and f[2] == str(OWNER_UID):
                    return f[0]
    except OSError:
        pass
    if os.path.realpath(root) == "/":
        import pwd
        try:
            return pwd.getpwuid(OWNER_UID).pw_name
        except KeyError:
            return ""
    return ""


def _code_files(s: dict, root: str, store_dir: str) -> dict:
    """{path: (text, mode)} of PAM's root-only code files, one per person of the store."""
    want = {}
    if s["mode"] != "off" and "totp" in s["methods"]:
        for person, secret in _store(store_dir).items():
            want[os.path.join(root, TOTP_DIR.lstrip("/"), person)] = (totp_file(secret, s), 0o400)
    return want


def _sync(want: dict, root: str, check: bool, log) -> int:
    """Write what differs; the number of files that differ (with check=True: would)."""
    drift = 0
    for path, (text, mode) in want.items():
        try:
            with open(path, encoding="utf-8") as fh:
                have = fh.read()
            same = _totp_same(have, text) if mode == 0o400 else have == text
        except OSError:
            same = False
        if same:
            continue
        drift += 1
        shown = os.path.relpath(path, root)
        if check:
            log(f"{shown}: would change")
        else:
            if TOTP_DIR.lstrip("/") in shown:
                os.makedirs(os.path.dirname(path), mode=0o700, exist_ok=True)
            _write(path, text, mode)
            log(f"{shown}: written")       # never the content: a TOTP file holds a secret
    return drift


def render_codes(s: dict, root: str, *, check: bool = False, store_dir: str = "", log=lambda m: None) -> int:
    """Only PAM's code files, from the Portal's store, which `mios-credential apply second_factor` keeps equal to the
    login database's one secret per person. No PAM stack is touched: switching a service is the owner's step (render).
    The number of files that differ."""
    return _sync(_code_files(s, root, store_dir or STORE_DIR), root, check, log)


def render(data: dict, root: str, *, check: bool = False, store_dir: str = STORE_DIR, sources: str = "",
           log=print, host: bool | None = None) -> int:
    """Render the substack, switch the services and render the TOTP files under `root` ("/" on a machine, a folder in a
    build or a test). `sources`: where the package's own service files are read when root has none yet. `host`: render
    for a running machine (default: root is "/"), so nothing under usr/ is written. Returns 0 when everything is as it
    should be (or was made so), 1 on drift with check=True. Nothing is written with check=True."""
    s = settings(data)
    if host is None:
        host = os.path.realpath(root) == "/"
    if s["mode"] == "on":
        for method in s["methods"]:
            need = METHOD_MODULES[method]
            if not any(os.path.exists(os.path.join(root, d.lstrip("/"), need)) for d in MODULE_DIRS):
                raise SignInError(f"mode = \"on\" needs {need} installed for \"{method}\": without it that factor would be "
                                  "skipped without a word, and the console could be left with no way in")
        owner = _owner(root)
        if not owner:
            raise SignInError(f"mode = \"on\": this machine has no account {OWNER_UID}, so MiOS cannot tell whose code "
                              "the console takes; nothing was changed")
        if s["person_services"] and not os.path.exists(os.path.join(root, HELPER)):
            raise SignInError(f"mode = \"on\" with {', '.join(s['person_services'])}: they run as the person and need "
                              f"the root helper /{HELPER}, which is missing; nothing was changed")
        if owner not in _store(store_dir):
            raise SignInError(f"mode = \"on\": {owner} has no code app set up for this machine (Portal page "
                              "/portal/second-factor). Without it the console and the NanoKVM would have no way in when no "
                              "other screen can say yes; nothing was changed")
    # On a machine the substack goes to /etc/pam.d, which PAM reads before /usr/lib/pam.d: an update of the image then
    # never brings back the vendor's mode over the owner's, and a read-only /usr is never written. The image's own
    # stacks under /usr/lib/pam.d keep including the substack; with mode "off" it asks the password alone.
    # Written in this order: the code files, then the substack, then the services that point at it. A write that fails
    # stops there, so no stack ever asks for a code file that is not there yet.
    want = _code_files(s, root, store_dir)
    want[os.path.join(root, "etc/pam.d" if host else "usr/lib/pam.d", SUBSTACK)] = (substack(s), 0o644)
    for name, svc in PAM_SERVICES.items():
        path = os.path.join(root, svc["file"])
        if host and svc["file"].startswith("usr/"):
            path = os.path.join(root, "etc/pam.d", name)
            if not os.path.exists(path):
                continue            # the image's file: it includes the substack, which follows this machine's mode
        try:
            with open(path, encoding="utf-8") as fh:
                text = fh.read()
        except FileNotFoundError:
            src = os.path.join(sources, "etc/pam.d", name) if sources else ""
            if not (src and os.path.exists(src)):
                if name in s["pam_services"] and s["mode"] != "off":
                    log(f"{name}: no PAM file here, nothing to switch")
                continue
            with open(src, encoding="utf-8") as fh:
                text = fh.read()
        want[path] = (switch_service(name, text, s), 0o644)
    drift = _sync(want, root, check, log)
    for name in s["services"]:
        if name == "guacamole" and s["mode"] != "off" and "guacamole" in own_logins(data):
            log("guacamole: its file login has no second factor; from the tailnet it gets one behind the Portal "
                "([tailscale.serve.routes.guacamole].through_portal = true, ADR-0033 D1.4)")
    own = own_logins(data) if s["mode"] != "off" else []
    if own:
        log(f"served on the tailnet with a login of their own, which takes the password alone: {', '.join(own)}. Until "
            "they trust the Portal's sign-in (ADR-0033 D1.4) they are a way in without the second factor; switch their "
            "[tailscale.serve.routes.<name>].enabled off in the host tier, or keep them knowingly")
    return 1 if check and drift else 0


def own_logins(data: dict) -> list:
    """The tailnet routes this machine serves whose service asks for its own login (require_auth, not the Portal's
    front door, not served through the Portal's sign-in): each takes the one password without a second factor."""
    routes = (((data.get("tailscale") or {}).get("serve") or {}).get("routes") or {})
    return sorted(name for name, r in routes.items() if isinstance(r, dict) and r.get("enabled") is True
                  and r.get("require_auth") is True and not r.get("front_door") and r.get("through_portal") is not True)


USAGE = """mios-credential sign-in check                       are the settings of [security.sign_in] buildable?
mios-credential sign-in render [--root DIR] [--check] [--sources DIR]
                                        build the stacks under DIR (default /). --check writes nothing and
                                        exits 1 when something would change. --sources: where package PAM
                                        files are read from when DIR has none (a build root).
Switching a machine to mode "on" is the owner's step: keep an SSH session open, render, test a sign-in."""


def cli(argv):
    """`mios-credential sign-in ...` (usage: USAGE)."""
    import sys

    import mios_toml
    if not argv or argv[0] not in ("check", "render"):
        print(USAGE, file=sys.stderr)
        return 2
    try:
        data = mios_toml.base_view()        # vendor + host: no user tier ever switches a sign-in
    except mios_toml.LayerError as exc:
        print(f"mios-credential sign-in: the settings do not load ({exc}); nothing was changed", file=sys.stderr)
        return 3
    try:
        if argv[0] == "check":
            s = settings(data)
            print(f"mode {s['mode']}; services {', '.join(s['services'])}; methods {', '.join(s['methods'])}")
            own = own_logins(data) if s["mode"] != "off" else []
            if own:
                print(f"without a second factor from the tailnet (their own login takes the password alone): {', '.join(own)}")
            return 0
        root, check, sources, rest = "/", False, "", argv[1:]
        while rest:
            if rest[0] == "--check":
                check, rest = True, rest[1:]
            elif rest[0] in ("--root", "--sources") and len(rest) > 1:
                root, sources = (rest[1], sources) if rest[0] == "--root" else (root, rest[1])
                rest = rest[2:]
            else:
                print(USAGE, file=sys.stderr)
                return 2
        if not check and root == "/" and os.geteuid() != 0:
            print("mios-credential sign-in: rendering the machine's own stacks needs root", file=sys.stderr)
            return 4
        return render(data, root, check=check, sources=sources,
                      log=lambda m: print(f"[mios-credential sign-in] {m}", file=sys.stderr))
    except SignInError as exc:
        print(f"mios-credential sign-in: {exc}", file=sys.stderr)
        return 3
