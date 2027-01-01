// AI-hint: A window-less shell that closes made-up windows on two outputs and checks where the real DockReturn.qml sends them, which shader files it writes and what it tells the compositor. Says RETURN_OK or RETURN_FAILED with the reason.
// AI-related: src/mios-rs/mios-tests/src/hyprland_and_3d/lamp.rs, usr/share/mios/quickshell/DockReturn.qml
import QtQuick
import Quickshell as QS
import "./qs" as MiOS
QS.ShellRoot {
    id: root
    property Component nativeValues: Component { QtObject { property var tags; property var iconRect } }
    MiOS.DockReturn {
        id: r
        policy: ({enabled:true,duration_close_ms:440,curve:[[0.37,0.0],[0.63,1.0]],hidden_dock:"edge"})
        motion: true
        monitors: [{id:0,name:"desk"},{id:1,name:"remote"}]
        clients: []
        outputs: ({
            desk:{edge:"bottom",output_rect:[0,0,2560,1440],edge_rect:[1024,1438,512,2],visible:true,
                  icons:[{app_id:"terminal",classes:["Alacritty"],rect:[1200,1376,48,56]},{app_id:"control",classes:["Two"],rect:[1256,1376,48,56]}]},
            remote:{edge:"bottom",output_rect:[-392,75,392,824],edge_rect:[-392,897,392,2],visible:false,
                    icons:[{app_id:"terminal",classes:["Alacritty"],rect:[-392+184,75+762,40,54]}]}
        })
    }
    function runChecks() {
        let n=0
        function check(value,key) { if (!value) throw new Error(key); ++n }
        const win = {mapped:true,hidden:false,workspace:{name:"1"},monitor:0, class:"alacritty",address:"0xabc"}
        const tags = ["shader_close_default:/run/user/1000/mios-shader-glass-dissolve-close.glsl*"]
        const d = (props, t) => r.destination(Object.assign({},win,props || {}),t || tags)
        const native = nativeValues.createObject(root,{tags:tags,iconRect:[168,500,48,56]})
        const entry = {id:"terminal.desktop",startupClass:"Alacritty"}
        MiOS.DockLamp.setOutput("desk", r.outputs.desk)
        MiOS.DockLamp.recordRestore("0xabc","icon",[1200,1376,48,56])
        check(!MiOS.DockLamp.restoringWindows["0xabc"],"reversing in place must not create a tile")
        check(!MiOS.DockLamp.minimizedWindows.some(w=>w.address==="0xabc"),"no phantom minimized window")
        const basePolicy = r.policy
        r.policy = Object.assign({},basePolicy,{mesh_rows:61,mesh_columns:7})
        check(r.shader([0,0,1,1]).includes("rows = 61.0, cols = 7.0;"),"follow non-default lamp mesh")
        r.policy = basePolicy
        const click=MiOS.DockLamp.recordLaunch(entry,"desk",native.iconRect)
        const fallback=MiOS.DockLamp.recordLaunch(entry,"desk",[])
        check(click.rect[0]===168 && fallback.rect[0]===1200,"preserve measured preflight position")
        check(MiOS.DockLamp.recordLaunch(entry,"desk",[0,0,0,0]).rect[0]===1200,"recover invalid origin")
        const v = d()
        check(!!v && v[0]===1200/2560 && v[1]===1376/1440 && v[2]===48/2560 && v[3]===56/1440,"dock rect")
        check(d({class:"unknown",initialClass:"ALACRITTY"})[0]===v[0],"initial class")
        check(d({class:"control"})[0]===1256/2560,"second pin")
        check(d({class:"unmapped"})===null,"no icon")
        check(d({workspace:{name:"special:minimized"}})===null,"minimized")
        check(d({hidden:true})===null && d({mapped:false})===null,"hidden")
        check(d({monitor:22})===null,"unplug")
        check(d({},tags.concat(["shader_close:/my/effect.glsl*"]))===null,"override")
        check(d({},tags.concat(["mios-nowobbly*"]))===null,"modal")
        check(d({},[])===null,"no windowshade")
        check(d({},["shader_close_default:/run/user/1000/mios-shader-none-close.glsl*"])===null,"custom default")
        check(d({monitor:1})[0]===184/392 && d({monitor:1})[1]===822/824 && d({monitor:1})[3]===2/824,"remote hidden strip")
        const p = r.policy
        r.policy = Object.assign({},p,{hidden_dock:"icon"})
        check(d({monitor:1})[1]===762/824 && d({monitor:1})[3]===54/824,"remote icon")
        r.policy = Object.assign({},p,{enabled:false})
        check(!d(),"disabled lamp")
        r.policy = Object.assign({},p,{duration_close_ms:0})
        check(!d(),"disabled close")
        for (const bad of [-1,5001,false,440.5,"440"]) {
            r.policy = Object.assign({},p,{duration_close_ms:bad})
            check(!d(),"invalid close duration " + bad)
        }
        r.policy = Object.assign({},p,{curve:[[.2,1],["0.4); malicious",1]]})
        check(!d(),"invalid settings")
        r.policy = p
        r.motion = false
        check(!d(),"reduced motion")
        r.motion = true
        check(!r.owned("shader_close:"+r.prefix+"12.glsl;") && !r.owned("shader_close:"+r.prefix+"3.glsl*"),"strict tag")
        const clock = Date.now()
        const t = r.shaderTag(v,clock)
        check(t && r.owned(t),"write before tag")
        check(r.shaderTag(d(),clock)===t && r.pool.length===1,"share geometry")
        check(d({},tags.concat([t]))[0]===v[0],"idempotent")
        const second = r.shaderTag(d({class:"control"}),clock)
        check(!!second && second!==t && r.pool.length===2,"simultaneous requests retain distinct files")
        r.pool[0].held=true
        r.pool[1].held=true
        r.reconcile()
        const other=r.shaderTag(d({class:"control"}),clock+1)
        check(other!==t && r.owned(other) && r.pool.length===2,"no retarget of fade")
        const loc = r.outputs
        loc.desk.icons[0].rect[0]=1144
        check(d()[0]===1144/2560,"pin moved")
        check(r.shaderTag(d(),clock+2500)===t && r.pool.length===2,"slot reuse")
        loc.desk.icons[0].rect[0]=-95
        check(!d(),"outside display")
        loc.desk.icons[0].rect[0]=1200
        const events=[]
        r.compositor = {dispatch:request => events.push(request)}
        r.clients = [Object.assign({},win,{tags:native.tags}), Object.assign({},win,{class:"control",address:"0xbca",tags:tags})]
        r.reconcile()
        check(events.length===2 && events[0].includes("address:0xabc") && events[1].includes("address:0xbca"),"dispatch address")
        check(events[0].split("+shader_close:")[1]!==events[1].split("+shader_close:")[1],"distinct shader tags")
        const assigned=events[0].split('tag="+')[1].split('"')[0]
        r.clients=[Object.assign({},win,{tags:tags.concat([assigned])})]
        r.reconcile()
        check(events.length===2,"no tag churn")
        r.motion=false; r.reconcile()
        check(events.length===3 && events[2].includes("-shader_close:"),"reduced motion removes owned effect")
        r.clients=[Object.assign({},win,{tags:tags.concat([assigned]),address:'0xabc");test()'})]
        r.reconcile()
        check(events.length===3,"reject malformed address")
        console.warn("RETURN_OK",n)
    }
    Component.onCompleted: {
        QS.Quickshell.inhibitReloadPopup()
        try { runChecks() } catch(e) { console.warn("RETURN_FAILED",e) }
        Qt.callLater(Qt.quit)
    }
}
