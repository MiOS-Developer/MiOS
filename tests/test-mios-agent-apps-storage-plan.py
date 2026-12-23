#!/usr/bin/env python3
"""Read-only private local XFS relocation planner tests."""
from pathlib import Path
import runpy
import unittest

PLAN=runpy.run_path(str(Path(__file__).resolve().parents[1]/"tools/mios-agent-apps-storage-plan.py"))["plan"]

class StorageTest(unittest.TestCase):
    def args(self):
        return ["/srv/VAULT-0","/home/operator/private/storage.conf",
            {"driver":"overlay","graphroot":"/home/operator/private/graph","runroot":"/home/operator/private/run"},
            {"target":"/srv/VAULT-0","source":"/dev/md127","fstype":"xfs","options":"rw,nosuid,nodev"},
            "ftype=1", "/run/user/1000",1000,"sha256:"+"a"*64,"sha256:"+"b"*64,64*1024**3]
    def test_explicit_local_store_and_no_activation(self):
        p=PLAN(*self.args())
        self.assertFalse(p["activation"]);self.assertFalse(p["copy_started"])
        self.assertEqual(p["destination"]["graphroot"],"/srv/VAULT-0/.mios-agent-apps-store-1000/graph")
        self.assertTrue(p["destination"]["runroot"].startswith("/run/user/1000/mios-agent-apps-store-1000-"))
        self.assertIn("--preserve-digests",p["copy_argv"])
        self.assertTrue(all("docker://" not in arg for arg in p["copy_argv"]))
    def test_split_layout_strict_mount_and_runroot(self):
        module=runpy.run_path(str(Path(__file__).resolve().parents[1]/"tools/mios-agent-apps-storage-plan.py"))
        validate=module["validate_split_layout"]
        p=PLAN(*self.args())["destination"]
        args=[Path(p["store"]),Path(p["graphroot"]),Path(p["runroot"]),1000,self.args()[3],{"fstype":"tmpfs"},"ftype=1"]
        validate(*args)
        for index,value in [(2,Path("/run/user/1000/unrelated")),(5,{"fstype":"xfs"}),(6,"ftype=0")]:
            bad=args.copy();bad[index]=value
            with self.assertRaises(ValueError): validate(*bad)
        bad=args.copy();bad[4]={"target":"/srv/VAULT-0","source":"//server/share","fstype":"cifs","options":"rw"}
        with self.assertRaises(ValueError): validate(*bad)
    def test_network_wrong_mount_and_format_fail_closed(self):
        for update in ({"fstype":"cifs"},{"source":"//server/share"},{"target":"/"},{"options":"ro"}):
            args=self.args();args[3].update(update)
            with self.assertRaises(ValueError): PLAN(*args)
        args=self.args();args[4]="ftype=0"
        with self.assertRaises(ValueError): PLAN(*args)
    def test_invalid_identity_or_source_root_rejected(self):
        for index,value in [(7,"latest"),(8,"sha256:123"),(9,1),(5,"/tmp")]:
            args=self.args();args[index]=value
            with self.assertRaises(ValueError): PLAN(*args)
        args=self.args();args[2]["graphroot"]="/var/lib/containers/storage"
        with self.assertRaises(ValueError): PLAN(*args)
if __name__=="__main__": unittest.main()
