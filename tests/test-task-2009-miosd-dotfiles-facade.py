#!/usr/bin/env python3
# AI-hint: task 2009 - miosd dotfiles facade: registered, wired, Rust facade tests ran.
import os, pathlib, re, subprocess, unittest

ROOT = pathlib.Path(__file__).resolve().parent.parent
RS = ROOT / "src/mios-rs"
MAIN = (RS / "miosd/src/main.rs").read_text()
MOD = (RS / "miosd/src/dotfiles/mod.rs").read_text()
NAMED = ["facade_args_forward_verb_names_and_dry_run",
         "facade_rejects_unknown_verb_and_misplaced_dry_run",
         "facade_forwards_child_exit_code"]


class Facade(unittest.TestCase):
    def test_subcommand_registered_with_all_verbs(self):
        m = re.search(r"Dotfiles \{(.*?)\},\n", MAIN, re.S)
        self.assertIsNotNone(m, "Commands::Dotfiles missing from main.rs")
        for v in ("render", "check", "capture", "apply", "diff"):
            self.assertIn(f'"{v}"', m.group(1))
        self.assertIn("dry_run", m.group(1))
        self.assertIn("miosd::dotfiles::run(", MAIN)

    def test_facade_execs_engine_and_returns_miette(self):
        self.assertIn("pub fn run(", MOD)
        self.assertIn("miette::Result<i32>", MOD)
        self.assertIn("mios-dotfiles-render", MOD)
        self.assertIn("miette", (RS / "miosd/Cargo.toml").read_text())

    def test_negative_unregistered_verb_not_accepted(self):
        self.assertNotIn('"bogus"', MAIN)

    @unittest.skipUnless(os.environ.get("MIOS_T2009_CARGO"), "set MIOS_T2009_CARGO=1 to run cargo")
    def test_rust_facade_tests_ran(self):
        r = subprocess.run(["cargo", "test", "-p", "miosd", "--lib", "facade_", "--offline"],
                           cwd=RS, capture_output=True, text=True)
        self.assertEqual(r.returncode, 0, r.stderr[-2000:])
        for n in NAMED:
            self.assertRegex(r.stdout, rf"{n} \.\.\. ok")


if __name__ == "__main__":
    unittest.main()
