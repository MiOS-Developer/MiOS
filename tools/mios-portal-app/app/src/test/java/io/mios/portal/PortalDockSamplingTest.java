package io.mios.portal;

import org.junit.Test;

import static org.junit.Assert.assertArrayEquals;
import static org.junit.Assert.assertEquals;
import static org.junit.Assert.assertNull;

public class PortalDockSamplingTest {
    @Test public void samplingAdaptsToMeasuredUiCaptureCost() {
        assertEquals(0, PortalDockSampling.delayMs(100, 0, 0));
        assertEquals(60, PortalDockSampling.delayMs(120, 100, 3));
        assertEquals(140, PortalDockSampling.delayMs(120, 100, 20));
        assertEquals(380, PortalDockSampling.delayMs(120, 100, 300));
        assertEquals(0, PortalDockSampling.delayMs(300, 100, 20));
    }

    @Test public void cropClampsHaloAndLeavesFullPageOutsideBuffer() {
        assertArrayEquals(new int[]{0, 666, 390, 94},
                PortalDockSampling.crop(390, 760, 8, 690, 374, 56, 24));
        assertArrayEquals(new int[]{36, 648, 300, 104},
                PortalDockSampling.crop(390, 760, 60, 672, 252, 56, 24));
        assertNull(PortalDockSampling.crop(390, 760, -100, 672, 10, 56, 24));
    }
}
