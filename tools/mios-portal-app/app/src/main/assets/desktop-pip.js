// Evaluated only in a committed, first-party interactive desktop. No native
// interface, credential access, page capture or cross-origin frame access.
(function (mode) {
    const root = document.documentElement, frame = document.getElementById("stream");
    const slot = "__miosAndroidPip";
    const old = window[slot];
    if (mode === "restore") {
        if (old) old.stop(true);
        return "restored";
    }
    if (mode === "check") return old ? old.check() : "lost";
    if (window.top !== window || location.pathname !== "/portal/desktop" ||
        !root.hasAttribute("data-mios-native-desktop") || !frame || document.body.hasAttribute("data-embed")) return "lost";

    const cfg = JSON.parse(document.getElementById("cfg").textContent);
    if (!cfg.signedIn || cfg.embed) return "lost";
    const live = () => {
        try {
            const w = frame.contentWindow, d = frame.contentDocument;
            if (!navigator.onLine || !d || frame !== document.getElementById("stream") ||
                w.location.origin !== location.origin || !w.location.pathname.startsWith("/portal/proxy/") ||
                !document.getElementById("state")?.hidden || document.body.dataset.stage !== "ok" ||
                document.body.classList.contains("osk-docked") ||
                !document.getElementById("mic")?.hidden ||
                !d.querySelector(".client-view .display canvas") ||
                Array.from(d.querySelectorAll("input[type=password]")).some(n => n.getClientRects().length)) return false;
            return true;
        } catch (_) { return false; }
    };
    if (!live()) return "lost";
    if (mode === "available") {
        const bar=document.getElementById("bar");
        return bar && !bar.classList.contains("hide") && !bar.querySelector(".menu.open,.menu:not([hidden])#kmenu")
            ? "available" : "folded";
    }
    if (mode !== "prepare" || old) return "lost";

    const w=frame.contentWindow, d=frame.contentDocument, bar=document.getElementById("bar");
    if (!w.Guacamole?.AudioContextFactory) return "lost";
    const context=w.Guacamole.AudioContextFactory.singleton;
    const restoreAudio=context?.state === "running";
    const wasInert=frame.inert, muted=new Map();
    const address=location.href;
    let validUntil=0, auth=null, tag="", dead=false, closing=false, timer, observer, style;
    function muteMedia() {
        for (const el of [...document.querySelectorAll("video,audio"),...d.querySelectorAll("video,audio")]) {
            if (!muted.has(el)) muted.set(el,el.muted);
            el.muted=true;
        }
    }
    function revoke() {
        if(dead||closing)return;
        dead=true;
        root.style.setProperty("visibility","hidden","important");
        if(timer)clearInterval(timer);
        if(auth)auth.abort();
    }
    function proof() {
        if(auth||dead||closing)return;
        const request=auth=new AbortController();
        const timeout=setTimeout(()=>request.abort(),4000);
        fetch("/portal/home.js",{credentials:"same-origin",mode:"same-origin",redirect:"error",
            cache:"no-store",signal:request.signal,headers:tag?{"If-None-Match":tag}:{}})
        .then(r=>{
            if(closing||dead)return;
            if(r.body)r.body.cancel().catch(()=>{});
            if(!(r.status===304&&tag)&&!(r.status===200&&/javascript/.test(r.headers.get("Content-Type")||""))){
                revoke();return;
            }
            tag=r.headers.get("ETag")||tag;
            validUntil=Date.now()+10000;
        }).catch(revoke).finally(()=>{clearTimeout(timeout);auth=null;});
    }
    function check() {
        if(dead||closing)return "lost";
        if(location.href!==address || !live() || frame.contentDocument!==d ||
            (validUntil && Date.now()>validUntil)) {revoke();return "lost";}
        try {
            const current=w.Guacamole?.AudioContextFactory?.singleton;
            if(current!==context || (current?.state==="running" && validUntil && !restoreAudio)){
                revoke();return "lost";
            }
            if(!validUntil||validUntil-Date.now()<5000)proof();
            if(current?.state==="running") {
                if(ready){revoke();return "lost";}
                return "arming";
            }
            muteMedia();
            if(!validUntil)return "arming";
            ready=true;
            return "ready";
        }catch(_){revoke();return "lost";}
    }
    let ready=false;
    function stop(restore) {
        closing=true;
        if(auth)auth.abort();
        clearInterval(timer);
        observer?.disconnect();
        window.removeEventListener("offline",revoke);
        window.removeEventListener("pagehide",revoke);
        frame.removeEventListener("load",revoke);
        d.removeEventListener("play",muteMedia,true);
        document.removeEventListener("play",muteMedia,true);
        style?.remove();
        frame.inert=wasInert;
        if(restore && !dead && live()){
            for(const [el,value] of muted)el.muted=value;
            if(restoreAudio && context?.state==="suspended")context.resume().catch(()=>{});
        }
        delete window[slot];
    }
    window[slot]={check,stop};
    try {
        if(context?.state==="running")context.suspend().catch(revoke);
        muteMedia();
        d.addEventListener("play",muteMedia,true);
        document.addEventListener("play",muteMedia,true);
        frame.blur();frame.inert=true;
        style=document.createElement("style");
        style.textContent="#bar,#kbd,.mios-osk{display:none!important}";
        document.head.appendChild(style);
        window.addEventListener("offline",revoke);
        window.addEventListener("pagehide",revoke);
        frame.addEventListener("load",revoke);
        observer=new MutationObserver(check);
        observer.observe(document.body,{attributes:true,attributeFilter:["data-stage"]});
        timer=setInterval(check,500);
        proof();
        return "arming";
    } catch (_) {stop(true);return "lost";}
})
