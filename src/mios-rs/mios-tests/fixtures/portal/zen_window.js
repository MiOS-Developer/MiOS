// AI-hint: Builds a Zen or Portal window and drives its panels and fill mode, then runs its startup hook. Argument: zen, os and the steps as JSON.
// AI-related: usr/share/mios/theme/templates/portal-autoconfig.cfg.tmpl, src/mios-rs/mios-tests/src/portal/product_pages.rs
// The browser's startup file comes on standard input; the result goes out as JSON.
const fs=require('fs'),vm=require('vm');
const input=JSON.parse(process.argv[2]);
const text=fs.readFileSync(0,'utf8');
const made=[];
class El {
  constructor(doc,tag,id){Object.assign(this,{ownerDocument:doc,localName:tag,id:id||'',className:'',attrs:new Map(),children:[],heard:{},
    parentNode:null,style:{setProperty(k,v){this[k]=v;}}});made.push(this);}
  setAttribute(k,v){this.attrs.set(k,String(v));} getAttribute(k){return this.attrs.has(k)?this.attrs.get(k):null;}
  hasAttribute(k){return this.attrs.has(k);} removeAttribute(k){this.attrs.delete(k);}
  toggleAttribute(k,on=!this.attrs.has(k)){if(on)this.attrs.set(k,'');else this.attrs.delete(k);return on;}
  appendChild(c){if(c.parentNode)c.parentNode.children=c.parentNode.children.filter(x=>x!==c);c.parentNode=this;this.children.push(c);return c;}
  append(...c){c.forEach(x=>this.appendChild(x));}
  addEventListener(t,f){(this.heard[t]=this.heard[t]||[]).push(f);}
  removeEventListener(t,f){this.heard[t]=(this.heard[t]||[]).filter(g=>g!==f);}
  fire(t,ev={}){for(const f of [...(this.heard[t]||[])])f({type:t,button:0,pointerId:1,preventDefault(){},stopPropagation(){},...ev});}
  contains(x){return x===this||this.children.some(c=>c.contains(x));}
  getBoundingClientRect(){return {};} setPointerCapture(){} focus(){} fixupAndLoadURIString(){}
}
const doc={activeElement:null,createElementNS:(ns,tag)=>new El(doc,tag),createXULElement:tag=>new El(doc,tag),
  getElementById:id=>made.find(e=>e.id===id)||null};
doc.documentElement=new El(doc,'html');
// A Zen window as Zen 1.26 lays it out: the sidebar box is inside the page's box.
const at=(parent,id,tag='box')=>{const e=new El(doc,tag,id);if(parent)parent.appendChild(e);return e;};
const wrapper=input.zen?at(doc.documentElement,'zen-main-app-wrapper'):null;
const browser=at(wrapper||doc.documentElement,'browser');
const toolbox=at(browser,'navigator-toolbox','toolbox');
at(toolbox,'zen-sidebar-top-buttons','toolbar');
at(toolbox,'zen-sidebar-foot-buttons','toolbar');
at(browser,'sidebar-container');
const tabbox=at(browser,'tabbrowser-tabbox','tabbox');
at(tabbox,'sidebar-box','vbox');
const pinned=new Map(),defaults=[],locked=[],sheets=[];
const prefs={getIntPref:(k,d)=>pinned.has(k)?pinned.get(k):d,getBoolPref:(k,d)=>pinned.has(k)?pinned.get(k):d,
  setIntPref(k,v){pinned.set(k,v);},setBoolPref(k,v){pinned.set(k,v);},clearUserPref(k){pinned.delete(k);},
  addObserver(){},removeObserver(){},PREF_INVALID:0,
  getDefaultBranch:()=>({getPrefType:k=>input.zen&&k.startsWith('zen.')?128:0})};
const compact={preference:false,sets:[]};
const win=new El(doc,'window');
Object.assign(win,{document:doc,SidebarController:{inSingleTabWindow:false},innerWidth:1600,innerHeight:1000,
  desktopToDeviceScale:1,devicePixelRatio:1,performance:{now:()=>0},setTimeout:()=>1,clearTimeout(){},
  windowUtils:{loadSheetUsingURIString(s){sheets.push(decodeURIComponent(s));},USER_SHEET:2},gBrowser:{selectedBrowser:{focus(){}}},
  MutationObserver:class{constructor(f){this.f=f;}observe(){}},
  gZenCompactModeManager:{get preference(){return compact.preference;},set preference(v){compact.preference=v;compact.sets.push(v);
    win.fire('ZenCompactMode:Toggled',{detail:v});}}});
const errors=[];
const ctx={win,Services:{prefs,appinfo:{OS:input.os||'Linux'}},Cu:{reportError:e=>errors.push(String(e))},encodeURIComponent,
  miosTermEnabled:true,miosTermUrl:'http://localhost/term',miosFillDefault:false,miosHomeUrl:'home',miosConfigUrl:'configure',
  miosChatOff:()=>false,miosPanelSheet:()=>'',miosPageBeyond:()=>()=>{},watchMiOSPanels(){},hydrateChatSidebar(){},
  defaultPref(k,v){defaults.push([k,v]);},lockPref(k,v){locked.push([k,v]);}};
vm.createContext(ctx);
const part=re=>{const m=text.match(re);if(!m)throw new Error('missing '+re);return m[0].replace(/^const /,'var ');};
for(const name of ['miosTry','miosOnZen','miosZenWindow','miosTermKey','miosFillKey','miosChatUrl','miosInferenceEndpoint'])
  vm.runInContext(part(new RegExp('^const '+name+' = [\\s\\S]*?;\\n','m')),ctx);
vm.runInContext(part(/^const miosApps = \[[\s\S]*?^\];/m),ctx);
vm.runInContext(part(/^const miosPanelOptions = [\s\S]*?\n\};\n/m),ctx);
vm.runInContext(part(/^const miosPixel = .*\n/m),ctx);
vm.runInContext(part(/^const miosAdd = [\s\S]*?;\n/m),ctx);
// The Windows frame is not what this window is about.
ctx.miosWindowsWindowChrome=()=>{};
for(const name of ['miosPanelState','miosPanelPlaces','miosPanelSize','miosFillPins','miosKeyMatches','miosPinButton',
  'miosOpenLauncherApp','miosZenSheet','miosZenWindowBefore','hydrateZenChrome','hydrateMainWindowChrome','miosTermPanel'])
  vm.runInContext(part(new RegExp('^function '+name+'\\([^\\n]*\\n[\\s\\S]*?^}','m')),ctx);
// The Zen defaults: what the file sets before any window opens.
vm.runInContext(part(/^if \(miosOnZen\) \{[\s\S]*?^\}\n/m),ctx);
ctx.hydrateMainWindowChrome(win);
const root=doc.documentElement,panels=win._miosPanels||{};
const out=[];
const snap=what=>out.push({what,fill:root.hasAttribute('mios-fill'),compact:compact.preference,
  tabs:panels.tabs&&[panels.tabs.shown,panels.tabs.pinned],chat:panels.chat&&[panels.chat.shown,panels.chat.pinned]});
for(const [what,...args] of input.steps||[]){
  if(what==='pin'){panels[args[0]].show();panels[args[0]].pin(true);}
  else if(what==='fill')win._miosLayout.fill(args[0]);
  else if(what==='zen'){compact.preference=args[0];win.fire('ZenCompactMode:Toggled',{detail:args[0]});}
  else if(what==='key')win.fire('keydown',{key:'f',code:'KeyF',ctrlKey:true,altKey:true,shiftKey:false,metaKey:false,repeat:false,stopCrossProcessForwarding(){}});
  snap(what);
}
const top=doc.getElementById('zen-sidebar-top-buttons'),foot=doc.getElementById('zen-sidebar-foot-buttons');
const sheet=ctx.miosZenSheet?ctx.miosZenSheet():'';
// The window startup hook alone, with the functions it calls recorded.
const hook=text.match(/Services\.obs\.addObserver\((win => \{[\s\S]*?\n  \}), "browser-delayed-startup-finished"\);/);
if(!hook)throw new Error('no window startup hook');
const calls=[],hookCtx={win,Cu:ctx.Cu,miosTry:ctx.miosTry,miosOnZen:ctx.miosOnZen,miosZenWindow:ctx.miosZenWindow,
  ChromeUtils:{importESModule:()=>({AIWindow:{_startSchedulers:()=>calls.push('_startSchedulers')}})}};
for(const name of ['ensureMiOSSmartWindowSubsystem','allowSidebarInSmartWindow','routeSidebarToPanels','hydrateSidebarFooter','offerMiOSAgents'])
  hookCtx[name]=()=>calls.push(name);
vm.createContext(hookCtx);vm.runInContext('('+hook[1]+')(win)',hookCtx);
process.stdout.write(JSON.stringify({errors,calls,aiWindow:root.getAttribute('ai-window'),out,onZen:vm.runInContext('miosOnZen',ctx),termKey:vm.runInContext('miosTermKey',ctx),
  tabsBox:panels.tabs&&panels.tabs.box.id,chatBox:panels.chat&&panels.chat.box.id,
  chatParent:doc.getElementById('sidebar-box').parentNode.id,
  topPins:top.children.filter(c=>c.className==='mios-pin').length,
  footApps:foot.children.filter(c=>/mios-app/.test(c.className)).map(c=>c.id),
  defaults:Object.fromEntries(defaults),locked:Object.fromEntries(locked),
  navbarFixed:/#navigator-toolbox\[mios-side\] > #nav-bar \{ position: relative !important; \}/.test(sheet),
  splitterHidden:/#zen-sidebar-splitter[^{]*\{ display: none !important; \}/.test(sheet),
  zenSheetLoaded:sheets.some(s=>s.includes('#zen-sidebar-splitter'))}));
