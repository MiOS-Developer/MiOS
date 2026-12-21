package io.mios.portal;

import android.text.InputType;
import android.view.inputmethod.EditorInfo;

import java.net.URI;

/** Narrow, app-private hint. It is never a generic WebView NO_SUGGESTIONS override. */
final class PortalSwipeContract {
    static final String PACKAGE = "io.mios.portal";
    static final String HINT = PACKAGE + ".portal-home-search-swipe";
    static final String COMMIT = PACKAGE + ".COMMIT_PORTAL_SEARCH_WORD";
    static final String WORD = "word";

    private PortalSwipeContract() {}

    static boolean isHomeUrl(String url, PortalUriPolicy.Origin configured) {
        if (configured == null || !"https".equals(configured.scheme)) return false;
        PortalUriPolicy.Evaluation decision = PortalUriPolicy.evaluate(url, configured);
        if (!decision.isPortal() || !"https".equals(decision.origin.scheme)) return false;
        String path = URI.create(decision.normalizedUrl).getRawPath();
        return "".equals(path) || "/".equals(path);
    }

    static boolean isExpectedWebEditor(int type, int options) {
        int classVariation = type & (InputType.TYPE_MASK_CLASS | InputType.TYPE_MASK_VARIATION);
        int requiredFlags = InputType.TYPE_TEXT_FLAG_AUTO_CORRECT | InputType.TYPE_TEXT_FLAG_NO_SUGGESTIONS;
        return classVariation == (InputType.TYPE_CLASS_TEXT | InputType.TYPE_TEXT_VARIATION_WEB_EDIT_TEXT)
                && (type & requiredFlags) == requiredFlags
                && (type & InputType.TYPE_TEXT_FLAG_MULTI_LINE) == 0
                && (options & EditorInfo.IME_MASK_ACTION) == EditorInfo.IME_ACTION_GO
                && (options & EditorInfo.IME_FLAG_NO_PERSONALIZED_LEARNING) == 0;
    }

    static boolean isOptIn(int type, int options, String pkg, String hint) {
        return PACKAGE.equals(pkg) && HINT.equals(hint) && isExpectedWebEditor(type, options);
    }

    static boolean isWord(String word) {
        return word != null && word.matches("[A-Za-z]{2,32}");
    }
}
