// Source of phoneGrid: portal_app.py _PHONE_GRID_JS. Parity checked by test_mios_portal_app.
function phoneGrid(w,h,dpr,maxW,maxH,minShort,previous){
  // The client truncates the child viewport times DPR before sending the
  // resize. Test both resulting axes against the compositor's 1/120 grid.
  if(![w,h,dpr,minShort].every(function(n){return Number.isFinite(n)&&n>0;})||
      minShort>4096||dpr>8||Math.max(w,h)>16384)return null;
  var portrait=h>=w,short=Math.min(w,h),long=Math.max(w,h);
  var capW=Math.min(w,(maxW>0?maxW:4096)/dpr),capH=Math.min(h,(maxH>0?maxH:4096)/dpr);
  var end=Math.floor(Math.min(portrait?capW:capH,(portrait?capH:capW)*short/long));
  var target=Math.max(minShort,Math.min(short*7/8,minShort*1.25)),best=null,score=Infinity;
  function divides(n,k){return n*120%k===0;}
  function candidate(a,b){
    var iw=portrait?a:b,ih=portrait?b:a;
    if(iw<1||ih<1||iw>capW||ih>capH)return;
    var rw=Math.floor(iw*dpr),rh=Math.floor(ih*dpr),small=Math.min(rw,rh);
    if(small<2||rw%2||rh%2||Math.max(rw,rh)>4096)return;
    var k=Math.max(120,Math.min(300,Math.floor(small*120/minShort)));
    while(k>120&&(!divides(rw,k)||!divides(rh,k)))k--;
    if(k%60!==0||!divides(rw,k)||!divides(rh,k))return;
    // The head may still be at the previous client's scale when this mode
    // arrives. Prefer sizes also clean at 1.5x and 2x. Never send a mode
    // incompatible with the previous scale in this session.
    if(previous&&(!divides(rw,previous)||!divides(rh,previous)))return;
    var logical=small*120/k,scale=Math.min(w/iw,h/ih);
    var gap=Math.max(w-iw*scale,h-ih*scale),error=Math.abs(rw*h-rh*w)/small;
    var penalty=(!divides(rw,180)||!divides(rh,180)?2:0)+
      (logical<minShort?2*short:0)+(logical>short*1.1?short:0);
    var cost=penalty+Math.abs(logical-target)+gap*16+error*4+(k===120?short/6:Math.abs(k-180)/12);
    if(cost>=score)return;
    score=cost;
    best={width:iw,height:ih,scale:scale,left:(w-iw*scale)/2,top:(h-ih*scale)/2,
      pixels:[rw,rh],scale120:k};
  }
  for(var a=end;a>0;a--){
    var b=Math.round(a*long/short);
    candidate(a,b);
    if(!best||score>short/2){
      candidate(a,b-1);candidate(a,b+1);candidate(a,b-2);candidate(a,b+2);
    }
  }
  // If no common raster exists for a transient window, callers retain
  // their last checked frame until the resize settles.
  return best;
}
// Rotation can cross the phone breakpoint for one layout (both sides
// report the old long side). Leave the mobile grid only on a stable resize.
function phoneWindow(state,notify,limit){
  if(Math.min(window.innerWidth,window.innerHeight)<=limit){
    clearTimeout(state.leave);state.leave=null;state.wide=false;return true;
  }
  if(!state.frame||state.wide)return false;
  if(!state.leave)state.leave=setTimeout(function(){state.wide=true;notify();},250);
  return true;
}
// Changing status bars, IME animation and rotation can send dozens of sizes.
// While the viewport is in motion, fit only the last verified raster locally.
function settledGrid(state,notify,w,h,dpr,maxW,maxH,minShort){
  var id=[Math.round(w*64),Math.round(h*64),dpr,maxW,maxH,minShort].join(":");
  var old=state.frame;
  if(!old||id===state.ready){
    var next=phoneGrid(w,h,dpr,maxW,maxH,minShort,old&&old.scale120);
    if(next)state.frame=next;
    state.applied=id;state.ready=null;state.pending=null;
  }else if(id===state.applied){
    clearTimeout(state.timer);state.pending=null;state.ready=null;
  }else if(state.pending!==id){
    clearTimeout(state.timer);state.pending=id;state.ready=null;
    state.timer=setTimeout(function(){state.ready=id;notify();},250);
  }
  var frame=state.frame;
  if(!frame)return null;
  var scale=Math.min(w/frame.width,h/frame.height);
  return Object.assign({},frame,{scale:scale,left:(w-frame.width*scale)/2,top:(h-frame.height*scale)/2});
}
// The first hosted grid protocol did not guard keyboard/rotation transitions.
// Negotiate locally until the server advertises the same validation contract.
const view=document.getElementById("view"),frame=document.getElementById("stream");
const cfg=JSON.parse(document.getElementById("cfg").textContent);
if(!frame||!view||cfg.embed||cfg.validatedGrid===2||!window.ResizeObserver)return;
if(document.getElementById("mios-transport-grid"))return;
const sheet=document.createElement("style");
sheet.id="mios-transport-grid";document.head.appendChild(sheet);
let state={};
function size(){
  const rect=view.getBoundingClientRect(),dpr=window.devicePixelRatio||1,vv=window.visualViewport;
  if(vv&&vv.scale>0&&vv.scale!==1)return;
  const small=phoneWindow(state,schedule,cfg.phoneMax||760);
  const enabled=document.documentElement.hasAttribute("data-mios-native-desktop");
  if(!enabled||!small){
    if(sheet.textContent)sheet.textContent="";
    clearTimeout(state.timer);clearTimeout(state.leave);state={};
    return;
  }
  // Measure the real drawable rectangle, including a docked keyboard. The
  // native parent has already applied the system IME, so never subtract twice.
  const w=rect.width,h=rect.height;
  if(w<1||h<1)return;
  const last=settledGrid(state,schedule,w,h,dpr,cfg.maxW,cfg.maxH,cfg.logicalShort||360);
  if(!last)return;
  const {scale,left,top}=last;
  const rule="html[data-mios-native-desktop] #view>#stream{width:"+last.width+"px!important;height:"+last.height+
    "px!important;left:"+left+"px!important;top:"+top+"px!important;transform:scale("+scale+")!important}";
  if(sheet.textContent!==rule)sheet.textContent=rule;
  const pixels=last.pixels.join("x");
  if(frame.getAttribute("data-pixels")!==pixels)frame.setAttribute("data-pixels",pixels);
}
let pending=false;
function schedule(){
  if(pending)return;
  pending=true;requestAnimationFrame(function(){pending=false;size();});
}
new ResizeObserver(schedule).observe(view);
new MutationObserver(schedule).observe(frame,{attributes:true,attributeFilter:["data-pixels"]});
new MutationObserver(schedule).observe(document.documentElement,{attributes:true,attributeFilter:["data-mios-native-desktop"]});
window.addEventListener("pageshow",schedule);
window.addEventListener("resize",schedule);
if(window.visualViewport)window.visualViewport.addEventListener("resize",schedule);
size();
