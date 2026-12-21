package io.mios.portal;

import android.text.InputType;
import android.view.inputmethod.EditorInfo;

import org.junit.Test;

import static org.junit.Assert.assertEquals;
import static org.junit.Assert.assertFalse;
import static org.junit.Assert.assertNull;
import static org.junit.Assert.assertTrue;

public class MiOSSwipeTest {
    @Test public void decodesRepeatedLettersAndIncidentalCrossings() {
        assertEquals("hello", MiOSSwipeDecoder.decode("helsao"));
        assertEquals("hello", MiOSSwipeDecoder.decode("hheeelllo"));
        assertEquals("hello", MiOSSwipeDecoder.decode("hgfdertgyuijklo"));
        assertEquals("swipe", MiOSSwipeDecoder.decode("swiippe"));
    }

    @Test public void refusesUnknownShortAndAmbiguousTraces() {
        assertNull(MiOSSwipeDecoder.decode("xqz"));
        assertNull(MiOSSwipeDecoder.decode("aaaa"));
        assertNull(MiOSSwipeDecoder.decode("hompe"));
    }

    @Test public void onlyProseEditorsCanDecode() {
        int text = InputType.TYPE_CLASS_TEXT;
        assertTrue(MiOSSwipeEditorPolicy.allows(text, 0, "example.notes", null, null));
        assertTrue(MiOSSwipeEditorPolicy.allows(text | InputType.TYPE_TEXT_VARIATION_WEB_EDIT_TEXT
                | InputType.TYPE_TEXT_FLAG_AUTO_CORRECT, 0, "example.browser", null, null));
        assertFalse(MiOSSwipeEditorPolicy.allows(InputType.TYPE_NULL, 0, "example.notes", null, null));
        assertFalse(MiOSSwipeEditorPolicy.allows(text | InputType.TYPE_TEXT_VARIATION_PASSWORD, 0, "example.notes", null, null));
        assertFalse(MiOSSwipeEditorPolicy.allows(text | InputType.TYPE_TEXT_VARIATION_URI, 0, "example.notes", null, null));
        assertFalse(MiOSSwipeEditorPolicy.allows(text | InputType.TYPE_TEXT_VARIATION_EMAIL_ADDRESS, 0, "example.notes", null, null));
        assertFalse(MiOSSwipeEditorPolicy.allows(text | InputType.TYPE_TEXT_VARIATION_WEB_EDIT_TEXT, 0, "example.browser", null, null));
        assertFalse(MiOSSwipeEditorPolicy.allows(text | InputType.TYPE_TEXT_FLAG_NO_SUGGESTIONS, 0, "example.notes", null, null));
        assertFalse(MiOSSwipeEditorPolicy.allows(text, EditorInfo.IME_FLAG_NO_PERSONALIZED_LEARNING, "example.notes", null, null));
        assertFalse(MiOSSwipeEditorPolicy.allows(text, 0, "com.termux", null, null));
        assertFalse(MiOSSwipeEditorPolicy.allows(text, 0, "example.browser", "xterm", null));
    }
}
