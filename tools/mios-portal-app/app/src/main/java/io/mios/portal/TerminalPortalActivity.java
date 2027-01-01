package io.mios.portal;

import android.os.Bundle;

/**
 * Full-window Portal launched directly over a Terminal editor. Keep an opaque
 * background even if the user enables Glass or the first web frame is delayed.
 * Android retains the paused Terminal activity below us. Back returns to it.
 */
public final class TerminalPortalActivity extends MainActivity {
    @Override
    protected void onCreate(Bundle savedInstanceState) {
        super.onCreate(savedInstanceState);
        getWindow().getDecorView().setBackgroundColor(
                getColor(R.color.mios_page_bg) | 0xff000000);
    }
}
