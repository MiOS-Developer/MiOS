// AI-hint: Joins one output's rendered frames to their presentations (mios-pacing; no compositor SDK here, host-tested). A
// frame is followed by identity, never by nearness in time: the timer's frame serial at the end of the render, the
// backend's commit ID (0 for a synchronous commit), then the presentation that carries the same ID. Two synchronous
// commits waiting at once cannot be told apart, so both are dropped and counted.
// A late frame is charged to the GPU only when its own GPU work is longer than the refresh interval, on a fixed-refresh
// output with a hardware presentation clock, and the frame was started in time. Everything else has its own verdict:
// an idle or capped output, adaptive sync, a frame without a GPU sample and a frame late for another reason.
// AI-related: usr/share/mios/hyprland/plugins/mios-pacing/gpu_timer.hpp, usr/share/mios/hyprland/plugins/mios-pacing/main.cpp,
// AI-related: usr/share/mios/hyprland/plugins/mios-pacing/tests/timeline_test.cpp, usr/share/doc/mios/framerate.md
#pragma once

#include <algorithm>
#include <array>
#include <cmath>
#include <cstddef>
#include <cstdint>
#include <deque>
#include <format>
#include <optional>
#include <string>
#include <string_view>

namespace MiosTimeline {
    enum class EVerdict : uint8_t {
        OnTime = 0,
        GpuLate, // presented late, and its GPU work alone exceeds the interval
        OtherLate, // presented late with GPU time to spare: CPU, scheduling or the display link
        NotDemanded, // started a full interval after the last presentation: idle, capped or a slow client
        Adaptive, // adaptive sync: there is no fixed interval to miss
        NoClock, // no hardware presentation time, or no earlier presentation to measure from
        Unsampled, // presented, but without an accepted GPU sample (or the compositor drew nothing: direct scanout)
        COUNT
    };
    inline constexpr std::size_t                                VERDICTS = static_cast<std::size_t>(EVerdict::COUNT);
    inline constexpr std::array<std::string_view, VERDICTS> NAMES{"on_time", "gpu_late", "other_late", "not_demanded", "adaptive_sync", "no_clock", "unsampled"};

    struct SPresented {
        uint64_t frame     = 0; // the timer's serial, 0 = nothing was rendered and timed for it
        int64_t  beganNs   = 0;
        int64_t  shownNs   = 0; // 0 = no hardware timestamp
        int64_t  previousNs = 0; // the presentation before it, 0 = unknown
        int64_t  seenNs    = 0; // CPU clock when the event arrived
        double   intervalNs = 0; // of one refresh, 0 = unknown
        bool     adaptive  = false;
    };

    inline EVerdict verdict(const SPresented& p, std::optional<uint64_t> gpuNs) {
        if (p.adaptive)
            return EVerdict::Adaptive;
        if (!p.shownNs || !p.previousNs || p.intervalNs <= 0)
            return EVerdict::NoClock;
        if (!p.frame || !gpuNs)
            return EVerdict::Unsampled;
        if (static_cast<double>(p.shownNs - p.previousNs) <= p.intervalNs * 1.5)
            return EVerdict::OnTime;
        if (static_cast<double>(p.beganNs - p.previousNs) >= p.intervalNs)
            return EVerdict::NotDemanded;
        return static_cast<double>(*gpuNs) > p.intervalNs ? EVerdict::GpuLate : EVerdict::OtherLate;
    }

    class CJoin {
      public:
        static constexpr std::size_t HISTORY  = 256;
        static constexpr std::size_t INFLIGHT = 4;
        static constexpr int64_t     WINDOW   = 2'000'000'000;

        struct SCounters {
            uint64_t discarded = 0, failed = 0, ambiguous = 0, unmatched = 0;
        } counters;

        // The render of `frame` ended; the next commit carries it.
        void rendered(uint64_t frame, int64_t beganNs) {
            m_rendered = SFrame{.frame = frame, .beganNs = beganNs};
        }

        // The output committed. With an asynchronous commit its ID follows in result().
        void committed() {
            if (!m_rendered && std::ranges::any_of(m_inflight, [](const auto& f) { return f.id != 0; }))
                return; // the same asynchronous commit, announced again
            push(take());
        }

        // The backend answered an asynchronous commit.
        void result(uint64_t id, bool submitted) {
            if (!id)
                return;
            auto frame = m_rendered ? take() : SFrame{};
            if (!frame.frame && !m_inflight.empty() && m_inflight.back().id == 0) {
                frame = m_inflight.back();
                m_inflight.pop_back();
            }
            if (!submitted) {
                ++counters.failed;
                return;
            }
            frame.id = id;
            push(frame);
        }

        // `shownNs`: the hardware presentation time, 0 without one.
        void presented(uint64_t id, bool shown, int64_t shownNs, int64_t seenNs, double refreshHz, bool adaptive) {
            const auto N = std::ranges::count_if(m_inflight, [id](const auto& f) { return f.id == id; });
            SFrame     frame;
            if (N == 1)
                frame = *std::ranges::find_if(m_inflight, [id](const auto& f) { return f.id == id; });
            else if (N > 1)
                ++counters.ambiguous;
            else
                ++counters.unmatched;
            std::erase_if(m_inflight, [id](const auto& f) { return f.id == id; });
            if (!shown) {
                ++counters.discarded;
                m_previousNs = 0;
                return;
            }
            // Only consecutive hardware timestamps at the same fixed refresh share a deadline.
            // A repeated or regressed timestamp cannot seed the next interval either.
            const auto   BASELINE = refreshHz == m_previousHz ? m_previousNs : 0;
            const double INTERVAL = refreshHz > 0 ? 1e9 / refreshHz : 0;
            const bool   VALID    = !adaptive && shownNs > BASELINE && INTERVAL > 0 && std::isfinite(INTERVAL);
            m_previousNs          = VALID ? shownNs : 0;
            m_previousHz          = refreshHz;
            m_history.push_back({.frame      = frame.frame,
                                 .beganNs    = frame.beganNs,
                                 .shownNs    = shownNs,
                                 .previousNs = VALID ? BASELINE : 0,
                                 .seenNs     = seenNs,
                                 .intervalNs = INTERVAL,
                                 .adaptive   = adaptive});
            if (m_history.size() > HISTORY)
                m_history.pop_front();
        }

        void resetStats() {
            counters     = {};
            m_previousNs = 0;
            m_history.clear();
        }

        // `gpuNs(frame)`: the frame's GPU time once it was accepted. A frame whose queries may still be in flight (newer
        // than the newest accepted one, `newest`) is left out instead of being called unsampled.
        template <class TGpu>
        std::string json(int64_t nowNs, uint64_t newest, TGpu&& gpuNs) const {
            std::array<uint64_t, VERDICTS> counts{};
            std::size_t                    frames = 0;
            std::string                    last   = "null";
            for (const auto& p : m_history) {
                if (nowNs - p.seenNs > WINDOW || p.frame > newest)
                    continue;
                const std::optional<uint64_t> GPU = p.frame ? gpuNs(p.frame) : std::nullopt;
                const auto                    V   = verdict(p, GPU);
                ++counts[static_cast<std::size_t>(V)];
                ++frames;
                if (GPU)
                    last = std::format("{{\"frame\":{},\"verdict\":\"{}\",\"gpu_ms\":{:.3f},\"begin_to_present_ms\":{},\"age_ms\":{:.1f}}}", p.frame, NAMES[static_cast<std::size_t>(V)],
                                       static_cast<double>(*GPU) / 1e6, p.shownNs > p.beganNs ? std::format("{:.3f}", static_cast<double>(p.shownNs - p.beganNs) / 1e6) : "null",
                                       static_cast<double>(nowNs - p.seenNs) / 1e6);
            }
            std::string out = std::format("{{\"frames\":{}", frames);
            for (std::size_t i = 0; i < VERDICTS; ++i)
                out += std::format(",\"{}\":{}", NAMES[i], counts[i]);
            return out + std::format(",\"discarded\":{},\"failed\":{},\"ambiguous\":{},\"unmatched\":{},\"last\":{}}}", counters.discarded, counters.failed, counters.ambiguous,
                                     counters.unmatched, last);
        }

      private:
        struct SFrame {
            uint64_t id = 0, frame = 0;
            int64_t  beganNs = 0;
        };

        SFrame take() {
            const auto F = m_rendered.value_or(SFrame{});
            m_rendered.reset();
            return F;
        }

        void push(const SFrame& f) {
            m_inflight.push_back(f);
            if (m_inflight.size() > INFLIGHT)
                m_inflight.pop_front();
        }

        std::optional<SFrame>  m_rendered;
        std::deque<SFrame>     m_inflight; // oldest first
        std::deque<SPresented> m_history;
        int64_t                m_previousNs = 0;
        double                 m_previousHz = 0;
    };
}
