#!/usr/bin/env python3
# AI-hint: Hermetic maintained-skill import contracts: canonical full-file export, metadata-only discovery, operator collision/update/grant preservation and no write retry, against a loopback Open WebUI. No service, credential or skill execution.
# AI-related: usr/libexec/mios/mios-owui-install-skills, usr/share/mios/mios.toml [owui.skills], .agents/skills, usr/share/mios/hermes/skills, src/mios-rs/mios-runtime/src/port/mios_owui_install_skills.rs
import copy
import hashlib
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
import json
import os
from pathlib import Path
import subprocess
import tempfile
import threading
import tomllib
import unittest
from unittest.mock import patch

ROOT=Path(__file__).resolve().parents[1]
TOOL=(str(ROOT/'tools/lib/miosd.sh'),'mios-owui-install-skills')
CONFIG=tomllib.loads((ROOT/'usr/share/mios/mios.toml').read_text())
POLICY=CONFIG['owui']['skills']
AUTHORITATIVE=('.agents/skills','usr/share/mios/hermes/skills')
EMAIL,PASSWORD='fixture@example.invalid','existing fixture password'


def sha256(text):
    return hashlib.sha256(text.encode()).hexdigest()


def package(name='fixture',body='fixture body'):
    """What Open WebUI holds of a skill imported from skill_text(name,body)."""
    files=[{'path':'SKILL.md','content':skill_text(name,body)}]
    digest=sha256(json.dumps(files,ensure_ascii=False,sort_keys=True,separators=(',',':')))
    return {'id':'mios-'+name,'name':'MiOS: '+name,'description':'fixture description',
            'files':files,'is_active':True,
            'meta':{'i18n':None,'tags':['mios-canonical-skill','mios-source:'+name,
                'mios-package-sha256:'+digest,
                'mios-description-sha256:'+sha256('fixture description')]}}


def skill_text(name,body):
    return '---\nname: '+name+'\ndescription: fixture description\n---\n'+body


def toml(tables):
    # A JSON scalar or list of scalars is also TOML.
    return ''.join('['+name+']\n'+''.join(key+' = '+json.dumps(value)+'\n' for key,value in rows.items())
                   for name,rows in tables.items())


class NativeAPI:
    """The skills API of Open WebUI on loopback, for one administrator who owns every skill."""
    def __init__(self,packages=()):
        self.rows={p['id']:copy.deepcopy(p) for p in packages}
        self.details={p['id']:{'id':p['id'],'user_id':'owner','version_id':'revision-1','access_grants':[{'principal_id':'operator','permission':'read'}]} for p in packages}
        self.calls=[]
        self.signins=[]
        self.unowned=[]
        self.lose_write=False
        self.on_export=lambda reads,rows:None
        self.exports=0
        api=self
        class Handler(BaseHTTPRequestHandler):
            def answer(self,payload=None):
                try:
                    status,reply=200,api.reply(self.path,payload,self.headers.get('Authorization'))
                except LookupError as error:
                    status,reply=404,{'detail':str(error)}
                if reply is None:
                    self.close_connection=True
                    return
                raw=json.dumps(reply).encode()
                self.send_response(status)
                self.send_header('Content-Type','application/json')
                self.send_header('Content-Length',str(len(raw)))
                self.end_headers()
                self.wfile.write(raw)
            def do_GET(self):self.answer()
            def do_POST(self):
                self.answer(json.loads(self.rfile.read(int(self.headers['Content-Length']))))
            def log_message(self,*args):pass
        self.server=ThreadingHTTPServer(('127.0.0.1',0),Handler)
        self.base='http://127.0.0.1:%d'%self.server.server_address[1]
        threading.Thread(target=self.server.serve_forever,daemon=True).start()
    def close(self):
        self.server.shutdown();self.server.server_close()
    def reply(self,path,payload,bearer):
        """None loses the answer."""
        if path=='/api/v1/auths/signin':
            self.signins.append(payload)
            return {'role':'admin','token':'private','id':'owner'}
        self.calls.append((path,copy.deepcopy(payload)))
        if bearer!='Bearer private':
            self.unowned.append(path);raise LookupError('not signed in')
        if path=='/api/v1/skills/export' and payload is None:
            self.exports+=1
            self.on_export(self.exports,self.rows)
            return list(self.rows.values())
        if payload is None and path.startswith('/api/v1/skills/id/'):
            return self.details[path.rsplit('/',1)[1]]
        if self.lose_write:
            return None
        if path=='/api/v1/skills/create':
            sid=payload['id']
            self.rows[sid]={k:v for k,v in payload.items() if k!='access_grants'}
            self.details[sid]={'id':sid,'user_id':'owner','version_id':'revision-new','access_grants':payload['access_grants']}
        elif path=='/api/v1/skills/id/'+str((payload or {}).get('id'))+'/update':
            sid=payload['id']
            if payload['expected_version_id']!=self.details[sid]['version_id']:
                raise LookupError('stale revision')
            for k in ('name','description','files','meta'):
                self.rows[sid][k]=payload[k]
            self.details[sid]['version_id']='revision-updated'
        else:
            self.unowned.append(path);raise LookupError('unowned API path: '+path)
        return {'id':sid}
    def posts(self):
        return [(path,p) for path,p in self.calls if p is not None]


class SkillFixture(unittest.TestCase):
    def setUp(self):
        # Root accepts no source below a directory that anyone can write.
        temp=tempfile.TemporaryDirectory(prefix='mios-skills-',dir=Path.home() if os.geteuid()==0 else None)
        self.addCleanup(temp.cleanup)
        self.root=Path(temp.name).resolve()

    def source(self,name='fixture',body='original body',tree='canonical'):
        folder=self.root/tree/name;folder.mkdir(parents=True)
        source=folder/'SKILL.md';source.write_text(skill_text(name,body))
        return source

    def policy(self,**changed):
        return {**POLICY,'source_dirs':[str(self.root/'canonical')],'catalog':['fixture'],**changed}

    def api(self,packages=()):
        api=NativeAPI(packages);self.addCleanup(api.close)
        return api

    def layers(self,vendor,user=''):
        """The environment that makes these the only configuration."""
        for name,text in (('vendor',vendor),('user',user)):
            (self.root/(name+'.toml')).write_text(text)
        absent=str(self.root/'absent')
        env={k:v for k,v in os.environ.items() if not k.startswith('MIOS_') or k in ('MIOS_MIOSD_BIN','MIOS_NATIVE_BIN_DIR')}
        return {**env,'MIOS_VENDOR_TOML':str(self.root/'vendor.toml'),'MIOS_HOST_TOML':absent,
                'MIOS_USER_TOML':str(self.root/'user.toml'),'MIOS_VENDOR_TOML_D':absent,
                'MIOS_HOST_TOML_D':absent,'MIOS_USER_TOML_D':absent}

    def vendor(self,policy,url='http://127.0.0.1:1'):
        tables={'security.operator_tier':{'values':[],'lines':[],'toggles':[]},'urls':{'open_webui':url},
                'identity':{'email':EMAIL,'default_password':PASSWORD}}
        return toml(tables if policy is None else {**tables,'owui.skills':policy})

    def tool(self,env,*args):
        done=subprocess.run([*TOOL,*args],env=env,capture_output=True,text=True,timeout=60)
        if done.returncode==127:
            self.skipTest(done.stderr.strip())
        return done

    def accepted(self,env,*args):
        done=self.tool(env,*args)
        self.assertEqual(done.returncode,0,done.stderr)
        return json.loads(done.stdout)

    def refused(self,env,*args,why=''):
        done=self.tool(env,*args)
        self.assertEqual((done.returncode,done.stdout),(1,''),done.stderr)
        self.assertIn('canonical skills refused: ',done.stderr)
        self.assertIn(why,done.stderr)
        return done.stderr

    def export_env(self,**changed):
        return self.layers(self.vendor(self.policy(**changed)))

    def import_env(self,api,**wanted):
        """The canonical tree holds these skills and `api` is the configured Open WebUI."""
        for name,body in wanted.items():
            self.source(name,body)
        return self.layers(self.vendor(self.policy(catalog=list(wanted)),api.base))

    def assert_only_owned_paths(self,api):
        self.assertEqual(api.unowned,[])
        self.assertEqual(api.signins,[{'email':EMAIL,'password':PASSWORD}]*len(api.signins))


class CanonicalSkills(SkillFixture):
    def test_ship_exact12_and_all_supporting_files_without_body_in_summary(self):
        self.assertEqual(POLICY['source_dirs'],['/'+d for d in AUTHORITATIVE])
        env=self.layers((ROOT/'usr/share/mios/mios.toml').read_text())
        catalog=self.accepted(env,'--export','--root',str(ROOT))
        self.assertEqual(len(catalog),12)
        self.assertEqual(sum(len(p['files']) for p in catalog),73)
        for p,slug in zip(catalog,POLICY['catalog']):
            self.assertEqual(p['id'],POLICY['id_prefix']+slug)
            self.assertLessEqual(len(p['description']),POLICY['summary_characters'])
            # Read from the authoritative tree that owns the slug, never an export snapshot.
            owners=[d for d in AUTHORITATIVE if (ROOT/d/slug).is_dir()]
            self.assertEqual(len(owners),1,slug)
            for f in p['files']:
                self.assertEqual(f['content'],(ROOT/owners[0]/slug/f['path']).read_text())
            self.assertTrue(p['is_active'])
        dev=next(p for p in catalog if p['id']=='mios-dev-loop')
        self.assertEqual(len(dev['files']),59)
        # Merged skills keep their per-topic references/ files.
        files={p['id']:sorted(f['path'] for f in p['files']) for p in catalog}
        self.assertEqual(files['mios-desktop-control'],['SKILL.md','references/linux.md','references/windows.md'])
        self.assertEqual(files['mios-find-and-launch'],['SKILL.md','references/locate-and-examples.md'])
        self.assertIn('references/protocol.md',files['mios-dev-loop'])
        self.assertNotIn('files',dev['meta'])
        self.assertNotIn('content',dev['meta'])

    def test_metadata_source_parses_quoted_and_folded_scalars(self):
        source=self.source();env=self.export_env()
        for text,described in (
                ('---\nname: "fixture"\ndescription: |\n  one\n  two\nmetadata:\n  other: retained\n---\nbody','one two'),
                ("---\nname: 'fixture'\ndescription: 'operator''s skill'\n---","operator's skill")):
            source.write_text(text)
            [made]=self.accepted(env,'--export','--root','/')
            self.assertEqual((made['name'],made['description']),('MiOS: fixture',described))
            self.assertEqual(made['files'],[{'path':'SKILL.md','content':text}])
        for text in ('body only','---\nname: fixture\n---','---\nname: fixture\nname: g\ndescription: d\n---'):
            with self.subTest(text=text):
                source.write_text(text)
                self.refused(env,'--export')

    def test_invalid_policy_refuses_instead_of_coercing_or_traversing(self):
        self.source()
        self.assertEqual(len(self.accepted(self.export_env(),'--export')),1)
        for changed in ({'managed':'true'},{'catalog':['../escape']},{'catalog':['same','same']},{'source_dirs':['/path/../escape']},{'source_dirs':'/canonical'},{'source_dirs':[]},{'source_dirs':['/a','/a']},{'source_dirs':['relative']},{'id_prefix':'bad/'},{'summary_characters':True},{'max_files':0}):
            with self.subTest(changed=changed):
                self.refused(self.export_env(**changed),'--export',why='owui.skills: ')

    def test_unmanaged_policy_does_not_authenticate_or_contact_service(self):
        api=self.api()
        for policy in (None,{'managed':False}):
            with self.subTest(policy=policy):
                made=self.accepted(self.layers(self.vendor(policy,api.base)),'--apply')
                self.assertEqual(made,{'managed':False,'changes':[]})
        self.assertEqual((api.signins,api.calls),([],[]))

    def test_source_links_nonregular_files_size_and_name_mismatch_refuse(self):
        source=self.source();folder=source.parent;env=self.export_env()
        self.assertEqual(len(self.accepted(env,'--export')),1)
        link=folder/'linked';link.symlink_to(source)
        self.refused(env,'--export',why='link or non-regular')
        link.unlink();fifo=folder/'pipe';os.mkfifo(fifo)
        self.refused(env,'--export',why='link or non-regular')
        fifo.unlink()
        self.refused(self.export_env(max_file_bytes=1),'--export',why='file too large')
        source.write_text(skill_text('other','body'))
        self.refused(self.export_env(),'--export',why='name mismatch')

    def test_each_slug_comes_from_exactly_one_configured_tree(self):
        source=self.source()
        other,canonical=(self.root/'other',self.root/'canonical');other.mkdir()
        both=self.export_env(source_dirs=[str(other),str(canonical)])
        self.assertEqual(self.accepted(both,'--export')[0]['files'][0]['content'],source.read_text())
        for missing in ([other],[other,self.root/'absent']):
            with self.subTest(missing=missing):
                self.refused(self.export_env(source_dirs=[str(tree) for tree in missing]),'--export')
        self.source(tree='other')
        self.refused(self.export_env(source_dirs=[str(other),str(canonical)]),'--export',why='ambiguous')

    def test_denies_final_and_parent_symlinks_and_hardlinks(self):
        outside=self.root/'outside';outside.mkdir();secret=outside/'SKILL.md'
        secret.write_text(skill_text('fixture','never read this secret sentinel'))
        env=self.export_env()
        for kind in ('final','parent','hardlink'):
            with self.subTest(kind=kind):
                source=self.source();folder=source.parent
                self.assertEqual(len(self.accepted(env,'--export')),1)
                if kind=='final':source.unlink();source.symlink_to(secret)
                elif kind=='parent':folder.rename(folder.with_name('old'));folder.symlink_to(outside,target_is_directory=True)
                else:source.unlink();os.link(secret,source)
                self.assertNotIn('sentinel',self.refused(env,'--export'))
                (self.root/'canonical').rename(self.root/('used-'+kind))

    def test_real_operator_view_filters_privileged_paths_catalog_and_URL(self):
        sys_path=str(ROOT/'usr/lib/mios')
        with patch.object(__import__('sys'),'path',[sys_path,*__import__('sys').path]):
            import mios_toml
        with tempfile.TemporaryDirectory() as temp:
            folder=Path(temp);vendor=folder/'vendor.toml';user=folder/'user.toml'
            vendor.write_text('[security.operator_tier]\nvalues=[]\nlines=[]\ntoggles=[]\n[owui.skills]\nsource_dirs=["/canonical"]\ncatalog=["fixture"]\n[urls]\nopen_webui="http://127.0.0.1:8200"\n')
            user.write_text('[owui.skills]\nsource_dirs=["/root/private"]\ncatalog=["secret"]\n[urls]\nopen_webui="http://untrusted.invalid"\n')
            env={'MIOS_VENDOR_TOML':str(vendor),'MIOS_HOST_TOML':str(folder/'missing-host'),'MIOS_USER_TOML':str(user),'MIOS_VENDOR_TOML_D':str(folder/'missing-vd'),'MIOS_HOST_TOML_D':str(folder/'missing-hd'),'MIOS_USER_TOML_D':str(folder/'missing-ud')}
            with patch.dict(os.environ,env):
                privileged=mios_toml.operator_view(euid=0,uid_min=1000)[0]
                ordinary=mios_toml.operator_view(euid=1000,uid_min=1000)[0]
            self.assertEqual(privileged['owui']['skills']['source_dirs'],['/canonical'])
            self.assertEqual(privileged['owui']['skills']['catalog'],['fixture'])
            self.assertEqual(privileged['urls']['open_webui'],'http://127.0.0.1:8200')
            self.assertEqual(ordinary['owui']['skills']['source_dirs'],['/root/private'])
            self.assertEqual(ordinary['urls']['open_webui'],'http://untrusted.invalid')

    def test_export_and_signin_select_filtered_view_not_merged_or_global_exports(self):
        mine,theirs=self.api(),self.api()
        self.source('fixture');self.source('secret',tree='private')
        vendor=self.vendor(self.policy(),mine.base)
        user=toml({'owui.skills':{'source_dirs':[str(self.root/'private')],'catalog':['secret']},'urls':{'open_webui':theirs.base}})
        env={**self.layers(vendor,user),'MIOS_URLS_OPEN_WEBUI':theirs.base}
        # The operator's own file decides for the operator, never for root.
        name,asked,other=('fixture',mine,theirs) if os.geteuid()==0 else ('secret',theirs,mine)
        self.assertEqual([p['id'] for p in self.accepted(env,'--export')],['mios-'+name])
        planned=self.accepted(env,'--plan')
        self.assertEqual(planned['actions'],[{'id':'mios-'+name,'action':'create'}])
        self.assertEqual(len(asked.signins),1)
        self.assertEqual((other.signins,other.calls),([],[]))
        self.assert_only_owned_paths(asked)

    def test_owner_private_create_and_repeat_are_idempotent_no_other_API(self):
        other=package('operator');other['meta']={'tags':['operator tag']}
        api=self.api([other]);env=self.import_env(api,fixture='fixture body')
        first,second=self.accepted(env,'--apply'),self.accepted(env,'--apply')
        self.assertEqual([p['action'] for p in first['actions']],['create'])
        self.assertEqual([p['action'] for p in second['actions']],['unchanged'])
        self.assertEqual(len(api.posts()),1)
        self.assertEqual(api.posts()[0][1],{**package(),'access_grants':[]})
        self.assertEqual(api.rows[other['id']],other)
        self.assertFalse(first['model_config_tool_knowledge_writes'])
        self.assert_only_owned_paths(api)

    def test_managed_source_refresh_preserves_activation_grants_tags_i18n(self):
        previous=package();previous['is_active']=False
        previous['meta']['tags'].append('operator-label');previous['meta']['i18n']={'fr':{'name':'Operator label'}}
        api=self.api([previous]);before=copy.deepcopy(api.details[previous['id']])
        result=self.accepted(self.import_env(api,fixture='new canonical body'),'--apply')
        self.assertEqual(result['actions'][0]['action'],'update')
        payload=api.posts()[0][1]
        self.assertEqual(payload['expected_version_id'],'revision-1')
        self.assertNotIn('is_active',payload);self.assertNotIn('access_grants',payload)
        self.assertEqual(api.rows[previous['id']]['files'],package(body='new canonical body')['files'])
        self.assertFalse(api.rows[previous['id']]['is_active'])
        self.assertIn('operator-label',api.rows[previous['id']]['meta']['tags'])
        self.assertEqual(api.rows[previous['id']]['meta']['i18n'],previous['meta']['i18n'])
        self.assertEqual(api.details[previous['id']]['access_grants'],before['access_grants'])
        self.assert_only_owned_paths(api)

    def test_any_collision_preflights_entire_set_before_first_post(self):
        bad=package('second');bad['meta']={'tags':[]}
        api=self.api([bad])
        self.refused(self.import_env(api,first='fixture body',second='fixture body'),'--apply',why='collision: mios-second')
        self.assertEqual(api.posts(),[])

    def test_operator_body_owner_name_and_missing_revision_are_not_overwritten(self):
        api=self.api();env=self.import_env(api,fixture='new canonical')
        for change in ('body','owner','name','version','description'):
            existing=package();detail={'user_id':'owner','version_id':'revision','access_grants':[]}
            if change=='body':existing['files'][0]['content']+=' operator edit'
            if change=='owner':detail['user_id']='someone-else'
            if change=='name':existing['name']='Operator display'
            if change=='description':existing['description']='Operator description'
            if change=='version':detail.pop('version_id')
            api.rows,api.details={existing['id']:existing},{existing['id']:detail}
            with self.subTest(change=change):
                self.refused(env,'--apply',why='mios-fixture')
                self.assertEqual(api.posts(),[])

    def test_separate_operator_name_collision_is_not_adopted(self):
        existing=package();existing['id']='operator-id'
        api=self.api([existing])
        self.refused(self.import_env(api,fixture='fixture body'),'--apply',why='name collision')
        self.assertEqual(api.posts(),[])

    def test_plan_performs_no_write(self):
        api=self.api()
        result=self.accepted(self.import_env(api,fixture='fixture body'),'--plan')
        self.assertFalse(result['applied']);self.assertEqual(api.posts(),[])
        self.assertEqual([p['action'] for p in result['actions']],['create'])

    def test_write_lost_response_never_retries(self):
        api=self.api();api.lose_write=True
        self.refused(self.import_env(api,fixture='fixture body'),'--apply')
        self.assertEqual(len(api.posts()),1)

    def test_concurrent_skill_change_stops_before_next_write(self):
        api=self.api()
        def join(reads,rows):
            if reads==2:rows['mios-concurrent-operator']=package('concurrent-operator')
        api.on_export=join
        self.refused(self.import_env(api,fixture='fixture body'),'--apply',why='changed after preflight')
        self.assertEqual(api.posts(),[])

    def test_source_and_hook_persist_but_never_bind_all_skill_bodies(self):
        hook=(ROOT/'usr/libexec/mios/mios-hermes-firstboot').read_text()
        self.assertIn('timeout 180 /usr/libexec/mios/mios-owui-install-skills --apply',hook)
        self.assertIn('reconcile read-only before retry',hook)
        source=(ROOT/'tools/native/mios-gen/src/source_stage.rs').read_text()
        preserved=source.split('pub const PRESERVED_PREFIXES:',1)[1].split('];',1)[0]
        self.assertNotIn('"SKILLS"',preserved)
        self.assertIn('mios-gen source-stage',(ROOT/'Containerfile').read_text())
        self.assertIn('tests/test-owui-canonical-skills.py',CONFIG['ci']['tiers']['unit'])


if __name__=='__main__':unittest.main()
