// Isolated capability probe, not a production shell or an installed program.
#include <QGuiApplication>
#include <QQmlApplicationEngine>
#include <QQmlContext>
#include <QQuickWindow>
#include <QColorSpace>
#include <QSurfaceFormat>
#include <QPointer>
#include <QScreen>
#include <rhi/qrhi.h>
#include <atomic>
#include <cstdio>
#include <memory>

class Fp16Bridge final : public QObject {
    Q_OBJECT
public:
    using QObject::QObject;
    Q_INVOKABLE bool prepare(QQuickWindow *window) {
        if (!window || window->isVisible() || window->handle() ||
            QGuiApplication::platformName() != QStringLiteral("wayland") ||
            !window->screen()) return false;
        // Qt owns the surface description. Do not create a second protocol
        // color-management surface object or claim successful negotiation here.
        QSurfaceFormat fmt=window->format();
        fmt.setColorSpace(QColorSpace(QColorSpace::SRgbLinear));
        fmt.setRedBufferSize(16);
        fmt.setGreenBufferSize(16);
        fmt.setBlueBufferSize(16);
        fmt.setAlphaBufferSize(16);
        window->setFormat(fmt);
        window->setProperty("_qt_sg_hdr_format",QStringLiteral("scrgb"));
        QPointer<QQuickWindow> safe(window);
        auto once=std::make_shared<std::atomic_bool>(false);
        QObject::connect(window,&QQuickWindow::afterRendering,window,[this,safe,once] {
            if (!safe || once->load()) return;
            auto *sc=safe->swapChain();
            if (!sc) return;
            once->store(true);
            const bool supported=sc->isFormatSupported(QRhiSwapChain::HDRExtendedSrgbLinear);
            const bool format=sc->format()==QRhiSwapChain::HDRExtendedSrgbLinear;
            const bool premul=sc->flags().testFlag(QRhiSwapChain::SurfaceHasPreMulAlpha);
            std::fprintf(stderr,"MIOS_FP16_RHI actual=%d supported=%d premul=%d\n",
                         int(format),int(supported),int(premul));
            std::fflush(stderr);
            QMetaObject::invokeMethod(this,[this,safe,format,supported,premul] {
                if (safe) emit swapchainChecked(safe,format&&supported&&premul);
            },Qt::QueuedConnection);
        },Qt::DirectConnection);
        return true;
    }
signals:
    void swapchainChecked(QQuickWindow *window,bool accepted);
};
int main(int argc,char **argv) {
    if (argc != 2) return 2;
    // Scope backend selection to this disposable process. Production QS remains SDR.
    qunsetenv("QSG_RHI_HDR");
    QQuickWindow::setGraphicsApi(QSGRendererInterface::Vulkan);
    QQuickWindow::setDefaultAlphaBuffer(true);
    QGuiApplication app(argc,argv);
    QQmlApplicationEngine engine;
    Fp16Bridge bridge;
    engine.rootContext()->setContextProperty("fp16Bridge",&bridge);
    engine.load(QUrl::fromLocalFile(QString::fromLocal8Bit(argv[1])));
    return engine.rootObjects().isEmpty()?3:app.exec();
}
#include "Fp16Bridge.moc"
