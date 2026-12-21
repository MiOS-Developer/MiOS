package io.mios.portal;

import org.junit.Test;

import static org.junit.Assert.assertEquals;

public class MiOSKeyboardGlassTest {
    @Test public void compactKeysKeepDesktopQuarterWidthCornersInsteadOfCapsules() {
        assertEquals(8f, MiOSKeyboardGlass.keyRadius(32f, 44f, 28f), 0.01f);
        assertEquals(11f, MiOSKeyboardGlass.keyRadius(88f, 44f, 28f), 0.01f);
        assertEquals(28f, MiOSKeyboardGlass.keyRadius(160f, 160f, 28f), 0.01f);
    }

    @Test public void idleModifiersAndSelectedKeysUseDesktopOpacity() {
        assertEquals(0x12FFFFFF, MiOSKeyboardGlass.keyFill(-1, -1, 14, false, false));
        assertEquals(0x24FFFFFF, MiOSKeyboardGlass.keyFill(-1, -1, 14, true, false));
        assertEquals(0xA6D4A98F, MiOSKeyboardGlass.keyFill(-1, 0xFFD4A98F, 14, true, true));
    }
}
