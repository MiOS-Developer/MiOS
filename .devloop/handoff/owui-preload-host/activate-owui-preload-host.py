# AI-hint: Recorded host-only activation script for the Open WebUI preload-context trial; dry-run by default and never restarts compute.
# AI-related: .devloop/handoff/owui-preload-host/stage-owui-preload-host.py, .devloop/handoff/owui-preload-host/receipt.json
"""Pinned host-only OWUI module trial. Dry-run by default; never restarts compute."""
import argparse, ast, hashlib, json, os, secrets, shlex, shutil, sqlite3, subprocess, sys, tempfile, time
from pathlib import Path
import urllib.request

STAGE=Path('/var/tmp/mios-owui-preload-host-qeqliydp')
MANIFEST=STAGE/'manifest.json'
UNIT='mios-open-webui.service'
GENERATED=Path('/run/systemd/generator')/UNIT
NODES=('mios-cpu-node.service','mios-llm-light.service','mios-llm-heavy.service','mios-open-terminal.service')
PUBLIC=Path('/mnt/c/Users/user/Documents/mios-session-recovery')

def need(value,message):
    if not value: raise RuntimeError(message)
def sha(path): return hashlib.sha256(Path(path).read_bytes()).hexdigest()
def run(argv,timeout=15):
    result=subprocess.run(argv,capture_output=True,text=True,timeout=timeout)
    need(result.returncode==0,'command failed: '+Path(argv[0]).name)
    return result.stdout
def write(path,data):
    temp=path.with_name(path.name+'.next');temp.write_text(json.dumps(data,indent=2)+'\n');temp.chmod(0o600);temp.replace(path)
def state(unit):
    props=['MainPID','InvocationID','ActiveState','SubState','MemoryHigh','MemoryMax','CPUQuotaPerSecUSec','TasksMax']
    return dict(line.split('=',1) for line in run(['systemctl','show',unit]+[v for p in props for v in ['-p',p]]).splitlines() if '=' in line)
def compute(): return {u:state(u) for u in NODES}
def identity(before,after):
    return {u:all(before[u][k]==after[u][k] for k in ['MainPID','InvocationID']) for u in before}
def container(): return json.loads(run(['podman','inspect','mios-open-webui']))[0]
def mounts(value):
    return {m['Destination']:{k:m.get(k) for k in ['Type','Source','Destination','RW','Options']} for m in value['Mounts']}
def image_check(manifest):
    current=container(); local=json.loads(run(['podman','image','inspect',manifest['image_pin']]))[0]
    need(current['Image'].removeprefix('sha256:')==manifest['image_id'],'running image changed')
    need(local['Id'].removeprefix('sha256:')==manifest['image_id'],'pinned local image missing or changed')
    return current
def database_snapshot():
    db=sqlite3.connect('file:/var/lib/mios/open-webui/webui.db?mode=ro',uri=True)
    db.row_factory=sqlite3.Row
    try:
        names={r[0] for r in db.execute("SELECT name FROM sqlite_master WHERE type='table'")}
        result={}
        for table in ['config','model','tool','knowledge','knowledge_file']:
            if table not in names: continue
            rows=[{k:row[k] for k in row.keys() if k not in ('created_at','updated_at')} for row in db.execute('SELECT * FROM "'+table+'"')]
            result[table]=sorted(rows,key=lambda row:json.dumps(row,sort_keys=True))
        return result
    finally: db.close()
def owui_base():
    # The loopback Open WebUI port comes from the layered SSOT [ports].open_webui, never a literal.
    sys.path.insert(0,'/usr/lib/mios');import mios_toml
    port=mios_toml.load_merged().get('ports',{}).get('open_webui')
    if type(port) is not int or not 0<port<65536: raise SystemExit('SSOT ports.open_webui is not a valid TCP port')
    return f'http://127.0.0.1:{port}'
def request(path,token=None,payload=None):
    headers={'Content-Type':'application/json'}
    if token: headers['Authorization']='Bearer '+token
    with urllib.request.urlopen(urllib.request.Request(owui_base()+path,
            data=None if payload is None else json.dumps(payload).encode(),headers=headers),timeout=8) as response:
        return json.load(response)
def verify_model():
    sys.path.insert(0,'/usr/lib/mios');import mios_credentials as mc
    data=mc.operator_load()[0];password=mc.surface_password('owui',data)['value']
    need(password!=mc.RANDOM_OPT_IN,'existing credentials unavailable')
    token=request('/api/v1/auths/signin',payload={'email':data['identity']['email'],'password':password})['token']
    models=request('/api/models',token)['data']
    need(sum(m.get('id')=='mios-ai' for m in models)==1,'canonical model not uniquely available')
    return True
def normalize_exec(line):
    words=shlex.split(line.split('=',1)[1]);rest=[];unordered={};i=0
    while i<len(words):
        word=words[i];kind=word.split('=',1)[0]
        if kind in ('--env','--label'):
            if '=' in word:value=word.split('=',1)[1]
            else:i+=1;value=words[i]
            key=(kind,value.split('=',1)[0]);need(key not in unordered,'duplicate option requires review');unordered[key]=value
        else: rest.append(word)
        i+=1
    return rest,sorted(unordered.items())
def normalized(text):
    lines=[];deps=[]
    for line in text.splitlines():
        if line.startswith(('Wants=','Before=','After=')):
            key,value=line.split('=',1);deps.extend((key,item) for item in value.split())
        elif line.startswith('ExecStart='):lines.append(normalize_exec(line))
        else:lines.append(line)
    return lines,sorted(deps)
def generated_snapshot():
    result={}
    for directory in ['/run/systemd/generator','/run/systemd/generator.early','/run/systemd/generator.late']:
        for p in Path(directory).rglob('*'):
            if p.is_symlink():result[str(p)]=('link',os.readlink(p))
            elif p.is_file():result[str(p)]=('file',p.read_text())
    return result
def check_other_generators(before,after):
    ordering=[]
    for path in before.keys()|after.keys():
        if Path(path).name==UNIT or before.get(path)==after.get(path):continue
        need(path in before and path in after,'unexpected generated path change')
        need(before[path][0]==after[path][0]=='file','unexpected generated link change')
        need(normalized(before[path][1])==normalized(after[path][1]),'unrelated generated semantic change: '+path)
        ordering.append(path)
    return ordering
def expected_exec(manifest,after):
    file=STAGE/('owui-after.service' if after else 'owui-before.service')
    return normalize_exec(next(l for l in file.read_text().splitlines() if l.startswith('ExecStart=')))
def installed_exec():
    return normalize_exec(next(l for l in GENERATED.read_text().splitlines() if l.startswith('ExecStart=')))
def preflight(manifest):
    need(sha('/usr/bin/mios-gen')==manifest['generator_sha256'],'native generator changed')
    need(sha('/usr/libexec/podman/quadlet')==manifest['quadlet_generator_sha256'],'Quadlet generator changed')
    for path,digest in manifest['source_inputs'].items():need(sha(path)==digest,'source drift: '+path)
    for path,item in manifest['artifacts'].items():
        need(not Path(path).exists() and not Path(path).is_symlink(),'target already exists: '+path)
        need(sha(item['source'])==item['sha256'],'candidate drift')
    current=image_check(manifest)
    need(len(current['Mounts'])==12,'existing mount count changed')
    need(installed_exec()==expected_exec(manifest,False),'effective current unit differs from dryrun baseline')
    source=Path('/proc')/str(current['State']['Pid'])/'root/app/backend/open_webui/utils/middleware.py'
    need(sha(source)==manifest['before_module_sha256'],'running middleware version changed')
    ast.parse(Path(manifest['artifacts']['/usr/lib/mios/open-webui/compat/middleware.py']['source']).read_text())
    return current
def install_new(path,data,mode,receipt):
    path=Path(path);missing=[];parent=path.parent
    while not parent.exists():missing.append(parent);parent=parent.parent
    for directory in reversed(missing):
        directory.mkdir(mode=0o755);directory.chmod(0o755)
        receipt.setdefault('created_directories',[]).append(str(directory))
    temp=path.with_name('.'+path.name+'.mios-preload-'+secrets.token_hex(4))
    try:
        with temp.open('xb') as file:
            os.fchown(file.fileno(),0,0);os.fchmod(file.fileno(),mode);file.write(data);file.flush();os.fsync(file.fileno())
        os.link(temp,path)  # Atomic create, never overwrite a concurrent owner's file.
    finally:
        if temp.exists():temp.unlink()
def restart_wait(old):
    run(['systemctl','restart','--no-block',UNIT])
    deadline=time.monotonic()+180
    while time.monotonic()<deadline:
        current=state(UNIT)
        if current['ActiveState']=='active' and current['InvocationID']!=old['InvocationID']:
            try:request('/health');return current
            except Exception:pass
        time.sleep(2)
    raise RuntimeError('OWUI startup deadline exceeded')
def main():
    parser=argparse.ArgumentParser(description=__doc__)
    action=parser.add_mutually_exclusive_group();action.add_argument('--activate',action='store_true');action.add_argument('--rollback',type=Path)
    args=parser.parse_args();manifest=json.loads(MANIFEST.read_text())
    if not args.activate and not args.rollback:
        preflight(manifest)
        print(json.dumps({'dry_run':'passed','targets':list(manifest['artifacts']),'mounts_before':12,'mounts_after':13,
                          'image_pin':manifest['image_pin'],'planned_restart':UNIT,'daemon_reload_on_activate':True}))
        return
    need(os.geteuid()==0,'root required');os.umask(0o077)
    if args.rollback:
        receipt=json.loads(args.rollback.read_text());folder=args.rollback.parent
        need(folder.parent==Path('/var/tmp') and folder.name.startswith('mios-owui-preload-activation-'),'unexpected rollback receipt')
        need(receipt['manifest_sha256']==sha(MANIFEST),'manifest changed')
        for path,digest in receipt['installed'].items():need(sha(path)==digest,'installed file drift: '+path)
        # Removing the pin must never change the actual image on rollback.
        old_tag=json.loads(run(['podman','image','inspect','ghcr.io/open-webui/open-webui:main']))[0]
        need(old_tag['Id'].removeprefix('sha256:')==manifest['image_id'],'old tag moved; review rollback image first')
    else:
        current=preflight(manifest)
        need(all(s['ActiveState']=='active' and int(s['MainPID'])>0 for s in compute().values()),'a compute or terminal service is not active')
        free=int(run(['/mnt/c/Users/user/AppData/Local/Programs/Python/Python314/python.exe',
                      'C:\\Users\\user\\AppData\\Local\\MiOS\\bin\\windows-available-memory.py'],timeout=8).strip())
        need(free>=2800,'Windows headroom below 2800 MiB')
        folder=Path(tempfile.mkdtemp(prefix='mios-owui-preload-activation-',dir='/var/tmp'))
        receipt={'complete':False,'stage':str(folder),'manifest_sha256':sha(MANIFEST),'installed':{},
                 'image_id':manifest['image_id'],'windows_available_mib_before':free,'phase':'backup'}
        write(folder/'container-before.private.json',current)
        backup=folder/'source-backups';backup.mkdir()
        for path in manifest['source_inputs']:
            dest=backup/path.lstrip('/');dest.parent.mkdir(parents=True,exist_ok=True);shutil.copy2(path,dest)
    save=lambda:write(folder/'receipt.json',receipt)
    operation='rollback' if args.rollback else 'activation'
    before_nodes=compute();old=state(UNIT);before_db=database_snapshot()
    write(folder/(operation+'-database-before.private.json'),before_db)
    receipt[operation+'_compute_before']=before_nodes;save()
    try:
        before_gen=generated_snapshot();write(folder/(operation+'-generator-before.private.json'),before_gen)
        if args.rollback:
            for path in receipt['installed']:
                Path(path).unlink();receipt.setdefault('removed',[]).append(path);save()
        else:
            for path,item in manifest['artifacts'].items():
                install_new(path,Path(item['source']).read_bytes(),item['mode'],receipt)
                receipt['installed'][path]=item['sha256'];receipt['phase']='files_installed';save()
                st=Path(path).stat()
                need((st.st_uid,st.st_gid,st.st_mode&0o777)==(0,0,item['mode']) and sha(path)==item['sha256'],'installed file verification failed')
        need(all(identity(before_nodes,compute()).values()),'compute identity changed before reload')
        run(['systemctl','daemon-reload'],timeout=45)
        receipt[operation+'_daemon_reload']=True;save()
        after_gen=generated_snapshot();write(folder/(operation+'-generator-after.private.json'),after_gen)
        receipt[operation+'_ordering_only_other_deltas']=check_other_generators(before_gen,after_gen)
        need(installed_exec()==expected_exec(manifest,not args.rollback),'loaded OWUI command differs from reviewed dryrun')
        need(all(identity(before_nodes,compute()).values()),'compute identity changed during reload')
        image_check(manifest)
        receipt['phase']=operation+'_restart_queued';save();print('Restarting only Open WebUI.',flush=True)
        after=restart_wait(old);receipt[operation+'_owui_after']=after;save()
        final=image_check(manifest)
        module=Path('/proc')/str(final['State']['Pid'])/'root/app/backend/open_webui/utils/middleware.py'
        need(sha(module)==manifest['before_module_sha256' if args.rollback else 'after_module_sha256'],'effective middleware mismatch')
        baseline=json.loads((folder/'container-before.private.json').read_text())
        expected=mounts(baseline);actual=mounts(final)
        if not args.rollback:
            added=actual.pop('/app/backend/open_webui/utils/middleware.py',None)
            need(added and added['Source']=='/usr/lib/mios/open-webui/compat/middleware.py' and added['RW'] is False,'new mount missing or writable')
        need(actual==expected,'existing mounts changed')
        process_status=(Path('/proc')/str(final['State']['Pid'])/'status').read_text().splitlines()
        need('850' in next(l.split()[1:] for l in process_status if l.startswith('Groups:')),'broker group missing')
        for key in ['MemoryHigh','MemoryMax','CPUQuotaPerSecUSec','TasksMax']:need(after[key]==old[key],'resource setting changed: '+key)
        after_db=database_snapshot();write(folder/(operation+'-database-after.private.json'),after_db)
        need(after_db==before_db,'saved settings changed; inspect private snapshots, never auto-restore DB')
        receipt[operation+'_model_available']=verify_model()
        receipt[operation+'_compute_after']=compute()
        receipt[operation+'_compute_preserved']=identity(before_nodes,receipt[operation+'_compute_after'])
        need(all(receipt[operation+'_compute_preserved'].values()),'compute identity changed across OWUI restart')
        if args.rollback:
            for directory in reversed(receipt.get('created_directories',[])):
                try:Path(directory).rmdir()
                except OSError:pass
        receipt.update(complete=True,phase=operation+'_verified',saved_settings_preserved=True,existing_mounts_preserved=12)
    except BaseException as error:
        receipt.update(complete=False,error_type=type(error).__name__)
        if isinstance(error,RuntimeError):receipt['error']=str(error)
        raise
    finally:
        receipt[operation+'_compute_after']=compute();receipt[operation+'_compute_preserved']=identity(before_nodes,receipt[operation+'_compute_after']);save()
        print(json.dumps({'receipt':str(folder/'receipt.json'),'complete':receipt['complete'],'phase':receipt['phase'],
                          'compute_preserved':receipt[operation+'_compute_preserved']}))

if __name__=='__main__':
    try:main()
    except Exception as error:
        print(json.dumps({'error_type':type(error).__name__,'detail':'See private receipt; no automatic rollback performed'}),file=sys.stderr)
        raise SystemExit(1)
