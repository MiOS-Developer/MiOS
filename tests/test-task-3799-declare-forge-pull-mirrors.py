#!/usr/bin/env python3
"""Task 3799: [services.forge] declares mirror_owner/mirror_interval and
mios-forge-mirror.sh pulls every [workspace].repos entry into that owner,
adopting existing mirrors and never putting the API token on a command line."""
import os, re, stat, subprocess, tempfile, tomllib, unittest

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
SCRIPT = os.path.join(ROOT, "usr/share/mios/agents/mios-forge-mirror.sh")
SECRET = "SEKRIT-TOKEN-0123"

CURL = """#!/usr/bin/env bash
# recorder: argv one per line, then header-file and stdin content
{ echo "ARGV: $*"; } >> "$REC"
out=/dev/null; url=""; hdr=""; wfmt=""
while [ $# -gt 0 ]; do case "$1" in
  -o) out=$2; shift;; -w) wfmt=$2; shift;; -H) case "$2" in @*) hdr=${2#@};; esac; shift;;
  --data-binary) { echo "STDIN: $(cat)"; } >> "$REC"; shift;;
  -X) shift;; -sS) ;; http*) url=$1;; esac; shift; done
[ -n "$hdr" ] && echo "HDRFILE: $(head -c 20 "$hdr")" >> "$REC"
code=200
case "$url" in */repos/migrate) code=201;;
  */mirror-sync) code=200;;
  *) code=${STUB_GET_CODE:-404};; esac
echo '{}' > "$out" 2>/dev/null
[ -n "$wfmt" ] && printf '%s' "$code"
exit 0
"""
MINT = '#!/usr/bin/env bash\necho "' + SECRET + '"\n'

def toml(owner="MiOS-Developer", admin="mios"):
    return f'''[services.forge]
admin_user = "{admin}"
mirror_owner = "{owner}"
mirror_interval = "8h0m0s"
[urls]
repo = "https://example.invalid/A.git"
[workspace]
repos = [
  {{ name = "A", url = "${{MIOS_URLS_REPO}}" }},
  {{ name = "B", url = "https://example.invalid/B.git" }},
]
'''

def run(owner="MiOS-Developer", admin="mios", get_code="404", curl=CURL, script=None):
    with tempfile.TemporaryDirectory() as d:
        for n, body in (("curl", curl), ("mint", MINT)):
            p = os.path.join(d, n)
            open(p, "w").write(body); os.chmod(p, 0o755)
        open(os.path.join(d, "t.toml"), "w").write(toml(owner, admin))
        rec = os.path.join(d, "rec"); open(rec, "w").close()
        env = {"PATH": d + ":" + os.environ["PATH"], "REC": rec, "HOME": d,
               "MIOS_TOML": os.path.join(d, "t.toml"), "MIOS_FORGE_EXEC": os.path.join(d, "mint"),
               "STUB_GET_CODE": get_code}
        r = subprocess.run(["bash", script or SCRIPT], env=env, capture_output=True, text=True)
        return r, open(rec).read()

class T(unittest.TestCase):
    def test_ssot_declares_keys(self):
        with open(os.path.join(ROOT, "usr/share/mios/mios.toml"), "rb") as f:
            forge = tomllib.load(f)["services"]["forge"]
        self.assertTrue(forge.get("mirror_owner"))
        self.assertNotEqual(forge["mirror_owner"].lower(), forge["admin_user"].lower())
        self.assertRegex(forge.get("mirror_interval", ""), r"^\d+h\d+m\d+s$")

    def test_creates_every_workspace_repo_into_owner(self):
        r, rec = run()
        self.assertEqual(r.returncode, 0, r.stderr)
        self.assertEqual(rec.count("/repos/migrate"), 2)
        self.assertIn('"repo_owner":"MiOS-Developer"', rec)
        self.assertIn('"clone_addr":"https://example.invalid/A.git"', rec)  # ${MIOS_URLS_*} resolved
        self.assertIn('"mirror_interval":"8h0m0s"', rec)

    def test_token_never_on_argv(self):
        r, rec = run()
        argv = [l for l in rec.splitlines() if l.startswith("ARGV:")]
        self.assertTrue(argv)
        self.assertFalse(any(SECRET in l for l in argv), "secret on argv")
        self.assertIn("HDRFILE: Authorization: tok", rec)
        self.assertNotIn(SECRET, r.stdout + r.stderr)

    def test_negative_control_planted_argv_token_is_detected(self):
        planted = open(SCRIPT).read().replace('api() { curl -sS -H @"$WORK/hdr" "$@"; }',
            'api() { curl -sS -H "Authorization: token $(cut -d" " -f3 "$WORK/hdr"|head -1)" "$@"; }')
        self.assertNotEqual(planted, open(SCRIPT).read())
        with tempfile.NamedTemporaryFile("w", suffix=".sh", delete=False) as f:
            f.write(planted)
        try:
            _, rec = run(script=f.name)
        finally:
            os.unlink(f.name)
        argv = [l for l in rec.splitlines() if l.startswith("ARGV:")]
        self.assertTrue(any(SECRET in l for l in argv), "plant should put secret on argv")

    def test_adopts_existing_mirror_without_recreate(self):
        r, rec = run(get_code="200")
        self.assertEqual(r.returncode, 0, r.stderr)
        self.assertNotIn("/repos/migrate", rec)
        self.assertEqual(rec.count("/mirror-sync"), 2)
        self.assertIn("Adopt:", r.stdout)

    def test_refuses_owner_equal_to_admin(self):
        for owner in ("mios", "MIOS"):
            r, rec = run(owner=owner, admin="mios")
            self.assertNotEqual(r.returncode, 0)
            self.assertEqual(rec, "", "no API call may happen")

if __name__ == "__main__":
    unittest.main()
