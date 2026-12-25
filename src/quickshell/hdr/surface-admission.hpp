// MiOS native shell HDR state contract. The platform adapter supplies
// evidence from its own QtWayland surface generation, never from QML flags.
#pragma once

#include <array>
#include <cmath>
#include <cstdint>
#include <limits>
#include <string>
#include <utility>

namespace mios::hdr {

enum class Paint { SdrEncoded, TransparentProbe, LinearFp16, RecreateSdr };
struct Token {
    std::uint64_t epoch = 0;
    std::uintptr_t surface = 0;
    std::string output;
    bool operator==(const Token& other) const {
        return epoch == other.epoch && surface == other.surface && output == other.output;
    }
};

struct Request {
    // No existing shell window is linear-authoring-eligible by default.
    bool explicitlyLinearAuthored = false;
    bool vulkan = false;
    bool outputHdrVerified = false;
    bool nativeDescriptionReceiptAvailable = false;
    bool noGlobalOverride = false;
};

struct Evidence {
    Token token;
    bool readyAndAssignedLinearSrgb = false;
    bool imageDescriptionCommitted = false;
    bool fp16Swapchain = false;
    bool premultipliedAlpha = false;
    bool alphaBearingImagePresented = false;
    // From actual negotiated input description / preferred output feedback.
    double inputMinimum = 0.0;
    double inputReference = 0.0;
    double outputReference = 0.0;
    double outputMaximum = 0.0;
};

class SurfaceAdmission {
public:
    Paint begin(Token token, const Request& request) {
        // Epochs are monotonic within this object; a stale asynchronous ready
        // receipt must never activate a different surface/output or reload.
        if (token.epoch <= mToken.epoch || token.surface == 0 || token.output.empty()) {
            mPaint = Paint::RecreateSdr;
            return mPaint;
        }
        mToken = std::move(token);
        mPaint = request.explicitlyLinearAuthored && request.vulkan && request.outputHdrVerified &&
                 request.nativeDescriptionReceiptAvailable && request.noGlobalOverride
                 ? Paint::TransparentProbe : Paint::SdrEncoded;
        return mPaint;
    }

    Paint admit(const Evidence& evidence) {
        if (!(evidence.token == mToken) || mPaint != Paint::TransparentProbe)
            return mPaint; // stale evidence never mutates current generation
        const bool luminance = std::isfinite(evidence.inputMinimum) &&
            std::isfinite(evidence.inputReference) && std::isfinite(evidence.outputReference) &&
            std::isfinite(evidence.outputMaximum) && evidence.inputMinimum >= 0.0 &&
            evidence.inputReference > evidence.inputMinimum && evidence.outputReference > 0.0 &&
            evidence.outputMaximum >= evidence.outputReference;
        if (evidence.readyAndAssignedLinearSrgb && evidence.imageDescriptionCommitted &&
            evidence.fp16Swapchain && evidence.premultipliedAlpha &&
            evidence.alphaBearingImagePresented && luminance)
            mPaint = Paint::LinearFp16;
        else
            // Cannot paint sRGB bytes into a surface whose FP16 request may
            // already have set a linear image description. Recreate SDR first.
            mPaint = Paint::RecreateSdr;
        return mPaint;
    }

    Paint invalidate(const Token& token) {
        if (token == mToken)
            mPaint = mPaint == Paint::SdrEncoded ? Paint::SdrEncoded : Paint::RecreateSdr;
        return mPaint;
    }
    Paint paint() const { return mPaint; }

private:
    Token mToken;
    Paint mPaint = Paint::SdrEncoded;
};

inline double srgbToLinear(double c) {
    return c <= 0.04045 ? c / 12.92 : std::pow((c + 0.055) / 1.055, 2.4);
}

// Theme colors are encoded sRGB. Alpha is coverage, not radiance; decode
// RGB before multiplication and never apply a display-based white boost again.
// The compositor anchors the input image description's reference white.
inline std::array<double,4> premultipliedThemeColor(Paint paint, std::array<double,4> c) {
    if (paint == Paint::TransparentProbe || paint == Paint::RecreateSdr) return {};
    if (paint == Paint::LinearFp16)
        for (int i=0; i<3; ++i) c[i]=srgbToLinear(c[i]);
    for (int i=0; i<3; ++i) c[i]*=c[3];
    return c;
}

} // namespace mios::hdr
