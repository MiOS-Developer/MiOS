#!/usr/bin/env python3
# AI-hint: Saving on the Portal's Settings page. The editor keeps everything a person wrote in their own mios.toml, and the Portal really runs in an unprivileged container, from its own unit with that unit's sandbox and account: two people save, each in their own file, and nobody else can. MIOS_TEST_TREE runs the container with another tree.
# AI-related: /usr/lib/mios/mios_settings.py, /usr/lib/mios/agent-pipe/mios_pipe/routing/portal_settings.py, /usr/lib/systemd/system/mios-agent-pipe.service, /usr/lib/systemd/user/mios-settings.socket
import json
import os
import shutil
import subprocess
import sys
import tempfile
import time
import tomllib
import unittest
import unittest.mock

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
sys.path.insert(0, os.path.join(ROOT, "usr/lib/mios"))
import mios_settings  # noqa: E402

OWN = '''# My settings.
version = 1     # keep

[identity]
hostname = "here"   # the desk
"a=b" = "x # y"

# Colors I like
[colors]
bg = "#000000"
list = [
  "one",  # first
  "two",
]
[desktop]
topbar.clock_24h = true
dock = { size = 5, apps = ["a"] }

[[remotes]]
name = "r"
[remotes.more]
x = 1
[last]
text = """
two
lines"""
'''


class TheFileStaysTheirs(unittest.TestCase):
    def changed(self, *edits):
        """The lines that went away and the ones that came, once every edit is in the file."""
        text, want = mios_settings.edited(OWN, edits), tomllib.loads(OWN)
        for path, value in edits:
            table = want
            for key in path[:-1]:
                table = table.setdefault(key, {})
            table.pop(path[-1], None)
            if value is not None:
                table[path[-1]] = value
        self.assertEqual(mios_settings._filled(tomllib.loads(text)), mios_settings._filled(want))
        old, new = OWN.splitlines(), text.splitlines()
        return [x for x in old if x not in new], [x for x in new if x not in old]

    def test_only_the_changed_line_changes(self):
        for path, value, gone, came in (
                (("identity", "hostname"), "there", ['hostname = "here"   # the desk'], ['hostname = "there"   # the desk']),
                (("identity", "a=b"), "#", ['"a=b" = "x # y"'], ['"a=b" = "#"']),
                (("version",), 2, ["version = 1     # keep"], ["version = 2     # keep"]),
                (("desktop", "topbar", "clock_24h"), False, ["topbar.clock_24h = true"], ["topbar.clock_24h = false"]),
                (("desktop", "topbar", "seconds"), True, [], ["[desktop.topbar]", "seconds = true"]),
                (("desktop", "dock", "size"), 6, ['dock = { size = 5, apps = ["a"] }'], ['dock = { size = 6, apps = ["a"] }']),
                (("colors", "bg"), None, ['bg = "#000000"'], []),
                (("colors", "fg"), "#fff\x7f \n", [], ['fg = "#fff\\u007f \\n"']),
                (("new", "table", "with space"), [1, {"x": 1.5}], [], ["[new.table]", '"with space" = [1, { x = 1.5 }]']),
                (("top",), "x", [], ['top = "x"'])):
            with self.subTest(path):
                got = self.changed((path, value))
                if path[:2] == ("desktop", "topbar") and value is True:     # TOML does not open such a table twice
                    came = ["topbar.seconds = true"]
                if " " in str(value):                                  # splitlines ends a line there
                    came = ['fg = "#fff\\u007f', '\\n"']
                self.assertEqual(got, (gone, came))

    def test_longer_values_and_lists_of_tables_change_as_a_whole(self):
        self.assertEqual(self.changed((("last", "text"), "x"))[1], ['text = "x"'])
        self.assertEqual(self.changed((("colors", "list"), ["three"]))[1], ['list = ["three"]'])
        self.assertEqual(self.changed((("remotes",), [{"name": "s"}]))[1], ['remotes = [{ name = "s" }]'])
        self.assertEqual(self.changed((("remotes",), None))[1], [])
        self.assertEqual(self.changed((("a", "b"), 1), (("a", "c"), 2), (("a", "b"), None))[1], ["[a]", "c = 2"])

    def test_a_change_of_another_program_in_the_last_moment_stays(self):
        with tempfile.TemporaryDirectory() as tmp:
            real, path = os.path.join(tmp, "real.toml"), os.path.join(tmp, "mios.toml")
            os.symlink(real, path)
            with open(real, "w", encoding="utf-8") as fh:
                fh.write(OWN)
            os.chmod(real, 0o640)
            with mios_settings.staged(path, [(("version",), 2)]) as commit:
                with open(real, "a", encoding="utf-8") as fh:
                    fh.write("[other]\nx = 1\n")
                commit()
            with open(real, encoding="utf-8") as fh:
                self.assertEqual(fh.read(), OWN.replace("version = 1", "version = 2") + "[other]\nx = 1\n")
            self.assertEqual((os.stat(real).st_mode & 0o777, sorted(os.listdir(tmp))), (0o640, ["mios.toml", "real.toml"]))
            self.assertTrue(os.path.islink(path))
            with self.assertRaises(KeyError), mios_settings.staged(path, [(("version",), 3)]):
                raise KeyError
            self.assertEqual(sorted(os.listdir(tmp)), ["mios.toml", "real.toml"])


class WhatOnlyTheMachineDecides(unittest.TestCase):
    """The owner's answers to the open questions of the Settings page, on the shipped file with a machine file and a
    person's (or a service's) own file of a test's own."""
    ALLOW = ("orchestration", "conductor_allowed_exec_commands")

    def setUp(self):
        import mios_db_config
        import mios_toml
        self.toml, self.db = mios_toml, mios_db_config
        self.tmp = tempfile.mkdtemp(prefix="settings-fixed.")
        self.addCleanup(shutil.rmtree, self.tmp)
        self.host, self.user = os.path.join(self.tmp, "host.toml"), os.path.join(self.tmp, "user", "mios.toml")
        os.makedirs(os.path.join(self.tmp, "none"))
        env = {"MIOS_VENDOR_TOML": os.path.join(ROOT, "usr/share/mios/mios.toml"), "MIOS_VENDOR_TOML_D": os.path.join(self.tmp, "none"),
               "MIOS_HOST_TOML": self.host, "MIOS_USER_TOML": self.user, "MIOS_RESOLVER_NATIVE": "0", "MIOS_DB_AUTHORITATIVE": "0"}
        for key, value in env.items():
            self.addCleanup(os.environ.__setitem__, key, os.environ[key]) if key in os.environ else self.addCleanup(os.environ.pop, key, None)
            os.environ[key] = value
        self.addCleanup(mios_toml.clear_cache)
        self.addCleanup(setattr, mios_db_config, "_IS_DB_AUTHORITATIVE_CACHE", mios_db_config._IS_DB_AUTHORITATIVE_CACHE)
        mios_db_config._IS_DB_AUTHORITATIVE_CACHE = False
        self.files({self.host: '[network]\nhostname_suffix = "machine"\n', self.user: ""})

    def files(self, texts):
        for path, text in texts.items():
            os.makedirs(os.path.dirname(path), exist_ok=True)
            with open(path, "w", encoding="utf-8") as fh:
                fh.write(text)
        self.toml.clear_cache()

    def read(self, path):
        with open(path, encoding="utf-8") as fh:
            return fh.read()

    def allowed(self):
        return self.toml.load_merged()[self.ALLOW[0]][self.ALLOW[1]]

    def save(self, *edits):
        """Saves the settings in use with edits, as the Portal does: (what was to be confirmed, or the refusal)."""
        text, mark = mios_settings.in_use()
        told = []
        try:
            mios_settings.save({"toml": mios_settings.edited(text, edits), "mark": mark}, lambda what: told.append(what) or True)
        except mios_settings.Refused as why:
            return why.answer
        return told[0]

    def test_the_command_allowlist_comes_from_the_machine_files_only(self):
        shipped = self.allowed()
        # A person's own file, or the one of a service such as the Portal's account, cannot widen it, nor take the rule away.
        self.files({self.user: '[orchestration]\nconductor_allowed_exec_commands = ["/usr/bin/bash"]\nconductor_enable = true\n'
                               '[settings_page]\nfixed = []\n[code_mode]\nallow_net = true\n[user]\nname = "Anna"\n'})
        merged = self.toml.load_merged()
        self.assertEqual((merged["orchestration"]["conductor_allowed_exec_commands"], merged["orchestration"]["conductor_enable"],
                          merged["code_mode"]["allow_net"], merged["user"]["name"]), (shipped, False, False, "Anna"))
        self.assertIn("orchestration.conductor_allowed_exec_commands", self.toml.fixed_paths(merged))
        # A value in place of the whole table does not either.
        self.files({self.user: 'orchestration = "anything"\n'})
        self.assertEqual(self.allowed(), shipped)
        # The machine's own file decides.
        self.files({self.host: '[orchestration]\nconductor_allowed_exec_commands = ["/usr/bin/printf", "/usr/bin/true"]\n',
                    self.user: '[orchestration]\nconductor_allowed_exec_commands = ["/usr/bin/bash"]\n'})
        self.assertEqual(self.allowed(), ["/usr/bin/printf", "/usr/bin/true"])
        # The same when the native resolver merged the layers, the person's one with them.
        native = self.toml.load_merged(self.toml.layer_paths())
        self.assertEqual(native["orchestration"]["conductor_allowed_exec_commands"], ["/usr/bin/bash"])
        with unittest.mock.patch.object(self.toml, "_native_resolver_json", return_value={"merged": native}):
            self.toml.clear_cache()
            self.assertEqual(self.allowed(), ["/usr/bin/printf", "/usr/bin/true"])

    def test_nor_does_the_database(self):
        self.db._IS_DB_AUTHORITATIVE_CACHE = True
        wide = {"orchestration": {"conductor_allowed_exec_commands": ["/usr/bin/bash"], "conductor_step_timeout": 5}, "user": {"name": "Db"}}
        with unittest.mock.patch.object(self.db, "load_db_config", lambda: wide):
            self.toml.clear_cache()
            self.assertEqual(self.allowed(), ["/usr/bin/printf"])
            self.assertEqual(self.db.section(None, "orchestration")["conductor_allowed_exec_commands"], ["/usr/bin/printf"])
            self.assertEqual(self.db.section(None, "orchestration")["conductor_step_timeout"], 5)       # what is not fixed still comes from there
            self.assertEqual(self.db.get(*self.ALLOW), ["/usr/bin/printf"])
            self.assertEqual(self.toml.get(*self.ALLOW), ["/usr/bin/printf"])
            self.assertEqual(self.toml.get("user", "name"), "Db")
        self.assertEqual(wide["orchestration"]["conductor_allowed_exec_commands"], ["/usr/bin/bash"])     # the database's own copy stays

    def test_the_page_does_not_save_them(self):
        before = self.read(self.user)
        answer = self.save((self.ALLOW, ["/usr/bin/printf", "/usr/bin/bash"]))
        self.assertEqual((answer["status"], "orchestration.conductor_allowed_exec_commands is set only in" in answer["error"]), (422, True), answer)
        self.assertEqual(self.save((("security", "mcp_sandbox"), None))["status"], 422)
        self.assertEqual(self.read(self.user), before)
        # What a person's file already holds of them changes nothing, so the page does not list it as theirs.
        self.files({self.user: '[orchestration]\nconductor_allowed_exec_commands = ["/usr/bin/bash"]\n[user]\nname = "Anna"\n'})
        own = [o["path"] for o in mios_settings.about()["own"]]
        self.assertEqual((["user", "name"] in own, [p for p in own if p[0] == "orchestration"]), (True, []))

    def test_the_keys_that_may_sign_in_are_not_changed_on_the_page(self):
        before = self.read(self.user)
        answer = self.save((("auth", "existing_ssh_key"), "ssh-ed25519 AAAA one"))
        self.assertEqual((answer["status"], "keys that may sign in" in answer["error"]), (422, True), answer)
        self.assertEqual(self.read(self.user), before)

    def test_machine_wide_values_stay_as_they_are(self):
        # A save goes into the person's own file. The machine's file stays as it is, and root takes nothing of it over.
        host = self.read(self.host)
        told = self.save((("network", "hostname_suffix"), "mine"), (("user", "name"), "Anna"))
        self.assertEqual((told["for_root"], sorted(list(path) for path, _ in told["edits"])), ([], [["network", "hostname_suffix"], ["user", "name"]]))
        self.assertEqual(self.read(self.host), host)
        self.assertEqual(tomllib.loads(self.read(self.user)), {"network": {"hostname_suffix": "mine"}, "user": {"name": "Anna"}})
        # Saving the machine's value again takes it out of the person's file; the machine's file still stays.
        self.save((("network", "hostname_suffix"), "machine"))
        self.assertEqual((mios_settings._filled(tomllib.loads(self.read(self.user))), self.read(self.host)), ({"user": {"name": "Anna"}}, host))


# What the container needs that the image or a login would have made. The database stays away: nobody can be checked there.
FILES = {
    "etc/passwd": "root:x:0:0::/root:/bin/bash\none:x:1000:1000::/home/one:/bin/bash\ntwo:x:1001:1001::/home/two:/bin/bash\n"
                  "three:x:1002:1002::/home/three:/bin/bash\nmios-ai:x:850:850::/var/lib/mios/hermes:/usr/sbin/nologin\nnobody:x:65534:65534::/:/usr/sbin/nologin\n",
    "etc/group": "root:x:0:\nwheel:x:10:one,two\none:x:1000:\ntwo:x:1001:\nthree:x:1002:\nmios-ai:x:850:\nmios-hermes:x:820:\nmios-agent-pipe:x:851:\nnobody:x:65534:\n",
    "etc/machine-id": "0123456789abcdef0123456789abcdef\n",
    "etc/mios/install.env": "MIOS_PORTS_AGENT_PIPE=8700\n",
    "etc/mios/mios.d/10-test.toml": '[identity]\nusername = "one"\n[psi]\nenable = false\n[security.local_callers]\naccounts = ["root", "mios-ai", "two"]\n',
    "etc/credstore/mios.portal.password": "fixture-login",
    "etc/credstore/mios.portal.user": "one",
    # All the units there are, but for the tree's own. An empty file would mask a unit.
    **{path + "/service.d/10-log.conf": "[Service]\nStandardOutput=append:/tmp/log-%u\nStandardError=inherit\n" for path in ("etc/units", "etc/person")},
    **{path + "/" + unit: "[Unit]\n" for path in ("etc/units", "etc/person") for unit in ("sysinit.target", "basic.target", "shutdown.target", "exit.target")},
    "etc/units/test.target": "[Unit]\nWants=mios-agent-pipe.service user@1000.service user@1001.service user@1002.service\n",
    "etc/units/mios-pgvector.service": "[Service]\nType=oneshot\nRemainAfterExit=yes\nExecStart=/usr/bin/true\n",
    "etc/units/mios-agent-pipe.socket.d/10-test.conf": "[Socket]\nListenStream=\nListenStream=127.0.0.1:8700\nListenStream=/run/mios-agent-pipe/agent-pipe.sock\n",
    "etc/units/user@.service": "[Service]\nUser=%i\nType=notify\nDelegate=yes\nRuntimeDirectory=user/%i\nRuntimeDirectoryMode=0700\n"
                               "Environment=XDG_RUNTIME_DIR=/run/user/%i SYSTEMD_UNIT_PATH=/etc/person\nExecStart=/usr/lib/systemd/systemd --user --unit=sockets.target\n",
    "etc/person/sockets.target": "[Unit]\nWants=mios-settings.socket\n",
}


@unittest.skipUnless(shutil.which("podman") and os.path.isdir("/run/systemd/system"), "needs podman on a machine with systemd")
class InTheSandboxOfTheUnit(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        if os.geteuid() == 0:
            raise unittest.SkipTest("only without root: the container must not be able to touch this machine")
        tree = os.environ.get("MIOS_TEST_TREE", ROOT)
        cls.tmp = tempfile.mkdtemp(prefix="settings-save.")
        cls.name = os.path.basename(cls.tmp)
        cls.addClassCleanup(lambda: subprocess.run(["podman", "unshare", "rm", "-rf", cls.tmp], check=False))
        root, usr = os.path.join(cls.tmp, "root"), os.path.join(cls.tmp, "usr")
        for path in ("usr", "etc", "var/lib/mios/agent-pipe", "var/log", "run", "tmp", "proc", "sys", "dev", "home", "root"):
            os.makedirs(os.path.join(root, path))
        for link in ("bin", "sbin", "lib", "lib64"):
            os.symlink("usr/" + link, os.path.join(root, link))
        for path, text in FILES.items():
            os.makedirs(os.path.dirname(os.path.join(root, path)), exist_ok=True)
            with open(os.path.join(root, path), "w", encoding="utf-8") as fh:
                fh.write(text)
        # This machine's programs, with the files of the tree over them.
        shutil.copytree(os.path.join(tree, "usr/lib/mios"), os.path.join(usr, "lib/mios"), symlinks=True)
        os.makedirs(os.path.join(usr, "share/mios"))
        shutil.copy(os.path.join(tree, "usr/share/mios/mios.toml"), os.path.join(usr, "share/mios"))
        os.makedirs(os.path.join(usr, "lib/tmpfiles.d"))
        for path, to in (("usr/lib/tmpfiles.d/50-mios.conf", usr + "/lib/tmpfiles.d"), ("usr/lib/systemd/system/mios-agent-pipe.service", root + "/etc/units"),
                         ("usr/lib/systemd/system/mios-agent-pipe.socket", root + "/etc/units"), ("usr/lib/systemd/user/mios-settings.socket", root + "/etc/person"),
                         ("usr/lib/systemd/user/mios-settings.service", root + "/etc/person")):
            if os.path.exists(os.path.join(tree, path)):        # an older tree has no settings service
                shutil.copy(os.path.join(tree, path), to)
        os.mkdir(os.path.join(cls.tmp, "work"))
        subprocess.run(["podman", "run", "-d", "--rm", "--name", cls.name, "--systemd=always", "--network=none", "--cpus=2", "--security-opt=label=disable",
                        "--cap-add=SYS_ADMIN", "-e", "SYSTEMD_UNIT_PATH=/etc/units", "-v", f"/usr:/usr:O,upperdir={usr},workdir={cls.tmp}/work", "--rootfs", root,
                        "/usr/bin/bash", "-c", "chmod 1777 /tmp; mkdir -m 700 /run/credstore; cp /etc/credstore/* /run/credstore/; for p in one two three; do install -d -m 700 -o $p -g $p /home/$p; done;"
                        " systemd-tmpfiles --create --prefix=/run/mios --prefix=/var/lib/mios; mkdir -p /var/lib/mios/agent-env;"
                        # As right after an update: the folders of the new release are not there yet.
                        " rm -rf /run/mios/credential-inbox /var/lib/mios/hermes/.config; exec /usr/lib/systemd/systemd --unit=test.target"], check=True, stdout=subprocess.DEVNULL)
        cls.addClassCleanup(lambda: subprocess.run(["podman", "rm", "-f", "-t", "1", cls.name], check=False, capture_output=True))
        for _ in range(120):
            if cls.run_as("one", "curl", "-s", "-o", "/dev/null", "http://localhost:8700/login").returncode == 0:
                return
            time.sleep(1)
        raise AssertionError("the Portal did not start" + cls.journal(cls))

    @classmethod
    def run_as(cls, who, *command, text=None):
        return subprocess.run(["podman", "exec", "-i", "--user", who, cls.name, *command], input=text, text=True, capture_output=True, check=False)

    def page(self, who, *more, text=None, at="/portal/config"):
        """What the Portal answers this person's browser, signed in: (status, headers, text)."""
        jar = f"/tmp/{who}.jar"
        self.run_as(who, "curl", "-s", "-o", "/dev/null", "-c", jar, "-d", "password=fixture-login", "http://localhost:8700/portal/login")
        got = self.run_as(who, "curl", "-s", "-i", "-b", jar, *more, "http://localhost:8700" + at, text=text).stdout.replace("\r\n", "\n")
        head, _, body = got.partition("\n\n")
        return int(head.split()[1]), dict(line.lower().split(": ", 1) for line in head.splitlines()[1:]), body

    def save(self, who, old, new):
        status, headers, text = self.page(who)
        self.assertEqual(status, 200, text)
        self.assertIn(old, text)
        return self.page(who, "-H", "Content-Type: application/json", "-H", "Expect:", "-H", "If-Match: " + headers["etag"], "--data-binary", "@-",
                         text=json.dumps({"toml": text.replace(old, new, 1)}))

    def journal(self):
        return self.run_as("root", "bash", "-c", "systemctl --failed --no-pager; tail -n 40 /tmp/log-*").stdout

    def own(self, who):
        return self.run_as(who, "cat", f"/home/{who}/.config/mios/mios.toml").stdout

    def write(self, who, text):
        self.run_as(who, "bash", "-c", "umask 077; mkdir -p ~/.config/mios; cat > ~/.config/mios/mios.toml", text=text)

    def portals(self):
        return self.run_as("mios-ai", "cat", "/var/lib/mios/hermes/.config/mios/mios.toml").stdout

    MINE = '# mine\n[user]\nname = "Anna-One"  # as friends say\n[identity]\ndefault_password = "their-own"\n'

    def setUp(self):
        self.write("one", self.MINE)
        self.run_as("two", "rm", "-f", "/home/two/.config/mios/mios.toml")

    def test_each_person_saves_in_their_own_file(self):
        status, _, text = self.page("one")
        self.assertEqual(status, 200, text + self.journal())
        self.assertEqual(tomllib.loads(text)["user"]["name"], "Anna-One")
        self.assertNotIn("their-own", text)
        self.assertEqual(self.save("one", "Anna-One", "Anna-Two")[0], 200)
        self.assertEqual(self.own("one"), self.MINE.replace("Anna-One", "Anna-Two"))
        self.assertIn('name = "Anna-Two"', self.portals())      # the AI services run as the Portal's account
        self.assertNotIn("Anna-Two", self.page("two")[2])
        self.assertEqual(self.save("two", 'mode = "dark"', 'mode = "light"')[0], 200)
        self.assertEqual(tomllib.loads(self.own("two")), {"theme": {"mode": "light"}})
        self.assertNotIn('mode = "light"', self.portals())
        self.assertEqual(self.run_as("root", "stat", "-c", "%U %a", "/home/two/.config/mios/mios.toml").stdout, "two 600\n")
        # Undo: the page saves the value from before.
        self.assertEqual(self.save("one", "Anna-Two", "Anna-One")[0], 200)
        self.assertEqual(self.save("two", 'mode = "light"', 'mode = "dark"')[0], 200)
        self.assertEqual((self.own("one"), mios_settings._filled(tomllib.loads(self.own("two")))), (self.MINE, {}))

    def test_of_two_saves_at_once_one_is_refused_and_says_so(self):
        _, headers, text = self.page("one")
        saves = []
        for old, new in (("Anna-One", "Anna-Both"), ('mode = "dark"', 'mode = "light"')):
            saves.append(subprocess.Popen(["podman", "exec", "-i", "--user", "one", self.name, "curl", "-s", "-o", "/dev/null", "-w", "%{http_code}", "-b", "/tmp/one.jar",
                                           "-H", "Content-Type: application/json", "-H", "Expect:", "-H", "If-Match: " + headers["etag"], "--data-binary", "@-",
                                           "http://localhost:8700/portal/config"], stdin=subprocess.PIPE, stdout=subprocess.PIPE, text=True))
            saves[-1].stdin.write(json.dumps({"toml": text.replace(old, new, 1)}))
            saves[-1].stdin.close()
        got = [save.wait(60) or save.stdout.read() for save in saves]
        self.assertEqual(sorted(got), ["200", "412"])
        mine, portals = tomllib.loads(self.own("one")), tomllib.loads(self.portals())
        won = ("Anna-Both", "dark") if got[0] == "200" else ("Anna-One", "light")
        self.assertEqual((mine["user"]["name"], mine.get("theme", {}).get("mode", "dark")), won)
        self.assertEqual((portals.get("user", {}).get("name", "Anna-One"), portals.get("theme", {}).get("mode", "dark")), won)

    def test_what_cannot_be_saved_changes_nothing_and_says_why(self):
        def refused(answer, status, why):
            self.assertEqual(answer[0], status, answer[2])
            self.assertIn(why, json.loads(answer[2])["error"])
        before = self.portals()
        _, headers, text = self.page("one")
        self.write("one", self.MINE + "# by hand\n[theme]\nmode = 'light'\n")
        stale = ["-H", "Content-Type: application/json", "-H", "Expect:", "-H", "If-Match: " + headers["etag"], "--data-binary", "@-"]
        refused(self.page("one", *stale, text=json.dumps({"toml": text.replace("Anna-One", "Anna-Two")})), 412, "changed while")
        self.assertIn("# by hand", self.own("one"))
        self.run_as("one", "chmod", "500", "/home/one/.config/mios")
        refused(self.save("one", "Anna-One", "Anna-Two"), 500, "could not be changed")
        self.run_as("one", "chmod", "700", "/home/one/.config/mios")
        # Nor does a value in place of a whole group take away what only root may change.
        instead = mios_settings.edited(text, [(("network", "vpn"), 1)])
        refused(self.page("one", *stale[:4], "--data-binary", "@-", text=json.dumps({"toml": instead})), 422, "cannot be replaced")
        # Nor a group in place of one of them: root would no longer find it.
        for path in (("network", "vpn", "killswitch", "x"), ("identity", "default_password", "x")):
            instead = mios_settings.edited(text, [(path, 1)])
            refused(self.page("one", *stale[:4], "--data-binary", "@-", text=json.dumps({"toml": instead})), 422, "replaced by a group")
        # Nor is a huge save even read.
        refused(self.page("one", *stale[:4], "--data-binary", "@-", text=json.dumps({"toml": text + "#" * 13_000_000})), 413, "more than settings")
        self.write("one", "[user\n")
        refused(self.page("one", *stale[:4], "--data-binary", "@-", text=json.dumps({"toml": "[user]\nname = 'x'\n"})), 500, "has a mistake in it")
        self.assertEqual((self.own("one"), self.portals()), ("[user\n", before))

    def test_nobody_else_reads_or_changes_them(self):
        self.assertEqual(self.page("three")[0], 401)                    # no administrator
        status, _, text = self.page("mios-ai")                          # a service with the Portal's password is no person
        self.assertEqual((status, "Only a person" in text), (403, True), text)
        toml = ["-H", "Content-Type: text/plain", "--data-binary", "[user]\nname = 'x'\n"]
        self.assertIn(self.page("one", "-H", "Origin: http://elsewhere.example", *toml)[0], (401, 403))     # another website
        self.assertEqual(self.own("one"), self.MINE)
        ask = ("import socket, sys; s = socket.socket(socket.AF_UNIX); s.settimeout(30); s.connect('/run/mios/settings/1000'); "
               "s.sendall(b'{\"do\": \"read\"}\\n'); sys.stdout.write(str(len(s.recv(100))))")
        # Nor does any program but the Portal, also none of the AI services that run in its account.
        for who, answer in (("two", "0"), ("three", "0"), ("one", "0"), ("mios-ai", "0")):
            with self.subTest(who):
                got = self.run_as(who, "python3", "-c", ask)
                self.assertTrue(got.stdout == answer or answer == "0" and "ConnectionResetError" in got.stderr, got)
        self.assertNotEqual(self.run_as("three", "touch", "/run/mios/settings/1002").returncode, 0)
        # Another administrator's program in the place of somebody's service gets nothing.
        self.run_as("root", "mv", "/run/mios/settings/1000", "/run/mios/settings/away")
        fake = subprocess.Popen(["podman", "exec", "--user", "two", self.name, "timeout", "20", "python3", "-c",
                                 "import os, socket; s = socket.socket(socket.AF_UNIX); s.bind('/run/mios/settings/1000'); os.chmod('/run/mios/settings/1000', 0o666); "
                                 "s.listen(); print(s.accept()[0].recv(100), flush=True)"], stdout=subprocess.PIPE, text=True)
        try:
            for _ in range(20):
                if self.run_as("root", "test", "-S", "/run/mios/settings/1000").returncode == 0:
                    break
                time.sleep(0.5)
            status, _, text = self.page("one")
            self.assertEqual((status, "Another account" in text), (503, True), text)
            self.assertEqual(fake.communicate()[0], "b''\n")
        finally:
            self.run_as("root", "bash", "-c", "rm -f /run/mios/settings/1000; mv /run/mios/settings/away /run/mios/settings/1000")

    def test_what_root_takes_over_still_goes_through_the_root_helper(self):
        status, headers, text = self.page("one")
        want = tomllib.loads(text)
        self.assertIs(want["network"]["vpn"]["killswitch"], False)
        new = mios_settings.edited(text, [(("network", "vpn", "killswitch"), True), (("identity", "default_password"), "a-new-one")])
        self.assertEqual(self.page("one", "-H", "Content-Type: application/json", "-H", "Expect:", "-H", "If-Match: " + headers["etag"],
                                   "--data-binary", "@-", text=json.dumps({"toml": new}))[0], 200)
        self.assertEqual(self.own("one"), self.MINE)
        self.assertNotIn("a-new-one", self.portals())
        queued = tomllib.loads(self.run_as("root", "bash", "-c", "cat /run/mios/credential-inbox/*.toml").stdout)
        self.assertEqual((queued["network"]["vpn"]["killswitch"], queued["identity"]["default_password"], len(queued["request"]["proof"])), (True, "a-new-one", 64))
        self.assertIs(tomllib.loads(self.page("one")[2])["network"]["vpn"]["killswitch"], True)     # the page shows what was saved
        # Saved together with a value of the person's own file, root still takes it over: the save is no edit by hand.
        status, headers, text = self.page("one")
        new = mios_settings.edited(text, [(("tailscale", "serve", "enabled"), False), (("user", "name"), "Anna-Two")])
        self.assertEqual(self.page("one", "-H", "Content-Type: application/json", "-H", "Expect:", "-H", "If-Match: " + headers["etag"],
                                   "--data-binary", "@-", text=json.dumps({"toml": new}))[0], 200)
        merged = self.run_as("root", "env", "PYTHONPATH=/usr/lib/mios", "python3", "-c",
                             "import mios_credentials, mios_toml; mios_credentials.ingest_inbox(mios_toml.load_host(), print)")
        mine = tomllib.loads(self.own("one"))
        self.assertEqual((mine["network"]["vpn"]["killswitch"], mine["tailscale"]["serve"]["enabled"], mine["user"]["name"]),
                         (True, False, "Anna-Two"), merged.stdout + merged.stderr)
        self.assertEqual(self.run_as("root", "ls", "/run/mios/credential-inbox").stdout, "")
        # The keys that may sign in are not changed on this page, by nobody, also not by the owner: root takes them only from
        # the owner's own file as the owner wrote it.
        for who in ("two", "one"):
            before = self.own(who)
            status, headers, text = self.page(who)
            new = mios_settings.edited(text, [(("auth", "existing_ssh_key"), "ssh-ed25519 AAAA " + who)])
            answer = self.page(who, "-H", "Content-Type: application/json", "-H", "Expect:", "-H", "If-Match: " + headers["etag"],
                               "--data-binary", "@-", text=json.dumps({"toml": new}))
            self.assertEqual((answer[0], "keys that may sign in" in answer[2]), (422, True), answer[2])
            self.assertEqual((self.run_as("root", "ls", "/run/mios/credential-inbox").stdout, self.own(who)), ("", before))
        self.assertNotIn("AAAA", self.portals())


if __name__ == "__main__":
    unittest.main()
