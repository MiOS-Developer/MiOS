// AI-hint: Host test for timeline.hpp: frames join their presentation by commit ID, and only a frame whose own GPU work exceeds the interval counts as GPU-late.
// AI-related: usr/share/mios/hyprland/plugins/mios-pacing/timeline.hpp, usr/share/mios/hyprland/plugins/mios-pacing/Makefile
#include "../timeline.hpp"

#include <cstdio>
#include <map>

using namespace MiosTimeline;

static int fails = 0;
#define CHECK(c)                                                                                                                                                                   \
    do {                                                                                                                                                                           \
        if (!(c)) {                                                                                                                                                                \
            ++fails;                                                                                                                                                               \
            std::printf("FAIL %s:%d %s\n", __FILE__, __LINE__, #c);                                                                                                                \
        }                                                                                                                                                                          \
    } while (0)

constexpr int64_t MS = 1'000'000;
constexpr int64_t T0 = 1'000'000 * MS;

static SPresented at(int64_t began, int64_t shown, double hz = 100) {
    return {.frame = 1, .beganNs = T0 + began * MS, .shownNs = T0 + shown * MS, .previousNs = T0, .seenNs = T0 + shown * MS, .intervalNs = 1e9 / hz, .adaptive = false};
}

static bool has(const std::string& json, const std::string& part) {
    const bool OK = json.find(part) != std::string::npos;
    if (!OK)
        std::printf("  no %s in %s\n", part.c_str(), json.c_str());
    return OK;
}

static std::string report(const CJoin& j, std::map<uint64_t, uint64_t> gpu, int64_t now) {
    return j.json(now, gpu.empty() ? 0 : gpu.rbegin()->first, [&](uint64_t f) { return gpu.contains(f) ? std::optional{gpu[f]} : std::nullopt; });
}

// A fixed-refresh verdict needs two presentations on the same clock. Use the
// 89.976 Hz case, with enough GPU work to miss a real deadline on the next frame.
constexpr double HZ = 89.976;

static void checkRestart(CJoin& j) {
    constexpr int64_t  GAP = 44'457'000;
    constexpr uint64_t GPU = 34'715'000;
    for (uint64_t frame = 1; frame <= 2; ++frame) {
        const auto SHOWN = T0 + static_cast<int64_t>(frame) * GAP;
        j.rendered(frame, SHOWN - GAP + MS);
        j.result(frame, true);
        j.presented(frame, true, SHOWN, SHOWN, HZ, false);
        const auto R = report(j, {{1, GPU}, {2, GPU}}, SHOWN);
        if (frame == 1)
            CHECK(has(R, "\"last\":{\"frame\":1,\"verdict\":\"no_clock\""));
        else {
            CHECK(has(R, "\"gpu_late\":1,"));
            CHECK(has(R, "\"last\":{\"frame\":2,\"verdict\":\"gpu_late\""));
        }
    }
}

int main() {
    // ---- verdicts (10 ms interval)
    CHECK(verdict(at(1, 10), 4 * MS) == EVerdict::OnTime);
    CHECK(verdict(at(1, 20), 12 * MS) == EVerdict::GpuLate);
    CHECK(verdict(at(1, 20), 4 * MS) == EVerdict::OtherLate);
    CHECK(verdict(at(1, 10), 12 * MS) == EVerdict::OnTime); // it was shown in time: not late, whatever it cost
    CHECK(verdict(at(95, 110), 12 * MS) == EVerdict::NotDemanded); // idle, then one heavy frame
    CHECK(verdict(at(1, 20), std::nullopt) == EVerdict::Unsampled);
    auto p     = at(1, 20);
    p.adaptive = true;
    CHECK(verdict(p, 12 * MS) == EVerdict::Adaptive);
    p            = at(1, 20);
    p.previousNs = 0;
    CHECK(verdict(p, 12 * MS) == EVerdict::NoClock);
    p         = at(1, 20);
    p.shownNs = 0;
    CHECK(verdict(p, 12 * MS) == EVerdict::NoClock);
    p       = at(1, 20);
    p.frame = 0; // direct scanout
    CHECK(verdict(p, std::nullopt) == EVerdict::Unsampled);

    { // no fixed deadline spans adaptive sync
        CJoin j;
        j.committed();
        j.presented(0, true, T0, T0, HZ, true);
        CHECK(has(report(j, {}, T0), "\"adaptive_sync\":1,"));
        checkRestart(j);
    }
    for (const double OLD_HZ : {60.0, 0.0}) { // a different or unknown refresh rate
        CJoin j;
        j.committed();
        j.presented(0, true, T0, T0, OLD_HZ, false);
        checkRestart(j);
    }
    for (const int64_t STAMP : {T0, T0 - MS}) { // a bad timestamp cannot seed the next interval
        CJoin j;
        j.committed();
        j.presented(0, true, T0, T0, HZ, false);
        j.committed();
        j.presented(0, true, STAMP, T0 + MS, HZ, false);
        checkRestart(j);
    }
    { // a measurement reset starts a fresh interval
        CJoin j;
        j.committed();
        j.presented(0, true, T0, T0, HZ, false);
        j.resetStats();
        checkRestart(j);
    }
    { // synchronous commits carry ID 0
        CJoin j;
        j.committed(); // a commit without a render
        j.presented(0, true, T0, T0, 100, false);
        j.rendered(7, T0 + 1 * MS);
        j.committed();
        j.presented(0, true, T0 + 20 * MS, T0 + 20 * MS, 100, false);
        const auto R = report(j, {{7, 12 * MS}}, T0 + 25 * MS);
        CHECK(has(R, "\"frames\":2,"));
        CHECK(has(R, "\"gpu_late\":1,"));
        CHECK(has(R, "\"no_clock\":1,"));
        CHECK(has(R, "\"last\":{\"frame\":7,\"verdict\":\"gpu_late\",\"gpu_ms\":12.000,\"begin_to_present_ms\":19.000,\"age_ms\":5.0}"));
        CHECK(has(R, "\"unmatched\":0,"));
    }
    for (const bool ANNOUNCED : {false, true}) { // asynchronous, with and without the commit event before the ID
        CJoin j;
        j.rendered(1, T0 - 9 * MS);
        if (ANNOUNCED)
            j.committed();
        j.result(41, true);
        j.committed(); // announced after the ID: the same commit
        j.presented(41, true, T0, T0, 100, false);
        j.rendered(2, T0 + 1 * MS);
        if (ANNOUNCED)
            j.committed();
        j.result(42, true);
        j.presented(42, true, T0 + 10 * MS, T0 + 10 * MS, 100, false);
        const auto R = report(j, {{1, 3 * MS}, {2, 4 * MS}}, T0 + 11 * MS);
        CHECK(has(R, "\"on_time\":1,"));
        CHECK(has(R, "\"no_clock\":1,"));
        CHECK(has(R, "\"frame\":2,"));
        CHECK(has(R, "\"ambiguous\":0,\"unmatched\":0,"));
    }
    { // another commit's presentation never takes this frame
        CJoin j;
        j.rendered(1, T0);
        j.result(5, true);
        j.presented(4, true, T0 + 5 * MS, T0 + 5 * MS, 100, false);
        CHECK(has(report(j, {{1, MS}}, T0 + 6 * MS), "\"unmatched\":1,\"last\":null"));
        j.presented(5, true, T0 + 15 * MS, T0 + 15 * MS, 100, false);
        CHECK(has(report(j, {{1, MS}}, T0 + 16 * MS), "\"last\":{\"frame\":1,"));
    }
    { // two synchronous commits wait: neither frame is guessed, and the next one joins again
        CJoin j;
        j.rendered(1, T0);
        j.committed();
        j.rendered(2, T0 + MS);
        j.committed();
        j.presented(0, true, T0 + 10 * MS, T0 + 10 * MS, 100, false);
        CHECK(has(report(j, {{1, MS}, {2, MS}}, T0 + 11 * MS), "\"ambiguous\":1,\"unmatched\":0,\"last\":null"));
        j.rendered(3, T0 + 11 * MS);
        j.committed();
        j.presented(0, true, T0 + 20 * MS, T0 + 20 * MS, 100, false);
        CHECK(has(report(j, {{3, MS}}, T0 + 21 * MS), "\"last\":{\"frame\":3,\"verdict\":\"on_time\""));
    }
    { // a failed commit and a discarded presentation leave no interval to measure from
        CJoin j;
        j.rendered(1, T0);
        j.result(1, false);
        j.presented(9, true, T0, T0, 100, false);
        j.rendered(2, T0 + MS);
        j.result(2, true);
        j.presented(2, false, 0, T0 + 10 * MS, 100, false);
        j.rendered(3, T0 + 11 * MS);
        j.result(3, true);
        j.presented(3, true, T0 + 40 * MS, T0 + 40 * MS, 100, false);
        const auto R = report(j, {{3, 20 * MS}}, T0 + 41 * MS);
        CHECK(has(R, "\"gpu_late\":0,"));
        CHECK(has(R, "\"discarded\":1,\"failed\":1,"));
    }
    { // a frame whose queries are still in flight is not called unsampled; old frames leave the window
        CJoin j;
        for (uint64_t f = 1; f <= 3; ++f) {
            const auto N = static_cast<int64_t>(f) * 10 * MS;
            j.rendered(f, T0 + N - 9 * MS);
            j.committed();
            j.presented(0, true, T0 + N, T0 + N, 100, false);
        }
        const auto R = report(j, {{2, MS}}, T0 + 31 * MS);
        CHECK(has(R, "\"frames\":2,"));
        CHECK(has(R, "\"on_time\":1,"));
        CHECK(has(report(j, {{2, MS}}, T0 + 3000 * MS), "\"frames\":0,"));
        for (int i = 0; i < 1000; ++i)
            j.presented(0, true, T0 + (40 + i) * MS, T0 + 1040 * MS, 100, false);
        CHECK(has(report(j, {{2, MS}}, T0 + 1040 * MS), "\"frames\":256,"));
        j.resetStats();
        CHECK(has(report(j, {}, T0 + 1040 * MS), "\"frames\":0,"));
    }
    std::printf("%s timeline_test (%d failures)\n", fails ? "FAIL" : "PASS", fails);
    return fails != 0;
}
