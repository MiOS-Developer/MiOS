# AI-hint: Isolated enrollment tests; subprocess calls are mocked and no block device is written.
# AI-related: /usr/libexec/mios/mios-luks-enroll
# AI-functions: EnrollmentTests
import base64,contextlib,importlib.machinery,importlib.util,io,json,pathlib,sys,tempfile,types,unittest
from unittest.mock import patch,Mock
ROOT=pathlib.Path(__file__).resolve().parents[4]
loader=importlib.machinery.SourceFileLoader("mios_luks",str(ROOT/"usr/libexec/mios/mios-luks-enroll"))
spec=importlib.util.spec_from_loader(loader.name,loader)
m=importlib.util.module_from_spec(spec);loader.exec_module(m)
EMPTY={"tokens":{},"keyslots":{"0":{}}}
def token(kind,slot="1",**extra):return {"type":kind,"keyslots":[slot],**({"tpm2-pcrs":[7]} if kind=="systemd-tpm2" else {}),**extra}
def metadata(*kinds):
    return {"tokens":{str(i):token(k,str(i+1)) for i,k in enumerate(kinds)},"keyslots":{str(i):{} for i in range(len(kinds)+1)}}
class EnrollmentTests(unittest.TestCase):
    def test_commands_are_separate_and_correct_pcr_syntax(self):
        a=m.enrollment_command("recovery","/fake","systemd-cryptenroll",[7,14])
        b=m.enrollment_command("tpm2","/fake","systemd-cryptenroll",[7,14])
        self.assertIn("--recovery-key",a);self.assertNotIn("--recovery-key",b)
        self.assertIn("--tpm2-pcrs=7+14",b);self.assertFalse(any("tpm" in s for s in a))
        c=m.enrollment_command("tpm2","/fake","clevis",[7,14])
        self.assertEqual(json.loads(c[-1]),{"pcr_ids":"7,14"})
    def test_idempotence_and_partial_enrollment(self):
        self.assertEqual(m.pending_operations(EMPTY,"systemd-cryptenroll",True),["recovery","tpm2"])
        self.assertEqual(m.pending_operations(metadata("systemd-recovery","systemd-tpm2"),"systemd-cryptenroll",True),[])
        self.assertEqual(m.pending_operations(metadata("systemd-tpm2"),"systemd-cryptenroll",True),["recovery"])
        self.assertEqual(m.pending_operations(metadata("systemd-recovery"),"systemd-cryptenroll",True),["tpm2"])
        self.assertEqual(m.pending_operations(metadata("systemd-tpm2"),"systemd-cryptenroll",False),[])
    def test_clevis_tpm_token_recognized_but_not_tang(self):
        for pin,wanted in (("tpm2",[]),("tang",["tpm2"])):
            protected=base64.urlsafe_b64encode(json.dumps({"clevis":{"pin":pin}}).encode()).decode().rstrip("=")
            value=metadata("clevis")
            value["tokens"]["0"]["jwe"]={"protected":protected}
            self.assertEqual(m.pending_operations(value,"clevis",False),wanted)
    def test_existing_different_pcr_policy_requires_review(self):
        value=metadata("systemd-tpm2","systemd-recovery")
        self.assertEqual(m.pending_operations(value,"systemd-cryptenroll",True,[7]),[])
        with self.assertRaises(m.EnrollmentError):m.pending_operations(value,"systemd-cryptenroll",True,[7,14])
    def test_corrupt_tokens_fail_closed(self):
        for value in ({"tokens":{"0":token("systemd-tpm2")},"keyslots":{}},
                      {"tokens":{"0":{"type":"systemd-tpm2"}},"keyslots":{"0":{}}}):
            with self.assertRaises(m.EnrollmentError):m.token_kinds(value)
    def test_merged_config_used_and_validated(self):
        fake=types.SimpleNamespace(layer_paths=Mock(return_value=["vendor","host"]),load_strict=Mock(),load_merged=Mock(return_value={"security":{"disk_encryption":{"mode":"none","pcrs":[14,7],"recovery":False}}}))
        with patch.dict(sys.modules,{"mios_toml":fake}):
            self.assertEqual(m.load_settings(),("none","systemd-cryptenroll",[7,14],False))
            fake.load_strict.assert_called_once_with(["vendor","host"])
            fake.load_merged.assert_called_once_with()
            for bad in ([7,True],[24],["7"],[]):
                fake.load_merged.return_value={"security":{"disk_encryption":{"pcrs":bad}}}
                with self.assertRaises(m.EnrollmentError):m.load_settings()
    def test_real_layer_merge_honors_host_disable(self):
        sys.path.insert(0,str(ROOT/"usr/lib/mios"))
        import mios_toml
        with tempfile.TemporaryDirectory(prefix="mios-luks-") as directory:
            p=pathlib.Path(directory);v=p/"vendor.toml";h=p/"host.toml"
            v.write_text('[security.disk_encryption]\nmode="tpm2"\npcrs=[7,14]\nrecovery=true\n')
            h.write_text('[security.disk_encryption]\nmode="none"\n')
            real_merge=mios_toml.load_merged
            with patch.object(mios_toml,"layer_paths",return_value=[str(v),str(h)]),patch.object(mios_toml,"load_merged",side_effect=lambda:real_merge([str(v),str(h)])):
                self.assertEqual(m.load_settings()[0],"none")
    def test_check_and_noninteractive_never_enroll(self):
        for args in (["--check"],[]):
            with patch.object(m,"load_settings",return_value=("tpm2","systemd-cryptenroll",[7,14],True)),patch.object(m,"configured_devices",return_value=[("root","/fake")]),patch.object(m,"metadata",return_value=EMPTY),patch.object(m.shutil,"which",return_value="/fake/tool"),patch.object(m,"enroll") as enroll,patch.object(m.subprocess,"run") as run,contextlib.redirect_stdout(io.StringIO()),contextlib.redirect_stderr(io.StringIO()):
                self.assertEqual(m.main(args),2);enroll.assert_not_called();run.assert_not_called()
    def test_complete_configuration_never_opens_terminal(self):
        with patch.object(m,"load_settings",return_value=("tpm2","systemd-cryptenroll",[7],True)),patch.object(m,"configured_devices",return_value=[("root","/fake")]),patch.object(m,"metadata",return_value=metadata("systemd-recovery","systemd-tpm2")),patch.object(m.shutil,"which",return_value="/fake"),patch.object(m,"enroll") as enroll,contextlib.redirect_stdout(io.StringIO()):
            self.assertEqual(m.main([]),0);enroll.assert_not_called()
    def test_secret_output_goes_only_to_tty_and_not_exception(self):
        terminal=Mock();terminal.fileno.return_value=8;terminal.readline.return_value=b"\n"
        secret="SENTINEL-RECOVERY-SECRET"
        with patch.object(m.os,"isatty",return_value=True),patch.object(m.shutil,"which",return_value="/fake"),patch.object(m,"metadata",return_value=metadata("systemd-recovery")),patch.object(m.subprocess,"run",return_value=types.SimpleNamespace(returncode=0,stdout=secret,stderr=secret)) as run,contextlib.redirect_stdout(io.StringIO()) as out,contextlib.redirect_stderr(io.StringIO()) as err:
            m.enroll("recovery","/fake","systemd-cryptenroll",[7,14],terminal)
            kwargs=run.call_args.kwargs
            self.assertIs(kwargs["stdin"],terminal);self.assertIs(kwargs["stdout"],terminal);self.assertIs(kwargs["stderr"],terminal)
            self.assertEqual(kwargs["env"]["SYSTEMD_LOG_TARGET"],"console")
            self.assertNotIn(secret,out.getvalue()+err.getvalue())
            run.return_value.returncode=1
            with self.assertRaises(m.EnrollmentError) as caught:m.enroll("recovery","/fake","systemd-cryptenroll",[7],terminal)
            self.assertNotIn(secret,str(caught.exception))
    def test_non_tty_rejected_before_subprocess(self):
        terminal=Mock()
        with patch.object(m.os,"isatty",return_value=False),patch.object(m.subprocess,"run") as run:
            with self.assertRaises(m.EnrollmentError):m.enroll("recovery","/fake","systemd-cryptenroll",[7],terminal)
            run.assert_not_called()
    def test_success_without_token_is_not_success(self):
        terminal=Mock()
        with patch.object(m.os,"isatty",return_value=True),patch.object(m.shutil,"which",return_value="/fake"),patch.object(m,"metadata",return_value=EMPTY),patch.object(m.subprocess,"run",return_value=types.SimpleNamespace(returncode=0)):
            with self.assertRaises(m.EnrollmentError):m.enroll("tpm2","/fake","systemd-cryptenroll",[7],terminal)
    def test_metadata_failure_does_not_leak_subprocess_output(self):
        with patch.object(m.subprocess,"run",return_value=types.SimpleNamespace(returncode=1,stdout="SECRET",stderr="SECRET")):
            with self.assertRaises(m.EnrollmentError) as caught:m.metadata("/fake")
            self.assertNotIn("SECRET",str(caught.exception))
    def test_non_block_crypttab_source_rejected(self):
        with tempfile.TemporaryDirectory(prefix="mios-luks-") as directory:
            p=pathlib.Path(directory);source=p/"device";source.touch()
            table=p/"crypttab";table.write_text("test "+str(source)+" none luks\n")
            with self.assertRaises(m.EnrollmentError):m.configured_devices(str(table))
if __name__=="__main__":unittest.main(verbosity=2)
