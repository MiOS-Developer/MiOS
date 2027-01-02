// AI-hint: GPU pass timing for the compositor (mios-pacing; no compositor SDK or GL header here, host-tested). One
// timestamp query is written at every pass change, so each interval belongs to exactly one pass and nested passes
// (the 3D room inside the compositor pass, glass inside the room) never overlap. Elapsed queries cannot nest, and the
// driver's disjoint flag clears when it is read: that is why one plugin owns the timer and Hypr3D calls into it.
// Each output has a ring of six frames for its render and six for its capture copies. Results are read on later
// frames only when the driver says they are ready; with no free slot the frame goes untimed (never a wait).
// Timestamps are taken as the GPU finishes earlier work, so a pass that overlaps its neighbour on the GPU is charged
// from the previous pass's end.
// AI-related: usr/share/mios/hyprland/plugins/mios-pacing/gpu_timer_gl.hpp, usr/share/mios/hyprland/plugins/mios-pacing/main.cpp,
// AI-related: usr/share/mios/hyprland/plugins/mios-pacing/tests/gpu_timer_test.cpp, usr/share/mios/hyprland/patches/hypr3d-mios-glass-snapshot-scope.patch
#pragma once

#include <algorithm>
#include <array>
#include <cstddef>
#include <cstdint>
#include <deque>
#include <format>
#include <map>
#include <numeric>
#include <optional>
#include <string>
#include <string_view>
#include <utility>
#include <vector>

namespace MiosGpu {
    enum class EPass : uint8_t {
        Idle = 0, // between passes: never reported
        Compose, // the compositor's own pass elements
        Convert, // end of frame: colour conversion, screen shader and the write into the output buffer
        MirrorCopy, // the extra copy a mirror or a screen share of the output needs
        Export, // rendering a capture into a client's buffer
        RoomCapture, // Hypr3D window snapshots
        DomeCapture, // Hypr3D wallpaper capture for the dome
        RoomScene,
        RoomResolve, // MSAA resolve of the scene buffer
        GlassCopy, // backdrop and reflection copies kept for later frames
        GlassBlur,
        GlassRefract,
        RoomComposite, // supersampled scene down to the output, crosshair and pointer
        COUNT
    };
    inline constexpr std::size_t PASSES = static_cast<std::size_t>(EPass::COUNT);
    inline constexpr std::array<std::string_view, PASSES> NAMES{"idle",       "compose",      "convert",    "mirror_copy",   "export",        "room_capture", "dome_capture",
                                                                "room_scene", "room_resolve", "glass_copy", "glass_blur", "glass_refract", "room_composite"};

    // The pass a caller names, Idle for an unknown name (nothing is then timed).
    inline EPass passOf(std::string_view name) {
        for (std::size_t i = 1; i < PASSES; ++i)
            if (NAMES[i] == name)
                return static_cast<EPass>(i);
        return EPass::Idle;
    }

    // A capture renders through the compositor's pass and end of frame: their time is the capture's.
    inline bool absorbs(EPass p) {
        return p == EPass::Export || p == EPass::RoomCapture || p == EPass::DomeCapture;
    }

    // One whole word of a space-separated extension list.
    inline bool hasExtension(std::string_view list, std::string_view name) {
        for (std::size_t at = 0; !name.empty() && (at = list.find(name, at)) != std::string_view::npos; at += name.size())
            if ((at == 0 || list[at - 1] == ' ') && (at + name.size() == list.size() || list[at + name.size()] == ' '))
                return true;
        return false;
    }

    // A narrower counter wraps within seconds.
    inline constexpr int MIN_COUNTER_BITS = 36;

    // What the driver offers; "" = usable, else why not.
    struct SProbe {
        bool context = false, extension = false, functions = false;
        int  bits    = 0;
    };
    inline std::string_view unsupportedReason(const SProbe& p) {
        if (!p.context)
            return "no-context";
        if (!p.extension)
            return "no-extension";
        if (!p.functions)
            return "missing-functions";
        if (p.bits < MIN_COUNTER_BITS)
            return p.bits <= 0 ? "no-timestamp-counter" : "narrow-counter";
        return "";
    }

    // The driver calls. Every one but context(), probe() and nowNs() is made only after a probe with no reason.
    class IBackend {
      public:
        virtual ~IBackend()                                           = default;
        virtual std::uintptr_t context()                              = 0; // the current context, 0 = none
        virtual SProbe         probe()                                = 0;
        virtual void           create(std::size_t n, uint32_t* out)   = 0;
        virtual void           destroy(std::size_t n, const uint32_t*) = 0;
        virtual void           stamp(uint32_t query)                  = 0;
        virtual bool           ready(uint32_t query)                  = 0;
        virtual uint64_t       result(uint32_t query)                 = 0; // only after ready()
        virtual bool           disjoint()                             = 0; // reads and clears the driver's flag
        virtual int64_t        nowNs()                                = 0;
    };

    enum class EKind : uint8_t { Render, Export };

    struct SRecord {
        uint64_t                     frame = 0;
        int64_t                      atNs  = 0; // CPU clock, when the frame was recorded
        std::array<uint64_t, PASSES> gpuNs{}, cpuNs{};
        std::array<uint32_t, PASSES> runs{};
    };

    class CTimer {
      public:
        static constexpr std::size_t SLOTS     = 6;
        static constexpr std::size_t MAX_MARKS = 512;
        static constexpr std::size_t HISTORY   = 256;
        static constexpr uint64_t    MAX_SPAN  = 1'000'000'000; // one frame of GPU work; longer is not a frame time
        static constexpr int64_t     STALE     = 2'000'000'000;
        static constexpr uint64_t    POLL_BUDGET = 50'000; // CPU ns per frame

        struct SCounters {
            uint64_t accepted = 0, full = 0, overflow = 0, unbalanced = 0, invalid = 0, disjoint = 0, contextLost = 0;
        } counters;

        explicit CTimer(IBackend& gl) : m_gl(gl) {}

        // Probe the current context; again after the context changed. True when frames can be timed.
        bool prepare() {
            const auto CTX = m_gl.context();
            if (!CTX) {
                if (!m_context)
                    m_reason = "no-context";
                return false;
            }
            if (CTX != m_context) {
                forget(); // the old names belong to a context that is gone: nothing to delete
                if (m_context)
                    ++counters.contextLost;
                m_context = CTX;
                const auto PROBE = m_gl.probe();
                m_bits           = PROBE.bits;
                m_reason         = unsupportedReason(PROBE);
            }
            return m_reason.empty();
        }

        // Start timing `output`; a frame left open (the compositor gave up on it) is dropped.
        void begin(const std::string& output, EKind kind) {
            abandon();
            if (!prepare())
                return;
            m_ring        = &m_rings[{output, kind}];
            m_ring->frame = ++m_frames;
            m_open        = {.output = output, .kind = kind, .frame = m_frames, .beganNs = m_gl.nowNs()};
        }

        // The frame being timed, null when there is none (never begun, or given up for want of a free slot).
        struct SOpen {
            std::string output;
            EKind       kind    = EKind::Render;
            uint64_t    frame   = 0; // never reused, also across outputs and contexts
            int64_t     beganNs = 0;
        };
        const SOpen* open() const {
            return m_ring ? &m_open : nullptr;
        }

        // All GPU time of an accepted frame, while it is in the history.
        std::optional<uint64_t> gpuNs(const std::string& output, EKind kind, uint64_t frame) const {
            if (const auto* H = history(output, kind))
                if (const auto IT = std::ranges::find(*H, frame, &SRecord::frame); IT != H->end())
                    return std::accumulate(IT->gpuNs.begin() + 1, IT->gpuNs.end(), uint64_t{0});
            return std::nullopt;
        }

        // Returns a token for leave(); 0 = not timed.
        uint32_t enter(EPass pass) {
            if (!m_ring || pass == EPass::Idle || pass >= EPass::COUNT)
                return 0;
            if (!m_stack.empty() && absorbs(m_stack.back())) {
                m_stack.push_back(m_stack.back());
                return static_cast<uint32_t>(m_stack.size());
            }
            m_stack.push_back(pass);
            if (!m_slot && !acquire()) {
                abandon();
                return 0;
            }
            ++m_slot->runs[static_cast<std::size_t>(pass)];
            const auto TOKEN = static_cast<uint32_t>(m_stack.size());
            return mark(pass) ? TOKEN : 0;
        }

        // Ends the pass `token` names and any pass still open inside it.
        void leave(uint32_t token) {
            if (!token || !m_slot || token > m_stack.size())
                return;
            m_stack.resize(token - 1);
            mark(m_stack.empty() ? EPass::Idle : m_stack.back());
        }

        void finish() {
            if (m_slot && !m_stack.empty())
                ++counters.unbalanced;
            else if (m_slot) {
                m_slot->state = EState::Pending;
                m_ring->order.push_back(static_cast<std::size_t>(m_slot - m_ring->slots.data()));
                m_slot = nullptr;
            }
            abandon();
        }

        // Read what is ready, without waiting. Needs the context current. Its own CPU time is measured.
        void poll() {
            const auto START = m_gl.nowNs();
            collect();
            const auto SPENT = static_cast<uint64_t>(std::max<int64_t>(0, m_gl.nowNs() - START));
            m_pollNs += SPENT;
            m_pollMax = std::max(m_pollMax, SPENT);
            ++m_polls;
        }

        // The mean CPU time of one poll (one per frame) exceeds what measuring may cost.
        bool pollTooSlow() const {
            return m_polls && m_pollNs / m_polls > POLL_BUDGET;
        }

      private:
        void collect() {
            if (!m_context || m_gl.context() != m_context || !m_reason.empty())
                return;
            std::vector<std::pair<SRing*, std::size_t>> ready;
            bool                                        pending = m_slot != nullptr;
            for (auto& [key, ring] : m_rings) {
                pending = pending || !ring.order.empty();
                // Queries complete in order: once the last stamp is ready, the frame's earlier ones are too.
                for (const auto I : ring.order) {
                    auto& s = ring.slots[I];
                    if (!m_gl.ready(s.queries[s.marks.size() - 1]))
                        break;
                    s.times.resize(s.marks.size());
                    for (std::size_t k = 0; k < s.marks.size(); ++k)
                        s.times[k] = m_gl.result(s.queries[k]);
                    ready.emplace_back(&ring, I);
                }
            }
            if (!pending)
                return;
            // Asked after the reads, so an event between a stamp and its read is seen.
            if (m_gl.disjoint()) {
                ++counters.disjoint;
                discardAll();
                return;
            }
            for (const auto& [ring, I] : ready) {
                auto& s = ring->slots[I];
                if (!monotonic(s.times) || s.times.back() - s.times.front() > MAX_SPAN) {
                    ++counters.invalid;
                } else if (s.times.front() < ring->lastEnd) { // the counter restarted: later frames cannot be ordered
                    ++counters.invalid;
                    discardAll();
                    return;
                } else {
                    ring->lastEnd = s.times.back();
                    accept(*ring, s);
                }
                s.state = EState::Free;
                ring->order.pop_front();
            }
        }

      public:
        // Delete the queries (context current) and forget everything.
        void release() {
            if (m_context && m_gl.context() == m_context)
                for (auto& [key, ring] : m_rings)
                    for (auto& s : ring.slots)
                        if (!s.queries.empty())
                            m_gl.destroy(s.queries.size(), s.queries.data());
            forget();
            m_context = 0;
        }

        void resetStats() {
            counters = {};
            m_pollNs = m_pollMax = m_polls = 0;
            for (auto& [key, ring] : m_rings)
                ring.history.clear();
        }

        std::string_view reason() const {
            return m_reason;
        }

        const std::deque<SRecord>* history(const std::string& output, EKind kind) const {
            const auto IT = m_rings.find({output, kind});
            return IT == m_rings.end() ? nullptr : &IT->second.history;
        }

        std::string summaryJson(bool enabled) const {
            return std::format("{{\"enabled\":{},\"supported\":{},\"reason\":\"{}\",\"counter_bits\":{},\"accepted\":{},\"dropped_ring_full\":{},"
                               "\"dropped_too_many_passes\":{},\"rejected_unbalanced\":{},\"rejected_interval\":{},\"disjoint_events\":{},\"context_changes\":{},"
                               "\"poll_cpu_mean_ms\":{:.4f},\"poll_cpu_max_ms\":{:.4f},\"poll_over_budget\":{}}}",
                               enabled, m_reason.empty(), m_reason, m_bits, counters.accepted, counters.full, counters.overflow, counters.unbalanced, counters.invalid,
                               counters.disjoint, counters.contextLost, m_polls ? static_cast<double>(m_pollNs) / static_cast<double>(m_polls) / 1e6 : 0.0,
                               static_cast<double>(m_pollMax) / 1e6, pollTooSlow());
        }

        // Nearest-rank percentile of a sorted, non-empty list, in ms.
        static double percentileMs(const std::vector<uint64_t>& sorted, std::size_t percent) {
            return static_cast<double>(sorted[(sorted.size() * percent + 99) / 100 - 1]) / 1e6;
        }

        // One output's passes over its recent frames, and the whole frame as "total". A pass that did not run has runs 0 and no time.
        std::string outputJson(const std::string& output, EKind kind) const {
            const auto* H   = history(output, kind);
            const auto  NOW = m_gl.nowNs();
            if (!H || H->empty() || NOW - H->back().atNs > STALE)
                return "null";
            std::vector<const SRecord*> fresh;
            for (const auto& r : *H)
                if (NOW - r.atNs <= STALE)
                    fresh.push_back(&r);
            std::vector<uint64_t> totals;
            for (const auto* r : fresh)
                totals.push_back(std::accumulate(r->gpuNs.begin() + 1, r->gpuNs.end(), uint64_t{0}));
            std::ranges::sort(totals);
            const double N   = static_cast<double>(fresh.size());
            std::string  out = std::format("{{\"frame\":{},\"age_ms\":{:.1f},\"frames\":{},\"total\":{{\"p50_ms\":{:.3f},\"p95_ms\":{:.3f},\"p99_ms\":{:.3f}}},\"passes\":{{",
                                           fresh.back()->frame, static_cast<double>(NOW - fresh.back()->atNs) / 1e6, fresh.size(), percentileMs(totals, 50),
                                           percentileMs(totals, 95), percentileMs(totals, 99));
            bool         first = true;
            for (std::size_t p = 1; p < PASSES; ++p) {
                uint64_t              gpu = 0, cpu = 0, runs = 0;
                std::vector<uint64_t> sorted;
                for (const auto* r : fresh) {
                    gpu += r->gpuNs[p];
                    cpu += r->cpuNs[p];
                    runs += r->runs[p];
                    sorted.push_back(r->gpuNs[p]);
                }
                std::ranges::sort(sorted);
                out += std::format("{}\"{}\":{{\"runs\":{},\"last_runs\":{},\"last_ms\":{:.3f},\"mean_ms\":{:.3f},\"p50_ms\":{:.3f},\"p95_ms\":{:.3f},\"p99_ms\":{:.3f},\"cpu_mean_ms\":{:.3f}}}", first ? "" : ",", NAMES[p],
                                   runs, fresh.back()->runs[p], static_cast<double>(fresh.back()->gpuNs[p]) / 1e6, static_cast<double>(gpu) / N / 1e6, percentileMs(sorted, 50), percentileMs(sorted, 95),
                                   percentileMs(sorted, 99),
                                   static_cast<double>(cpu) / N / 1e6);
                first = false;
            }
            return out + "}}";
        }

      private:
        enum class EState : uint8_t { Free, Open, Pending };
        struct SMark {
            EPass   pass = EPass::Idle; // the pass that runs from this stamp to the next
            int64_t cpuNs = 0;
        };
        struct SSlot {
            EState                       state = EState::Free;
            uint64_t                     frame = 0;
            std::vector<uint32_t>        queries; // grown as passes need them, reused with the slot
            std::vector<SMark>           marks;
            std::vector<uint64_t>        times;
            std::array<uint32_t, PASSES> runs{};
        };
        struct SRing {
            std::array<SSlot, SLOTS> slots;
            std::deque<std::size_t>  order; // pending slots, oldest first
            std::deque<SRecord>      history;
            uint64_t                 frame = 0, lastEnd = 0;
        };

        static bool monotonic(const std::vector<uint64_t>& t) {
            return t.size() >= 2 && t.front() != 0 && std::ranges::is_sorted(t);
        }

        bool acquire() {
            for (auto& s : m_ring->slots) {
                if (s.state != EState::Free)
                    continue;
                s.state = EState::Open;
                s.frame = m_ring->frame;
                s.marks.clear();
                s.runs.fill(0);
                m_slot = &s;
                return true;
            }
            ++counters.full;
            return false;
        }

        bool mark(EPass pass) {
            if (!m_slot->marks.empty() && m_slot->marks.back().pass == pass)
                return true;
            if (m_gl.context() != m_context) {
                ++counters.contextLost;
                abandon();
                return false;
            }
            const auto N = m_slot->marks.size();
            if (N >= MAX_MARKS) {
                ++counters.overflow;
                abandon();
                return false;
            }
            if (N == m_slot->queries.size()) {
                const auto GROW = std::min(std::max<std::size_t>(16, N), MAX_MARKS - N);
                m_slot->queries.resize(N + GROW);
                m_gl.create(GROW, m_slot->queries.data() + N);
            }
            m_gl.stamp(m_slot->queries[N]);
            m_slot->marks.push_back({pass, m_gl.nowNs()});
            return true;
        }

        void accept(SRing& ring, const SSlot& s) {
            SRecord r{.frame = s.frame, .atNs = s.marks.back().cpuNs, .runs = s.runs};
            for (std::size_t k = 0; k + 1 < s.marks.size(); ++k) {
                const auto P = static_cast<std::size_t>(s.marks[k].pass);
                r.gpuNs[P] += s.times[k + 1] - s.times[k];
                r.cpuNs[P] += static_cast<uint64_t>(std::max<int64_t>(0, s.marks[k + 1].cpuNs - s.marks[k].cpuNs));
            }
            ring.history.push_back(r);
            if (ring.history.size() > HISTORY)
                ring.history.pop_front();
            ++counters.accepted;
        }

        // Stop timing the open frame, if any.
        void abandon() {
            if (m_slot)
                m_slot->state = EState::Free;
            m_slot = nullptr;
            m_ring = nullptr;
            m_stack.clear();
        }

        // No pending sample can be trusted; what was accepted before stands.
        void discardAll() {
            abandon();
            for (auto& [key, ring] : m_rings) {
                for (auto& s : ring.slots)
                    s.state = EState::Free;
                ring.order.clear();
                ring.lastEnd = 0;
            }
        }

        void forget() {
            abandon();
            m_rings.clear();
        }

        IBackend&                                       m_gl;
        std::uintptr_t                                  m_context = 0;
        std::string_view                                m_reason  = "not-probed";
        int                                             m_bits    = 0;
        std::map<std::pair<std::string, EKind>, SRing>  m_rings; // node based: m_ring and m_slot stay valid
        uint64_t                                        m_frames = 0, m_pollNs = 0, m_pollMax = 0, m_polls = 0;
        SOpen                                           m_open;
        SRing*                                          m_ring = nullptr;
        SSlot*                                          m_slot = nullptr;
        std::vector<EPass>                              m_stack;
    };

    // One pass of the current scope.
    class CScope {
      public:
        CScope(CTimer& t, EPass p) : m_timer(t), m_token(t.enter(p)) {}
        ~CScope() {
            m_timer.leave(m_token);
        }
        CScope(const CScope&)            = delete;
        CScope& operator=(const CScope&) = delete;

      private:
        CTimer&  m_timer;
        uint32_t m_token;
    };
}
