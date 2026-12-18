#!/usr/bin/env python3
# AI-hint: Differential oracle for one mios.toml: resolves it with mios-resolver --emit=json, mios_toml.py and userenv.sh and prints every disagreement.
# AI-related: tools/native/mios-resolver/tests/differential.rs, tools/check-runtime.py, usr/lib/mios/userenv.sh, usr/lib/mios/mios_toml.py
"""usage: resolver-differential-oracle.py <mios-resolver-binary> <mios.toml>
Exit 0 and print nothing when the three resolvers agree on the MIOS_* set."""
import json, os, subprocess, sys, tempfile

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
# Layer plumbing and the shell-only listen address are not resolved values.
IGNORE = {"MIOS_PYTHON_BIN", "MIOS_TOML_RESOLVED", "MIOS_PG_BIND_ADDR", "MIOS_CONFIG_DIR", "MIOS_ROOT",
          "MIOS_TOML_ROOT", "MIOS_VENDOR_TOML", "MIOS_HOST_TOML", "MIOS_USER_TOML",
          "MIOS_VENDOR_TOML_D", "MIOS_HOST_TOML_D", "MIOS_USER_TOML_D"}


def layer_env(doc, scratch):
    env = {k: v for k, v in os.environ.items() if not k.startswith("MIOS_")}
    nope = os.path.join(scratch, "absent")
    env.update(MIOS_VENDOR_TOML=doc, MIOS_HOST_TOML=nope + ".toml", MIOS_USER_TOML=nope + "-user.toml",
               MIOS_VENDOR_TOML_D=nope + "-v.d", MIOS_HOST_TOML_D=nope + "-h.d", MIOS_USER_TOML_D=nope + "-u.d",
               MIOS_CONFIG_DIR=scratch, MIOS_ROOT=ROOT, MIOS_TOML_ROOT=ROOT,
               PYTHONPATH=os.path.join(ROOT, "usr/lib/mios"), PYTHONDONTWRITEBYTECODE="1")
    return env


def norm(d):
    return {k: v for k, v in d.items() if k.startswith("MIOS_") and k not in IGNORE and v != ""}


def main(binary, doc):
    with tempfile.TemporaryDirectory(prefix="mios-diff-") as scratch:
        env = layer_env(os.path.abspath(doc), scratch)
        bindir = os.path.join(scratch, "bin")
        os.mkdir(bindir)
        os.symlink(os.path.abspath(binary), os.path.join(bindir, "mios-resolver"))
        native = json.loads(subprocess.check_output([binary, "--emit=json"], env=env, cwd=scratch))["exports"]
        penv = dict(env, MIOS_RESOLVER_NATIVE="0")
        py = json.loads(subprocess.check_output(
            [sys.executable, "-c", "import json,mios_toml as m;m.clear_cache();print(json.dumps(m.emit_exports()))"],
            env=penv, cwd=scratch))
        benv = dict(env, PATH=bindir + os.pathsep + env.get("PATH", ""))
        dump = "source %s/usr/lib/mios/userenv.sh >/dev/null && env -0" % ROOT
        raw = subprocess.check_output(["bash", "-c", dump], env=benv, cwd=scratch, stderr=subprocess.DEVNULL)
        sh = dict(p.split("=", 1) for p in raw.decode().split("\0") if "=" in p)
    if os.environ.get("MIOS_ORACLE_PLANT"):  # negative control: one resolver gains a value
        sh["MIOS_PLANTED"] = "1"
    sets = {"mios-resolver": norm(native), "mios_toml.py": norm(py), "userenv.sh": norm(sh)}
    bad = []
    for k in sorted(set().union(*sets.values())):
        vals = {n: s.get(k) for n, s in sets.items()}
        if len(set(vals.values())) > 1:
            bad.append("%s: %s" % (k, json.dumps(vals, sort_keys=True)))
    for line in bad:
        print(line)
    return 1 if bad else 0


if __name__ == "__main__":
    sys.exit(main(*sys.argv[1:3]))
