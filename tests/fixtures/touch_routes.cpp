// AI-hint: Drives the touch registry that hyprland-touch-routing.patch adds: contacts, frames, cancels and reuse.
// AI-related: usr/share/mios/hyprland/patches/hyprland-touch-routing.patch, src/mios-rs/mios-tests/src/hyprland_and_3d/glass.rs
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
