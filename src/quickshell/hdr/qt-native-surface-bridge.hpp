// Native adapter for a dedicated linear-authored Quickshell surface.
// The output/presentation observer must be bound to the SAME native surface.
// This class does not create or duplicate wp_color_management_surface objects.
#pragma once
#include "surface-admission.hpp"
#include <QColorSpace>
#include <QCoreApplication>
#include <QPointer>
#include <QQuickItem>
#include <QQuickWindow>
#include <QScreen>
#include <QSurfaceFormat>
#include <QVariant>
#include <rhi/qrhi.h>

namespace mios::hdr {

struct NativeObservation {
    Token token;
    qulonglong waylandEpoch = 0;
    // Observer has bound normal wp_presentation + preferred-image feedback on
    // the same Qt-created wl_surface; not merely a generic output capability.
    bool sameSurfaceDescriptionCommitted = false;
    bool sameSurfaceAlphaImagePresented = false;
    double inputMinimum = 0.0;
    double inputReference = 0.0;
    double outputReference = 0.0;
    double outputMaximum = 0.0;
};

struct RhiObservation {
    Token token;
    bool fp16 = false;
    bool premult = false;
};

class QtNativeSurfaceBridge {
public:
    Paint prepare(QQuickWindow* window, std::uint64_t epoch, bool ssotOptIn,
                  bool wholeSceneLinearAuthored, bool selectedOutputHdrVerified) {
        if (!window || window->isVisible() || window->handle() || !window->screen())
            return Paint::RecreateSdr;
        mWindow = window;
        mToken = {epoch,reinterpret_cast<std::uintptr_t>(window),window->screen()->name().toStdString()};
        const auto* app=QCoreApplication::instance();
        Request request{
            ssotOptIn && wholeSceneLinearAuthored,
            QQuickWindow::graphicsApi()==QSGRendererInterface::Vulkan,
            selectedOutputHdrVerified,
            app && app->property("_mios_wayland_hdr_receipt_abi").toInt()==1,
            qEnvironmentVariableIsEmpty("QSG_RHI_HDR")
        };
        const Paint paint=mAdmission.begin(mToken,request);
        if (paint==Paint::TransparentProbe) {
            auto f=window->format();
            f.setColorSpace(QColorSpace(QColorSpace::SRgbLinear));
            f.setRedBufferSize(16);
            f.setGreenBufferSize(16);
            f.setBlueBufferSize(16);
            f.setAlphaBufferSize(16);
            window->setFormat(f);
            window->setProperty("_mios_wayland_hdr_receipt_requested",true);
            window->setProperty("_qt_sg_hdr_format",QStringLiteral("scrgb"));
            // Candidate must not paint an unnegotiated scene. The owning
            // ProxyWindowBase restores content only after admission succeeds.
            window->setColor(Qt::transparent);
            window->contentItem()->setOpacity(0.0);
        }
        return paint;
    }

    // Call on the rendering thread while swapChain() is valid. Deliver this
    // value back to the GUI thread tagged with the same Token.
    static RhiObservation inspectRhi(QQuickWindow* window,const Token& token) {
        if (!window || reinterpret_cast<std::uintptr_t>(window)!=token.surface) return {};
        auto* sc=window->swapChain();
        if (!sc) return {};
        return {
            token, sc->format()==QRhiSwapChain::HDRExtendedSrgbLinear &&
                sc->isFormatSupported(QRhiSwapChain::HDRExtendedSrgbLinear),
            sc->flags().testFlag(QRhiSwapChain::SurfaceHasPreMulAlpha)
        };
    }

    // GUI thread only. A native preferred-output/presentation observer must
    // provide the exact surface/epoch observation. No QML-supplied flags.
    Paint admit(const NativeObservation& observation,const RhiObservation& rhi) {
        if (!mWindow || !(observation.token == mToken) || !(rhi.token == mToken))
            return mAdmission.paint();
        if (!mWindow->screen() || mWindow->screen()->name().toStdString()!=mToken.output)
            return mAdmission.invalidate(mToken);
        const auto nativeEpoch=mWindow->property("_mios_wayland_hdr_epoch").toULongLong();
        const auto assigned=mWindow->property("_mios_wayland_hdr_assigned_epoch").toULongLong();
        const bool exact=nativeEpoch!=0 && assigned==nativeEpoch && observation.waylandEpoch==nativeEpoch;
        Evidence evidence{mToken,exact,exact&&observation.sameSurfaceDescriptionCommitted,
            rhi.fp16,rhi.premult,exact&&observation.sameSurfaceAlphaImagePresented,
            observation.inputMinimum,observation.inputReference,observation.outputReference,
            observation.outputMaximum};
        return mAdmission.admit(evidence);
    }

    Paint invalidate() { return mAdmission.invalidate(mToken); }
    const Token& token() const { return mToken; }
    Paint paint() const { return mAdmission.paint(); }
private:
    QPointer<QQuickWindow> mWindow;
    Token mToken;
    SurfaceAdmission mAdmission;
};

} // namespace mios::hdr
