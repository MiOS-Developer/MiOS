package io.mios.portal;

import android.text.InputType;
import android.view.inputmethod.EditorInfo;

import org.junit.Test;

import static org.junit.Assert.assertFalse;
import static org.junit.Assert.assertTrue;

public class PortalSwipeContractTest {
    private static final int WEB = InputType.TYPE_CLASS_TEXT | InputType.TYPE_TEXT_VARIATION_WEB_EDIT_TEXT;
    private static final int FLAGS = InputType.TYPE_TEXT_FLAG_AUTO_CORRECT | InputType.TYPE_TEXT_FLAG_NO_SUGGESTIONS;

    @Test public void onlyConfiguredHttpsHomeCanProbeTheField() {
        PortalUriPolicy.Origin origin = PortalUriPolicy.parsePortalOrigin("https://portal.example");
        assertTrue(PortalSwipeContract.isHomeUrl("https://portal.example/", origin));
        assertTrue(PortalSwipeContract.isHomeUrl("https://portal.example/?page=home#search", origin));
        assertFalse(PortalSwipeContract.isHomeUrl("https://portal.example/portal/desktop", origin));
        assertFalse(PortalSwipeContract.isHomeUrl("https://portal.example/terminal", origin));
        assertFalse(PortalSwipeContract.isHomeUrl("https://portal.example/%2f", origin));
        assertFalse(PortalSwipeContract.isHomeUrl("https://portal.example:8443/", origin));
        assertFalse(PortalSwipeContract.isHomeUrl("https://portal.example.evil.test/", origin));
        assertFalse(PortalSwipeContract.isHomeUrl("http://portal.example/", origin));
        assertFalse(PortalSwipeContract.isHomeUrl("http://portal.example/",
                new PortalUriPolicy.Origin("http", "portal.example", 80)));
        assertFalse(PortalSwipeContract.isHomeUrl("https://portal.example/", null));
    }

    @Test public void doesNotRelaxOtherEditorsOrTheObservedWebFieldWithoutPrivateHint() {
        String hint = PortalSwipeContract.HINT;
        int go = EditorInfo.IME_ACTION_GO;
        assertTrue(MiOSSwipeEditorPolicy.allows(0x28c0a1, 0x12000002, "io.mios.portal", null, hint));
        assertFalse(MiOSSwipeEditorPolicy.allows(0x28c0a1, 0x12000002, "io.mios.portal", null, null));
        assertFalse(MiOSSwipeEditorPolicy.allows(WEB | FLAGS, go, "another.webview", null, hint));
        assertFalse(MiOSSwipeEditorPolicy.allows(WEB | FLAGS, go, "io.mios.portal", null, hint + " other"));
        assertFalse(MiOSSwipeEditorPolicy.allows(WEB | FLAGS, go | EditorInfo.IME_FLAG_NO_PERSONALIZED_LEARNING,
                "io.mios.portal", null, hint));
        assertFalse(MiOSSwipeEditorPolicy.allows(WEB | FLAGS | InputType.TYPE_TEXT_FLAG_MULTI_LINE,
                go, "io.mios.portal", null, hint));
        assertFalse(MiOSSwipeEditorPolicy.allows(InputType.TYPE_CLASS_TEXT | InputType.TYPE_TEXT_VARIATION_URI | FLAGS,
                go, "io.mios.portal", null, hint));
        assertFalse(MiOSSwipeEditorPolicy.allows(InputType.TYPE_CLASS_TEXT | InputType.TYPE_TEXT_VARIATION_WEB_PASSWORD | FLAGS,
                go, "io.mios.portal", null, hint));
        assertFalse(MiOSSwipeEditorPolicy.allows(WEB | FLAGS, EditorInfo.IME_ACTION_NONE, "io.mios.portal", null, hint));
        assertFalse(MiOSSwipeEditorPolicy.allows(InputType.TYPE_NULL, go, "io.mios.portal", null, hint));
    }

    @Test public void privateCommandPayloadCannotContainControlOrScriptText() {
        assertTrue(PortalSwipeContract.isWord("Hello"));
        assertFalse(PortalSwipeContract.isWord("hi there"));
        assertFalse(PortalSwipeContract.isWord("hello\n"));
        assertFalse(PortalSwipeContract.isWord("');submit()"));
        assertFalse(PortalSwipeContract.isWord("a".repeat(33)));
    }
}
