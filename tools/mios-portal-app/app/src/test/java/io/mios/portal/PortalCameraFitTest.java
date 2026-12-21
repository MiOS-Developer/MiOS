package io.mios.portal;

import org.junit.Test;
import static org.junit.Assert.*;

public final class PortalCameraFitTest {
    @Test public void phonePortraitFitsWholeFrameInTallViewport() {
        PortalCameraFit f = PortalCameraFit.forPreview(484, 1030, 640, 480, 90, 0);
        assertEquals(0, f.rotation);
        assertEquals(484f, f.scaleX * 484, 0.01f);
        assertEquals(645.333f, f.scaleY * 1030, 0.01f);
    }

    @Test public void landscapeReorientsMaintainingAspectAndSymmetricBars() {
        PortalCameraFit f = PortalCameraFit.forPreview(1030, 484, 640, 480, 270, 90);
        assertEquals(-90, f.rotation);
        assertEquals(645.333f, f.scaleY * 484, 0.01f); // becomes final width
        assertEquals(484f, f.scaleX * 1030, 0.01f);    // becomes final height
    }

    @Test public void desktopNaturalLandscapeAndAllQuarterTurnsHaveUniformScale() {
        for (int rotation : new int[]{0, 90, 180, 270}) {
            PortalCameraFit f = PortalCameraFit.forPreview(500, 500, 1920, 1080, 0, rotation);
            assertEquals(-rotation, f.rotation);
            assertEquals(500f, f.scaleX * 500, 0.01f);
            assertEquals(281.25f, f.scaleY * 500, 0.01f);
        }
    }
    @Test public void fillCropsEquallyWithoutDistortingInPortraitOrLandscape() {
        PortalCameraFit f = PortalCameraFit.forPreview(484, 1030, 640, 480, 90, 0, true);
        assertEquals(1030f, f.scaleY * 1030, 0.01f);
        assertEquals(772.5f, f.scaleX * 484, 0.01f);
        assertEquals(480f / 640f, (f.scaleX * 484) / (f.scaleY * 1030), 0.0001f);

        f = PortalCameraFit.forPreview(1030, 484, 640, 480, 270, 90, true);
        assertEquals(-90, f.rotation);
        assertEquals(1030f, f.scaleY * 484, 0.01f);
        assertEquals(772.5f, f.scaleX * 1030, 0.01f);
    }

    @Test public void bothModesAreIdenticalWhenAspectMatches() {
        for (boolean fill : new boolean[]{false, true}) {
            PortalCameraFit f = PortalCameraFit.forPreview(480, 640, 640, 480, 270, 0, fill);
            assertEquals(1f, f.scaleX, 0.0001);
            assertEquals(1f, f.scaleY, 0.0001);
        }
    }
}
