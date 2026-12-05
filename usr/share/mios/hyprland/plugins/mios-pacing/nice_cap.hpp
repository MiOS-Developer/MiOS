// AI-hint: mios-pacing: gives up CAP_SYS_NICE. On Intel and NVIDIA cards the desktop session starts Hyprland through
// mios-compositor-exec, which passes this one capability on, because those drivers give a high-priority graphics context
// only with it. The context exists when plugins load, so the thread that runs the configuration, the key bindings and
// the plugins needs it no longer. Without the capability this does nothing.
// AI-related: src/mios-rs/miosd/src/bin/mios-compositor-exec.rs, usr/share/mios/hyprland/plugins/mios-pacing/main.cpp
#pragma once

#include <linux/capability.h>
#include <sys/syscall.h>
#include <unistd.h>

namespace MiosNiceCap {
    inline void giveUp() {
        __user_cap_header_struct header{_LINUX_CAPABILITY_VERSION_3, 0};
        __user_cap_data_struct   data[_LINUX_CAPABILITY_U32S_3]{};
        constexpr __u32          BIT = 1u << CAP_SYS_NICE;
        if (syscall(SYS_capget, &header, data) != 0 || !((data[0].permitted | data[0].inheritable) & BIT))
            return;
        data[0].effective &= ~BIT;
        data[0].permitted &= ~BIT;
        data[0].inheritable &= ~BIT;
        syscall(SYS_capset, &header, data);
    }
}
