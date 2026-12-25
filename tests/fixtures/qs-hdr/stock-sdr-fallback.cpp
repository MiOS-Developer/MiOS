#include "../../../src/quickshell/hdr/quickshell-window-candidate.hpp"
#include <QGuiApplication>
#include <cassert>
#include <cstdio>
int main(int argc, char **argv) {
    QGuiApplication app(argc, argv);
    QQuickWindow window;
    const auto originalFormat=window.requestedFormat();
    const auto originalHandle=window.handle();
    std::fprintf(stderr,"stock platform=%s screen=%d handle=%d backend=%d receiptAbi=%d\n",
        qPrintable(QGuiApplication::platformName()),int(window.screen()!=nullptr),int(originalHandle!=nullptr),
        int(QQuickWindow::graphicsApi()),app.property("_mios_wayland_hdr_receipt_abi").toInt());
    // Actual Quickshell adapter refuses stock/unpatched Qt before altering the surface.
    mios::hdr::QuickshellWindowCandidate candidate;
    assert(!candidate.prepare(&window,1,true,true,[](bool){assert(false);}));
    assert(window.requestedFormat()==originalFormat);
    assert(!window.property("_qt_sg_hdr_format").isValid());
    assert(window.handle()==originalHandle);
    // The low-level bridge also fails closed if called directly on any
    // already-created or otherwise ineligible QWindow.
    mios::hdr::QtNativeSurfaceBridge bridge;
    const auto paint=bridge.prepare(&window,1,true,true,true);
    std::fprintf(stderr,"direct bridge paint=%d\n",int(paint));
    assert(paint!=mios::hdr::Paint::LinearFp16 && paint!=mios::hdr::Paint::TransparentProbe);
    assert(window.requestedFormat()==originalFormat);
    assert(!window.property("_qt_sg_hdr_format").isValid());
}
