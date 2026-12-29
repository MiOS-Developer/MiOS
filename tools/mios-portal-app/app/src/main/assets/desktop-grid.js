// Source of phoneGrid: portal_app.py _PHONE_GRID_JS. Parity checked by test_mios_portal_app.
function phoneGrid(w,h,dpr,maxW,maxH,minShort){
  // Guacamole truncates CSS pixels * DPR on the wire. Choose the iframe first,
  // then check its actual transport size on Hyprland's 1/120 scale lattice.
  var portrait=h>=w,short=Math.min(w,h),long=Math.max(w,h);
  if(![w,h,dpr,minShort].every(function(n){return Number.isFinite(n)&&n>0;})||minShort<1||minShort>4096||short<minShort||dpr<1.25)return null;
  var capW=maxW>0?Math.min(w,maxW/dpr):w,capH=maxH>0?Math.min(h,maxH/dpr):h;
  var end=Math.floor(Math.min(portrait?capW:capH,(portrait?capH:capW)*short/long));
  var target=Math.max(minShort,Math.min(short*7/8,minShort*1.25)),best=null,score=Infinity;
  for(var a=Math.ceil(minShort/dpr);a<=Math.min(end, Math.floor(3*target/dpr));a++){
    var b=Math.round(a*long/short),iw=portrait?a:b,ih=portrait?b:a;
    if(iw>capW||ih>capH)continue;
    var rw=Math.floor(iw*dpr),rh=Math.floor(ih*dpr),small=Math.min(rw,rh);
    if(small<minShort||rw%2||rh%2)continue;
    var k=Math.min(300,Math.floor(small*120/minShort));
    while(k>120&&(rw*120%k||rh*120%k))k--;
    if(k<120||k%30!==0)continue;
    var logical=small*120/k;
    if(logical<minShort||logical>short*1.1)continue;
    // A single uniform scale keeps input coordinates and the complete picture.
    var scale=Math.min(w/iw,h/ih),gap=Math.max(w-iw*scale,h-ih*scale);
    var error=Math.abs(rw*h-rh*w)/small;
    if(gap>1||error>2)continue;
    var cost=Math.abs(logical-target)+gap*16+error*4+Math.abs(k-180)/6;
    if(cost>=score)continue;
    score=cost;
    best={width:iw,height:ih,scale:scale,left:(w-iw*scale)/2,top:(h-ih*scale)/2,pixels:[rw,rh]};
  }
  return best;
}
// Earlier Portal servers set physical sizes from rounded dimensions. Keep the
// frame's viewport and advertised wire size together until those servers update.
const view=document.getElementById("view"),frame=document.getElementById("stream");
const cfg=JSON.parse(document.getElementById("cfg").textContent);
if(!frame||!view||cfg.embed||cfg.nativeGrid===1||!window.ResizeObserver)return;
if(document.getElementById("mios-transport-grid"))return;
const sheet=document.createElement("style");
sheet.id="mios-transport-grid";document.head.appendChild(sheet);
function size(){
  const rect=view.getBoundingClientRect(),dpr=window.devicePixelRatio||1,vv=window.visualViewport;
  if(vv&&vv.scale>0&&vv.scale!==1)return;
  const w=rect.width,h=rect.height;
  const small=Math.min(window.innerWidth,window.innerHeight)<=(cfg.phoneMax||760);
  const enabled=document.documentElement.hasAttribute("data-mios-native-desktop");
  const r=small&&enabled&&!document.body.classList.contains("osk-docked")&&
      (!vv||vv.height+1>=h)&&phoneGrid(w,h,dpr,cfg.maxW,cfg.maxH,360);
  if(!r){
    if(sheet.textContent)sheet.textContent="";
    return;
  }
  const rule="html[data-mios-native-desktop] #view>#stream{width:"+r.width+"px!important;height:"+r.height+
    "px!important;left:"+r.left+"px!important;top:"+r.top+"px!important;transform:scale("+r.scale+")!important}";
  if(sheet.textContent!==rule)sheet.textContent=rule;
  const pixels=r.pixels.join("x");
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
