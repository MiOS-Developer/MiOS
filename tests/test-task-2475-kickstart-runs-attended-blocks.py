#!/usr/bin/env python3
"""task 2475: the kickstart %post answers build-mios.sh's prompts from the SSOT [field.unattended]."""
import os, subprocess, tempfile, tomllib, unittest

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
KS = os.path.join(ROOT, "usr/share/mios/ventoy/mios-kickstart.cfg")
SSOT = os.path.join(ROOT, "usr/share/mios/mios.toml")
START, END = "# The prompt answers come from", 'echo "[MiOS-Field] Running build-mios.sh'


def block():
    text = open(KS).read()
    a = text.index(START)
    return text[a:text.index(END, a)]


def run(toml_text, tree="/nonexistent"):
    with tempfile.TemporaryDirectory() as d:
        t = os.path.join(d, "mios.toml")
        open(t, "w").write(toml_text)
        script = block() + '\nprintf "%s|%s|%s\\n" "${MIOS_FHS_TOTAL_ROOT_MERGE-}" "${MIOS_INSTALL_MODE-}" "${MIOS_PROMPT_TIMEOUT-}"\n'
        env = {"PATH": os.environ["PATH"], "MIOS_TOML": t}
        return subprocess.run(["bash", "-c", 'MIOS_TREE="%s"\n%s' % (tree, script)],
                              env=env, capture_output=True, text=True).stdout.strip()


class Unattended(unittest.TestCase):
    def test_ssot_declares_every_answer(self):
        u = tomllib.load(open(SSOT, "rb"))["field"]["unattended"]
        self.assertIs(u["total_root_merge"], True)
        self.assertIn(u["install_mode"], ("fhs", "bootc"))
        self.assertGreater(u["prompt_timeout"], 0)

    def test_answers_come_from_the_ssot(self):
        self.assertEqual(run('[field.unattended]\ntotal_root_merge=true\ninstall_mode="fhs"\nprompt_timeout=1\n'), "1|fhs|1")

    def test_declared_refusal_is_honoured(self):
        self.assertEqual(run('[field.unattended]\ntotal_root_merge=false\ninstall_mode="bootc"\nprompt_timeout=7\n'), "0|bootc|7")

    def test_undeclared_keys_stay_unset(self):
        self.assertEqual(run('[field]\nx=1\n'), "||")

    def test_bad_toml_does_not_break_post(self):
        self.assertEqual(run('not toml ['), "||")


if __name__ == "__main__":
    unittest.main()
