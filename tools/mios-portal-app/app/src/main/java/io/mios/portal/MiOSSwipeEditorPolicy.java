package io.mios.portal;

import android.text.InputType;
import android.view.inputmethod.EditorInfo;

import java.util.Locale;

/** Allow word gestures only for identifiable prose editors, never raw or sensitive inputs. */
final class MiOSSwipeEditorPolicy {
    private MiOSSwipeEditorPolicy() {}

    static boolean allows(int type, int imeOptions, String packageName, String fieldName, String privateOptions) {
        if (PortalSwipeContract.isOptIn(type, imeOptions, packageName, privateOptions)) return true;
        if ((type & InputType.TYPE_MASK_CLASS) != InputType.TYPE_CLASS_TEXT
                || (type & InputType.TYPE_TEXT_FLAG_NO_SUGGESTIONS) != 0
                || (imeOptions & EditorInfo.IME_FLAG_NO_PERSONALIZED_LEARNING) != 0) return false;
        int variation = type & InputType.TYPE_MASK_VARIATION;
        boolean autoCorrect = (type & InputType.TYPE_TEXT_FLAG_AUTO_CORRECT) != 0;
        if (variation != InputType.TYPE_TEXT_VARIATION_NORMAL
                && variation != InputType.TYPE_TEXT_VARIATION_SHORT_MESSAGE
                && variation != InputType.TYPE_TEXT_VARIATION_LONG_MESSAGE
                && !(variation == InputType.TYPE_TEXT_VARIATION_WEB_EDIT_TEXT && autoCorrect)) return false;
        // Raw/custom editors often masquerade as plain multiline inputs.
        if ((type & InputType.TYPE_TEXT_FLAG_MULTI_LINE) != 0 && !autoCorrect
                && variation == InputType.TYPE_TEXT_VARIATION_NORMAL) return false;
        if (packageName == null || packageName.isEmpty()) return false;
        String context = (packageName + " " + fieldName + " " + privateOptions).toLowerCase(Locale.ROOT);
        return !(context.contains("termux") || context.contains("terminal") || context.contains("serverbox")
                || context.contains("juicessh") || context.contains("connectbot") || context.contains("termius")
                || context.contains("guacamole") || context.contains("xterm") || context.contains("ttyd")
                || context.contains("console") || context.contains("rawinput") || context.contains("raw_input")
                || context.contains("noswipe") || context.contains("password") || context.contains("addressbar")
                || context.contains("urlbar"));
    }
}
