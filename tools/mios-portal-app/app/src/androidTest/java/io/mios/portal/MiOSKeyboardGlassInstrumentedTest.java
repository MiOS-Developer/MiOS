package io.mios.portal;

import android.graphics.Path;
import android.graphics.PathMeasure;
import android.graphics.RectF;

import androidx.test.ext.junit.runners.AndroidJUnit4;

import org.junit.Test;
import org.junit.runner.RunWith;

import static org.junit.Assert.assertTrue;

@RunWith(AndroidJUnit4.class)
public class MiOSKeyboardGlassInstrumentedTest {
    @Test public void sharedCornerPowerChangesKeyboardOutline() {
        RectF key = new RectF(0f, 0f, 42f, 44f);
        float radius = MiOSKeyboardGlass.keyRadius(key.width(), key.height(), 28f);
        Path path = new Path();
        MiOSGlassDrawable.buildContour(path, key, radius, 2f);
        float circularLength = new PathMeasure(path, true).getLength();
        MiOSGlassDrawable.buildContour(path, key, radius, 6f);
        float continuousLength = new PathMeasure(path, true).getLength();
        assertTrue("A squarer SSOT curve extends the rounded key perimeter",
                continuousLength > circularLength + 0.5f);
    }
}
