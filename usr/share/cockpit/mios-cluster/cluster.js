// AI-hint: The Cockpit page "Cluster": asks mios-k3s (as superuser) for a short-lived Headlamp token and the Headlamp port, shows the token with a copy button, and frames Headlamp on this machine at that port. The token never leaves this page except through the copy button.
// AI-related: /usr/libexec/mios/mios-k3s, usr/share/mios/k3s/headlamp/, usr/share/mios/mios.toml [k3s.headlamp] [ports].headlamp
/* global cockpit */
"use strict";

document.addEventListener("DOMContentLoaded", () => {
    const $ = (id) => document.getElementById(id);
    const status = (text) => { $("status").textContent = text; };
    let framed = false;

    // Headlamp speaks plain HTTP on the loopback; only the tailnet name puts HTTPS in front of it.
    // So Cockpit opened on this machine itself (https://localhost) frames http://, which browsers allow there.
    function headlampUrl(answer) {
        const host = window.location.hostname;
        const local = host === "localhost" || host === answer.loopback;
        return `${local ? "http:" : window.location.protocol}//${host}:${answer.port}/`;
    }

    function frame(answer) {
        const url = headlampUrl(answer);
        for (const id of ["frame-link", "open-link"]) $(id).href = url;
        const iframe = $("headlamp");
        iframe.addEventListener("load", () => { framed = true; });
        iframe.src = url;
        // A refused frame fires no error the page can read: offer the link after a while.
        window.setTimeout(() => { if (!framed) $("frame-note").hidden = false; }, 5000);
    }

    function token() {
        status("Asking the cluster for a token...");
        return cockpit.spawn(["/usr/libexec/mios/mios-k3s", "token", "--json"],
                             { superuser: "require", err: "message" })
            .then((out) => JSON.parse(out));
    }

    $("make-token").addEventListener("click", () => {
        token().then((answer) => {
            $("token").value = answer.token;
            $("duration").textContent = answer.duration;
            $("token-row").hidden = false;
            status("Paste it into Headlamp's sign-in. Make a new one when it runs out.");
            if (!$("headlamp").src) frame(answer);
        }).catch((err) => status(`No token: ${err.message || err}`));
    });

    $("show-token").addEventListener("click", () => {
        const field = $("token");
        field.type = field.type === "password" ? "text" : "password";
        $("show-token").textContent = field.type === "password" ? "Show" : "Hide";
    });

    $("copy-token").addEventListener("click", () => {
        const value = $("token").value;
        const done = () => status("Copied.");
        if (navigator.clipboard && window.isSecureContext) {
            navigator.clipboard.writeText(value).then(done, () => status("Copy refused; select the token and copy it."));
        } else {
            const field = $("token");
            field.type = "text";
            field.select();
            status(document.execCommand("copy") ? "Copied." : "Select the token and copy it.");
        }
    });

    // Headlamp's port comes with the token (mios-k3s token --json): the frame opens with the first token.
    status("Make a token to open Headlamp.");
});
