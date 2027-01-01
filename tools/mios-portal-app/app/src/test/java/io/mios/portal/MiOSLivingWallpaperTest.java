package io.mios.portal;

import org.junit.Test;

import java.io.IOException;
import java.nio.charset.StandardCharsets;
import java.nio.file.Files;
import java.nio.file.Path;
import java.nio.file.Paths;
import java.util.ArrayList;
import java.util.List;
import java.util.regex.Matcher;
import java.util.regex.Pattern;

import static org.junit.Assert.assertEquals;
import static org.junit.Assert.assertTrue;

/**
 * Pure-JVM SSOT parity tests for {@link MiOSLivingWallpaper} against
 * {@code usr/share/mios/wallpaper/Host.qml}, {@code shaders/ocean-sim.frag},
 * and {@code usr/share/mios/mios.toml}.
 */
public class MiOSLivingWallpaperTest {

    private static Path resolveRepoRoot() {
        Path p = Paths.get("").toAbsolutePath();
        for (int i = 0; i < 6 && p != null; i++) {
            if (Files.isRegularFile(p.resolve("usr/share/mios/wallpaper/Host.qml"))) {
                return p;
            }
            p = p.getParent();
        }
        throw new IllegalStateException("Could not locate repo root from " + Paths.get("").toAbsolutePath());
    }

    private static String readUtf8(Path path) throws IOException {
        return new String(Files.readAllBytes(path), StandardCharsets.UTF_8);
    }

    private static float parseHostNumDefault(String qml, String key) {
        Matcher m = Pattern.compile("num\\(\"" + Pattern.quote(key) + "\",\\s*(?:num\\([^)]*\\)|([0-9.]+))").matcher(qml);
        assertTrue("Missing Host.qml default for " + key, m.find());
        assertTrue("Expected literal numeric default for " + key, m.group(1) != null);
        return Float.parseFloat(m.group(1));
    }

    @Test
    public void paletteAndWeightsMatchHostQmlAndMiosTomlSsot() throws IOException {
        Path root = resolveRepoRoot();
        String qml = readUtf8(root.resolve("usr/share/mios/wallpaper/Host.qml"));
        String toml = readUtf8(root.resolve("usr/share/mios/mios.toml"));

        Matcher palM = Pattern.compile("defaultPalette:\\s*\\[(.*?)\\]", Pattern.DOTALL).matcher(qml);
        assertTrue("Missing defaultPalette in Host.qml", palM.find());
        List<Integer> qmlPalette = new ArrayList<>();
        Matcher hexM = Pattern.compile("\"([0-9A-Fa-f]{6})\"").matcher(palM.group(1));
        while (hexM.find()) {
            qmlPalette.add(Integer.parseInt(hexM.group(1), 16));
        }
        assertEquals(16, qmlPalette.size());
        assertEquals(16, MiOSLivingWallpaper.PALETTE.length);
        for (int i = 0; i < 16; i++) {
            assertEquals("PALETTE[" + i + "] mismatch vs Host.qml",
                    qmlPalette.get(i).intValue(), MiOSLivingWallpaper.PALETTE[i]);
        }

        // Cross-check against MiOS Hokusai ANSI 0..15 in usr/share/mios/mios.toml.
        Matcher hokusai = Pattern.compile("\\{\\s*label\\s*=\\s*\"MiOS Hokusai\".*\\}").matcher(toml);
        assertTrue("Missing MiOS Hokusai palette in mios.toml", hokusai.find());
        String hLine = hokusai.group(0);
        for (int i = 0; i < 16; i++) {
            Matcher am = Pattern.compile("ansi_" + i + "_[a-z_]+\\s*=\\s*\"#([0-9A-Fa-f]{6})\"").matcher(hLine);
            assertTrue("Missing ansi_" + i + " in MiOS Hokusai", am.find());
            assertEquals("PALETTE[" + i + "] mismatch vs mios.toml",
                    Integer.parseInt(am.group(1), 16), MiOSLivingWallpaper.PALETTE[i]);
        }

        Matcher wM = Pattern.compile("defaultWeights:\\s*\\[(.*?)\\]", Pattern.DOTALL).matcher(qml);
        assertTrue("Missing defaultWeights in Host.qml", wM.find());
        List<Float> qmlWeights = new ArrayList<>();
        Matcher numM = Pattern.compile("[0-9]+\\.[0-9]+").matcher(wM.group(1));
        while (numM.find()) {
            qmlWeights.add(Float.parseFloat(numM.group(0)));
        }
        assertEquals(16, qmlWeights.size());
        assertEquals(16, MiOSLivingWallpaper.WEIGHTS.length);
        for (int i = 0; i < 16; i++) {
            assertEquals("WEIGHTS[" + i + "] mismatch vs Host.qml",
                    qmlWeights.get(i), MiOSLivingWallpaper.WEIGHTS[i], 0.0001f);
        }

        // Cross-check [theme.wallpaper.motion] weights in mios.toml.
        Matcher motion = Pattern.compile("\\[theme\\.wallpaper\\.motion\\](.*?)\\n\\[", Pattern.DOTALL).matcher(toml);
        assertTrue("Missing [theme.wallpaper.motion]", motion.find());
        Matcher twM = Pattern.compile("weights\\s*=\\s*\\[(.*?)\\]").matcher(motion.group(1));
        assertTrue("Missing weights in [theme.wallpaper.motion]", twM.find());
        List<Float> tomlWeights = new ArrayList<>();
        Matcher tNum = Pattern.compile("[0-9]+\\.[0-9]+").matcher(twM.group(1));
        while (tNum.find()) {
            tomlWeights.add(Float.parseFloat(tNum.group(0)));
        }
        assertEquals(16, tomlWeights.size());
        for (int i = 0; i < 16; i++) {
            assertEquals("WEIGHTS[" + i + "] mismatch vs mios.toml",
                    tomlWeights.get(i), MiOSLivingWallpaper.WEIGHTS[i], 0.0001f);
        }
    }

    @Test
    public void motionConstantsAndEmitterCountMatchHostQmlAndToml() throws IOException {
        Path root = resolveRepoRoot();
        String qml = readUtf8(root.resolve("usr/share/mios/wallpaper/Host.qml"));
        String toml = readUtf8(root.resolve("usr/share/mios/mios.toml"));

        assertEquals(24, MiOSLivingWallpaper.EMITTERS);
        assertEquals(parseHostNumDefault(qml, "n"), MiOSLivingWallpaper.EMITTERS, 0.0001f);
        assertEquals(parseHostNumDefault(qml, "speed"), MiOSLivingWallpaper.SPEED, 0.0001f);
        assertEquals(parseHostNumDefault(qml, "fps"), MiOSLivingWallpaper.REF_FPS, 0.0001f);
        assertEquals(parseHostNumDefault(qml, "dpr"), MiOSLivingWallpaper.DPR_CAP, 0.0001f);
        assertEquals(parseHostNumDefault(qml, "nsim"), MiOSLivingWallpaper.NATIVE_SIM, 0.0001f);
        assertEquals(parseHostNumDefault(qml, "sim"), MiOSLivingWallpaper.REF_SIM, 0.0001f);
        assertEquals(parseHostNumDefault(qml, "intro"), MiOSLivingWallpaper.INTRO_MS, 0.0001f);

        Matcher fpsM = Pattern.compile("\\[theme\\.wallpaper\\].*?^framerate\\s*=\\s*([0-9]+)", Pattern.DOTALL | Pattern.MULTILINE).matcher(toml);
        assertTrue("Missing [theme.wallpaper] framerate", fpsM.find());
        assertEquals(Float.parseFloat(fpsM.group(1)), MiOSLivingWallpaper.REF_FPS, 0.0001f);
    }

    @Test
    public void agslShadersPreserve24EmitterLoopAndOceanSimConstants() throws IOException {
        Path root = resolveRepoRoot();
        String simFrag = readUtf8(root.resolve("usr/share/mios/wallpaper/shaders/ocean-sim.frag"));

        assertTrue(simFrag.contains("for(int k=0;k<24;k++)"));
        String sim = MiOSLivingWallpaper.SIM_AGSL;
        assertTrue(sim.contains("uniform float4 uPal[16];"));
        assertTrue(sim.contains("uniform float uRate;"));
        assertTrue(sim.contains("uniform float3 uBg;"));
        assertTrue(sim.contains("for(int k=0;k<16;k++){ emitOne(float(k), uPal[k], uv); }"));
        assertTrue(sim.contains("for(int k=16;k<24;k++){ emitOne(float(k), uPal[k-16], uv); }"));
        assertTrue(sim.contains("0.020"));
        assertTrue(sim.contains("0.06"));
        assertTrue(sim.contains("0.018"));
        assertTrue(sim.contains("2.6/uRef"));
        assertTrue(sim.contains("0.5 + clamp(h, 0.0, 2.5) / 5.0"));

        String pres = MiOSLivingWallpaper.PRES_AGSL;
        assertTrue(pres.contains("1.35/uRef"));
        assertTrue(pres.contains("uIntro"));
        assertTrue(pres.contains("uDark"));
    }
}
