#!/usr/bin/env -S gjs -m
// AI-hint: Generates desktop and removable-media art from the MiOS palette; run at the repo root.
// Generate desktop and removable-media art from the MiOS palette. Run at repo root.
import GLib from 'gi://GLib';
import Rsvg from 'gi://Rsvg?version=2.0';
const base='usr/share/mios', out=base+'/ventoy/autorun/glass';
const toml=new TextDecoder().decode(GLib.file_get_contents(base+'/mios.toml')[1]);
const colors=toml.split('[colors]\n')[1].split('\n[')[0];
const c=Object.fromEntries([...colors.matchAll(/^(\w+)\s*=\s*"(#[0-9a-f]{6})"/gmi)].map(m=>[m[1],m[2]]));
for(const k of ['bg','fg','primary_surface','cursor','accent','subtle','success','ink'])if(!c[k])throw Error(k);
GLib.mkdir_with_parents(out,0o755);
const art={
 m:'<path fill="'+c.fg+'" d="M23 62V23h12l15 23 15-23h12v39H66V41L53 60h-6L34 41v21Z"/><path stroke="'+c.cursor+'" d="M23 75Q36 65 50 73T77 71"/>',
 field:'<path d="M20 68l17-33 13 21 11-16 19 28H20Z"/><circle cx="66" cy="25" r="6" fill="'+c.cursor+'" stroke="none"/><path stroke="'+c.primary_surface+'" d="M24 78h52"/>',
 apps:'<rect x="22" y="22" width="23" height="23" rx="7"/><rect x="22" y="55" width="23" height="23" rx="7"/><rect x="55" y="55" width="23" height="23" rx="7"/><path stroke="'+c.primary_surface+'" d="M67 19v28M53 33h28"/>',
 repo:'<path d="M32 30v40m36-40v6c0 19-36 5-36 25"/><circle cx="32" cy="23" r="7"/><circle cx="32" cy="77" r="7"/><circle cx="68" cy="23" r="7" stroke="'+c.primary_surface+'"/>',
 data:'<ellipse cx="50" cy="30" rx="27" ry="11"/><path d="M23 30v40c0 15 54 15 54 0V30"/><path stroke="'+c.primary_surface+'" d="M23 50c0 15 54 15 54 0"/>',
 recovery:'<path d="M23 46a28 28 0 1 1 7 24M22 26v21h20"/><path stroke="'+c.cursor+'" d="M51 40v14l10 6"/>',
 files:'<path d="M18 36V24h26l9 10h29v39H18Z"/><path stroke="'+c.primary_surface+'" d="M19 44h62"/>',
 settings:'<path d="M21 31h58M21 50h58M21 69h58"/><g fill="'+c.accent+'" stroke="'+c.primary_surface+'"><circle cx="37" cy="31" r="6"/><circle cx="64" cy="50" r="6"/><circle cx="43" cy="69" r="6"/></g>',
 terminal:'<path d="M23 29l21 21-21 21"/><path stroke="'+c.primary_surface+'" d="M51 71h26"/>'
};
const enc=new TextEncoder();
function render(name,size){
 const svg='<svg xmlns="http://www.w3.org/2000/svg" width="'+size+'" height="'+size+'" viewBox="0 0 100 100"><defs><linearGradient id="g" x2=".25" y2="1"><stop stop-color="'+c.accent+'"/><stop offset="1" stop-color="'+c.bg+'"/></linearGradient></defs><rect x="1" y="1" width="98" height="98" rx="24" fill="url(#g)" stroke="'+c.subtle+'" stroke-opacity=".52" stroke-width="1.4"/><path d="M13 13Q19 5 31 5H69Q81 5 87 13" fill="none" stroke="'+c.fg+'" stroke-opacity=".25" stroke-width="1.5"/><g fill="none" stroke="'+c.fg+'" stroke-width="'+(size<=24?6:5)+'" stroke-linejoin="round" stroke-linecap="round">'+art[name]+'</g></svg>';
 const pix=Rsvg.Handle.new_from_data(enc.encode(svg)).get_pixbuf();
 return pix.save_to_bufferv('png',[],[])[1];
}
function ico(name){
 const sizes=[16,24,32,48,64,128,256], images=sizes.map(s=>render(name,s));
 let off=6+16*images.length;
 const bytes=new Uint8Array(off+images.reduce((sum,i)=>sum+i.length,0)),v=new DataView(bytes.buffer);
 v.setUint16(2,1,true);v.setUint16(4,images.length,true);
 images.forEach((img,i)=>{const p=6+i*16;bytes[p]=bytes[p+1]=sizes[i]%256;v.setUint16(p+4,1,true);v.setUint16(p+6,32,true);v.setUint32(p+8,img.length,true);v.setUint32(p+12,off,true);bytes.set(img,off);off+=img.length;});
 return bytes;
}
for(const name of Object.keys(art)){
 GLib.file_set_contents(out+'/'+name+'.png',render(name,256));
 GLib.file_set_contents(out+'/'+name+'.ico',ico(name));
}
GLib.file_set_contents(out+'/palette.json',JSON.stringify(c,null,2)+'\n');
GLib.file_set_contents(base+'/branding/icon.png',render('m',256));
for(const file of ['mios.ico','_mios-default.ico'])GLib.file_set_contents(base+'/branding/'+file,ico('m'));


// PortableApps Platform 30.6, simple modern layout. Keep OEM assets separate from app binaries.
const pa=out+'/Theme';
GLib.mkdir_with_parents(pa+'/menu_icons',0o755);
function tile(file,w,h,body,box=w+' '+h){
 const svg='<svg xmlns="http://www.w3.org/2000/svg" width="'+w+'" height="'+h+'" viewBox="0 0 '+box+'">'+body+'</svg>';
 const pixels=Rsvg.Handle.new_from_data(enc.encode(svg)).get_pixbuf();
 GLib.file_set_contents(pa+'/'+file+'.png',pixels.save_to_bufferv('png',[],[])[1]);
}
const paths={
 documents:'M5 2h9l5 5v15H5ZM14 2v6h5M9 12h6m-6 4h5',
 pictures:'M3 4h18v16H3ZM3 17l5-6 4 4 3-3 6 6M16 8a1 1 0 1 0 .01 0',
 videos:'M3 5h13v14H3ZM16 10l6-4v12l-6-4',
 music:'M9 17V5l12-2v12M9 8l12-2M9 17a3 3 0 1 1-6 0 3 3 0 1 1 6 0M21 15a3 3 0 1 1-6 0 3 3 0 1 1 6 0',
 explore:'M2 6V4h7l3 3h10v13H2ZM2 10h20',
 backup:'M4 10a9 9 0 1 1 1 8M3 4v7h6M12 7v6l4 2',
 manage_apps:'M3 3h7v7H3ZM3 14h7v7H3ZM14 14h7v7h-7ZM17.5 3v7M14 6.5h7',
 options:'M3 5h4m4 0h10M3 12h10m4 0h4M3 19h4m4 0h10M7 3h4v4H7ZM13 10h4v4h-4ZM7 17h4v4H7Z',
 help:'M12 2a10 10 0 1 1-.01 0M9 9a3 3 0 1 1 4 3q-1 .5-1 2m0 3v.2',
 search:'M10 3a7 7 0 1 1-.01 0M15 15l6 6'
};
function stroke(path,color,width=1.85){return '<path stroke="'+color+'" fill="none" stroke-linecap="round" stroke-linejoin="round" stroke-width="'+width+'" d="'+path+'"/>';}
for(const [name,path] of Object.entries(paths)){
 for(const s of name==='search'?[24]:[16,24])tile('menu_icons/'+name+(s===16?'_16':''),s,s,stroke(path,['options','manage_apps','backup'].includes(name)?c.primary_surface:c.fg,s===16?2.1:1.8),'24 24');
}
const rect=(x,y,w,h,r,color,opacity=1)=>'<rect x="'+x+'" y="'+y+'" width="'+w+'" height="'+h+'" rx="'+r+'" fill="'+color+'" opacity="'+opacity+'"/>';
tile('chrome',406,558,'<defs><linearGradient id="b" x2="0.3" y2="1"><stop stop-color="'+c.accent+'"/><stop offset="1" stop-color="'+c.bg+'"/></linearGradient></defs>'+rect(0,0,406,558,0,c.bg)+rect(0,0,406,558,22,'url(#b)')+rect(8,49,256,476,15,c.subtle,.24)+rect(9,50,254,474,14,c.ink,.94)+rect(269,50,129,474,14,c.bg,.39)+rect(9,530,254,21,10,c.bg,.9)+rect(22,1,362,1,.5,c.fg,.35));
for(const [key,x] of Object.entries({power:'M12 2v9M6 5a9 9 0 1 0 12 0',close:'M5 5l14 14M5 19 19 5',eject:'M3 15l9-11 9 11ZM4 20h16'}))tile('button_icon_'+key,12,12,stroke(x,c.fg,2.4),'24 24');
for(const side of ['left','right'])for(const [key,a] of Object.entries({normal:.1,hover:.27,pressed:.41}))tile('button_'+side+'_'+key,62,21,rect(0,0,62,21,10,c.primary_surface,a));
tile('drive_space_slider',131,13,rect(0,2,131,9,4.5,c.primary_surface));
tile('appbutton_hover',240,20,rect(0,0,240,20,10,c.accent,.93)+rect(3,5,3,10,1.5,c.cursor));
tile('folderbutton_hover',120,28,rect(0,0,120,28,12,c.subtle,.18));
tile('folderbutton_divider',120,2,rect(6,0,108,1,.5,c.subtle,.24));
const ini={
 'PortableApps.comTheme':{'PortableApps.comThemeVersion':'2.0','PortableApps.comThemeType':'Simple'},
 ThemeDetails:{Name:'MiOS Glass',Version:'1.0',Author:'MiOS'},
 ButtonApplications:{FontColor:c.fg,IconTransparentColor:'000000',DividerColor:c.accent},
 ButtonFolders:{FontColor:c.fg,FontColorWhite:c.ink},
 DriveSpace:{FontColor:c.fg,FontShadowColor:c.bg,StretchImage:'true'},
 SearchBox:{FontColor:c.fg,BackgroundColor:c.bg,BorderColor:c.accent},
 Menu:{Layout:'modern',Chrome:'custom',Matte:'none',Background:'none',DefaultBackgroundColor:'Blue',BlueBackgroundColor:c.accent}
};
GLib.file_set_contents(pa+'/PATheme.ini','; AI-hint: PortableApps menu theme of the MiOS USB stick: colours and pictures of the glass look.\r\n'+Object.entries(ini).map(([s,k])=>'['+s+']\r\n'+Object.entries(k).map(([n,v])=>n+'='+v.replace(/^#/,'')).join('\r\n')).join('\r\n\r\n')+'\r\n');
