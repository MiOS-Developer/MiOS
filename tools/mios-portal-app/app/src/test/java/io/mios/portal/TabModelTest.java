package io.mios.portal;

import org.junit.Test;

import static org.junit.Assert.assertEquals;
import static org.junit.Assert.assertFalse;
import static org.junit.Assert.assertNotNull;
import static org.junit.Assert.assertNull;
import static org.junit.Assert.assertTrue;

public class TabModelTest {

    private static final String HOME = "https://mios.example.ts.net/";

    @Test
    public void createSwitchCloseAndMaintainActiveTab() {
        TabModel model = new TabModel();
        TabModel.Tab t1 = model.createTab(HOME, "Portal", true);
        TabModel.Tab t2 = model.createTab("https://docs.example.com/", "Docs", true);
        assertEquals(2, model.count());
        assertEquals(t2.id, model.getActiveTabId());

        assertTrue(model.selectTab(t1.id));
        assertEquals(t1.id, model.getActiveTabId());
        assertFalse(model.selectTab(999));

        TabModel.Tab afterCloseT1 = model.closeTab(t1.id, HOME);
        assertEquals(1, model.count());
        assertEquals(t2.id, afterCloseT1.id);

        // Closing the final tab spawns a clean home tab.
        TabModel.Tab last = model.closeTab(t2.id, HOME);
        assertEquals(1, model.count());
        assertNotNull(last);
        assertEquals(HOME, last.url);
    }

    @Test
    public void respectsMaxTabLimit() {
        TabModel model = new TabModel();
        for (int i = 0; i < TabModel.MAX_TABS; i++) {
            assertNotNull(model.createTab("https://example.com/" + i, "Tab " + i, false));
        }
        assertNull(model.createTab("https://example.com/overflow", "Overflow", false));
        assertEquals(TabModel.MAX_TABS, model.count());
    }

    @Test
    public void serializeAndDeserializePreservesEscapedCharactersAndErrors() {
        TabModel model = new TabModel();
        TabModel.Tab t1 = model.createTab(HOME, "MiOS | Portal \\ Home", true);
        model.updateCommitted(t1.id, HOME, "https://mios.example.ts.net", true, false);

        TabModel.Tab t2 = model.createTab("https://bad.example/", "TLS Fail", true);
        model.updateError(t2.id, TabModel.ErrorKind.TLS, "Cert error", "Line 1\nLine 2 | detail", "https://bad.example/");

        String raw = model.serialize();
        TabModel restored = TabModel.deserialize(raw, HOME);

        assertEquals(2, restored.count());
        assertEquals(t2.id, restored.getActiveTabId());

        TabModel.Tab rt1 = restored.findById(t1.id);
        assertNotNull(rt1);
        assertEquals("MiOS | Portal \\ Home", rt1.title);
        assertTrue(rt1.isPortal);

        TabModel.Tab rt2 = restored.findById(t2.id);
        assertNotNull(rt2);
        assertEquals(TabModel.ErrorKind.TLS, rt2.errorKind);
        assertEquals("Line 1\nLine 2 | detail", rt2.errorDetail);

        TabModel.Tab t3 = restored.createTab("https://next.example/", "Next", true);
        assertNotNull(t3);
        assertTrue(t3.id > t2.id);
    }

    @Test
    public void invalidSerializedDataFallsBackToHomeTab() {
        TabModel restored = TabModel.deserialize("corrupt-payload", HOME);
        assertEquals(1, restored.count());
        assertEquals(HOME, restored.getActiveTab().url);
    }
    @Test
    public void launcherHomeSelectsExactHomeAndLeavesNodeAndOtherPathsIntact() {
        TabModel tabs = new TabModel();
        TabModel.Tab shared = tabs.createTab("https://portal.example/", "Shared", true);
        TabModel.Tab node = tabs.createTab("https://node.example/", "Node", true);
        TabModel.Tab deep = tabs.createTab("https://portal.example/?mode=ai", "Chat", true);
        assertEquals(shared.id, tabs.openHomeTab("https://PORTAL.example", "New tab").id);
        assertEquals(shared.id, tabs.getActiveTabId());
        assertEquals(3, tabs.count());
        assertEquals("https://node.example/", tabs.findById(node.id).url);
        assertEquals("https://portal.example/?mode=ai", tabs.findById(deep.id).url);
    }

    @Test
    public void launcherHomeCreatesNewTabAndNeverRewritesWhenFull() {
        TabModel tabs = new TabModel();
        TabModel.Tab node = tabs.createTab("https://node.example/", "Node", true);
        TabModel.Tab home = tabs.openHomeTab("https://portal.example/", "Home");
        assertEquals("https://portal.example/", home.url);
        assertEquals("https://node.example/", tabs.findById(node.id).url);
        while (tabs.count() < TabModel.MAX_TABS) tabs.createTab("https://other.example/", "Other", true);
        int current = tabs.getActiveTabId();
        assertNull(tabs.openHomeTab("https://different.example/", "Home"));
        assertNull(tabs.openHomeTab("http://node.example/", "Home"));
        assertEquals(current, tabs.getActiveTabId());
    }
}
