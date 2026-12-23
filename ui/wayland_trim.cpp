#include <QWidget>
#include <QBackingStore>
#include <QGuiApplication>
#include <cstring>
// Exact Qt private ABI integration. This only evicts released, unused buffers
// (the same ones the platform normally evicts after 50 frames), never busy ones.
#include <QtWaylandClient/private/qwaylandshmbackingstore_p.h>
#include <QtWaylandClient/private/qwaylanddisplay_p.h>
#include <wayland-client.h>
namespace {
using Store = QtWaylandClient::QWaylandShmBackingStore;
using Buffer = QtWaylandClient::QWaylandShmBuffer;
template<class Tag, typename Tag::type M> struct Access {friend typename Tag::type field(Tag){return M;}};
#define MYTERM_ACCESS(Tag,Type,Member) struct Tag {using type=Type Store::*;friend type field(Tag);}; template struct Access<Tag,&Store::Member>
MYTERM_ACCESS(Buffers,QList<Buffer*>,mBuffers);
MYTERM_ACCESS(Front,Buffer*,mFrontBuffer);
MYTERM_ACCESS(Back,Buffer*,mBackBuffer);
MYTERM_ACCESS(Painting,bool,mPainting);
MYTERM_ACCESS(Pending,bool,mPendingFlush);
MYTERM_ACCESS(Display,QtWaylandClient::QWaylandDisplay*,mDisplay);
MYTERM_ACCESS(Queue,wl_event_queue*,mEventQueue);
#undef MYTERM_ACCESS
int trim(QWidget *widget) {
    if(std::strcmp(qVersion(), "6.12.1") || !QGuiApplication::platformName().startsWith("wayland")) return 0;
    auto *backing=widget->backingStore();
    if(!backing)return 0;
    auto *store=dynamic_cast<Store*>(backing->handle());
    if(!store || store->*field(Painting{}) || store->*field(Pending{}))return 0;
    auto *display=store->*field(Display{});
    auto *queue=store->*field(Queue{});
    if(!display||!queue)return 0;
    wl_display_dispatch_queue_pending(display->wl_display(),queue);
    auto &list=store->*field(Buffers{});
    auto *front=store->*field(Front{}),*back=store->*field(Back{});
    int removed=0;
    for(qsizetype i=list.size();i>0;--i) {
        auto *buffer=list[i-1];
        if(buffer!=front&&buffer!=back&&!buffer->busy()&&!buffer->committed()){
            list.removeAt(i-1);delete buffer;++removed;
        }
    }
    if(removed)wl_display_flush(display->wl_display());
    return removed;
}
}

extern "C" Q_DECL_EXPORT int myterm_trim_wayland_buffers(QWidget *widget){return trim(widget);}

// Standard xdg-activation token conveyed by the notification daemon. It is
// supplied to this exact QWindow, never put in the process/global environment.
#include <QtWaylandClient/private/qwaylandwindow_p.h>
#include <QWindow>
extern "C" Q_DECL_EXPORT void myterm_set_activation_token(QWidget *widget,const QString &token){
    if(std::strcmp(qVersion(),"6.12.1")||!widget||token.isEmpty()||
       !QGuiApplication::platformName().startsWith("wayland"))return;
    auto *window=widget->windowHandle();
    auto *wayland=window?dynamic_cast<QtWaylandClient::QWaylandWindow*>(window->handle()):nullptr;
    if(wayland)wayland->setXdgActivationToken(token);
}
