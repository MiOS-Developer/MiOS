#!/usr/bin/env python3
"""Private local XFS planner and disposable session runroot admission tests."""
from pathlib import Path
import os
import runpy
import stat
import tempfile
import unittest
from unittest import mock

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
        args=[Path(p["store"]),Path(p["graphroot"]),Path(p["runroot"]),1000,self.args()[3],{"target":"/run/user/1000","fstype":"tmpfs","options":"rw,nosuid,nodev"},"ftype=1"]
        validate(*args)
        for index,value in [(2,Path("/run/user/1000/unrelated")),(5,{"target":"/run/user/1000","fstype":"xfs","options":"rw"}),(5,{"target":"/run","fstype":"tmpfs","options":"rw"}),(5,{"target":"/run/user/1000","fstype":"tmpfs","options":"ro"}),(6,"ftype=0")]:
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


class ColdRuntimeTest(unittest.TestCase):
    def setUp(self):
        self.temp=tempfile.TemporaryDirectory(prefix="mios-cold-runtime-")
        self.runtime=Path(self.temp.name).resolve()
        self.owner=os.getuid()
        self.child=self.runtime/f"mios-agent-apps-store-{self.owner}-{'a'*16}"
        self.module=runpy.run_path(str(Path(__file__).resolve().parents[1]/"tools/mios-agent-apps-storage-plan.py"))
        self.ensure=self.module["ensure_runtime_child"]
        self.mount={"target":str(self.runtime),"fstype":"tmpfs","options":"rw,nosuid,nodev"}
        self.mounts=mock.patch.dict(self.ensure.__globals__,{"mounted":lambda p:self.mount})
        self.mounts.start()

    def tearDown(self):
        self.mounts.stop()
        self.temp.cleanup()

    def test_readonly_cold_fails_then_explicit_initializes_idempotently(self):
        self.assertFalse(self.child.exists())
        with self.assertRaisesRegex(ValueError,"absent"):
            self.ensure(self.runtime,self.child,self.owner)
        self.assertFalse(self.child.exists(),"dock admission must never create a directory")
        self.assertTrue(self.ensure(self.runtime,self.child,self.owner,create=True))
        st=self.child.stat()
        self.assertEqual((st.st_uid,stat.S_IMODE(st.st_mode)),(self.owner,0o700))
        marker=self.child/"persistent-session-marker"
        marker.write_text("keep")
        self.assertFalse(self.ensure(self.runtime,self.child,self.owner,create=True))
        self.assertFalse(self.ensure(self.runtime,self.child,self.owner))
        self.assertEqual((self.child.stat().st_dev,self.child.stat().st_ino),(st.st_dev,st.st_ino))
        self.assertEqual(marker.read_text(),"keep")

    def test_symlink_and_permissive_existing_child_fail_without_repair(self):
        other=self.runtime/"other"
        other.mkdir(mode=0o700)
        self.child.symlink_to(other,target_is_directory=True)
        for create in (False,True):
            with self.assertRaises((OSError,ValueError)):
                self.ensure(self.runtime,self.child,self.owner,create=create)
        self.assertTrue(self.child.is_symlink())
        self.assertEqual(stat.S_IMODE(other.stat().st_mode),0o700)
        self.child.unlink(); self.child.mkdir(mode=0o755)
        with self.assertRaises(ValueError):
            self.ensure(self.runtime,self.child,self.owner,create=True)
        self.assertEqual(stat.S_IMODE(self.child.stat().st_mode),0o755)

    def test_wrong_owner_and_mount_fail_closed(self):
        with self.assertRaises(ValueError):
            self.ensure(self.runtime,self.runtime/f"mios-agent-apps-store-{self.owner+1}-{'a'*16}",self.owner+1,create=True)
        self.assertFalse(self.child.exists())
        for bad in ({"target":str(self.runtime),"fstype":"xfs","options":"rw"},
                    {"target":"/unrelated","fstype":"tmpfs","options":"rw"},
                    {"target":str(self.runtime),"fstype":"tmpfs","options":"ro"}):
            self.mount=bad
            with self.assertRaises(ValueError):
                self.ensure(self.runtime,self.child,self.owner,create=True)
            self.assertFalse(self.child.exists())
        self.mount={"target":str(self.runtime),"fstype":"tmpfs","options":"rw"}
        self.child.mkdir(mode=0o700)
        real_fstat=os.fstat
        child_ino=self.child.stat().st_ino
        def wrong_child(fd):
            s=real_fstat(fd)
            if s.st_ino==child_ino:
                values=list(s);values[4]=self.owner+1;s=os.stat_result(values)
            return s
        with mock.patch.object(os,"fstat",side_effect=wrong_child):
            with self.assertRaises(ValueError):
                self.ensure(self.runtime,self.child,self.owner,create=True)
        with mock.patch.dict(self.ensure.__globals__,{"mounted":lambda p:self.mount if p==self.runtime else {**self.mount,"target":str(self.child)}}):
            with self.assertRaises(ValueError):
                self.ensure(self.runtime,self.child,self.owner,create=True)
        self.assertEqual(self.child.stat().st_uid,self.owner)

    def test_unrelated_paths_and_permissive_parent_never_create(self):
        for unsuitable in (self.runtime/"other",self.runtime.parent/self.child.name,self.runtime/f"mios-agent-apps-store-{self.owner+1}-{'a'*16}"):
            with self.assertRaises(ValueError):
                self.ensure(self.runtime,unsuitable,self.owner,create=True)
            self.assertFalse(unsuitable.exists())
        self.runtime.chmod(0o755)
        with self.assertRaises(ValueError):
            self.ensure(self.runtime,self.child,self.owner,create=True)
        self.runtime.chmod(0o700)
        self.assertFalse(self.child.exists())

    @unittest.skipUnless(os.getuid()==1000 and Path("/run/user/1000").is_dir(),"operator runtime required for high-level source fixture")
    def test_configured_graph_admitted_before_runtime_setup(self):
        # Real private fixture for configuration/graph; no production graph or
        # runroot touched. Mock external mount/label evidence and final mkdir
        # to assert ordering; the actual mkdir/openat tests above use real dirs.
        parent=self.runtime/".mios-agent-apps-store-1000"
        parent.mkdir(mode=0o700); graph=parent/"graph"; graph.mkdir(mode=0o700)
        config=parent/"storage.conf"
        runroot=Path("/run/user/1000")/self.module["store_token"](parent,1000)
        self.assertFalse(runroot.exists())
        config.write_text(f'[storage]\ndriver="overlay"\ngraphroot="{graph}"\nrunroot="{runroot}"\n');config.chmod(0o600)
        events=[]
        graph_mount={"target":str(self.runtime),"source":"/dev/test","fstype":"xfs","options":"rw"}
        session_mount={"target":"/run/user/1000","fstype":"tmpfs","options":"rw"}
        def mounted(path): return graph_mount if path==graph else session_mount
        def checked_output(argv,**kwargs):
            events.append(argv[0]);return "ftype=1" if argv[0]=="xfs_info" else "system_u:object_r:container_file_t:s0"
        def checked_run(argv,**kwargs):events.append("graph-label-verified")
        def ensure(runtime,child,owner,*,create=False):
            self.assertEqual((runtime,child,owner),(Path("/run/user/1000"),runroot,1000));events.append("create" if create else "read-only");return create
        globals_=self.module["_storage_config"].__globals__
        with mock.patch.dict(os.environ,{"XDG_RUNTIME_DIR":"/run/user/1000"}),mock.patch.dict(globals_,{"mounted":mounted,"ensure_runtime_child":ensure}),mock.patch.object(globals_["subprocess"],"check_output",side_effect=checked_output),mock.patch.object(globals_["subprocess"],"run",side_effect=checked_run):
            info=self.module["initialize_runtime"](config)
            self.assertTrue(info["created"]); self.assertFalse(info["activation"]);self.assertFalse(info["copy_started"])
            self.assertLess(events.index("graph-label-verified"),events.index("create"))
            self.module["validate_storage_config"](config)
            self.assertEqual(events.count("create"),1);self.assertEqual(events.count("read-only"),1)
            graph_mount["fstype"]="cifs"
            with self.assertRaises(ValueError): self.module["initialize_runtime"](config)
            self.assertEqual(events.count("create"),1)
        self.assertFalse(runroot.exists())

    def test_explicit_entrypoint_and_apply_only_wiring(self):
        root=Path(__file__).resolve().parents[1]
        source=(root/"tools/mios-agent-apps-build.py").read_text()
        self.assertLess(source.index("if not apply:"),source.index('["prepare_storage_config"]'))
        launch=(root/"tools/mios-agent-apps-launch.py").read_text()
        self.assertLess(launch.index("graphical runtime canary not verified"),launch.index('["prepare_storage_config"]'))
        outer,nested=launch.split("# The nested mode is accepted",1)
        self.assertIn('["prepare_storage_config"]',outer)
        self.assertNotIn('["prepare_storage_config"]',nested)
        self.assertIn('["validate_storage_config"]',nested)
        dock=(root/"tools/mios-agent-apps-dock-catalog.py").read_text()
        self.assertIn('["validate_storage_config"]',dock)
        self.assertNotIn('["prepare_storage_config"]',dock)
        broker=(root/"src/mios-rs/miosd/src/agent_apps/broker.rs").read_text()
        self.assertIn("storage_path(storage, false)?",broker.split("pub(super) fn dock_metadata",1)[1].split("pub(super) fn canary",1)[0])
        self.assertIn("storage_path(storage, nested.is_none())?",broker.split("pub(super) fn canary",1)[1])
        self.assertIn("AgentAppsCommand::InitRuntime",(root/"src/mios-rs/miosd/src/agent_apps.rs").read_text())

if __name__=="__main__": unittest.main()
