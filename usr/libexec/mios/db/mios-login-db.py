#!/usr/bin/env python3
# AI-hint: Makes the files of the shared login database from [shared_login] in mios.toml, and this machine's own certificate. Every kind of installation uses it, so they all end up the same. With three voting machines it also writes patroni.yml and the vote's etcd settings, and opens their ports to the cluster's machines only.
# AI-related: usr/share/mios/mios.toml [shared_login], [k3s], [ports.categories.login], usr/share/mios/postgres/login-db.sh, usr/lib/mios/mios_db_login.py, usr/lib/mios/agent-pipe/mios_pipe/shared_login.py, tests/test-login-db-patroni.py
# AI-functions: files, certificate, first_account, voters, patroni, vote_settings, hosts, firewall, server, vote, main
"""Everything the shared login database is made of comes from [shared_login] in mios.toml.

    mios-login-db.py server [<folder>]              all of it; mios-login-db.service runs this at every start
    mios-login-db.py vote [<folder>]                the vote's settings; exits 1 (the service is skipped) on a machine
                                                    that does not vote; mios-login-vote.service runs this at every start
    mios-login-db.py first-account                  the SQL for the owner of a new database; reads a password hash
    mios-login-db.py files <folder>                 only tables.sql, pg_hba.conf and postgresql.conf
    mios-login-db.py certificate <folder> <name>    only a machine's own key and certificate, made once

Below three voters login-db.sh runs PostgreSQL itself. With three (the first three of [k3s].machines, all of them in
[shared_login].machines) `server` writes patroni.yml, and login-db.sh starts Patroni on the same data instead.
"""
import json
import os
import pathlib
import re
import shutil
import subprocess
import sys

sys.path.insert(0, str(pathlib.Path(__file__).resolve().parents[3] / "lib/mios"))
import mios_db_login  # noqa: E402
import mios_toml  # noqa: E402

INSIDE = "/login"       # the folder, as the container sees it
# Patroni settings that keep a server which is cut off from confirming a save (SHARED-LOGIN.md). They are not choices.
SAFE = {"synchronous_mode": True, "synchronous_mode_strict": True, "synchronous_node_count": 1, "failsafe_mode": False}


def write(folder, name, text):
    pathlib.Path(folder, name).write_text(text, encoding="utf-8", newline="\n")


def remove(folder, name):
    pathlib.Path(folder, name).unlink(missing_ok=True)


def settings(values):
    return "".join(f"{name} = '{value}'\n" for name, value in values.items())


def files(folder):
    login = mios_toml.base_view()["shared_login"]
    write(folder, "tables.sql", login["tables"])
    write(folder, "pg_hba.conf", "\n".join(login["connections"]) + "\n")
    write(folder, "postgresql.conf", settings(login["settings"]))


def certificate(folder, name):
    """Nobody signs it: the machines know each other's certificates. It cannot sign others."""
    key, crt = pathlib.Path(folder, "key"), pathlib.Path(folder, "crt")
    if crt.exists():
        return
    days = mios_toml.base_view()["shared_login"]["certificate_days"]
    before = os.umask(0o077)
    subprocess.run(["openssl", "req", "-x509", "-newkey", "ec", "-pkeyopt", "ec_paramgen_curve:P-256", "-nodes", "-days", str(days),
                    "-subj", f"/CN={name}", "-addext", f"subjectAltName=DNS:{name}", "-addext", "basicConstraints=critical,CA:FALSE",
                    "-keyout", key, "-out", crt], check=True, capture_output=True)
    os.umask(before)
    crt.chmod(0o644)


def voters(view):
    """The three machines that vote, or [] while the login database stays in script mode. The same rule as mios-k3s
    (ADR-0032): the first three of [k3s].machines once it has three. Patroni needs all three to hold the database."""
    cluster = list((view.get("k3s") or {}).get("machines") or [])[:3]
    machines = (view.get("shared_login") or {}).get("machines") or {}
    return cluster if len(cluster) == 3 and all(name in machines for name in cluster) else []


def _listen(view, address):
    """The machine's tailnet address and loopback, once each."""
    return list(dict.fromkeys([address, view["network"]["loopback"]]))


def patroni(view, inside=INSIDE, watchdog="/dev/watchdog"):
    """patroni.yml of this machine as text (JSON, which YAML reads too). Refuses one that loosens a rule in SAFE."""
    login, rules, me, three = view["shared_login"], view["shared_login"]["patroni"], view["shared_login"]["machine"], voters(view)
    db_port, api, vote_port = view["ports"]["login_db"], view["ports"]["login_db_api"], view["ports"]["login_db_vote"]
    loosened = sorted(key for key, value in SAFE.items() if rules.get(key) != value)
    if loosened:
        sys.exit(f"[shared_login.patroni] {', '.join(loosened)} must stay {', '.join(str(SAFE[k]) for k in loosened)}: "
                 "otherwise a server that is cut off could still confirm a save. No patroni.yml was written.")
    if login.get("takeover") not in ("command", "automatic"):
        sys.exit(f"[shared_login].takeover is {login.get('takeover')!r}; it is \"command\" or \"automatic\".")
    tls = {"crt": f"{inside}/crt", "key": f"{inside}/key", "machines": f"{inside}/machines"}
    dcs = {key: rules[key] for key in ("ttl", "loop_wait", "retry_timeout", *SAFE)}
    dcs["postgresql"] = {"use_pg_rewind": rules["use_pg_rewind"], "use_slots": True}
    config = {
        "scope": rules["scope"],
        "namespace": rules["namespace"],
        "name": me,
        "restapi": {
            # Patroni has one listener: the tailnet address, where the other machines ask it. patronictl uses it too.
            "listen": f"{login['machines'][me]}:{api}",
            "connect_address": f"{me}:{api}",
            "certfile": tls["crt"], "keyfile": tls["key"], "cafile": tls["machines"], "verify_client": "required",
        },
        "ctl": {"certfile": tls["crt"], "keyfile": tls["key"], "cacert": tls["machines"]},
        "etcd3": {"hosts": [f"{name}:{vote_port}" for name in three], "protocol": "https",
                  "cacert": tls["machines"], "cert": tls["crt"], "key": tls["key"]},
        "bootstrap": {
            # Patroni never makes a new database: a machine that lost its disk must not start a second one. The first
            # database comes from login-db.sh (server/first.sql), and Patroni takes over the existing one.
            "method": "mios_never", "mios_never": {"command": "false", "no_params": True},
            "dcs": dcs,
        },
        "postgresql": {
            "listen": f"{login['settings']['listen_addresses']}:{db_port}",
            "connect_address": f"{me}:{db_port}",
            "data_dir": f"{inside}/server/data",
            "custom_conf": f"{inside}/postgresql.conf",     # the same settings as in script mode
            "pgpass": f"{inside}/server/pgpass",
            "use_unix_socket": True,
            "use_unix_socket_repl": True,   # its own server's name is not on the certificate
            "parameters": {"unix_socket_directories": f"{inside}/server"},
            "authentication": {
                "superuser": {"username": "postgres"},      # the socket in the container, as in script mode
                "replication": {"username": me, "sslmode": "verify-full", "sslcert": tls["crt"], "sslkey": tls["key"],
                                "sslrootcert": tls["machines"]},
            },
        },
        "watchdog": {"mode": "automatic" if os.path.exists(watchdog) else "off", "device": watchdog},
        # login-db.sh takes the mark off on the machine whose data is the one in charge, and for a takeover.
        "tags": {"nofailover": login["takeover"] != "automatic"},
    }
    return json.dumps(config, indent=2) + "\n"


def vote_settings(view, inside=INSIDE):
    """vote.yml: the settings of this machine's etcd member, as text, or None where this machine does not vote."""
    login, three = view["shared_login"], voters(view)
    me = login.get("machine")
    if me not in three:
        return None
    vote, address = login["vote"], login["machines"][me]
    peer, client = view["ports"]["login_db_vote_peer"], view["ports"]["login_db_vote"]
    tls = {"cert-file": f"{inside}/crt", "key-file": f"{inside}/key", "trusted-ca-file": f"{inside}/machines",
           "client-cert-auth": True}
    config = {
        "name": me,
        "data-dir": f"{inside}/vote",
        "initial-cluster": ",".join(f"{name}=https://{name}:{peer}" for name in three),
        "initial-cluster-state": "new",         # only read for an empty folder: the members never change
        "initial-cluster-token": vote["token"],
        "initial-advertise-peer-urls": f"https://{me}:{peer}",
        "advertise-client-urls": f"https://{me}:{client}",
        "listen-peer-urls": ",".join(f"https://{a}:{peer}" for a in _listen(view, address)),
        "listen-client-urls": ",".join(f"https://{a}:{client}" for a in _listen(view, address)),
        "heartbeat-interval": vote["heartbeat_ms"],
        "election-timeout": vote["election_ms"],
        "client-transport-security": tls,
        "peer-transport-security": tls,
    }
    return json.dumps(config, indent=2) + "\n"


def hosts(view):
    """/etc/hosts of both containers: the certificates name the machines, and each name is its tailnet address."""
    loopback = view["network"]["loopback"]
    lines = [f"{loopback} localhost", "::1 localhost"]
    lines += [f"{address} {name}" for name, address in (view["shared_login"].get("machines") or {}).items()]
    return "\n".join(lines) + "\n"


RULE = re.compile(r'^rule family="ipv[46]" source (?:ipset|address)="[^"]+" port port="(\d+)" protocol="tcp" accept$')


def firewall(view, run=subprocess.run):
    """Opens the ports this machine serves to the other machines on [shared_login].interface, only from [k3s].ipset
    when it holds all of them, or else from the addresses in [shared_login].machines. Every other rule of
    these ports goes. Runtime and permanent alike. Without firewalld it says so and does nothing."""
    login = view["shared_login"]
    db_port, api = view["ports"]["login_db"], view["ports"]["login_db_api"]
    vote_port, peer = view["ports"]["login_db_vote"], view["ports"]["login_db_vote_peer"]
    machines, me, three = login.get("machines") or {}, login.get("machine"), voters(view)
    ours = {str(port) for port in (db_port, api, vote_port, peer)}
    wanted = [db_port] if machines else []
    if three:
        wanted.append(api)
    if me in three:
        wanted += [vote_port, peer]
    tool = shutil.which("firewall-cmd")
    ask = lambda *a: run([tool, *a], capture_output=True, text=True)  # noqa: E731
    if not tool or ask("--state").returncode:
        print("firewalld does not run here: the ports of the login database were not opened.")
        return
    interface = login.get("interface") or mios_db_login.tailnet_interface(machines.get(me, ""), run)
    zone = ask(f"--get-zone-of-interface={interface}") if interface else None
    if not interface or zone.returncode or not zone.stdout.strip():     # an interface in no zone takes the default one
        zone = ask("--get-default-zone") if interface else None
    if zone is None or zone.returncode or not zone.stdout.strip():
        print(f"{interface or 'the tailnet address'} has no firewalld zone: the ports of the login database were not opened.")
        return
    zone = zone.stdout.strip()
    # mios-k3s keeps the ipset filled with the tailnet addresses of [k3s].machines. It stands for the login
    # database's machines only while all of them are in that list: with an empty or shorter list it would shut them out.
    cluster = view.get("k3s") or {}
    ipset = str(cluster.get("ipset") or "")
    covered = bool(machines) and set(machines) <= set(cluster.get("machines") or [])
    if ipset and covered and ask(f"--info-ipset={ipset}").returncode == 0:
        sources = [("ipv4", f'ipset="{ipset}"')]
    else:
        sources = [("ipv6" if ":" in a else "ipv4", f'address="{a}"') for a in sorted(set(machines.values()))]
    want = {f'rule family="{family}" source {source} port port="{port}" protocol="tcp" accept'
            for family, source in sources for port in wanted}
    for permanent in ([], ["--permanent"]):
        listed = ask(*permanent, f"--zone={zone}", "--list-rich-rules").stdout.splitlines()
        have = {r.strip() for r in listed if (m := RULE.match(r.strip())) and m.group(1) in ours}
        for rule in sorted(have - want):
            ask(*permanent, f"--zone={zone}", f"--remove-rich-rule={rule}")
        for rule in sorted(want - have):
            ask(*permanent, f"--zone={zone}", f"--add-rich-rule={rule}")
    print(f"The login database's ports {', '.join(map(str, wanted)) or '(none)'} are open in zone {zone} to "
          f"{', '.join(s for _f, s in sources) or 'nobody'}.")


def _view():
    """The settings, with the tailnet address of every machine of [shared_login].machines that names none."""
    view = mios_toml.derive_ports(mios_toml.base_view())
    login = view.get("shared_login") or {}
    if login.get("machines"):
        login["machines"] = mios_db_login.machines(view)
    return view


def server(folder=mios_db_login.SHARED, inside=INSIDE):
    """The folder of the server on this machine. Only root and the server read the key; the server writes in server/ alone."""
    view = _view()
    login, account, folder = view["shared_login"], view["services"]["pgvector"], pathlib.Path(folder)
    me, machines = login["machine"], login["machines"]
    if me not in machines:
        sys.exit("[shared_login] does not say which of its machines this one is.")
    (folder / "known").mkdir(parents=True, exist_ok=True)
    (folder / "server").mkdir(exist_ok=True)
    certificate(folder, me)
    (folder / "server").chmod(0o700)
    if os.geteuid() == 0:
        (folder / "key").chmod(0o640)
        os.chown(folder / "server", account["uid"], account["gid"])
        os.chown(folder / "key", 0, account["gid"])
    files(folder)
    with open(folder / "postgresql.conf", "a", encoding="utf-8", newline="\n") as f:
        f.write(settings({"port": view["ports"]["login_db"], "unix_socket_directories": f"{inside}/server", "hba_file": f"{inside}/pg_hba.conf",
                          "ssl_cert_file": f"{inside}/crt", "ssl_key_file": f"{inside}/key", "ssl_ca_file": f"{inside}/machines"}))
    write(folder, "machines", "".join(crt.read_text() for crt in (folder / "crt", *sorted((folder / "known").glob("*.crt")))))
    write(folder, "others", "".join(f"{link} sslkey={inside}/key\n" for name, link in mios_db_login.shared(view, inside).items() if name != me))
    write(folder, "hosts", hosts(view))
    # A copy cannot run it, and has the roles from the server in charge.
    write(folder, "machines.sql", "SELECT NOT pg_is_in_recovery() AS writes \\gset\n\\if :writes\n" + "".join(
        f"SELECT 'CREATE ROLE \"{name}\" LOGIN REPLICATION IN ROLE portal' WHERE to_regrole('\"{name}\"') IS NULL \\gexec\n" for name in machines) + "\\endif\n")
    write(folder, "upgrade.sql", upgrade(login))
    if voters(view):
        write(folder, "patroni.yml", patroni(view, inside))
    else:
        remove(folder, "patroni.yml")       # login-db.sh runs PostgreSQL itself
    if os.geteuid() == 0:
        firewall(view)


def vote(folder=mios_db_login.SHARED, inside=INSIDE):
    """Exit status 0 with vote.yml written where this machine votes; 1 elsewhere, which skips mios-login-vote."""
    view = _view()
    folder, me = pathlib.Path(folder), view["shared_login"].get("machine")
    text = vote_settings(view, inside)
    if text is None:
        remove(folder, "vote.yml")
        sys.exit(f"This machine ({me or 'unnamed'}) does not vote for the login database. The first three of [k3s].machines "
                 "do, once all three are in [shared_login].machines.")
    if not (folder / "crt").exists():
        sys.exit("This machine has no certificate yet; mios-login-db.service makes it.")
    (folder / "vote").mkdir(mode=0o700, exist_ok=True)
    (folder / "vote").chmod(0o700)          # etcd refuses a folder others can read
    if os.geteuid() == 0:
        account = view["services"]["pgvector"]
        os.chown(folder / "vote", account["uid"], account["gid"])
    write(folder, "hosts", hosts(view))
    write(folder, "vote.yml", text)
    if os.geteuid() == 0:
        firewall(view)


def upgrade(login):
    """[shared_login].upgrade for the machine in charge, in one transaction; a copy skips it. login-db.sh runs it after
    machines.sql, at every start, so a database made before gets what a new one has."""
    return ("SELECT NOT pg_is_in_recovery() AS writes \\gset\n\\if :writes\nBEGIN;\n" + login.get("upgrade", "").strip()
            + "\nCOMMIT;\n\\endif\n")


def first_account():
    person = mios_toml.base_view()["identity"]
    values = [str(v).replace("'", "''") for v in (person["username"], person.get("fullname") or person["username"], sys.stdin.read().strip())]
    print("INSERT INTO account (name, display, uid, is_admin, os_targets, password_hash) VALUES"
          " ('{}', '{}', 1000, true, 'both', '{}');".format(*values))


def main():
    match sys.argv[1:]:
        case ["server", *folders] if len(folders) < 3:
            server(*folders)
        case ["vote", *folders] if len(folders) < 3:
            vote(*folders)
        case ["files", folder]:
            files(folder)
        case ["certificate", folder, name]:
            certificate(folder, name)
        case ["first-account"]:
            first_account()
        case _:
            sys.exit(__doc__)


if __name__ == "__main__":
    main()
