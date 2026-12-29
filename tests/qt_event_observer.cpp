// Diagnostic-only LD_PRELOAD for an owned synthetic MyTerm process.
// Never logs user or PTY payload bytes. Every call forwards the original.
#include <QWindow>
#include <QEvent>
#include <QRegion>
#include <QCoreApplication>
#include <QSocketNotifier>
#include <qpa/qplatformwindow.h>
#include <atomic>
#include <cerrno>
#include <cstdio>
#include <cstdlib>
#include <cstring>
#include <dlfcn.h>
#include <fcntl.h>
#include <sys/eventfd.h>
#include <sys/syscall.h>
#include <time.h>
#include <unistd.h>

namespace {
std::atomic<bool> observing{false};
std::atomic<unsigned> count{0};
std::atomic<unsigned char> tracked[4096]{};
void record(const char* kind, const void* object, long a=0, long b=0, long c=0) {
    if (!observing.load(std::memory_order_relaxed)) return;
    const unsigned n=count.fetch_add(1,std::memory_order_relaxed);
    if(n>=16000 && n!=16000)return;
    const int saved_errno=errno;
    timespec ts{};clock_gettime(CLOCK_MONOTONIC,&ts);
    char text[192];
    const int size=snprintf(text,sizeof(text),"TRACE_MYTERM %lld.%09ld tid=%ld %s object=%p a=%ld b=%ld c=%ld\n",
        static_cast<long long>(ts.tv_sec),ts.tv_nsec,syscall(SYS_gettid),n==16000?"TRACE_LIMIT":kind,object,a,b,c);
    if(size>0)syscall(SYS_write,STDERR_FILENO,text,static_cast<size_t>(size)<sizeof(text)?size:sizeof(text)-1);
    errno=saved_errno;
}
template<class F>F original(const char* symbol) {
    auto f=reinterpret_cast<F>(dlsym(RTLD_NEXT,symbol));
    if(!f) _exit(119);
    return f;
}
unsigned char tag(int fd){
    return fd>=0 && fd<4096?tracked[fd].load(std::memory_order_relaxed):0;
}
void track(int fd,unsigned char t){
    if(fd>=0 && fd<4096)tracked[fd].store(t,std::memory_order_relaxed);
}
long pending(QWindow* w){
    auto* handle=w?w->handle():nullptr;
    return handle?handle->hasPendingUpdateRequest():-1;
}
long exposed(QWindow* w){return w?w->isExposed():-1;}
void event(const char* name,QObject* receiver,QEvent* e){
    if(!observing.load(std::memory_order_relaxed)||!e||!receiver)return;
    const auto type=e->type();
    if(type!=QEvent::UpdateRequest&&type!=QEvent::Expose&&type!=QEvent::SockAct)return;
    auto* w=qobject_cast<QWindow*>(receiver);
    auto* s=qobject_cast<QSocketNotifier*>(receiver);
    if(w)record(name,w,type,pending(w),exposed(w));
    else if(s)record(name,s,type,s->socket(),s->isEnabled());
    else if(type==QEvent::UpdateRequest)record(name,receiver,type,-2,0);
}
}
__attribute__((constructor)) static void begin(){
    // Only the exact app is preloaded by the fixture. Remove this diagnostic
    // environment entry for child PTYs; restore their ordinary environment.
    if(program_invocation_short_name&&std::strcmp(program_invocation_short_name,"myterm")==0){
        unsetenv("LD_PRELOAD");
        observing.store(true,std::memory_order_relaxed);
        record("SHIM_BEGIN",nullptr);
    }
}
bool QWindow::isExposed() const{
    using F=bool(*)(const QWindow*);
    static F f=original<F>("_ZNK7QWindow9isExposedEv");
    const bool value=f(this);
    static std::atomic<const QWindow*> lastWindow{nullptr};
    static std::atomic<int> lastValue{-1};
    if(lastWindow.exchange(this,std::memory_order_relaxed)!=this ||
       lastValue.load(std::memory_order_relaxed)!=int(value)){
        lastValue.store(value,std::memory_order_relaxed);
        record("QWindow_exposed_transition",this,value);
    }
    return value;
}
extern "C" bool observeExpose(QWindow* w,const QRegion& r)
    __asm__("_ZN22QWindowSystemInterface17handleExposeEventINS_19SynchronousDeliveryEEEbP7QWindowRK7QRegion");
extern "C" bool observeExpose(QWindow* w,const QRegion& r){
    using F=bool(*)(QWindow*,const QRegion&);
    static F f=original<F>("_ZN22QWindowSystemInterface17handleExposeEventINS_19SynchronousDeliveryEEEbP7QWindowRK7QRegion");
    record("platform_expose_before",w,r.isEmpty(),pending(w),exposed(w));
    const bool result=f(w,r);
    record("platform_expose_return",w,result);
    return result;
}
void QWindow::requestUpdate(){
    using F=void(*)(QWindow*);
    static F f=original<F>("_ZN7QWindow13requestUpdateEv");
    record("QWindow_request_before",this,pending(this),exposed(this));
    f(this);
    record("QWindow_request_after",this,pending(this),exposed(this));
}
void QPlatformWindow::deliverUpdateRequest(){
    using F=void(*)(QPlatformWindow*);
    static F f=original<F>("_ZN15QPlatformWindow20deliverUpdateRequestEv");
    record("platform_deliver_before",window(),hasPendingUpdateRequest(),exposed(window()));
    f(this);
    record("platform_deliver_return",this);
}
bool QSocketNotifier::event(QEvent* e){
    using F=bool(*)(QSocketNotifier*,QEvent*);
    static F f=original<F>("_ZN15QSocketNotifier5eventEP6QEvent");
    if(e&&e->type()==QEvent::SockAct)record("QSocketNotifier_event",this,socket(),isEnabled());
    return f(this,e);
}
extern "C" bool observeNotify(QObject* receiver,QEvent* e)
    __asm__("_ZN16QCoreApplication15notifyInternal2EP7QObjectP6QEvent");
extern "C" bool observeNotify(QObject* receiver,QEvent* e){
    using F=bool(*)(QObject*,QEvent*);
    static F f=original<F>("_ZN16QCoreApplication15notifyInternal2EP7QObjectP6QEvent");
    event("notify_before",receiver,e);
    const auto result=f(receiver,e);
    // QObject may be retired during event dispatch. Never dereference it
    // after calling the original.
    return result;
}
extern "C" bool observeSend(QObject* receiver,QEvent* e)
    __asm__("_ZN16QCoreApplication9sendEventEP7QObjectP6QEvent");
extern "C" bool observeSend(QObject* receiver,QEvent* e){
    using F=bool(*)(QObject*,QEvent*);
    static F f=original<F>("_ZN16QCoreApplication9sendEventEP7QObjectP6QEvent");
    event("send_before",receiver,e);
    return f(receiver,e);
}
extern "C" int eventfd(unsigned int initial,int flags){
    using F=int(*)(unsigned int,int);
    static F f=original<F>("eventfd");
    const int fd=f(initial,flags),err=errno;
    if(observing.load(std::memory_order_relaxed)&&fd>=0){track(fd,1);record("eventfd_create",nullptr,fd,flags);}
    errno=err;return fd;
}
extern "C" int posix_openpt(int flags){
    using F=int(*)(int);
    static F f=original<F>("posix_openpt");
    const int fd=f(flags),err=errno;
    if(observing.load(std::memory_order_relaxed)&&fd>=0){track(fd,2);record("pty_open",nullptr,fd,flags);}
    errno=err;return fd;
}
extern "C" ssize_t read(int fd,void* buf,size_t bytes){
    using F=ssize_t(*)(int,void*,size_t);
    static F f=original<F>("read");
    const auto result=f(fd,buf,bytes);const int err=errno;
    if(const auto t=tag(fd))record(t==1?"eventfd_read":"pty_read",nullptr,fd,result,result<0?err:0);
    errno=err;return result;
}
extern "C" ssize_t write(int fd,const void* buf,size_t bytes){
    using F=ssize_t(*)(int,const void*,size_t);
    static F f=original<F>("write");
    const auto result=f(fd,buf,bytes);const int err=errno;
    if(const auto t=tag(fd))record(t==1?"eventfd_write":"pty_write",nullptr,fd,result,result<0?err:0);
    errno=err;return result;
}
extern "C" int close(int fd){
    using F=int(*)(int);
    static F f=original<F>("close");
    if(const auto t=tag(fd)){record("tracked_close",nullptr,fd,t);track(fd,0);}
    return f(fd);
}
