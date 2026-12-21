package io.mios.portal;

/** Presentation-only handshake with the signed-in Portal Home stylesheet. */
final class PortalNativeBackdrop {
    private PortalNativeBackdrop() {}

    static boolean allowed(String url, PortalUriPolicy.Origin origin, boolean reducedTransparency) {
        return !reducedTransparency && PortalSwipeContract.isHomeUrl(url, origin);
    }

    static int opaqueBackdropColor(String url, PortalUriPolicy.Origin origin, int pageColor) {
        return PortalUriPolicy.evaluate(url, origin).isPortal() ? pageColor | 0xFF000000 : 0xFFFFFFFF;
    }

    static boolean isExactHomeGet(String original, String current, PortalUriPolicy.Origin origin) {
        return original != null && original.equals(current) && PortalSwipeContract.isHomeUrl(original, origin);
    }

    static String markerScript(PortalUriPolicy.Origin origin, boolean enable) {
        if (origin == null || !"https".equals(origin.scheme)) return "";
        String originLiteral = "'" + origin.display().replace("\\", "\\\\").replace("'", "\\'") + "'";
        // Recheck inside the execution context: the WebView may have navigated since evaluateJavascript was posted.
        String script = "(function(){const r=document.documentElement;"
                + "if(window.top!==window||!r||location.origin!==" + originLiteral
                + "||location.pathname!=='/')return false;"
                + "const marker='data-mios-native-backdrop';";
        if (!enable) return script + "r.removeAttribute(marker);return false;})()";
        return script
                + "if(!document.body||!document.querySelector('.mh-shell[data-portal-dock]')"
                + "||getComputedStyle(r).getPropertyValue('--mios-native-backdrop-contract').trim()!=='1')return false;"
                + "r.setAttribute(marker,'true');"
                + "const transparent=e=>{const s=getComputedStyle(e);"
                + "return s.backgroundImage==='none'&&s.backgroundColor==='rgba(0, 0, 0, 0)';};"
                + "if(transparent(r)&&transparent(document.body))return true;"
                + "r.removeAttribute(marker);return false;})()";
    }
}
