#!/usr/bin/env python3
# AI-hint: Two-sided systemd condition evaluation in private bubblewrap mount namespaces; never starts a unit or repartitions a disk. Covers VFIO device absence, writable package/config paths and image-only repart startup.
# AI-related: usr/share/mios/mios.toml [units], usr/lib/systemd/system/akmods.service.d, usr/lib/systemd/system/nvidia-persistenced.service.d, usr/lib/systemd/system/systemd-repart.service.d, usr/lib/systemd/system/mios-rdp-firewall.service.d
# AI-functions: GuardConditions, RepeatingTimers
import os
import re
import shlex
from pathlib import Path
import subprocess
import tempfile
import tomllib
import unittest
import venv

ROOT=Path(__file__).resolve().parents[1]

class HermesRuntimeReadiness(unittest.TestCase):
    """Execute the units' real condition in copied and editable Python installs."""
    def setUp(self):
        self.temporary=tempfile.TemporaryDirectory(prefix='mios-hermes-condition-')
        self.addCleanup(self.temporary.cleanup)
        self.base=Path(self.temporary.name)
        self.venv=self.base/'venv'
        venv.EnvBuilder(with_pip=False).create(self.venv)
        self.python=self.venv/'bin/python3'
        result=subprocess.check_output([str(self.python),'-c','import sysconfig; print(sysconfig.get_paths()["purelib"])'],text=True)
        self.site=Path(result.strip())
        self.home=self.base/'uncreated-home'
        with (ROOT/'usr/share/mios/mios.toml').open('rb') as source:
            self.units=tomllib.load(source)['units']

    def packages(self,root,names=('hermes_cli','gateway')):
        for name in names:
            package=root/name
            package.mkdir(parents=True)
            (package/'__init__.py').write_text("raise RuntimeError('application initialization must not run in a readiness condition')\n")

    def editable(self,source):
        # A PEP 660-style finder registers through site initialization, as the
        # real persistent editable deployment does. No application is imported.
        (self.site/'mios_condition_finder.py').write_text(
            'import importlib.machinery, sys\n'
            'class Finder:\n'
            '    @classmethod\n'
            '    def find_spec(cls, fullname, path=None, target=None):\n'
            "        if fullname in ('hermes_cli', 'gateway'):\n"
            f'            return importlib.machinery.PathFinder.find_spec(fullname, [{str(source)!r}])\n'
            'sys.meta_path.append(Finder)\n')
        (self.site/'__editable__.mios_condition.pth').write_text('import mios_condition_finder\n')

    def probe(self,passed):
        for name in ('hermes-worker.service','hermes-dashboard.service'):
            with self.subTest(unit=name):
                command=shlex.split(self.units[name]['Service']['ExecCondition'])
                self.assertEqual(command[0],'/usr/lib/mios/agents/.venv/bin/python3')
                command[0]=str(self.python)
                result=subprocess.run(command,cwd=self.base,
                    env=dict(os.environ,HOME=str(self.home),HERMES_HOME=str(self.home),PYTHONPATH=str(self.base)),
                    capture_output=True,text=True,timeout=5)
                if passed:self.assertEqual(result.returncode,0,result.stdout+result.stderr)
                else:self.assertNotEqual(result.returncode,0,result.stdout+result.stderr)
                self.assertFalse(self.home.exists(),'readiness must not create application state')

    def test_copied_packages_pass_without_application_initialization(self):
        self.packages(self.site)
        self.probe(True)

    def test_persistent_editable_packages_pass_without_application_initialization(self):
        source=self.base/'persistent-source'
        self.packages(source)
        self.editable(source)
        self.probe(True)

    def test_missing_editable_source_fails(self):
        self.editable(self.base/'missing-source')
        self.probe(False)

    def test_missing_package_cannot_be_supplied_by_cwd_or_pythonpath(self):
        self.packages(self.site,('hermes_cli',))
        self.packages(self.base,('gateway',))
        self.probe(False)

    def test_broken_editable_finder_fails(self):
        (self.site/'mios_condition_finder.py').write_text("raise RuntimeError('planted broken finder')\n")
        (self.site/'__editable__.mios_condition.pth').write_text('import mios_condition_finder\n')
        self.probe(False)

    def test_unit_projection_preserves_entrypoint_conditions(self):
        for name in ('hermes-worker.service','hermes-dashboard.service'):
            unit=self.units[name]
            self.assertNotIn('ConditionPathExistsGlob',unit['Unit'])
            paths=unit['Unit']['ConditionPathExists']
            paths=paths if isinstance(paths,list) else [paths]
            self.assertIn('/usr/lib/mios/agents/.venv/bin/hermes',paths)
            if name=='hermes-dashboard.service':self.assertIn('/usr/lib/mios/agents/.venv/bin/fastapi',paths)
            command=unit['Service']['ExecCondition']
            rendered=(ROOT/'usr/lib/systemd/system'/name).read_text()
            self.assertIn('ExecCondition='+command+'\n',rendered)

@unittest.skipUnless(os.getuid()==0 and os.environ.get('MIOS_RECOVERY_UNIT_LIVE')=='1','opt in as root to private mount-namespace condition tests')
class GuardConditions(unittest.TestCase):
    def evaluate(self,unit,passed,mounts):
        source=(ROOT/'usr/lib/systemd/system'/unit).read_text()
        conditions=[line for line in source.splitlines() if line.startswith('Condition')]
        self.assertTrue(conditions,unit)
        self.assertNotIn('[Service]',source,'guards must not hide real ExecStart failures')
        command=['bwrap','--ro-bind','/','/','--tmpfs','/tmp','--tmpfs','/run','--dev','/dev',*mounts,'--','systemd-analyze','condition',*conditions]
        result=subprocess.run(command,env=dict(os.environ,TMPDIR='/tmp'),capture_output=True,text=True,timeout=5)
        output=result.stdout+result.stderr
        if passed:self.assertEqual(result.returncode,0,output);self.assertIn('Conditions succeeded',output)
        else:self.assertNotEqual(result.returncode,0,output);self.assertIn('Conditions failed',output)

    def test_akmods_needs_writable_state_and_module_tree(self):
        name='akmods.service.d/20-mios-runtime-writable.conf'
        self.evaluate(name,True,['--bind','/var','/var','--bind','/usr','/usr'])
        self.evaluate(name,False,['--bind','/usr','/usr'])
        self.evaluate(name,False,['--bind','/var','/var'])

    def test_firewall_projection_needs_writable_configuration(self):
        name='mios-rdp-firewall.service.d/20-mios-config-writable.conf'
        self.evaluate(name,True,['--bind','/etc/firewalld','/etc/firewalld'])
        self.evaluate(name,False,[])

    def test_nvidia_persistence_runs_only_for_a_host_device(self):
        name='nvidia-persistenced.service.d/20-mios-device-present.conf'
        self.evaluate(name,False,[])
        with tempfile.TemporaryDirectory(prefix='mios-nvidia-condition-') as directory:
            marker=Path(directory)/'nvidiactl';marker.touch()
            self.evaluate(name,True,['--ro-bind',str(marker),'/dev/nvidiactl'])

    def test_repart_image_marker_is_required(self):
        name='systemd-repart.service.d/20-mios-image-boot.conf'
        self.evaluate(name,False,[])
        with tempfile.TemporaryDirectory(prefix='mios-image-condition-') as directory:
            marker=Path(directory)/'ostree-booted';marker.touch()
            self.evaluate(name,True,['--ro-bind',str(marker),'/run/ostree-booted'])

@unittest.skipUnless(os.getuid()==0 and os.environ.get('MIOS_RECOVERY_UNIT_LIVE')=='1' and os.environ.get('MIOS_RECOVERY_GEN'),'opt in with the compiled generator')
class GreeterRecovery(unittest.TestCase):
    def exercise(self,writable):
        with tempfile.TemporaryDirectory(prefix='mios-greeter-recovery-',dir='/var/tmp') as directory:
            base=Path(directory);root=base/'root';vendor=root/'usr/share/mios';vendor.mkdir(parents=True)
            source=(ROOT/'usr/share/mios/mios.toml').read_text()
            source,count=re.subn(r'(?m)^console_palette\s*=\s*true', 'console_palette = false',source)
            self.assertEqual(count,1)
            (vendor/'mios.toml').write_text(source)
            stub=base/'tuigreet';stub.write_text('#!/bin/sh\nprintf "MIOS_RECOVERY_GREETER_EXECUTED\\n"\n');stub.chmod(0o755)
            cmdline=base/'cmdline';cmdline.write_text('mios.desktop.gpu=igpu\n')
            cache=base/'cache';cache.mkdir()
            user=cache/'tuigreet-lastsession-path-mios';user.write_text('/usr/share/wayland-sessions/mios-desktop-dgpu.desktop')
            mounts=['--bind',str(cache),'/var/lib/greetd'] if writable else []
            command=['bwrap','--ro-bind','/','/','--tmpfs','/tmp','--tmpfs','/run','--dev','/dev','--ro-bind',str(stub),'/usr/bin/tuigreet','--ro-bind',str(cmdline),'/proc/cmdline',*mounts,'--',os.environ['MIOS_RECOVERY_GEN'],'hyprland-greeter','--root',str(root),'--kind','tuigreet']
            result=subprocess.run(command,env=dict(os.environ,TMPDIR='/tmp',XDG_RUNTIME_DIR='/run',MIOS_USER_TOML='/tmp/no-user.toml',MIOS_USER_TOML_D='/tmp/no-fragments'),capture_output=True,text=True,timeout=8)
            self.assertEqual(result.returncode,0,result.stdout+result.stderr)
            self.assertIn('MIOS_RECOVERY_GREETER_EXECUTED',result.stdout)
            if writable:
                self.assertTrue(user.read_text().endswith('/hyprland.desktop'))
                self.assertTrue((cache/'tuigreet-lastsession-path').read_text().endswith('/hyprland.desktop'))
            else:self.assertIn('Read-only file system',result.stderr)

    def test_read_only_cache_does_not_prevent_greeter_exec(self):self.exercise(False)
    def test_writable_cache_heals_stale_per_user_gpu_session(self):self.exercise(True)

class RepeatingTimers(unittest.TestCase):
    def test_a_timer_without_a_calendar_time_is_not_persistent(self):
        # systemd counts the saved stamp of a persistent timer as a run. Started after its OnBootSec has passed,
        # such a timer then has nothing left to count from and never fires again until the next boot.
        with (ROOT/'usr/share/mios/mios.toml').open('rb') as source:config=tomllib.load(source)
        timers={name:unit['Timer'] for table in ('units','user_units') for name,unit in config[table].items()
                if isinstance(unit,dict) and 'Timer' in unit}
        self.assertIn('mios-suggestion-refresh.timer',timers)
        self.assertEqual([name for name,timer in timers.items()
                          if str(timer.get('Persistent')).lower()=='true' and 'OnCalendar' not in timer],[])

if __name__=='__main__':unittest.main()
