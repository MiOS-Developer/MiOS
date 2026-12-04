#!/usr/bin/env python3
# AI-hint: Offline controls for authenticated Open WebUI web-search configuration, preserving custom values and handling schema/authentication failures without disclosing credentials.
# AI-doc: usr/share/doc/mios/manual/tests.md
import contextlib
import copy
import importlib.machinery
import importlib.util
import io
import json
import os
from pathlib import Path
import sqlite3
import sys
import tempfile
import tomllib
import types
import unittest
from unittest.mock import patch
import urllib.error
import urllib.parse


class NativeProviderProtocolTests(unittest.TestCase):
    def test_native_openai_route_does_not_enable_ollama_discovery(self):
        root = Path(__file__).resolve().parents[3]
        data = tomllib.loads((root / 'usr/share/mios/mios.toml').read_text())
        values = data['containers']['mios-open-webui']['Container']['Environment']
        env = dict(value.split('=', 1) for value in values)
        self.assertEqual(env.get('ENABLE_OLLAMA_API'), 'false')
        self.assertIn('${MIOS_PORTS_AGENT_PIPE', env['OPENAI_API_BASE_URL'])
        self.assertTrue(env['OPENAI_API_BASE_URL'].endswith('/v1'))
        # Preserve the operator-editable URL even when this protocol is disabled.
        self.assertIn('OLLAMA_BASE_URL', env)


class WebSearchApiTests(unittest.TestCase):
    def setUp(self):
        loader = importlib.machinery.SourceFileLoader(
            'owui_websearch_tested', str(Path(__file__).with_name('mios-owui-apply-websearch')))
        spec = importlib.util.spec_from_loader(loader.name, loader)
        self.module = importlib.util.module_from_spec(spec)
        loader.exec_module(self.module)
        self.config = {'status': True, 'TOP_K': 7, 'unrelated': {'preserve': True}, 'web': {
            'ENABLE_WEB_SEARCH': True, 'WEB_SEARCH_ENGINE': '', 'SEARXNG_QUERY_URL': '',
            'WEB_SEARCH_RESULT_COUNT': 3, 'WEB_SEARCH_CONCURRENT_REQUESTS': 0,
            'BYPASS_WEB_SEARCH_EMBEDDING_AND_RETRIEVAL': False, 'WEB_SEARCH_TRUST_ENV': True}}
        self.before = copy.deepcopy(self.config)
        self.calls = []
        self.fail_path = None
        self.ignore_update = False
        self.exports = {'MIOS_URLS_OPEN_WEBUI': 'http://webui.example.invalid/',
                        'MIOS_SEARCH_ENDPOINT': 'http://search.example.invalid:9911/'}
        credentials = types.SimpleNamespace(
            operator_load=lambda: ({'identity': {'email': 'operator@example.invalid'}}, None),
            surface_password=lambda *_: {'value': 'private-password-canary'},
            RANDOM_OPT_IN='random')
        self.addCleanup(patch.stopall)
        patch.dict(sys.modules, {'mios_credentials': credentials,
                                'mios_toml': types.SimpleNamespace(resolved_export=self.exports.__getitem__)}).start()
        patch.dict(os.environ, {'MIOS_OWUI_SEARXNG_QUERY': ''}).start()
        patch.object(self.module.urllib.request, 'urlopen', self.urlopen).start()

    def urlopen(self, request, timeout):
        self.assertEqual(timeout, 20)
        path = urllib.parse.urlsplit(request.full_url).path
        payload = json.loads(request.data) if request.data is not None else None
        self.calls.append((path, payload))
        if path == self.fail_path:
            raise urllib.error.HTTPError(request.full_url, 403, 'private-password-canary', {},
                                         io.BytesIO(b'private-session-canary'))
        if path == '/api/v1/auths/signin':
            self.assertEqual(payload, {'email': 'operator@example.invalid', 'password': 'private-password-canary'})
            self.assertIsNone(request.get_header('Authorization'))
            result = {'token': 'private-session-canary'}
        else:
            self.assertEqual(request.get_header('Authorization'), 'Bearer private-session-canary')
            if path == '/api/v1/retrieval/config/update':
                self.assertEqual(set(payload), {'web'})
                if not self.ignore_update:
                    self.config['web'].update(payload['web'])
            else:
                self.assertEqual(path, '/api/v1/retrieval/config')
            result = self.config
        return io.BytesIO(json.dumps(result).encode())

    def run_helper(self):
        output = io.StringIO()
        with contextlib.redirect_stderr(output), contextlib.redirect_stdout(output):
            code = self.module.main()
        self.assertNotIn('private-password-canary', output.getvalue())
        self.assertNotIn('private-session-canary', output.getvalue())
        return code, output.getvalue()

    def test_missing_engine_and_url_use_api_and_native_endpoint(self):
        self.assertEqual(self.run_helper()[0], 0)
        expected = copy.deepcopy(self.before)
        expected['web'].update(WEB_SEARCH_ENGINE='searxng',
                               SEARXNG_QUERY_URL='http://search.example.invalid:9911/search?q=<query>')
        self.assertEqual(self.config, expected)
        writes = [payload for path, payload in self.calls if path.endswith('/update')]
        self.assertEqual(writes, [{'web': {
            'WEB_SEARCH_ENGINE': 'searxng',
            'SEARXNG_QUERY_URL': 'http://search.example.invalid:9911/search?q=<query>'}}])

    def test_custom_provider_and_zero_false_values_are_preserved(self):
        self.config['web'].update(WEB_SEARCH_ENGINE='custom', SEARXNG_QUERY_URL='')
        before = copy.deepcopy(self.config)
        self.assertEqual(self.run_helper()[0], 0)
        self.assertEqual(self.config, before)
        self.assertFalse(any(path.endswith('/update') for path, _ in self.calls))

    def test_enable_search_does_not_replace_operator_url(self):
        self.config['web'].update(ENABLE_WEB_SEARCH=False, WEB_SEARCH_ENGINE='searxng',
                                  SEARXNG_QUERY_URL='http://operator.example.invalid/search')
        self.assertEqual(self.run_helper()[0], 0)
        writes = [payload for path, payload in self.calls if path.endswith('/update')]
        self.assertEqual(writes, [{'web': {'ENABLE_WEB_SEARCH': True}}])

    def test_repeat_is_idempotent(self):
        self.assertEqual(self.run_helper()[0], 0)
        self.calls.clear()
        self.assertEqual(self.run_helper()[0], 0)
        self.assertFalse(any(path.endswith('/update') for path, _ in self.calls))

    def test_auth_and_update_failures_are_redacted_and_nonzero(self):
        for path in ('/api/v1/auths/signin', '/api/v1/retrieval/config/update'):
            with self.subTest(path=path):
                self.fail_path = path
                code, output = self.run_helper()
                self.assertEqual(code, 1)
                self.assertIn('HTTP 403', output)
                self.assertEqual(self.config, self.before)

    def test_unknown_response_schema_fails_without_mutation(self):
        self.config = {'rag': {'web': {'search': {}}}}
        self.assertEqual(self.run_helper()[0], 1)
        self.assertFalse(any(path.endswith('/update') for path, _ in self.calls))

    def test_unpersisted_update_is_not_reported_as_success(self):
        self.ignore_update = True
        self.assertEqual(self.run_helper()[0], 1)

    def test_missing_ssot_endpoint_cannot_fall_back_to_literal_port(self):
        self.exports.pop('MIOS_SEARCH_ENDPOINT')
        self.assertEqual(self.run_helper()[0], 1)
        self.assertFalse(any(path.endswith('/update') for path, _ in self.calls))


def load_helper(name):
    loader = importlib.machinery.SourceFileLoader(name.replace('-', '_'), str(Path(__file__).with_name(name)))
    spec = importlib.util.spec_from_loader(loader.name, loader)
    module = importlib.util.module_from_spec(spec)
    loader.exec_module(module)
    return module


class ModelBootstrapTests(unittest.TestCase):
    def setUp(self):
        self.module = load_helper('mios-owui-apply-system-prompt')
        self.temp = tempfile.TemporaryDirectory()
        self.addCleanup(self.temp.cleanup)
        self.path = Path(self.temp.name)
        self.source = self.path / 'prompt.md'
        self.source.write_text('MiOS-managed canonical prompt')
        self.module.SRC_CANDIDATES = [self.source]
        self.db = self.path / 'webui.db'
        self.legacy = {'id': 'MiOS AI', 'name': 'MiOS AI', 'base_model_id': None,
            'params': {'system': 'Private secretary prompt', 'temperature': 0.25},
            'meta': {'custom': 17, 'description': self.module.DESCRIPTION, 'toolIds': ['custom-tool'],
                'knowledge': [{'id': 'private-collection'}],
                'capabilities': {'vision': False, 'image_generation': True},
                'defaultFeatureIds': ['custom-feature', 'image_generation']},
            'access_grants': [{'principal_id': 'owner'}], 'is_active': True}
        self.models = {'MiOS AI': copy.deepcopy(self.legacy)}
        with sqlite3.connect(self.db) as conn:
            conn.executescript('''CREATE TABLE model(id TEXT PRIMARY KEY,name TEXT,meta TEXT,params TEXT,
                user_id TEXT,updated_at INT,base_model_id TEXT,is_active INT);
                CREATE TABLE function(id TEXT PRIMARY KEY,name TEXT,content TEXT,type TEXT,is_active INT,is_global INT)''')
        self.persist_model(self.legacy)
        self.calls = []
        self.fail_path = None
        self.ignore_update = False
        self.exports = {'MIOS_OWUI_MODEL_ID': 'mios-ai', 'MIOS_OWUI_DISPLAY_NAME': 'MiOS AI',
                        'MIOS_AI_AGENT_MODEL': 'MiOS AI', 'MIOS_URLS_OPEN_WEBUI': 'http://webui.example.invalid',
                        'MIOS_AI_ENDPOINT': 'http://pipe.example.invalid/v1'}
        self.images_enabled = False
        credentials = types.SimpleNamespace(
            operator_load=lambda: ({'identity': {'email': 'operator@example.invalid'}}, None),
            surface_password=lambda *_: {'value': 'private-password-canary'}, RANDOM_OPT_IN='random')
        self.addCleanup(patch.stopall)
        patch.dict(os.environ, {'MIOS_OWUI_DB': str(self.db), 'MIOS_OWUI_MODEL_ID': '', 'MIOS_OWUI_DISPLAY_NAME': ''}).start()
        patch.dict(sys.modules, {'mios_credentials': credentials,
            'mios_toml': types.SimpleNamespace(resolved_export=self.exports.__getitem__)}).start()
        patch.object(self.module.urllib.request, 'urlopen', self.urlopen).start()

    def persist_model(self, model):
        with sqlite3.connect(self.db) as conn:
            conn.execute('''INSERT INTO model VALUES(?,?,?,?,?,?,?,?) ON CONFLICT(id) DO UPDATE SET
                name=excluded.name,meta=excluded.meta,params=excluded.params,base_model_id=excluded.base_model_id,
                is_active=excluded.is_active''', (model['id'], model['name'], json.dumps(model['meta']),
                json.dumps(model['params']), 'owner', 123, model.get('base_model_id'), model['is_active']))

    def legacy_hidden(self):
        with sqlite3.connect(self.db) as conn:
            row = conn.execute('SELECT meta FROM model WHERE id=?', ('MiOS AI',)).fetchone()
        return json.loads(row[0]).get('hidden', False)

    def urlopen(self, request, timeout):
        self.assertEqual(timeout, 20)
        parsed = urllib.parse.urlsplit(request.full_url)
        path = parsed.path
        payload = json.loads(request.data) if request.data is not None else None
        self.calls.append((path, payload))
        if path == self.fail_path:
            raise urllib.error.HTTPError(request.full_url, 403, 'private-password-canary', {},
                                         io.BytesIO(b'private-session-canary'))
        if path == '/api/v1/auths/signin':
            self.assertEqual(payload['password'], 'private-password-canary')
            result = {'token': 'private-session-canary', 'role': 'admin'}
        else:
            self.assertEqual(request.get_header('Authorization'), 'Bearer private-session-canary')
            if path == '/api/v1/models/model':
                model_id = urllib.parse.parse_qs(parsed.query)['id'][0]
                if model_id not in self.models:
                    raise urllib.error.HTTPError(request.full_url, 404, 'missing', {}, io.BytesIO())
                result = self.models[model_id]
            elif path in ('/api/v1/models/create', '/api/v1/models/model/update'):
                self.assertNotRegex(payload['id'], r'\s')
                if not self.ignore_update:
                    self.models[payload['id']] = copy.deepcopy(payload)
                    self.persist_model(payload)
                result = payload
            elif path == '/api/models':
                self.assertEqual(parsed.query, 'refresh=true')
                with sqlite3.connect(self.db) as conn:
                    self.assertEqual(conn.execute('SELECT base_model_id FROM model WHERE id=?', ('MiOS AI',)).fetchone(),
                                     ('mios-ai',))
                result = {'data': list(self.models.values())}
            elif path == '/openai/config':
                result = {'OPENAI_API_BASE_URLS': [self.exports['MIOS_AI_ENDPOINT']]}
            elif path == '/openai/models':
                result = {'data': [{'id': 'mios-ai', 'urlIdx': 0}]}
            else:
                self.assertEqual(path, '/api/v1/images/config')
                result = {'ENABLE_IMAGE_GENERATION': self.images_enabled}
        return io.BytesIO(json.dumps(result).encode())

    def run_helper(self):
        output = io.StringIO()
        with contextlib.redirect_stderr(output):
            code = self.module.main()
        self.assertNotIn('private-password-canary', output.getvalue())
        self.assertNotIn('private-session-canary', output.getvalue())
        return code

    def test_creates_api_valid_wrapper_without_losing_legacy_prompt_or_assets(self):
        self.assertEqual(self.run_helper(), 0)
        model = self.models['mios-ai']
        self.assertIsNone(model['base_model_id'])
        self.assertEqual(model['params'], self.legacy['params'])
        self.assertEqual(model['access_grants'], self.legacy['access_grants'])
        self.assertEqual(model['meta']['knowledge'], self.legacy['meta']['knowledge'])
        self.assertEqual(model['meta']['toolIds'], ['custom-tool'])
        self.assertEqual(model['meta']['defaultFeatureIds'], ['custom-feature'])
        self.assertFalse(model['meta']['capabilities']['image_generation'])
        self.assertIs(model['meta']['hidden'], False)
        self.assertEqual(self.models['MiOS AI'], self.legacy)
        with sqlite3.connect(self.db) as conn:
            meta, params, base, owner, stamp = conn.execute(
                'SELECT meta,params,base_model_id,user_id,updated_at FROM model WHERE id=?', ('MiOS AI',)).fetchone()
        self.assertEqual(json.loads(meta), {**self.legacy['meta'], 'hidden': True})
        self.assertEqual((json.loads(params), base, owner, stamp), (self.legacy['params'], 'mios-ai', 'owner', 123))

    def test_repeat_preserves_custom_workspace_and_is_idempotent(self):
        self.assertEqual(self.run_helper(), 0)
        before = copy.deepcopy(self.models)
        self.calls.clear()
        self.assertEqual(self.run_helper(), 0)
        self.assertEqual(self.models, before)
        self.assertFalse(any(payload is not None for path, payload in self.calls if path != '/api/v1/auths/signin'))

    def test_managed_prompt_refresh_preserves_other_parameters(self):
        self.assertEqual(self.run_helper(), 0)
        self.models['mios-ai']['params']['system'] = 'MiOS-managed previous prompt'
        self.assertEqual(self.run_helper(), 0)
        self.assertEqual(self.models['mios-ai']['params'], {'system': self.source.read_text(), 'temperature': 0.25})

    def test_invalid_workspace_id_fails_before_any_request(self):
        self.exports['MIOS_OWUI_MODEL_ID'] = 'invalid id'
        self.assertEqual(self.run_helper(), 1)
        self.assertEqual(self.calls, [])

    def test_operator_disabled_image_capability_survives_global_enable(self):
        self.assertEqual(self.run_helper(), 0)
        self.images_enabled = True
        before = copy.deepcopy(self.models)
        self.assertEqual(self.run_helper(), 0)
        self.assertEqual(self.models, before)

    def test_auth_and_model_failures_are_nonzero_redacted_without_recreating_user(self):
        for path in ('/api/v1/auths/signin', '/api/v1/models/model'):
            with self.subTest(path=path):
                self.fail_path = path
                self.assertEqual(self.run_helper(), 1)
                self.assertEqual(set(self.models), {'MiOS AI'})

    def test_unpersisted_create_is_not_success(self):
        self.ignore_update = True
        self.assertEqual(self.run_helper(), 1)
        self.assertFalse(self.legacy_hidden())

    def test_hidden_legacy_does_not_hide_new_wrapper(self):
        self.models['MiOS AI']['meta']['hidden'] = True
        self.persist_model(self.models['MiOS AI'])
        self.assertEqual(self.run_helper(), 0)
        self.assertIs(self.models['mios-ai']['meta']['hidden'], False)
        self.assertTrue(self.legacy_hidden())

    def test_existing_hidden_wrapper_becomes_visible_before_legacy_is_hidden(self):
        wrapper = copy.deepcopy(self.legacy)
        wrapper.update(id='mios-ai', base_model_id='MiOS AI')
        wrapper['meta']['hidden'] = True
        self.models['mios-ai'] = wrapper
        self.persist_model(wrapper)
        self.assertEqual(self.run_helper(), 0)
        self.assertIs(self.models['mios-ai']['meta']['hidden'], False)
        self.assertTrue(self.legacy_hidden())

    def test_rejected_create_keeps_legacy_visible(self):
        self.fail_path = '/api/v1/models/create'
        self.assertEqual(self.run_helper(), 1)
        self.assertFalse(self.legacy_hidden())
        self.assertNotIn('mios-ai', self.models)

    def test_inactive_legacy_preserves_disabled_states_and_visibility(self):
        self.models['MiOS AI']['is_active'] = False
        self.persist_model(self.models['MiOS AI'])
        self.assertEqual(self.run_helper(), 0)
        self.assertFalse(self.models['mios-ai']['is_active'])
        self.assertFalse(self.models['MiOS AI']['is_active'])
        self.assertFalse(self.legacy_hidden())

    def test_inactive_or_different_base_wrapper_does_not_hide_legacy(self):
        for active, base, code, hidden in ((False, 'MiOS AI', 0, False), (True, 'custom-backend', 1, True)):
            with self.subTest(active=active, base=base):
                wrapper = copy.deepcopy(self.legacy)
                wrapper.update(id='mios-ai', base_model_id=base, is_active=active)
                wrapper['meta']['hidden'] = True
                self.models['mios-ai'] = wrapper
                self.persist_model(wrapper)
                self.assertEqual(self.run_helper(), code)
                self.assertEqual(self.models['mios-ai']['is_active'], active)
                self.assertEqual(self.models['mios-ai']['base_model_id'], base if code else None)
                self.assertIs(self.models['mios-ai']['meta']['hidden'], hidden)
                self.assertFalse(self.legacy_hidden())

    def test_disabling_wrapper_after_api_verification_keeps_legacy_visible(self):
        apply_plan = self.module.apply_identity_plan

        def disable_then_apply(plan, model_id):
            self.assertIs(self.models[model_id]['meta']['hidden'], False)
            with sqlite3.connect(self.db) as conn:
                conn.execute('UPDATE model SET is_active=0 WHERE id=?', (model_id,))
            return apply_plan(plan, model_id)

        with patch.object(self.module, 'apply_identity_plan', disable_then_apply):
            self.assertEqual(self.run_helper(), 1)
        self.assertFalse(self.legacy_hidden())


class NativeAssetAttachmentTests(unittest.TestCase):
    def setUp(self):
        self.temp = tempfile.TemporaryDirectory()
        self.addCleanup(self.temp.cleanup)
        self.path = Path(self.temp.name)
        self.db = self.path / 'webui.db'
        self.source = self.path / 'owned.txt'
        self.source.write_text('Owned test documentation or tool source; never executed.')
        self.exports = {'MIOS_OWUI_MODEL_ID': 'workspace-override', 'MIOS_AI_AGENT_MODEL': 'Legacy Display Name'}
        self.addCleanup(patch.stopall)
        patch.dict(os.environ, {'MIOS_OWUI_MODEL_ID': ''}).start()
        # mios-owui-install-tools derives the mios_verbs specs from the merged SSOT view.
        vendor = Path(__file__).resolve().parents[3] / 'usr/share/mios/mios.toml'
        patch.dict(sys.modules, {'mios_toml': types.SimpleNamespace(
            resolved_export=self.exports.__getitem__,
            load_merged=lambda: tomllib.loads(vendor.read_text(encoding='utf-8')))}).start()
        with sqlite3.connect(self.db) as conn:
            conn.executescript('''CREATE TABLE user(id TEXT,role TEXT,created_at INT);
                INSERT INTO user VALUES('owner','admin',1);
                CREATE TABLE model(id TEXT PRIMARY KEY,meta TEXT,params TEXT,updated_at INT);
                CREATE TABLE tool(id TEXT PRIMARY KEY,user_id TEXT,name TEXT,content TEXT,specs TEXT,
                    meta TEXT,created_at INT,updated_at INT);
                CREATE TABLE file(id TEXT PRIMARY KEY,user_id TEXT,hash TEXT,filename TEXT,path TEXT,
                    data TEXT,meta TEXT,created_at INT,updated_at INT);
                CREATE TABLE knowledge(id TEXT PRIMARY KEY,user_id TEXT,name TEXT,description TEXT,
                    data TEXT,meta TEXT,created_at INT,updated_at INT);
                CREATE TABLE knowledge_file(id TEXT PRIMARY KEY,knowledge_id TEXT,file_id TEXT,user_id TEXT,
                    created_at INT,updated_at INT);''')
            for model_id in ('workspace-override', 'Legacy Display Name', 'unrelated'):
                conn.execute('INSERT INTO model VALUES(?,?,?,?)', (model_id,
                    json.dumps({'custom': 42, 'toolIds': ['custom-tool'], 'knowledge': [{'id': 'private-collection'}]}),
                    json.dumps({'system': 'Private secretary prompt'}), 123))

    def test_installers_attach_to_actual_and_legacy_ids_preserving_other_assets(self):
        for name in ('mios-owui-install-tools', 'mios-owui-install-computer-use'):
            module = load_helper(name)
            module.DB_PATH = self.db
            module.SRC_PATH = self.source
            # The tools installer's main also configures the provider; tests/test-owui-native-mcp.py covers that.
            install = getattr(module, 'install_local_tools', module.main)
            with contextlib.redirect_stdout(io.StringIO()):
                self.assertEqual(install(), 0)
                self.assertEqual(install(), 0)
        with sqlite3.connect(self.db) as conn:
            rows = conn.execute('SELECT id,meta,params FROM model').fetchall()
            self.assertEqual(conn.execute('SELECT COUNT(*) FROM tool').fetchone()[0], 2)
        for model_id, raw_meta, raw_params in rows:
            meta = json.loads(raw_meta)
            self.assertEqual(meta['custom'], 42)
            self.assertEqual(meta['knowledge'], [{'id': 'private-collection'}])
            self.assertEqual(json.loads(raw_params)['system'], 'Private secretary prompt')
            self.assertEqual(meta['toolIds'], ['custom-tool'] if model_id == 'unrelated'
                else ['custom-tool', 'mios_verbs', 'mios_computer_use'])

    def test_knowledge_attaches_to_both_ids_without_exposing_unrelated_collections(self):
        module = load_helper('mios-owui-apply-knowledge')
        module.DB = self.db
        module.CORPUS = [str(self.source)]
        with patch.object(module, '_heal_missing_vectors') as heal, contextlib.redirect_stderr(io.StringIO()):
            self.assertEqual(module.main(), 0)
            self.assertEqual(module.main(), 0)
        with sqlite3.connect(self.db) as conn:
            self.assertEqual(conn.execute('SELECT COUNT(*) FROM knowledge_file').fetchone()[0], 1)
            rows = conn.execute('SELECT id,meta,params FROM model').fetchall()
        for model_id, raw_meta, raw_params in rows:
            meta = json.loads(raw_meta)
            ids = [item['id'] for item in meta['knowledge']]
            self.assertEqual(ids, ['private-collection'] if model_id == 'unrelated'
                else ['private-collection', module.KNOWLEDGE_ID])
            self.assertEqual(meta['toolIds'], ['custom-tool'])
            self.assertEqual(json.loads(raw_params)['system'], 'Private secretary prompt')


if __name__ == '__main__':
    unittest.main()
