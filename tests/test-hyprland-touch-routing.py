#!/usr/bin/env python3
# AI-hint: Exercise the exact compositor's per-device touch registry without a display or input injection.
# AI-related: usr/share/mios/hyprland/patches/hyprland-touch-routing.patch, tools/native/mios-gen/src/hyprland_build.rs
import os
from pathlib import Path
import subprocess
import tempfile
import tomllib
import unittest

ROOT = Path(__file__).resolve().parents[1]
PATCH = ROOT / "usr/share/mios/hyprland/patches/hyprland-touch-routing.patch"


class TouchRouting(unittest.TestCase):
    def test_native_series(self):
        config = tomllib.loads((ROOT / "usr/share/mios/mios.toml").read_text())["desktop"]["hyprland"]["compositor"]
        patches = [ROOT / item for item in config["patches"]]
        self.assertEqual(patches.count(PATCH), 1)
        self.assertLess(patches.index(PATCH.with_name("hyprland-surface-decorations.patch")), patches.index(PATCH))
        for path in patches:
            self.assertTrue(path.is_file(), path)

    def test_contact_lifecycle(self):
        additions = "\n".join(line[1:] for line in PATCH.read_text().splitlines()
                              if line.startswith("+") and not line.startswith("+++"))
        for binding in ("target->m_events.unmap", "target->m_events.destroy", "e.device->m_events.destroy",
                        "PMONITOR->m_events.disconnect", "g_pSessionLockManager->m_events.lock",
                        "g_pSessionLockManager->m_events.unlock"):
            self.assertIn(binding + ".listen(cancel)", additions)
        self.assertIn("seat->client() != route->client", additions)
        self.assertIn("route->origin", additions)
        self.assertIn("route->monitor.lock()", additions)
        self.assertIn("sendTouchMotion(e.timeMs, route->id, local)", additions)

    def test_registry(self):
        header = PATCH.read_text().split("+++ b/src/managers/input/TouchRoutes.hpp\n", 1)[1].split("diff --git ", 1)[0]
        header = "\n".join(line[1:] for line in header.splitlines() if line.startswith("+"))
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            (root / "TouchRoutes.hpp").write_text(header + "\n")
            (root / "test.cpp").write_text(TEST)
            subprocess.run([os.environ.get("CXX", "c++"), "-std=c++23", "-Wall", "-Wextra", "-Werror",
                            "test.cpp", "-o", "test"], cwd=root, check=True)
            subprocess.run([root / "test"], cwd=root, check=True)


TEST = r"""
#include "TouchRoutes.hpp"
#include <cassert>
#include <memory>
struct Sink {
    int frames = 0, cancels = 0;
    std::vector<int> ids;
    void sendFrame() { ++frames; }
    void sendCancel() { ++cancels; }
};
using Target = std::weak_ptr<Sink>;
struct Contact {
    int id, device, slot, client, origin;
    std::vector<Target> receivers;
};
int main() {
    MiosTouch::Routes<Contact, Target> routes;
    const auto app = std::make_shared<Sink>();
    const auto dock = std::make_shared<Sink>();
    auto begin = [&](int device, int slot, int client, int origin, const auto& target) {
        auto& c = routes.begin(device, slot);
        c.client = client;
        c.origin = origin;
        c.receivers.emplace_back(target);
        return c.id;
    };
    auto send = [&](int id) {
        routes.dispatch(id, [&](const auto& target) { target->ids.push_back(id); });
    };
    int a = begin(1, 0, 10, 15, app);
    int b = begin(1, 1, 20, 700, dock);
    int c = begin(2, 0, 10, 20, app);
    assert(a != b && a != c && b != c);
    assert(routes.find(1, 0)->origin == 15 && routes.find(1, 1)->origin == 700 && routes.find(2, 0)->origin == 20);
    send(a); send(b); send(c); send(a);
    routes.frame();
    assert(app->frames == 1 && dock->frames == 1);
    assert((app->ids == std::vector<int>{a,c,a}));
    assert((dock->ids == std::vector<int>{b}));
    send(c); send(b);
    routes.cancel(a);
    routes.cancel(a);
    routes.frame();
    assert(app->cancels == 1 && app->frames == 1 && dock->frames == 2 && !dock->cancels);
    assert(!routes.find(1,0) && !routes.find(2,0) && routes.find(1,1));
    send(a); send(b); routes.end(b); send(b);
    routes.frame(); routes.frame();
    assert(dock->frames == 3 && dock->ids.size() == 3 && routes.active.empty());
    auto stale = std::make_shared<Sink>();
    const auto reused = begin(1, 0, 30, 11, stale);
    assert(reused == a);
    send(reused); stale.reset(); send(reused);
    routes.cancel(reused); routes.frame();
    assert(routes.active.empty() && routes.pending.empty());
}
"""


if __name__ == "__main__":
    unittest.main()
