#!/usr/bin/env python3
# AI-hint: Unit-proves the mios-new scaffolder allocates ordinals from the directory rather than from a frozen literal (Law 16; ADR-0021).
# AI-related: tools/lib/miosd.sh, src/mios-rs/mios-runtime/src/port/mios_new.rs, /usr/share/mios/mios.toml, src/mios-rs/miosd/src/main.rs, usr/share/doc/mios/adr/0021-rust-static-binary-consolidation.md
"""Destination names from ``mios-new`` and from ``miosd scaffold``.

Both halves: an ordinal moves when the listing says so; an execution-order
ordinal does not. How a listing maps to an ordinal is unit-tested in mios_new.rs.
"""
import os
import re
import shutil
import subprocess
import tempfile
import unittest

_HERE = os.path.dirname(os.path.abspath(__file__))
_ROOT = os.path.abspath(os.path.join(_HERE, "../../.."))
_SSOT = os.path.join(_ROOT, "usr/share/mios/mios.toml")
_TEMPLATES = os.path.join(_ROOT, "usr/share/mios/templates")
_LAUNCHER = os.path.join(_ROOT, "tools/lib/miosd.sh")


def _scaffolded(cmd, scratch, **env):
    """Run a scaffolder below `scratch`; the path it reports, relative to `scratch`."""
    env = dict(os.environ, MIOS_DRIFT_CHECK_ROOT=scratch, **env)
    r = subprocess.run(cmd, env=env, cwd=scratch, capture_output=True, text=True)
    if r.returncode == 127:  # no miosd is built; the message names the build command
        raise unittest.SkipTest(r.stderr.strip())
    found = re.search(r"^Scaffolded new \S+ at: (.+)$", r.stdout, re.M)
    if r.returncode != 0 or not found:
        raise AssertionError("%s: rc=%d %s%s" % (cmd, r.returncode, r.stdout, r.stderr))
    if not os.path.isfile(found.group(1)):
        raise AssertionError("reported but not written: " + found.group(1))
    return os.path.relpath(found.group(1), scratch)


def _mios_new(scratch, type_name, name, ssot=_SSOT, templates=_TEMPLATES):
    return _scaffolded(["bash", _LAUNCHER, "mios-new", type_name, name], scratch,
                       MIOS_TOML=ssot, MIOS_TOML_ROOT=scratch, MIOS_TEMPLATES_DIR=templates)


def _miosd():
    """The binary tools/lib/miosd.sh would start; `scaffold` is a subcommand that launcher cannot reach."""
    target = os.path.join(_ROOT, "src/mios-rs/target")
    native = os.environ.get("MIOS_NATIVE_BIN_DIR")
    found = [os.environ.get("MIOS_MIOSD_BIN"), native and os.path.join(native, "miosd")]
    found += [os.path.join(target, d, "miosd") for d in (
        "release", "x86_64-unknown-linux-musl/release", "aarch64-unknown-linux-musl/release", "debug")]
    for path in found:
        if path and os.access(path, os.X_OK):
            return path
    raise unittest.SkipTest("needs miosd: cd src/mios-rs && cargo build --release -p miosd")


class _Scratch(unittest.TestCase):
    def setUp(self):
        self.d = os.path.realpath(tempfile.mkdtemp(prefix="ordinal-"))
        self.addCleanup(shutil.rmtree, self.d, True)

    def _write(self, rel, text=""):
        path = os.path.join(self.d, rel)
        os.makedirs(os.path.dirname(path), exist_ok=True)
        with open(path, "w", encoding="utf-8") as fh:
            fh.write(text)
        return path


class TestDestPath(_Scratch):
    """Against the shipped mios.toml, so the SSOT wiring is what is under test."""

    def test_an_adr_gets_the_next_free_number_not_a_literal(self):
        adrs = "usr/share/doc/mios/adr"
        shipped = os.listdir(os.path.join(_ROOT, adrs))
        for entry in shipped:
            self._write(os.path.join(adrs, entry))
        dest = _mios_new(self.d, "adr", "some-new-decision")
        head = os.path.basename(dest)[:5]
        self.assertRegex(head, r"^\d{4}-")
        # The whole defect was that this stayed at the frozen seed forever.
        self.assertNotEqual("0001-", head, "the seed was emitted instead of a free ordinal")
        self.assertEqual([], [e for e in shipped if e.startswith(head)], "the ordinal collided")

    def test_an_adr_the_caller_numbered_is_left_alone(self):
        self.assertEqual("usr/share/doc/mios/adr/0099-explicit.md",
                         _mios_new(self.d, "adr", "0099-explicit"))

    def test_an_automation_step_does_not_get_a_sequential_ordinal(self):
        """NN- encodes execution order; allocating max+1 would misplace the step
        and, at two digits, run past 99 into the postcheck's own number."""
        self.assertEqual("automation/99-myfeature.sh",
                         _mios_new(self.d, "automation-step", "myfeature"))

    def test_an_automation_step_the_author_placed_is_left_alone(self):
        self.assertEqual("automation/45-myfeature.sh",
                         _mios_new(self.d, "automation-step", "45-myfeature"))

    def test_a_non_ordinal_prefix_is_still_a_literal(self):
        self.assertEqual("usr/libexec/mios/mios-widget.py",
                         _mios_new(self.d, "python-tool", "widget"))


class TestCheckout(_Scratch):
    """Which checkout `just new` works in, with miosd built elsewhere or in the checkout."""

    def setUp(self):
        super().setUp()
        self.env = {k: v for k, v in os.environ.items() if not k.startswith("MIOS_")}
        self.env["MIOS_MIOSD_BIN"] = shutil.copy(_miosd(), os.path.join(self.d, "miosd"))

    def _new(self, checkout, cwd, *args):
        r = subprocess.run(["bash", os.path.join(checkout, "tools/lib/miosd.sh"), "mios-new", *args],
                           env=self.env, cwd=cwd, capture_output=True, text=True)
        self.assertEqual(0, r.returncode, r.stdout + r.stderr)
        return r.stdout

    def test_out_is_written_from_this_checkouts_template(self):
        out = os.path.join(self.d, "out.md")
        self._new(_ROOT, _ROOT, "adr", "0099-some-decision", "--out", out)
        with open(out, encoding="utf-8") as fh:
            self.assertIn("\nadr: 0099\ntitle: Some decision\n", fh.read())

    def _checkout(self, name):
        self._write(name + "/usr/share/mios/mios.toml", TestTwinAgreement.SSOT)
        self._write(name + "/usr/share/mios/templates/yaml", name + " {{name}} {{path}}\n")
        self._write(name + "/sub/keep")
        os.makedirs(os.path.join(self.d, name, "tools/lib"))
        shutil.copy(_LAUNCHER, os.path.join(self.d, name, "tools/lib"))
        return os.path.join(self.d, name)

    def _assert_new(self, checkout, cwd, name):
        self._new(checkout, cwd, "yaml", name)
        rel = "fixed/0012-%s.yaml" % name
        with open(os.path.join(checkout, rel), encoding="utf-8") as fh:
            self.assertEqual("%s %s /%s\n" % (os.path.basename(checkout), name, rel), fh.read())

    def test_the_file_lands_in_the_checkout(self):
        checkout = self._checkout("own")
        self._assert_new(checkout, checkout, "x")
        self._assert_new(checkout, os.path.join(checkout, "sub"), "y")

    def test_a_checkout_with_its_own_build_is_used_from_inside_another(self):
        ours, other = self._checkout("ours"), self._checkout("other")
        for checkout in (ours, other):
            built = os.path.join(checkout, "src/mios-rs/target/debug")
            os.makedirs(built)
            shutil.copy(self.env["MIOS_MIOSD_BIN"], built)
        del self.env["MIOS_MIOSD_BIN"]
        for cwd, name in ((other, "x"), (self.d, "y"), (ours, "z")):
            with self.subTest(cwd=cwd):
                self._assert_new(ours, cwd, name)
        self.assertFalse(os.path.exists(os.path.join(other, "fixed")))


class TestTwinAgreement(_Scratch):
    """`miosd scaffold` is the other half of this contract."""

    # Whether a prefix allocates is the flag's decision; the values "0012-" and "99-" mean nothing.
    SSOT = """
[templates.placeholders]
[templates.adr]
dest_dir = "adr"
name_prefix = "0012-"
name_ordinal_next = true
name_suffix = ".md"
[templates.automation-step]
dest_dir = "steps"
name_prefix = "99-"
name_ordinal_next = true
name_suffix = ".sh"
[templates.yaml]
dest_dir = "fixed"
name_prefix = "0012-"
name_suffix = ".yaml"
[templates.bash]
dest_dir = "fixed"
name_prefix = "070-"
[templates.python-tool]
dest_dir = "bin"
name_prefix = "tool-"
"""
    CASES = (
        ("adr", "x", "adr/0002-x.md"),
        ("adr", "0040-x", "adr/0040-x.md"),
        ("automation-step", "x", "steps/02-x.sh"),
        ("yaml", "x", "fixed/0012-x.yaml"),
        ("bash", "x", "fixed/070-x"),
        ("python-tool", "x", "bin/tool-x"),
        ("python-tool", "tool-y", "bin/tool-y"),
    )

    def _tree(self):
        ssot = self._write("usr/share/mios/mios.toml", self.SSOT)
        for type_name, _, _ in self.CASES:
            self._write("usr/share/mios/templates/" + type_name, "{{name}}\n")
        for taken in ("adr/0001-a.md", "adr/0003-c.md", "steps/01-a.sh", "steps/03-c.sh"):
            self._write(taken)
        return ssot

    def test_mios_new_follows_the_ssot_not_a_prefix_value(self):
        ssot = self._tree()
        for type_name, name, want in self.CASES:
            with self.subTest(type=type_name, name=name):
                got = _mios_new(self.d, type_name, name, ssot,
                                os.path.join(self.d, "usr/share/mios/templates"))
                self.assertEqual(want, got)

    def test_miosd_scaffold_follows_the_ssot_not_a_prefix_value(self):
        self._tree()
        miosd = _miosd()
        for type_name, name, want in self.CASES:
            with self.subTest(type=type_name, name=name):
                self.assertEqual(want, _scaffolded([miosd, "scaffold", type_name, name], self.d))


if __name__ == "__main__":
    unittest.main(verbosity=1)
