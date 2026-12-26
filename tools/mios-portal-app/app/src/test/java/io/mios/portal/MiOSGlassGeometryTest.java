package io.mios.portal;

import org.junit.Test;

import static org.junit.Assert.assertEquals;
import static org.junit.Assert.assertTrue;

public class MiOSGlassGeometryTest {

    @Test
    public void superellipseHandleMatchesGlassSurfaceQml() {
        assertEquals(0f, MiOSGlassGeometry.superellipseHandle(2.0f), 1e-6f);
        assertEquals(0f, MiOSGlassGeometry.superellipseHandle(1.5f), 1e-6f);
        // k = (2^(-1/p) - 0.5) / 0.375
        float expectedP4 = (float) ((Math.pow(2.0, -0.25) - 0.5) / 0.375);
        assertEquals(expectedP4, MiOSGlassGeometry.superellipseHandle(4.0f), 1e-5f);
        assertTrue(MiOSGlassGeometry.superellipseHandle(3.0f) > 0.5f);
    }

    @Test
    public void bevelOffsetMatchesPortalGlassPy() {
        float[] zeroDeg = MiOSGlassGeometry.bevelOffset(0f, 10f);
        assertEquals(0f, zeroDeg[0], 1e-5f);
        assertEquals(2.5f, zeroDeg[1], 1e-5f);

        float[] ninetyDeg = MiOSGlassGeometry.bevelOffset(90f, 12f);
        assertEquals(-3.0f, ninetyDeg[0], 1e-5f);
        assertEquals(0f, ninetyDeg[1], 1e-4f);
    }

    @Test
    public void frostSigmaMatchesPortalHomePy() {
        assertEquals(1.4142f, MiOSGlassGeometry.frostSigma(0.25f, 2f), 1e-3f);
        assertEquals(0f, MiOSGlassGeometry.frostSigma(-1f, 3f), 1e-6f);
        assertEquals(4f, MiOSGlassGeometry.frostSigma(1f, 0.1f), 1e-5f);
        assertEquals((float) (4.0 * Math.sqrt(5.0)), MiOSGlassGeometry.frostSigma(1f, 99f), 1e-4f);
    }

    @Test
    public void alphaAndCompositeHelpersClampCleanly() {
        int white = 0xFFFFFFFF;
        assertEquals(0x80FFFFFF, MiOSGlassGeometry.withAlpha(white, 0.5f));
        assertEquals(0x00FFFFFF, MiOSGlassGeometry.withAlpha(white, -2f));
        assertEquals(0xFFFFFFFF, MiOSGlassGeometry.withAlpha(white, 5f));

        int base = 0xFF000000;
        int over = MiOSGlassGeometry.withAlpha(0xFFFFFFFF, 1.0f);
        assertEquals(0xFFFFFFFF, MiOSGlassGeometry.compositeOver(base, over));
        assertEquals(base, MiOSGlassGeometry.compositeOver(base, 0x00FFFFFF));
    }
}
