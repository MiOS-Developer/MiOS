package io.mios.portal;

import android.annotation.TargetApi;
import android.graphics.BlendMode;
import android.graphics.Bitmap;
import android.graphics.BitmapShader;
import android.graphics.Canvas;
import android.graphics.ColorSpace;
import android.graphics.HardwareRenderer;
import android.graphics.Paint;
import android.graphics.Picture;
import android.graphics.PixelFormat;
import android.graphics.RecordingCanvas;
import android.graphics.RenderNode;
import android.graphics.RuntimeShader;
import android.graphics.Shader;
import android.hardware.HardwareBuffer;
import android.media.Image;
import android.media.ImageReader;
import android.os.Build;
import android.os.SystemClock;

import java.util.ArrayDeque;

/**
 * The MiOS desktop living wallpaper on Android, to the desktop spec ({@code usr/share/mios/wallpaper/Host.qml},
 * {@code shaders/ocean-sim.frag}, {@code shaders/ocean-present.frag}, [theme.wallpaper]).
 *
 * Two GPU passes, exactly as the native Linux host:
 * - SIM: a low-resolution colour(rgb)+height field is advected along curl-noise flow, diffused with the 3x3 tent
 *   kernel in reference-grid units, and blended toward the 24 wandering SSOT palette emitters. It feeds back on
 *   itself every step through an {@link ImageReader} ring rendered by a private {@link HardwareRenderer}.
 * - PRES: the field is upscaled bilinearly and presented as a calm ocean (wave normal from the height gradient +
 *   ambient swell, lit, mode grade, sub-LSB dither, login spill) at the view's full resolution.
 *
 * Sizes follow Host.qml: canvas = logical size x min(dpr, 1.5); native field = canvas x nsim (0.25); kernel offsets in
 * the HTML reference grid = canvas x sim (0.6). Rate independence follows ocean-sim.frag: u_rate = reference steps/s
 * (30) / actual steps/s compounds the per-step constants, so the field evolves the same per second at any rate.
 *
 * The field stores premultiplied colour with alpha = 0.5 + height / 5 (height in [0, 2.5]), keeping alpha >= 0.5 so the
 * 8-bit unpremultiply never loses colour precision.
 */
@TargetApi(Build.VERSION_CODES.TIRAMISU)
public final class MiOSLivingWallpaper {

    /** Host.qml defaultPalette (SSOT ANSI 0..15). */
    static final int[] PALETTE = {
            0x282262, 0xDC271B, 0x3E7765, 0xF35C15, 0x1A407F, 0x734F39, 0xB7C9D7, 0xE7DFD3,
            0x948E8E, 0xFF6B5C, 0x5FAA8E, 0xFF8540, 0x3D6BA8, 0x9D7660, 0xE0E0E0, 0xFFFFFF
    };
    /** Host.qml defaultWeights. */
    static final float[] WEIGHTS = {
            1.00f, 0.30f, 0.60f, 0.55f, 0.85f, 0.35f, 0.70f, 0.95f,
            0.55f, 0.22f, 0.30f, 0.28f, 0.45f, 0.22f, 0.55f, 0.18f
    };
    static final float SPEED = 0.40f;        // Host.qml speed
    static final float REF_FPS = 30f;        // [theme.wallpaper] framerate (the HTML's FPS)
    static final float DPR_CAP = 1.5f;       // Host.qml dpr
    static final float NATIVE_SIM = 0.25f;   // Host.qml nsim
    static final float REF_SIM = 0.6f;       // Host.qml sim
    static final long INTRO_MS = 3500L;      // Host.qml intro
    static final int EMITTERS = 24;

    private static final String NOISE =
            "float hash21(float2 p){ p=fract(p*float2(123.34,345.45)); p+=dot(p,p+34.345); return fract(p.x*p.y); }\n";

    static final String SIM_AGSL =
            "uniform shader uPrev;\n"
            + "uniform float2 uField;\n"
            + "uniform float uTime;\n"
            + "uniform float uDt;\n"
            + "uniform float uAsp;\n"
            + "uniform float uReset;\n"
            + "uniform float uRate;\n"
            + "uniform float2 uRef;\n"
            + "uniform float3 uBg;\n"
            + "uniform float4 uPal[16];\n"
            + NOISE
            + "float4 prevAt(float2 uvGL){ float4 c=uPrev.eval(float2(uvGL.x, 1.0-uvGL.y)*uField);\n"
            + "  float a=max(c.a, 0.5); return float4(c.rgb/a, (a-0.5)*5.0); }\n"
            + "float vnoise(float2 p){ float2 i=floor(p); float2 f=fract(p);\n"
            + "  float a=hash21(i); float b=hash21(i+float2(1.,0.)); float c=hash21(i+float2(0.,1.)); float d=hash21(i+float2(1.,1.));\n"
            + "  float2 u=f*f*f*(f*(f*6.-15.)+10.); return mix(mix(a,b,u.x),mix(c,d,u.x),u.y); }\n"
            + "float fbm(float2 p){ float s=0.; float a=.55; for(int k=0;k<4;k++){ s+=a*vnoise(p); p=p*1.9+3.1; a*=.5; } return s; }\n"
            + "float pot(float2 p, float t){ return fbm(p*0.9 + float2(0.0,-t*0.15)); }\n"
            + "float2 curl(float2 p, float t){ float e=0.006;\n"
            + "  float n1=pot(p+float2(0.,e),t); float n2=pot(p-float2(0.,e),t); float n3=pot(p+float2(e,0.),t); float n4=pot(p-float2(e,0.),t);\n"
            + "  return float2(n1-n2, -(n3-n4))/(2.0*e); }\n"
            + "float3 gSc; float gSw;\n"
            + "void emitOne(float i, float4 pc, float2 uv){\n"
            + "  float wk=pc.a;\n"
            + "  float2 seed=fract(sin(float2(i*12.9+1.7, i*78.2+3.1))*43758.5);\n"
            + "  float ph=seed.x*40.0; float amp=0.34+0.10*seed.y;\n"
            + "  float2 pos=float2(0.5)+amp*float2(\n"
            + "    0.55*sin(uTime*(0.030+0.015*seed.x)+ph)+0.45*sin(uTime*(0.021+0.010*seed.y)+ph*1.7),\n"
            + "    0.55*cos(uTime*(0.027+0.013*seed.y)+ph)+0.45*sin(uTime*(0.019+0.009*seed.x)+ph*2.1));\n"
            + "  float osc=0.5+0.5*sin(uTime*(0.14+0.03*i)+i*2.1);\n"
            + "  float gate=smoothstep(1.0-wk, 1.0-wk+0.20, osc);\n"
            + "  float breath=(0.35+0.65*osc)*gate*(0.45+0.55*wk);\n"
            + "  float r=0.13+0.06*wk;\n"
            + "  float2 d=(uv-pos)*float2(uAsp,1.0);\n"
            + "  float g=breath*exp(-dot(d,d)/(2.0*r*r));\n"
            + "  gSc+=pc.rgb*g; gSw+=g; }\n"
            + "bool atRef(){ return abs(uRate-1.0) < 1e-6; }\n"
            + "float4 fetchBlur(float2 c){\n"
            + "  if (uReset > 0.5) return float4(uBg, 0.0);\n"
            + "  float2 tx=2.6/uRef;\n"
            + "  if (!atRef()) tx *= sqrt(uRate);\n"
            + "  float4 b=prevAt(c)*4.0;\n"
            + "  b+=(prevAt(c+float2(tx.x,0.0))+prevAt(c-float2(tx.x,0.0))+prevAt(c+float2(0.0,tx.y))+prevAt(c-float2(0.0,tx.y)))*2.0;\n"
            + "  b+=prevAt(c+tx)+prevAt(c-tx)+prevAt(c+float2(tx.x,-tx.y))+prevAt(c+float2(-tx.x,tx.y));\n"
            + "  return b/16.0; }\n"
            + "half4 main(float2 fc){\n"
            + "  float2 tl=fc/uField;\n"
            + "  float2 uv=float2(tl.x, 1.0-tl.y);\n"
            + "  float2 pv=float2(uv.x*uAsp, uv.y);\n"
            + "  float2 v=curl(pv*0.5, uTime*0.06)*0.18; v.y+=0.006;\n"
            + "  float2 srcp=pv - v*uDt; float2 src=float2(srcp.x/uAsp, srcp.y);\n"
            + "  float4 fld=fetchBlur(src);\n"
            + "  if (atRef()) fld.a=mix(fld.a, 0.0, 0.020);\n"
            + "  else fld.a=mix(fld.a, 0.0, 1.0 - pow(1.0 - 0.020, uRate));\n"
            + "  gSc=float3(0.0); gSw=0.0;\n"
            + "  for(int k=0;k<16;k++){ emitOne(float(k), uPal[k], uv); }\n"
            + "  for(int k=16;k<24;k++){ emitOne(float(k), uPal[k-16], uv); }\n"
            + "  float3 tgt = gSw>1e-4 ? gSc/gSw : fld.rgb;\n"
            + "  float w = clamp(gSw,0.0,1.0)*0.06;\n"
            + "  if (!atRef()) w = 1.0 - pow(1.0 - w, uRate);\n"
            + "  float3 col=mix(fld.rgb, tgt, w);\n"
            + "  float h = atRef() ? clamp(fld.a + gSw*0.018, 0.0, 2.5) : clamp(fld.a + gSw*0.018*uRate, 0.0, 2.5);\n"
            // Sub-LSB noise keeps slow 8-bit blends moving instead of sticking one step short of the target.
            + "  col += (hash21(fc + fract(uTime*7.31)) - 0.5) / 255.0;\n"
            + "  float a = 0.5 + clamp(h, 0.0, 2.5) / 5.0;\n"
            + "  return half4(half3(clamp(col,0.0,1.0)*a), half(a));\n"
            + "}\n";

    static final String PRES_AGSL =
            "uniform shader uField;\n"
            + "uniform float2 uFieldSize;\n"
            + "uniform float2 uRes;\n"
            + "uniform float uTime;\n"
            + "uniform float uAsp;\n"
            + "uniform float uDark;\n"
            + "uniform float uIntro;\n"
            + "uniform float2 uRef;\n"
            + NOISE
            + "float4 fieldAt(float2 uvGL){ float4 c=uField.eval(float2(uvGL.x, 1.0-uvGL.y)*uFieldSize);\n"
            + "  float a=max(c.a, 0.5); return float4(c.rgb/a, (a-0.5)*5.0); }\n"
            + "half4 main(float2 fc){\n"
            + "  float2 tl=fc/uRes;\n"
            + "  float2 uv=float2(tl.x, 1.0-tl.y);\n"
            + "  float2 tx=1.35/uRef;\n"
            + "  float hL=fieldAt(uv-float2(tx.x,0.0)).a;\n"
            + "  float hR=fieldAt(uv+float2(tx.x,0.0)).a;\n"
            + "  float hD=fieldAt(uv-float2(0.0,tx.y)).a;\n"
            + "  float hU=fieldAt(uv+float2(0.0,tx.y)).a;\n"
            + "  float2 gb=float2(hR-hL, hU-hD);\n"
            + "  float2 pw=float2(uv.x*uAsp, uv.y);\n"
            + "  float p1=dot(pw,float2(3.1,1.7))+uTime*0.33; float p2=dot(pw,float2(-1.9,3.3))-uTime*0.26;\n"
            + "  float2 gs=0.5*cos(p1)*float2(3.1,1.7)+0.4*cos(p2)*float2(-1.9,3.3);\n"
            + "  float2 grad=gb*2.2 + gs*0.05;\n"
            + "  float3 nrm=normalize(float3(-grad, 1.0));\n"
            + "  float2 wuv=uv + gb*0.10 + gs*0.004;\n"
            + "  float3 col=fieldAt(wuv).rgb;\n"
            + "  float3 ld=normalize(float3(-0.30,0.50,0.81));\n"
            + "  float diff=0.5+0.5*dot(nrm,ld);\n"
            + "  col *= mix(0.93, 1.08, diff);\n"
            + "  float L = dot(col, float3(0.299,0.587,0.114));\n"
            + "  col = pow(max(col,float3(0.0)), float3(mix(1.04, 1.32, uDark)));\n"
            + "  col *= mix(1.0, 0.68, uDark);\n"
            + "  float knee = mix(0.70, 0.50, uDark);\n"
            + "  col = col / (1.0 + max(float3(0.0), col - knee) * mix(0.9, 2.2, uDark));\n"
            + "  col = mix(col, col * mix(0.95, 0.70, uDark), smoothstep(0.55, 0.95, L));\n"
            + "  col *= 0.99;\n"
            + "  col += (hash21(fc+fract(uTime))-0.5)/300.0;\n"
            + "  float dc=length((uv-0.5)*float2(uAsp,1.0));\n"
            + "  float front=uIntro*1.25;\n"
            + "  float s=clamp((dc-front)/(-0.18), 0.0, 1.0); s=s*s*(3.0-2.0*s);\n"
            + "  col=mix(float3(0.0), col, s);\n"
            + "  return half4(half3(clamp(col,0.0,1.0)),1.0);\n"
            + "}\n";

    private final RuntimeShader sim = new RuntimeShader(SIM_AGSL);
    private final RuntimeShader pres = new RuntimeShader(PRES_AGSL);
    private final Paint simPaint = new Paint();
    private final Paint presPaint = new Paint();
    private final RenderNode simNode = new RenderNode("mios-wallpaper-sim");
    private final ArrayDeque<Image> held = new ArrayDeque<>();
    private final long startMs = SystemClock.uptimeMillis();
    private final BitmapShader seedShader;

    private HardwareRenderer renderer;
    private ImageReader reader;
    private Bitmap field;
    private BitmapShader fieldShader;
    private int fieldW, fieldH;
    private float refW = 1f, refH = 1f;
    private boolean reset = true;
    private long lastStepMs = 0L;
    private long introMs = INTRO_MS;
    private boolean failed = false;

    public static boolean isSupported() {
        return Build.VERSION.SDK_INT >= Build.VERSION_CODES.TIRAMISU;
    }

    public MiOSLivingWallpaper(boolean dark) {
        float[] pal = new float[16 * 4];
        for (int i = 0; i < 16; i++) {
            int c = PALETTE[i];
            pal[i * 4] = ((c >> 16) & 0xFF) / 255f;
            pal[i * 4 + 1] = ((c >> 8) & 0xFF) / 255f;
            pal[i * 4 + 2] = (c & 0xFF) / 255f;
            pal[i * 4 + 3] = WEIGHTS[i];
        }
        sim.setFloatUniform("uPal", pal);
        int bg = PALETTE[0];
        sim.setFloatUniform("uBg", ((bg >> 16) & 0xFF) / 255f, ((bg >> 8) & 0xFF) / 255f, (bg & 0xFF) / 255f);
        Bitmap seed = Bitmap.createBitmap(1, 1, Bitmap.Config.ARGB_8888);
        seed.eraseColor(0xFF000000 | bg);
        seedShader = new BitmapShader(seed, Shader.TileMode.CLAMP, Shader.TileMode.CLAMP);
        simPaint.setShader(sim);
        simPaint.setBlendMode(BlendMode.SRC);
        presPaint.setShader(pres);
        presPaint.setDither(false);
        setDark(dark);
    }

    public void setDark(boolean dark) {
        pres.setFloatUniform("uDark", dark ? 1f : 0f);
    }

    public void skipIntro() {
        introMs = 0;
    }

    public boolean isFailed() {
        return failed;
    }

    private float wallSeconds() {
        return (SystemClock.uptimeMillis() - startMs) / 1000f;
    }

    private float intro() {
        if (introMs <= 0) return 1f;
        return Math.min(1f, (SystemClock.uptimeMillis() - startMs) / (float) introMs);
    }

    /** Field and reference grid from the view size in px and the display density (Host.qml sizing). */
    private void ensureField(int viewW, int viewH, float density) {
        float dpr = Math.min(Math.max(density, 0.25f), DPR_CAP);
        float canvasW = viewW / Math.max(density, 0.25f) * dpr;
        float canvasH = viewH / Math.max(density, 0.25f) * dpr;
        int fw = Math.max(16, Math.round(canvasW * NATIVE_SIM));
        int fh = Math.max(16, Math.round(canvasH * NATIVE_SIM));
        refW = Math.max(1f, canvasW * REF_SIM);
        refH = Math.max(1f, canvasH * REF_SIM);
        if (fw == fieldW && fh == fieldH && reader != null) return;
        releaseTargets();
        fieldW = fw;
        fieldH = fh;
        reader = ImageReader.newInstance(fw, fh, PixelFormat.RGBA_8888, 5,
                HardwareBuffer.USAGE_GPU_SAMPLED_IMAGE | HardwareBuffer.USAGE_GPU_COLOR_OUTPUT);
        renderer = new HardwareRenderer();
        renderer.setOpaque(false);
        renderer.setContentRoot(simNode);
        renderer.setSurface(reader.getSurface());
        simNode.setPosition(0, 0, fw, fh);
        reset = true;
        field = null;
        fieldShader = null;
    }

    /** One SIM step into the next ring buffer; the result becomes the presented field. */
    private void step() {
        long now = SystemClock.uptimeMillis();
        float dtWall = lastStepMs == 0L ? 1f / REF_FPS : Math.min(0.25f, Math.max(1f / 240f, (now - lastStepMs) / 1000f));
        lastStepMs = now;
        float rate = Math.max(0.25f, Math.min(8f, dtWall * REF_FPS)); // reference steps / actual steps
        if (Math.abs(rate - 1f) < 0.08f) rate = 1f;                   // at the reference rate: bit-identical pass

        sim.setFloatUniform("uField", fieldW, fieldH);
        sim.setFloatUniform("uTime", wallSeconds() * SPEED);
        sim.setFloatUniform("uDt", dtWall);
        sim.setFloatUniform("uAsp", fieldW / (float) fieldH);
        sim.setFloatUniform("uReset", reset || fieldShader == null ? 1f : 0f);
        sim.setFloatUniform("uRate", rate);
        sim.setFloatUniform("uRef", refW, refH);
        sim.setInputShader("uPrev", fieldShader != null ? fieldShader : seedShader);

        RecordingCanvas rc = simNode.beginRecording(fieldW, fieldH);
        try {
            rc.drawRect(0, 0, fieldW, fieldH, simPaint);
        } finally {
            simNode.endRecording();
        }
        renderer.createRenderRequest().setWaitForPresent(true).syncAndDraw();
        Image img = reader.acquireLatestImage();
        if (img == null) return;
        HardwareBuffer hb = img.getHardwareBuffer();
        if (hb == null) {
            img.close();
            return;
        }
        Bitmap next = Bitmap.wrapHardwareBuffer(hb, ColorSpace.get(ColorSpace.Named.SRGB));
        hb.close();
        if (next == null) {
            img.close();
            return;
        }
        held.addLast(img);
        while (held.size() > 3) {
            held.removeFirst().close(); // never the presented field nor the one a pending frame may still draw
        }
        field = next;
        fieldShader = new BitmapShader(field, Shader.TileMode.CLAMP, Shader.TileMode.CLAMP);
        fieldShader.setFilterMode(BitmapShader.FILTER_MODE_LINEAR);
        reset = false;
    }

    private float presentationTime;
    private float presentationIntro;
    private boolean presentationReady;

    private void setPresUniforms(float w, float h, boolean advance) {
        if (!presentationReady || advance) {
            presentationTime = wallSeconds() * SPEED;
            presentationIntro = intro();
            presentationReady = true;
        }
        pres.setFloatUniform("uFieldSize", fieldW, fieldH);
        pres.setFloatUniform("uRes", w, h);
        pres.setFloatUniform("uTime", presentationTime);
        pres.setFloatUniform("uAsp", w / h);
        pres.setFloatUniform("uIntro", presentationIntro);
        pres.setFloatUniform("uRef", refW, refH);
        pres.setInputShader("uField", fieldShader);
    }

    /** Advance (when a step is due) and present the wallpaper filling {@code w x h}. Returns false if unavailable. */
    public boolean draw(Canvas canvas, int w, int h, float density,
                        long minimumStepMs, boolean advance) {
        if (failed || w <= 0 || h <= 0) return false;
        try {
            ensureField(w, h, density);
            long now = SystemClock.uptimeMillis();
            if (fieldShader == null || (advance && now - lastStepMs >=
                    Math.max(minimumStepMs, (long) (1000f / REF_FPS) - 4))) {
                step();
            }
            if (fieldShader == null) return false;
            setPresUniforms(w, h, advance);
            canvas.drawRect(0, 0, w, h, presPaint);
            return true;
        } catch (RuntimeException e) {
            failed = true;
            releaseTargets();
            return false;
        }
    }

    /** A {@code HARDWARE} snapshot of the presented frame at {@code bw x bh} for the glass surfaces (GPU only). */
    public Bitmap renderHardwareBitmap(int bw, int bh) {
        if (failed || fieldShader == null || bw <= 0 || bh <= 0) return null;
        setPresUniforms(bw, bh, true);
        Picture pic = new Picture();
        Canvas c = pic.beginRecording(bw, bh);
        c.drawRect(0, 0, bw, bh, presPaint);
        pic.endRecording();
        return Bitmap.createBitmap(pic, bw, bh, Bitmap.Config.HARDWARE);
    }

    private void releaseTargets() {
        while (!held.isEmpty()) {
            try {
                held.removeFirst().close();
            } catch (RuntimeException ignored) {
                // already closed
            }
        }
        if (renderer != null) {
            renderer.destroy();
            renderer = null;
        }
        if (reader != null) {
            reader.close();
            reader = null;
        }
        field = null;
        fieldShader = null;
        fieldW = fieldH = 0;
    }

    public void release() {
        releaseTargets();
    }
}
