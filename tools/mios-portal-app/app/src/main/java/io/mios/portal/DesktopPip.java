package io.mios.portal;

import android.app.Activity;
import android.app.KeyguardManager;
import android.app.PictureInPictureParams;
import android.content.BroadcastReceiver;
import android.content.Context;
import android.content.Intent;
import android.content.IntentFilter;
import android.content.pm.PackageManager;
import android.graphics.Color;
import android.graphics.Rect;
import android.os.Build;
import android.os.Handler;
import android.os.Looper;
import android.os.PowerManager;
import android.os.SystemClock;
import android.util.Rational;
import android.view.Gravity;
import android.view.View;
import android.view.ViewGroup;
import android.view.WindowManager;
import android.view.inputmethod.InputMethodManager;
import android.webkit.WebView;
import android.widget.FrameLayout;
import android.widget.TextView;
import android.widget.Toast;

import java.io.ByteArrayOutputStream;
import java.io.IOException;
import java.io.InputStream;
import java.nio.charset.StandardCharsets;

/** Pin the current browser activity. No extra WebView, tunnel, permission or video capture. */
final class DesktopPip {
    private final Activity activity;
    private final FrameLayout root, canvas;
    private final View chrome;
    private final TextView button;
    private final Handler ui = new Handler(Looper.getMainLooper());
    private final String script;
    private final KeyguardManager lock;
    private final PowerManager power;
    private WebView page;
    private PortalUriPolicy.Origin origin;
    private int generation, width, height, accessibility;
    private boolean resumed, preparing, pinned, stopped, guarded, hadSecure, hadFocus;
    private long deadline;
    private final Runnable poll = this::sample;
    private final Runnable watchdog = () -> { if (busy()) conceal(); };
    private final BroadcastReceiver screen = new BroadcastReceiver() {
        @Override public void onReceive(Context context, Intent intent) {
            if (Intent.ACTION_SCREEN_OFF.equals(intent.getAction()) && busy()) conceal();
        }
    };

    static boolean supported(Activity a) {
        return Build.VERSION.SDK_INT >= 26 && a.getClass() == MainActivity.class
                && !BuildConfig.MIOS_TV_BROWSER
                && a.getPackageManager().hasSystemFeature(PackageManager.FEATURE_PICTURE_IN_PICTURE);
    }

    DesktopPip(Activity host, FrameLayout root, FrameLayout canvas, View chrome, TextView button) {
        this.activity=host;
        this.root=root;
        this.canvas=canvas;
        this.chrome=chrome;
        this.button=button;
        lock=host.getSystemService(KeyguardManager.class);
        power=host.getSystemService(PowerManager.class);
        script=asset(host);
        button.setVisibility(View.GONE);
        button.setFilterTouchesWhenObscured(true);
        button.setOnClickListener(v -> request());
        root.addOnLayoutChangeListener((v,l,t,r,b,ol,ot,or,ob) -> {
            if (width>0) fit(r-l,b-t);
        });
    }

    private static String asset(Activity host) {
        try (InputStream in=host.getAssets().open("desktop-pip.js");
             ByteArrayOutputStream out=new ByteArrayOutputStream()) {
            byte[] block=new byte[4096];
            for (int n; (n=in.read(block))!=-1;) out.write(block,0,n);
            return new String(out.toByteArray(), StandardCharsets.UTF_8);
        } catch (IOException e) { return ""; }
    }

    boolean busy() { return preparing || pinned; }

    void place(int top, int right, MiOSThemeTokens tokens) {
        int touch=tokens.dp(48f);
        FrameLayout.LayoutParams lp=new FrameLayout.LayoutParams(touch,touch,Gravity.TOP|Gravity.RIGHT);
        lp.rightMargin=right+Math.round(tokens.edgeMarginPx);
        lp.topMargin=top+touch+Math.round(tokens.edgeMarginPx*2);
        button.setLayoutParams(lp);
        button.setTextColor(tokens.textPrimary);
        button.setBackground(new MiOSGlassDrawable(tokens, MiOSGlassDrawable.Variant.RAISED,
                tokens.cornerRadiusSmPx, false));
    }

    void select(WebView next, PortalUriPolicy.Origin trusted) {
        if (stopped) return;
        if (page==next && java.util.Objects.equals(origin,trusted)) return;
        if (busy()) {conceal();return;}
        generation++;
        page=next; origin=trusted;
        button.setVisibility(View.GONE);
        schedule(0);
    }

    private boolean current() {
        return !stopped && !script.isEmpty() && page!=null && !activity.isFinishing()
                && !activity.isDestroyed() && MainActivity.isDesktopStream(page.getUrl(),origin)
                && page.getVisibility()==View.VISIBLE && lock!=null && !lock.isDeviceLocked()
                && !lock.isKeyguardLocked() && power!=null && power.isInteractive();
    }

    private void schedule(long delay) {
        ui.removeCallbacks(poll);
        if (!stopped && page!=null && (resumed || busy())) ui.postDelayed(poll,delay);
    }

    private String command(String action) {
        // Validate the executing document again after asynchronous navigation.
        return "(()=>{if(window.top!==window||location.origin!==" + org.json.JSONObject.quote(origin.display())
                + "||location.pathname!=='/portal/desktop')return 'lost';return (" + script + ")('" + action + "')})()";
    }

    private void sample() {
        if (!current()) {
            button.setVisibility(View.GONE);
            if (busy()) conceal();
            else schedule(800);
            return;
        }
        final int ticket=generation;
        final boolean checking=busy();
        if (checking) {
            ui.removeCallbacks(watchdog);
            ui.postDelayed(watchdog,3500);
        }
        page.evaluateJavascript(command(checking?"check":"available"), answer -> {
            if (ticket!=generation || stopped || checking!=busy()) return;
            ui.removeCallbacks(watchdog);
            if (!checking) {
                button.setVisibility(resumed && current() && "\"available\"".equals(answer)
                        ? View.VISIBLE : View.GONE);
                schedule(450);
            } else if (!current() || "\"lost\"".equals(answer)) {
                conceal();
            } else if ("\"ready\"".equals(answer)) {
                if (preparing) enter();
                schedule(500);
            } else if (pinned || SystemClock.uptimeMillis()>deadline) {
                conceal();
            } else schedule(120);
        });
    }

    private void request() {
        if (!current() || !resumed || busy() || !activity.hasWindowFocus()) return;
        button.setVisibility(View.GONE);
        preparing=true;
        final int ticket=++generation;
        deadline=SystemClock.uptimeMillis()+5500;
        ui.removeCallbacks(poll);
        ui.postDelayed(watchdog,3500);
        page.evaluateJavascript(command("prepare"), answer -> {
            if (ticket!=generation || stopped) return;
            ui.removeCallbacks(watchdog);
            if (!"\"arming\"".equals(answer) || !resumed) { restore(); return; }
            schedule(100);
        });
    }

    private void enter() {
        if (!resumed || !current() || Build.VERSION.SDK_INT<26) {restore();return;}
        Rect rect=new Rect();
        if (!page.getGlobalVisibleRect(rect) || rect.isEmpty() || canvas.getWidth()<1 || canvas.getHeight()<1) {
            restore();return;
        }
        width=canvas.getWidth(); height=canvas.getHeight();
        int[] size=aspect(width,height);
        PictureInPictureParams.Builder params=new PictureInPictureParams.Builder()
                .setAspectRatio(new Rational(size[0],size[1])).setSourceRectHint(rect);
        if (Build.VERSION.SDK_INT>=31) params.setAutoEnterEnabled(false).setSeamlessResizeEnabled(true);
        hadSecure=(activity.getWindow().getAttributes().flags & WindowManager.LayoutParams.FLAG_SECURE)!=0;
        activity.getWindow().addFlags(WindowManager.LayoutParams.FLAG_SECURE);
        guarded=true;
        IntentFilter filter=new IntentFilter(Intent.ACTION_SCREEN_OFF);
        if (Build.VERSION.SDK_INT>=33) activity.registerReceiver(screen,filter,Context.RECEIVER_NOT_EXPORTED);
        else activity.registerReceiver(screen,filter);
        InputMethodManager ime=activity.getSystemService(InputMethodManager.class);
        if (ime!=null) ime.hideSoftInputFromWindow(page.getWindowToken(),0);
        hadFocus=page.hasFocus();page.clearFocus();
        accessibility=canvas.getImportantForAccessibility();
        canvas.setImportantForAccessibility(View.IMPORTANT_FOR_ACCESSIBILITY_NO_HIDE_DESCENDANTS);
        chrome.setVisibility(View.GONE);
        // Keep the WebView's measured size and thus the remote resolution stable.
        canvas.setLayoutParams(new FrameLayout.LayoutParams(width,height,Gravity.TOP|Gravity.LEFT));
        canvas.setPivotX(0f);canvas.setPivotY(0f);
        pinned=true; preparing=false;
        try {
            if (activity.enterPictureInPictureMode(params.build())) return;
        } catch (IllegalStateException | IllegalArgumentException | SecurityException ignored) { }
        restore();
        Toast.makeText(activity,R.string.desktop_pip_unavailable,Toast.LENGTH_SHORT).show();
    }

    static int[] aspect(int w,int h) {
        if(w<1 || h<1) throw new IllegalArgumentException("Empty desktop");
        if((long)w*100>239L*h)return new int[]{239,100};
        if((long)h*100>239L*w)return new int[]{100,239};
        return new int[]{w,h};
    }

    private void fit(int w,int h) {
        if(width<=0 || height<=0 || w<=0 || h<=0)return;
        float scale=Math.min(w/(float)width,h/(float)height);
        canvas.setScaleX(scale);canvas.setScaleY(scale);
        canvas.setTranslationX((w-width*scale)*0.5f);
        canvas.setTranslationY((h-height*scale)*0.5f);
    }

    void mode(boolean inPip) {
        if (inPip) {
            if(!pinned || !current()){conceal();return;}
            fit(root.getWidth(),root.getHeight());
        } else if (busy()) {
            if (!current()) conceal();
            else restore();
        }
    }

    void resumed(boolean value) {
        resumed=value;
        if (!value) {
            button.setVisibility(View.GONE);
            if (preparing) restore();
        }
        if (!busy() && !resumed) ui.removeCallbacks(poll);
        else schedule(0);
    }

    private void restore() {
        if(stopped)return;
        generation++;
        ui.removeCallbacksAndMessages(null);
        if(page!=null && origin!=null) page.evaluateJavascript(command("restore"),null);
        pinned=preparing=false;
        if(guarded){
            guarded=false;activity.unregisterReceiver(screen);
            canvas.setScaleX(1f);canvas.setScaleY(1f);
            canvas.setTranslationX(0f);canvas.setTranslationY(0f);
            width=height=0;
            canvas.setLayoutParams(new FrameLayout.LayoutParams(-1,-1));
            canvas.setImportantForAccessibility(accessibility);
            chrome.setVisibility(View.VISIBLE);
            if(!hadSecure)activity.getWindow().clearFlags(WindowManager.LayoutParams.FLAG_SECURE);
            root.requestApplyInsets();
            if(hadFocus && page!=null)page.requestFocus();
        }
        schedule(250);
    }

    void conceal() {
        if(stopped)return;
        canvas.setVisibility(View.INVISIBLE);
        root.setBackgroundColor(Color.BLACK);
        destroy();
        activity.finish();
    }

    void destroy() {
        stopped=true;generation++;
        ui.removeCallbacksAndMessages(null);
        if(guarded){guarded=false;activity.unregisterReceiver(screen);}
        button.setVisibility(View.GONE);
        page=null;
    }
}
