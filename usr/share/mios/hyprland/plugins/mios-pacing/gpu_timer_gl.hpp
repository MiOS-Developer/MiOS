// AI-hint: The OpenGL ES backend of gpu_timer.hpp: GL_EXT_disjoint_timer_query through EGL. The entry points are
// looked up only after the extension is listed (eglGetProcAddress may return a stub for a function the driver does
// not have) and are called only when all of them were found. glGetGraphicsResetStatus is never read: its status
// clears on read and belongs to the compositor.
// AI-related: usr/share/mios/hyprland/plugins/mios-pacing/gpu_timer.hpp, usr/share/mios/hyprland/plugins/mios-pacing/tests/gpu_timer_gl_test.cpp
#pragma once

#include "gpu_timer.hpp"

#include <EGL/egl.h>
#include <GLES3/gl32.h>
#include <GLES2/gl2ext.h>

#include <chrono>

namespace MiosGpu {
    class CGLBackend final : public IBackend {
      public:
        std::uintptr_t context() override {
            return reinterpret_cast<std::uintptr_t>(eglGetCurrentContext());
        }

        SProbe probe() override {
            SProbe p;
            m_stamp  = nullptr;
            m_result = nullptr;
            m_query  = nullptr;
            p.context = eglGetCurrentContext() != EGL_NO_CONTEXT;
            if (!p.context)
                return p;
            const auto* LIST = reinterpret_cast<const char*>(glGetString(GL_EXTENSIONS));
            p.extension      = LIST && hasExtension(LIST, "GL_EXT_disjoint_timer_query");
            if (!p.extension)
                return p;
            m_stamp     = reinterpret_cast<PFNGLQUERYCOUNTEREXTPROC>(eglGetProcAddress("glQueryCounterEXT"));
            m_result    = reinterpret_cast<PFNGLGETQUERYOBJECTUI64VEXTPROC>(eglGetProcAddress("glGetQueryObjectui64vEXT"));
            m_query     = reinterpret_cast<PFNGLGETQUERYIVEXTPROC>(eglGetProcAddress("glGetQueryivEXT"));
            p.functions = m_stamp && m_result && m_query;
            if (!p.functions)
                return p;
            GLint bits = 0;
            m_query(GL_TIMESTAMP_EXT, GL_QUERY_COUNTER_BITS_EXT, &bits);
            p.bits = bits;
            disjoint(); // an event from before the first stamp says nothing about it
            return p;
        }

        void create(std::size_t n, uint32_t* out) override {
            glGenQueries(static_cast<GLsizei>(n), out);
        }
        void destroy(std::size_t n, const uint32_t* q) override {
            glDeleteQueries(static_cast<GLsizei>(n), q);
        }
        void stamp(uint32_t q) override {
            m_stamp(q, GL_TIMESTAMP_EXT);
        }
        bool ready(uint32_t q) override {
            GLuint available = GL_FALSE;
            glGetQueryObjectuiv(q, GL_QUERY_RESULT_AVAILABLE, &available);
            return available != GL_FALSE;
        }
        uint64_t result(uint32_t q) override {
            GLuint64 ns = 0;
            m_result(q, GL_QUERY_RESULT, &ns);
            return ns;
        }
        bool disjoint() override {
            GLint value = 0;
            glGetIntegerv(GL_GPU_DISJOINT_EXT, &value);
            return value != 0;
        }
        int64_t nowNs() override {
            return std::chrono::duration_cast<std::chrono::nanoseconds>(std::chrono::steady_clock::now().time_since_epoch()).count();
        }

      private:
        PFNGLQUERYCOUNTEREXTPROC        m_stamp  = nullptr;
        PFNGLGETQUERYOBJECTUI64VEXTPROC m_result = nullptr;
        PFNGLGETQUERYIVEXTPROC          m_query  = nullptr;
    };
}
