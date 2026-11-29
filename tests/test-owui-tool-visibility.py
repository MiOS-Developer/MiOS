# AI-hint: Hermetic contracts for Open WebUI native tool visibility: the vendor [owui] default derived from [ai.tool_catalogue] and explicit policy; no service, credential or tool run.
# AI-related: usr/share/mios/mios.toml [owui]
"""Hermetic native config API contracts; no service, credentials or tool execution."""
import contextlib
import copy
import importlib.machinery
import importlib.util
import io
import json
from pathlib import Path
import sys
import types
import unittest
from unittest.mock import patch
import urllib.error

ROOT=Path(__file__).resolve().parents[1]
loader=importlib.machinery.SourceFileLoader('tool_visibility',str(ROOT/'usr/libexec/mios/mios-owui-apply-system-prompt'))
spec=importlib.util.spec_from_loader(loader.name,loader)
helper=importlib.util.module_from_spec(spec)
loader.exec_module(helper)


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

if __name__=='__main__':unittest.main(verbosity=2)
