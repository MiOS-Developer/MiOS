// AI-hint: Drives the render events that hyprland-surface-decorations.patch adds: pass order, and listeners that go away.
// AI-related: usr/share/mios/hyprland/patches/hyprland-surface-decorations.patch, src/mios-rs/mios-tests/src/hyprland_and_3d/live/shaderglass.rs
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
