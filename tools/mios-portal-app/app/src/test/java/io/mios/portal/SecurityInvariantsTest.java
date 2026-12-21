package io.mios.portal;

import org.junit.Test;

import java.io.IOException;
import java.nio.charset.StandardCharsets;
import java.nio.file.Files;
import java.nio.file.Path;
import java.nio.file.Paths;
import java.util.stream.Stream;

import static org.junit.Assert.assertFalse;
import static org.junit.Assert.assertTrue;

/**
 * Static security invariant gate verifying the Android MiOS Portal browser
 * never introduces JS bridges, TLS bypasses, cleartext traffic, or file access.
 */
public class SecurityInvariantsTest {

    private static Path resolveAppRoot() {
        Path cwd = Paths.get("").toAbsolutePath();
        if (Files.isDirectory(cwd.resolve("src/main/java"))) {
            return cwd;
        }
        return cwd.resolve("app");
    }

    @Test
    public void javaSourcesContainNoJsBridgeOrTlsBypass() throws IOException {
        Path javaDir = resolveAppRoot().resolve("src/main/java");
        assertTrue("expected main java dir: " + javaDir, Files.isDirectory(javaDir));
        StringBuilder combined = new StringBuilder();
        try (Stream<Path> files = Files.walk(javaDir)) {
            for (Path p : (Iterable<Path>) files.filter(f -> f.toString().endsWith(".java"))::iterator) {
                String text = new String(Files.readAllBytes(p), StandardCharsets.UTF_8);
                assertFalse("addJavascriptInterface forbidden in " + p,
                        text.contains("addJavascriptInterface"));
                assertFalse("SslErrorHandler.proceed forbidden in " + p,
                        text.contains(".proceed("));
                assertFalse("MIXED_CONTENT_ALWAYS_ALLOW forbidden in " + p,
                        text.contains("MIXED_CONTENT_ALWAYS_ALLOW"));
                combined.append(text).append('\n');
            }
        }
        String all = combined.toString();
        assertTrue("expected MIXED_CONTENT_NEVER_ALLOW", all.contains("MIXED_CONTENT_NEVER_ALLOW"));
        assertTrue("expected setAllowFileAccess(false)", all.contains("setAllowFileAccess(false)"));
        assertTrue("expected setAllowContentAccess(false)", all.contains("setAllowContentAccess(false)"));
        assertTrue("expected setAcceptThirdPartyCookies(wv, false)",
                all.contains("setAcceptThirdPartyCookies(wv, false)"));
        assertTrue("expected handler.cancel()", all.contains("handler.cancel()"));
    }

    @Test
    public void manifestDisablesCleartextAndBackup() throws IOException {
        Path manifest = resolveAppRoot().resolve("src/main/AndroidManifest.xml");
        String text = new String(Files.readAllBytes(manifest), StandardCharsets.UTF_8);
        assertTrue("cleartext traffic must stay disabled",
                text.contains("android:usesCleartextTraffic=\"false\""));
        assertTrue("backup must stay disabled",
                text.contains("android:allowBackup=\"false\""));
    }
}
