// AI-hint: Host tests for the GPU pass timer (gpu_timer.hpp) on a fake driver: a driver without the extension gets no
//          call, nested passes never overlap, a full ring drops frames instead of waiting, and disjoint events, context
//          changes, counter resets and impossible intervals never reach the reported times.
// AI-related: usr/share/mios/hyprland/plugins/mios-pacing/gpu_timer.hpp, usr/share/mios/hyprland/plugins/mios-pacing/Makefile
#include "../gpu_timer.hpp"

#include <cstdio>
#include <format>
#include <numeric>
#include <unordered_map>

using namespace MiosGpu;

static int g_fail = 0;
#define CHECK(c, msg)                                                 \
    do {                                                              \
        if (!(c)) {                                                   \
            std::printf("FAIL %s:%d: %s\n", __FILE__, __LINE__, msg); \
            ++g_fail;                                                 \
        }                                                             \
    } while (0)

// Queries finish when `done` says so; the GPU clock moves only when a test says work ran.
struct SFake final : IBackend {
    std::uintptr_t                         ctx = 1;
    SProbe                                 offer{.context = true, .extension = true, .functions = true, .bits = 64};
    uint64_t                               gpu = 1000;
    int64_t                                cpu = 1000, readCost = 0;
    bool                                   done = true, event = false;
    uint32_t                               next  = 1;
    int                                    calls = 0, early = 0, created = 0, destroyed = 0;
    std::unordered_map<uint32_t, uint64_t> value;

    std::uintptr_t context() override { return ctx; }
    SProbe         probe() override { return offer; }
    void           create(std::size_t n, uint32_t* out) override {
        ++calls;
        created += static_cast<int>(n);
        for (std::size_t i = 0; i < n; ++i)
            out[i] = next++;
    }
    void destroy(std::size_t n, const uint32_t*) override {
        ++calls;
        destroyed += static_cast<int>(n);
    }
    void stamp(uint32_t q) override {
        ++calls;
        value[q] = gpu;
    }
    bool ready(uint32_t) override {
        ++calls;
        return done;
    }
    uint64_t result(uint32_t q) override {
        ++calls;
        cpu += readCost;
        early += !done; // reading an unfinished query would wait for the GPU
        return value[q];
    }
    bool disjoint() override {
        ++calls;
        return std::exchange(event, false);
    }
    int64_t nowNs() override { return cpu; }

    void work(uint64_t ns) { gpu += ns; }
};

static uint64_t ns(const SRecord& r, EPass p) {
    return r.gpuNs[static_cast<std::size_t>(p)];
}
static uint32_t runs(const SRecord& r, EPass p) {
    return r.runs[static_cast<std::size_t>(p)];
}

static void frame(CTimer& t, SFake& gl, uint64_t work, const std::string& out = "DP-1") {
    t.begin(out, EKind::Render);
    {
        CScope c{t, EPass::Compose};
        gl.work(work);
    }
    t.finish();
}

int main() {
    CHECK(hasExtension("GL_A GL_EXT_disjoint_timer_query GL_B", "GL_EXT_disjoint_timer_query"), "a listed extension is found");
    CHECK(!hasExtension("GL_EXT_disjoint_timer_query_webgl2 XGL_EXT_disjoint_timer_query", "GL_EXT_disjoint_timer_query"), "only a whole name counts");
    CHECK(passOf("glass_blur") == EPass::GlassBlur && passOf("idle") == EPass::Idle && passOf("no_such_pass") == EPass::Idle, "pass names");

    // 3886: a driver that cannot time is never called
    const std::pair<SProbe, std::string_view> REFUSED[] = {
        {{.context = true}, "no-extension"},
        {{.context = true, .extension = true}, "missing-functions"},
        {{.context = true, .extension = true, .functions = true, .bits = 0}, "no-timestamp-counter"},
        {{.context = true, .extension = true, .functions = true, .bits = 30}, "narrow-counter"},
    };
    for (const auto& [offer, reason] : REFUSED) {
        SFake gl;
        gl.offer = offer;
        CTimer t{gl};
        frame(t, gl, 10);
        t.poll();
        t.release();
        CHECK(t.reason() == reason, "the reason is reported");
        CHECK(gl.calls == 0, "no driver call without support");
        CHECK(t.outputJson("DP-1", EKind::Render) == "null", "no time is made up");
    }
    {
        SFake gl;
        gl.ctx = 0;
        CTimer t{gl};
        frame(t, gl, 10);
        CHECK(gl.calls == 0 && t.reason() == "no-context", "no current context: no call");
    }

    // nesting: every interval belongs to one pass, and the parts add up to the whole
    {
        SFake  gl;
        CTimer t{gl};
        t.begin("DP-1", EKind::Render);
        {
            CScope dome{t, EPass::DomeCapture};
            gl.work(5);
            CScope inner{t, EPass::Compose}; // the capture renders through the compositor's pass
            gl.work(7);
        }
        gl.work(1000); // between passes: nobody's
        {
            CScope c{t, EPass::Compose};
            gl.work(10);
            {
                CScope s{t, EPass::RoomScene};
                gl.work(20);
                {
                    CScope b{t, EPass::GlassBlur};
                    gl.work(40);
                }
                gl.work(3);
            }
            gl.work(1);
        }
        {
            CScope v{t, EPass::Convert};
            gl.work(2);
            {
                CScope m{t, EPass::MirrorCopy};
                gl.work(50);
            }
            gl.work(4);
        }
        t.finish();
        t.poll();
        const auto* h = t.history("DP-1", EKind::Render);
        CHECK(h && h->size() == 1, "one frame");
        if (h && h->size() == 1) {
            const auto& r = h->front();
            CHECK(ns(r, EPass::DomeCapture) == 12, "a capture keeps the compositor work it caused");
            CHECK(ns(r, EPass::Compose) == 11 && runs(r, EPass::Compose) == 1, "compose excludes the room and the capture");
            CHECK(ns(r, EPass::RoomScene) == 23, "the scene excludes its glass");
            CHECK(ns(r, EPass::GlassBlur) == 40, "blur");
            CHECK(ns(r, EPass::Convert) == 6 && ns(r, EPass::MirrorCopy) == 50, "the mirror copy is apart from the conversion");
            CHECK(ns(r, EPass::GlassCopy) == 0 && runs(r, EPass::GlassCopy) == 0, "a pass that was reused reports no work");
            uint64_t sum = 0;
            for (const auto v : r.gpuNs)
                sum += v;
            CHECK(sum == 1142, "no interval is counted twice or lost");
        }
        const auto J = t.outputJson("DP-1", EKind::Render);
        CHECK(J.find("\"frame\":1,") != std::string::npos && J.find("\"glass_copy\":{\"runs\":0,") != std::string::npos, "status JSON");
        CHECK(t.history("DP-1", EKind::Export) == nullptr, "no capture, no export cost");
    }

    // GPU time is the GPU's, whatever the submission took
    {
        SFake  gl;
        CTimer t{gl};
        t.begin("DP-1", EKind::Render);
        {
            CScope c{t, EPass::Compose};
            gl.work(900);
            gl.cpu += 30;
        }
        t.finish();
        t.poll();
        const auto& r = t.history("DP-1", EKind::Render)->front();
        CHECK(ns(r, EPass::Compose) == 900 && r.cpuNs[static_cast<std::size_t>(EPass::Compose)] == 30, "GPU and CPU time stay apart");
    }

    // 3887: six slots; a full ring drops frames and never reads an unfinished query
    {
        SFake gl;
        gl.done = false;
        CTimer t{gl};
        for (int i = 0; i < 20; ++i) {
            t.poll();
            frame(t, gl, 10);
        }
        CHECK(t.counters.full == 14 && t.counters.accepted == 0, "the seventh frame on goes untimed");
        CHECK(gl.early == 0, "an unfinished query is never read");
        frame(t, gl, 10, "HEADLESS-2");
        CHECK(t.counters.full == 14, "each output has its own ring");
        gl.done = true;
        t.poll();
        const auto* h = t.history("DP-1", EKind::Render);
        CHECK(h && h->size() == 6 && h->front().frame == 1 && h->back().frame == 6, "the six kept frames, in order");
        const int CREATED = gl.created;
        for (int i = 0; i < 300; ++i) {
            frame(t, gl, 10);
            t.poll();
        }
        CHECK(gl.created == CREATED, "slots reuse their queries");
        CHECK(h->size() == CTimer::HISTORY && h->back().frame == 321, "bounded history; frame numbers count the dropped ones and are never reused on another output");
        CHECK(t.gpuNs("DP-1", EKind::Render, 321) == t.gpuNs("DP-1", EKind::Render, 320) && t.gpuNs("DP-1", EKind::Render, 321).value_or(0) > 0, "GPU time by frame");
        CHECK(!t.gpuNs("DP-1", EKind::Render, 21) && !t.gpuNs("DP-1", EKind::Export, 321), "no time for another output's frame or another kind");
        CHECK(!t.open(), "no frame is open");
        t.begin("DP-1", EKind::Render);
        CHECK(t.open() && t.open()->frame == 322 && t.open()->output == "DP-1" && t.open()->kind == EKind::Render, "the open frame");
        t.finish();
        t.release();
        CHECK(gl.destroyed == gl.created, "every query is deleted");
    }

    // 3888: a disjoint event drops everything pending, the next frame counts again
    {
        SFake  gl;
        CTimer t{gl};
        gl.done = false;
        frame(t, gl, 10);
        frame(t, gl, 10, "DP-2");
        gl.done  = true;
        gl.event = true;
        t.poll();
        CHECK(t.counters.disjoint == 1 && t.counters.accepted == 0, "no sample survives a disjoint event");
        t.poll();
        CHECK(t.counters.accepted == 0, "nor does one come back later");
        frame(t, gl, 33);
        t.poll();
        CHECK(t.counters.accepted == 1 && ns(t.history("DP-1", EKind::Render)->back(), EPass::Compose) == 33, "timing resumes");
    }

    // a counter that restarts, inside a frame or between two
    {
        SFake  gl;
        CTimer t{gl};
        gl.gpu = 1'000'000;
        frame(t, gl, 10);
        t.poll();
        t.begin("DP-1", EKind::Render);
        {
            CScope c{t, EPass::Compose};
            gl.gpu = 5;
        }
        t.finish();
        t.poll();
        CHECK(t.counters.invalid == 1 && t.counters.accepted == 1, "a reset inside a frame is rejected");
        frame(t, gl, 10);
        t.poll();
        CHECK(t.counters.invalid == 2 && t.counters.accepted == 1, "the first frame after it cannot be ordered");
        frame(t, gl, 10);
        t.poll();
        CHECK(t.counters.accepted == 2, "then timing resumes");
        frame(t, gl, CTimer::MAX_SPAN + 1);
        t.poll();
        CHECK(t.counters.accepted == 2 && t.counters.invalid == 3, "an impossible span is rejected");
        gl.gpu = 0;
        frame(t, gl, 10);
        t.poll();
        CHECK(t.counters.accepted == 2, "a zero stamp (a lost context's answer) is rejected");
    }

    // a new context: the old queries are not ours to touch
    {
        SFake  gl;
        CTimer t{gl};
        gl.done = false;
        frame(t, gl, 10);
        gl.done = true;
        gl.ctx  = 2;
        t.poll();
        CHECK(t.counters.accepted == 0, "another context's pending frame is not read");
        frame(t, gl, 10);
        t.poll();
        CHECK(t.counters.contextLost == 1 && t.counters.accepted == 1 && gl.destroyed == 0, "fresh queries on the new context");
        t.begin("DP-1", EKind::Render);
        const auto TOKEN = t.enter(EPass::Compose);
        gl.ctx           = 3;
        t.leave(TOKEN);
        t.finish();
        gl.ctx = 2;
        t.poll();
        CHECK(t.counters.accepted == 1, "a context that changed inside a frame drops it");
    }

    // frames the compositor gave up on, unbalanced passes, too many passes
    {
        SFake  gl;
        CTimer t{gl};
        for (int i = 0; i < 50; ++i)
            t.begin("DP-1", EKind::Render);
        t.finish();
        CHECK(gl.calls == 0, "a frame with no pass writes nothing");
        t.begin("DP-1", EKind::Render);
        (void)t.enter(EPass::Compose);
        t.finish();
        t.poll();
        CHECK(t.counters.unbalanced == 1 && t.counters.accepted == 0, "a pass left open drops the frame");
        t.begin("DP-1", EKind::Render);
        const auto OUTER = t.enter(EPass::Compose);
        (void)t.enter(EPass::RoomScene);
        t.leave(OUTER); // also ends the pass inside it
        t.leave(OUTER);
        t.finish();
        t.poll();
        CHECK(t.counters.accepted == 1, "leaving the outer pass closes the inner one, once");
        t.begin("DP-1", EKind::Render);
        for (std::size_t i = 0; i < CTimer::MAX_MARKS; ++i)
            CScope{t, EPass::GlassBlur};
        t.finish();
        t.poll();
        CHECK(t.counters.overflow == 1 && t.counters.accepted == 1, "too many passes: no partial frame is reported");
        CHECK(t.enter(EPass::Compose) == 0, "outside a frame nothing is timed");
        for (int i = 0; i < 12; ++i)
            frame(t, gl, 1);
        CHECK(t.counters.full == 6, "dropped frames gave their slots back");
    }

    // old times are not shown as current
    {
        SFake  gl;
        CTimer t{gl};
        frame(t, gl, 10);
        t.poll();
        CHECK(t.outputJson("DP-1", EKind::Render) != "null", "a fresh frame is shown");
        gl.cpu += CTimer::STALE + 1;
        CHECK(t.outputJson("DP-1", EKind::Render) == "null", "a stale one is not");
    }

    // 3895: bounded summaries, and the CPU cost of reading the timers
    {
        SFake  gl;
        CTimer t{gl};
        for (uint64_t i = 1; i <= 100; ++i) {
            frame(t, gl, i * 1'000'000);
            t.poll();
        }
        const auto H = t.history("DP-1", EKind::Render);
        CHECK(H && H->size() == 100, "a hundred frames");
        std::vector<double> ms;
        for (const auto& r : *H)
            ms.push_back(static_cast<double>(std::accumulate(r.gpuNs.begin() + 1, r.gpuNs.end(), uint64_t{0})) / 1e6);
        const auto J = t.outputJson("DP-1", EKind::Render);
        CHECK(J.find(std::format("\"total\":{{\"p50_ms\":{:.3f},\"p95_ms\":{:.3f},\"p99_ms\":{:.3f}}}", ms[49], ms[94], ms[98])) != std::string::npos, "nearest-rank percentiles of the whole frame");
        CHECK(t.summaryJson(true).find("\"poll_cpu_mean_ms\":0.0000,\"poll_cpu_max_ms\":0.0000,\"poll_over_budget\":false") != std::string::npos, "free reads");
        t.resetStats();
        gl.readCost = 200'000;
        frame(t, gl, 10);
        t.poll();
        CHECK(t.pollTooSlow() && t.summaryJson(true).find("\"poll_over_budget\":true") != std::string::npos, "slow reads are flagged");
        t.resetStats();
        CHECK(!t.pollTooSlow(), "a reset starts again");
    }

    std::printf("%s gpu_timer_test (%d failures)\n", g_fail ? "FAIL" : "PASS", g_fail);
    return g_fail ? 1 : 0;
}
