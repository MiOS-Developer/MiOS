# AI-hint: Build mios-pacing.so. `mios-gen build-hyprland-plugin --name mios-pacing` (inside podman-MiOS-DEV) passes
# the compositor SDK include path as INCLUDES and the GL/wayland link line as LIBS, matching the mios-wobbly and
# hyprbars Makefile contract; a hand build can use pkg-config. `make test` builds and runs the host tests of the
# frame gate (pacing.hpp), the capture guard's decision (capture_guard.hpp) and the GPU pass timer (gpu_timer.hpp); no
# compositor SDK needed. `make test-gl` runs the timer's GL calls on a headless context.
# AI-related: usr/share/mios/hyprland/plugins/mios-pacing/main.cpp, usr/share/mios/hyprland/plugins/mios-pacing/pacing.hpp, usr/share/mios/hyprland/plugins/mios-pacing/tests/pacing_test.cpp, usr/share/mios/mios.toml

ifeq ($(CXX),g++)
    EXTRA_FLAGS = -fno-gnu-unique
else
    EXTRA_FLAGS =
endif

CXXFLAGS ?= -O2
CXXFLAGS += -shared -fPIC -std=c++2b -Wall -Wno-c++11-narrowing
INCLUDES ?= `pkg-config --cflags pixman-1 libdrm hyprland libinput libudev wayland-server xkbcommon`
LIBS     ?= `pkg-config --libs egl glesv2`

SRC    = main.cpp
HDR    = pacing.hpp capture_guard.hpp gpu_timer.hpp gpu_timer_gl.hpp timeline.hpp
TARGET = mios-pacing.so
# Hypr3D finds the loaded plugin by this name to time its passes (mios_gpu_pass_enter), wherever it is installed
SONAME = -Wl,-soname,mios-pacing.so
# the test binary goes outside the tree, so a later plugin build never copies it in
TEST  ?= $(or $(TMPDIR),/tmp)/mios-pacing-test
GUARD_TEST ?= $(or $(TMPDIR),/tmp)/mios-capture-guard-test
TIMER_TEST ?= $(or $(TMPDIR),/tmp)/mios-gpu-timer-test
TIMELINE_TEST ?= $(or $(TMPDIR),/tmp)/mios-timeline-test
TIMER_GL_TEST ?= $(or $(TMPDIR),/tmp)/mios-gpu-timer-gl-test

all: $(TARGET)

$(TARGET): $(SRC) $(HDR)
	$(CXX) $(CXXFLAGS) $(LDFLAGS) $(SONAME) $(EXTRA_FLAGS) $(INCLUDES) $(SRC) -o $@ $(LIBS)

$(TEST): tests/pacing_test.cpp pacing.hpp
	$(CXX) -O2 -std=c++2b -Wall -Wextra tests/pacing_test.cpp -o $@

$(GUARD_TEST): tests/capture_guard_test.cpp capture_guard.hpp
	$(CXX) -O2 -std=c++2b -Wall -Wextra tests/capture_guard_test.cpp -o $@

$(TIMER_TEST): tests/gpu_timer_test.cpp gpu_timer.hpp
	$(CXX) -O2 -std=c++2b -Wall -Wextra tests/gpu_timer_test.cpp -o $@

$(TIMELINE_TEST): tests/timeline_test.cpp timeline.hpp
	$(CXX) -O2 -std=c++2b -Wall -Wextra tests/timeline_test.cpp -o $@

$(TIMER_GL_TEST): tests/gpu_timer_gl_test.cpp gpu_timer.hpp gpu_timer_gl.hpp
	$(CXX) -O2 -std=c++2b -Wall -Wextra tests/gpu_timer_gl_test.cpp -o $@ -lEGL -lGLESv2

test: $(TEST) $(GUARD_TEST) $(TIMER_TEST) $(TIMELINE_TEST)
	$(TEST)
	$(GUARD_TEST)
	$(TIMER_TEST)
	$(TIMELINE_TEST)

# the real GL calls on a headless context (a software driver is enough); needs the EGL and GLES development files
test-gl: $(TIMER_GL_TEST)
	$(TIMER_GL_TEST)

clean:
	rm -f ./$(TARGET) $(TEST) $(GUARD_TEST) $(TIMER_TEST) $(TIMELINE_TEST) $(TIMER_GL_TEST)

.PHONY: all clean test test-gl
