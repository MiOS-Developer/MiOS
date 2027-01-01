// AI-hint: Checks the white level of ordinary content on an HDR screen, which hyprland-sdr-white-level.patch adds: brightness, limits and refusals.
// AI-related: usr/share/mios/hyprland/patches/hyprland-sdr-white-level.patch, src/mios-rs/mios-tests/src/hyprland_and_3d/compositor.rs
#include "SDRWhiteLevel.hpp"
#include <cassert>
#include <cmath>
#include <limits>
using namespace NColorManagement;
int main() {
    assert(effectiveHDRSDRWhite(200,2,603,603)==400);
    assert(effectiveHDRSDRWhite(200,1,603,603)==200);
    assert(effectiveHDRSDRWhite(100,1.5,1000,750)==150);
    assert(effectiveHDRSDRWhite(200,2,1000,300)==299);
    assert(effectiveHDRSDRWhite(200,3,500,603)==499);
    assert(effectiveHDRSDRWhite(200,100000,603,603)==602);
    assert(effectiveHDRSDRWhite(.01f,.01f,603,603)==1);
    assert(!effectiveHDRSDRWhite(200,2,0,603));
    assert(!effectiveHDRSDRWhite(200,2,603,0));
    assert(!effectiveHDRSDRWhite(200,2,603,1));
    assert(!effectiveHDRSDRWhite(0,2,603,603));
    assert(!effectiveHDRSDRWhite(std::numeric_limits<float>::quiet_NaN(),2,603,603));
    assert(effectiveHDRSDRWhite(200,-1,603,603)==200);
    assert(effectiveHDRSDRWhite(200,std::numeric_limits<float>::infinity(),603,603)==200);
    assert(std::abs(scaledHDRSDRMinimum(.2f,200,400)-.4f)<1e-6);
    assert(scaledHDRSDRMinimum(1,0,400)==0);
    assert(scaledHDRSDRMinimum(-1,200,400)==0);
}
