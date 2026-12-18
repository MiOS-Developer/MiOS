// AI-hint: The MiOS Portal status & goals renderer (served as GET /portal/status.js): fills the Overview's status grid from GET /portal/status with createElement/textContent only (never innerHTML), polls at the payload's refresh_s (paused while the page is hidden), and retries a failed first poll with a doubling backoff capped at RETRY_MAX_S (portal_status.status_js sets it from [portal.status].refresh_s). mios.html / home.js mount it through MiosStatus.mount.
// AI-related: /usr/lib/mios/ts/portal/bundle.ts, /usr/share/mios/portal/status.js, /usr/lib/mios/agent-pipe/mios_pipe/portal_status.py, /usr/lib/mios/ts/portal/app.ts
// AI-functions: el, tone, ago, cut, clock, verdict, render, mount
var RETRY_MAX_S=0;
var DEFAULT={card:"card",up:"up",down:"down",row:"row",name:"name",dot:"dot",kv:"kv",meta:"meta"};
function el(tag:string,cls?:string|null,text?:unknown):HTMLElement{var e=document.createElement(tag);if(cls)e.className=cls;
  if(text!=null)e.textContent=String(text);return e;}
function tone(s:string):string{return s==="ok"?"ok":((s==="refused"||s==="corrupt"||s==="unavailable"||s==="failed")?"bad":"");}
function ago(s:number|null|undefined):string{return s==null?"-":(s<120?s+"s ago":Math.round(s/60)+"m ago");}
function cut(s:unknown,n:number):string{s=String(s==null?"":s);return s.length>n?s.slice(0,n-1)+"…":s;}
function clock(ms:number):string{return new Date(ms).toLocaleTimeString();}
function verdict(p:boolean|null|undefined):string{return p===true?"pass":(p===false?"fail":"not evaluated");}
function render(j:any,ui:any):void{var c=ui.cls,g=ui.grid;
  function card(title,state){var t=tone(state),k=el("div",c.card+(t==="ok"&&c.up?" "+c.up:(t==="bad"&&c.down?" "+c.down:"")));
    k.style.cursor="default";var r=el("div",c.row);r.appendChild(el("span",c.name,title));
    r.appendChild(el("span",c.dot+" "+t));k.appendChild(r);g.appendChild(k);return k;}
  function kv(k,v){var d=el("div",c.kv);d.appendChild(el("b",null,k));
    d.appendChild(el("code",null,(v==null||v==="")?"-":v));return d;}
  g.textContent="";
  (j.nodes||[]).forEach(function(n){var k=card(n.name+(n.local?" (this node)":""),n.state==="unknown"?"":n.state);
    k.appendChild(kv("State",n.state));k.appendChild(kv("MiOS",n.mios_version));
    k.appendChild(kv("Git",n.git_branch?(n.git_branch+" @ "+cut(n.git_head||"?",13)):cut(n.git_head,13)));
    k.appendChild(kv("Dirty",n.git_dirty));k.appendChild(kv("bootc",n.bootc_state));
    if(n.booted_image)k.appendChild(kv("Booted",n.booted_image));
    if(n.staged_image)k.appendChild(kv("Staged",n.staged_image));
    k.appendChild(kv("Image",n.image_ref));k.appendChild(kv("Profile",n.profile));
    k.appendChild(kv("OS",n.os_version));k.appendChild(kv("Spec",ago(n.spec_age_s)));});
  var a=j.agents||{},ak=card("Agents (MiOS-MCP relay)",a.state);
  ak.appendChild(kv("Registered",a.total));ak.appendChild(kv("Online",a.online+" (lease-based)"));
  ak.appendChild(kv("Queued",a.pending));ak.appendChild(kv("Frame",ago(a.age_s)));
  (a.rows||[]).forEach(function(r){var st=r.online===true?"online":(r.online===false?"offline":"unknown");
    ak.appendChild(kv(cut(r.label||r.agent_id,24),(r.subagent?"sub · ":"")+r.kind+" · "+st+
      (r.pending?" · "+r.pending+" queued":"")+(r.source!=="local"?" · "+r.source:"")));});
  (a.sources||[]).forEach(function(s){if(s.source!=="local")ak.appendChild(kv("Peer "+s.source,s.presence));});
  var o=j.goal;
  if(!o)card("Goal","absent").appendChild(el("div",c.kv,"no active goal record"));
  else{var gk=card("Goal · "+o.status,o.status==="COMPLETED"?"ok":"");
    gk.appendChild(el("div",c.kv,cut(o.objective,280)));gk.appendChild(kv("Stop when",cut(o.stopping_condition,200)));
    (o.criteria||[]).forEach(function(k){gk.appendChild(kv(k.id,verdict(k.passed)+" · "+cut(k.description,140)));});
    gk.appendChild(el("div",c.meta,"criteria as last recorded, not live"));}
  (j.goals||[]).forEach(function(d){var tk=card(cut(d.title,60),"");
    (d.conditions||[]).forEach(function(k){tk.appendChild(kv(k.id,cut(k.condition,140)));});
    tk.appendChild(el("div",c.meta,"declared target · "+d.path));});
  var t=j.tasks||{},b=t.by_status||{},kk=card("Tasks",t.state);
  ["in_progress","pending","completed","incomplete","cancelled","other"].forEach(function(k){kk.appendChild(kv(k,b[k]));});
  kk.appendChild(kv("Overrides",t.overrides));if(t.invalid_lines)kk.appendChild(kv("Invalid lines",t.invalid_lines));
  (t.in_progress||[]).forEach(function(r){kk.appendChild(kv("doing",cut((r.priority?r.priority+" ":"")+r.title,120)));});
  (t.ready||[]).forEach(function(r){kk.appendChild(kv("next",cut((r.priority?r.priority+" ":"")+r.title,120)));});
  var sv=j.services||[],known=sv.filter(function(s){return s.active!=="unknown";});
  if(sv.length){var sk=card("Critical services",!known.length?"":(known.some(function(s){return s.active!=="active";})?"failed":"ok"));
    sv.forEach(function(s){sk.appendChild(kv(s.name,s.active));});}
  var src=card("Sources","");
  (j.sources||[]).forEach(function(s){src.appendChild(kv(s.name,s.state+" · "+s.detail+(s.age_s!=null?" · "+ago(s.age_s):"")));});
  if(ui.ver){var local=(j.nodes||[]).filter(function(n){return n.local;})[0];
    ui.ver.textContent=local&&local.mios_version?local.mios_version:"";}}
function mount(ui:any):{tick:()=>void}{var c:any={},k:string,timer:any=null,every=0,retry=0,last:any=null,okAt=0;
  for(k in DEFAULT)c[k]=ui.cls&&ui.cls[k]!=null?ui.cls[k]:DEFAULT[k];ui.cls=c;
  function mark(since:number|null){ui.grid.style.opacity=since==null?"":"0.5";
    if(ui.note&&last)ui.note.textContent=last.node+" · "+(since==null?clock(last.ts*1000):"stale since "+clock(since));}
  function schedule(s:number){if(timer){clearTimeout(timer);timer=null;}
    if(s>0&&!document.hidden)timer=setTimeout(tick,s*1000);}
  function failed(){if(last){mark(okAt);schedule(every);return;}
    retry=Math.min(retry?retry*2:1,RETRY_MAX_S);schedule(retry);}
  function tick(){timer=null;fetch("/portal/status",{credentials:"same-origin",cache:"no-store"})
    .then(function(r){return r.ok?r.json():null;})
    .then(function(j){if(!j||j.object!=="mios.portal.status")return failed();
      last=j;okAt=Date.now();retry=0;every=j.refresh_s>0?j.refresh_s:0;render(j,ui);
      mark(j.stale_after_s>0&&Date.now()/1000-j.ts>j.stale_after_s?j.ts*1000:null);
      if(ui.reveal)ui.reveal();schedule(every);})
    .catch(failed);}
  document.addEventListener("visibilitychange",function(){
    if(document.hidden){if(timer){clearTimeout(timer);timer=null;}}else if(!timer)tick();});
  tick();return {tick:tick};}
(window as any).MiosStatus={mount:mount};
