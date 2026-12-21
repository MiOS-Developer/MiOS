package io.mios.portal;

import org.junit.Test;
import static org.junit.Assert.*;

public class PortalNativeBackdropTest {
    private static final PortalUriPolicy.Origin PORTAL = new PortalUriPolicy.Origin("https", "portal.test", 443);

    @Test public void exactHttpsHomeOnly() {
        assertTrue(PortalNativeBackdrop.allowed("https://portal.test/", PORTAL, false));
        assertTrue(PortalNativeBackdrop.allowed("https://portal.test:443/?mode=search#home", PORTAL, false));
        assertFalse(PortalNativeBackdrop.allowed("https://portal.test:444/", PORTAL, false));
        assertFalse(PortalNativeBackdrop.allowed("https://portal.test.evil.test/", PORTAL, false));
        assertFalse(PortalNativeBackdrop.allowed("http://portal.test/", PORTAL, false));
        assertFalse(PortalNativeBackdrop.allowed("https://portal.test/desktop", PORTAL, false));
        assertFalse(PortalNativeBackdrop.allowed("https://portal.test/login", PORTAL, false));
        assertFalse(PortalNativeBackdrop.allowed("https://portal.test/", null, false));
    }

    @Test public void loadingUsesAnOpaqueThemeOnlyForPortalOrigin() {
        assertEquals(0xFF2B2B60, PortalNativeBackdrop.opaqueBackdropColor("https://portal.test/", PORTAL, 0xAA2B2B60));
        assertEquals(0xFF2B2B60, PortalNativeBackdrop.opaqueBackdropColor("https://portal.test/login", PORTAL, 0xAA2B2B60));
        assertEquals(0xFFFFFFFF, PortalNativeBackdrop.opaqueBackdropColor("https://portal.test:444/", PORTAL, 0xAA2B2B60));
        assertEquals(0xFFFFFFFF, PortalNativeBackdrop.opaqueBackdropColor(null, PORTAL, 0xAA2B2B60));
    }

    @Test public void firstPaintRetryOnlyReplaysTheExactTrustedHomeGet() {
        String home = "https://portal.test/";
        assertTrue(PortalNativeBackdrop.isExactHomeGet(home, home, PORTAL));
        assertFalse(PortalNativeBackdrop.isExactHomeGet(home, home + "?redirect=1", PORTAL));
        assertFalse(PortalNativeBackdrop.isExactHomeGet(home, home + "login", PORTAL));
        assertFalse(PortalNativeBackdrop.isExactHomeGet(home + "login", home + "login", PORTAL));
        assertFalse(PortalNativeBackdrop.isExactHomeGet(home, null, PORTAL));
    }

    @Test public void transparencyIsAnExplicitCapabilityAndNeverEnabledForReducedTransparency() {
        assertFalse(PortalNativeBackdrop.allowed("https://portal.test/", PORTAL, true));
        String script = PortalNativeBackdrop.markerScript(PORTAL, true);
        assertTrue(script.contains("window.top!==window"));
        assertTrue(script.contains(".mh-shell[data-portal-dock]"));
        assertTrue(script.contains("--mios-native-backdrop-contract"));
        assertTrue(script.contains("transparent(r)&&transparent(document.body)"));
        assertTrue(PortalNativeBackdrop.markerScript(PORTAL, false).contains("r.removeAttribute(marker)"));
        assertEquals("", PortalNativeBackdrop.markerScript(new PortalUriPolicy.Origin("http", "portal.test", 80), true));
    }
    @Test public void probeDiagnosticsAcceptOnlyFixedQuotedValues() {
        for (PortalNativeBackdrop.Reason reason : PortalNativeBackdrop.Reason.values()) {
            assertEquals(reason, PortalNativeBackdrop.decodeReason('"' + reason.name() + '"'));
        }
        assertEquals(PortalNativeBackdrop.Reason.PROBE_UNAVAILABLE, PortalNativeBackdrop.decodeReason(null));
        assertEquals(PortalNativeBackdrop.Reason.PROBE_UNAVAILABLE, PortalNativeBackdrop.decodeReason("true"));
        assertEquals(PortalNativeBackdrop.Reason.PROBE_UNAVAILABLE,
                PortalNativeBackdrop.decodeReason("\"https://portal.test/secret\""));
        String script = PortalNativeBackdrop.markerScript(PORTAL, true);
        assertTrue(script.contains("return 'READY'"));
        assertTrue(script.contains("'CSS_OPAQUE_REDUCED_MOTION'"));
        assertTrue(script.contains("'CSS_REDUCED_TRANSPARENCY'"));
        assertTrue(script.contains("'CSS_FORCED_COLORS'"));
    }
}
