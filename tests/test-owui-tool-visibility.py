# AI-hint: Hermetic contracts for Open WebUI native tool visibility: the vendor [owui] default derived from [ai.tool_catalogue] and explicit policy; no service, credential or tool run.
# AI-related: usr/share/mios/mios.toml [owui]
"""Hermetic native config API contracts; no service, credentials or tool execution."""
import contextlib
import copy
import hashlib
import importlib.machinery
import importlib.util
import io
import json
from pathlib import Path
import sqlite3
import subprocess
import sys
import tempfile
import tomllib
import types
import unittest
from unittest.mock import patch
import urllib.error

ROOT=Path(__file__).resolve().parents[1]


def load(path):
    loader=importlib.machinery.SourceFileLoader(Path(path).name.replace('-','_'),str(ROOT/path))
    module=importlib.util.module_from_spec(importlib.util.spec_from_loader(loader.name,loader))
    loader.exec_module(module)
    return module


helper=load('usr/libexec/mios/mios-owui-apply-system-prompt')


class MiosAiOnAnInstalledMachine(unittest.TestCase):
    """What a person at the machine opens, and what keeps it answering after an update."""

    @classmethod
    def setUpClass(cls):
        cls.config=tomllib.loads((ROOT/'usr/share/mios/mios.toml').read_text())

    def test_a_running_machine_repairs_a_stale_model_row(self):
        # First boot runs the repair only once, so the ten-minute refresh has to notice a row an update left behind.
        refresh=load('usr/libexec/mios/mios-suggestion-refresh')
        model=self.config['owui']['model_id']
        for rows,repairs in (([(model,'MiOS AI')],1),([('MiOS AI',None)],1),([(model,None),('other','MiOS AI')],0)):
            with self.subTest(rows=rows),tempfile.TemporaryDirectory() as directory:
                database=Path(directory)/'webui.db'
                with contextlib.closing(sqlite3.connect(database)) as db,db:
                    db.execute('CREATE TABLE model(id TEXT,base_model_id TEXT)')
                    db.executemany('INSERT INTO model VALUES(?,?)',rows)
                with patch.object(refresh,'OWUI_DB',str(database)),patch.object(refresh.subprocess,'run') as run:
                    refresh._repair_model_row()
                self.assertEqual([call.args[0][1:] for call in run.call_args_list],[['--identity-only']]*repairs)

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


class VisibilityPolicy(unittest.TestCase):
    def policy(self,**overrides):
        return helper.policy_from_config({'owui':{'tool_search':{'managed':True,'defer_builtin_tools':False,**overrides}}})

    def test_unmanaged_policy_performs_no_authentication_or_network(self):
        toml=types.SimpleNamespace(load_merged=lambda:{})
        with patch.dict(sys.modules,{'mios_toml':toml}), patch.object(helper,'request') as request, contextlib.redirect_stdout(io.StringIO()):
            self.assertEqual(helper.tool_visibility_main([]),0)
        request.assert_not_called()

    def test_invalid_ssot_cannot_turn_strings_into_enabled_policy(self):
        for value in ('false',None,0,[]):
            with self.subTest(managed=value),self.assertRaises(ValueError):
                helper.policy_from_config({'owui':{'tool_search':{'managed':value}}})
        for field in ('enabled','native_tools_direct','defer_builtin_tools'):
            with self.subTest(field=field),self.assertRaises(ValueError):self.policy(**{field:'false'})
        for patterns in ('*',None,[''],[False]):
            with self.subTest(patterns=patterns),self.assertRaises(ValueError):self.policy(always_loaded=patterns)
        for threshold in (-1,True,'0',None,1.5):
            with self.subTest(threshold=threshold),self.assertRaises(ValueError):self.policy(defer_threshold=threshold)

    def test_derives_native_names_and_preserves_explicit_patterns(self):
        settings=helper.desired_settings(self.policy(always_loaded=['memory_*','native_future','memory_*']),
            {'specs':[{'name':'native_future'},{'name':'status_fixture'}]})
        self.assertEqual(settings,{'chat.tool_search.enable':True,'chat.tool_search.defer_builtin_tools':False,'chat.tool_search.defer_threshold':400,
            'chat.tool_search.always_loaded':['memory_*','native_future','status_fixture']})

    def test_zero_threshold_is_explicit_and_does_not_disable_discovery(self):
        settings=helper.desired_settings(self.policy(defer_threshold=0),{'specs':[{'name':'status_fixture'}]})
        self.assertEqual(settings['chat.tool_search.defer_threshold'],0)
        self.assertTrue(settings['chat.tool_search.enable'])
        self.assertEqual(settings['chat.tool_search.always_loaded'],['status_fixture'])

    def test_only_owned_settings_change_and_repeat_is_read_only(self):
        original={'chat.tool_search.enable':True,'chat.tool_search.defer_builtin_tools':True,
            'chat.tool_search.always_loaded':[], 'chat.tool_permissions.enable':True,
            'chat.tool_permissions.auto.prompt':'fixture policy', 'chat.tool_call_labels.enable':True,
            'chat.tool_search.engine':'bm25','chat.tool_search.defer_threshold':400}
        state=copy.deepcopy(original);calls=[]
        def request(base,path,token='',payload=None):
            calls.append((path,copy.deepcopy(payload)))
            if path.endswith('/namespace/chat'):return copy.deepcopy(state)
            if path.endswith('/id/mios_verbs'):return {'specs':[{'name':'status_fixture'},{'name':'launch_fixture'}]}
            self.assertEqual(path,'/api/v1/configs/import')
            self.assertEqual(set(payload),{'config'})
            self.assertEqual(set(payload['config']),{'chat.tool_search.defer_builtin_tools','chat.tool_search.always_loaded'})
            state.update(payload['config']);return {'ignored':'unrelated response is never copied back'}
        with patch.object(helper,'request',side_effect=request):
            first=helper.apply_policy('http://fixture','private token',self.policy())
            second=helper.apply_policy('http://fixture','private token',self.policy())
        self.assertEqual(len([path for path,_ in calls if path.endswith('/import')]),1)
        self.assertFalse(second['changes'])
        for key,value in original.items():
            if key not in first['changes']:self.assertEqual(state[key],value)
        self.assertFalse(state['chat.tool_search.defer_builtin_tools'])

    def test_dry_run_reports_delta_without_mutation(self):
        with patch.object(helper,'request',side_effect=[{}, {'specs':[{'name':'future_tool'}]}]) as request:
            result=helper.apply_policy('http://fixture','token',self.policy(),dry_run=True)
        self.assertTrue(result['dry_run'])
        self.assertEqual(request.call_count,2)
        self.assertTrue(all(call.kwargs.get('payload') is None and len(call.args)==3 for call in request.call_args_list))

    def test_explicit_custom_policy_does_not_fetch_or_force_native_catalog(self):
        policy=self.policy(native_tools_direct=False,enabled=False,defer_builtin_tools=True,always_loaded=['list_memories'])
        with patch.object(helper,'request',return_value={}) as request:
            result=helper.apply_policy('http://fixture','token',policy,dry_run=True)
        request.assert_called_once_with('http://fixture','/api/v1/configs/namespace/chat','token')
        self.assertEqual(result['changes']['chat.tool_search.always_loaded'],['list_memories'])
        self.assertFalse(result['changes']['chat.tool_search.enable'])

    def test_unknown_api_shape_or_catalog_fails_before_update(self):
        for before,native in (([],None),({'private_key':'fixture'},None),({},{}),({}, {'specs':[]}),({}, {'specs':[{}]})):
            with self.subTest(before=before,native=native),patch.object(helper,'request',side_effect=[before,native]) as request,self.assertRaises(ValueError):
                helper.apply_policy('http://fixture','token',self.policy())
            self.assertFalse(any('/import' in call.args[1] for call in request.call_args_list))

    def test_post_update_drift_is_reported_without_wide_rollback(self):
        responses=[{'chat.tool_permissions.enable':True},{'specs':[{'name':'fixture'}]}, {}, {'chat.tool_permissions.enable':False}]
        with patch.object(helper,'request',side_effect=responses) as request,self.assertRaises(ValueError):
            helper.apply_policy('http://fixture','token',self.policy())
        self.assertEqual(sum('/import' in call.args[1] for call in request.call_args_list),1)

    def test_auth_errors_never_print_credentials_or_response_body(self):
        toml=types.SimpleNamespace(load_merged=lambda:{'owui':{'tool_search':{'managed':True}}},resolved_export=lambda _: 'http://fixture')
        credentials=types.SimpleNamespace(operator_load=lambda:({'identity':{'email':'private@example.invalid'}},),
            surface_password=lambda *_:{'value':'private fixture password'},RANDOM_OPT_IN='random')
        output=io.StringIO()
        error=urllib.error.HTTPError('http://private-URL',401,'private response text',{},io.BytesIO(b'private body'))
        with patch.dict(sys.modules,{'mios_toml':toml,'mios_credentials':credentials}),patch.object(helper,'request',side_effect=error),contextlib.redirect_stderr(output):
            self.assertEqual(helper.tool_visibility_main([]),1)
        self.assertIn('HTTP 401',output.getvalue())
        self.assertNotIn('private',output.getvalue())


class VendorCatalogueDefault(unittest.TestCase):
    """The vendor [owui] default derives from [ai.tool_catalogue] what the MiOS-DEV host
    drop-in 56-owui-tool-visibility.toml used to list by hand, so it can be retired."""
    RETIRED_ALWAYS_LOADED = [
        "search_memories", "list_memory_paths", "read_memory_path", "list_memories", "update_memory",
        "add_memory", "replace_memory_content", "delete_memory", "run_command", "list_files", "read_file",
        "write_file", "cu_window_list", "cu_screenshot", "mios_native_mios_tmux_session_open",
        "mios_native_mios_tmux_execute_command", "mios_native_mios_tmux_session_close"]

    def test_vendor_default_supersedes_the_host_drop_in(self):
        import tomllib
        config = tomllib.loads((ROOT/'usr/share/mios/mios.toml').read_text())
        config['owui']['native_mcp']['enabled'] = True   # as MiOS-DEV's 66-owui-native-mcp.toml sets
        policy = helper.policy_from_config(config)
        self.assertEqual((policy['enabled'], policy['native_tools_direct'], policy['defer_builtin_tools'],
                          policy['defer_threshold']), (True, True, True, 0))
        loader = importlib.machinery.SourceFileLoader('owui_installer_visibility',
                                                      str(ROOT/'usr/libexec/mios/mios-owui-install-tools'))
        installer = importlib.util.module_from_spec(importlib.util.spec_from_loader(loader.name, loader))
        loader.exec_module(installer)
        specs, _ = installer.derive_specs(config=config,
                                          source=(ROOT/'usr/share/mios/owui/tools/mios_verbs.py').read_text())
        loaded = helper.desired_settings(policy, {'specs': specs})['chat.tool_search.always_loaded']
        self.assertEqual(len(loaded), len(set(loaded)))
        missing = set(self.RETIRED_ALWAYS_LOADED) - set(loaded)
        self.assertFalse(missing, f'the vendor default lost what the host drop-in kept loaded: {missing}')
        for name in ('windows_desktop_type_text', 'windows_desktop_press_key', 'open_app', 'create_file',
                     'cu_type', 'mios_native_mios_tmux_capture_pane'):
            self.assertIn(name, loaded)
        config['owui']['native_mcp']['enabled'] = False
        unconnected = helper.desired_settings(helper.policy_from_config(config), {'specs': specs})
        self.assertFalse([n for n in unconnected['chat.tool_search.always_loaded'] if n.startswith('mios_native_')])

    def test_owned_names_are_validated(self):
        for owned in ('read_file', [''], [None]):
            with self.subTest(owned=owned), self.assertRaises(ValueError):
                helper.policy_from_config({'owui': {'tool_search': {'managed': True},
                                                    'verbs_tool': {'owned_elsewhere': owned}}})

class NativeIdentity(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory()
        self.addCleanup(self.tmp.cleanup)
        self.db = Path(self.tmp.name) / 'webui.db'
        self.prompt = Path(self.tmp.name) / 'prompt.md'
        self.prompt.write_text('MiOS-managed native prompt')
        self.pipe = Path(self.tmp.name) / 'pipe.py'
        self.pipe.write_text('# exact installed compatibility pipe')
        with sqlite3.connect(self.db) as c:
            c.executescript('''CREATE TABLE model(id TEXT PRIMARY KEY,name TEXT,base_model_id TEXT,
                meta TEXT,params TEXT,is_active INTEGER); CREATE TABLE function(id TEXT PRIMARY KEY,
                name TEXT,content TEXT,type TEXT,is_active INTEGER,is_global INTEGER);
                CREATE TABLE chat_message(id TEXT,model_id TEXT,content TEXT);''')
        self.writes = []
        self.creds = types.SimpleNamespace(operator_load=lambda: ({'identity': {'email': 'fixture@example.invalid'}},),
            surface_password=lambda *a: {'value': 'fixture-private-password'}, RANDOM_OPT_IN='random-opt-in')
        values = {'MIOS_OWUI_MODEL_ID':'mios-ai','MIOS_OWUI_DISPLAY_NAME':'MiOS AI',
                  'MIOS_AI_AGENT_MODEL':'MiOS AI','MIOS_URLS_OPEN_WEBUI':'http://ui',
                  'MIOS_AI_ENDPOINT':'http://localhost:8700/v1'}
        self.toml = types.SimpleNamespace(resolved_export=lambda key: values[key])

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

    def api(self, base, path, token='', payload=None):
        if path == '/api/v1/auths/signin':
            return {'role':'admin','token':'fixture-private-token','id':'operator'}
        if path == '/openai/config':
            return {'OPENAI_API_BASE_URLS':['http://host.containers.internal:8700/v1']}
        if path == '/openai/models':
            return {'data':[{'id':'mios-ai','urlIdx':0,'owned_by':'mios'}]}
        if path == '/api/v1/images/config':
            return {'ENABLE_IMAGE_GENERATION':False}
        if path.startswith('/api/v1/models/model?'):
            mid = helper.urllib.parse.parse_qs(helper.urllib.parse.urlsplit(path).query)['id'][0]
            row = self.model(mid)
            if row:
                row['meta'], row['params'] = json.loads(row['meta']), json.loads(row['params'])
                row['is_active'] = bool(row['is_active'])
            return row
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

    def run_main(self, *, apply=True):
        with patch.dict('os.environ', {'MIOS_OWUI_DB':str(self.db)}), patch.dict(sys.modules,
                {'mios_toml':self.toml,'mios_credentials':self.creds}), patch.object(helper,'request',side_effect=self.api), \
                patch.object(helper,'_resolve_source',return_value=self.prompt), patch.object(helper,'LEGACY_PIPE_SRC',self.pipe), \
                contextlib.redirect_stdout(io.StringIO()), contextlib.redirect_stderr(io.StringIO()):
            return helper.main(apply=apply)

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
        for name in ('mios-owui-install-tools','mios-owui-install-computer-use'):
            source = (ROOT/'usr/libexec/mios'/name).read_text()
            self.assertIn('resolved_export("MIOS_OWUI_MODEL_ID")',source)
            self.assertIn(name,firstboot)

    def test_legacy_aliases_keep_chats_prompts_and_custom_fields_while_using_native_route(self):
        self.seed('MiOS AI',None,helper.DESCRIPTION)
        self.seed('mios-agent','mios_agent.mios-agent','local-first Agent for MiOS systems')
        self.seed('operator-preset','private-provider-model','operator-owned preset')
        before = {mid:self.model(mid) for mid in ('MiOS AI','mios-agent','operator-preset')}
        with sqlite3.connect(self.db) as c:
            c.execute('INSERT INTO function VALUES (?,?,?,?,?,?)',('mios_agent','MiOS AI',self.pipe.read_text(),'pipe',1,1))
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
            self.assertEqual(c.execute("SELECT is_active,is_global FROM function WHERE id='mios_agent'").fetchone(),(0,0))
            self.assertEqual(c.execute("SELECT is_active,is_global FROM function WHERE id='operator_filter'").fetchone(),(1,1))
            self.assertEqual(c.execute("SELECT COUNT(*) FROM function WHERE id LIKE 'mios_swarm_%' AND content='unchanged code' AND is_active=1 AND is_global=1").fetchone()[0],3)
            # Old chat IDs and model IDs remain untouched; their model row now
            # resolves through base_model_id to the same provider as new chats.
            for mid in ('MiOS AI','mios-agent'):
                model = c.execute('SELECT model_id FROM chat_message WHERE id=?',('chat-'+mid,)).fetchone()[0]
                self.assertEqual(c.execute('SELECT base_model_id FROM model WHERE id=?',(model,)).fetchone()[0],'mios-ai')
        self.assertEqual(self.run_main(),0)
        self.assertEqual(self.writes,['/api/v1/models/create'])

    def test_identity_plan_is_read_only_and_custom_pipe_blocks_before_any_write(self):
        self.seed('mios-agent','mios_agent.mios-agent','local-first Agent for MiOS systems')
        before = self.db.read_bytes()
        self.assertEqual(self.run_main(apply=False),0)
        self.assertEqual(self.db.read_bytes(),before)
        self.assertFalse(self.writes)
        with sqlite3.connect(self.db) as c:
            c.execute('INSERT INTO function VALUES (?,?,?,?,?,?)',('mios_agent','MiOS AI','operator changed code','pipe',1,1))
        self.assertEqual(self.run_main(),1)
        self.assertFalse(self.writes)

    def test_pipe_of_an_earlier_release_is_retired_too(self):
        with sqlite3.connect(self.db) as c:
            c.execute('INSERT INTO function VALUES (?,?,?,?,?,?)',('mios_agent','MiOS AI','an earlier release','pipe',1,1))
        shipped = {hashlib.sha256(b'an earlier release').hexdigest()}
        with patch.object(helper,'LEGACY_PIPE_SHIPPED',shipped):
            self.assertEqual(self.run_main(),0)
        with sqlite3.connect(self.db) as c:
            self.assertEqual(c.execute("SELECT is_active,is_global FROM function WHERE id='mios_agent'").fetchone(),(0,0))

    def test_concurrent_alias_edit_rolls_back_all_identity_changes(self):
        self.seed('mios-ai',None,helper.DESCRIPTION)
        self.seed('MiOS AI',None,helper.DESCRIPTION)
        self.seed('mios-agent','mios_agent.mios-agent','local-first Agent for MiOS systems')
        with patch.dict('os.environ',{'MIOS_OWUI_DB':str(self.db)}):
            plan = helper.identity_plan('mios-ai','MiOS AI')
        with sqlite3.connect(self.db) as c:
            c.execute("UPDATE model SET params='{}' WHERE id='mios-agent'")
        with self.assertRaisesRegex(ValueError,'concurrently'):
            helper.apply_identity_plan(plan,'mios-ai')
        self.assertIsNone(self.model('MiOS AI')['base_model_id'])

    def test_wrong_provider_or_custom_canonical_route_is_never_overwritten(self):
        self.seed('mios-ai','private-model','operator preset')
        before = self.model('mios-ai')
        self.assertEqual(self.run_main(),1)
        self.assertEqual(self.model('mios-ai'),before)
        self.assertFalse(self.writes)
        with patch.object(helper,'request',side_effect=[{'OPENAI_API_BASE_URLS':['https://other.example/v1']},
                {'data':[{'id':'mios-ai','urlIdx':0}]}]):
            with self.assertRaises(ValueError):
                helper.verify_canonical_provider('http://ui','private','mios-ai','http://localhost:8700/v1')


if __name__=='__main__':unittest.main(verbosity=2)
