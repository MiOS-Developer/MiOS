#!/usr/bin/env python3
"""Local image builds hand a caller's GitHub token to the bake as the optional mios_github_token secret.

The bake's GitHub API calls (release metadata and the sha256 digests it verifies downloads against)
share an anonymous 60-requests-per-hour limit per IP. Once that runs out, every later fetch fails and
the build stops. CI passes GITHUB_TOKEN as a build secret. These tests hold the local build entry
points (`just build`/`build-logged`/`build-verbose`, and mios-build-driver behind `mios build`) to the
same contract, running the real snippet text from each file:

- a GITHUB_TOKEN (or GH_TOKEN) becomes `--secret id=mios_github_token,...`, never a build argument;
- with neither set, no secret flag is added, and an unset token never makes podman fail;
- the driver writes the token to a private 0600 file (sudo drops the environment) and logs no value.
"""

import os
import pathlib
import re
import shutil
import stat
import subprocess
import tempfile
import tomllib
import unittest

ROOT = os.environ.get("MIOS_TEST_ROOT") or os.path.normpath(
    os.path.join(os.path.dirname(os.path.abspath(__file__)), "..")
)
TOKEN = "ghs_TESTTOKEN0123456789"


def read(rel):
    with open(os.path.join(ROOT, rel), encoding="utf-8") as f:
        return f.read()


def recipes(justfile):
    """name -> body of every Justfile recipe that runs the image bake with its build secrets."""
    out, name, body = {}, None, []
    for line in justfile.splitlines():
        m = re.match(r"^([A-Za-z][\w-]*)\s*:", line)
        if m and not line.startswith((" ", "\t")):
            if name:
                out[name] = "\n".join(body)
            name, body = m.group(1), []
        elif name:
            body.append(line)
    if name:
        out[name] = "\n".join(body)
    return {k: v for k, v in out.items() if '_gh_tok="' in v and "podman build" in v}


class ImageName(unittest.TestCase):
    """The registry does not redirect the name the image had before the repository moved."""

    def test_just_publishes_to_the_name_in_the_toml(self):
        if not shutil.which("just"):
            self.skipTest("just is not installed")
        env = {k: v for k, v in os.environ.items() if not k.startswith("MIOS_")}
        result = subprocess.run(["just", "--evaluate", "IMAGE_NAME"], cwd=ROOT, env=env, capture_output=True, text=True)
        self.assertEqual(result.stdout.strip(), tomllib.loads(read("usr/share/mios/mios.toml"))["image"]["name"], result.stderr)

    def test_no_program_or_setting_falls_back_to_the_old_name(self):
        tracked = subprocess.run(["git", "ls-files", "-z", "--", "Justfile", ".env.mios", "llms.txt", "automation/*.sh",
                                  "installation", "etc/mios", "usr/libexec/mios", "usr/lib/mios/tools", "usr/share/mios/*.toml"],
                                 cwd=ROOT, capture_output=True, text=True, check=True).stdout.split("\0")
        self.assertGreater(len(tracked), 100)
        old = [f for f in filter(None, tracked) if os.path.isfile(os.path.join(ROOT, f))
               and re.search(rb"ghcr\.io/mios-dev/mios(?![-\w])", pathlib.Path(ROOT, f).read_bytes())]
        self.assertEqual(old, [])


def env_without_tokens(**extra):
    env = {k: v for k, v in os.environ.items() if k not in ("GITHUB_TOKEN", "GH_TOKEN")}
    env.update(extra)
    return env


class JustfileBuilds(unittest.TestCase):
    def setUp(self):
        self.recipes = recipes(read("Justfile"))

    def test_every_credential_build_recipe_is_covered(self):
        self.assertEqual(sorted(self.recipes), ["build", "build-logged", "build-verbose"])

    def snippet(self, body):
        lines = [l.strip().rstrip("\\").strip() for l in body.splitlines()]
        start = next(i for i, l in enumerate(lines) if l.startswith('_gh_tok="'))
        return "\n".join(lines[start : start + 2])

    def run_snippet(self, body, env):
        script = (
            self.snippet(body)
            + '\nprintf "%s|%s|%s" "$_gh_secret" "${GITHUB_TOKEN-}" "${_gh_tok-unset}"\n'
        )
        return subprocess.run(
            ["sh", "-c", script], env=env, capture_output=True, text=True, check=True
        ).stdout

    def test_token_becomes_the_build_secret(self):
        for name, body in self.recipes.items():
            with self.subTest(recipe=name):
                out = self.run_snippet(body, env_without_tokens(GITHUB_TOKEN=TOKEN))
                self.assertEqual(
                    out, f"--secret id=mios_github_token,env=GITHUB_TOKEN|{TOKEN}|unset"
                )
                # GH_TOKEN alone is exported under the name the secret reads
                out = self.run_snippet(body, env_without_tokens(GH_TOKEN=TOKEN))
                self.assertEqual(
                    out, f"--secret id=mios_github_token,env=GITHUB_TOKEN|{TOKEN}|unset"
                )

    def test_the_people_of_an_image_become_a_build_secret(self):
        for name, body in self.recipes.items():
            lines = [l.strip().rstrip("\\").strip() for l in body.splitlines()]
            start = next(i for i, l in enumerate(lines) if l.startswith("MIOS_PEOPLE="))
            for people, want in (("[]", "|[]| --secret id=mios_people,env=MIOS_PEOPLE"), ("", "||")):
                script = f'python3() {{ printf "%s" "{people}"; }}\n' + "\n".join(lines[start : start + 2]) + \
                    '\nprintf "|%s|%s" "$MIOS_PEOPLE" "$_gh_secret"\n'
                with self.subTest(recipe=name, people=people):
                    self.assertEqual(subprocess.run(["sh", "-c", script], capture_output=True, text=True, check=True).stdout, want)

    def test_no_token_adds_no_secret(self):
        for name, body in self.recipes.items():
            with self.subTest(recipe=name):
                self.assertEqual(self.run_snippet(body, env_without_tokens()), "||unset")

    def test_podman_build_carries_the_secret_and_no_token_build_arg(self):
        for name, body in self.recipes.items():
            with self.subTest(recipe=name):
                build = body[body.index("podman build") :]
                build = build[: build.index("-t {{LOCAL}}")]
                self.assertIn("$_gh_secret", build)
                self.assertNotIn("mios_user_password_hash", build)  # images bake no password
                self.assertNotRegex(build, r"build-arg[^\n]*(GITHUB|GH)_TOKEN")
                self.assertLess(body.index("_gh_secret="), body.index("podman build"))


class BuildDriver(unittest.TestCase):
    def setUp(self):
        self.src = read("usr/libexec/mios/mios-build-driver")

    def block(self):
        start = self.src.index("_gh_secret=()")
        end = self.src.index("unset _gh_tok", start) + len("unset _gh_tok")
        return self.src[start:end]

    def run_block(self, env):
        with tempfile.TemporaryDirectory() as d:
            script = (
                '_log() { echo "[log] $*"; }\n_secret_dir="$1"\n'
                + self.block()
                + '\nprintf "ARGS:%s\\n" "${_gh_secret[*]-}"\nprintf "TOK:%s\\n" "${_gh_tok-unset}"\n'
            )
            r = subprocess.run(
                ["bash", "-c", script, "drv", d],
                env=env,
                capture_output=True,
                text=True,
                check=True,
            )
            f = os.path.join(d, "mios_github_token")
            content = mode = None
            if os.path.exists(f):
                content = open(f).read()
                mode = stat.S_IMODE(os.stat(f).st_mode)
            return r.stdout, d, content, mode

    def test_token_reaches_podman_through_a_private_file(self):
        for var in ("GITHUB_TOKEN", "GH_TOKEN"):
            with self.subTest(var=var):
                out, d, content, mode = self.run_block(env_without_tokens(**{var: TOKEN}))
                self.assertIn(f"ARGS:--secret id=mios_github_token,src={d}/mios_github_token", out)
                self.assertEqual(content, TOKEN)
                self.assertEqual(mode, 0o600)
                self.assertIn("TOK:unset", out)
                # the log names the mechanism, never the value
                self.assertIn("authenticated", out)
                self.assertNotIn(TOKEN, out.replace(f"{d}/mios_github_token", ""))

    def test_podman_gets_every_input_the_containerfile_requires(self):
        """`mios build` named no base image, no Portal browser and no signing key, and on an installed
        machine its context had no .git: podman refused every build."""
        snippet = self.src[self.src.index('BUILD_CTX="$MIOS_REPO"') : self.src.index('rm -rf "$_secret_dir"\n')]
        with tempfile.TemporaryDirectory() as d:
            repo, work = os.path.join(d, "root"), os.path.join(d, "work")
            files = {
                "usr/libexec/mios/mios-toml-get": "#!/bin/sh\necho registry.example/base:1\n",
                "tools/stage-portal.sh": 'mkdir "$(dirname "$0")/../.staged-portal"\n',
                "usr/lib/mios/mios_access.py": "print([])\n",  # the people this image carries
                "bin/sudo": '#!/bin/bash\n[ "$1" = podman ] || exec "$@"\n'
                            'ls -d .git .staged-portal Containerfile && printf "%s\\n" "$@" > "$SEEN"\n',
                "bin/podman": "#!/bin/sh\n",
                "Containerfile": "ARG BASE_IMAGE\n",
            }
            for name, text in files.items():
                path = os.path.join(repo, name)
                os.makedirs(os.path.dirname(path), exist_ok=True)
                with open(path, "w") as f:
                    f.write(text)
                os.chmod(path, 0o755)
            git = ["git", "-C", repo, "-c", "user.name=MiOS", "-c", "user.email=mios@example.invalid"]
            for args in (["init", "-q"], ["add", "."], ["commit", "-qm", "fixture"]):
                subprocess.run(git + args, check=True)
            os.mkdir(work)
            script = (
                "set -euo pipefail\n_log() { :; }; _fail() { echo \"FATAL: $*\" >&2; exit 1; }\n"
                + snippet.replace('"$MIOS_REPO" = "/"', '"$MIOS_REPO" = "$ROOT"').replace("file:///", "file://$ROOT")
                .replace("/etc/mios", "$ROOT/no-host-settings").replace("/usr/libexec/mios/materialize", "/nonexistent/m")
            )
            for source in (repo, os.path.join(work, "clone")):
                if source != repo:
                    subprocess.run(["git", "clone", "-q", repo, source], check=True)
                seen = os.path.join(d, "seen")
                env = env_without_tokens(PATH=f"{repo}/bin:{os.environ['PATH']}", ROOT=repo, MIOS_REPO=source,
                                         WORKDIR=work, LOG_FILE=os.path.join(d, "log"), SEEN=seen,
                                         MIOS_USER_PASSWORD_HASH="x", MIOS_RPM_SIGNING_KEY_FILE="/key")
                env.pop("MIOS_BASE_IMAGE", None)
                r = subprocess.run(["bash", "-c", script, "/nonexistent/driver"], env=env, capture_output=True, text=True, cwd=d)
                self.assertEqual(r.returncode, 0, r.stdout + r.stderr)
                with open(seen) as f:
                    args = f.read().splitlines()
                os.unlink(seen)
                self.assertIn("BASE_IMAGE=registry.example/base:1", args)
                self.assertIn("id=mios_rpm_signing_key,src=/key", args)
                self.assertTrue(any(arg.startswith("id=mios_people,src=") for arg in args), args)

    def test_the_image_keeps_the_people(self):
        stage = read("automation/11-user.sh")
        stage = stage[stage.index("if [[ -s /run/secrets/mios_people") :].split("\nfi\n", 1)[0] + "\nfi\n"
        self.assertIn("--mount=type=secret,id=mios_people,required=false", read("Containerfile"))
        with tempfile.TemporaryDirectory() as d:
            for people in ("", "[]"):
                with open(f"{d}/mios_people", "w") as f:
                    f.write(people)
                script = stage.replace("/run/secrets", d).replace("/usr/share", f"{d}/share")
                subprocess.run(["bash", "-euc", script], check=True)
                self.assertEqual(os.path.exists(f"{d}/share/mios/access/people.json"), bool(people))

    def test_mios_build_uses_the_driver(self):
        """Its own podman call named no base image, so it could never build."""
        with tempfile.TemporaryDirectory() as d:
            for name in ("driver", "podman", "bootc"):
                with open(os.path.join(d, name), "w") as f:
                    f.write(f'#!/bin/sh\necho {name} "$@" $MIOS_NO_PULL$MIOS_SKIP_BIB >> {d}/calls\n')
                os.chmod(os.path.join(d, name), 0o755)
            script = read("usr/bin/mios-build").replace("$EUID -ne 0", "1 -eq 0").replace(
                "/usr/libexec/mios/mios-build-driver", f"{d}/driver")
            subprocess.run(["bash", "-c", script, "mios-build", "--tag", "localhost/x:1"], check=True,
                           env=env_without_tokens(PATH=f"{d}:{os.environ['PATH']}"), capture_output=True)
            with open(os.path.join(d, "calls")) as f:
                self.assertEqual(f.read().splitlines(), [
                    "driver 11", "podman tag localhost/mios:latest localhost/x:1",
                    "bootc switch --transport containers-storage localhost/x:1"])

    def test_no_token_adds_no_secret_and_says_so(self):
        out, _d, content, _mode = self.run_block(env_without_tokens())
        self.assertIn("ARGS:\n", out)
        self.assertIsNone(content)
        self.assertIn("unauthenticated", out)

    def test_podman_build_carries_the_secret(self):
        build = self.src[self.src.index("sudo podman build") :]
        build = build[: build.index("-t localhost/mios:latest")]
        self.assertIn('"${_gh_secret[@]}"', build)
        self.assertLess(self.src.index("_gh_secret=()"), self.src.index("sudo podman build"))


if __name__ == "__main__":
    unittest.main()
