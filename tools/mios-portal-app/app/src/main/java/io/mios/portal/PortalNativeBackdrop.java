package io.mios.portal;

import android.util.Log;
import java.util.EnumSet;

/** Presentation-only handshake with the signed-in Portal Home stylesheet. */
final class PortalNativeBackdrop {
    private PortalNativeBackdrop() {}

    enum Host { INLINE, BROWSER }
    enum Reason {
        READY, WRONG_DOCUMENT, SHELL_ABSENT, CONTRACT_ABSENT, CSS_OPAQUE,
        CSS_OPAQUE_REDUCED_MOTION, CSS_REDUCED_TRANSPARENCY, CSS_FORCED_COLORS,
        NOT_HOME, NATIVE_REDUCED_TRANSPARENCY, PROBE_UNAVAILABLE
    }

    static Reason decodeReason(String json) {
        for (Reason reason : Reason.values()) {
            if (('"' + reason.name() + '"').equals(json)) return reason;
        }
        return Reason.PROBE_UNAVAILABLE;
    }

    /** One event per enum or native cover/renderer combination, with no page-controlled text. */
    static final class Diagnostics {
        private final Host host;
        private final EnumSet<Reason> seen = EnumSet.noneOf(Reason.class);
        private int applied;

        Diagnostics(Host host) { this.host = host; }

        void note(Reason reason) {
            if (seen.add(reason)) Log.i("MiOSPortalBackdrop", "host=" + host + " probe=" + reason);
        }

        void applied(boolean opaqueCoverVisible, boolean rendererLive) {
            int state = 1 << ((opaqueCoverVisible ? 2 : 0) + (rendererLive ? 1 : 0));
            if ((applied & state) != 0) return;
            applied |= state;
            Log.i("MiOSPortalBackdrop", "host=" + host + " nativeAlphaRequested=0 cover="
                    + opaqueCoverVisible + " rendererLive=" + rendererLive);
        }
    }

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
                + "||location.pathname!=='/')return 'WRONG_DOCUMENT';"
                + "const marker='data-mios-native-backdrop';";
        if (!enable) return script + "r.removeAttribute(marker);return false;})()";
        return script
                + "if(!document.body||!document.querySelector('.mh-shell[data-portal-dock]'))return 'SHELL_ABSENT';"
                + "if(getComputedStyle(r).getPropertyValue('--mios-native-backdrop-contract').trim()!=='1')return 'CONTRACT_ABSENT';"
                + "const media=q=>window.matchMedia&&window.matchMedia(q).matches;"
                + "if(media('(forced-colors: active)')){r.removeAttribute(marker);return 'CSS_FORCED_COLORS';}"
                + "if(media('(prefers-reduced-transparency: reduce)')){r.removeAttribute(marker);return 'CSS_REDUCED_TRANSPARENCY';}"
                + "r.setAttribute(marker,'true');"
                + "const transparent=e=>{const s=getComputedStyle(e);"
                + "return s.backgroundImage==='none'&&s.backgroundColor==='rgba(0, 0, 0, 0)';};"
                + "if(transparent(r)&&transparent(document.body))return 'READY';"
                + "r.removeAttribute(marker);"
                + "return media('(prefers-reduced-motion: reduce)')?'CSS_OPAQUE_REDUCED_MOTION':'CSS_OPAQUE';})()";
    }
}
