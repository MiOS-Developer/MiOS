// AI-hint: The GPU pass timer's real GL calls (gpu_timer_gl.hpp) on a headless EGL context: a heavy pass must read
//          longer than a light one, with no GL error and no wait. Skips (77) without EGL or the timer extension.
// AI-related: usr/share/mios/hyprland/plugins/mios-pacing/gpu_timer_gl.hpp, usr/share/mios/hyprland/plugins/mios-pacing/Makefile
#include "../gpu_timer_gl.hpp"

#include <EGL/eglext.h>

#include <cstdio>
#include <string>

static int skip(const char* why) {
    std::printf("SKIP gpu_timer_gl_test: %s\n", why);
    return 77;
}

static GLuint shader(GLenum type, const char* src) {
    const GLuint S = glCreateShader(type);
    glShaderSource(S, 1, &src, nullptr);
    glCompileShader(S);
    return S;
}

int main() {
    const auto DISPLAY = reinterpret_cast<PFNEGLGETPLATFORMDISPLAYEXTPROC>(eglGetProcAddress("eglGetPlatformDisplayEXT"));
    EGLDisplay dpy     = DISPLAY ? DISPLAY(EGL_PLATFORM_SURFACELESS_MESA, EGL_DEFAULT_DISPLAY, nullptr) : EGL_NO_DISPLAY;
    if (dpy == EGL_NO_DISPLAY || !eglInitialize(dpy, nullptr, nullptr))
        return skip("no surfaceless EGL display");
    eglBindAPI(EGL_OPENGL_ES_API);
    const EGLint ATTRS[] = {EGL_CONTEXT_MAJOR_VERSION, 3, EGL_CONTEXT_MINOR_VERSION, 2, EGL_NONE};
    EGLContext   ctx     = eglCreateContext(dpy, EGL_NO_CONFIG_KHR, EGL_NO_CONTEXT, ATTRS);
    if (ctx == EGL_NO_CONTEXT || !eglMakeCurrent(dpy, EGL_NO_SURFACE, EGL_NO_SURFACE, ctx))
        return skip("no GLES 3.2 context");
    std::printf("driver: %s\n", reinterpret_cast<const char*>(glGetString(GL_RENDERER)));

    MiosGpu::CGLBackend gl;
    MiosGpu::CTimer     timer{gl};
    if (!timer.prepare())
        return skip(std::string{timer.reason()}.c_str());

    GLuint tex = 0, fbo = 0, vao = 0;
    glGenTextures(1, &tex);
    glBindTexture(GL_TEXTURE_2D, tex);
    glTexStorage2D(GL_TEXTURE_2D, 1, GL_RGBA8, 512, 512);
    glGenFramebuffers(1, &fbo);
    glBindFramebuffer(GL_FRAMEBUFFER, fbo);
    glFramebufferTexture2D(GL_FRAMEBUFFER, GL_COLOR_ATTACHMENT0, GL_TEXTURE_2D, tex, 0);
    glViewport(0, 0, 512, 512);
    glGenVertexArrays(1, &vao);
    glBindVertexArray(vao);
    const GLuint PROG = glCreateProgram();
    glAttachShader(PROG, shader(GL_VERTEX_SHADER, "#version 320 es\nvoid main(){gl_Position=vec4(float(gl_VertexID&1)*4.-1.,float(gl_VertexID>>1)*4.-1.,0.,1.);}"));
    glAttachShader(PROG,
                   shader(GL_FRAGMENT_SHADER,
                          "#version 320 es\nprecision highp float;uniform int n;out vec4 c;void main(){float v=gl_FragCoord.x;for(int i=0;i<n;++i)v=sin(v)+cos(v);c=vec4(v);}"));
    glLinkProgram(PROG);
    glUseProgram(PROG);
    const GLint N = glGetUniformLocation(PROG, "n");

    for (int i = 0; i < 12; ++i) {
        timer.poll();
        timer.begin("TEST-1", MiosGpu::EKind::Render);
        {
            MiosGpu::CScope light{timer, MiosGpu::EPass::Compose};
            glUniform1i(N, 1);
            glDrawArrays(GL_TRIANGLES, 0, 3);
            MiosGpu::CScope heavy{timer, MiosGpu::EPass::RoomScene};
            glUniform1i(N, 200);
            glDrawArrays(GL_TRIANGLES, 0, 3);
        }
        timer.finish();
        glFlush();
    }
    glFinish(); // the test waits, the timer never does
    timer.poll();
    const GLenum ERR = glGetError();
    std::printf("%s\n%s\n", timer.summaryJson(true).c_str(), timer.outputJson("TEST-1", MiosGpu::EKind::Render).c_str());
    const auto* h    = timer.history("TEST-1", MiosGpu::EKind::Render);
    uint64_t    light = 0, heavy = 0;
    if (h && !h->empty()) { // the last frame: the first one also pays for compiling the shader
        light = h->back().gpuNs[static_cast<std::size_t>(MiosGpu::EPass::Compose)];
        heavy = h->back().gpuNs[static_cast<std::size_t>(MiosGpu::EPass::RoomScene)];
    }
    timer.release();
    const bool OK = ERR == GL_NO_ERROR && glGetError() == GL_NO_ERROR && timer.counters.accepted > 0 && heavy > light;
    std::printf("%s gpu_timer_gl_test: light %llu ns, heavy %llu ns, GL error 0x%x\n", OK ? "PASS" : "FAIL", static_cast<unsigned long long>(light),
                static_cast<unsigned long long>(heavy), ERR);
    return OK ? 0 : 1;
}
