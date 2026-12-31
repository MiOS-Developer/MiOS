// Same-connection, read-only native preferred description/presentation observer.
// Header requires client headers generated from official Wayland protocols.
#pragma once

#include "qt-native-surface-bridge.hpp"
#include <QWaylandClientExtension>
#include <QTimer>
#include <QtGui/qscreen_platform.h>
#include <QtWaylandClient/private/qwaylandwindow_p.h>
#include <functional>
#include <unistd.h>
#include "color-management-v1-client.h"
#include "presentation-time-client.h"

namespace mios::hdr {

// Use Qt's existing registry dispatch. No wl_display_roundtrip(), no separate
// display connection, and no wp_color_manager.get_surface() (Qt owns it).
class ColorFeedbackGlobal : public QWaylandClientExtension {
public:
    ColorFeedbackGlobal() : QWaylandClientExtension(1) {}
    ~ColorFeedbackGlobal() override { if (manager) wp_color_manager_v1_destroy(manager); }
    const wl_interface* extensionInterface() const override { return &wp_color_manager_v1_interface; }
    void bind(wl_registry* registry,int id,int version) override {
        if (manager) wp_color_manager_v1_destroy(manager);
        manager=static_cast<wp_color_manager_v1*>(wl_registry_bind(registry,id,extensionInterface(),std::min(version,1)));
        static const wp_color_manager_v1_listener listener{
            [](void*,wp_color_manager_v1*,uint32_t){},
            [](void*,wp_color_manager_v1*,uint32_t){},
            [](void*,wp_color_manager_v1*,uint32_t){},
            [](void*,wp_color_manager_v1*,uint32_t){},
            [](void*,wp_color_manager_v1*){}
        };
        wp_color_manager_v1_add_listener(manager,&listener,this);
    }
    wp_color_manager_v1* manager=nullptr;
};

class PresentationGlobal : public QWaylandClientExtension {
public:
    PresentationGlobal() : QWaylandClientExtension(1) {}
    ~PresentationGlobal() override { if (manager) wp_presentation_destroy(manager); }
    const wl_interface* extensionInterface() const override { return &wp_presentation_interface; }
    void bind(wl_registry* registry,int id,int version) override {
        if (manager) wp_presentation_destroy(manager);
        manager=static_cast<wp_presentation*>(wl_registry_bind(registry,id,extensionInterface(),std::min(version,1)));
        static const wp_presentation_listener listener{[](void*,wp_presentation*,uint32_t){}};
        wp_presentation_add_listener(manager,&listener,this);
    }
    wp_presentation* manager=nullptr;
};

// GUI-thread owned, one instance per pending surface generation. The owner
// invalidates on screen/resize/scenegraph error and destroys this observer
// before disowning the QQuickWindow or replacing its native platform surface.
class WaylandSurfaceObserver {
public:
    using Completion=std::function<void(const NativeObservation&)>;
    using Invalidation=std::function<void()>;
    WaylandSurfaceObserver() {
        mTimeout.setSingleShot(true);
        QObject::connect(&mTimeout,&QTimer::timeout,&mTimeout,[this] { fail(); });
    }
    ~WaylandSurfaceObserver() {
        mTimeout.stop();
        if (mPresentation) wp_presentation_feedback_destroy(mPresentation);
        if (mInfo) wp_image_description_info_v1_destroy(mInfo);
        if (mDescription) wp_image_description_v1_destroy(mDescription);
        if (mFeedback) wp_color_management_surface_feedback_v1_destroy(mFeedback);
    }

    bool start(QQuickWindow* window,Token token,ColorFeedbackGlobal& colors,
               PresentationGlobal& presentations, Completion completion,Invalidation invalidation) {
        if (mFeedback || !window || !window->screen() || !colors.isActive() ||
            !presentations.isActive() || !colors.manager || !presentations.manager ||
            token.surface != reinterpret_cast<std::uintptr_t>(window) ||
            token.output != window->screen()->name().toStdString()) return false;
        auto* platform=dynamic_cast<QtWaylandClient::QWaylandWindow*>(window->handle());
        auto* screen=window->screen()->nativeInterface<QNativeInterface::QWaylandScreen>();
        if (!platform || !platform->wlSurface() || !screen || !screen->output()) return false;
        const auto epoch=window->property("_mios_wayland_hdr_epoch").toULongLong();
        if (!epoch || window->property("_mios_wayland_hdr_assigned_epoch").toULongLong()!=epoch) return false;
        mWindow=window;
        mExpectedOutput=screen->output();
        mObservation.token=std::move(token);
        mObservation.waylandEpoch=epoch;
        // Exact QtBase6.12.1 linear-sRGB parametric description, verified in
        // native wire proof: no set_luminances, protocol default 0.2/80.
        // Preferred destination reference and target peak are queried below.
        mObservation.inputMinimum=0.2;
        mObservation.inputReference=80.0;
        mCompletion=std::move(completion);
        mInvalidation=std::move(invalidation);
        mFeedback=wp_color_manager_v1_get_surface_feedback(colors.manager,platform->wlSurface());
        static const wp_color_management_surface_feedback_v1_listener feedbackListener{
            [](void* data,wp_color_management_surface_feedback_v1*,uint32_t) { static_cast<WaylandSurfaceObserver*>(data)->fail(); },
            [](void* data,wp_color_management_surface_feedback_v1*,uint32_t,uint32_t) { static_cast<WaylandSurfaceObserver*>(data)->fail(); }
        };
        wp_color_management_surface_feedback_v1_add_listener(mFeedback,&feedbackListener,this);
        mDescription=wp_color_management_surface_feedback_v1_get_preferred(mFeedback);
        static const wp_image_description_v1_listener descriptionListener{
            [](void* data,wp_image_description_v1*,uint32_t,const char*) { static_cast<WaylandSurfaceObserver*>(data)->fail(); },
            [](void* data,wp_image_description_v1*,uint32_t) { static_cast<WaylandSurfaceObserver*>(data)->readDescription(); },
            [](void* data,wp_image_description_v1*,uint32_t,uint32_t) { static_cast<WaylandSurfaceObserver*>(data)->readDescription(); }
        };
        wp_image_description_v1_add_listener(mDescription,&descriptionListener,this);
        // Request presentation on this same wl_surface AFTER Qt's actual
        // assignment. The next transparent probe commit carries the state.
        mPresentation=wp_presentation_feedback(presentations.manager,platform->wlSurface());
        static const wp_presentation_feedback_listener presentationListener{
            [](void* data,struct wp_presentation_feedback*,wl_output* output) {
                auto* self=static_cast<WaylandSurfaceObserver*>(data);
                if (output==self->mExpectedOutput) self->mOutputMatched=true;
            },
            [](void* data,struct wp_presentation_feedback* feedback,uint32_t,uint32_t,uint32_t,uint32_t,uint32_t,uint32_t,uint32_t) {
                auto* self=static_cast<WaylandSurfaceObserver*>(data);
                wp_presentation_feedback_destroy(feedback);
                self->mPresentation=nullptr;
                if (!self->mOutputMatched) { self->fail(); return; }
                self->mPresented=true;
                self->finish();
            },
            [](void* data,struct wp_presentation_feedback* feedback) {
                auto* self=static_cast<WaylandSurfaceObserver*>(data);
                wp_presentation_feedback_destroy(feedback);
                self->mPresentation=nullptr;
                self->fail();
            }
        };
        wp_presentation_feedback_add_listener(mPresentation,&presentationListener,this);
        mTimeout.start(2500);
        window->requestUpdate();
        return true;
    }

private:
    void readDescription() {
        if (mFailed || !mDescription || mInfo) return;
        mInfo=wp_image_description_v1_get_information(mDescription);
        static const wp_image_description_info_v1_listener infoListener{
            [](void* data,wp_image_description_info_v1* info) {
                auto* self=static_cast<WaylandSurfaceObserver*>(data);
                wp_image_description_info_v1_destroy(info);
                self->mInfo=nullptr;
                self->mDescriptionDone=true;
                self->finish();
            },
            [](void* data,wp_image_description_info_v1*,int32_t fd,uint32_t) {
                close(fd); static_cast<WaylandSurfaceObserver*>(data)->fail();
            },
            [](void*,wp_image_description_info_v1*,int32_t,int32_t,int32_t,int32_t,int32_t,int32_t,int32_t,int32_t){},
            [](void*,wp_image_description_info_v1*,uint32_t){},
            [](void*,wp_image_description_info_v1*,uint32_t){},
            [](void*,wp_image_description_info_v1*,uint32_t){},
            [](void* data,wp_image_description_info_v1*,uint32_t,uint32_t,uint32_t ref) {
                static_cast<WaylandSurfaceObserver*>(data)->mObservation.outputReference=ref;
            },
            [](void*,wp_image_description_info_v1*,int32_t,int32_t,int32_t,int32_t,int32_t,int32_t,int32_t,int32_t){},
            [](void* data,wp_image_description_info_v1*,uint32_t,uint32_t max) {
                static_cast<WaylandSurfaceObserver*>(data)->mObservation.outputMaximum=max;
            },
            [](void*,wp_image_description_info_v1*,uint32_t){},
            [](void*,wp_image_description_info_v1*,uint32_t){}
        };
        wp_image_description_info_v1_add_listener(mInfo,&infoListener,this);
    }
    void finish() {
        if (mFailed || mCompleted || !mDescriptionDone || !mPresented) return;
        if (!mWindow || !mWindow->screen() || mWindow->screen()->name().toStdString()!=mObservation.token.output ||
            mWindow->property("_mios_wayland_hdr_epoch").toULongLong()!=mObservation.waylandEpoch ||
            mWindow->property("_mios_wayland_hdr_assigned_epoch").toULongLong()!=mObservation.waylandEpoch) {
            fail(); return;
        }
        mObservation.sameSurfaceDescriptionCommitted=true;
        mObservation.sameSurfaceAlphaImagePresented=true; // actual FP16/alpha RHI separately required by gate
        mCompleted=true;
        mTimeout.stop();
        auto callback=mCompletion;
        auto observation=mObservation;
        if (callback) callback(observation);
    }
    void fail() {
        if (mFailed) return;
        mFailed=true;
        mTimeout.stop();
        auto callback=mInvalidation;
        if (callback) callback();
    }

    QTimer mTimeout;
    QPointer<QQuickWindow> mWindow;
    wl_output* mExpectedOutput=nullptr;
    wp_color_management_surface_feedback_v1* mFeedback=nullptr;
    wp_image_description_v1* mDescription=nullptr;
    wp_image_description_info_v1* mInfo=nullptr;
    struct wp_presentation_feedback* mPresentation=nullptr;
    NativeObservation mObservation;
    Completion mCompletion;
    Invalidation mInvalidation;
    bool mOutputMatched=false,mPresented=false,mDescriptionDone=false,mCompleted=false,mFailed=false;
};

} // namespace mios::hdr
