// AI-hint: Runs miosPageBeyond, which paints the page that comes next under the pinned panels, in a window with two tabs.
// AI-related: usr/share/mios/theme/templates/portal-autoconfig.cfg.tmpl, src/mios-rs/mios-tests/src/portal/product_pages.rs
// The browser's startup file comes on standard input; the result goes out as JSON.
const fs=require('fs'),vm=require('vm');
const match=fs.readFileSync(0,'utf8').match(/^function miosPageBeyond\([\s\S]*?\n}\n/m);
if(!match)throw new Error('missing miosPageBeyond');
const due=[],heard={},asked=[],taken=[],grounds=[];
const element=()=>{
  const self={style:{},width:0,height:0,appendChild:child=>self.child=child,scrollTo:at=>self.at=[at.left,at.top],
    getContext:()=>({save(){},restore(){},beginPath(){},rect(){},clip(){},clearRect(){self.shows=null;},fillRect(){},drawImage:from=>{self.shows=from.shows||from.tab;}})};
  return self;
};
let tab='first';
const browser=name=>({messageManager:{sendAsyncMessage:(m,data)=>asked.push([name,data.ahead])},browsingContext:{isActive:true,
  currentWindowGlobal:{drawSnapshot:async(rect,scale)=>{taken.push([name,...rect.at]);return {tab:name,width:rect.at[2]*scale,height:rect.at[3]*scale,close(){}};}}}});
const tabs={first:browser('first'),second:browser('second')};
const win={innerWidth:1000,innerHeight:600,devicePixelRatio:1,performance:{now:()=>0},DOMRect:class{constructor(...at){this.at=at;}},
  windowUtils:{setDisplayPortMarginsForElement(){}},gBrowser:{get selectedBrowser(){return tabs[tab];}},
  getGroupMessageManager:()=>({addMessageListener(name,fn){heard[name]=fn;},loadFrameScript(){}}),
  document:{documentElement:{hasAttribute:()=>false},createElementNS:element,getElementById:()=>({prepend:box=>grounds.push(box)})},
  addEventListener(type,fn){heard[type]=fn;},clearTimeout(){},clearInterval(){},setInterval(){},
  setTimeout(fn,ms){if(ms!==1000||fn.name!=='done')due.push([fn,ms]);return 1;}};
const ctx={win,miosPageView(){},miosPanelOptions:{pageBlur:20,pageRenew:1000,pageLight:0.45,transition:220}};
vm.createContext(ctx);vm.runInContext(match[0]+';this.beyond=miosPageBeyond(win)',ctx);
const view=(y,more)=>({x:0,y,inner:0,size:[800,400],zoom:1,page:1,laid:false,moves:false,left:0,right:0,top:y,bottom:5000-y,...more});
const say=(name,data)=>heard['mios:view']({target:tabs[name],data});
const settle=()=>new Promise(done=>setImmediate(done));
// The last timer is the one that counts.
const run=async(data)=>{const [fn]=due.at(-1);due.length=0;fn();say(tab,{...data,laid:true});await settle();};
const shown=()=>grounds.map(box=>box.child.width?box.child.shows:null);
(async()=>{
  const out={};
  say('first',view(1000));
  // The tabs fill the left side of the upper pane, the chat the whole lower one.
  ctx.beyond(200,{left:{left:0,top:0,width:200,height:400},right:{left:0,top:400,width:1000,height:200}});
  await run(view(1000));
  out.taken=taken.splice(0);out.shown=shown();out.at=grounds.map(box=>box.at);
  say('first',view(1150));await settle();
  out.moved=grounds.map(box=>box.at);out.still=taken.length;
  // Further than the picture goes: the old one stays until the new one is there.
  const far=view(3000);say('first',far);out.jump=[shown(),asked.at(-1)[0]];say('first',{...far,laid:true});await settle();
  out.after=taken.splice(0).map(rect=>rect[2]);out.next=due.at(-1)[1];
  // A picture that is still on its way when the tab is left is not shown, and the old tab stops.
  say('first',view(3000));due.at(-1)[0]();asked.length=0;tab='second';heard.TabSelect({detail:{previousTab:{linkedBrowser:tabs.first}}});
  out.other=shown();out.stopped=asked[0];
  say('first',{...far,laid:true});await settle();out.late=shown();
  ctx.beyond(0,{});out.hidden=[shown(),asked.at(-1)];
  process.stdout.write(JSON.stringify(out));
})().catch(error=>{console.error(error);process.exitCode=1;});
