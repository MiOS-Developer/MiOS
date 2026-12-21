package io.mios.portal;

import org.junit.Test;

import static org.junit.Assert.assertEquals;
import static org.junit.Assert.assertFalse;
import static org.junit.Assert.assertNotNull;
import static org.junit.Assert.assertNull;
import static org.junit.Assert.assertTrue;

public class MiOSHostedGlassMaterialTest {
    @Test public void tintOverFillMatchesCssPaintOrder() {
        assertEquals(0xC0AA0055, MiOSHostedGlassMaterial.overlay(0x800000FF, 0x80FF0000));
        assertEquals(0x80112233, MiOSHostedGlassMaterial.overlay(0x80112233, 0));
        assertEquals(0, MiOSHostedGlassMaterial.overlay(0, 0));
    }

    @Test public void directCssProjectionCarriesOpacityInkAndFilter() {
        MiOSHostedGlassMaterial material = MiOSHostedGlassMaterial.decode(
                "[2147483903,2164195328,603979776,4294967295,4278190080,1,1000,1120,920]");
        assertNotNull(material);
        assertEquals(0xC0AA0055, material.overlay);
        assertEquals(0x24000000, material.outline);
        assertEquals(0xFFFFFFFF, material.solid);
        assertEquals(0xFF000000, material.ink);
        assertTrue(material.opaque);
        assertEquals(1.12f, material.brightness, 0.001f);
        assertEquals(0.92f, material.contrast, 0.001f);
    }

    @Test public void rejectsMalformedUnboundedOrNonAuthoritativeMaterials() {
        assertNull(MiOSHostedGlassMaterial.decode("null"));
        assertNull(MiOSHostedGlassMaterial.decode("[4294967296,0,0,4294967295,4278190080,0,1000,1000,1000]"));
        assertNull(MiOSHostedGlassMaterial.decode("[0,0,0,16777215,4278190080,0,1000,1000,1000]"));
        assertNull(MiOSHostedGlassMaterial.decode("[0,0,0,4294967295,4278190080,2,1000,1000,1000]"));
        assertNull(MiOSHostedGlassMaterial.decode("[0,0,0,4294967295,4278190080,0,4001,1000,1000]"));
        assertNull(MiOSHostedGlassMaterial.decode("[0,0,0,4294967295,4278190080,0,1000,1000,]"));
    }

    @Test public void browserProbeIsScopedToExactHttpsPortalHomeCss() {
        String script = MainActivity.hostedGlassQuery(PortalUriPolicy.parsePortalOrigin("https://portal.example"));
        assertTrue(script.contains("window.top!==window"));
        assertTrue(script.contains("location.origin!=="));
        assertTrue(script.contains("https://portal.example"));
        assertTrue(script.contains("location.pathname!=='/'"));
        assertTrue(script.contains(".mh-shell[data-portal-dock]>.mh-top"));
        assertTrue(script.contains("--mh-fill-tint"));
        assertTrue(script.contains("--mh-g-tint"));
        assertTrue(script.contains("--mh-solid"));
        assertFalse(script.contains("querySelector('input"));
        assertFalse(script.contains("localStorage"));
        assertEquals("null", MainActivity.hostedGlassQuery(null));
        assertEquals("null", MainActivity.hostedGlassQuery(new PortalUriPolicy.Origin("http", "portal.example", 80)));
    }
}
