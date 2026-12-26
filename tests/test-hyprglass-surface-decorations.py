#!/usr/bin/env python3
# AI-hint: Verify paired Hyprland and HyprGlass render events, including pass order and safe listener removal.
# AI-related: usr/share/mios/hyprland/patches/{hyprland,hyprglass}-surface-decorations.patch
"""The geometry and rendering stay in HyprGlass. These tests exercise delivery and lifecycle."""

import os
from pathlib import Path
import shlex
import shutil
import subprocess
import tempfile
import tomllib
import unittest

ROOT = Path(__file__).resolve().parents[1]
PATCHES = ROOT / "usr/share/mios/hyprland/patches"
COMPOSITOR = PATCHES / "hyprland-surface-decorations.patch"
PLUGIN = PATCHES / "hyprglass-surface-decorations.patch"


def added(patch):
    return "\n".join(line[1:] for line in patch.splitlines() if line.startswith("+") and not line.startswith("+++"))


class SurfaceDecorations(unittest.TestCase):
    def test_series_are_paired_and_ordered(self):
        with (ROOT / "usr/share/mios/mios.toml").open("rb") as file:
            config = tomllib.load(file)["desktop"]["hyprland"]
        for component, dependency, extra in (
            ("compositor", "hyprland-screenshare-no-monitor.patch", COMPOSITOR),
            ("hyprglass", "hyprglass-mios-glass.patch", PLUGIN),
        ):
            patches = [ROOT / name for name in config[component]["patches"]]
            self.assertEqual(patches.count(extra), 1)
            self.assertLess(patches.index(PATCHES / dependency), patches.index(extra))

    def test_glass_routes_to_compositor_events(self):
        plugin = added(PLUGIN.read_text())
        compositor = added(COMPOSITOR.read_text())
        self.assertIn("surfaceDecorations().submitLayer", compositor)
        self.assertIn("el->type() == EK_SURFACE", compositor)
        self.assertIn("surfaceDecorations().submitSurface", compositor)
        for event, handler in (("layer", "decorateLayer"), ("surface", "decorateSurface")):
            self.assertIn(f"{event}Decoration", plugin)
            self.assertIn(f"events.{event}.listen({handler})", plugin)
            self.assertIn(f"{event}Decoration.reset()", plugin)
        for feature in ("Layer", "Subsurface"):
            before = plugin.index(f"request.append(makeUnique<CGlass{feature}PassElement>")
            middle = plugin.index("request.append(std::move(el))", before)
            self.assertGreater(plugin.index(f"request.append(makeUnique<CGlass{feature}CompositeElement>"), middle)
        for leftover in ("createFunctionHook", "m_original", "findFunctionsByName"):
            self.assertNotIn(leftover, plugin)

    def test_native_greeter_review_is_inert_and_scoped(self):
        with (ROOT / "usr/share/mios/mios.toml").open("rb") as file:
            greeter = tomllib.load(file)["desktop"]["greeter"]
        self.assertEqual(greeter["compositor"], "cage")
        self.assertFalse(greeter.get("native_hyprland", {}).get("enabled", False))
        render = (ROOT / "tools/native/mios-gen/src/render.rs").read_text()
        main = (ROOT / "tools/native/mios-gen/src/main.rs").read_text()
        greeter_src = (ROOT / "tools/native/mios-gen/src/greeter.rs").read_text()
        self.assertIn('hyprglass_lua(data, h, rate_policy.is_some(), GlassScope::Desktop)', render)
        review = render.split("pub fn project_greeter_native_glass", 1)[1].split(
            "mod native_greeter_glass_tests", 1)[0]
        self.assertIn("GlassScope::Greeter", review)
        self.assertIn("greeter_glass_config_calls_completed = false", review)
        self.assertIn("paired compositor and Hyprglass surface-decoration source patches", review)
        for forbidden in ("hl.exec_cmd", "hl.bind", "io.open", "systemctl", "GREETD_SOCK"):
            self.assertNotIn(forbidden, review)
        self.assertIn('name = "render-greeter-native-glass"', main)
        run = greeter_src.split("pub fn native_glass_review", 1)[1].split(
            "pub fn run", 1)[0]
        self.assertIn("resolve_projection(root)", run)
        self.assertNotIn("exec_greeter", run)
        self.assertNotIn("write_atomic", run)

    def test_actual_signal_path(self):
        # Use the real SDK's unique pointers and signal implementation. Only the
        # payload is a stand-in. This requires no Wayland socket or desktop.
        sdk = Path(os.environ.get("MIOS_HYPRLAND_SOURCE", "/usr/include/hyprland")) / "src"
        if not (sdk / "desktop/DesktopTypes.hpp").is_file():
            self.skipTest("set MIOS_HYPRLAND_SOURCE to the extracted compositor source or SDK root")
        if not shutil.which("c++") or not shutil.which("pkg-config"):
            self.skipTest("C++ compiler and pkg-config required")
        flags = subprocess.check_output(["pkg-config", "--cflags", "--libs", "hyprutils"], text=True)
        header = added(COMPOSITOR.read_text().split("diff --git a/src/render/Renderer.hpp")[0])
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            (root / "render").mkdir()
            for directory in ("desktop", "helpers"):
                (root / directory).symlink_to((sdk / directory).resolve())
            (root / "render/SurfaceDecorations.hpp").write_text(header + "\n")
            (root / "test.cpp").write_text(SIGNAL_TEST)
            subprocess.run(["c++", "-std=c++23", "test.cpp", "-o", "test", *shlex.split(flags)], cwd=root, check=True)
            subprocess.run([str(root / "test")], cwd=root, check=True)


SIGNAL_TEST = r"""
#include <cassert>
#include <utility>
#include <vector>
#include "render/SurfaceDecorations.hpp"

class IPassElement {
  public:
    explicit IPassElement(int id) : id(id) {}
    int id;
};
namespace Render { class CRenderContext {}; }

int main() {
    using namespace Render;
    SSurfaceDecorations events;
    CRenderContext context;
    PHLLS layer;
    PHLMONITOR monitor;
    std::vector<int> order;
    auto append = [&](UP<IPassElement>&& item) {
        auto owned = std::move(item);
        order.push_back(owned->id);
    };
    auto draw = [&] {
        auto surface = makeUnique<IPassElement>(3);
        events.submitSurface({surface, append});
        assert(!surface);
    };
    auto run = [&](std::vector<int> expected) {
        order.clear();
        events.submitLayer({context, layer, monitor, true, false, false, draw});
        assert(order == expected);
    };
    run({3});
    auto layers = events.layer.listen([&](SLayerDecoration& e) {
        assert(e.popups && !e.workspaceScene && !e.lockscreen);
        auto content = std::exchange(e.submit, {});
        order.push_back(1);
        content();
        order.push_back(5);
    });
    run({1, 3, 5});
    auto items = events.surface.listen([](SSurfaceDecoration& e) {
        e.append(makeUnique<IPassElement>(2));
        e.append(std::move(e.element));
        e.append(makeUnique<IPassElement>(4));
    });
    run({1, 2, 3, 4, 5});
    layers.reset();
    run({2, 3, 4});
    items.reset();
    run({3});
}
"""


if __name__ == "__main__":
    unittest.main()
