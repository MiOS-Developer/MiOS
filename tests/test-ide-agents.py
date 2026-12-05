#!/usr/bin/env python3
# AI-hint: The IDE agent payload ([ide.agents], [ide.extensions], `mios-gen ide-agents`, the mios-ide-agents hook):
#   1. catalog selection: "*" carries every [agent_cli].tools row in catalog order; a user-tier name list or exclude
#      narrows it, and a name the catalog lacks is refused.
#   2. installer dry-run planning: every package-carrying row installs its package once at the declared channel, every
#      step writes under the prefix only, a dry run writes nothing, and a run against stand-in package managers lands the
#      executables in the prefix, skips them on the next start and refreshes them with --update.
#   3. extension list rendering: the list follows the selection, every catalog row is an extension's agent or says why
#      it runs from the terminal, and the install goes through the IDE's own CLI (missing ones; all with --force on update).
#   4. env projection: the prefix leads PATH, the declared MIOS_* names carry the resolver's values (the caller's win),
#      each row's own settings reach the terminal, nothing credential-shaped is exported, and `start` prepares private
#      sign-in directories, projects the local agent against the SSOT endpoint and model, and runs the IDE command.
# Binary under test: MIOS_GEN (default /usr/bin/mios-gen); a binary without the verb fails the contract.
# AI-related: tools/native/mios-gen/src/ide_agents.rs, usr/libexec/mios/mios-ide-agents, usr/libexec/mios/mios-mcp-server,
# usr/share/mios/mios.toml [agent_cli] [ide.agents] [ide.extensions], usr/share/mios/reference/env-baseline.txt
"""IDE agent payload contract tests."""

from __future__ import annotations

import json
import os
import re
import shlex
import stat
import subprocess
import tempfile
import tomllib
import unittest

ROOT = os.path.normpath(os.path.join(os.path.dirname(os.path.abspath(__file__)), ".."))
SSOT = os.path.join(ROOT, "usr", "share", "mios", "mios.toml")
BASELINE = os.path.join(ROOT, "usr", "share", "mios", "reference", "env-baseline.txt")
HOOK = os.path.join(ROOT, "usr", "libexec", "mios", "mios-ide-agents")
MCP = os.path.join(ROOT, "usr", "libexec", "mios", "mios-mcp-server")
GEN = os.environ.get("MIOS_GEN", "/usr/bin/mios-gen")
CREDENTIAL = re.compile(r"KEY|TOKEN|SECRET|PASSW|CREDENTIAL")


def ssot():
    with open(SSOT, "rb") as f:
        return tomllib.load(f)


def baseline():
    values = {}
    with open(BASELINE, encoding="utf-8") as f:
        for line in f:
            name, sep, value = line.rstrip("\n").partition("=")
            if sep:
                values[name] = value
    return values


def toml_value(value):
    if isinstance(value, bool):
        return "true" if value else "false"
    if isinstance(value, (list, tuple)):
        return "[" + ", ".join(toml_value(v) for v in value) + "]"
    return json.dumps(value)


class Harness(unittest.TestCase):
    def setUp(self):
        self.data = ssot()
        self.catalog = [row["name"] for row in self.data["agent_cli"]["tools"]]
        self.tmp = tempfile.TemporaryDirectory()
        self.addCleanup(self.tmp.cleanup)
        self.home = os.path.join(self.tmp.name, "home")
        os.mkdir(self.home)
        self.bin = os.path.join(self.tmp.name, "bin")
        os.mkdir(self.bin)

    def tier(self, **tables):
        """A user tier: {'ide.agents': {...}, ...} rendered as TOML."""
        path = os.path.join(self.tmp.name, "user.toml")
        with open(path, "w", encoding="utf-8") as f:
            for table, keys in tables.items():
                f.write(f"[{table.replace('__', '.')}]\n")
                for k, v in keys.items():
                    f.write(f"{k} = {toml_value(v)}\n")
        return path

    def run_gen(self, *args, user=None, extra_env=None, stdin=subprocess.DEVNULL, command=None):
        env = {k: v for k, v in os.environ.items() if not k.startswith("MIOS_")}
        env.update(HOME=self.home, XDG_CONFIG_HOME=os.path.join(self.home, ".config"),
                   PATH=self.bin + os.pathsep + os.environ.get("PATH", ""),
                   MIOS_HOST_TOML=os.path.join(self.tmp.name, "absent-host.toml"),
                   MIOS_HOST_TOML_D=os.path.join(self.tmp.name, "absent-host.d"),
                   MIOS_USER_TOML=user or os.path.join(self.tmp.name, "absent-user.toml"),
                   MIOS_USER_TOML_D=os.path.join(self.tmp.name, "absent-user.d"))
        env.update(extra_env or {})
        cmd = [GEN, "ide-agents", *args, "--root", ROOT, "--runtime"]
        if command:
            cmd += ["--", *command]
        return subprocess.run(cmd, capture_output=True, text=True, env=env, stdin=stdin, timeout=120)

    def plan(self, *args, user=None):
        out = self.run_gen("plan", *args, user=user)
        self.assertEqual(out.returncode, 0, out.stderr)
        return json.loads(out.stdout)

    def exports(self, out):
        self.assertEqual(out.returncode, 0, out.stderr)
        values = {}
        for line in out.stdout.splitlines():
            self.assertTrue(line.startswith("export "), line)
            name, _, value = line[len("export "):].partition("=")
            values[name] = shlex.split(value)[0] if value else ""
        return values

    def stand_in(self, name, body):
        path = os.path.join(self.bin, name)
        with open(path, "w", encoding="utf-8") as f:
            f.write("#!/usr/bin/env python3\n" + body)
        os.chmod(path, 0o755)
        return path


@unittest.skipUnless(os.access(GEN, os.X_OK), f"{GEN} not available")
class Contract(Harness):
    def test_the_verb_exists_and_the_vendor_ssot_checks(self):
        self.assertEqual(subprocess.run([GEN, "ide-agents", "--help"], capture_output=True).returncode, 0)
        out = subprocess.run([GEN, "ide-agents", "check", "--root", ROOT], capture_output=True, text=True)
        self.assertEqual(out.returncode, 0, out.stderr)
        calls = [c["args"] for s in self.data["generation"]["sync"]["steps"] for c in s.get("calls", [])
                 if c.get("tool") == "mios-gen" and c.get("args", [None])[0] == "ide-agents"]
        self.assertEqual(calls, [["ide-agents", "check", "--root", "{root}"]])

    def test_the_hook_and_the_update_verb_route_to_it(self):
        self.assertEqual(subprocess.run(["bash", "-n", HOOK]).returncode, 0)
        self.assertTrue(os.access(HOOK, os.X_OK))
        with open(HOOK, encoding="utf-8") as f:
            self.assertIn('ide-agents "$verb" --root "$root" --runtime "$@"', f.read())
        with open(MCP, encoding="utf-8") as f:
            self.assertRegex(f.read(), r'"/usr/libexec/mios/mios-gen",\s*"ide-agents",\s*"update"')


class HookRoot(unittest.TestCase):
    """In the IDE container the hook runs the host's mios-gen on the host's deployed root (MIOS_IDE_ROOT)."""

    def tree(self, with_ssot=True):
        tree = tempfile.mkdtemp(prefix="mios-ide-root-")
        self.addCleanup(lambda: subprocess.run(["rm", "-rf", tree]))
        os.makedirs(os.path.join(tree, "usr/bin"))
        os.makedirs(os.path.join(tree, "usr/share/mios"))
        if with_ssot:
            open(os.path.join(tree, "usr/share/mios/mios.toml"), "w").close()
        gen = os.path.join(tree, "usr/bin/mios-gen")
        with open(gen, "w", encoding="utf-8") as f:
            f.write('#!/bin/sh\nprintf "%s\\n" "$0" "$@"\n')
        os.chmod(gen, 0o755)
        return tree

    def test_the_mounted_root_serves_the_hook(self):
        tree = self.tree()
        out = subprocess.run([HOOK, "check"], capture_output=True, text=True, env={**os.environ, "MIOS_IDE_ROOT": tree})
        self.assertEqual(out.returncode, 0, out.stderr)
        self.assertEqual(out.stdout.split("\n")[:5], [os.path.join(tree, "usr/bin/mios-gen"), "ide-agents", "check", "--root", tree])

    def test_a_mount_without_an_ssot_is_not_taken_for_a_root(self):
        tree = self.tree(with_ssot=False)
        out = subprocess.run([HOOK, "check"], capture_output=True, text=True, env={**os.environ, "MIOS_IDE_ROOT": tree})
        self.assertNotIn(os.path.join(tree, "usr/bin/mios-gen"), out.stdout)

    def test_the_ide_still_starts_when_the_hosts_mios_gen_cannot_run(self):
        tree = self.tree()
        # A program the kernel refuses to run (as an execution policy or another architecture would).
        with open(os.path.join(tree, "usr/bin/mios-gen"), "wb") as f:
            f.write(b"\x7fELF not a program")
        out = subprocess.run([HOOK, "start", "--", "/bin/echo", "the IDE"], capture_output=True, text=True,
                             env={**os.environ, "MIOS_IDE_ROOT": tree})
        self.assertEqual(out.returncode, 0, out.stderr)
        self.assertEqual(out.stdout, "the IDE\n")
        self.assertIn("cannot run here", out.stderr)


@unittest.skipUnless(os.access(GEN, os.X_OK), f"{GEN} not available")
class Selection(Harness):
    def test_star_carries_every_catalog_row_in_order(self):
        self.assertEqual(self.data["ide"]["agents"]["tools"], ["*"])
        self.assertEqual(self.data["ide"]["agents"]["exclude"], [])
        self.assertEqual([r["name"] for r in self.plan()["rows"]], self.catalog)

    def test_names_and_exclude_narrow_the_selection(self):
        pick = [self.catalog[2], self.catalog[0]]
        rows = self.plan(user=self.tier(ide__agents={"tools": pick}))["rows"]
        self.assertEqual([r["name"] for r in rows], [self.catalog[0], self.catalog[2]])
        rows = self.plan(user=self.tier(ide__agents={"exclude": [self.catalog[0]]}))["rows"]
        self.assertEqual([r["name"] for r in rows], self.catalog[1:])

    def test_a_name_outside_the_catalog_is_refused(self):
        out = self.run_gen("plan", user=self.tier(ide__agents={"tools": ["mios-no-such-row"]}))
        self.assertNotEqual(out.returncode, 0)
        self.assertIn("mios-no-such-row", out.stderr)


@unittest.skipUnless(os.access(GEN, os.X_OK), f"{GEN} not available")
class Planning(Harness):
    def test_each_package_installs_once_at_the_channel(self):
        plan = self.plan("--update")
        channel = self.data["ide"]["agents"]["channel"]
        npm = [s for s in plan["steps"] if s["method"] == "npm"]
        packages = []
        for row in self.data["agent_cli"]["tools"]:
            if row.get("package") and row["kind"] in ("npm", "cloud"):
                if row["package"] not in packages:
                    packages.append(row["package"])
        self.assertEqual([s["argv"][0][-1] for s in npm], [f"{p}@{channel}" for p in packages])
        for step in npm:
            owners = {r["name"] for r in self.data["agent_cli"]["tools"] if f'{r.get("package")}@{channel}' == step["argv"][0][-1]}
            self.assertEqual(set(step["rows"]), owners)

    def test_every_step_writes_under_the_prefix_only(self):
        plan = self.plan("--update")
        prefix = plan["prefix"]
        self.assertEqual(prefix, baseline()["MIOS_IDE_AGENTS_PREFIX"])
        self.assertEqual(plan["path"], [f"{prefix}/npm/bin", f"{prefix}/bin", f"{prefix}/native"])
        for step in plan["steps"]:
            for argv in step["argv"]:
                for i, arg in enumerate(argv):
                    if arg in ("--prefix", "--dir"):
                        self.assertTrue(argv[i + 1].startswith(prefix + "/"), argv)
                    self.assertFalse(arg.startswith("/usr/"), argv)
            for name, value in step["env"].items():
                if name.endswith("_DIR") or name.endswith("_cache"):
                    self.assertTrue(value.startswith(prefix + "/"), (name, value))
        for row in plan["rows"]:
            self.assertIn(row["method"], ("npm", "uv-tool", "script", "image"))
            if row["method"] != "image":
                self.assertTrue(row["bin"].startswith(prefix + "/"), row)

    def test_a_dry_run_writes_nothing(self):
        prefix = os.path.join(self.tmp.name, "prefix")
        os.mkdir(prefix)
        user = self.tier(ide__agents={"prefix": prefix})
        out = self.run_gen("install", "--dry-run", "--update", user=user)
        self.assertEqual(out.returncode, 0, out.stderr)
        self.assertEqual(json.loads(out.stdout), self.plan("--update", user=user))
        self.assertEqual(os.listdir(prefix), [])

    @unittest.skipIf(os.geteuid() == 0, "the installer refuses root by design")
    def test_a_run_lands_executables_skips_them_next_start_and_refreshes_on_update(self):
        prefix = os.path.join(self.tmp.name, "prefix")
        os.mkdir(prefix)
        rows = [r for r in self.data["agent_cli"]["tools"] if r["kind"] == "npm"]
        commands = {r["package"]: r["launch_template"].split()[0] for r in rows}
        log = os.path.join(self.tmp.name, "npm.log")
        self.stand_in("npm", f"""import json, os, sys
args = sys.argv[1:]
with open({log!r}, "a") as f:
    f.write(json.dumps(args) + "\\n")
root = args[args.index("--prefix") + 1]
package = args[-1].rsplit("@", 1)[0]
os.makedirs(os.path.join(root, "bin"), exist_ok=True)
target = os.path.join(root, "bin", {json.dumps(commands)}[package])
with open(target, "w") as f:
    f.write("#!/bin/sh\\necho stand-in\\n")
os.chmod(target, 0o755)
""")
        user = self.tier(ide__agents={"prefix": prefix, "tools": [r["name"] for r in rows]})

        def calls():
            if not os.path.exists(log):
                return []
            with open(log, encoding="utf-8") as f:
                return [json.loads(line) for line in f]

        out = self.run_gen("install", user=user)
        self.assertEqual(out.returncode, 0, out.stderr)
        self.assertEqual(len(calls()), len(commands))
        for command in commands.values():
            self.assertTrue(os.access(os.path.join(prefix, "npm", "bin", command), os.X_OK), command)
        with open(os.path.join(prefix, ".mios", "state.json"), encoding="utf-8") as f:
            self.assertTrue(all(r["present"] for r in json.load(f)["rows"].values()))
        out = self.run_gen("install", user=user)
        self.assertEqual(out.returncode, 0, out.stderr)
        self.assertEqual(len(calls()), len(commands), "a present CLI was reinstalled without --update")
        out = self.run_gen("install", "--update", user=user)
        self.assertEqual(out.returncode, 0, out.stderr)
        self.assertEqual(len(calls()), 2 * len(commands))

    def test_update_waits_for_the_operators_ok(self):
        out = self.run_gen("update")
        self.assertEqual(out.returncode, 2, out.stdout + out.stderr)
        self.assertIn("operator's OK", out.stderr)
        out = self.run_gen("update", "--dry-run")
        self.assertEqual(out.returncode, 0, out.stderr)
        self.assertEqual(json.loads(out.stdout)["mode"], "update")


@unittest.skipUnless(os.access(GEN, os.X_OK), f"{GEN} not available")
class Extensions(Harness):
    def ids(self, user=None):
        out = self.run_gen("extensions", user=user)
        self.assertEqual(out.returncode, 0, out.stderr)
        return out.stdout.split()

    def test_the_list_follows_the_selection(self):
        declared = self.data["ide"]["extensions"]["install"]
        # The IDE's own tools come after the agents' extensions, whatever agents it carries.
        tools = [t["id"] for t in self.data["ide"]["extensions"].get("tools", [])]
        self.assertEqual(self.ids(), [e["id"] for e in declared] + tools)
        dropped = declared[0]["agent"]
        user = self.tier(ide__agents={"exclude": [dropped]})
        self.assertEqual(self.ids(user), [e["id"] for e in declared if e["agent"] != dropped] + tools)
        self.assertEqual(self.ids(self.tier(ide__agents={"enabled": False})), tools)
        self.assertEqual(self.ids(self.tier(ide__extensions={"enabled": False})), [])

    def test_every_catalog_row_is_served_or_explains_why_not(self):
        table = self.data["ide"]["extensions"]
        served = {e["agent"] for e in table["install"]}
        terminal = [t["agent"] for t in table["terminal_only"]]
        self.assertEqual(len(terminal), len(set(terminal)))
        self.assertFalse(served & set(terminal))
        self.assertEqual(served | set(terminal), set(self.catalog))
        self.assertTrue(all(t["reason"].strip() for t in table["terminal_only"]))
        for e in table["install"]:
            self.assertRegex(e["id"], r"^[A-Za-z0-9][A-Za-z0-9-]*\.[A-Za-z0-9][A-Za-z0-9._-]*$")

    def test_the_install_goes_through_the_ide_cli(self):
        table = self.data["ide"]["extensions"]
        declared = [e["id"] for e in table["install"]] + [t["id"] for t in table.get("tools", [])]
        log = os.path.join(self.tmp.name, "cli.log")
        self.stand_in(self.data["ide"]["extensions"]["cli"], f"""import json, sys
if sys.argv[1:] == ["--list-extensions"]:
    print({declared[0]!r}.upper())
    sys.exit(0)
with open({log!r}, "a") as f:
    f.write(json.dumps(sys.argv[1:]) + "\\n")
""")
        out = self.run_gen("extensions", "--install")
        self.assertEqual(out.returncode, 0, out.stderr)
        out = self.run_gen("extensions", "--install", "--update")
        self.assertEqual(out.returncode, 0, out.stderr)
        with open(log, encoding="utf-8") as f:
            missing, newest = [json.loads(line) for line in f]
        self.assertEqual(missing, [a for i in declared[1:] for a in ("--install-extension", i)])
        self.assertEqual(newest, [a for i in declared for a in ("--install-extension", i)] + ["--force"])


@unittest.skipUnless(os.access(GEN, os.X_OK), f"{GEN} not available")
class Environment(Harness):
    def test_the_prefix_leads_path_and_names_carry_resolver_values(self):
        values = self.exports(self.run_gen("env"))
        base = baseline()
        prefix = base["MIOS_IDE_AGENTS_PREFIX"]
        self.assertTrue(values["PATH"].startswith(f"{prefix}/npm/bin:{prefix}/bin:{prefix}/native:"), values["PATH"])
        self.assertTrue(values["PATH"].endswith(os.environ.get("PATH", "")))
        for name in self.data["ide"]["agents"]["export"]:
            self.assertEqual(values[name], base[name], name)
        endpoint = "http://127.0.0.1:9/v1"
        values = self.exports(self.run_gen("env", extra_env={"MIOS_AI_ENDPOINT": endpoint}))
        self.assertEqual(values["MIOS_AI_ENDPOINT"], endpoint)

    def test_row_settings_reach_the_terminal_and_nothing_credential_shaped_does(self):
        values = self.exports(self.run_gen("env"))
        settings = {}
        for row in self.data["agent_cli"]["tools"]:
            settings.update(row.get("env", {}))
        self.assertTrue(settings, "no catalog row declares its own settings")
        for name, value in settings.items():
            self.assertEqual(values.get(name), value, name)
        self.assertFalse([n for n in values if CREDENTIAL.search(n)])
        values = self.exports(self.run_gen("env", user=self.tier(ide__agents={"enabled": False})))
        self.assertEqual(values, {})

    def test_start_prepares_the_home_projects_the_local_agent_and_runs_the_ide(self):
        local = self.data["ide"]["agents"]["local"]
        self.assertTrue(local, "no catalog row is preconfigured against the local endpoint")
        record = os.path.join(self.tmp.name, "projection.json")
        projector = self.stand_in("ai-config", f"""import json, os, sys
config = json.load(sys.stdin)
config["provider"] = {{"local": {{"options": {{"baseURL": os.environ["MIOS_AI_ENDPOINT"]}}}}}}
config["model"] = "local/" + os.environ["MIOS_AI_GATEWAY_MODEL"]
with open({record!r}, "a") as f:
    f.write(json.dumps({{"argv": sys.argv[1:], "endpoint": os.environ["MIOS_AI_ENDPOINT"],
                        "model": os.environ["MIOS_AI_GATEWAY_MODEL"]}}) + "\\n")
print(json.dumps(config))
""")
        user = self.tier(ide__agents={"prefix": os.path.join(self.tmp.name, "absent-prefix"),
                                      "install_on_first_start": False},
                         ide__extensions={"enabled": False})
        seen = os.path.join(self.tmp.name, "ide-env.json")
        out = self.run_gen("start", "--home", self.home, "--ai-config", projector, user=user,
                           command=["python3", "-c", "import json,os,sys; json.dump(dict(os.environ), open(sys.argv[1], 'w'))", seen])
        self.assertEqual(out.returncode, 0, out.stderr)
        for row, paths in self.data["ide"]["agents"]["state"].items():
            for entry in paths:
                if entry.endswith("/"):
                    mode = stat.S_IMODE(os.stat(os.path.join(self.home, entry)).st_mode)
                    self.assertEqual(mode, 0o700, entry)
        base = baseline()
        with open(record, encoding="utf-8") as f:
            projections = [json.loads(line) for line in f]
        self.assertEqual(sorted(p["argv"][-1] for p in projections), sorted(local.values()))
        for p in projections:
            self.assertEqual((p["endpoint"], p["model"]), (base["MIOS_AI_ENDPOINT"], base["MIOS_AI_AGENT_MODEL"]))
        for name in local:
            client = os.path.join(self.home, self.data["agent_cli"]["interaction"]["clients"][name]["path"])
            self.assertEqual(stat.S_IMODE(os.stat(client).st_mode), 0o600)
            with open(client, encoding="utf-8") as f:
                self.assertEqual(json.load(f)["provider"]["local"]["options"]["baseURL"], base["MIOS_AI_ENDPOINT"])
        with open(seen, encoding="utf-8") as f:
            ide = json.load(f)
        self.assertTrue(ide["PATH"].startswith(os.path.join(self.tmp.name, "absent-prefix", "npm", "bin") + ":"))
        self.assertEqual(ide["MIOS_AI_ENDPOINT"], base["MIOS_AI_ENDPOINT"])


if __name__ == "__main__":
    unittest.main()
