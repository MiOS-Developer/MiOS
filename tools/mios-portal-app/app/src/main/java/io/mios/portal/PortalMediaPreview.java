package io.mios.portal;

import android.Manifest;
import android.app.Activity;
import android.app.AlertDialog;
import android.content.pm.PackageManager;
import android.content.res.ColorStateList;
import android.graphics.Color;
import android.graphics.Bitmap;
import android.graphics.Matrix;
import android.graphics.drawable.GradientDrawable;
import android.graphics.drawable.RippleDrawable;
import android.graphics.SurfaceTexture;
import android.hardware.camera2.CameraCaptureSession;
import android.hardware.display.DisplayManager;
import android.hardware.camera2.CameraCharacteristics;
import android.hardware.camera2.CameraDevice;
import android.hardware.camera2.CameraManager;
import android.hardware.camera2.CaptureRequest;
import android.hardware.camera2.params.StreamConfigurationMap;
import android.hardware.camera2.params.OutputConfiguration;
import android.hardware.camera2.params.SessionConfiguration;
import android.media.AudioFormat;
import android.media.AudioRecord;
import android.media.MediaRecorder;
import android.os.Handler;
import android.os.Build;
import android.os.SystemClock;
import android.os.Looper;
import android.util.Size;
import android.util.Range;
import android.util.Rational;
import android.view.Gravity;
import android.view.Surface;
import android.view.TextureView;
import android.view.View;
import android.widget.Button;
import android.widget.FrameLayout;
import android.widget.LinearLayout;
import android.widget.ProgressBar;
import android.widget.ScrollView;
import android.widget.Switch;
import android.widget.TextView;

import java.util.Collections;
import java.util.ArrayList;
import java.util.List;

import static android.view.ViewGroup.LayoutParams.MATCH_PARENT;
import static android.view.ViewGroup.LayoutParams.WRAP_CONTENT;

/** App-local viewfinder and mic level only. Never gives captured data to a WebView or a peer. */
final class PortalMediaPreview extends FrameLayout implements TextureView.SurfaceTextureListener, MiOSGlassLayerDrawable.BackdropProvider {
    private static final int CAMERA_PERMISSION = 410;
    private static final int MIC_PERMISSION = 411;
    private static final int RATE = 16000;
    private final Handler ui = new Handler(Looper.getMainLooper());
    private final Activity owner;
    private final TextureView preview;
    private final View previewCover;
    private final FrameLayout viewfinder;
    private final ScrollView controls;
    private final LinearLayout dockRow;
    private final Button more, closeDock;
    private final DisplayManager displayManager;
    private boolean displayListening;
    private final DisplayManager.DisplayListener displayListener = new DisplayManager.DisplayListener() {
        @Override public void onDisplayAdded(int id) {}
        @Override public void onDisplayRemoved(int id) {}
        @Override public void onDisplayChanged(int id) { if (active) orientPreview(); }
    };
    private MiOSThemeTokens tokens;
    private final Runnable backdropChanged;
    private Bitmap glassFrame, nextGlassFrame;
    private long lastGlassRead;
    private boolean glassReadPosted;
    private final Runnable readGlass = this::readGlassFrame;
    private MiOSGlassLayerDrawable controlGlass;
    private final LinearLayout column;
    private final int spacing;
    private final java.util.concurrent.ExecutorService audio =
            java.util.concurrent.Executors.newSingleThreadExecutor(r -> new Thread(r, "mios-mic-meter"));
    private final TextView cameraState, micState;
    private final ProgressBar meter;
    private final Button cameraToggle, micToggle, lens, frameMode, compactFrameMode, zoomOut, zoomIn, zoomReset;
    private final Switch torchToggle, exposureLock;
    private boolean fillFrame = true;
    private final LinearLayout zoomControls, exposurePanel, exposureSteps;
    private final Button exposureDown, exposureAuto, exposureUp;
    private final TextView exposureValue;
    private int exposureIndex;
    private boolean exposureLocked;
    private float zoomRatio = 1f;
    private CameraDevice device;
    private CameraCaptureSession session;
    private Surface cameraTarget;
    private Size previewSize;
    private int orientation;
    private int cameraGeneration;
    private volatile int micGeneration;
    private boolean cameraRequested, micRequested, active, foreground;
    private CameraChoice selectedCamera;
    private CaptureRequest.Builder cameraRequest;
    private boolean torchOn;

    private static final class CameraChoice {
        final String logicalId, physicalId, label;
        final Size size;
        final int orientation, facing;
        final boolean flash;
        final Range<Float> zoom;
        final PortalCameraExposure exposure;
        CameraChoice(String logicalId, String physicalId, String label, Size size,
                     int orientation, int facing, boolean flash, Range<Float> zoom, PortalCameraExposure exposure) {
            this.logicalId = logicalId;
            this.physicalId = physicalId;
            this.label = label;
            this.size = size;
            this.orientation = orientation;
            this.facing = facing;
            this.flash = flash;
            this.zoom = zoom;
            this.exposure = exposure;
        }
        boolean sameDevice(CameraChoice other) {
            return other != null && logicalId.equals(other.logicalId)
                    && java.util.Objects.equals(physicalId, other.physicalId);
        }
    }

    PortalMediaPreview(Activity owner, MiOSThemeTokens tokens, Runnable backdropChanged) {
        super(owner);
        this.owner = owner;
        this.displayManager = owner.getSystemService(DisplayManager.class);
        this.tokens = tokens;
        this.backdropChanged = backdropChanged;
        setVisibility(GONE);
        setBackgroundColor(tokens.pageBg);
        setClickable(true);
        column = new LinearLayout(owner);
        column.setOrientation(LinearLayout.VERTICAL);
        spacing = Math.round(tokens.edgeMarginPx);
        column.setPadding(spacing, spacing, spacing, spacing);
        TextView title = text(tokens, R.string.portal_media_title);
        title.setTextSize(tokens.fsBaseSp);
        if (android.os.Build.VERSION.SDK_INT >= 28) title.setAccessibilityHeading(true);
        column.addView(title);
        column.addView(text(tokens, R.string.portal_media_local_only));
        preview = new TextureView(owner);
        preview.setSurfaceTextureListener(this);
        viewfinder = new FrameLayout(owner);
        viewfinder.addView(preview, new LayoutParams(-1, -1));
        previewCover = new View(owner);
        previewCover.setBackgroundColor(tokens.pageBg);
        viewfinder.addView(previewCover, new LayoutParams(-1, -1));
        addView(viewfinder, new LayoutParams(MATCH_PARENT, MATCH_PARENT));
        cameraState = text(tokens, R.string.portal_media_camera_off);
        micState = text(tokens, R.string.portal_media_mic_off);
        column.addView(cameraState);
        cameraToggle = button(R.string.portal_media_dock_camera, v -> {
            if (cameraRequested) stopCamera();
            else if (approved(Manifest.permission.CAMERA, CAMERA_PERMISSION, cameraState)) {
                cameraRequested = true;
                dockAction((Button) v, R.string.portal_media_dock_camera_stop, R.string.portal_media_camera_stop);
                cameraState.setText(R.string.portal_media_starting);
                openCamera();
            }
        });
        lens = button(R.string.portal_media_lens, v -> pickCamera());
        lens.setContentDescription(owner.getString(R.string.portal_media_camera_pick));
        column.addView(lens);
        compactFrameMode = button(R.string.portal_media_full_frame, v -> toggleFrameMode());
        compactFrameMode.setVisibility(GONE);
        column.addView(compactFrameMode);
        torchToggle = onOffSwitch(R.string.portal_media_torch);
        torchToggle.setOnCheckedChangeListener((v, checked) -> {
            if (checked != torchOn) toggleTorch();
        });
        torchToggle.setVisibility(GONE);
        column.addView(torchToggle);
        zoomControls = new LinearLayout(owner);
        zoomOut = button(R.string.portal_media_zoom_out, v -> changeZoom(zoomRatio / 1.4f));
        zoomReset = button(R.string.portal_media_zoom_reset, v -> changeZoom(1f));
        zoomIn = button(R.string.portal_media_zoom_in, v -> changeZoom(zoomRatio * 1.4f));
        zoomControls.addView(zoomOut, buttonParams(true));
        zoomControls.addView(zoomReset, buttonParams(true));
        zoomControls.addView(zoomIn, buttonParams(false));
        zoomControls.setVisibility(GONE);
        column.addView(zoomControls);
        exposurePanel = new LinearLayout(owner);
        exposurePanel.setOrientation(LinearLayout.VERTICAL);
        exposureValue = text(tokens, R.string.portal_media_exposure);
        exposurePanel.addView(exposureValue);
        exposureSteps = new LinearLayout(owner);
        exposureDown = button(R.string.portal_media_exposure_darker, v -> stepExposure(-1));
        exposureUp = button(R.string.portal_media_exposure_brighter, v -> stepExposure(1));
        exposureAuto = button(R.string.portal_media_exposure_auto, v -> resetExposure());
        exposureSteps.addView(exposureDown, buttonParams(true));
        exposureSteps.addView(exposureAuto, buttonParams(true));
        exposureSteps.addView(exposureUp, buttonParams(false));
        exposurePanel.addView(exposureSteps);
        exposureLock = onOffSwitch(R.string.portal_media_exposure_lock);
        exposureLock.setOnCheckedChangeListener((v, checked) -> {
            if (checked != exposureLocked) toggleExposureLock();
        });
        exposurePanel.addView(exposureLock);
        exposurePanel.setVisibility(GONE);
        column.addView(exposurePanel);
        column.addView(micState);
        meter = new ProgressBar(owner, null, android.R.attr.progressBarStyleHorizontal);
        meter.setMax(100);
        meter.setProgressTintList(ColorStateList.valueOf(tokens.accent));
        meter.setContentDescription(owner.getString(R.string.portal_media_mic_level));
        column.addView(meter);
        micToggle = button(R.string.portal_media_dock_mic, v -> {
            if (micRequested) stopMic();
            else if (approved(Manifest.permission.RECORD_AUDIO, MIC_PERMISSION, micState)) startMic();
        });
        controls = new ScrollView(owner);
        controls.setClipToPadding(false);
        controls.addView(column, new ScrollView.LayoutParams(MATCH_PARENT, WRAP_CONTENT));
        addView(controls, new LayoutParams(MATCH_PARENT, WRAP_CONTENT, Gravity.BOTTOM));

        dockRow = new LinearLayout(owner);
        dockRow.setOrientation(LinearLayout.HORIZONTAL);
        dockRow.setGravity(Gravity.CENTER_VERTICAL);
        dockRow.setVisibility(GONE);
        frameMode = button(R.string.portal_media_frame_short, v -> toggleFrameMode());
        dockRow.addOnLayoutChangeListener((v, l, t, r, b, ol, ot, or, ob) -> {
            int width = r - l;
            if (width <= 0) return;
            boolean fits = width >= 5 * Math.max(tokens.touchTargetPx, tokens.dp(48f));
            frameMode.setVisibility(fits ? VISIBLE : GONE);
            compactFrameMode.setVisibility(fits ? GONE : VISIBLE);
        });
        more = button(R.string.portal_media_dock_more, v -> setControlsCollapsed(controls.isShown()));
        closeDock = button(R.string.action_close, v -> close());
        dockAction(closeDock, R.string.action_close, R.string.portal_media_close);
        dockAction(cameraToggle, R.string.portal_media_dock_camera, R.string.portal_media_camera_start);
        dockAction(micToggle, R.string.portal_media_dock_mic, R.string.portal_media_mic_start);
        for (Button action : new Button[]{cameraToggle, micToggle, frameMode, more, closeDock}) {
            dockRow.addView(action, new LinearLayout.LayoutParams(0, MATCH_PARENT, 1f));
        }
        setControlsCollapsed(true);
        applyGlassTokens(tokens);
        setSafeInsets(0, 0, 0, 0, 0);
    }

    LinearLayout getDockRow() { return dockRow; }

    private void dockAction(Button target, int label, int description) {
        target.setText(label);
        target.setContentDescription(target.getContext().getString(description));
        BrowserChromeIcons.Kind icon;
        if (label == R.string.portal_media_dock_camera) icon = BrowserChromeIcons.Kind.CAMERA;
        else if (label == R.string.portal_media_dock_camera_stop) icon = BrowserChromeIcons.Kind.CAMERA_STOP;
        else if (label == R.string.portal_media_dock_mic || label == R.string.portal_media_dock_mute)
            icon = BrowserChromeIcons.Kind.MICROPHONE;
        else if (label == R.string.portal_media_frame_short || label == R.string.portal_media_fill)
            icon = BrowserChromeIcons.Kind.VIEWFINDER;
        else if (label == R.string.action_close) icon = BrowserChromeIcons.Kind.CLOSE;
        else icon = BrowserChromeIcons.Kind.SETTINGS;
        boolean running = label == R.string.portal_media_dock_camera_stop || label == R.string.portal_media_dock_mute;
        target.setSelected(running);
        target.setTextColor(running ? tokens.accent : tokens.textPrimary);
        android.graphics.drawable.Drawable glyph = BrowserChromeIcons.of(icon, running ? tokens.accent : tokens.textPrimary);
        int size = Math.round(tokens.portalRadiusPx);
        glyph.setBounds(0, 0, size, size);
        target.setCompoundDrawablesRelative(null, glyph, null, null);
    }

    private void toggleFrameMode() {
        fillFrame = !fillFrame;
        updateFrameAction();
        orientPreview();
        clearGlassFrame();
    }

    private void updateFrameAction() {
        int description = fillFrame ? R.string.portal_media_use_full_frame : R.string.portal_media_use_fill;
        dockAction(frameMode, fillFrame ? R.string.portal_media_frame_short : R.string.portal_media_fill, description);
        compactFrameMode.setText(fillFrame ? R.string.portal_media_full_frame : R.string.portal_media_fill);
        compactFrameMode.setContentDescription(owner.getString(description));
    }

    private void setControlsCollapsed(boolean collapse) {
        controls.setVisibility(collapse ? GONE : VISIBLE);
        dockAction(more, collapse ? R.string.portal_media_dock_more : R.string.action_done,
                collapse ? R.string.portal_media_show_controls : R.string.portal_media_hide_controls);
        more.setSelected(!collapse);
    }

    boolean closeControlsIfOpen() {
        if (controls.getVisibility() != VISIBLE) return false;
        setControlsCollapsed(true);
        return true;
    }

    void applyGlassTokens(MiOSThemeTokens value) {
        if (controlGlass != null && tokens == value) return;
        clearGlassFrame();
        tokens = value;
        controlGlass = new MiOSGlassLayerDrawable(column, preview, value,
                MiOSGlassDrawable.Variant.RAISED, value.cornerRadiusPx, this);
        column.setBackground(controlGlass);
        int inset = Math.round(value.insetPx);
        int touch = Math.min(value.dockHeightPx, Math.max(value.touchTargetPx, value.dp(48f)));
        for (Button action : new Button[]{cameraToggle, micToggle, frameMode, more, closeDock}) {
            LinearLayout.LayoutParams lp = new LinearLayout.LayoutParams(0, touch, 1f);
            action.setLayoutParams(lp);
            action.setMinHeight(touch);
            action.setMinimumHeight(touch);
            action.setPaddingRelative(inset, 0, inset, 0);
            action.setTextColor(value.textPrimary);
            action.setTextSize(value.fsSmSp);
            action.setSingleLine(true);
            action.setEllipsize(android.text.TextUtils.TruncateAt.END);
            GradientDrawable mask = new GradientDrawable();
            mask.setColor(Color.WHITE);
            mask.setCornerRadius(value.cornerRadiusSmPx);
            action.setBackground(new RippleDrawable(ColorStateList.valueOf(value.glassActive), null, mask));
        }
        dockAction(cameraToggle, cameraRequested ? R.string.portal_media_dock_camera_stop : R.string.portal_media_dock_camera,
                cameraRequested ? R.string.portal_media_camera_stop : R.string.portal_media_camera_start);
        dockAction(micToggle, micRequested ? R.string.portal_media_dock_mute : R.string.portal_media_dock_mic,
                micRequested ? R.string.portal_media_mic_stop : R.string.portal_media_mic_start);
        dockAction(closeDock, R.string.action_close, R.string.portal_media_close);
        updateFrameAction();
        styleSwitch(torchToggle);
        styleSwitch(exposureLock);
        setControlsCollapsed(controls.getVisibility() != VISIBLE);
        previewCover.setBackgroundColor(value.pageBg);
        setBackgroundColor(value.pageBg);
    }

    private boolean canSampleGlass() {
        return Build.VERSION.SDK_INT >= 33 && !tokens.reducedTransparency && active && foreground
                && cameraRequested && session != null && previewCover.getVisibility() == GONE
                && preview.isAvailable();
    }

    private void readGlassFrame() {
        glassReadPosted = false;
        if (!canSampleGlass()) return;
        lastGlassRead = SystemClock.uptimeMillis();
        int width = preview.getWidth(), height = preview.getHeight();
        if (width < 4 || height < 4) return;
        float scale = Math.min(1f, 512f / Math.max(width, height));
        int w = Math.max(4, Math.round(width * scale));
        int h = Math.max(4, Math.round(height * scale));
        try {
            if (nextGlassFrame == null || nextGlassFrame.getWidth() != w || nextGlassFrame.getHeight() != h) {
                if (nextGlassFrame != null) nextGlassFrame.eraseColor(Color.TRANSPARENT);
                nextGlassFrame = Bitmap.createBitmap(w, h, Bitmap.Config.ARGB_8888);
            }
            if (preview.getBitmap(nextGlassFrame) == null) {
                clearGlassFrame();
                return;
            }
            // Only write the inactive buffer. The previous display list may still reference
            // glassFrame; never recycle either camera buffer while it may be in flight.
            Bitmap previous = glassFrame;
            glassFrame = nextGlassFrame;
            nextGlassFrame = previous;
            column.invalidate();
            backdropChanged.run();
        } catch (RuntimeException failure) {
            clearGlassFrame();
        }
    }

    private void clearGlassFrame() {
        ui.removeCallbacks(readGlass);
        glassReadPosted = false;
        if (glassFrame == null && nextGlassFrame == null) return;
        if (controlGlass != null) controlGlass.clearBackdropCache();
        if (glassFrame != null) glassFrame.eraseColor(Color.TRANSPARENT);
        if (nextGlassFrame != null) nextGlassFrame.eraseColor(Color.TRANSPARENT);
        glassFrame = null;
        nextGlassFrame = null;
        column.invalidate();
        backdropChanged.run();
    }

    @Override public Bitmap getBackdropBitmap() { return canSampleGlass() ? glassFrame : null; }
    @Override public float getBackdropScaleX() { return glassFrame == null ? 1f : (float) glassFrame.getWidth() / Math.max(1, preview.getWidth()); }
    @Override public float getBackdropScaleY() { return glassFrame == null ? 1f : (float) glassFrame.getHeight() / Math.max(1, preview.getHeight()); }
    int glassStageLeft() { return viewfinder.getLeft(); }
    int glassStageTop() { return viewfinder.getTop(); }

    private TextView text(MiOSThemeTokens tokens, int text) {
        TextView result = new TextView(owner);
        result.setText(text);
        result.setTextColor(tokens.textPrimary);
        result.setTextSize(tokens.fsSmSp);
        return result;
    }

    private Button button(int label, OnClickListener click) {
        Button result = new Button(owner);
        result.setText(label);
        result.setAllCaps(false);
        result.setTextColor(tokens.textPrimary);
        result.setTextSize(tokens.fsSmSp);
        result.setMinWidth(0);
        result.setMinimumWidth(0);
        result.setMinHeight(Math.max(tokens.touchTargetPx, Math.round(48 * tokens.density)));
        result.setPaddingRelative(tokens.gapPx, tokens.gapPx, tokens.gapPx, tokens.gapPx);
        result.setStateListAnimator(null);
        GradientDrawable mask = new GradientDrawable();
        mask.setColor(Color.WHITE);
        mask.setCornerRadius(tokens.cornerRadiusSmPx);
        result.setBackground(new RippleDrawable(ColorStateList.valueOf(tokens.glassActive),
                new MiOSGlassDrawable(tokens, MiOSGlassDrawable.Variant.STANDARD,
                        tokens.cornerRadiusSmPx, false), mask));
        result.setOnClickListener(click);
        return result;
    }

    private Switch onOffSwitch(int label) {
        Switch control = new Switch(owner);
        control.setText(label);
        control.setShowText(false);
        styleSwitch(control);
        return control;
    }

    private void styleSwitch(Switch control) {
        control.setTextColor(tokens.textPrimary);
        control.setTextSize(tokens.fsSmSp);
        control.setMinHeight(Math.max(tokens.touchTargetPx, tokens.dp(48f)));
        control.setPaddingRelative(tokens.gapPx, 0, tokens.gapPx, 0);
        int[][] states = new int[][]{new int[]{android.R.attr.state_checked}, new int[0]};
        control.setThumbTintList(new ColorStateList(states, new int[]{tokens.accent, tokens.textSecondary}));
        control.setTrackTintList(new ColorStateList(states,
                new int[]{MiOSGlassGeometry.withAlpha(tokens.accent, 0.5f), tokens.glassOutline}));
    }

    private LinearLayout.LayoutParams buttonParams(boolean first) {
        LinearLayout.LayoutParams params = new LinearLayout.LayoutParams(0, WRAP_CONTENT, 1);
        if (first) params.setMarginEnd(tokens.gapPx);
        params.topMargin = Math.max(1, tokens.gapPx / 2);
        return params;
    }

    boolean isOpen() { return active; }

    void setSafeInsets(int left, int top, int right, int bottom, int dockClearance) {
        // Camera content remains full-bleed; only touchable surfaces obey cutout and gesture insets.
        LayoutParams overlayParams = (LayoutParams) controls.getLayoutParams();
        overlayParams.setMargins(left + spacing, top + spacing, right + spacing,
                bottom + dockClearance + spacing);
        controls.setLayoutParams(overlayParams);

    }

    void destroy() {
        close();
        audio.shutdownNow();
        ui.removeCallbacksAndMessages(null);
    }

    void show() {
        stop();
        active = true;
        setControlsCollapsed(true);
        if (!displayListening && displayManager != null) {
            displayManager.registerDisplayListener(displayListener, ui);
            displayListening = true;
        }
        setVisibility(VISIBLE);
        backdropChanged.run();
    }

    void close() {
        stop();
        active = false;
        setControlsCollapsed(true);
        if (displayListening) {
            displayManager.unregisterDisplayListener(displayListener);
            displayListening = false;
        }
        setVisibility(GONE);
        backdropChanged.run();
    }

    void setForeground(boolean value) {
        foreground = value;
        if (!value) stop();
    }

    private void stop() {
        stopCamera();
        stopMic();
    }

    private boolean approved(String permission, int requestCode, TextView state) {
        if (!active || !foreground) return false;
        if (owner.checkSelfPermission(permission) == PackageManager.PERMISSION_GRANTED) return true;
        state.setText(R.string.portal_media_permission);
        setControlsCollapsed(false);
        owner.requestPermissions(new String[]{permission}, requestCode);
        return false; // The OS callback never silently starts capture.
    }

    boolean permissionResult(int requestCode, int[] result) {
        if (requestCode != CAMERA_PERMISSION && requestCode != MIC_PERMISSION) return false;
        TextView state = requestCode == CAMERA_PERMISSION ? cameraState : micState;
        state.setText(result.length > 0 && result[0] == PackageManager.PERMISSION_GRANTED
                ? R.string.portal_media_permission_granted : R.string.portal_media_permission_denied);
        return true;
    }

    private boolean sameCamera(int generation) {
        return active && foreground && cameraRequested && cameraGeneration == generation;
    }

    @android.annotation.SuppressLint("MissingPermission")
    @SuppressWarnings("deprecation")
    private void openCamera() {
        if (!active || !foreground || !cameraRequested || !preview.isAvailable()
                || owner.checkSelfPermission(Manifest.permission.CAMERA) != PackageManager.PERMISSION_GRANTED) return;
        int generation = ++cameraGeneration;
        CameraManager manager = owner.getSystemService(CameraManager.class);
        try {
            if (manager == null) throw new IllegalStateException();
            List<CameraChoice> choices = enumerateCameras(manager);
            CameraChoice chosen = null;
            for (CameraChoice choice : choices) if (choice.sameDevice(selectedCamera)) chosen = choice;
            if (selectedCamera == null) {
                for (CameraChoice choice : choices) {
                    if (choice.physicalId == null && (chosen == null
                            || choice.facing == CameraCharacteristics.LENS_FACING_FRONT)) chosen = choice;
                    if (chosen != null && chosen.facing == CameraCharacteristics.LENS_FACING_FRONT) break;
                }
            }
            if (chosen == null) throw new IllegalStateException();
            selectedCamera = chosen;
            previewSize = chosen.size;
            orientation = chosen.orientation;
            manager.openCamera(chosen.logicalId, new CameraDevice.StateCallback() {
                @Override public void onOpened(CameraDevice opened) {
                    if (!sameCamera(generation)) { opened.close(); return; }
                    device = opened;
                    configureCamera(opened, generation);
                }
                @Override public void onDisconnected(CameraDevice closed) {
                    closed.close();
                    cameraError(generation);
                }
                @Override public void onError(CameraDevice closed, int error) {
                    closed.close();
                    cameraError(generation);
                }
            }, ui);
        } catch (Exception failure) {
            cameraError(generation);
        }
    }

    private void pickCamera() {
        if (!active || !foreground) return;
        stopCamera();
        CameraManager manager = owner.getSystemService(CameraManager.class);
        try {
            List<CameraChoice> choices = enumerateCameras(manager);
            if (choices.isEmpty()) { cameraState.setText(R.string.portal_media_unavailable); return; }
            String[] labels = new String[choices.size()];
            int checked = -1;
            for (int i = 0; i < labels.length; i++) {
                CameraChoice choice = choices.get(i);
                labels[i] = choice.label;
                if (choice.sameDevice(selectedCamera)) checked = i;
            }
            new AlertDialog.Builder(owner)
                    .setTitle(R.string.portal_media_camera_pick)
                    .setSingleChoiceItems(labels, checked, (dialog, index) -> {
                        selectedCamera = choices.get(index);
                        dialog.dismiss();
                    })
                    .setNegativeButton(android.R.string.cancel, null)
                    .setOnDismissListener(dialog -> {
                        if (selectedCamera != null && active) cameraState.post(() -> {
                            if (!cameraRequested && active) cameraState.setText(owner.getString(
                                    R.string.portal_media_camera_selected, selectedCamera.label));
                        });
                    }).show();
        } catch (Exception failure) {
            cameraState.setText(R.string.portal_media_unavailable);
        }
    }

    private List<CameraChoice> enumerateCameras(CameraManager manager) throws Exception {
        List<CameraChoice> choices = new ArrayList<>();
        if (manager == null) return choices;
        for (String id : manager.getCameraIdList()) {
            CameraCharacteristics logical;
            try { logical = manager.getCameraCharacteristics(id); }
            catch (Exception disconnected) { continue; }
            Size[] sizes = cameraSizes(logical);
            if (sizes == null || sizes.length == 0) continue;
            choices.add(cameraChoice(id, null, logical, chooseSize(sizes)));
            List<String> physicalIds = physicalIds(logical);
            if (physicalIds.size() > 1) Collections.sort(physicalIds);
            for (String physicalId : physicalIds) {
                try {
                    CameraCharacteristics physical = manager.getCameraCharacteristics(physicalId);
                    Size[] physicalSizes = cameraSizes(physical);
                    if (physicalSizes == null) continue;
                    // Restrict preview to common private-output sizes; a HAL can still reject routing.
                    List<Size> common = new ArrayList<>();
                    List<Size> supported = java.util.Arrays.asList(physicalSizes);
                    for (Size size : sizes) if (supported.contains(size)) common.add(size);
                    if (!common.isEmpty()) choices.add(cameraChoice(id, physicalId, physical,
                            chooseSize(common.toArray(new Size[0]))));
                } catch (Exception unsupported) {
                    // A camera HAL need not expose stream configuration for every physical ID.
                }
            }
        }
        return choices;
    }

    private static List<String> physicalIds(CameraCharacteristics logical) {
        // Accessing characteristics for a physical-only ID became supported in API 29.
        if (Build.VERSION.SDK_INT >= 29) return new ArrayList<>(logical.getPhysicalCameraIds());
        return Collections.emptyList();
    }

    private static Size[] cameraSizes(CameraCharacteristics camera) {
        StreamConfigurationMap map = camera.get(CameraCharacteristics.SCALER_STREAM_CONFIGURATION_MAP);
        return map == null ? null : map.getOutputSizes(SurfaceTexture.class);
    }

    private CameraChoice cameraChoice(String id, String lensId, CameraCharacteristics camera, Size size) {
        Integer facing = camera.get(CameraCharacteristics.LENS_FACING);
        Integer sensor = camera.get(CameraCharacteristics.SENSOR_ORIENTATION);
        int direction = facing == null ? -1 : facing;
        int facingLabel = direction == CameraCharacteristics.LENS_FACING_FRONT ? R.string.portal_media_facing_front
                : direction == CameraCharacteristics.LENS_FACING_BACK ? R.string.portal_media_facing_back
                : direction == CameraCharacteristics.LENS_FACING_EXTERNAL ? R.string.portal_media_facing_external
                : R.string.portal_media_facing_unknown;
        String label = owner.getString(facingLabel, lensId == null ? id : id + "/" + lensId);
        if (lensId != null) {
            float[] focal = camera.get(CameraCharacteristics.LENS_INFO_AVAILABLE_FOCAL_LENGTHS);
            if (focal != null && focal.length == 1) {
                label = owner.getString(R.string.portal_media_facing_focal, label, focal[0]);
            }
        }
        return new CameraChoice(id, lensId, label, size, sensor == null ? 0 : sensor, direction,
                lensId == null && Boolean.TRUE.equals(camera.get(CameraCharacteristics.FLASH_INFO_AVAILABLE)),
                Build.VERSION.SDK_INT >= 30 && lensId == null
                        ? camera.get(CameraCharacteristics.CONTROL_ZOOM_RATIO_RANGE) : null,
                lensId == null ? cameraExposure(camera) : null);
    }

    private static PortalCameraExposure cameraExposure(CameraCharacteristics camera) {
        int[] modes = camera.get(CameraCharacteristics.CONTROL_AE_AVAILABLE_MODES);
        boolean hasAe = false;
        if (modes != null) for (int mode : modes) {
            if (mode == CaptureRequest.CONTROL_AE_MODE_ON) hasAe = true;
        }
        Range<Integer> range = camera.get(CameraCharacteristics.CONTROL_AE_COMPENSATION_RANGE);
        Rational step = camera.get(CameraCharacteristics.CONTROL_AE_COMPENSATION_STEP);
        return PortalCameraExposure.advertised(hasAe, range == null ? 0 : range.getLower(),
                range == null ? 0 : range.getUpper(), step == null ? 0d : step.doubleValue(),
                Boolean.TRUE.equals(camera.get(CameraCharacteristics.CONTROL_AE_LOCK_AVAILABLE)));
    }

    private static Size chooseSize(Size[] sizes) {
        Size best = sizes[0];
        long score = Long.MAX_VALUE;
        for (Size size : sizes) {
            long pixels = (long) size.getWidth() * size.getHeight();
            long candidate = Math.abs(pixels - 640L * 480L)
                    + (Math.max(size.getWidth(), size.getHeight()) > 1280 ? 10_000_000L : 0L);
            if (candidate < score) { best = size; score = candidate; }
        }
        return best;
    }

    @SuppressWarnings("deprecation")
    private void configureCamera(CameraDevice opened, int generation) {
        SurfaceTexture texture = preview.getSurfaceTexture();
        if (texture == null || previewSize == null) { cameraError(generation); return; }
        try {
            texture.setDefaultBufferSize(previewSize.getWidth(), previewSize.getHeight());
            orientPreview();
            Surface output = new Surface(texture);
            cameraTarget = output;
            CaptureRequest.Builder request = opened.createCaptureRequest(CameraDevice.TEMPLATE_PREVIEW);
            request.addTarget(output);
            CameraChoice selected = selectedCamera;
            if (selected.exposure != null) configureExposure(request, selected.exposure, 0, false);
            CameraCaptureSession.StateCallback callback = new CameraCaptureSession.StateCallback() {
                @Override public void onConfigured(CameraCaptureSession configured) {
                    if (!sameCamera(generation)) { configured.close(); return; }
                    session = configured;
                    try {
                        configured.setRepeatingRequest(request.build(), null, ui);
                        cameraRequest = request;
                        updateZoomControls(selected);
                        updateExposureControls(selected);
                        torchToggle.setVisibility(selected.flash ? VISIBLE : GONE);
                        cameraState.setText(owner.getString(R.string.portal_media_camera_live_named, selected.label));
                    } catch (Exception failure) {
                        cameraError(generation);
                    }
                }
                @Override public void onConfigureFailed(CameraCaptureSession failed) {
                    failed.close();
                    cameraError(generation);
                }
            };
            if (Build.VERSION.SDK_INT >= 28) {
                OutputConfiguration config = new OutputConfiguration(output);
                if (selected.physicalId != null) config.setPhysicalCameraId(selected.physicalId);
                // Platform AUTO mirrors front SurfaceTextures exactly once.
                SessionConfiguration configuration = new SessionConfiguration(
                        SessionConfiguration.SESSION_REGULAR, Collections.singletonList(config),
                        command -> ui.post(command), callback);
                if (Build.VERSION.SDK_INT >= 29 && selected.physicalId != null) {
                    try {
                        if (!opened.isSessionConfigurationSupported(configuration)) {
                            cameraError(generation);
                            return;
                        }
                    } catch (UnsupportedOperationException unknown) {
                        // Unsupported query does not mean this output is unsupported.
                    }
                }
                opened.createCaptureSession(configuration);
            } else {
                opened.createCaptureSession(Collections.singletonList(output), callback, ui);
            }
        } catch (Exception failure) {
            cameraError(generation);
        }
    }

    private void updateZoomControls(CameraChoice selected) {
        Range<Float> zoom = selected == null ? null : selected.zoom;
        if (zoom == null || zoom.getUpper() - zoom.getLower() < 0.01f) {
            zoomControls.setVisibility(GONE);
            return;
        }
        zoomControls.setVisibility(VISIBLE);
        zoomOut.setEnabled(zoomRatio > zoom.getLower() + 0.01f);
        zoomIn.setEnabled(zoomRatio < zoom.getUpper() - 0.01f);
        zoomReset.setText(owner.getString(R.string.portal_media_zoom_ratio, zoomRatio));
        zoomReset.setContentDescription(owner.getString(R.string.portal_media_zoom_reset_named, zoomRatio));
    }

    private void changeZoom(float requested) {
        if (Build.VERSION.SDK_INT < 30 || !active || !foreground || session == null || cameraRequest == null
                || selectedCamera == null || selectedCamera.zoom == null) return;
        float clamped = selectedCamera.zoom.clamp(requested);
        // Snap through the natural full-frame setting rather than merely passing nearby.
        if ((zoomRatio < 1f && clamped > 1f) || (zoomRatio > 1f && clamped < 1f)) clamped = 1f;
        try {
            cameraRequest.set(CaptureRequest.CONTROL_ZOOM_RATIO, clamped);
            session.setRepeatingRequest(cameraRequest.build(), null, ui);
            zoomRatio = clamped;
            updateZoomControls(selectedCamera);
        } catch (Exception failure) {
            cameraError(cameraGeneration);
        }
    }

    private void updateExposureControls(CameraChoice selected) {
        PortalCameraExposure exposure = selected == null ? null : selected.exposure;
        if (exposure == null) {
            exposurePanel.setVisibility(GONE);
            return;
        }
        exposurePanel.setVisibility(VISIBLE);
        exposureDown.setVisibility(exposure.adjusts() ? VISIBLE : GONE);
        exposureUp.setVisibility(exposure.adjusts() ? VISIBLE : GONE);
        exposureDown.setEnabled(!exposureLocked && exposureIndex > exposure.min);
        exposureUp.setEnabled(!exposureLocked && exposureIndex < exposure.max);
        exposureAuto.setEnabled(exposureLocked || exposureIndex != 0);
        exposureLock.setVisibility(exposure.lock ? VISIBLE : GONE);
        exposureLock.setChecked(exposureLocked);
        exposureValue.setText(owner.getString(exposureLocked ? R.string.portal_media_exposure_locked
                : R.string.portal_media_exposure_value, exposure.ev(exposureIndex)));
    }

    boolean canAdjustExposure() {
        return session != null && selectedCamera != null && selectedCamera.exposure != null
                && selectedCamera.exposure.adjusts();
    }

    boolean canLockExposure() {
        return session != null && selectedCamera != null && selectedCamera.exposure != null
                && selectedCamera.exposure.lock;
    }

    void resetExposure() { applyExposure(0, false); }
    void toggleExposureLock() {
        applyExposure(exposureIndex, !exposureLocked);
        exposureLock.setChecked(exposureLocked);
    }

    void stepExposure(int direction) {
        if (selectedCamera == null || selectedCamera.exposure == null || exposureLocked) return;
        applyExposure(selectedCamera.exposure.next(exposureIndex, direction), false);
    }

    private static void configureExposure(CaptureRequest.Builder request, PortalCameraExposure exposure,
                                          int index, boolean lock) {
        // AE remains automatic (ON, not an automatic-flash mode); EV biases its measured target.
        request.set(CaptureRequest.CONTROL_AE_MODE, CaptureRequest.CONTROL_AE_MODE_ON);
        if (exposure.adjusts()) request.set(CaptureRequest.CONTROL_AE_EXPOSURE_COMPENSATION, index);
        if (exposure.lock) request.set(CaptureRequest.CONTROL_AE_LOCK, lock);
    }

    private void applyExposure(int index, boolean lock) {
        if (!active || !foreground || session == null || cameraRequest == null || selectedCamera == null) return;
        PortalCameraExposure exposure = selectedCamera.exposure;
        if (exposure == null || index < exposure.min || index > exposure.max || (lock && !exposure.lock)) return;
        try {
            configureExposure(cameraRequest, exposure, index, lock);
            session.setRepeatingRequest(cameraRequest.build(), null, ui);
            exposureIndex = index;
            exposureLocked = lock;
            updateExposureControls(selectedCamera);
        } catch (Exception failure) {
            cameraError(cameraGeneration);
        }
    }

    private void toggleTorch() {
        if (!active || !foreground || session == null || cameraRequest == null || selectedCamera == null
                || !selectedCamera.flash) {
            torchToggle.setChecked(torchOn);
            return;
        }
        try {
            cameraRequest.set(CaptureRequest.FLASH_MODE, torchOn
                    ? CaptureRequest.FLASH_MODE_OFF : CaptureRequest.FLASH_MODE_TORCH);
            session.setRepeatingRequest(cameraRequest.build(), null, ui);
            torchOn = !torchOn;
            torchToggle.setChecked(torchOn);
        } catch (Exception failure) {
            cameraError(cameraGeneration);
        }
    }

    @SuppressWarnings("deprecation")
    void orientPreview() {
        if (previewSize == null || preview.getWidth() == 0 || preview.getHeight() == 0) return;
        int rotation = owner.getWindowManager().getDefaultDisplay().getRotation();
        int degrees = rotation == Surface.ROTATION_90 ? 90 : rotation == Surface.ROTATION_180 ? 180
                : rotation == Surface.ROTATION_270 ? 270 : 0;
        int w = preview.getWidth(), h = preview.getHeight();
        PortalCameraFit fit = PortalCameraFit.forPreview(w, h, previewSize.getWidth(), previewSize.getHeight(),
                orientation, degrees, fillFrame);
        Matrix transform = new Matrix();
        transform.setScale(fit.scaleX, fit.scaleY, w / 2f, h / 2f);
        transform.postRotate(fit.rotation, w / 2f, h / 2f);
        preview.setTransform(transform);
    }

    private void cameraError(int generation) {
        if (!sameCamera(generation)) return;
        stopCamera();
        cameraState.setText(R.string.portal_media_unavailable);
        if (active) setControlsCollapsed(false);
    }

    private void stopCamera() {
        cameraGeneration++;
        cameraRequested = false;
        cameraRequest = null;
        zoomRatio = 1f;
        updateZoomControls(null);
        exposureIndex = 0;
        exposureLocked = false;
        updateExposureControls(null);
        torchOn = false;
        torchToggle.setVisibility(GONE);
        torchToggle.setChecked(false);
        exposureLock.setChecked(false);
        if (session != null) { session.close(); session = null; }
        if (device != null) { device.close(); device = null; }
        if (cameraTarget != null) { cameraTarget.release(); cameraTarget = null; }
        previewSize = null;
        previewCover.setVisibility(VISIBLE); // Never show the previous camera's frozen frame.
        clearGlassFrame();
        dockAction(cameraToggle, R.string.portal_media_dock_camera, R.string.portal_media_camera_start);
        cameraState.setText(R.string.portal_media_camera_off);
    }

    private void startMic() {
        micRequested = true;
        int generation = ++micGeneration;
        dockAction(micToggle, R.string.portal_media_dock_mute, R.string.portal_media_mic_stop);
        micState.setText(R.string.portal_media_starting);
        audio.execute(() -> measureMic(generation));
    }

    private void stopMic() {
        micRequested = false;
        micGeneration++;
        meter.setProgress(0);
        dockAction(micToggle, R.string.portal_media_dock_mic, R.string.portal_media_mic_start);
        micState.setText(R.string.portal_media_mic_off);
    }

    @android.annotation.SuppressLint("MissingPermission")
    private void measureMic(int generation) {
        AudioRecord record = null;
        try {
            if (generation != micGeneration
                    || owner.checkSelfPermission(Manifest.permission.RECORD_AUDIO) != PackageManager.PERMISSION_GRANTED) return;
            int minimum = AudioRecord.getMinBufferSize(RATE, AudioFormat.CHANNEL_IN_MONO, AudioFormat.ENCODING_PCM_16BIT);
            if (minimum <= 0) throw new IllegalStateException();
            record = new AudioRecord(MediaRecorder.AudioSource.MIC, RATE, AudioFormat.CHANNEL_IN_MONO,
                    AudioFormat.ENCODING_PCM_16BIT, Math.max(minimum, 2048));
            if (record.getState() != AudioRecord.STATE_INITIALIZED || generation != micGeneration) {
                throw new IllegalStateException();
            }
            record.startRecording();
            if (record.getRecordingState() != AudioRecord.RECORDSTATE_RECORDING) throw new IllegalStateException();
            short[] samples = new short[512];
            while (generation == micGeneration) {
                int count = record.read(samples, 0, samples.length, AudioRecord.READ_NON_BLOCKING);
                if (count < 0) throw new IllegalStateException();
                if (count > 0) {
                    int level = PortalMediaLevel.percent(samples, count);
                    ui.post(() -> {
                        if (generation != micGeneration || !micRequested) return;
                        micState.setText(R.string.portal_media_mic_live);
                        meter.setProgress(level);
                    });
                }
                Thread.sleep(45);
            }
        } catch (Exception failure) {
            ui.post(() -> {
                if (generation != micGeneration || !micRequested) return;
                stopMic();
                micState.setText(R.string.portal_media_unavailable);
            });
        } finally {
            if (record != null) {
                try { record.stop(); } catch (RuntimeException ignored) {}
                record.release();
            }
        }
    }

    @Override public void onSurfaceTextureAvailable(SurfaceTexture texture, int width, int height) { openCamera(); }
    @Override public void onSurfaceTextureSizeChanged(SurfaceTexture texture, int width, int height) { orientPreview(); }
    @Override public boolean onSurfaceTextureDestroyed(SurfaceTexture texture) { stopCamera(); return true; }
    @Override public void onSurfaceTextureUpdated(SurfaceTexture texture) {
        if (!cameraRequested || session == null || !active || !foreground) return;
        previewCover.setVisibility(GONE);
        if (!glassReadPosted && canSampleGlass() && SystemClock.uptimeMillis() - lastGlassRead >= 150L) {
            glassReadPosted = true;
            ui.post(readGlass);
        }
    }
}
