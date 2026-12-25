#include "../../../src/quickshell/hdr/surface-admission.hpp"
#include <cassert>
#include <cmath>
using namespace mios::hdr;
int main() {
    SurfaceAdmission surface;
    Token first{1,11,"HDMI-A-1"};
    Request denied{};
    assert(surface.begin(first,denied)==Paint::SdrEncoded);
    auto regular=premultipliedThemeColor(surface.paint(),{0.5,0.25,1,0.5});
    assert(regular[0]==0.25 && regular[3]==0.5);
    Token second{2,11,"HDMI-A-1"};
    Request eligible{true,true,true,true,true};
    assert(surface.begin(second,eligible)==Paint::TransparentProbe);
    assert(premultipliedThemeColor(surface.paint(),{1,1,1,1})[3]==0);
    Evidence evidence{second,true,true,true,true,true,0.2,80,203,600};
    Evidence stale=evidence; stale.token=first;
    assert(surface.admit(stale)==Paint::TransparentProbe);
    assert(surface.admit(evidence)==Paint::LinearFp16);
    auto linear=premultipliedThemeColor(surface.paint(),{0.5,0.25,1,0.5});
    assert(std::abs(linear[0]-0.10702057)<1e-6 && linear[2]==0.5 && linear[3]==0.5);
    assert(surface.invalidate(second)==Paint::RecreateSdr);
    Token moved{3,11,"DP-1"};
    assert(surface.begin(moved,eligible)==Paint::TransparentProbe);
    assert(surface.admit(evidence)==Paint::TransparentProbe);
    evidence.token=moved; evidence.fp16Swapchain=false;
    assert(surface.admit(evidence)==Paint::RecreateSdr);
    Token next{4,12,"DP-1"};
    assert(surface.begin(next,eligible)==Paint::TransparentProbe);
    evidence.token=next; evidence.fp16Swapchain=true;
    evidence.outputReference=std::numeric_limits<double>::quiet_NaN();
    assert(surface.admit(evidence)==Paint::RecreateSdr);
}
