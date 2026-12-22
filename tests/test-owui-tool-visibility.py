# AI-hint: Hermetic contracts for Open WebUI native tool visibility: the vendor [owui] default derived from [ai.tool_catalogue] and explicit policy; no service, credential or tool run.
# AI-related: usr/share/mios/mios.toml [owui]
"""Hermetic native config API contracts: the miosd tools run against a loopback Open WebUI and a temporary database."""
import contextlib
import copy
import http.server
import importlib.machinery
import importlib.util
import json
import os
from pathlib import Path
import re
import shutil
import sqlite3
import subprocess
import sys
import tempfile
import threading
import tomllib
import unittest
import urllib.parse

ROOT=Path(__file__).resolve().parents[1]
VENDOR=ROOT/'usr/share/mios/mios.toml'
TOOL='mios-owui-apply-system-prompt'
CHAT='/api/v1/configs/namespace/chat'
VERBS='/api/v1/tools/id/mios_verbs'
IMPORT='/api/v1/configs/import'
# mios-owui-apply-system-prompt marks its own workspace rows with this text.
DESCRIPTION='MiOS AI -- the local agentic AI of this MiOS workstation (front-door agent-pipe over local inference lanes + live web).'
# What a sign-in as the operator needs, and nothing of the vendor's own policy.
LOGIN='''[security.operator_tier]
values = ["identity.default_password"]
toggles = []
[identity]
email = "private@example.invalid"
default_password = "private fixture password"
'''
HOST_LOGIN=LOGIN[LOGIN.index('[identity]'):]+'[owui.accounts]\nsignin_secret = "/nonexistent/open-webui-signin.env"\n'


class Programs(unittest.TestCase):
    """Runs miosd tools against a loopback Open WebUI that `api` plays; an int is an HTTP error status."""
    authorization='Bearer private token'

    def setUp(self):
        self.tmp=tempfile.TemporaryDirectory()
        self.addCleanup(self.tmp.cleanup)
        self.path=Path(self.tmp.name)
        self.calls=[];self.wrong=[]
        case=self

        class Handler(http.server.BaseHTTPRequestHandler):
            def do_GET(self):
                raw=self.rfile.read(int(self.headers.get('Content-Length') or 0))
                payload=json.loads(raw) if raw else None
                try:
                    if self.path=='/api/v1/auths/signin':
                        reply=case.signin(payload)
                    else:
                        case.assertEqual(self.headers.get('Authorization'),case.authorization)
                        case.calls.append((self.path,payload))
                        reply=case.api(self.path,payload)
                except Exception as error:   # reported by run_tool: this is not the test's thread
                    case.wrong.append(repr(error));reply=500
                status,body=(reply,'private body') if isinstance(reply,int) else (200,json.dumps(reply))
                self.send_response(status);self.end_headers();self.wfile.write(body.encode())
            do_POST=do_GET
            def log_message(self,*_):pass

        server=http.server.ThreadingHTTPServer(('127.0.0.1',0),Handler)
        threading.Thread(target=server.serve_forever,daemon=True).start()
        self.addCleanup(server.server_close);self.addCleanup(server.shutdown)
        self.signins=0
        self.env={'MIOS_URLS_OPEN_WEBUI':f'http://127.0.0.1:{server.server_port}'}

    def signin(self,payload):
        self.signins+=1
        self.assertEqual(payload,{'email':'private@example.invalid','password':'private fixture password'})
        return {'role':'admin','token':'private token','id':'operator'}

    def run_tool(self,tool,*args,vendor=None,host=''):
        config=self.path/'mios.toml'
        config.write_text(LOGIN+host if vendor is None else '')
        (self.path/'host.toml').write_text('' if vendor is None else host)
        env={key:value for key,value in os.environ.items()
             if not key.startswith('MIOS_') or key in ('MIOS_MIOSD_BIN','MIOS_NATIVE_BIN_DIR')}
        env.update(HOME=self.tmp.name,MIOS_TOML=str(vendor or config),MIOS_VENDOR_TOML_D=str(self.path/'none'),
                   MIOS_HOST_TOML=str(self.path/'host.toml'),MIOS_USER_TOML=str(self.path/'none.toml'),**self.env)
        done=subprocess.run(['bash',str(ROOT/'tools/lib/miosd.sh'),tool,*args],env=env,capture_output=True,text=True,timeout=60)
        if done.returncode==127:self.skipTest(done.stderr.strip())
        self.assertEqual(self.wrong,[])
        return done


class MiosAiOnAnInstalledMachine(Programs):
    """What a person at the machine opens, and what keeps it answering after an update."""
    authorization=None

    @classmethod
    def setUpClass(cls):
        cls.config=tomllib.loads(VENDOR.read_text())

    def signin(self,payload):
        self.signins+=1
        return 401

    def api(self,path,payload):
        return 404

    def test_a_running_machine_repairs_a_stale_model_row(self):
        # First boot runs the repair only once, so the ten-minute refresh has to notice a row an update left behind.
        model=self.config['owui']['model_id']
        shell=self.path/'sqlite3'
        shell.write_text(f"#!{sys.executable}\n"+'''import json, sqlite3, sys
db = sqlite3.connect(f"file:{sys.argv[-2]}?mode=ro", uri=True)
db.row_factory = sqlite3.Row
rows = [dict(row) for row in db.execute(sys.argv[-1])]
if rows:
    print(json.dumps(rows))
''')
        shell.chmod(0o755)
        for number,(rows,repairs) in enumerate((([(model,'MiOS AI')],1),([('MiOS AI',None)],1),([(model,None),('other','MiOS AI')],0))):
            with self.subTest(rows=rows):
                database=self.path/f'webui{number}.db'
                with contextlib.closing(sqlite3.connect(database)) as db,db:
                    db.execute('CREATE TABLE model(id TEXT,base_model_id TEXT)')
                    db.executemany('INSERT INTO model VALUES(?,?)',rows)
                self.env.update(MIOS_OWUI_DB=str(database),PATH=f'{self.path}:{os.environ["PATH"]}',
                                MIOS_SUGGESTION_ENDPOINT=self.env['MIOS_URLS_OPEN_WEBUI'],MIOS_OWUI_URL=self.env['MIOS_URLS_OPEN_WEBUI'])
                self.signins=0
                done=self.run_tool('mios-suggestion-refresh',vendor=VENDOR)
                # The repair is a program of the installed machine: here it either signs in to the fixture or is absent.
                absent=[line for line in done.stderr.splitlines() if 'model row not repaired: No such file' in line]
                self.assertEqual(min(1,self.signins+len(absent)),repairs,done.stderr)
                if not repairs:self.assertNotIn('model row not repaired',done.stderr)

    def test_the_repair_of_a_stale_model_row_changes_identity_only(self):
        # The repair is started by its installed path, so the refresh gets a root directory with a recorder there.
        found=subprocess.run(['bash','-x',str(ROOT/'tools/lib/miosd.sh'),'mios-suggestion-refresh','--help'],
                             capture_output=True,text=True)
        if found.returncode==127:self.skipTest(found.stderr.splitlines()[-2])
        miosd=re.findall(r'^\++ exec (\S+) run ',found.stderr,re.M)[-1]
        root=self.path/'root'
        for source,target in ((miosd,'bin/miosd'),(os.path.realpath('/bin/sh'),'bin/sh')):
            libraries=re.findall(r'(/\S+) \(0x',subprocess.run(['ldd',source],capture_output=True,text=True).stdout)
            for path,copy_to in ((source,target),*((library,library.lstrip('/')) for library in libraries)):
                (root/copy_to).parent.mkdir(parents=True,exist_ok=True)
                shutil.copy(path,root/copy_to)
        model=self.config['owui']['model_id']
        with contextlib.closing(sqlite3.connect(root/'webui.db')) as db,db:
            db.execute('CREATE TABLE model(id TEXT,base_model_id TEXT)')
            db.execute('INSERT INTO model VALUES(?,?)',(model,'MiOS AI'))
        repair=root/'usr/libexec/mios/mios-owui-apply-system-prompt'
        repair.parent.mkdir(parents=True)
        repair.write_text('#!/bin/sh\necho "$#" "$@" >>/repairs\n')
        (root/'bin/sqlite3').write_text('#!/bin/sh\necho \'[{"base_model_id":"MiOS AI"}]\'\n')
        for program in (repair,root/'bin/sqlite3'):program.chmod(0o755)
        (root/'mios.toml').write_text(f'[owui]\nmodel_id = {json.dumps(model)}\n')
        url=self.env['MIOS_URLS_OPEN_WEBUI']
        env={'PATH':'/bin','HOME':'/','MIOS_TOML':'/mios.toml','MIOS_OWUI_DB':'/webui.db','MIOS_SUGGESTION_ENDPOINT':url,'MIOS_OWUI_URL':url}
        done=subprocess.run([*([] if os.geteuid()==0 else [shutil.which('unshare'),'-r']),shutil.which('chroot'),str(root),
                             '/bin/miosd','run','mios-suggestion-refresh'],env=env,capture_output=True,text=True,timeout=60)
        self.assertTrue((root/'repairs').exists(),done.stderr)
        self.assertEqual((root/'repairs').read_text(),'1 --identity-only\n')

    def test_mios_ai_has_a_pinned_launcher_that_opens_the_chat(self):
        launchers=self.config['desktop']['launchers']
        chat=[name for name,entry in launchers.items() if entry['title']=='MiOS AI']
        self.assertEqual([launchers[name]['port_key'] for name in chat],['open_webui'])
        self.assertIn(chat[0],self.config['theme']['shell']['dock_pinned'])

    def test_the_microphone_uses_the_local_speech_service(self):
        env=dict(row.strip('"').split('=',1) for row in self.config['containers']['mios-open-webui']['Container']['Environment'])
        self.assertEqual(env.get('AUDIO_STT_ENGINE'),'openai')
        self.assertEqual(env.get('AUDIO_STT_OPENAI_API_BASE_URL'),env['OPENAI_API_BASE_URL'])

    def test_the_terminal_coding_assistant_reaches_the_local_models(self):
        for path in ('usr/share/mios/opencode/opencode.json','etc/mios/opencode/opencode.json'):
            with self.subTest(path=path):
                address=json.loads((ROOT/path).read_text())['provider']['local']['options']['baseURL']
                self.assertEqual(address,f"http://localhost:{self.config['ports']['llm_light']}/v1")

    def test_no_launcher_opens_an_api_base(self):
        # GET /v1 on the Hermes gateway is a bare 404.
        self.assertEqual([name for name,entry in self.config['desktop']['launchers'].items()
                          if str(entry.get('path','')).rstrip('/').endswith('/v1')],[])


class VisibilityPolicy(Programs):
    """[owui.tool_search] as --tool-visibility-only applies it to the settings Open WebUI holds in `state`."""

    def setUp(self):
        super().setUp()
        self.state={};self.native={'specs':[{'name':'status_fixture'}]};self.drift={}

    def api(self,path,payload):
        if path==CHAT:return self.state
        if path==VERBS:return self.native
        self.assertEqual(path,IMPORT)
        self.assertEqual(set(payload),{'config'})
        self.state.update({**payload['config'],**self.drift})
        return {'ignored':'unrelated response is never copied back'}

    def apply(self,*args,rest='',**overrides):
        policy={'managed':True,'defer_builtin_tools':False,**overrides}
        rows=''.join(f'{key} = {json.dumps(value)}\n' for key,value in policy.items())
        return self.run_tool(TOOL,'--tool-visibility-only',*args,host=f'[owui.tool_search]\n{rows}{rest}')

    def result(self,*args,**overrides):
        done=self.apply(*args,**overrides)
        self.assertEqual(done.returncode,0,done.stderr)
        return json.loads(done.stdout)

    def imports(self):
        return [payload['config'] for path,payload in self.calls if path==IMPORT]

    def test_unmanaged_policy_performs_no_authentication_or_network(self):
        self.assertEqual(self.run_tool(TOOL,'--tool-visibility-only').returncode,0)
        self.assertEqual((self.signins,self.calls),(0,[]))

    def test_invalid_ssot_cannot_turn_strings_into_enabled_policy(self):
        for name,values in (('managed',('false',0,[])),('enabled',('false',)),('native_tools_direct',('false',)),
                ('defer_builtin_tools',('false',)),('always_loaded',('*',[''],[False])),('defer_threshold',(-1,True,'0',1.5))):
            for value in values:
                with self.subTest(name=name,value=value):
                    done=self.apply(**{name:value})
                    self.assertEqual((done.returncode,done.stdout),(1,''))
                    self.assertIn('configuration failed',done.stderr)
                    self.assertEqual((self.signins,self.calls),(0,[]))

    def test_derives_native_names_and_preserves_explicit_patterns(self):
        self.native={'specs':[{'name':'native_future'},{'name':'status_fixture'}]}
        result=self.result('--dry-run',always_loaded=['memory_*','native_future','memory_*'])
        self.assertEqual(result['changes'],{'chat.tool_search.enable':True,'chat.tool_search.defer_builtin_tools':False,'chat.tool_search.defer_threshold':400,
            'chat.tool_search.always_loaded':['memory_*','native_future','status_fixture']})

    def test_zero_threshold_is_explicit_and_does_not_disable_discovery(self):
        settings=self.result('--dry-run',defer_threshold=0)['changes']
        self.assertEqual(settings['chat.tool_search.defer_threshold'],0)
        self.assertTrue(settings['chat.tool_search.enable'])
        self.assertEqual(settings['chat.tool_search.always_loaded'],['status_fixture'])

    def test_only_owned_settings_change_and_repeat_is_read_only(self):
        original={'chat.tool_search.enable':True,'chat.tool_search.defer_builtin_tools':True,
            'chat.tool_search.always_loaded':[], 'chat.tool_permissions.enable':True,
            'chat.tool_permissions.auto.prompt':'fixture policy', 'chat.tool_call_labels.enable':True,
            'chat.tool_search.engine':'bm25','chat.tool_search.defer_threshold':400}
        self.state=copy.deepcopy(original)
        self.native={'specs':[{'name':'status_fixture'},{'name':'launch_fixture'}]}
        first=self.result();second=self.result()
        self.assertEqual([set(change) for change in self.imports()],
            [{'chat.tool_search.defer_builtin_tools','chat.tool_search.always_loaded'}])
        self.assertFalse(second['changes'])
        for key,value in original.items():
            if key not in first['changes']:self.assertEqual(self.state[key],value)
        self.assertFalse(self.state['chat.tool_search.defer_builtin_tools'])

    def test_dry_run_reports_delta_without_mutation(self):
        result=self.result('--dry-run')
        self.assertTrue(result['dry_run'])
        self.assertTrue(result['changes'])
        self.assertEqual(self.calls,[(CHAT,None),(VERBS,None)])

    def test_explicit_custom_policy_does_not_fetch_or_force_native_catalog(self):
        result=self.result('--dry-run',native_tools_direct=False,enabled=False,defer_builtin_tools=True,always_loaded=['list_memories'])
        self.assertEqual(self.calls,[(CHAT,None)])
        self.assertEqual(result['changes']['chat.tool_search.always_loaded'],['list_memories'])
        self.assertFalse(result['changes']['chat.tool_search.enable'])

    def test_unknown_api_shape_or_catalog_fails_before_update(self):
        for before,native in (([],None),({'private_key':'fixture'},None),({},{}),({}, {'specs':[]}),({}, {'specs':[{}]})):
            with self.subTest(before=before,native=native):
                self.state,self.native,self.calls=before,native,[]
                self.assertEqual(self.apply().returncode,1)
                self.assertEqual(self.calls[0],(CHAT,None))
                self.assertFalse(self.imports())

    def test_post_update_drift_is_reported_without_wide_rollback(self):
        self.state={'chat.tool_permissions.enable':True}
        self.drift={'chat.tool_permissions.enable':False}
        self.assertEqual(self.apply().returncode,1)
        self.assertEqual(len(self.imports()),1)

    def test_auth_errors_never_print_credentials_or_response_body(self):
        self.signin=lambda payload:401
        done=self.apply()
        self.assertEqual(done.returncode,1)
        self.assertIn('HTTP 401',done.stderr)
        self.assertNotIn('private',done.stdout+done.stderr)

    def test_owned_names_are_validated(self):
        for owned in ('read_file', [''], [1]):
            with self.subTest(owned=owned):
                done=self.apply(rest=f'[owui.verbs_tool]\nowned_elsewhere = {json.dumps(owned)}\n')
                self.assertEqual(done.returncode,1)
                self.assertEqual((self.signins,self.calls),(0,[]))


class VendorCatalogueDefault(Programs):
    """The vendor [owui] default derives from [ai.tool_catalogue] what the MiOS-DEV host
    drop-in 56-owui-tool-visibility.toml used to list by hand, so it can be retired."""
    RETIRED_ALWAYS_LOADED = [
        "search_memories", "list_memory_paths", "read_memory_path", "list_memories", "update_memory",
        "add_memory", "replace_memory_content", "delete_memory", "run_command", "list_files", "read_file",
        "write_file", "cu_window_list", "cu_screenshot", "mios_native_mios_tmux_session_open",
        "mios_native_mios_tmux_execute_command", "mios_native_mios_tmux_session_close"]

    def api(self,path,payload):
        return {} if path==CHAT else {'specs':self.specs}

    def settings(self, native_mcp):
        # As MiOS-DEV's 66-owui-native-mcp.toml sets it.
        done = self.run_tool(TOOL, '--tool-visibility-only', '--dry-run', vendor=VENDOR,
                             host=f'{HOST_LOGIN}[owui.native_mcp]\nenabled = {native_mcp}\n')
        self.assertEqual(done.returncode, 0, done.stderr)
        return json.loads(done.stdout)['changes']

    def test_vendor_default_supersedes_the_host_drop_in(self):
        config = tomllib.loads(VENDOR.read_text())
        config['owui']['native_mcp']['enabled'] = True
        loader = importlib.machinery.SourceFileLoader('owui_installer_visibility',
                                                      str(ROOT/'usr/libexec/mios/mios-owui-install-tools'))
        installer = importlib.util.module_from_spec(importlib.util.spec_from_loader(loader.name, loader))
        loader.exec_module(installer)
        self.specs, _ = installer.derive_specs(config=config,
                                               source=(ROOT/'usr/share/mios/owui/tools/mios_verbs.py').read_text())
        settings = self.settings('true')
        self.assertEqual((settings['chat.tool_search.enable'], settings['chat.tool_search.defer_builtin_tools'],
                          settings['chat.tool_search.defer_threshold']), (True, True, 0))
        self.assertIn((VERBS, None), self.calls)
        loaded = settings['chat.tool_search.always_loaded']
        self.assertEqual(len(loaded), len(set(loaded)))
        missing = set(self.RETIRED_ALWAYS_LOADED) - set(loaded)
        self.assertFalse(missing, f'the vendor default lost what the host drop-in kept loaded: {missing}')
        for name in ('windows_desktop_type_text', 'windows_desktop_press_key', 'open_app', 'create_file',
                     'cu_type', 'mios_native_mios_tmux_capture_pane'):
            self.assertIn(name, loaded)
        unconnected = self.settings('false')
        self.assertFalse([n for n in unconnected['chat.tool_search.always_loaded'] if n.startswith('mios_native_')])


class NativeIdentity(Programs):
    def setUp(self):
        super().setUp()
        self.db = Path(self.tmp.name) / 'webui.db'
        self.prompt = Path(self.tmp.name) / 'prompt.md'
        self.prompt.write_text('MiOS-managed native prompt')
        with sqlite3.connect(self.db) as c:
            c.executescript('''CREATE TABLE model(id TEXT PRIMARY KEY,name TEXT,base_model_id TEXT,
                meta TEXT,params TEXT,is_active INTEGER); CREATE TABLE function(id TEXT PRIMARY KEY,
                name TEXT,content TEXT,type TEXT,is_active INTEGER,is_global INTEGER);
                CREATE TABLE chat_message(id TEXT,model_id TEXT,content TEXT);''')
        self.writes = []
        self.provider='http://host.containers.internal:8700/v1'
        self.before_second_provider_check=None
        self.env.update(MIOS_OWUI_DB=str(self.db),MIOS_OWUI_SYSTEM_PROMPT_SRC=str(self.prompt),MIOS_OWUI_MODEL_ID='mios-ai',
                        MIOS_OWUI_DISPLAY_NAME='MiOS AI',MIOS_AI_AGENT_MODEL='MiOS AI',MIOS_AI_ENDPOINT='http://localhost:8700/v1')

    def seed(self, mid, base, description, *, active=1, params=None):
        with sqlite3.connect(self.db) as c:
            c.execute('INSERT INTO model VALUES (?,?,?,?,?,?)', (mid,'MiOS AI',base,
                json.dumps({'description':description,'capabilities':{'vision':True},'toolIds':['mios_verbs','mios_computer_use'],
                            'operator_custom': {'preserve': True}}),
                json.dumps(params or {'system':'operator custom prompt','tool_approval_mode':'ask'}),active))
            c.execute('INSERT INTO chat_message VALUES (?,?,?)', ('chat-'+mid,mid,'fixture private history'))

    def model(self, mid):
        with sqlite3.connect(self.db) as c:
            row = c.execute('SELECT id,name,base_model_id,meta,params,is_active FROM model WHERE id=?',(mid,)).fetchone()
        return (dict(zip(('id','name','base_model_id','meta','params','is_active'),row)) if row else None)

    def api(self, path, payload):
        if path == '/openai/config':
            if self.before_second_provider_check and [call[0] for call in self.calls].count(path) == 2:
                self.before_second_provider_check()
            return {'OPENAI_API_BASE_URLS':[self.provider]}
        if path == '/openai/models':
            return {'data':[{'id':'mios-ai','urlIdx':0,'owned_by':'mios'}]}
        if path == '/api/v1/images/config':
            return {'ENABLE_IMAGE_GENERATION':False}
        if path.startswith('/api/v1/models/model?'):
            mid = urllib.parse.parse_qs(urllib.parse.urlsplit(path).query)['id'][0]
            row = self.model(mid)
            if row:
                row['meta'], row['params'] = json.loads(row['meta']), json.loads(row['params'])
                row['is_active'] = bool(row['is_active'])
            return row or 404
        if path in ('/api/v1/models/create','/api/v1/models/model/update'):
            self.writes.append(path)
            with sqlite3.connect(self.db) as c:
                c.execute('INSERT OR REPLACE INTO model VALUES (?,?,?,?,?,?)',
                    (payload['id'],payload['name'],payload['base_model_id'],json.dumps(payload['meta']),
                     json.dumps(payload['params']),payload['is_active']))
            return payload
        if path == '/api/models?refresh=true':
            return {'data':[]}
        self.fail(path)

    def run_main(self, *args):
        return self.run_tool(TOOL,*args).returncode

    def test_new_install_and_repeat_firstboot_create_one_full_native_workspace(self):
        self.assertEqual(self.run_main(),0)
        canonical = self.model('mios-ai')
        self.assertIsNone(canonical['base_model_id'])
        caps = json.loads(canonical['meta'])['capabilities']
        for name in ('vision','file_upload','web_search','terminal','builtin_tools','status_updates'):
            self.assertTrue(caps[name])
        self.assertEqual(self.run_main(),0)
        self.assertEqual(self.writes,['/api/v1/models/create'])
        with sqlite3.connect(self.db) as c:
            self.assertEqual(c.execute('SELECT COUNT(*) FROM model').fetchone()[0],1)
            self.assertEqual(c.execute('SELECT COUNT(*) FROM function').fetchone()[0],0)

    def test_compatibility_installer_delegates_and_firstboot_retains_native_tools(self):
        script = (ROOT/'usr/libexec/mios/mios-owui-install-pipe').read_text()
        stub = Path(self.tmp.name)/'canonical-helper'
        stub.write_text('#!/bin/sh\nprintf "%s\\n" "$@"\nexit 7\n')
        stub.chmod(0o755)
        projected = Path(self.tmp.name)/'compat-installer'
        projected.write_text(script.replace('/usr/libexec/mios/mios-owui-apply-system-prompt',str(stub)))
        run = subprocess.run(['bash',str(projected),'--identity-plan'],capture_output=True,text=True)
        self.assertEqual(run.returncode,7)
        self.assertEqual(run.stdout.strip(),'--identity-plan')
        self.assertNotIn('api_key',script)
        self.assertNotIn('sqlite3',script)
        firstboot = (ROOT/'usr/libexec/mios/mios-hermes-firstboot').read_text()
        self.assertLess(firstboot.index('if [[ -x /usr/libexec/mios/mios-owui-bootstrap-admin'),
                        firstboot.index('if [[ -x /usr/libexec/mios/mios-owui-install-pipe'))
        source = (ROOT/'usr/libexec/mios/mios-owui-install-tools').read_text()
        self.assertIn('resolved_export("MIOS_OWUI_MODEL_ID")',source)
        for name in ('mios-owui-install-tools','mios-owui-install-computer-use'):
            self.assertIn(name,firstboot)

    def test_legacy_aliases_keep_chats_prompts_and_custom_fields_while_using_native_route(self):
        self.seed('MiOS AI',None,DESCRIPTION)
        self.seed('mios-agent','mios_agent.mios-agent','local-first Agent for MiOS systems')
        self.seed('operator-preset','private-provider-model','operator-owned preset')
        before = {mid:self.model(mid) for mid in ('MiOS AI','mios-agent','operator-preset')}
        with sqlite3.connect(self.db) as c:
            c.execute('INSERT INTO function VALUES (?,?,?,?,?,?)',('operator_filter','Private filter','custom code','filter',1,1))
            for name in ('mios_swarm_council','mios_swarm_delegate','mios_swarm_forcetool'):
                c.execute('INSERT INTO function VALUES (?,?,?,?,?,?)',(name,'Existing toggle','unchanged code','filter',1,1))
        self.assertEqual(self.run_main(),0)
        canonical = self.model('mios-ai')
        self.assertIsNone(canonical['base_model_id'])
        self.assertEqual(json.loads(canonical['params']),json.loads(before['MiOS AI']['params']))
        for mid in ('MiOS AI','mios-agent'):
            after = self.model(mid)
            self.assertEqual(after['base_model_id'],'mios-ai')
            self.assertEqual(after['params'],before[mid]['params'])
            self.assertEqual(after['is_active'],before[mid]['is_active'])
            meta = json.loads(after['meta']); self.assertTrue(meta.pop('hidden'))
            self.assertEqual(meta,json.loads(before[mid]['meta']))
        self.assertEqual(self.model('operator-preset'),before['operator-preset'])
        with sqlite3.connect(self.db) as c:
            self.assertEqual(c.execute("SELECT is_active,is_global FROM function WHERE id='operator_filter'").fetchone(),(1,1))
            self.assertEqual(c.execute("SELECT COUNT(*) FROM function WHERE id LIKE 'mios_swarm_%' AND content='unchanged code' AND is_active=1 AND is_global=1").fetchone()[0],3)
            # Old chat IDs and model IDs remain untouched; their model row now
            # resolves through base_model_id to the same provider as new chats.
            for mid in ('MiOS AI','mios-agent'):
                model = c.execute('SELECT model_id FROM chat_message WHERE id=?',('chat-'+mid,)).fetchone()[0]
                self.assertEqual(c.execute('SELECT base_model_id FROM model WHERE id=?',(model,)).fetchone()[0],'mios-ai')
        self.assertEqual(self.run_main(),0)
        self.assertEqual(self.writes,['/api/v1/models/create'])

    def test_identity_plan_is_read_only(self):
        self.seed('mios-agent','mios_agent.mios-agent','local-first Agent for MiOS systems')
        before = self.db.read_bytes()
        self.assertEqual(self.run_main('--identity-plan'),0)
        self.assertEqual(self.db.read_bytes(),before)
        self.assertFalse(self.writes)

    def test_concurrent_alias_edit_rolls_back_all_identity_changes(self):
        self.seed('mios-ai',None,DESCRIPTION)
        self.seed('MiOS AI',None,DESCRIPTION)
        self.seed('mios-agent','mios_agent.mios-agent','local-first Agent for MiOS systems')
        def edit():
            with sqlite3.connect(self.db) as c:
                c.execute("UPDATE model SET params='{}' WHERE id='mios-agent'")
        self.before_second_provider_check = edit
        done = self.run_tool(TOOL)
        self.assertEqual(done.returncode,1)
        self.assertIn('concurrently',done.stderr)
        self.assertEqual(self.model('mios-agent')['params'],'{}')
        self.assertIsNone(self.model('MiOS AI')['base_model_id'])

    def test_wrong_provider_or_custom_canonical_route_is_never_overwritten(self):
        self.seed('mios-ai','private-model','operator preset')
        before = self.model('mios-ai')
        self.assertEqual(self.run_main(),1)
        self.assertEqual(self.model('mios-ai'),before)
        self.assertFalse(self.writes)
        with sqlite3.connect(self.db) as c:
            c.execute("UPDATE model SET base_model_id=NULL WHERE id='mios-ai'")
        before = self.model('mios-ai')
        self.provider = 'https://other.example/v1'
        done = self.run_tool(TOOL)
        self.assertEqual(done.returncode,1)
        self.assertIn('belongs to another provider',done.stderr)
        self.assertEqual(self.model('mios-ai'),before)
        self.assertFalse(self.writes)


if __name__=='__main__':unittest.main(verbosity=2)
