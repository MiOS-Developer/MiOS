package io.mios.portal;

import android.content.Context;
import android.graphics.Rect;
import android.os.Bundle;
import android.view.inputmethod.EditorInfo;
import android.view.inputmethod.InputConnection;
import android.view.inputmethod.InputConnectionWrapper;
import android.view.inputmethod.InputMethodManager;
import android.webkit.WebView;

import org.json.JSONObject;

import java.util.function.Supplier;

/**
 * Portal Home's sole prose field keeps autocomplete=off. Chromium maps that to
 * NO_SUGGESTIONS even while AUTO_CORRECT is set. Add only our IME's private hint
 * and commit only if the same top-level document and exact editor still have focus.
 * There is no page-to-native JavaScript bridge.
 */
final class PortalSwipeWebView extends WebView {
    private static final String SELECTOR = ".mh-home form.mh-ask[data-act=ask][role=search]"
            + " input[type=text][name=q][enterkeyhint=go][autocomplete=off]";
    private final Supplier<PortalUriPolicy.Origin> portalOrigin;
    private boolean homeEditor;
    private long editorGeneration;

    PortalSwipeWebView(Context context, Supplier<PortalUriPolicy.Origin> portalOrigin) {
        super(context);
        this.portalOrigin = portalOrigin;
    }

    void invalidateSwipeEditor() {
        homeEditor = false;
        editorGeneration++;
    }

    @Override
    protected void onFocusChanged(boolean focused, int direction, Rect previous) {
        if (!focused) invalidateSwipeEditor();
        super.onFocusChanged(focused, direction, previous);
    }

    @Override
    public InputConnection onCreateInputConnection(EditorInfo attrs) {
        InputConnection input = super.onCreateInputConnection(attrs);
        long generation = ++editorGeneration;
        if (input == null || !canUseHome()
                || (attrs.privateImeOptions != null && !attrs.privateImeOptions.isEmpty())
                || !PortalSwipeContract.isExpectedWebEditor(attrs.inputType, attrs.imeOptions)) {
            homeEditor = false;
            return input;
        }

        boolean advertised = homeEditor;
        evaluateJavascript(guardedScript(null), response -> {
            if (generation != editorGeneration || !canUseHome()) return;
            homeEditor = "true".equals(response);
            if (homeEditor != advertised) {
                InputMethodManager manager = getContext().getSystemService(InputMethodManager.class);
                if (manager != null) manager.restartInput(this);
            }
        });

        if (!advertised) return input;
        attrs.privateImeOptions = PortalSwipeContract.HINT;
        return new InputConnectionWrapper(input, false) {
            @Override
            public boolean performPrivateCommand(String action, Bundle data) {
                if (!PortalSwipeContract.COMMIT.equals(action)) return super.performPrivateCommand(action, data);
                String word = data == null ? null : data.getString(PortalSwipeContract.WORD);
                // InputConnection may be backed by a binder thread. All WebView state is UI-owned.
                if (PortalSwipeContract.isWord(word)) post(() -> {
                    if (generation == editorGeneration && homeEditor && canUseHome()) {
                        evaluateJavascript(guardedScript(word), null);
                    }
                });
                // Never forward a stale, malformed or rejected gesture into the editor.
                return true;
            }
        };
    }

    private boolean canUseHome() {
        return portalOrigin != null && isShown() && hasFocus()
                && PortalSwipeContract.isHomeUrl(getUrl(), portalOrigin.get());
    }

    private String guardedScript(String word) {
        PortalUriPolicy.Origin origin = portalOrigin.get();
        String finish = word == null ? "return true;"
                : "return document.execCommand('insertText',false," + JSONObject.quote(word + " ") + ");";
        return "(()=>{"
                + "if(window!==window.top||location.origin!==" + JSONObject.quote(origin.display())
                + "||location.pathname!=='/'||!document.hasFocus())return false;"
                + "const f=document.activeElement;"
                + "if(!f||!f.matches(" + JSONObject.quote(SELECTOR) + ")"
                + "||f.type!=='text'||f.readOnly||f.disabled)return false;"
                + finish + "})()";
    }
}
