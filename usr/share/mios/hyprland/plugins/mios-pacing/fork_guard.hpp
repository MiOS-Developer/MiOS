// AI-hint: mios-pacing fork guard: lets the compositor be pinned to a few cores without pinning what it starts.
// `miosd compositor` (root, [desktop.compositor]) pins the compositor's drawing threads. A child inherits the processor
// affinity of the thread that forks, and unlike the scheduling policy there is no reset on fork: every terminal, game,
// portal and Xwayland the compositor starts would stay on those cores. This handler runs in the child right after every
// fork() and gives it the cores the compositor had before it was pinned. `miosd compositor` pins Hyprland only while the
// memory mapping named MARKER exists. Programs started with posix_spawn (Lua's io.popen) do not run the handler; miosd
// frees those itself.
// AI-related: src/mios-rs/miosd/src/compositor.rs, usr/share/mios/hyprland/plugins/mios-pacing/main.cpp,
// AI-related: usr/share/mios/hyprland/plugins/mios-pacing/tests/fork_guard_test.cpp
#pragma once

#include <cstddef>
#include <pthread.h>
#include <sched.h>
#include <sys/mman.h>
#include <unistd.h>

namespace MiosForkGuard {
    inline constexpr const char* MARKER = "mios-fork-guard";
    inline constexpr size_t      PAGE   = 4096;
    inline cpu_set_t             g_home;
    inline bool                  g_armed      = false;
    inline bool                  g_registered = false;
    inline void*                 g_marker     = nullptr;

    // Only a system call: the child of a threaded program may do nothing else before exec.
    inline void inChild() {
        if (g_armed)
            sched_setaffinity(0, sizeof(g_home), &g_home);
    }

    inline void disarm() {
        if (!g_armed)
            return;
        if (g_marker)
            munmap(g_marker, PAGE);
        g_marker = nullptr;
        // Nothing would free the next program any more, so this thread gets its cores back first. miosd sees the mapping
        // is gone and frees the others.
        sched_setaffinity(0, sizeof(g_home), &g_home);
        g_armed = false;
    }

    inline bool arm() {
        if (g_armed)
            return true;
        // Never pinned here: the compositor is pinned only while the guard is armed, and disarm() undoes it.
        if (sched_getaffinity(0, sizeof(g_home), &g_home) != 0)
            return false;
        // The handler belongs to this plugin: the C library removes it when the plugin is unloaded.
        if (!g_registered && pthread_atfork(nullptr, nullptr, inChild) != 0)
            return false;
        g_registered = true;
        const int FD = memfd_create(MARKER, MFD_CLOEXEC);
        if (FD < 0)
            return false;
        void* page = ftruncate(FD, PAGE) == 0 ? mmap(nullptr, PAGE, PROT_READ, MAP_SHARED, FD, 0) : MAP_FAILED;
        close(FD);
        if (page == MAP_FAILED)
            return false;
        g_marker = page;
        g_armed  = true;
        return true;
    }
}
