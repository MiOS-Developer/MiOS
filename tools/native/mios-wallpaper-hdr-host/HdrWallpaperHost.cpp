// Proof-of-capability adapter for Qt 6.12+.
// Production integration must validate the compositor's ready image description
// before allowing HDR pixels. The bridge is intentionally not installed.
#include <QGuiApplication>
#include <QQmlApplicationEngine>
#include <QQmlContext>
#include <QQuickWindow>
#include <QColorSpace>
#include <QSurfaceFormat>
#include <QTimer>
#include <QPointer>
#include <QProcess>
#include <QJsonDocument>
#include <QJsonArray>
#include <QJsonObject>
#include <QScreen>
#include <rhi/qrhi.h>
#include <memory>
#include <cstdio>
#include <QThreadPool>
#include <QSet>
#include "HdrOutputMetadata.h"

class HdrBridge final : public QObject {
    Q_OBJECT
public:
    using QObject::QObject;
    Q_INVOKABLE bool prepare(QQuickWindow *window) { return prepareOutput(window,false); }
    Q_INVOKABLE bool prepareExtended(QQuickWindow *window) { return prepareOutput(window,true); }
    bool prepareOutput(QQuickWindow *window,bool allowLinear) {
        // Must run before show/create and after selecting the screen.
        if (!window || window->isVisible() || window->handle() ||
            QGuiApplication::platformName() != QStringLiteral("wayland") ||
            !window->screen()) return false;
        QProcess p;
        p.start(QStringLiteral("hyprctl"), {QStringLiteral("-j"), QStringLiteral("monitors")});
        if (!p.waitForFinished(500) || p.exitStatus()!=QProcess::NormalExit || p.exitCode()!=0) {
            p.kill(); return false;
        }
        const auto monitors=QJsonDocument::fromJson(p.readAllStandardOutput()).array();
        for (const auto &entry: monitors) {
            const auto m=entry.toObject();
            if (m.value("name").toString()!=window->screen()->name()) continue;
            if (m.value("colorManagementPreset").toString()!=QStringLiteral("hdr") ||
                !m.value("hardwareDetails").toObject().value("hdr").toBool() ||
                !m.value("hardwareDetails").toObject().value("bt2020").toBool()) return false;
            const auto metadata=queryHdrOutput(window->screen()->name());
            if (!metadata.valid) return false;
            // Qt owns image-description creation for its own surface. No duplicate
            // wp_color_management_surface object is created by this candidate.
            QSurfaceFormat fmt=window->format();
            const bool linear=allowLinear && metadata.extendedLinear;
            const int bits=linear?16:10;
            fmt.setColorSpace(QColorSpace(linear?QColorSpace::SRgbLinear:QColorSpace::Bt2100Pq));
            fmt.setRedBufferSize(bits); fmt.setGreenBufferSize(bits); fmt.setBlueBufferSize(bits);
            window->setFormat(fmt);
            window->setProperty("_qt_sg_hdr_format", linear?QStringLiteral("scrgb"):QStringLiteral("hdr10"));
            // Keep the candidate output black until actual RHI negotiation. The
            // full app must still gate HDR content on Wayland description-ready
            // + set_image_description evidence for this exact surface.
            QPointer<QQuickWindow> safe(window);
            auto once=std::make_shared<bool>(false);
            QObject::connect(window,&QQuickWindow::afterRendering,window,[this,safe,once,metadata,linear] {
                if (!safe || *once) return;
                if (auto *sc=safe->swapChain()) {
                    *once=true;
                    const auto wanted=linear?QRhiSwapChain::HDRExtendedSrgbLinear:QRhiSwapChain::HDR10;
                    const bool actual=sc->format()==wanted && sc->isFormatSupported(wanted);
                    QMetaObject::invokeMethod(this,[this,safe,actual,metadata,linear]{
                        if (!safe || !safe->screen() || !safe->handle()) return;
                        const bool formatMatches=safe->format().colorSpace()==QColorSpace(linear?QColorSpace::SRgbLinear:QColorSpace::Bt2100Pq);
                        const bool ready=actual&&formatMatches;
                        if (!ready && linear && safe->isVisible()) {
                            // Recreate while still black. Never put PQ values on a linear surface.
                            safe->setVisible(false);
                            safe->releaseResources();
                            safe->destroy();
                            if (prepare(safe.data())) {
                                safe->setVisible(true);
                                return;
                            }
                        }
                        if(ready && linear) emit linearReady(safe);
                        std::fprintf(stderr,"mios-hdr-output: %s actualHdr10=%d formatPq=%d actualScRGB=%d reference=%.2f peak=%.2f\n",
                            qPrintable(safe->screen()?safe->screen()->name():QString()),int(actual&&!linear),int(formatMatches&&!linear),int(ready&&linear),metadata.referenceNits,metadata.peakNits);
                        std::fflush(stderr);
                        emit swapchainChecked(safe,ready,metadata.referenceNits,metadata.peakNits);
                    },Qt::QueuedConnection);
                }
            },Qt::DirectConnection);
            return true;
        }
        return false;
    }
    Q_INVOKABLE void revalidate(QQuickWindow *window,double reference,double peak) {
        if (!window || !window->screen() || pendingChecks.contains(window)) return;
        const QString name=window->screen()->name();
        QPointer<QQuickWindow> safe(window);
        QPointer<HdrBridge> self(this);
        pendingChecks.insert(window);
        QThreadPool::globalInstance()->start([safe,self,window,name,reference,peak]{
            const auto m=queryHdrOutput(name);
            if (!self) return;
            QMetaObject::invokeMethod(self,[safe,self,window,name,m,reference,peak]{
                if (!self) return;
                self->pendingChecks.remove(window);
                if (!safe) return;
                const bool valid=safe->screen() && safe->screen()->name()==name &&
                    m.valid && m.referenceNits==reference && m.peakNits==peak;
                emit self->metadataRechecked(safe,valid);
            },Qt::QueuedConnection);
        });
    }
    // Called only when the candidate window has remained black. Reset the
    // actual native surface, not merely the shader code values: SDR pixel
    // values must never be emitted onto a PQ-tagged surface.
    Q_INVOKABLE void fallback(QQuickWindow *window) {
        if (!window) return;
        window->setVisible(false);
        window->releaseResources();
        window->destroy();
        window->setProperty("_qt_sg_hdr_format", QString());
        QSurfaceFormat format;
        window->setFormat(format);
        window->setVisible(true);
    }
signals:
    void linearReady(QQuickWindow *window);
    void swapchainChecked(QQuickWindow *window,bool ready,double referenceNits,double peakNits);
    void metadataRechecked(QQuickWindow *window,bool valid);
private:
    QSet<QQuickWindow*> pendingChecks;
};
int main(int argc,char **argv) {
    if (argc<2) return 2;
    qunsetenv("QSG_RHI_HDR"); // per-window private Qt request, no global override
    QQuickWindow::setGraphicsApi(QSGRendererInterface::Vulkan);
    QGuiApplication app(argc,argv);
    QQmlApplicationEngine engine;
    HdrBridge bridge;
    engine.rootContext()->setContextProperty("hdrBridge",&bridge);
    engine.load(QUrl::fromLocalFile(QString::fromLocal8Bit(argv[1])));
    if(engine.rootObjects().isEmpty()) return 3;
    return app.exec();
}
#include "HdrWallpaperHost.moc"
