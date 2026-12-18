#!/usr/bin/env python3
# AI-hint: Hermetic maintained-skill import contracts: canonical full-file export, metadata-only discovery, operator collision/update/grant preservation, request races and no write retry. No service, credential or skill execution.
# AI-related: usr/libexec/mios/mios-owui-install-skills, usr/share/mios/mios.toml [owui.skills], .agents/skills, usr/share/mios/hermes/skills
import contextlib
import copy
import importlib.machinery
import importlib.util
import io
import json
import os
from pathlib import Path
import tempfile
import tomllib
import types
import unittest
from unittest.mock import patch

ROOT=Path(__file__).resolve().parents[1]
loader=importlib.machinery.SourceFileLoader('canonical_skills',str(ROOT/'usr/libexec/mios/mios-owui-install-skills'))
spec=importlib.util.spec_from_loader(loader.name,loader)
helper=importlib.util.module_from_spec(spec)
loader.exec_module(helper)
CONFIG=tomllib.loads((ROOT/'usr/share/mios/mios.toml').read_text())
POLICY=helper.settings(CONFIG)
AUTHORITATIVE=('.agents/skills','usr/share/mios/hermes/skills')


def package(name='fixture',body='fixture body'):
    files=[{'path':'SKILL.md','content':'---\nname: '+name+'\ndescription: fixture description\n---\n'+body}]
    return {'id':'mios-'+name,'name':'MiOS: '+name,'description':'fixture description',
            'files':files,'is_active':True,
            'meta':{'i18n':None,'tags':[helper.MANAGED,helper.SOURCE+name,
                helper.DIGEST+helper.package_hash(files),
                helper.DESCRIPTION_DIGEST+helper.description_hash('fixture description')]}}


class NativeAPI:
    def __init__(self,packages=()):
        self.rows={p['id']:copy.deepcopy(p) for p in packages}
        self.details={p['id']:{'id':p['id'],'user_id':'owner','version_id':'revision-1','access_grants':[{'principal_id':'operator','permission':'read'}]} for p in packages}
        self.calls=[]
        self.fail_write=False
    def request(self,base,path,token='',payload=None):
        self.calls.append((path,copy.deepcopy(payload)))
        if path=='/api/v1/skills/export':
            return copy.deepcopy(list(self.rows.values()))
        if payload is None and path.startswith('/api/v1/skills/id/'):
            return copy.deepcopy(self.details[path.rsplit('/',1)[1]])
        if self.fail_write:
            raise OSError('fixture lost response')
        if path=='/api/v1/skills/create':
            sid=payload['id']
            self.rows[sid]={k:copy.deepcopy(v) for k,v in payload.items() if k!='access_grants'}
            self.details[sid]={'id':sid,'user_id':'owner','version_id':'revision-new','access_grants':copy.deepcopy(payload['access_grants'])}
        elif path.endswith('/update'):
            sid=payload['id']
            assert payload['expected_version_id']==self.details[sid]['version_id']
            for k in ('name','description','files','meta'):
                self.rows[sid][k]=copy.deepcopy(payload[k])
            self.details[sid]['version_id']='revision-updated'
        else:
            raise AssertionError('unowned API path: '+path)
        return {'id':sid}
    def posts(self):
        return [(path,p) for path,p in self.calls if p is not None]


class CanonicalSkills(unittest.TestCase):
    def test_ship_exact12_and_all_supporting_files_without_body_in_summary(self):
        self.assertEqual(POLICY['source_dirs'],['/'+d for d in AUTHORITATIVE])
        catalog=helper.packages(POLICY,ROOT)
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
        self.assertEqual(helper.frontmatter('---\nname: "fixture"\ndescription: |\n  one\n  two\nmetadata:\n  other: retained\n---\nbody'),('fixture','one two'))
        self.assertEqual(helper.frontmatter("---\nname: 'fixture'\ndescription: 'operator''s skill'\n---"),('fixture',"operator's skill"))
        for text in ('body only','---\nname: f\n---','---\nname: f\nname: g\ndescription: d\n---'):
            with self.assertRaises(ValueError):helper.frontmatter(text)

    def test_invalid_policy_refuses_instead_of_coercing_or_traversing(self):
        for changed in ({'managed':'true'},{'catalog':['../escape']},{'catalog':['same','same']},{'source_dirs':['/path/../escape']},{'source_dirs':'/canonical'},{'source_dirs':[]},{'source_dirs':['/a','/a']},{'source_dirs':['relative']},{'id_prefix':'bad/'},{'summary_characters':True},{'max_files':0}):
            with self.subTest(changed=changed),self.assertRaises(ValueError):
                helper.settings({'owui':{'skills':{**POLICY,**changed}}})

    def test_unmanaged_policy_does_not_authenticate_or_contact_service(self):
        toml=types.SimpleNamespace(operator_view=lambda:({},'fixture',frozenset()))
        with patch.dict('sys.modules',{'mios_toml':toml}),patch.object(helper,'operator_session') as session,patch.object(helper,'request') as request,contextlib.redirect_stdout(io.StringIO()):
            self.assertEqual(helper.main(['--apply']),0)
        session.assert_not_called();request.assert_not_called()

    def test_source_links_nonregular_files_size_and_name_mismatch_refuse(self):
        with tempfile.TemporaryDirectory() as temp:
            root=Path(temp);folder=root/'canonical/fixture';folder.mkdir(parents=True)
            source=folder/'SKILL.md';source.write_text('---\nname: fixture\ndescription: fixture\n---\nbody')
            policy={**POLICY,'source_dirs':['/canonical'],'catalog':['fixture']}
            self.assertEqual(len(helper.packages(policy,root)),1)
            link=folder/'linked';link.symlink_to(source)
            with self.assertRaises(ValueError):helper.packages(policy,root)
            link.unlink();fifo=folder/'pipe';os.mkfifo(fifo)
            with self.assertRaises(ValueError):helper.packages(policy,root)
            fifo.unlink()
            with self.assertRaises(ValueError):helper.packages({**policy,'max_file_bytes':1},root)
            source.write_text('---\nname: other\ndescription: fixture\n---\nbody')
            with self.assertRaises(ValueError):helper.packages(policy,root)

    def fixture_source(self,temp):
        root=Path(temp);folder=root/'canonical/fixture';folder.mkdir(parents=True)
        source=folder/'SKILL.md';source.write_text('---\nname: fixture\ndescription: fixture\n---\noriginal body')
        return root,folder,source,{**POLICY,'source_dirs':['/canonical'],'catalog':['fixture']}

    def test_each_slug_comes_from_exactly_one_configured_tree(self):
        with tempfile.TemporaryDirectory() as temp:
            root,folder,source,policy=self.fixture_source(temp)
            other=root/'other';other.mkdir()
            policy={**policy,'source_dirs':['/other','/canonical']}
            self.assertEqual(helper.packages(policy,root)[0]['files'][0]['content'],source.read_text())
            for missing in (['/other'],['/other','/absent']):
                with self.subTest(missing=missing),self.assertRaises((OSError,ValueError)):
                    helper.packages({**policy,'source_dirs':missing},root)
            (other/'fixture').mkdir();(other/'fixture/SKILL.md').write_text(source.read_text())
            with self.assertRaisesRegex(ValueError,'ambiguous'):helper.packages(policy,root)

    def test_denies_final_and_parent_symlinks_and_hardlinks(self):
        for kind in ('final','parent','hardlink'):
            with self.subTest(kind=kind),tempfile.TemporaryDirectory() as temp:
                root,folder,source,policy=self.fixture_source(temp)
                outside=root/'outside';outside.mkdir();secret=outside/'SKILL.md';secret.write_text('never read this secret sentinel')
                if kind=='final':source.unlink();source.symlink_to(secret)
                elif kind=='parent':folder.rename(folder.with_name('old'));folder.symlink_to(outside,target_is_directory=True)
                else:source.unlink();os.link(secret,source)
                with self.assertRaises((OSError,ValueError)):helper.packages(policy,root)

    def test_final_file_swap_to_symlink_or_fifo_is_denied_without_blocking(self):
        for kind in ('symlink','fifo'):
            with self.subTest(kind=kind),tempfile.TemporaryDirectory() as temp:
                root,folder,source,policy=self.fixture_source(temp)
                secret=root/'secret';secret.write_text('never read this secret sentinel')
                raw_open=os.open;swapped=[]
                def open_racing(name,flags,*args,**kwargs):
                    if name=='SKILL.md' and not swapped:
                        self.assertTrue(flags&os.O_NOFOLLOW);self.assertTrue(flags&os.O_NONBLOCK)
                        source.unlink()
                        if kind=='symlink':source.symlink_to(secret)
                        else:os.mkfifo(source)
                        swapped.append(True)
                    return raw_open(name,flags,*args,**kwargs)
                with patch.object(helper.os,'open',side_effect=open_racing),self.assertRaises((OSError,ValueError)):
                    helper.packages(policy,root)
                self.assertEqual(swapped,[True])

    def test_parent_swap_before_directory_open_is_denied(self):
        with tempfile.TemporaryDirectory() as temp:
            root,folder,source,policy=self.fixture_source(temp)
            outside=root/'outside';outside.mkdir();(outside/'SKILL.md').write_text('secret sentinel')
            raw_open=os.open;swapped=[]
            def open_racing(name,flags,*args,**kwargs):
                if name=='fixture' and not swapped:
                    folder.rename(folder.with_name('old'));folder.symlink_to(outside,target_is_directory=True);swapped.append(True)
                return raw_open(name,flags,*args,**kwargs)
            with patch.object(helper.os,'open',side_effect=open_racing),self.assertRaises((OSError,ValueError)):
                helper.packages(policy,root)
            self.assertEqual(swapped,[True])

    def test_parent_swap_after_directory_open_never_reads_redirected_secret(self):
        with tempfile.TemporaryDirectory() as temp:
            root,folder,source,policy=self.fixture_source(temp)
            outside=root/'outside';outside.mkdir();(outside/'SKILL.md').write_text('secret sentinel')
            raw_open=os.open;raw_read=os.read;swapped=[]
            def open_racing(name,flags,*args,**kwargs):
                if name=='SKILL.md' and not swapped:
                    folder.rename(folder.with_name('old'));folder.symlink_to(outside,target_is_directory=True);swapped.append(True)
                return raw_open(name,flags,*args,**kwargs)
            def read_checked(*args):
                data=raw_read(*args);self.assertNotIn(b'secret sentinel',data);return data
            with patch.object(helper.os,'open',side_effect=open_racing),patch.object(helper.os,'read',side_effect=read_checked),self.assertRaises(ValueError):
                helper.packages(policy,root)
            self.assertEqual(swapped,[True])

    def test_growing_file_is_bounded_and_refused(self):
        with tempfile.TemporaryDirectory() as temp:
            root,folder,source,policy=self.fixture_source(temp);policy['max_file_bytes']=128
            raw_read=os.read;reads=[]
            def read_growing(fd,size):
                if not reads:
                    with source.open('ab') as handle:handle.write(b'x'*4096)
                data=raw_read(fd,size);reads.append(len(data));return data
            with patch.object(helper.os,'read',side_effect=read_growing),self.assertRaises(ValueError):helper.packages(policy,root)
            self.assertLessEqual(sum(reads),129)

    def test_privileged_source_refuses_untrusted_owner_or_write_permissions(self):
        with patch.object(helper.os,'geteuid',return_value=0):
            for uid,mode in ((1000,0o100644),(0,0o100666),(0,0o40775)):
                with self.subTest(uid=uid,mode=mode),self.assertRaises(ValueError):helper._trusted(types.SimpleNamespace(st_uid=uid,st_mode=mode))
            helper._trusted(types.SimpleNamespace(st_uid=0,st_mode=0o100644))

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

    def test_main_and_signin_select_filtered_view_not_merged_or_global_exports(self):
        filtered={'owui':{'skills':POLICY},'identity':{'email':'fixture@example.invalid'}}
        toml=types.SimpleNamespace(operator_view=lambda **kwargs:(filtered,'filtered',frozenset()),
            load_merged=lambda:(_ for _ in ()).throw(AssertionError('full user tier requested')),
            resolved_export=lambda *args:(_ for _ in ()).throw(AssertionError('global export requested')),
            emit_exports=lambda data:{'MIOS_URLS_OPEN_WEBUI':'http://127.0.0.1:8200'} if data is filtered else (_ for _ in ()).throw(AssertionError('unfiltered view')))
        credentials=types.SimpleNamespace(operator_load=lambda:(filtered,'filtered',frozenset()),surface_password=lambda *args:{'value':'existing fixture password'},RANDOM_OPT_IN='fixture-random')
        with patch.dict('sys.modules',{'mios_toml':toml,'mios_credentials':credentials}),patch.object(helper,'packages',return_value=[]) as packages,contextlib.redirect_stdout(io.StringIO()):
            self.assertEqual(helper.main(['--export']),0)
            packages.assert_called_once_with(POLICY,Path('/'))
            with patch.object(helper,'request',return_value={'role':'admin','token':'fixture','id':'owner'}) as request:
                base,session=helper.operator_session()
            self.assertEqual(base,'http://127.0.0.1:8200')
            self.assertEqual(request.call_args.args[0],base)

    def test_owner_private_create_and_repeat_are_idempotent_no_other_API(self):
        desired=[package()];other=package('operator');other['meta']={'tags':['operator tag']}
        api=NativeAPI([other]);original=copy.deepcopy(api.rows[other['id']])
        with patch.object(helper,'request',side_effect=api.request):
            first=helper.converge('http://fixture',{'id':'owner','token':'private'},desired,True)
            second=helper.converge('http://fixture',{'id':'owner','token':'private'},desired,True)
        self.assertEqual([p['action'] for p in first['actions']],['create'])
        self.assertEqual([p['action'] for p in second['actions']],['unchanged'])
        self.assertEqual(len(api.posts()),1)
        self.assertEqual(api.posts()[0][1]['access_grants'],[])
        self.assertEqual(api.rows[other['id']],original)
        self.assertFalse(first['model_config_tool_knowledge_writes'])

    def test_managed_source_refresh_preserves_activation_grants_tags_i18n(self):
        previous=package();previous['is_active']=False
        previous['meta']['tags'].append('operator-label');previous['meta']['i18n']={'fr':{'name':'Operator label'}}
        api=NativeAPI([previous]);before=copy.deepcopy(api.details[previous['id']])
        with patch.object(helper,'request',side_effect=api.request):
            result=helper.converge('http://fixture',{'id':'owner','token':'private'},[package(body='new canonical body')],True)
        self.assertEqual(result['actions'][0]['action'],'update')
        payload=api.posts()[0][1]
        self.assertEqual(payload['expected_version_id'],'revision-1')
        self.assertNotIn('is_active',payload);self.assertNotIn('access_grants',payload)
        self.assertFalse(api.rows[previous['id']]['is_active'])
        self.assertIn('operator-label',api.rows[previous['id']]['meta']['tags'])
        self.assertEqual(api.rows[previous['id']]['meta']['i18n'],previous['meta']['i18n'])
        self.assertEqual(api.details[previous['id']]['access_grants'],before['access_grants'])

    def test_any_collision_preflights_entire_set_before_first_post(self):
        wanted=[package('first'),package('second')]
        bad=package('second');bad['meta']={'tags':[]}
        api=NativeAPI([bad])
        with patch.object(helper,'request',side_effect=api.request),self.assertRaises(ValueError):
            helper.converge('http://fixture',{'id':'owner','token':'private'},wanted,True)
        self.assertEqual(api.posts(),[])

    def test_operator_body_owner_name_and_missing_revision_are_not_overwritten(self):
        for change in ('body','owner','name','version','description'):
            existing=package();detail={'user_id':'owner','version_id':'revision'}
            if change=='body':existing['files'][0]['content']+=' operator edit'
            if change=='owner':detail['user_id']='someone-else'
            if change=='name':existing['name']='Operator display'
            if change=='description':existing['description']='Operator description'
            if change=='version':detail.pop('version_id')
            with self.subTest(change=change),self.assertRaises(ValueError):
                helper.import_plan([package(body='new canonical')],[existing],{existing['id']:detail},'owner')

    def test_separate_operator_name_collision_is_not_adopted(self):
        existing=package();existing['id']='operator-id'
        with self.assertRaises(ValueError):helper.import_plan([package()],[existing],{},'owner')

    def test_plan_performs_no_write(self):
        api=NativeAPI()
        with patch.object(helper,'request',side_effect=api.request):
            result=helper.converge('http://fixture',{'id':'owner','token':'private'},[package()],False)
        self.assertFalse(result['applied']);self.assertEqual(api.posts(),[])

    def test_write_lost_response_never_retries(self):
        api=NativeAPI();api.fail_write=True
        with patch.object(helper,'request',side_effect=api.request),self.assertRaises(OSError):
            helper.converge('http://fixture',{'id':'owner','token':'private'},[package()],True)
        self.assertEqual(len(api.posts()),1)

    def test_concurrent_skill_change_stops_before_next_write(self):
        api=NativeAPI();reads=0
        def request(*args,**kwargs):
            nonlocal reads
            result=api.request(*args,**kwargs)
            if args[1]=='/api/v1/skills/export':
                reads+=1
                if reads==2:result.append(package('concurrent-operator'))
            return result
        with patch.object(helper,'request',side_effect=request),self.assertRaises(ValueError):
            helper.converge('http://fixture',{'id':'owner','token':'private'},[package()],True)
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
