// Prototype source; requires generated color-management-v1 C protocol files.
// No installed or live invocation yet.
#include "HdrOutputMetadata.h"
#include "color-management-v1-client-protocol.h"
#include <wayland-client.h>
#include <poll.h>
#include <unistd.h>
#include <cerrno>
#include <chrono>
#include <cstring>
#include <memory>
#include <vector>
#include <string>
#include <algorithm>

namespace {
using Clock=std::chrono::steady_clock;
struct Connection {
    wl_display *d=wl_display_connect(nullptr);
    ~Connection(){if(d)wl_display_disconnect(d);}
};
struct Sync { bool done=false; };
void syncDone(void *data,wl_callback *cb,uint32_t) {
    static_cast<Sync*>(data)->done=true; wl_callback_destroy(cb);
}
const wl_callback_listener syncListener={syncDone};
// Bounded dispatch on a private connection; does not block indefinitely or
// consume the Qt application's event queue.
bool syncUntil(wl_display *d, Clock::time_point deadline) {
    Sync s;
    auto *cb=wl_display_sync(d);
    if (!cb) return false;
    wl_callback_add_listener(cb,&syncListener,&s);
    while(!s.done) {
        if(wl_display_dispatch_pending(d)<0) return false;
        if(s.done)break;
        if(Clock::now()>=deadline)return false;
        if(wl_display_prepare_read(d)!=0)continue;
        int flags=POLLIN;
        if(wl_display_flush(d)<0) {
            if(errno!=EAGAIN){wl_display_cancel_read(d);return false;}
            flags|=POLLOUT;
        }
        const auto ms=std::chrono::duration_cast<std::chrono::milliseconds>(deadline-Clock::now()).count();
        pollfd pfd{wl_display_get_fd(d),short(flags),0};
        const int n=poll(&pfd,1,int(std::max<int64_t>(0,ms)));
        if(n<=0 || (pfd.revents&(POLLERR|POLLHUP|POLLNVAL))) {
            wl_display_cancel_read(d); if(n<0 && errno==EINTR) continue; return false;
        }
        if(pfd.revents&POLLIN) {
            if(wl_display_read_events(d)<0)return false;
        } else {
            wl_display_cancel_read(d);
            if(wl_display_flush(d)<0 && errno!=EAGAIN)return false;
        }
    }
    return true;
}
struct Output { wl_output *proxy=nullptr; std::string name; uint32_t global=0; bool removed=false; };
struct Globals {
    wp_color_manager_v1 *manager=nullptr;
    uint32_t managerGlobal=0;
    bool linear=false,srgb=false,pq=false,bt2020=false,parametric=false,intent=false,done=false,removed=false;
    std::vector<std::unique_ptr<Output>> outputs;
};
void outGeometry(void*,wl_output*,int32_t,int32_t,int32_t,int32_t,int32_t,const char*,const char*,int32_t){}
void outMode(void*,wl_output*,uint32_t,int32_t,int32_t,int32_t){}
void outDone(void*,wl_output*){}
void outScale(void*,wl_output*,int32_t){}
void outName(void *d,wl_output*,const char*n){static_cast<Output*>(d)->name=n?n:"";}
void outDescription(void*,wl_output*,const char*){}
const wl_output_listener outputListener={outGeometry,outMode,outDone,outScale,outName,outDescription};
void managerIntent(void*d,wp_color_manager_v1*,uint32_t n){
 if(n==WP_COLOR_MANAGER_V1_RENDER_INTENT_PERCEPTUAL)static_cast<Globals*>(d)->intent=true;
}
void managerFeature(void*d,wp_color_manager_v1*,uint32_t n){
 if(n==WP_COLOR_MANAGER_V1_FEATURE_PARAMETRIC)static_cast<Globals*>(d)->parametric=true;
}
void managerTf(void*d,wp_color_manager_v1*,uint32_t n){
 if(n==WP_COLOR_MANAGER_V1_TRANSFER_FUNCTION_EXT_LINEAR)static_cast<Globals*>(d)->linear=true;
 if(n==WP_COLOR_MANAGER_V1_TRANSFER_FUNCTION_ST2084_PQ)static_cast<Globals*>(d)->pq=true;
}
void managerPrim(void*d,wp_color_manager_v1*,uint32_t n){
 if(n==WP_COLOR_MANAGER_V1_PRIMARIES_SRGB)static_cast<Globals*>(d)->srgb=true;
 if(n==WP_COLOR_MANAGER_V1_PRIMARIES_BT2020)static_cast<Globals*>(d)->bt2020=true;
}
void managerDone(void*d,wp_color_manager_v1*){static_cast<Globals*>(d)->done=true;}
const wp_color_manager_v1_listener managerListener={managerIntent,managerFeature,managerTf,managerPrim,managerDone};
void registryGlobal(void *data,wl_registry *r,uint32_t name,const char*iface,uint32_t version) {
 auto*g=static_cast<Globals*>(data);
 if(!std::strcmp(iface,wp_color_manager_v1_interface.name)&&version>=1&&!g->manager){
   g->manager=static_cast<wp_color_manager_v1*>(wl_registry_bind(r,name,&wp_color_manager_v1_interface,1));
   g->managerGlobal=name;
   wp_color_manager_v1_add_listener(g->manager,&managerListener,g);
 } else if (!std::strcmp(iface,wl_output_interface.name)&&version>=4) {
   auto o=std::make_unique<Output>(); o->global=name;
   o->proxy=static_cast<wl_output*>(wl_registry_bind(r,name,&wl_output_interface,4));
   wl_output_add_listener(o->proxy,&outputListener,o.get());g->outputs.push_back(std::move(o));
 }
}
void registryRemove(void*data,wl_registry*,uint32_t id){
 auto*g=static_cast<Globals*>(data);if(id==g->managerGlobal)g->removed=true;
 for(auto& o:g->outputs)if(o->global==id)o->removed=true;
}
const wl_registry_listener registryListener={registryGlobal,registryRemove};
struct Description {
 bool ready=false,failed=false,changed=false,done=false,icc=false;
 uint32_t tf=0,primaries=0,reference=0,targetPeak=0,targetMinimum=0;
};
void outputChanged(void *data,wp_color_management_output_v1*){static_cast<Description*>(data)->changed=true;}
const wp_color_management_output_v1_listener colorOutputListener={outputChanged};
void descFailed(void*d,wp_image_description_v1*,uint32_t,const char*){static_cast<Description*>(d)->failed=true;}
void descReady(void*d,wp_image_description_v1*,uint32_t){static_cast<Description*>(d)->ready=true;}
const wp_image_description_v1_listener descListener={descFailed,descReady};
void infoDone(void*d,wp_image_description_info_v1*){static_cast<Description*>(d)->done=true;}
void infoIcc(void*d,wp_image_description_info_v1*,int32_t fd,uint32_t){close(fd);static_cast<Description*>(d)->icc=true;}
void infoPrim(void*,wp_image_description_info_v1*,int32_t,int32_t,int32_t,int32_t,int32_t,int32_t,int32_t,int32_t){}
void infoPrimNamed(void*d,wp_image_description_info_v1*,uint32_t v){static_cast<Description*>(d)->primaries=v;}
void infoTfPower(void*,wp_image_description_info_v1*,uint32_t){}
void infoTfNamed(void*d,wp_image_description_info_v1*,uint32_t v){static_cast<Description*>(d)->tf=v;}
void infoLuminance(void*d,wp_image_description_info_v1*,uint32_t,uint32_t,uint32_t r){static_cast<Description*>(d)->reference=r;}
void infoTargetPrim(void*,wp_image_description_info_v1*,int32_t,int32_t,int32_t,int32_t,int32_t,int32_t,int32_t,int32_t){}
void infoTargetLum(void*d,wp_image_description_info_v1*,uint32_t min,uint32_t max){
 auto* x=static_cast<Description*>(d);x->targetMinimum=min;x->targetPeak=max;
}
void infoCll(void*,wp_image_description_info_v1*,uint32_t){}
void infoFall(void*,wp_image_description_info_v1*,uint32_t){}
const wp_image_description_info_v1_listener infoListener={infoDone,infoIcc,infoPrim,infoPrimNamed,infoTfPower,infoTfNamed,infoLuminance,infoTargetPrim,infoTargetLum,infoCll,infoFall};
}
HdrOutputMetadata queryHdrOutput(const QString &screenName) {
 Connection c;if(!c.d || screenName.isEmpty())return {};
 const auto deadline=Clock::now()+std::chrono::milliseconds(750);
 Globals globals;
 auto*r=wl_display_get_registry(c.d);wl_registry_add_listener(r,&registryListener,&globals);
 if(!syncUntil(c.d,deadline)||!syncUntil(c.d,deadline)||!globals.manager||globals.removed||
   !globals.done||!globals.pq||!globals.bt2020||!globals.parametric||!globals.intent)return {};
 Output*selected=nullptr;for(auto&o:globals.outputs)if(!o->removed && o->name==screenName.toStdString()){
     if(selected)return {};selected=o.get();
 }
 if(!selected)return {};
 Description x;
 auto*co=wp_color_manager_v1_get_output(globals.manager,selected->proxy);
 wp_color_management_output_v1_add_listener(co,&colorOutputListener,&x);
 auto*desc=wp_color_management_output_v1_get_image_description(co);
 wp_image_description_v1_add_listener(desc,&descListener,&x);
 if(!syncUntil(c.d,deadline)||!x.ready||x.failed||x.changed||selected->removed||globals.removed)return {};
 auto*info=wp_image_description_v1_get_information(desc);
 wp_image_description_info_v1_add_listener(info,&infoListener,&x);
 if(!syncUntil(c.d,deadline)||!x.done||x.changed||x.icc||selected->removed||globals.removed||
    x.tf!=WP_COLOR_MANAGER_V1_TRANSFER_FUNCTION_ST2084_PQ||
    x.primaries!=WP_COLOR_MANAGER_V1_PRIMARIES_BT2020||
    x.reference==0||x.targetPeak<=x.reference||x.targetPeak>10000||
    x.targetMinimum/10000.0>=x.reference)return {};
 return {true,double(x.reference),double(x.targetPeak),x.targetMinimum/10000.0,globals.linear && globals.srgb};
}
