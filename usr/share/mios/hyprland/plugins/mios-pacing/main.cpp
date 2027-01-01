// AI-hint: mios-pacing -- a per-output compositor frame cap for Hyprland 0.57 (MiOS original source; [desktop.framerate]).
// Hyprland has no frame limiter: every damage asks aquamarine for a frame and CMonitorFrameScheduler::onFrame renders
// and commits it. This plugin hooks onFrame (exported, non-virtual; found through findFunctionsByName) and admits a
// frame only on phase-locked deadlines 1/max_fps apart (pacing.hpp). A deferred frame is not lost: the damage stays
// in the monitor's accumulator and a per-output timer calls scheduleFrame at the deadline. Clients pace at the cap
// (their frame callbacks are sent by the render), direct-scanout fullscreen games included. On an output running
// VRR (adaptive sync) the panel refresh follows the commits, so 60/90/120 inside the VRR range are real refresh rates
// with no modeset; an output without active VRR is NOT capped by default (require_vrr; a cap there would judder at
// 1/2-vblank cadences) -- miosd framerate switches its mode instead. Excluded outputs (exclude_prefixes: the RDP/VNC
// headless outputs) keep their own pacing. Options plugin:mios_pacing:{enabled,max_fps,exclude_prefixes,slack_us,
// require_vrr}, set at login by the mios-gen projection and live by miosd (hl.config). `hyprctl mios-pacing status`
// prints per output: cap, why uncapped, VRR state, refresh, rendered fps, admitted / deferred / rescheduled counts.
// Wallpaper rate (operator 2026-10-23: "wallpaper(s) are 1/2 rate globally--except for Unlocked mode(s)"): a wallpaper
// client cannot present at W on its own -- Qt's ShaderEffectSource requests a second, identical frame after every
// layer update, so the native living wallpaper stepping at W commits at 2W (= the desktop rate). With
// wallpaper_fps = W the plugin hooks CWLSurfaceResource::frame and releases the frame callbacks of the layer
// surfaces named in wallpaper_namespaces at most W times a second (phase-locked deadlines; a held callback is never
// dropped: a timer releases it at the deadline). The wallpaper then presents at W on every output (remote ones too:
// W is process-wide), and Host.qml steps once per presented frame. 0 = no throttle.
// Window frame rate (operator 2026-10-30: the island shows "<host> FPS/<window> FPS"): the plugin follows the focused
// window -- the window that has the controls, whatever its kind (native, Flatpak, game, VM, remote, nested, PiP,
// Theatre; Hypr3D focuses the aimed/captured window) -- and counts the client commits of its surface tree (toplevel
// and subsurfaces) that attach a buffer with damage: the rate the window itself presents, independent of the output
// rate and of 2D or Hypr3D rendering. Only the focused tree is listened to (no per-commit cost anywhere else), one
// watch per surface; the watch of a destroyed surface is dropped (pacing.hpp pruneGone), so subsurface churn never
// accumulates listeners. `hyprctl mios-pacing status` reports it as "window" ({address, class, output, fps, frames,
// surfaces, watched, follows}; null with no focused window) and `hyprctl mios-pacing window` prints that object alone.
// GPU pass times (gpu_timer.hpp; plugin:mios_pacing:gpu_timers): timestamps around the compositor's pass, its end of
// frame (colour conversion), the extra copy a mirror or screen share needs and each capture copy, per output. Hypr3D
// times its own passes in the same frame through mios_gpu_pass_enter / mios_gpu_pass_leave (hypr3d-mios-glass-snapshot-scope.patch).
// `hyprctl mios-pacing status` reports them as "gpu" and, per output, "gpu": {"render", "export"}. Nothing steers on
// them yet. "timeline" joins each timed frame to its own presentation and says why a late one was late (timeline.hpp).
// A function that cannot be hooked leaves only its own pass untimed ("hooks" in the status).
// AI-related: usr/share/mios/hyprland/plugins/mios-pacing/gpu_timer.hpp, usr/share/mios/hyprland/plugins/mios-pacing/gpu_timer_gl.hpp,
// AI-related: usr/share/mios/hyprland/plugins/mios-pacing/pacing.hpp, usr/share/mios/hyprland/plugins/mios-pacing/Makefile,
// AI-related: usr/share/mios/mios.toml [desktop.framerate] [desktop.hyprland.mios-pacing], src/mios-rs/miosd/src/framerate.rs
// AI-related: usr/share/mios/quickshell/PanelWindow.qml, usr/share/mios/quickshell/Config.qml, usr/share/mios/quickshell/Nested.qml, tests/test-window-fps.py
// The protocol header first: a host SDK may carry an empty src/protocols/types/content-type-v1.hpp that shadows the
// generated one for the relative include in ContentType.hpp.
#include <hyprland/protocols/content-type-v1.hpp>
#include <hyprland/src/plugins/PluginAPI.hpp>
#include <hyprland/src/plugins/HookSystem.hpp>
#include <hyprland/src/Compositor.hpp>
#include <hyprland/src/output/Monitor.hpp>
#include <hyprland/src/output/MonitorFrameScheduler.hpp>
#include <hyprland/src/state/MonitorState.hpp>
#include <hyprland/src/managers/eventLoop/EventLoopManager.hpp>
#include <hyprland/src/managers/eventLoop/EventLoopTimer.hpp>
#include <hyprland/src/event/EventBus.hpp>
#include <hyprland/src/managers/input/InputManager.hpp>
#include <hyprland/src/pointer/cursor/CursorShapeOverrideController.hpp>
#include <hyprland/src/config/ConfigValue.hpp>
#include <hyprland/src/config/values/types/BoolValue.hpp>
#include <hyprland/src/config/values/types/IntValue.hpp>
#include <hyprland/src/config/values/types/StringValue.hpp>
#include <hyprland/src/protocols/core/Compositor.hpp>
#include <hyprland/src/desktop/state/LayerState.hpp>
#include <hyprland/src/desktop/view/LayerSurface.hpp>
#include <hyprland/src/desktop/view/WLSurface.hpp>
#include <hyprland/src/desktop/view/window/Window.hpp>
#include <hyprland/src/desktop/state/FocusState.hpp>
#include <hyprland/src/protocols/core/Subcompositor.hpp>
#include <hyprland/src/helpers/time/Time.hpp>
#include <hyprland/src/notification/NotificationOverlay.hpp>
#include <hyprland/src/render/OpenGL.hpp>
#include <hyprland/src/render/Renderer.hpp>
#include <hyprland/src/render/pass/Pass.hpp>
#include <hyprland/src/managers/screenshare/ScreenshareManager.hpp>
#include <hyprland/protocols/hyprland-toplevel-export-v1.hpp>
// CToplevelExportClient keeps the manager resource private; the capture guard needs its client and version to answer a
// refused capture with a frame object (capture_guard.hpp). Only this header is opened up.
#define private public
#include <hyprland/src/protocols/ToplevelExport.hpp>
#undef private

#include "pacing.hpp"
#include "capture_guard.hpp"
#include "gpu_timer_gl.hpp"
#include "timeline.hpp"

#include <dlfcn.h>

#include <algorithm>
#include <cstdio>
#include <cstdlib>
#include <format>
#include <mutex>
#include <string>
#include <thread>
#include <unordered_map>
#include <vector>

extern "C" {
#include <lua.h>
#include <lauxlib.h>
}

namespace {
    HANDLE         PHANDLE         = nullptr;
    CFunctionHook* g_hook          = nullptr;
    CFunctionHook* g_frameHook     = nullptr;
    CFunctionHook* g_notifHook     = nullptr;
    CFunctionHook* g_notifDrawHook = nullptr;
    CFunctionHook* g_captureHook   = nullptr;
    CFunctionHook* g_cursorMotionHook = nullptr;
    CFunctionHook* g_cursorWarpHook = nullptr;
    MiosPacing::SCursorLease g_cursor;
    SP<CEventLoopTimer> g_cursorTimer;
    bool           g_exiting       = false;
    using origOnFrame              = void (*)(void*);
    using origSurfaceFrame         = void (*)(void*, const Time::steady_tp&);
    using origAddNotification      = SP<Notification::CNotification> (*)(
        Notification::CNotificationOverlay*,
        const std::string&,
        const CHyprColor&,
        float,
        eIcons,
        float
    );
    using origNotifDraw            = void (*)(Notification::CNotificationOverlay*, Render::CRenderContext&, PHLMONITOR); // 0.57: draw(ctx, monitor)
    using origCaptureToplevel      = void (*)(CToplevelExportClient*, uint32_t, int32_t, PHLWINDOW);
    using origMouseMoved = void (*)(CInputManager*, IPointer::SMotionEvent);
    using origMouseWarp = void (*)(CInputManager*, IPointer::SMotionAbsoluteEvent);

    void cursorEffect(MiosPacing::ECursorEffect effect) {
        using namespace Pointer::Cursor;
        if (!overrideController)
            return;
        if (effect == MiosPacing::ECursorEffect::Apply)
            overrideController->setOverride(g_cursor.shape, CURSOR_OVERRIDE_UNKNOWN);
        else if (effect == MiosPacing::ECursorEffect::Clear)
            overrideController->unsetOverride(CURSOR_OVERRIDE_UNKNOWN);
    }

    void hkCursorMotion(CInputManager* manager, IPointer::SMotionEvent event) {
        const bool ours = !g_exiting && event.device &&
            (event.device->m_deviceName == g_cursor.device || event.device->m_hlName == g_cursor.device);
        // Yield before the compositor handles physical input, so its normal
        // client cursor request wins. Controller movement sets the shape after
        // normal focus processing and never consumes or changes motion.
        if (!ours)
            cursorEffect(g_cursor.motion({}, MiosPacing::Clock::now()));
        reinterpret_cast<origMouseMoved>(g_cursorMotionHook->m_original)(manager, event);
        if (ours)
            cursorEffect(g_cursor.motion(g_cursor.device, MiosPacing::Clock::now()));
    }

    void hkCursorWarp(CInputManager* manager, IPointer::SMotionAbsoluteEvent event) {
        cursorEffect(g_cursor.motion({}, MiosPacing::Clock::now()));
        reinterpret_cast<origMouseWarp>(g_cursorWarpHook->m_original)(manager, event);
    }

    // The input owner arms this only for its 2D cursor mode and refreshes the
    // lease from the same context poll which stops routing on loss of focus.
    // false is also used on 3D entry, mode-off and orderly service shutdown.
    int luaControllerCursor(lua_State* state) {
        if (lua_type(state, 1) != LUA_TBOOLEAN) {
            cursorEffect(g_cursor.disable());
            if (g_cursorTimer)
                g_cursorTimer->updateTimeout(std::nullopt);
            return luaL_error(state, "controller_cursor: enabled must be boolean");
        }
        if (!lua_toboolean(state, 1)) {
            cursorEffect(g_cursor.disable());
            if (g_cursorTimer)
                g_cursorTimer->updateTimeout(std::nullopt);
            lua_pushboolean(state, true);
            return 1;
        }
        if (g_exiting || !g_cursorMotionHook || !g_cursorWarpHook || !g_cursorTimer)
            return luaL_error(state, "controller_cursor: native pointer hooks unavailable");
        if (lua_type(state, 2) != LUA_TSTRING || lua_type(state, 3) != LUA_TSTRING || !lua_isinteger(state, 4)) {
            cursorEffect(g_cursor.disable());
            g_cursorTimer->updateTimeout(std::nullopt);
            return luaL_error(state, "controller_cursor: expected shape, device and integer lease");
        }
        size_t shapeSize = 0, deviceSize = 0;
        const char* shape = luaL_checklstring(state, 2, &shapeSize);
        const char* device = luaL_checklstring(state, 3, &deviceSize);
        const lua_Integer lease = luaL_checkinteger(state, 4);
        const auto update = g_cursor.refresh({shape, shapeSize}, {device, deviceSize},
            lease >= 1 && lease <= 10000 ? static_cast<int>(lease) : 0, MiosPacing::Clock::now());
        cursorEffect(update.effect);
        if (!update.valid) {
            g_cursorTimer->updateTimeout(std::nullopt);
            return luaL_error(state, "controller_cursor: invalid shape, device or lease (1..10000 ms)");
        }
        g_cursorTimer->updateTimeout(std::chrono::milliseconds(lease));
        lua_pushboolean(state, true);
        return 1;
    }

    struct {
        SP<Config::Values::CBoolValue>   enabled;
        SP<Config::Values::CIntValue>    maxFps;
        SP<Config::Values::CStringValue> exclude;
        SP<Config::Values::CIntValue>    slackUs;
        SP<Config::Values::CBoolValue>   requireVrr;
        SP<Config::Values::CIntValue>    wallpaperFps;
        SP<Config::Values::CStringValue> wallpaperNamespaces;
        SP<Config::Values::CBoolValue>   captureGuard;
        SP<Config::Values::CBoolValue>   gpuTimers;
    } g_cfg;

    // ---- GPU pass times (gpu_timer.hpp) -----------------------------------------------------------------------------
    MiosGpu::CGLBackend g_gpuGl;
    MiosGpu::CTimer     g_gpu{g_gpuGl};

    using origPassRender  = CRegion (*)(Render::CRenderPass*, Render::CRenderContext&, const CRegion&);
    using origGlEnd       = void (*)(Render::GL::CHyprOpenGLImpl*, Render::CRenderContext&);
    using origMirrorCopy  = bool (*)(Render::GL::CHyprOpenGLImpl*, Render::CRenderContext&, const CBox&);
    using origCopy        = bool (*)(Screenshare::CScreenshareFrame*);
    using origOutputDone  = void (*)(Screenshare::CScreenshareManager*, PHLMONITOR, bool);

    bool gpuEnabled() {
        return !g_exiting && g_cfg.gpuTimers && g_cfg.gpuTimers->value() && g_pHyprRenderer && g_pHyprRenderer->type() == Render::IHyprRenderer::RT_GL &&
            Render::GL::g_pHyprOpenGL;
    }

    // Collect finished frames and start timing one of `mon`.
    void gpuBegin(const PHLMONITOR& mon, MiosGpu::EKind kind) {
        if (!mon || !gpuEnabled()) {
            g_gpu.finish(); // switched off with a frame open: nothing may be timed into it
            return;
        }
        Render::GL::g_pHyprOpenGL->makeEGLCurrent();
        g_gpu.poll();
        g_gpu.begin(mon->m_name, kind);
    }

    CFunctionHook *g_passHook = nullptr, *g_glEndHook = nullptr, *g_mirrorHook = nullptr, *g_dmabufHook = nullptr, *g_shmHook = nullptr, *g_outputDoneHook = nullptr;

    CRegion hkPassRender(Render::CRenderPass* self, Render::CRenderContext& ctx, const CRegion& damage) {
        const MiosGpu::CScope PASS{g_gpu, MiosGpu::EPass::Compose};
        return reinterpret_cast<origPassRender>(g_passHook->m_original)(self, ctx, damage);
    }

    void hkGlEnd(Render::GL::CHyprOpenGLImpl* self, Render::CRenderContext& ctx) {
        const MiosGpu::CScope PASS{g_gpu, MiosGpu::EPass::Convert};
        reinterpret_cast<origGlEnd>(g_glEndHook->m_original)(self, ctx);
    }

    bool hkMirrorCopy(Render::GL::CHyprOpenGLImpl* self, Render::CRenderContext& ctx, const CBox& box) {
        const MiosGpu::CScope PASS{g_gpu, MiosGpu::EPass::MirrorCopy};
        return reinterpret_cast<origMirrorCopy>(g_mirrorHook->m_original)(self, ctx, box);
    }

    bool hkCopyDmabuf(Screenshare::CScreenshareFrame* self) {
        const MiosGpu::CScope PASS{g_gpu, MiosGpu::EPass::Export};
        return reinterpret_cast<origCopy>(g_dmabufHook->m_original)(self);
    }

    bool hkCopyShm(Screenshare::CScreenshareFrame* self) {
        const MiosGpu::CScope PASS{g_gpu, MiosGpu::EPass::Export};
        return reinterpret_cast<origCopy>(g_shmHook->m_original)(self);
    }

    // The pending captures of an output are copied after its commit: a frame of their own, so the cost a remote
    // viewer adds stays apart from the output's render.
    void hkOutputDone(Screenshare::CScreenshareManager* self, PHLMONITOR mon, bool copyFBPrepared) {
        gpuBegin(mon, MiosGpu::EKind::Export);
        reinterpret_cast<origOutputDone>(g_outputDoneHook->m_original)(self, mon, copyFBPrepared);
        g_gpu.finish();
    }

    // Hooked by exact mangled name (dlsym: no nm of the compositor binary per function). A name that is gone, or
    // another plugin's hook on it, leaves that pass untimed.
    struct SGpuHook {
        const char*     name;
        const char*     symbol;
        void*           target;
        CFunctionHook** hook;
    };
    const SGpuHook GPU_HOOKS[] = {
        {"compose", "_ZN6Render11CRenderPass6renderERNS_14CRenderContextERKN9Hyprutils4Math7CRegionE", reinterpret_cast<void*>(&hkPassRender), &g_passHook},
        {"convert", "_ZN6Render2GL15CHyprOpenGLImpl3endERNS_14CRenderContextE", reinterpret_cast<void*>(&hkGlEnd), &g_glEndHook},
        {"mirror_copy", "_ZN6Render2GL15CHyprOpenGLImpl19saveBufferForMirrorERNS_14CRenderContextERKN9Hyprutils4Math4CBoxE", reinterpret_cast<void*>(&hkMirrorCopy), &g_mirrorHook},
        {"export_dmabuf", "_ZN11Screenshare17CScreenshareFrame10copyDmabufEv", reinterpret_cast<void*>(&hkCopyDmabuf), &g_dmabufHook},
        {"export_shm", "_ZN11Screenshare17CScreenshareFrame7copyShmEv", reinterpret_cast<void*>(&hkCopyShm), &g_shmHook},
        {"export_output", "_ZN11Screenshare19CScreenshareManager14onOutputCommitEN9Hyprutils6Memory14CSharedPointerIN7Monitor8CMonitorEEEb", reinterpret_cast<void*>(&hkOutputDone),
         &g_outputDoneHook},
    };

    void installGpuHooks() {
        for (const auto& h : GPU_HOOKS) {
            void* const ADDRESS = dlsym(RTLD_DEFAULT, h.symbol);
            if (!ADDRESS)
                continue;
            *h.hook = HyprlandAPI::createFunctionHook(PHANDLE, ADDRESS, h.target);
            if (*h.hook && !(*h.hook)->hook()) {
                HyprlandAPI::removeFunctionHook(PHANDLE, *h.hook);
                *h.hook = nullptr;
            }
        }
    }

    std::string gpuJson() {
        const bool ON = gpuEnabled();
        // An idle output renders no later frame to read its last ones from. Never inside a render.
        if (ON && !g_pHyprRenderer->context().active()) {
            Render::GL::g_pHyprOpenGL->makeEGLCurrent();
            g_gpu.poll();
        }
        std::string out = "{\"timer\":" + g_gpu.summaryJson(ON) + ",\"hooks\":{";
        bool        first = true;
        for (const auto& h : GPU_HOOKS) {
            out += std::format("{}\"{}\":{}", first ? "" : ",", h.name, *h.hook != nullptr);
            first = false;
        }
        return out + "}}";
    }

    std::string gpuOutputJson(const std::string& output) {
        return "{\"render\":" + g_gpu.outputJson(output, MiosGpu::EKind::Render) + ",\"export\":" + g_gpu.outputJson(output, MiosGpu::EKind::Export) + "}";
    }

    // ---- toplevel-capture guard (capture_guard.hpp) -------------------------------------------------------------------
    // Refused captures by reason, for `hyprctl mios-pacing status` ("capture_guard") and the live tests.
    struct {
        uint64_t passed = 0, noWindow = 0, unmapped = 0, noOutput = 0;
    } g_guard;
    // Frame objects answered `failed`, alive until their client destroys them.
    std::vector<SP<CHyprlandToplevelExportFrameV1>> g_refused;

    void refuseCapture(CToplevelExportClient* client, uint32_t frame) {
        if (!client || !client->m_resource || !client->m_resource->resource())
            return;
        auto res = makeShared<CHyprlandToplevelExportFrameV1>(client->m_resource->client(), client->m_resource->version(), frame);
        if (!res->resource()) {
            client->m_resource->noMemory();
            return;
        }
        auto drop = [](CHyprlandToplevelExportFrameV1* f) { std::erase_if(g_refused, [f](const auto& r) { return r.get() == f; }); };
        res->setOnDestroy(drop);
        res->setDestroy(drop);
        res->setCopy([](CHyprlandToplevelExportFrameV1* f, wl_resource*, int32_t) { f->sendFailed(); });
        res->sendFailed();
        g_refused.emplace_back(std::move(res));
    }

    void hkCaptureToplevel(CToplevelExportClient* self, uint32_t frame, int32_t overlayCursor, PHLWINDOW window) {
        const MiosCaptureGuard::SWindowFacts FACTS{.exists = !!window, .mapped = window && window->mapped(), .hasMonitor = window && !!window->m_monitor.lock()};
        const auto VERDICT = MiosCaptureGuard::verdict(FACTS, !g_exiting && g_cfg.captureGuard && g_cfg.captureGuard->value());
        switch (VERDICT) {
            case MiosCaptureGuard::eVerdict::PASS:
                g_guard.passed++;
                reinterpret_cast<origCaptureToplevel>(g_captureHook->m_original)(self, frame, overlayCursor, window);
                return;
            case MiosCaptureGuard::eVerdict::FAIL_NONE: g_guard.noWindow++; break;
            case MiosCaptureGuard::eVerdict::FAIL_UNMAPPED: g_guard.unmapped++; break;
            case MiosCaptureGuard::eVerdict::FAIL_NO_OUTPUT: g_guard.noOutput++; break;
        }
        refuseCapture(self, frame);
    }

    // One wallpaper layer surface whose frame callbacks are held to wallpaper_fps.
    struct SWallpaper {
        WP<CWLSurfaceResource> surface;
        MiosPacing::SGate      gate;
        MiosPacing::SMeter     sentMeter;
        SP<CEventLoopTimer>    timer;
        uint64_t               sent = 0, held = 0, released = 0;
        std::string            ns, output;
    };
    std::unordered_map<CWLSurfaceResource*, SWallpaper> g_wallpapers;

    struct SOutput {
        PHLMONITORREF        monitor;
        MiosPacing::SGate    gate;
        MiosPacing::SMeter   rendered;
        MiosPacing::SPresentationMeter presentation;
        MiosTimeline::CJoin            timeline;
        const Aquamarine::IOutput* feedbackOutput = nullptr;
        std::vector<CHyprSignalListener> presentationListeners;
        SP<CEventLoopTimer>  timer;
        uint64_t             admitted = 0, deferred = 0, rescheduled = 0;
        int                  cap      = 0;
        std::string          reason   = "no frame yet";
    };
    std::unordered_map<std::string, SOutput> g_outputs; // by connector name

    // The focused window whose committed frames are counted (see the header).
    // One surface of the focused tree: its listeners live while the surface does (MiosPacing::pruneGone drops them).
    struct SSurfaceWatch {
        WP<CWLSurfaceResource>           surface;
        std::uintptr_t                   key = 0;
        std::vector<CHyprSignalListener> listeners;
    };
    struct SFocusedWindow {
        PHLWINDOWREF                     window;
        WP<CWLSurfaceResource>           root;
        std::vector<SSurfaceWatch>       watches;
        MiosPacing::SWindowRate          rate;
        uint64_t                         follows = 0;
    } g_focused;
    std::vector<CHyprSignalListener>         g_listeners;
    SP<IPC::Socket1::SCommand>               g_cmd;

    std::string str(const SP<Config::Values::CStringValue>& v) {
        return std::string{v->value()};
    }

    bool newScheduling() {
        static auto PNEW = CConfigValue<Config::INTEGER>("render:new_render_scheduling");
        return PNEW.good() && *PNEW != 0;
    }

    PHLMONITOR monitorOf(void* scheduler) {
        for (const auto& m : State::monitorState()->allMonitors())
            if (m && m->m_frameScheduler && static_cast<void*>(m->m_frameScheduler.get()) == scheduler)
                return m;
        return nullptr;
    }

    SOutput& outputOf(const PHLMONITOR& m) {
        auto& o = g_outputs[m->m_name];
        if (o.monitor.lock() != m) { // a new monitor under a known name (hotplug): fresh state
            if (o.timer && g_pEventLoopManager)
                g_pEventLoopManager->removeTimer(o.timer);
            o         = SOutput{};
            o.monitor = m;
        }
        const auto OUTPUT = m->m_output.get();
        if (o.feedbackOutput != OUTPUT) {
            o.presentationListeners.clear();
            o.presentation.reset();
            o.timeline       = {};
            o.feedbackOutput = OUTPUT;
            if (OUTPUT) {
                o.presentationListeners.push_back(m->m_output->events.present.listen(
                    [ref = PHLMONITORREF{m}, OUTPUT](const Aquamarine::IOutput::SPresentEvent& ev) {
                        if (g_exiting)
                            return;
                        const auto mon = ref.lock();
                        if (!mon || mon->m_output.get() != OUTPUT)
                            return;
                        const auto it = g_outputs.find(mon->m_name);
                        if (it == g_outputs.end() || it->second.feedbackOutput != OUTPUT)
                            return;
                        auto& meter    = it->second.presentation;
                        auto& timeline = it->second.timeline;
                        if (!ev.presented) {
                            timeline.presented(ev.commitID, false, 0, g_gpuGl.nowNs(), 0, false);
                            meter.clearBurst();
                            meter.reason = "discarded-presentation";
                            return;
                        }
                        std::optional<int64_t> stamp;
                        if (ev.when && ev.when->tv_sec >= 0 && ev.when->tv_sec < INT64_MAX / 1000000000 &&
                            ev.when->tv_nsec >= 0 && ev.when->tv_nsec < 1000000000)
                            stamp = static_cast<int64_t>(ev.when->tv_sec) * 1000000000 + ev.when->tv_nsec;
                        using AQ = Aquamarine::IOutput;
                        const bool vrr = mon->m_output->state && mon->m_output->state->state().adaptiveSync;
                        meter.event(MiosPacing::Clock::now(), stamp, ev.flags & AQ::AQ_OUTPUT_PRESENT_HW_CLOCK,
                                    ev.flags & AQ::AQ_OUTPUT_PRESENT_HW_COMPLETION, ev.flags & AQ::AQ_OUTPUT_PRESENT_VSYNC,
                                    vrr, mon->m_refreshRate);
                        const bool HARDWARE = (ev.flags & AQ::AQ_OUTPUT_PRESENT_HW_CLOCK) && (ev.flags & AQ::AQ_OUTPUT_PRESENT_HW_COMPLETION) &&
                            (ev.flags & AQ::AQ_OUTPUT_PRESENT_VSYNC);
                        timeline.presented(ev.commitID, true, HARDWARE ? stamp.value_or(0) : 0, g_gpuGl.nowNs(), mon->m_refreshRate, vrr);
                    }));
                // The frame a commit carries (timeline.hpp).
                const auto TIMELINE = [ref = PHLMONITORREF{m}, OUTPUT]() -> MiosTimeline::CJoin* {
                    const auto MON = g_exiting ? nullptr : ref.lock();
                    const auto IT  = MON && MON->m_output.get() == OUTPUT ? g_outputs.find(MON->m_name) : g_outputs.end();
                    return IT != g_outputs.end() && IT->second.feedbackOutput == OUTPUT ? &IT->second.timeline : nullptr;
                };
                o.presentationListeners.push_back(m->m_output->events.commit.listen([TIMELINE] {
                    if (auto* const T = TIMELINE())
                        T->committed();
                }));
                o.presentationListeners.push_back(m->m_output->events.commitResult.listen([TIMELINE](const Aquamarine::IOutput::SCommitResult& r) {
                    if (auto* const T = TIMELINE())
                        T->result(r.id, r.status == Aquamarine::IOutput::AQ_OUTPUT_COMMIT_SUBMITTED);
                }));
            }
        }
        return o;
    }

    // The render ended: its commit follows.
    void gpuRendered() {
        if (const auto* const OPEN = g_gpu.open(); OPEN && OPEN->kind == MiosGpu::EKind::Render)
            if (const auto IT = g_outputs.find(OPEN->output); IT != g_outputs.end())
                IT->second.timeline.rendered(OPEN->frame, OPEN->beganNs);
        g_gpu.finish();
    }

    std::string timelineJson(const SOutput& o, const std::string& output) {
        const auto* const H      = g_gpu.history(output, MiosGpu::EKind::Render);
        const auto        NEWEST = H && !H->empty() ? H->back().frame : 0;
        return o.timeline.json(g_gpuGl.nowNs(), NEWEST, [&](uint64_t frame) { return g_gpu.gpuNs(output, MiosGpu::EKind::Render, frame); });
    }

    bool vrrActive(const PHLMONITOR& m) {
        return m->m_output && m->m_output->state && m->m_output->state->state().adaptiveSync;
    }

    // The cap for this output now, with the reason when there is none.
    int capFor(const PHLMONITOR& m, std::string& reason) {
        const int CAP = static_cast<int>(g_cfg.maxFps->value());
        reason = std::string{MiosPacing::uncappedReason(g_cfg.enabled->value(), CAP, m->isMirror(), MiosPacing::excluded(m->m_name, str(g_cfg.exclude)),
                                                        g_cfg.requireVrr->value(), vrrActive(m), newScheduling(), m->m_refreshRate)};
        return reason.empty() ? CAP : 0;
    }

    void arm(SOutput& o, const PHLMONITOR& m, MiosPacing::Clock::time_point at) {
        if (!g_pEventLoopManager)
            return;
        if (!o.timer) {
            o.timer = makeShared<CEventLoopTimer>(
                std::nullopt,
                [ref = PHLMONITORREF{m}](SP<CEventLoopTimer>, void*) {
                    if (g_exiting)
                        return;
                    const auto MON = ref.lock();
                    if (!MON)
                        return;
                    if (auto it = g_outputs.find(MON->m_name); it != g_outputs.end())
                        ++it->second.rescheduled;
                    MON->scheduleFrame(Aquamarine::IOutput::AQ_SCHEDULE_NEEDS_FRAME);
                },
                nullptr);
            g_pEventLoopManager->addTimer(o.timer);
        }
        if (o.timer->armed())
            return; // already fires at (or before) this deadline
        const auto NOW = MiosPacing::Clock::now();
        o.timer->updateTimeout(at > NOW ? at - NOW : MiosPacing::Clock::duration::zero());
    }

    void hkOnFrame(void* thisptr) {
        const auto ORIG = reinterpret_cast<origOnFrame>(g_hook->m_original);
        if (g_exiting)
            return ORIG(thisptr);
        const auto MON = monitorOf(thisptr);
        if (!MON)
            return ORIG(thisptr);
        auto& o = outputOf(MON);
        o.cap   = capFor(MON, o.reason);
        if (o.cap <= 0) {
            o.gate.reset();
            ++o.admitted;
            return ORIG(thisptr);
        }
        const auto NOW = MiosPacing::Clock::now();
        if (MiosPacing::admit(o.gate, NOW, o.cap, std::chrono::microseconds(std::max<int64_t>(0, g_cfg.slackUs->value())))) {
            ++o.admitted;
            return ORIG(thisptr);
        }
        // Not due: no render, no commit, no frame callbacks; the damage waits for the deadline.
        ++o.deferred;
        arm(o, MON, o.gate.next);
    }

    // ---- wallpaper frame callbacks ----

    // The layer surface of `s` when it is a wallpaper (its namespace is listed), else null.
    PHLLS wallpaperLayer(const CWLSurfaceResource* s) {
        const std::string NAMES = str(g_cfg.wallpaperNamespaces);
        if (NAMES.empty())
            return nullptr;
        for (const auto& l : Desktop::layerState()->layers()) {
            if (!l || !MiosPacing::listed(l->m_namespace, NAMES))
                continue;
            const auto WL = l->wlSurface();
            if (WL && WL->resource().get() == s)
                return l;
        }
        return nullptr;
    }

    SWallpaper& wallpaperOf(CWLSurfaceResource* s, const PHLLS& ls) {
        auto& w = g_wallpapers[s];
        if (w.surface.expired() || w.surface.get() != s) { // a new surface at a recycled address: fresh state
            if (w.timer && g_pEventLoopManager)
                g_pEventLoopManager->removeTimer(w.timer);
            w         = SWallpaper{};
            w.surface = s->m_self;
        }
        w.ns     = ls->m_namespace;
        w.output = ls->m_monitor ? ls->m_monitor->m_name : "";
        return w;
    }

    void armWallpaper(SWallpaper& w) {
        if (!g_pEventLoopManager)
            return;
        if (!w.timer) {
            w.timer = makeShared<CEventLoopTimer>(
                std::nullopt,
                [wp = w.surface](SP<CEventLoopTimer>, void*) {
                    const auto S = wp.lock();
                    if (!S)
                        return;
                    if (auto it = g_wallpapers.find(S.get()); it != g_wallpapers.end())
                        ++it->second.released;
                    S->frame(Time::steadyNow()); // through the hook: due now, so the held callbacks go out
                },
                nullptr);
            g_pEventLoopManager->addTimer(w.timer);
        }
        if (w.timer->armed())
            return;
        const auto NOW = MiosPacing::Clock::now();
        w.timer->updateTimeout(w.gate.next > NOW ? w.gate.next - NOW : MiosPacing::Clock::duration::zero());
    }

    void hkSurfaceFrame(void* thisptr, const Time::steady_tp& now) {
        const auto ORIG = reinterpret_cast<origSurfaceFrame>(g_frameHook->m_original);
        auto*      S    = static_cast<CWLSurfaceResource*>(thisptr);
        if (g_exiting || S->m_current.callbacks.empty())
            return ORIG(thisptr, now); // nothing to hold (no callback pending: the common case)
        const auto LS = wallpaperLayer(S);
        if (!LS)
            return ORIG(thisptr, now);
        const int  FPS = static_cast<int>(g_cfg.wallpaperFps->value());
        auto&      w   = wallpaperOf(S, LS);
        const auto T   = MiosPacing::Clock::now();
        if (FPS <= 0) { // no throttle: counted only (the status shows what the wallpaper asks for unpaced)
            w.gate.reset();
            ++w.sent;
            w.sentMeter.tick(T);
            return ORIG(thisptr, now);
        }
        if (MiosPacing::admit(w.gate, T, FPS, std::chrono::microseconds(std::max<int64_t>(0, g_cfg.slackUs->value())))) {
            ++w.sent;
            w.sentMeter.tick(T);
            return ORIG(thisptr, now);
        }
        // Not due: the callbacks stay queued on the surface (a later commit appends, never drops) until the deadline.
        ++w.held;
        armWallpaper(w);
    }

    // Release every held callback now (unload, throttle off): nothing may wait for a timer that is gone.
    void releaseWallpapers() {
        for (auto& [ptr, w] : g_wallpapers) {
            if (w.timer && g_pEventLoopManager)
                g_pEventLoopManager->removeTimer(w.timer);
            w.timer.reset();
            if (const auto S = w.surface.lock())
                S->frame(Time::steadyNow());
        }
        g_wallpapers.clear();
    }

    // ---- focused window frame rate ----

    // Count the frames `s` commits and follow the subsurfaces it gains (and has) the same way. The watches of
    // surfaces destroyed meanwhile are dropped first, so subsurface churn under one focus never accumulates listeners
    // (only expired surfaces are dropped: none of them can be the one emitting newSubsurface).
    void watchSurface(const SP<CWLSurfaceResource>& s) {
        if (!s)
            return;
        MiosPacing::pruneGone(g_focused.watches, g_focused.rate);
        const auto    KEY = reinterpret_cast<std::uintptr_t>(s.get());
        SSurfaceWatch watch{.surface = s, .key = KEY, .listeners = {}};
        watch.listeners.push_back(s->m_events.stateCommit.listen([KEY](auto state) {
            if (g_exiting || !state)
                return;
            if (MiosPacing::isFrame(state->updated.bits.buffer, !!state->buffer, !state->damage.empty() || !state->bufferDamage.empty()))
                g_focused.rate.tick(KEY, MiosPacing::Clock::now());
        }));
        watch.listeners.push_back(s->m_events.newSubsurface.listen([](auto sub) {
            if (!g_exiting && sub)
                watchSurface(sub->m_surface.lock());
        }));
        g_focused.watches.push_back(std::move(watch));
        for (const auto& sub : s->m_subsurfaces)
            if (const auto SUB = sub.lock())
                watchSurface(SUB->m_surface.lock());
    }

    SP<CWLSurfaceResource> rootOf(const PHLWINDOW& w) {
        const auto WL = w ? w->wlSurface() : nullptr;
        return WL ? WL->resource() : nullptr;
    }

    // Follow `w` (null: nothing focused). A new window or a new root surface starts a fresh meter.
    void follow(const PHLWINDOW& w) {
        const auto ROOT = rootOf(w);
        if (w == g_focused.window.lock() && ROOT.get() == g_focused.root.get() && (ROOT || !w))
            return;
        g_focused.watches.clear();
        g_focused.rate.clear();
        g_focused.window = w;
        g_focused.root   = ROOT;
        ++g_focused.follows;
        if (w && ROOT)
            watchSurface(ROOT);
    }

    void followFocused() {
        if (g_exiting)
            return;
        const auto FS = Desktop::focusState();
        follow(FS ? FS->window() : nullptr);
    }

    std::string jsonEscape(const std::string& s);

    std::string windowJson() {
        followFocused(); // a focus change that sent no event (a raw focus reset) is caught here
        MiosPacing::pruneGone(g_focused.watches, g_focused.rate);
        const auto W = g_focused.window.lock();
        if (!W || !W->mapped() || !g_focused.root.lock())
            return "null";
        const auto MON = W->m_monitor.lock();
        return std::format("{{\"address\":\"0x{:x}\",\"class\":\"{}\",\"output\":\"{}\",\"fps\":{:.2f},\"frames\":{},\"surfaces\":{},\"watched\":{},\"follows\":{}}}",
                           reinterpret_cast<std::uintptr_t>(W.get()), jsonEscape(W->metadata().appID()), jsonEscape(MON ? MON->m_name : ""),
                           g_focused.rate.fps(MiosPacing::Clock::now()), g_focused.rate.frames, g_focused.rate.surfaces.size(), g_focused.watches.size(),
                           g_focused.follows);
    }

    // ---- global Hyprland notification forwarding to MiOS Global Notifications (top-center glass island) ----

    void forwardToMiosNotifications(const std::string& text, const CHyprColor& color, float timeMs, eIcons icon) {
        if (g_exiting || text.empty())
            return;

        std::string trimmed = text;
        while (!trimmed.empty() && (trimmed.front() == ' ' || trimmed.front() == '\t' || trimmed.front() == '\n'))
            trimmed.erase(0, 1);
        while (!trimmed.empty() && (trimmed.back() == ' ' || trimmed.back() == '\t' || trimmed.back() == '\n'))
            trimmed.pop_back();
        if (trimmed.empty())
            return;

        std::string title = "Hyprland";
        std::string body  = trimmed;
        if (trimmed.front() == '[') {
            if (const auto close = trimmed.find(']'); close != std::string::npos && close > 1) {
                const std::string tag = trimmed.substr(1, close - 1);
                if (tag == "hypr3d")
                    title = "Hypr3D";
                else if (tag == "mios-pacing")
                    title = "MiOS Pacing";
                else if (tag == "mios-wobbly")
                    title = "MiOS Wobbly";
                else
                    title = tag;
                body = trimmed.substr(close + 1);
                while (!body.empty() && (body.front() == ' ' || body.front() == ':'))
                    body.erase(0, 1);
            }
        } else if (const auto colon = trimmed.find(": "); colon != std::string::npos && colon > 0 && colon <= 32) {
            title = trimmed.substr(0, colon);
            body  = trimmed.substr(colon + 2);
        }
        if (body.empty())
            body = trimmed;

        std::string kind = "info";
        if (icon == ICON_ERROR)
            kind = "error";
        else if (icon == ICON_WARNING)
            kind = "warning";
        else if (icon == ICON_OK)
            kind = "success";
        else if (icon == ICON_NONE) {
            if (color.r > 0.75 && color.g < 0.45 && color.b < 0.45)
                kind = "error";
            else if (color.r > 0.75 && color.g > 0.45 && color.b < 0.45)
                kind = "warning";
            else if (color.g > 0.65 && color.r < 0.55)
                kind = "success";
        }

        const int timeoutMs = std::clamp(static_cast<int>(timeMs > 0.f ? timeMs : 3000.f), 1000, 10000);

        std::thread([title = std::move(title), body = std::move(body), kind = std::move(kind), timeoutMs]() {
            static std::mutex                          s_mtx;
            static std::unordered_map<std::string, int> s_replaceIds;
            std::lock_guard<std::mutex> lock(s_mtx);

            auto shQuote = [](const std::string& s) {
                std::string out = "'";
                for (char c : s) {
                    if (c == '\'')
                        out += "'\\''";
                    else
                        out += c;
                }
                out += "'";
                return out;
            };

            std::string cmd = "/usr/bin/notify-send -p -a " + shQuote(title) +
                              " -t " + std::to_string(timeoutMs) + " -h int:transient:1";
            if (kind == "error")
                cmd += " -u critical";
            const int prevId = s_replaceIds[title];
            if (prevId > 0)
                cmd += " -r " + std::to_string(prevId);
            cmd += " " + shQuote(title) + " " + shQuote(body) + " 2>/dev/null";

            bool sent = false;
            if (FILE* fp = ::popen(cmd.c_str(), "r")) {
                char buf[64]{};
                if (::fgets(buf, sizeof(buf), fp)) {
                    const int id = std::atoi(buf);
                    if (id > 0) {
                        s_replaceIds[title] = id;
                        sent = true;
                    }
                }
                if (::pclose(fp) == 0)
                    sent = true;
            }
            if (!sent) {
                const std::string qsCmd =
                    "/usr/bin/quickshell ipc --path /usr/share/mios/quickshell/Config.qml "
                    "--any-display call notifications post " +
                    shQuote(title) + " " + shQuote(body) + " " + shQuote(kind) +
                    " >/dev/null 2>&1";
                (void)::system(qsCmd.c_str());
            }
        }).detach();
    }

    SP<Notification::CNotification> hkAddNotification(
        Notification::CNotificationOverlay* self,
        const std::string& text,
        const CHyprColor& color,
        float timeMs,
        eIcons icon,
        float fontSize
    ) {
        const auto ORIG = reinterpret_cast<origAddNotification>(g_notifHook->m_original);
        auto ret = ORIG(self, text, color, timeMs, icon, fontSize);
        if (!g_exiting && self) {
            self->dismissNotifications(-1);
            forwardToMiosNotifications(text, color, timeMs, icon);
        }
        return ret;
    }

    void hkNotifDraw(Notification::CNotificationOverlay* self, Render::CRenderContext& ctx, PHLMONITOR mon) {
        if (!g_exiting && self) {
            self->dismissNotifications(-1);
            return;
        }
        const auto ORIG = reinterpret_cast<origNotifDraw>(g_notifDrawHook->m_original);
        ORIG(self, ctx, mon);
    }

    std::string jsonEscape(const std::string& s) {
        std::string out;
        for (const char c : s) {
            if (c == '"' || c == '\\')
                out += '\\';
            if (static_cast<unsigned char>(c) < 0x20)
                continue;
            out += c;
        }
        return out;
    }

    std::string presentationJson(const SOutput& o, const PHLMONITOR& mon, MiosPacing::Clock::time_point now) {
        const auto& p = o.presentation;
        const bool vrr = vrrActive(mon);
        const bool sameMode = p.vrr == vrr && p.refresh == mon->m_refreshRate;
        const bool fresh = p.last && now - *p.last <= MiosPacing::SPresentationMeter::Stale;
        const bool fixed = sameMode && fresh && p.hwClock && p.hwCompletion && p.vsync && !vrr &&
                           std::isfinite(p.refresh) && p.refresh > 0;
        const auto deadline = fixed ? std::optional<double>{1000.0 / p.refresh} : std::nullopt;
        const auto stats = p.stats(now, deadline);
        const bool valid = sameMode && fresh && p.hwClock && p.hwCompletion && stats.samples >= 8;
        const char* reason = !o.feedbackOutput ? "no-output" : !p.last ? "no-feedback" : !fresh ? "stale" :
                             !sameMode ? "mode-changed" : valid ? "ok" : p.reason;
        const auto number = [](bool known, double value) { return known ? std::format("{:.3f}", value) : std::string{"null"}; };
        return std::format("{{\"source\":\"aquamarine-present\",\"valid\":{},\"reason\":\"{}\",\"serial\":{},\"age_ms\":{},\"samples\":{},"
                           "\"p50_ms\":{},\"p95_ms\":{},\"p99_ms\":{},\"deadline_ms\":{},\"missed_intervals\":{},\"vrr_active\":{},"
                           "\"hw_clock\":{},\"hw_completion\":{},\"vsync\":{}}}",
                           valid, reason, p.serial, number(p.last.has_value(), p.last ? std::chrono::duration<double, std::milli>(now - *p.last).count() : 0),
                           sameMode && fresh ? stats.samples : 0, number(valid, stats.p50), number(valid, stats.p95), number(valid, stats.p99),
                           number(valid && fixed, deadline.value_or(0)), valid && fixed ? std::to_string(stats.excess) : "null",
                           vrr, p.hwClock, p.hwCompletion, p.vsync);
    }

    std::string statusJson() {
        const auto  NOW = MiosPacing::Clock::now();
        const auto  GPU = gpuJson(); // first: it reads the frames the outputs report below
        std::string out = std::format("{{\"version\":1,\"enabled\":{},\"max_fps\":{},\"exclude_prefixes\":\"{}\",\"slack_us\":{},\"require_vrr\":{},\"new_render_scheduling\":{},\"hooked\":{},\"outputs\":[",
                                      g_cfg.enabled->value() ? "true" : "false", g_cfg.maxFps->value(), jsonEscape(str(g_cfg.exclude)), g_cfg.slackUs->value(),
                                      g_cfg.requireVrr->value() ? "true" : "false", newScheduling() ? "true" : "false", g_hook ? "true" : "false");
        bool first = true;
        for (const auto& m : State::monitorState()->allMonitors()) {
            if (!m)
                continue;
            auto&       o = outputOf(m);
            std::string reason;
            const int   CAP = capFor(m, reason);
            out += std::format("{}{{\"name\":\"{}\",\"cap\":{},\"uncapped\":\"{}\",\"vrr_active\":{},\"refresh\":{:.3f},\"rendered_fps\":{:.2f},\"admitted\":{},\"deferred\":{},\"rescheduled\":{},\"presentation\":{},\"gpu\":{},\"timeline\":{}}}",
                               first ? "" : ",", jsonEscape(m->m_name), CAP, jsonEscape(reason), vrrActive(m) ? "true" : "false", m->m_refreshRate, o.rendered.fps(NOW),
                               o.admitted, o.deferred, o.rescheduled, presentationJson(o, m, NOW), gpuOutputJson(m->m_name), timelineJson(o, m->m_name));
            first = false;
        }
        out += std::format("],\"wallpaper_fps\":{},\"wallpaper_namespaces\":\"{}\",\"wallpaper_hooked\":{},\"wallpapers\":[", g_cfg.wallpaperFps->value(),
                           jsonEscape(str(g_cfg.wallpaperNamespaces)), g_frameHook ? "true" : "false");
        first = true;
        std::erase_if(g_wallpapers, [](const auto& e) { return e.second.surface.expired() && !(e.second.timer && e.second.timer->armed()); });
        for (auto& [ptr, w] : g_wallpapers) {
            out += std::format("{}{{\"namespace\":\"{}\",\"output\":\"{}\",\"callbacks_fps\":{:.2f},\"sent\":{},\"held\":{},\"released\":{}}}", first ? "" : ",",
                               jsonEscape(w.ns), jsonEscape(w.output), w.sentMeter.fps(NOW), w.sent, w.held, w.released);
            first = false;
        }
        out += std::format("],\"capture_guard\":{{\"enabled\":{},\"hooked\":{},\"passed\":{},\"refused\":{{\"no_window\":{},\"unmapped\":{},\"no_output\":{}}},\"pending\":{}}}",
                           g_cfg.captureGuard->value() ? "true" : "false", g_captureHook ? "true" : "false", g_guard.passed, g_guard.noWindow, g_guard.unmapped,
                           g_guard.noOutput, g_refused.size());
        return out + std::format(",\"controller_cursor\":{{\"available\":{},\"armed\":{},\"overridden\":{}}}",
            g_cursorMotionHook && g_cursorWarpHook && g_cursorTimer ? "true" : "false",
            g_cursor.armed ? "true" : "false", g_cursor.overridden ? "true" : "false") + ",\"gpu\":" + GPU + ",\"window\":" + windowJson() + "}";
    }

    IPC::Socket1::SResponse hyprctl(const IPC::Socket1::SRequest& request) {
        std::string_view rest{request.command};
        if (rest.starts_with("mios-pacing"))
            rest.remove_prefix(11);
        while (!rest.empty() && rest.front() == ' ')
            rest.remove_prefix(1);
        while (!rest.empty() && (rest.back() == ' ' || rest.back() == '\n'))
            rest.remove_suffix(1);
        if (rest.empty() || rest == "status")
            return statusJson();
        if (rest == "window")
            return windowJson();
        if (rest == "reset") {
            for (auto& [name, o] : g_outputs) {
                o.admitted = o.deferred = o.rescheduled = 0;
                o.rendered.t.clear();
                o.presentation.reset();
                o.timeline.resetStats();
            }
            for (auto& [ptr, w] : g_wallpapers) {
                w.sent = w.held = w.released = 0;
                w.sentMeter.t.clear();
            }
            g_focused.rate.clear();
            g_gpu.resetStats();
            return "ok";
        }
        return "usage: hyprctl mios-pacing status | window | reset";
    }
}

// For the other MiOS compositor plugins (Hypr3D resolves these at the start of each frame, so this plugin can be
// unloaded and reloaded under it): time a named pass (gpu_timer.hpp NAMES) of the frame being rendered. enter returns
// the token leave takes; 0 = not timed (timers off or unsupported, no frame open, unknown name).
extern "C" EXPORT uint32_t mios_gpu_pass_enter(const char* name) {
    return name && gpuEnabled() ? g_gpu.enter(MiosGpu::passOf(name)) : 0;
}
extern "C" EXPORT void mios_gpu_pass_leave(uint32_t token) {
    g_gpu.leave(token);
}

APICALL EXPORT std::string PLUGIN_API_VERSION() {
    return HYPRLAND_API_VERSION;
}

APICALL EXPORT PLUGIN_DESCRIPTION_INFO PLUGIN_INIT(HANDLE handle) {
    PHANDLE = handle;
    if (std::string(__hyprland_api_get_hash()) != __hyprland_api_get_client_hash()) {
        HyprlandAPI::addNotification(PHANDLE, "[mios-pacing] headers do not match the running Hyprland; not loading", CHyprColor{1.0, 0.2, 0.2, 1.0}, 8000);
        throw std::runtime_error("[mios-pacing] version mismatch");
    }

    using namespace Config::Values;
    g_cfg.enabled    = makeShared<CBoolValue>("plugin:mios_pacing:enabled", "Cap local outputs at max_fps", true);
    g_cfg.maxFps     = makeShared<CIntValue>("plugin:mios_pacing:max_fps", "Frames per second each local output may commit (0 = no cap)", 0);
    g_cfg.exclude    = makeShared<CStringValue>("plugin:mios_pacing:exclude_prefixes", "Comma-separated output-name prefixes never capped", "HEADLESS-");
    g_cfg.slackUs    = makeShared<CIntValue>("plugin:mios_pacing:slack_us", "A frame due within this many microseconds passes (timer jitter)", 500);
    g_cfg.requireVrr = makeShared<CBoolValue>("plugin:mios_pacing:require_vrr", "Cap only outputs whose adaptive sync is active", true);
    g_cfg.wallpaperFps =
        makeShared<CIntValue>("plugin:mios_pacing:wallpaper_fps", "Frame callbacks per second for the wallpaper layer surfaces (0 = every output frame)", 0);
    g_cfg.wallpaperNamespaces =
        makeShared<CStringValue>("plugin:mios_pacing:wallpaper_namespaces", "Comma-separated layer namespaces wallpaper_fps applies to (exact names)", "mios-wallpaper");
    g_cfg.captureGuard =
        makeShared<CBoolValue>("plugin:mios_pacing:capture_guard", "Refuse toplevel captures of closed, unmapped or output-less windows (no compositor SEGV)", true);
    g_cfg.gpuTimers =
        makeShared<CBoolValue>("plugin:mios_pacing:gpu_timers", "Time the compositor's GPU passes (hyprctl mios-pacing status, \"gpu\")", true);
    for (const SP<IValue>& v : std::initializer_list<SP<IValue>>{g_cfg.enabled, g_cfg.maxFps, g_cfg.exclude, g_cfg.slackUs, g_cfg.requireVrr, g_cfg.wallpaperFps,
                                                                  g_cfg.wallpaperNamespaces, g_cfg.captureGuard, g_cfg.gpuTimers})
        HyprlandAPI::addConfigValueV2(PHANDLE, v);

    // The one function the cap lives in. Loud failure when Hyprland renamed it: miosd then falls back to modes.
    for (const auto& match : HyprlandAPI::findFunctionsByName(PHANDLE, "onFrame")) {
        if (match.demangled.find("CMonitorFrameScheduler::onFrame") == std::string::npos)
            continue;
        g_hook = HyprlandAPI::createFunctionHook(PHANDLE, match.address, reinterpret_cast<void*>(&hkOnFrame));
        break;
    }
    if (!g_hook || !g_hook->hook()) {
        HyprlandAPI::addNotification(PHANDLE, "[mios-pacing] CMonitorFrameScheduler::onFrame not found: no frame cap", CHyprColor{1.0, 0.2, 0.2, 1.0}, 8000);
        throw std::runtime_error("[mios-pacing] cannot hook CMonitorFrameScheduler::onFrame");
    }
    // The wallpaper throttle is optional: without the hook the frame cap still works and miosd keeps the wallpaper on its
    // own timer (the status reports wallpaper_hooked = false; miosd only marks the wallpaper paced when it is true).
    for (const auto& match : HyprlandAPI::findFunctionsByName(PHANDLE, "frame")) {
        if (match.demangled.find("CWLSurfaceResource::frame(") == std::string::npos)
            continue;
        g_frameHook = HyprlandAPI::createFunctionHook(PHANDLE, match.address, reinterpret_cast<void*>(&hkSurfaceFrame));
        break;
    }
    if (g_frameHook && !g_frameHook->hook()) {
        HyprlandAPI::removeFunctionHook(PHANDLE, g_frameHook);
        g_frameHook = nullptr;
    }
    if (!g_frameHook)
        HyprlandAPI::addNotification(PHANDLE, "[mios-pacing] CWLSurfaceResource::frame not found: the wallpaper is not paced", CHyprColor{1.0, 0.6, 0.2, 1.0}, 8000);

    // Intercept Hyprland's built-in corner notification overlay and route all notifications to the MiOS Global
    // Notification glass island (Notifications.qml, top-center under the status island).
    for (const auto& match : HyprlandAPI::findFunctionsByName(PHANDLE, "addNotification")) {
        if (match.demangled.find("CNotificationOverlay::addNotification(") == std::string::npos)
            continue;
        g_notifHook = HyprlandAPI::createFunctionHook(PHANDLE, match.address, reinterpret_cast<void*>(&hkAddNotification));
        break;
    }
    if (g_notifHook && !g_notifHook->hook()) {
        HyprlandAPI::removeFunctionHook(PHANDLE, g_notifHook);
        g_notifHook = nullptr;
    }
    for (const auto& match : HyprlandAPI::findFunctionsByName(PHANDLE, "draw")) {
        if (match.demangled.find("CNotificationOverlay::draw(") == std::string::npos)
            continue;
        g_notifDrawHook = HyprlandAPI::createFunctionHook(PHANDLE, match.address, reinterpret_cast<void*>(&hkNotifDraw));
        break;
    }
    if (g_notifDrawHook && !g_notifDrawHook->hook()) {
        HyprlandAPI::removeFunctionHook(PHANDLE, g_notifDrawHook);
        g_notifDrawHook = nullptr;
    }
    if (Notification::overlay())
        Notification::overlay()->dismissNotifications(-1);

    // The toplevel-capture guard (capture_guard.hpp). Loud when Hyprland renamed the function: previews then run unguarded,
    // and only the shell's own capture checks and the patched compositor ([desktop.hyprland.compositor]) are left.
    for (const auto& match : HyprlandAPI::findFunctionsByName(PHANDLE, "captureToplevel")) {
        if (match.demangled.find("CToplevelExportClient::captureToplevel(") == std::string::npos)
            continue;
        g_captureHook = HyprlandAPI::createFunctionHook(PHANDLE, match.address, reinterpret_cast<void*>(&hkCaptureToplevel));
        break;
    }
    if (g_captureHook && !g_captureHook->hook()) {
        HyprlandAPI::removeFunctionHook(PHANDLE, g_captureHook);
        g_captureHook = nullptr;
    }
    if (!g_captureHook)
        HyprlandAPI::addNotification(PHANDLE, "[mios-pacing] CToplevelExportClient::captureToplevel not found: window previews are unguarded",
                                     CHyprColor{1.0, 0.6, 0.2, 1.0}, 8000);

    // Optional device-aware cursor shape support. Match the exact public SDK
    // signatures; a future ABI change leaves the feature unavailable rather
    // than guessing a callback ABI or interfering with other input owners.
    for (const auto& match : HyprlandAPI::findFunctionsByName(PHANDLE, "onMouseMoved")) {
        if (match.demangled.find("CInputManager::onMouseMoved(IPointer::SMotionEvent)") != std::string::npos) {
            g_cursorMotionHook = HyprlandAPI::createFunctionHook(PHANDLE, match.address, reinterpret_cast<void*>(&hkCursorMotion));
            break;
        }
    }
    for (const auto& match : HyprlandAPI::findFunctionsByName(PHANDLE, "onMouseWarp")) {
        if (match.demangled.find("CInputManager::onMouseWarp(IPointer::SMotionAbsoluteEvent)") != std::string::npos) {
            g_cursorWarpHook = HyprlandAPI::createFunctionHook(PHANDLE, match.address, reinterpret_cast<void*>(&hkCursorWarp));
            break;
        }
    }
    for (auto** hook : {&g_cursorMotionHook, &g_cursorWarpHook}) {
        if (*hook && !(*hook)->hook()) {
            HyprlandAPI::removeFunctionHook(PHANDLE, *hook);
            *hook = nullptr;
        }
    }
    g_cursorTimer = makeShared<CEventLoopTimer>(std::nullopt, [](SP<CEventLoopTimer> self, void*) {
        const auto now = MiosPacing::Clock::now();
        cursorEffect(g_cursor.expire(now));
        if (g_cursor.armed)
            self->updateTimeout(std::max(g_cursor.deadline - now,
                std::chrono::duration_cast<MiosPacing::Clock::duration>(std::chrono::milliseconds(1))));
    }, nullptr);
    g_pEventLoopManager->addTimer(g_cursorTimer);
    if (!HyprlandAPI::addLuaFunction(PHANDLE, "mios_pacing", "controller_cursor", luaControllerCursor)) {
        g_pEventLoopManager->removeTimer(g_cursorTimer);
        g_cursorTimer.reset();
    }

    installGpuHooks();
    // preChecks is the last event before the 3D room's captures (render.pre); a frame the compositor then gives up on
    // (no damage, direct scanout) wrote no stamp and is dropped by the next begin.
    g_listeners.push_back(Event::bus()->m_events.render.preChecks.listen([](PHLMONITOR mon) { gpuBegin(mon, MiosGpu::EKind::Render); }));
    g_listeners.push_back(Event::bus()->m_events.render.stage.listen([](Event::SRenderStageEvent ev) {
        if (ev.stage == RENDER_POST)
            gpuRendered();
    }));
    g_listeners.push_back(Event::bus()->m_events.render.pre.listen([](PHLMONITOR mon) {
        if (g_exiting || !mon)
            return;
        outputOf(mon).rendered.tick(MiosPacing::Clock::now());
    }));
    g_listeners.push_back(Event::bus()->m_events.window.active.listen([](PHLWINDOW w, Desktop::eFocusReason) {
        if (!g_exiting)
            follow(w);
    }));
    g_listeners.push_back(Event::bus()->m_events.window.destroy.listen([](PHLWINDOWREF w) {
        if (!g_exiting && (g_focused.window.expired() || w.get() == g_focused.window.get()))
            follow(nullptr);
    }));
    for (const auto& mon : State::monitorState()->allMonitors())
        if (mon)
            outputOf(mon);
    followFocused();
    g_cmd = HyprlandAPI::registerHyprCtlCommand(PHANDLE, IPC::Socket1::SCommand{.name = "mios-pacing", .match = IPC::Socket1::COMMAND_MATCH_PREFIX, .handler = hyprctl});

    return {"mios-pacing", "Per-output frame cap for the MiOS frame-rate policy (VRR outputs); focused-window frame meter", "MiOS", "1.2"};
}

APICALL EXPORT void PLUGIN_EXIT() {
    g_exiting = true;
    cursorEffect(g_cursor.disable());
    if (g_cursorTimer && g_pEventLoopManager)
        g_pEventLoopManager->removeTimer(g_cursorTimer);
    g_cursorTimer.reset();
    releaseWallpapers(); // the hooks are still installed here; with g_exiting they pass straight through
    g_listeners.clear();
    if (Render::GL::g_pHyprOpenGL)
        Render::GL::g_pHyprOpenGL->makeEGLCurrent();
    g_gpu.release();
    g_focused.watches.clear();
    g_refused.clear(); // refused frame objects: their handlers live in this plugin, so they go before it unloads
    if (g_cmd)
        HyprlandAPI::unregisterHyprCtlCommand(PHANDLE, g_cmd);
    for (auto& [name, o] : g_outputs)
        if (o.timer && g_pEventLoopManager)
            g_pEventLoopManager->removeTimer(o.timer);
    g_outputs.clear();
    // The hook system unhooks and frees the plugin's hooks on unload; an output that had a frame deferred gets one
    // more scheduleFrame so nothing waits for a timer that is gone.
    for (const auto& m : State::monitorState()->allMonitors())
        if (m)
            m->scheduleFrame(Aquamarine::IOutput::AQ_SCHEDULE_NEEDS_FRAME);
}
