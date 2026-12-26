// QObject-owned opt-in adapter for ProxyWindowBase's new platform window.
// This is not enabled in the installed Quickshell package.
#pragma once
#include "wayland-surface-observer.hpp"
#include <QDynamicPropertyChangeEvent>
#include <QJsonArray>
#include <QJsonDocument>
#include <QJsonObject>
#include <QProcess>
#include <QTimer>
#include <memory>

namespace mios::hdr {

class QuickshellWindowCandidate : public QObject {
public:
    using Ready=std::function<void(bool)>;
    explicit QuickshellWindowCandidate(QObject* parent=nullptr):QObject(parent) {
        mDeadline.setSingleShot(true);
        connect(&mDeadline,&QTimer::timeout,this,[this] {notify(false);});
        mPoll.setInterval(50);
        connect(&mPoll,&QTimer::timeout,this,[this] {tryObserver();});
    }
    ~QuickshellWindowCandidate() override {
        mPoll.stop();
        mDeadline.stop();
        QObject::disconnect(mRenderConnection);
        if (mWindow) { mWindow->removeEventFilter(this); QObject::disconnect(mWindow,nullptr,this,nullptr); }
        mObserver.reset();
    }

    static bool outputHdrVerified(QScreen* screen) {
        if (!screen) return false;
        QProcess p;
        p.start(QStringLiteral("hyprctl"),{QStringLiteral("-j"),QStringLiteral("monitors")});
        if (!p.waitForFinished(500) || p.exitCode()!=0 || p.exitStatus()!=QProcess::NormalExit) {
            p.kill();
            return false;
        }
        const auto monitors=QJsonDocument::fromJson(p.readAllStandardOutput()).array();
        for (const auto entry:monitors) {
            auto m=entry.toObject();
            if (m.value("name").toString()!=screen->name()) continue;
            auto hardware=m.value("hardwareDetails").toObject();
            return m.value("colorManagementPreset").toString()==QStringLiteral("hdr") &&
                   hardware.value("hdr").toBool() && hardware.value("bt2020").toBool();
        }
        return false;
    }

    bool prepare(QQuickWindow* window,std::uint64_t generation,bool permission,bool linearAuthored,Ready notifyResult) {
        if (!permission || !linearAuthored || !window || !window->screen()) return false;
        // Do not probe every normal 8-bit window.
        auto* app=QCoreApplication::instance();
        if (!app || app->property("_mios_wayland_hdr_receipt_abi").toInt()!=1 ||
            QQuickWindow::graphicsApi()!=QSGRendererInterface::Vulkan ||
            !qEnvironmentVariableIsEmpty("QSG_RHI_HDR")) return false;
        if (mBridge.prepare(window,generation,permission,linearAuthored,outputHdrVerified(window->screen()))
             != Paint::TransparentProbe) return false;
        mWindow=window;
        window->installEventFilter(this);
        mNotify=std::move(notifyResult);
        const Token token=mBridge.token();
        // Capture one RHI observation while the actual render-thread swapchain
        // exists, then return the immutable result to the GUI thread.
        QPointer<QuickshellWindowCandidate> guiGuard(this);
        // Render-thread callback belongs to the rendering window, not the
        // potentially reloaded/destroyed candidate. Dereference its weak
        // pointer only inside the queued GUI-thread callback.
        mRenderConnection=connect(window,&QQuickWindow::afterRendering,window,[window,token,guiGuard] {
            auto rhi=QtNativeSurfaceBridge::inspectRhi(window,token);
            QMetaObject::invokeMethod(window,[guiGuard,rhi] {
                auto* self=guiGuard.data();
                if (!self || self->mFinished || !(rhi.token==self->mBridge.token())) return;
                self->mRhi=rhi;
                self->mSawRhi=true;
                self->tryObserver();
            },Qt::QueuedConnection);
        },Qt::DirectConnection);
        connect(window,&QWindow::screenChanged,this,[this]{notify(false);});
        connect(window,&QWindow::widthChanged,this,[this]{ if (mSawRhi) notify(false); });
        connect(window,&QWindow::heightChanged,this,[this]{ if (mSawRhi) notify(false); });
        connect(window,&QWindow::visibilityChanged,this,[this](QWindow::Visibility visibility){
            if (visibility==QWindow::Hidden && mActive) notify(false);
        });
        connect(window,&QQuickWindow::sceneGraphInvalidated,this,[this]{notify(false);},Qt::QueuedConnection);
        mDeadline.start(5000);
        mPoll.start();
        return true;
    }

    bool active() const { return mActive; }

protected:
    bool eventFilter(QObject* watched,QEvent* event) override {
        if (watched==mWindow && event->type()==QEvent::DynamicPropertyChange && mActive) {
            auto* property=static_cast<QDynamicPropertyChangeEvent*>(event);
            if (property->propertyName()=="_mios_wayland_hdr_epoch") notify(false);
        }
        return QObject::eventFilter(watched,event);
    }
private:
    void tryObserver() {
        if (!mWindow || mFinished || !mSawRhi || mObserver) return;
        if (!mRhi.fp16 || !mRhi.premult) {notify(false);return;}
        auto* app=QCoreApplication::instance();
        if (!app || mWindow->property("_mios_wayland_hdr_epoch").toULongLong()==0 ||
            mWindow->property("_mios_wayland_hdr_assigned_epoch").toULongLong()!=
              mWindow->property("_mios_wayland_hdr_epoch").toULongLong()) return;
        // Globals survive per-window reload. Their Qt extension registration
        // is asynchronous; wait for active status without blocking the GUI.
        static QPointer<ColorFeedbackGlobal> colors;
        static QPointer<PresentationGlobal> presentations;
        if (!colors) { colors=new ColorFeedbackGlobal(); colors->setParent(app); }
        if (!presentations) { presentations=new PresentationGlobal(); presentations->setParent(app); }
        if (!colors->isActive() || !presentations->isActive()) return;
        mObserver=std::make_unique<WaylandSurfaceObserver>();
        if (!mObserver->start(mWindow,mBridge.token(),*colors,*presentations,
            [this](const NativeObservation& observation) {
                notify(mBridge.admit(observation,mRhi)==Paint::LinearFp16);
            },[this]{notify(false);})) {
            mObserver.reset();
        }
    }

    void notify(bool active) {
        if (mFinished && (!mActive || active)) return;
        mFinished=true;
        mActive=active;
        mPoll.stop();
        mDeadline.stop();
        if (!active) {
            mBridge.invalidate();
            if (mWindow) mWindow->contentItem()->setOpacity(0.0);
        }
        // Callback can replace the window and destroy this object. Queue it on
        // the owning proxy rather than deleting an observer in its wire callback.
        auto* owner=parent();
        const auto callback=mNotify;
        if (owner && callback)
            QMetaObject::invokeMethod(owner,[callback,active]{callback(active);},Qt::QueuedConnection);
    }

    QPointer<QQuickWindow> mWindow;
    QtNativeSurfaceBridge mBridge;
    RhiObservation mRhi;
    Ready mNotify;
    QTimer mPoll,mDeadline;
    QMetaObject::Connection mRenderConnection;
    std::unique_ptr<WaylandSurfaceObserver> mObserver;
    bool mFinished=false,mSawRhi=false,mActive=false;
};

} // namespace mios::hdr
