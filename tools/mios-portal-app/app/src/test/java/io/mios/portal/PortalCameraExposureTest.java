package io.mios.portal;

import org.junit.Test;
import static org.junit.Assert.*;

public final class PortalCameraExposureTest {
    @Test public void rangeAndRationalStepComeFromCamera() {
        PortalCameraExposure ev = PortalCameraExposure.advertised(true, -3, 6, 1d / 3d, true);
        assertNotNull(ev);
        assertTrue(ev.lock);
        assertEquals(-3, ev.next(-3, -1));
        assertEquals(6, ev.next(6, 1));
        assertEquals(1, ev.next(0, 10));
        assertEquals(-1d, ev.ev(-3), 0.00001);
        assertEquals(2d, ev.ev(6), 0.00001);
    }

    @Test public void unavailableAeAndDegenerateCompensationFailClosed() {
        assertNull(PortalCameraExposure.advertised(false, -3, 6, 1d / 3d, true));
        assertNull(PortalCameraExposure.advertised(true, 0, 0, 1d / 3d, false));
        assertNull(PortalCameraExposure.advertised(true, 1, 3, 1d / 3d, false));
        assertNull(PortalCameraExposure.advertised(true, -3, 3, Double.NaN, false));
    }

    @Test public void lockCanExistWithoutCompensationAndDoesNotInventEv() {
        PortalCameraExposure lock = PortalCameraExposure.advertised(true, 0, 0, 0d, true);
        assertNotNull(lock);
        assertTrue(lock.lock);
        assertFalse(lock.adjusts());
        assertEquals(0, lock.next(0, 1));
        assertEquals(0d, lock.ev(0), 0d);
    }
}
