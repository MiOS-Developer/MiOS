package io.mios.portal;

import org.junit.Test;

import static org.junit.Assert.assertEquals;
import static org.junit.Assert.assertFalse;
import static org.junit.Assert.assertNotNull;
import static org.junit.Assert.assertNull;
import static org.junit.Assert.assertTrue;

public class PortalUriPolicyTest {

    private static final PortalUriPolicy.Origin PORTAL =
            PortalUriPolicy.parsePortalOrigin("https://mios.example.ts.net/");

    @Test
    public void portalExactOriginAllowed() {
        PortalUriPolicy.Evaluation ev = PortalUriPolicy.evaluate("https://mios.example.ts.net/portal/home", PORTAL);
        assertTrue(ev.isAllowed());
        assertTrue(ev.isPortal());
        assertFalse(ev.lookalikeWarning);
        assertEquals("https://mios.example.ts.net", ev.origin.display());
        assertEquals(PortalUriPolicy.Decision.ALLOW_PORTAL, ev.decision);
    }

    @Test
    public void defaultHttpsPortNormalized() {
        PortalUriPolicy.Evaluation ev = PortalUriPolicy.evaluate("https://MIOS.EXAMPLE.TS.NET:443/chat", PORTAL);
        assertTrue(ev.isPortal());
        assertEquals("https://mios.example.ts.net", ev.origin.display());
        assertEquals("https://mios.example.ts.net/chat", ev.normalizedUrl);
    }

    @Test
    public void externalHttpsAllowedWithoutPortalFlag() {
        PortalUriPolicy.Evaluation ev = PortalUriPolicy.evaluate("https://developer.android.com/guide", PORTAL);
        assertTrue(ev.isAllowed());
        assertFalse(ev.isPortal());
        assertFalse(ev.lookalikeWarning);
        assertEquals(PortalUriPolicy.Decision.ALLOW_EXTERNAL_HTTPS, ev.decision);
    }

    @Test
    public void lookalikeOriginsFlaggedAsNonPortal() {
        String[] lookalikes = {
                "https://mios.example.ts.net.evil.com/",
                "https://evil-mios.example.ts.net/",
                "https://mios.example.ts.net:8443/",
                "https://mios.evil.com/",
                "https://mi0s.example.ts.net/",
                "https://xn--mos-vma.example.ts.net/"
        };
        for (String url : lookalikes) {
            PortalUriPolicy.Evaluation ev = PortalUriPolicy.evaluate(url, PORTAL);
            assertTrue("expected allowed external for " + url, ev.isAllowed());
            assertFalse("must NOT be Portal for " + url, ev.isPortal());
            assertTrue("expected lookalike warning for " + url, ev.lookalikeWarning);
        }
    }

    @Test
    public void cleartextHttpBlocked() {
        PortalUriPolicy.Evaluation ev = PortalUriPolicy.evaluate("http://mios.example.ts.net/", PORTAL);
        assertFalse(ev.isAllowed());
        assertEquals(PortalUriPolicy.Decision.BLOCK_CLEARTEXT, ev.decision);

        PortalUriPolicy.Evaluation typed = PortalUriPolicy.evaluateUserInput("http://example.com", PORTAL);
        assertFalse(typed.isAllowed());
        assertEquals(PortalUriPolicy.Decision.BLOCK_CLEARTEXT, typed.decision);
    }

    @Test
    public void unsafeSchemesBlocked() {
        String[] blocked = {
                "javascript:alert(1)",
                "JAVASCRIPT://%0aalert(1)",
                "file:///etc/passwd",
                "content://com.android.contacts/data",
                "data:text/html,<script>alert(1)</script>",
                "blob:https://mios.example.ts.net/uuid",
                "intent://example.com#Intent;scheme=https;end",
                "android-app://com.android.settings",
                "mailto:user@example.com",
                "tel:+15551234567",
                "sms:5551234",
                "ftp://example.com/file"
        };
        for (String url : blocked) {
            PortalUriPolicy.Evaluation ev = PortalUriPolicy.evaluate(url, PORTAL);
            assertFalse("should block " + url, ev.isAllowed());
            assertEquals("unsafe scheme expected for " + url,
                    PortalUriPolicy.Decision.BLOCK_UNSAFE_SCHEME, ev.decision);
        }
    }

    @Test
    public void embeddedCredentialsBlockedAndStrippedForDisplay() {
        PortalUriPolicy.Evaluation ev = PortalUriPolicy.evaluate("https://admin:secret@mios.example.ts.net/", PORTAL);
        assertFalse(ev.isAllowed());
        assertEquals(PortalUriPolicy.Decision.BLOCK_EMBEDDED_CREDENTIALS, ev.decision);
        assertFalse("display URL must strip password", ev.normalizedUrl.contains("secret"));
        assertFalse("display URL must strip username", ev.normalizedUrl.contains("admin@"));
    }

    @Test
    public void backslashAndControlCharsBlocked() {
        assertFalse(PortalUriPolicy.evaluate("https://mios.example.ts.net\\@evil.com/", PORTAL).isAllowed());
        assertFalse(PortalUriPolicy.evaluate("https://mios.example.ts.net/\nfoo", PORTAL).isAllowed());
        assertFalse(PortalUriPolicy.evaluate("https://mios.example.ts.net/foo bar", PORTAL).isAllowed());
        assertFalse(PortalUriPolicy.evaluate("//evil.com/path", PORTAL).isAllowed());
        assertFalse(PortalUriPolicy.evaluateUserInput("//evil.com/path", PORTAL).isAllowed());
    }

    @Test
    public void bareHostnameUpgradesToHttpsOnlyWhenNoScheme() {
        PortalUriPolicy.Evaluation ev = PortalUriPolicy.evaluateUserInput("mios.example.ts.net/status", PORTAL);
        assertTrue(ev.isPortal());
        assertEquals("https://mios.example.ts.net/status", ev.normalizedUrl);
    }

    @Test
    public void invalidPortalConfigReturnsNull() {
        assertNull(PortalUriPolicy.parsePortalOrigin("http://insecure.example.com/"));
        assertNull(PortalUriPolicy.parsePortalOrigin("javascript:void(0)"));
        assertNull(PortalUriPolicy.parsePortalOrigin("https://"));
        assertNull(PortalUriPolicy.parsePortalOrigin("https://host:99999/"));
        assertNotNull(PortalUriPolicy.parsePortalOrigin("https://mios.example.ts.net:8443/"));
    }
    @Test
    public void validatedBuildPresetSeedsFreshHomeButInvalidPresetFallsBack() {
        String fallback = "https://mios.your-tailnet.ts.net/";
        assertEquals("https://portal.example/", PortalUriPolicy.resolveDefaultHome("https://PORTAL.example", fallback));
        assertEquals(fallback, PortalUriPolicy.resolveDefaultHome("", fallback));
        assertEquals(fallback, PortalUriPolicy.resolveDefaultHome("http://portal.example/", fallback));
        assertEquals(fallback, PortalUriPolicy.resolveDefaultHome("https://user@portal.example/", fallback));
    }

    @Test
    public void sensitiveAuthParamsRedactedFromHistoryAndDisplayUrls() {
        assertEquals(
                "https://portal.example/callback?page=2",
                PortalUriPolicy.redactSensitiveParams(
                        "https://portal.example/callback?code=SEC123&page=2&STATE=abc&access%5Ftoken=tok#id_token=jwt"));
        assertEquals(
                "https://portal.example/login",
                PortalUriPolicy.redactSensitiveParams(
                        "https://portal.example/login?X-Amz-Signature=deadbeef&token=xyz#access_token=t"));
        assertEquals(
                "https://portal.example/docs?q=glass&sort=asc#overview",
                PortalUriPolicy.redactSensitiveParams(
                        "https://portal.example/docs?q=glass&sort=asc#overview"));
        assertEquals(
                "https://portal.example/oauth",
                PortalUriPolicy.redactSensitiveParams(
                        "https://admin:pw@portal.example/oauth?refresh_token=r&session_id=s"));
        assertEquals(
                "https://portal.example/#/callback",
                PortalUriPolicy.redactSensitiveParams(
                        "https://portal.example/#/callback?code=123&state=xyz"));
        assertEquals(
                "https://portal.example/#/callback?page=2",
                PortalUriPolicy.redactSensitiveParams(
                        "https://portal.example/?token=outer#/callback?code=123&page=2&access%5Ftoken=tok"));
        assertEquals(
                "https://portal.example/",
                PortalUriPolicy.redactSensitiveParams(
                        "https://portal.example/#?code=123"));
        assertEquals(
                "https://portal.example/#/docs?q=glass",
                PortalUriPolicy.redactSensitiveParams(
                        "https://portal.example/#/docs?q=glass&id_token=jwt"));
        assertEquals(
                "https://portal.example/#section=1",
                PortalUriPolicy.redactSensitiveParams(
                        "https://portal.example/#section=1&token=secret"));
        assertEquals(
                "https://portal.example/#/overview",
                PortalUriPolicy.redactSensitiveParams(
                        "https://portal.example/#/overview"));
        assertEquals("", PortalUriPolicy.redactSensitiveParams(null));
        assertEquals("", PortalUriPolicy.redactSensitiveParams(""));
    }
}
