// AI-hint: Runs the Portal page script that tells a page it is shown in the Portal, in a page with or without the meta tag.
// AI-related: usr/share/mios/theme/templates/portal-autoconfig.cfg.tmpl, src/mios-rs/mios-tests/src/portal/product_pages.rs
// The browser's startup file comes on standard input; the result goes out as JSON.
const fs=require('fs'),vm=require('vm');
const input=JSON.parse(process.argv[2]);
const text=fs.readFileSync(0,'utf8');
const heard={},fired=[];
const root={attrs:{},hasAttribute(k){return k in this.attrs;},setAttribute(k,v){this.attrs[k]=v;}};
const doc={documentElement:root,querySelector:q=>input.meta&&q==='meta[name="mios-portal"]'?{}:null,
  dispatchEvent:ev=>fired.push(ev.type)};
const ctx={content:{document:doc,Event:class{constructor(type){this.type=type;}}},
  addEventListener:(t,f)=>(heard[t]=heard[t]||[]).push(f),addMessageListener(){},sendAsyncMessage(){}};
vm.createContext(ctx);
vm.runInContext(text.match(/^function miosPageView\([^\n]*\n[\s\S]*?^}/m)[0],ctx);
ctx.miosPageView(220,input.panels);
for(const type of input.events)for(const f of heard[type]||[])f({type,target:doc});
process.stdout.write(JSON.stringify({attrs:root.attrs,fired}));
