import sys
import unittest
from pathlib import Path
from unittest.mock import patch
sys.path.insert(0, str(Path(__file__).resolve().parents[1]/"usr/lib/mios"))
import mios_build_activity as activity

class BuildActivity(unittest.TestCase):
    def test_history_retains_stage_and_attempt(self):
        unit = "mios-ps5-abcdef1234-1797456833.service"
        lines = ["100 host bash[1]: [RUN] 44/84  52%",
                 "200 host bash[1]: [57-mios-sys-build] Attempt 3/3: Building localhost/mios-base:latest",
                 "\n".join(f"{i} host bash[1]: STEP {i}/500: RUN private content" for i in range(350,326,-1))]
        with patch.object(activity, "run", side_effect=[unit+" loaded active running", "active", *lines]):
            sample = activity.local()
        self.assertEqual(len(sample["events"]),26)
        self.assertEqual(sample["events"][-1][0],350)
        self.assertNotIn("private",str(sample))
        snap = activity.tab_snapshot(sample,None,0)
        self.assertIn("44/84",snap[-1][-1])
        self.assertIsNone(activity.tab_snapshot(sample,snap[1],snap[2]))

    def test_multistage_podman(self):
        unit = "mios-ps5-abcdef1234-1797456833.service"
        entry = "[1/3] STEP 3/19: COPY usr/ /ctx/usr/"
        with patch.object(activity, "run", side_effect=[unit+" loaded active running", "active",
                         "", "", "123 host podman[42]: " + entry]) as cmd:
            sample = activity.local()
        self.assertRegex(entry, cmd.call_args.args[-1])
        self.assertEqual(sample["events"], [[123, "Image 1/3  step 3/19  COPY"]])
        self.assertEqual(activity.event("[2/3] STEP 8/21: ARG PRIVATE=hidden"),"Image 2/3  step 8/21  ARG")
        self.assertIsNone(activity.event("[2/3] stage unrelated"))

    def test_no_match_and_unknown_lines(self):
        with patch.object(activity,"run",side_effect=activity.subprocess.CalledProcessError(1,"journalctl")):
            self.assertEqual(activity.journal("unit","pattern",2),[])
        self.assertIsNone(activity.event("unrelated build environment"))
        self.assertEqual(activity.event("STEP 1/8: RUN echo password"),"Container 1/8  RUN")

if __name__ == "__main__":
    unittest.main()
