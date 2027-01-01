package io.mios.portal;

import android.content.ActivityNotFoundException;
import android.content.Intent;
import android.inputmethodservice.InputMethodService;
import android.widget.Toast;
import android.os.Bundle;
import android.os.SystemClock;
import android.text.TextUtils;
import android.view.KeyCharacterMap;
import android.view.KeyEvent;
import android.view.View;
import android.view.inputmethod.EditorInfo;
import android.view.inputmethod.InputConnection;

/**
 * MiOS Keyboard: the shared MiOS dock/login on-screen keyboard as an Android input method.
 *
 * Plain characters commit as text. With Ctrl, Alt or Super latched (the OSK's sticky modifiers) a character is sent
 * as a real key event carrying that meta state, so terminals and remote desktops receive Ctrl+C, Alt+F, Super+... as
 * on the desktop. Esc, Tab, arrows, Backspace and Enter are real key events too.
 */
public final class MiOSKeyboardService extends InputMethodService implements MiOSKeyboardView.Listener {

    private MiOSKeyboardView view;
    private final android.util.SparseBooleanArray remoteKeys = new android.util.SparseBooleanArray();

    @Override
    public View onCreateInputView() {
        PortalPreferences prefs = new PortalPreferences(this);
        MiOSThemeTokens tokens = MiOSThemeTokens.resolve(this, prefs.getThemeMode(), prefs.isReducedTransparency());
        view = new MiOSKeyboardView(this, tokens);
        view.setListener(this);
        view.setTerminalPortalKey(canShowTerminalPortal(getCurrentInputEditorInfo()));
        view.setSwipeEnabled(allowsSwipe(getCurrentInputEditorInfo()));
        return view;
    }

    @Override
    public void onStartInputView(EditorInfo info, boolean restarting) {
        super.onStartInputView(info, restarting);
        if (view != null) {
            PortalPreferences prefs = new PortalPreferences(this);
            view.setTokens(MiOSThemeTokens.resolve(this, prefs.getThemeMode(), prefs.isReducedTransparency()));
            view.setTerminalPortalKey(canShowTerminalPortal(info));
            view.setSwipeEnabled(allowsSwipe(info));
        }
    }

    @Override
    public boolean onKeyDown(int keyCode, KeyEvent event) {
        if (BuildConfig.MIOS_TV_BROWSER && isInputViewShown() && view != null
                && view.handleRemoteKeyDown(keyCode, event.getRepeatCount())) {
            remoteKeys.put(keyCode, true);
            return true;
        }
        return super.onKeyDown(keyCode, event);
    }

    @Override
    public boolean onKeyUp(int keyCode, KeyEvent event) {
        if (remoteKeys.get(keyCode)) {
            remoteKeys.delete(keyCode);
            return true;
        }
        return super.onKeyUp(keyCode, event);
    }

    @Override
    public void onFinishInputView(boolean finishingInput) {
        if (view != null) {
            view.setTerminalPortalKey(false);
            view.setSwipeEnabled(false);
        }
        super.onFinishInputView(finishingInput);
    }

    private static boolean canShowTerminalPortal(EditorInfo info) {
        return !BuildConfig.MIOS_APP_ONLY && !BuildConfig.MIOS_TV_BROWSER && info != null
                && LauncherModel.TERMINAL_PACKAGE.equals(info.packageName);
    }

    private void openTerminalPortal() {
        // Check the editor again on key release. No editor data enters the Intent.
        if (!isInputViewShown() || !canShowTerminalPortal(getCurrentInputEditorInfo())) return;
        try {
            startActivity(new Intent(this, TerminalPortalActivity.class)
                    .addFlags(Intent.FLAG_ACTIVITY_NEW_TASK));
        } catch (ActivityNotFoundException | SecurityException e) {
            Toast.makeText(this, R.string.launcher_launch_failed, Toast.LENGTH_SHORT).show();
        }
    }

    private static boolean allowsSwipe(EditorInfo info) {
        return info != null && MiOSSwipeEditorPolicy.allows(info.inputType, info.imeOptions,
                info.packageName, info.fieldName, info.privateImeOptions);
    }

    @Override
    public void onSwipeWord(String word) {
        // Recheck the active editor before writing: focus can change during a gesture.
        InputConnection ic = getCurrentInputConnection();
        EditorInfo editor = getCurrentInputEditorInfo();
        if (ic == null || chorded() || !allowsSwipe(editor)) return;
        if (PortalSwipeContract.isOptIn(editor.inputType, editor.imeOptions, editor.packageName, editor.privateImeOptions)) {
            Bundle data = new Bundle();
            data.putString(PortalSwipeContract.WORD, word);
            ic.performPrivateCommand(PortalSwipeContract.COMMIT, data);
            return; // No raw input fallback if the destination disappeared or rejected the gesture.
        }
        ic.commitText(word + " ", 1);
    }

    private void sendKey(int keyCode, int meta) {
        InputConnection ic = getCurrentInputConnection();
        if (ic == null) return;
        long now = SystemClock.uptimeMillis();
        ic.sendKeyEvent(new KeyEvent(now, now, KeyEvent.ACTION_DOWN, keyCode, 0, meta,
                KeyCharacterMap.VIRTUAL_KEYBOARD, 0, KeyEvent.FLAG_SOFT_KEYBOARD | KeyEvent.FLAG_KEEP_TOUCH_MODE));
        ic.sendKeyEvent(new KeyEvent(now, SystemClock.uptimeMillis(), KeyEvent.ACTION_UP, keyCode, 0, meta,
                KeyCharacterMap.VIRTUAL_KEYBOARD, 0, KeyEvent.FLAG_SOFT_KEYBOARD | KeyEvent.FLAG_KEEP_TOUCH_MODE));
    }

    private boolean chorded() {
        return view != null && (view.ctrl || view.alt || view.superKey);
    }

    @Override
    public void onText(String text) {
        InputConnection ic = getCurrentInputConnection();
        if (ic == null || TextUtils.isEmpty(text)) return;
        if (chorded() && text.length() == 1) {
            KeyCharacterMap map = KeyCharacterMap.load(KeyCharacterMap.VIRTUAL_KEYBOARD);
            KeyEvent[] events = map.getEvents(text.toLowerCase().toCharArray());
            if (events != null && events.length > 0) {
                int meta = view.metaState();
                for (KeyEvent ev : events) {
                    if (ev.getAction() == KeyEvent.ACTION_DOWN && !KeyEvent.isModifierKey(ev.getKeyCode())) {
                        sendKey(ev.getKeyCode(), meta);
                    }
                }
                return;
            }
        }
        ic.commitText(text, 1);
    }

    @Override
    public void onSpecial(String xkbKey) {
        int meta = view != null ? view.metaState() : 0;
        switch (xkbKey) {
            case "TerminalPortal": openTerminalPortal(); break;
            case "Escape": sendKey(KeyEvent.KEYCODE_ESCAPE, meta); break;
            case "Tab": sendKey(KeyEvent.KEYCODE_TAB, meta); break;
            case "Left": sendKey(KeyEvent.KEYCODE_DPAD_LEFT, meta); break;
            case "Right": sendKey(KeyEvent.KEYCODE_DPAD_RIGHT, meta); break;
            case "Up": sendKey(KeyEvent.KEYCODE_DPAD_UP, meta); break;
            case "Down": sendKey(KeyEvent.KEYCODE_DPAD_DOWN, meta); break;
            default: break;
        }
        if (view != null) view.releaseOneShotModifiers();
    }

    @Override
    public void onBackspace() {
        InputConnection ic = getCurrentInputConnection();
        if (ic == null) return;
        CharSequence sel = ic.getSelectedText(0);
        if (!chorded() && !TextUtils.isEmpty(sel)) {
            ic.commitText("", 1);
            return;
        }
        sendKey(KeyEvent.KEYCODE_DEL, view != null ? view.metaState() : 0);
    }

    @Override
    public void onEnter() {
        InputConnection ic = getCurrentInputConnection();
        if (ic == null) return;
        EditorInfo info = getCurrentInputEditorInfo();
        int action = info != null ? info.imeOptions & EditorInfo.IME_MASK_ACTION : EditorInfo.IME_ACTION_NONE;
        boolean multiLine = info != null && (info.inputType & android.text.InputType.TYPE_TEXT_FLAG_MULTI_LINE) != 0;
        boolean noEnterAction = info != null && (info.imeOptions & EditorInfo.IME_FLAG_NO_ENTER_ACTION) != 0;
        if (!multiLine && !noEnterAction && action != EditorInfo.IME_ACTION_NONE
                && action != EditorInfo.IME_ACTION_UNSPECIFIED) {
            ic.performEditorAction(action);
        } else {
            sendKey(KeyEvent.KEYCODE_ENTER, view != null ? view.metaState() : 0);
        }
    }
}
