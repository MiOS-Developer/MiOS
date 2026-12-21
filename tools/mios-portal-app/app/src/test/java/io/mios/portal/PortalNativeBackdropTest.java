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
}
