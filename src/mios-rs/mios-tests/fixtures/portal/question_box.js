// AI-hint: Runs the script that puts a question into an assistant page's text box, against text boxes that behave differently.
// AI-related: usr/share/mios/theme/templates/portal-autoconfig.cfg.tmpl, src/mios-rs/mios-tests/src/portal/product_pages.rs
// The browser's startup file comes on standard input; the result goes out as JSON.
const fs=require('fs'),vm=require('vm');
const source=fs.readFileSync(0,'utf8').match(/^function miosPutQuestion\(\) \{[\s\S]*?^}/m)[0];
const put=async(box,way,auto,enter=()=>{})=>{
  let heard;const out=[],calls=[];
  Object.assign(box,{checkVisibility:()=>true,clientWidth:9,childNodes:[],focus(){calls.push('focus');},dispatchEvent({key}){calls.push(key);enter(box);}});
  const page={setTimeout:fn=>setImmediate(fn),KeyboardEvent:class{constructor(_,more){Object.assign(this,more);}},windowGlobalChild:{getActor:()=>({async autoSubmitClick({promptText}){calls.push('auto');auto(page,promptText);}})},
    document:{querySelectorAll:()=>box.none?[]:[box],getSelection:()=>({collapse(){}}),execCommand:(_,__,text)=>{if('value' in box)box.value+=text;else box.textContent+=text;}}};
  const ctx={content:page,addMessageListener:(_,fn)=>{heard=fn;},removeMessageListener(){},sendAsyncMessage:(_,data)=>out.push(data)};
  vm.createContext(ctx);vm.runInContext(`(${source})()`,ctx);await heard({data:{key:'k',way,question:'what is it?'}});
  return [out[0],box.value??box.textContent,calls];
};
const sends=page=>{page._autosent=true;},finds=()=>{},throws=()=>{throw new Error('gone');},takes=box=>{box.value=box.textContent='';};
(async()=>process.stdout.write(JSON.stringify({
  look:await put({textContent:''},'look',sends),none:await put({none:true,textContent:''},'look',sends),
  sent:await put({textContent:''},'send',sends),notFound:await put({textContent:''},'send',finds),broken:await put({textContent:''},'send',throws),
  entered:await put({textContent:''},'send',finds,takes),plain:await put({value:''},'send',sends,takes),
  left:await put({textContent:''},'type',sends),draft:await put({value:'my own words'},'send',sends)
})))();
