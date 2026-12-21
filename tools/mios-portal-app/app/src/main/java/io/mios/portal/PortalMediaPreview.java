package io.mios.portal;

import android.Manifest;
import android.app.Activity;
import android.content.pm.PackageManager;
import android.content.res.ColorStateList;
import android.graphics.Color;
import android.graphics.Bitmap;
import android.graphics.Matrix;
import android.graphics.drawable.GradientDrawable;
import android.graphics.drawable.RippleDrawable;
import android.graphics.RectF;
import android.graphics.SurfaceTexture;
import android.hardware.camera2.CameraCaptureSession;
import android.hardware.camera2.CameraCharacteristics;
import android.hardware.camera2.CameraDevice;
import android.hardware.camera2.CameraManager;
import android.hardware.camera2.CaptureRequest;
import android.hardware.camera2.params.StreamConfigurationMap;
import android.media.AudioFormat;
import android.media.AudioRecord;
import android.media.MediaRecorder;
import android.os.Handler;
import android.os.Build;
import android.os.SystemClock;
import android.os.Looper;
import android.util.Size;
import android.view.Gravity;
import android.view.Surface;
import android.view.TextureView;
import android.view.View;
import android.widget.Button;
import android.widget.FrameLayout;
import android.widget.LinearLayout;
import android.widget.ProgressBar;
import android.widget.ScrollView;
import android.widget.TextView;

import java.util.Collections;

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
    private final Button cameraToggle, micToggle, lens;
    private CameraDevice device;
    private CameraCaptureSession session;
    private Surface cameraTarget;
    private Size previewSize;
    private int orientation;
    private int cameraGeneration;
    private volatile int micGeneration;
    private boolean cameraRequested, micRequested, active, foreground;
    private boolean front = true;

    PortalMediaPreview(Activity owner, MiOSThemeTokens tokens, Runnable backdropChanged) {
        super(owner);
        this.owner = owner;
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
        applyGlassTokens(tokens);
        cameraState = text(tokens, R.string.portal_media_camera_off);
        micState = text(tokens, R.string.portal_media_mic_off);
        column.addView(cameraState);
        LinearLayout cameraButtons = new LinearLayout(owner);
        cameraToggle = button(R.string.portal_media_camera_start, v -> {
            if (cameraRequested) stopCamera();
            else if (approved(Manifest.permission.CAMERA, CAMERA_PERMISSION, cameraState)) {
                cameraRequested = true;
                ((Button) v).setText(R.string.portal_media_camera_stop);
                cameraState.setText(R.string.portal_media_starting);
                openCamera();
            }
        });
        lens = button(R.string.portal_media_use_back, v -> {
            stopCamera();
            front = !front;
            ((Button) v).setText(front ? R.string.portal_media_use_back : R.string.portal_media_use_front);
        });
        cameraButtons.addView(cameraToggle, buttonParams(true));
        cameraButtons.addView(lens, buttonParams(false));
        column.addView(cameraButtons);
        column.addView(micState);
        meter = new ProgressBar(owner, null, android.R.attr.progressBarStyleHorizontal);
        meter.setMax(100);
        meter.setProgressTintList(ColorStateList.valueOf(tokens.accent));
        meter.setContentDescription(owner.getString(R.string.portal_media_mic_level));
        column.addView(meter);
        LinearLayout micButtons = new LinearLayout(owner);
        micToggle = button(R.string.portal_media_mic_start, v -> {
            if (micRequested) stopMic();
            else if (approved(Manifest.permission.RECORD_AUDIO, MIC_PERMISSION, micState)) startMic();
        });
        micButtons.addView(micToggle, buttonParams(true));
        micButtons.addView(button(R.string.portal_media_close, v -> close()),
                buttonParams(false));
        column.addView(micButtons);
        controls = new ScrollView(owner);
        controls.setClipToPadding(false);
        controls.addView(column, new ScrollView.LayoutParams(MATCH_PARENT, WRAP_CONTENT));
        addView(controls, new LayoutParams(MATCH_PARENT, WRAP_CONTENT, Gravity.BOTTOM));
        setSafeInsets(0, 0, 0, 0, 0);
    }

    void applyGlassTokens(MiOSThemeTokens value) {
        if (controlGlass != null && tokens == value) return;
        clearGlassFrame();
        tokens = value;
        controlGlass = new MiOSGlassLayerDrawable(column, preview, value,
                MiOSGlassDrawable.Variant.RAISED, value.cornerRadiusPx, this);
        column.setBackground(controlGlass);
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

    private LinearLayout.LayoutParams buttonParams(boolean first) {
        LinearLayout.LayoutParams params = new LinearLayout.LayoutParams(0, WRAP_CONTENT, 1);
        if (first) params.setMarginEnd(tokens.gapPx);
        params.topMargin = Math.max(1, tokens.gapPx / 2);
        return params;
    }

    boolean isOpen() { return active; }

    void setSafeInsets(int left, int top, int right, int bottom, int dockClearance) {
        LayoutParams stageParams = (LayoutParams) viewfinder.getLayoutParams();
        stageParams.setMargins(left, top, right, bottom);
        viewfinder.setLayoutParams(stageParams);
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
        setVisibility(VISIBLE);
        backdropChanged.run();
    }

    void close() {
        stop();
        active = false;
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
            String selected = null;
            for (String id : manager.getCameraIdList()) {
                CameraCharacteristics characteristics = manager.getCameraCharacteristics(id);
                Integer facing = characteristics.get(CameraCharacteristics.LENS_FACING);
                if (facing == null || facing != (front ? CameraCharacteristics.LENS_FACING_FRONT
                        : CameraCharacteristics.LENS_FACING_BACK)) continue;
                StreamConfigurationMap map = characteristics.get(CameraCharacteristics.SCALER_STREAM_CONFIGURATION_MAP);
                Size[] sizes = map == null ? null : map.getOutputSizes(SurfaceTexture.class);
                if (sizes == null || sizes.length == 0) continue;
                previewSize = chooseSize(sizes);
                Integer sensor = characteristics.get(CameraCharacteristics.SENSOR_ORIENTATION);
                orientation = sensor == null ? 0 : sensor;
                selected = id;
                break;
            }
            if (selected == null) throw new IllegalStateException();
            manager.openCamera(selected, new CameraDevice.StateCallback() {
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
            opened.createCaptureSession(Collections.singletonList(output), new CameraCaptureSession.StateCallback() {
                @Override public void onConfigured(CameraCaptureSession configured) {
                    if (!sameCamera(generation)) { configured.close(); return; }
                    session = configured;
                    try {
                        configured.setRepeatingRequest(request.build(), null, ui);
                        cameraState.setText(R.string.portal_media_camera_live);
                    } catch (Exception failure) {
                        cameraError(generation);
                    }
                }
                @Override public void onConfigureFailed(CameraCaptureSession failed) {
                    failed.close();
                    cameraError(generation);
                }
            }, ui);
        } catch (Exception failure) {
            cameraError(generation);
        }
    }

    @SuppressWarnings("deprecation")
    void orientPreview() {
        if (previewSize == null || preview.getWidth() == 0 || preview.getHeight() == 0) return;
        int rotation = owner.getWindowManager().getDefaultDisplay().getRotation();
        int degrees = rotation == Surface.ROTATION_90 ? 90 : rotation == Surface.ROTATION_180 ? 180
                : rotation == Surface.ROTATION_270 ? 270 : 0;
        int relative = (orientation + (front ? degrees : -degrees) + 360) % 360;
        float w = preview.getWidth(), h = preview.getHeight();
        float bw = previewSize.getWidth(), bh = previewSize.getHeight();
        boolean swapped = relative % 180 != 0;
        float scale = Math.max(w / (swapped ? bh : bw), h / (swapped ? bw : bh));
        Matrix transform = new Matrix();
        transform.setRectToRect(new RectF(0, 0, w, h), new RectF(0, 0, bw, bh), Matrix.ScaleToFit.FILL);
        transform.postTranslate(-bw / 2, -bh / 2);
        transform.postRotate(relative);
        transform.postScale(front ? -scale : scale, scale);
        transform.postTranslate(w / 2, h / 2);
        preview.setTransform(transform);
    }

    private void cameraError(int generation) {
        if (!sameCamera(generation)) return;
        stopCamera();
        cameraState.setText(R.string.portal_media_unavailable);
    }

    private void stopCamera() {
        cameraGeneration++;
        cameraRequested = false;
        if (session != null) { session.close(); session = null; }
        if (device != null) { device.close(); device = null; }
        if (cameraTarget != null) { cameraTarget.release(); cameraTarget = null; }
        previewSize = null;
        previewCover.setVisibility(VISIBLE); // Never show the previous camera's frozen frame.
        clearGlassFrame();
        cameraToggle.setText(R.string.portal_media_camera_start);
        cameraState.setText(R.string.portal_media_camera_off);
    }

    private void startMic() {
        micRequested = true;
        int generation = ++micGeneration;
        micToggle.setText(R.string.portal_media_mic_stop);
        micState.setText(R.string.portal_media_starting);
        audio.execute(() -> measureMic(generation));
    }

    private void stopMic() {
        micRequested = false;
        micGeneration++;
        meter.setProgress(0);
        micToggle.setText(R.string.portal_media_mic_start);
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
