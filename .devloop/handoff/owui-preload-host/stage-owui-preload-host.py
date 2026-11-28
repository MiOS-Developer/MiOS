# AI-hint: Recorded staging script for the Open WebUI preload-context trial: projects one module mount and image pin into a private stage.
# AI-related: .devloop/handoff/owui-preload-host/activate-owui-preload-host.py, .devloop/handoff/owui-preload-host/59-owui-preload-context.toml
"""Private, source-only native projection of one OWUI module mount and image pin."""
import ast, hashlib, json, os, re, shutil, subprocess, tempfile, tomllib
from pathlib import Path

BASE=Path('/var/tmp/mios-owui-preload-context-e8y9gnt4')
TREE=Path('/mnt/c/Users/user/src/mios-owui-preload-context')
OLD='a830ddb27f42a96bcf5db08107e55897ea63545acd70eacccf1c34dfec9362cf'
NEW='a51ee23bc54960640753c6f605cb3853ef53faa2388b1cfe320a5a09a2bf12e7'
MODULE='/usr/lib/mios/open-webui/compat/middleware.py'
MOUNT=MODULE+':/app/backend/open_webui/utils/middleware.py:ro'
HOST='/etc/mios/mios.d/59-owui-preload-context.toml'
DROP='/etc/containers/systemd/mios-open-webui.container.d/59-preload-context.conf'
def sha(p): return hashlib.sha256(Path(p).read_bytes()).hexdigest()
def run(cmd, **kwargs): return subprocess.check_output(cmd,timeout=20,stderr=subprocess.PIPE,**kwargs)
def fields(text):
    result={}; section=''
    for line in text.splitlines():
        line=line.strip()
        if line.startswith('['): section=line
        elif '=' in line and not line.startswith('#'):
            key,value=line.split('=',1); result.setdefault((section,key),[]).append(value)
    return result
os.umask(0o077)
assert all(not Path(p).exists() for p in [MODULE,HOST,DROP])
assert sha(BASE/'middleware.before.py')==OLD and sha(BASE/'middleware.after.py')==NEW
ast.parse((BASE/'middleware.after.py').read_text())
container=json.loads(run(['podman','inspect','mios-open-webui']))[0]
pid=container['State']['Pid']
assert sha(Path('/proc')/str(pid)/'root/app/backend/open_webui/utils/middleware.py')==OLD
image_id=container['Image'].removeprefix('sha256:')
digest=container['ImageDigest']; assert digest.startswith('sha256:')
pin='ghcr.io/open-webui/open-webui@'+digest
image=json.loads(run(['podman','image','inspect',pin]))[0]
assert image['Id'].removeprefix('sha256:')==image_id
assert len(container['Mounts'])==12
stage=Path(tempfile.mkdtemp(prefix='mios-owui-preload-host-',dir='/var/tmp'))
root=stage/'native-root'; source_hashes={}
paths=[Path('/usr/share/mios/mios.toml'),Path('/etc/mios/mios.toml')]
for directory in ['/usr/lib/mios/mios.d','/etc/mios/mios.d']:
    paths.extend(sorted(Path(directory).glob('*.toml')))
for path in paths:
    if not path.exists(): continue
    dest=root/path.relative_to('/');dest.parent.mkdir(parents=True,exist_ok=True)
    shutil.copyfile(path,dest);source_hashes[str(path)]=sha(path)
for directory in ['/etc/containers/systemd','/usr/share/containers/systemd','/run/containers/systemd']:
    path=Path(directory)
    if path.exists():
        dest=stage/'quadlet-before'/directory.lstrip('/');shutil.copytree(path,dest,symlinks=True)
        native_dest=root/directory.lstrip('/');native_dest.parent.mkdir(parents=True,exist_ok=True)
        shutil.copytree(path,native_dest,symlinks=True)
        for p in path.rglob('*'):
            if p.is_file(): source_hashes[str(p)]=sha(p)
resolved=json.loads(run(['mios-resolver','--root',str(root),'--emit','json']))['merged']
volumes=resolved['containers']['mios-open-webui']['Container']['Volume']
assert len(volumes)==12 and MOUNT not in volumes
candidate='''# AI-hint: Reviewed host-only OWUI automatic-context patch; exact upstream hash is pinned in the receipt.
# Preserve every existing native mount. Pin the existing image; no image pull or build is required.
[containers.mios-open-webui.Container]
Image = '''+json.dumps(pin)+'''
Volume = '''+json.dumps(volumes+[MOUNT],indent=2)+'\n'
tomllib.loads(candidate)
env={**os.environ,'MIOS_HOST_TOML_D':str(root/'etc/mios/mios.d')}
for variant in ['before','after']:
    if variant=='after': (root/HOST.lstrip('/')).write_text(candidate)
    out=stage/('native-'+variant)
    result=run(['mios-gen','pod-quadlets','--root',str(root),'--format','json'],
               env={**env,'MIOS_POD_OUT':str(out)})
    (stage/('native-'+variant+'.json')).write_bytes(result)
before=(stage/'native-before/mios-open-webui.container').read_text()
after=(stage/'native-after/mios-open-webui.container').read_text()
b,a=fields(before),fields(after)
assert b[('[Container]','Volume')]==volumes
assert a[('[Container]','Volume')]==b[('[Container]','Volume')]+[MOUNT]
assert a[('[Container]','Image')]==[pin]
assert a[('[Container]','GroupAdd')]==['850']
check=dict(a);check[('[Container]','Volume')]=b[('[Container]','Volume')];check[('[Container]','Image')]=b[('[Container]','Image')]
assert check==b,'Unrelated native projection delta'
dropin='[Container]\nImage='+pin+'\nVolume='+MOUNT+'\n'
shutil.copytree(stage/'quadlet-before',stage/'quadlet-after',symlinks=True)
target=stage/'quadlet-after'/DROP.lstrip('/');target.parent.mkdir(parents=True,exist_ok=True);target.write_text(dropin)
units={}; quadlet_results={}
for variant in ['before','after']:
    qroot=stage/('quadlet-'+variant)
    dirs=[str(qroot/p) for p in ['run/containers/systemd','etc/containers/systemd','usr/share/containers/systemd'] if (qroot/p).exists()]
    p=subprocess.run(['/usr/libexec/podman/quadlet','--dryrun','--no-kmsg-log'],
        env={**os.environ,'QUADLET_UNIT_DIRS':':'.join(dirs)},capture_output=True,text=True,timeout=20)
    (stage/('quadlet-'+variant+'.out')).write_text(p.stdout)
    (stage/('quadlet-'+variant+'.err')).write_text(p.stderr)
    errors=[re.sub(r'quadlet-generator\[\d+\]', 'quadlet-generator',
                   line.replace('/quadlet-'+variant+'/', '/quadlet/'))
            for line in p.stderr.splitlines() if 'unsupported key' in line or 'processing encountered' in line]
    quadlet_results[variant]={'exit':p.returncode,'errors':errors}
    chunks=re.split(r'^---(.+?)---\s*$',p.stdout,flags=re.M)
    units[variant]={chunks[i].strip():chunks[i+1] for i in range(1,len(chunks)-1,2)}
    matching=[text for name,text in units[variant].items() if name.endswith('mios-open-webui.service')]
    assert len(matching)==1, 'Cannot isolate generated OWUI unit; inspect private dryrun output'
    (stage/('owui-'+variant+'.service')).write_text(matching[0])
assert quadlet_results['before']==quadlet_results['after'],'New Quadlet conversion error'
command=next(l for l in (stage/'owui-after.service').read_text().splitlines() if l.startswith('ExecStart='))
assert '--group-add 850' in command or '--group-add=850' in command
assert MOUNT in command and pin in command and ('--network=host' in command or '--network host' in command)
artifacts=stage/'artifacts';artifacts.mkdir()
(artifacts/'59-owui-preload-context.toml').write_text(candidate)
(artifacts/'59-preload-context.conf').write_text(dropin)
shutil.copyfile(BASE/'middleware.after.py',artifacts/'middleware.py')
manifest={'stage':str(stage),'source_inputs':source_hashes,'before_module_sha256':OLD,'after_module_sha256':NEW,
          'image_id':image_id,'image_digest':digest,'image_pin':pin,'mount':MOUNT,
          'native_delta':['Container.Image pin','Container.Volume append one'],
          'quadlet_conversion':quadlet_results,
          'existing_mounts_preserved':12,'group_add':'850','network':'host',
          'generator_sha256':sha('/usr/bin/mios-gen'),'quadlet_generator_sha256':sha('/usr/libexec/podman/quadlet'),
          'artifacts':{HOST:{'source':str(artifacts/'59-owui-preload-context.toml'),'mode':420},
                       DROP:{'source':str(artifacts/'59-preload-context.conf'),'mode':420},
                       MODULE:{'source':str(artifacts/'middleware.py'),'mode':420}},
          'live_changed':False,'daemon_reload':False,'restart':False,'inference':False}
for record in manifest['artifacts'].values(): record['sha256']=sha(record['source'])
(stage/'manifest.json').write_text(json.dumps(manifest,indent=2)+'\n')
Path('/mnt/c/Users/user/Documents/mios-session-recovery/mios-owui-preload-host-stage.json').write_text(json.dumps(manifest,indent=2)+'\n')
print(json.dumps({'stage':str(stage),'native_delta':manifest['native_delta'],'existing_mounts_preserved':12,
                  'image_pin':pin,'group_add':850,'live_changed':False}))
