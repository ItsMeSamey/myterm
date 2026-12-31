// Offscreen-only driver linked with the release application's main.o.
#include <QApplication>
#include <QElapsedTimer>
#include <QFileInfo>
#include <QFocusEvent>
#include <QKeyEvent>
#include <QTimer>
#include <QWidget>
#include <QPaintEvent>
#include "myterm.h"
#include <algorithm>
#include <cstdio>
#include <vector>

// Count visits at the public C ABI without adding production counters.
static unsigned visits;
extern "C" size_t __real_myterm_visit_images(MytermSession*,uint32_t,MytermImageFn,void*);
extern "C" int __real_myterm_visit_images_at(MytermSession*,uint32_t,uint64_t,MytermImageFn,void*);
extern "C" size_t __wrap_myterm_visit_images(MytermSession *s,uint32_t layer,MytermImageFn cb,void *p) {
    ++visits;
    return __real_myterm_visit_images(s,layer,cb,p);
}
extern "C" int __wrap_myterm_visit_images_at(MytermSession *s,uint32_t layer,uint64_t rev,MytermImageFn cb,void *p) {
    ++visits;
    return __real_myterm_visit_images_at(s,layer,rev,cb,p);
}

namespace {
using Samples = std::vector<qint64>;
void report(const char *name, Samples &values) {
    if (values.empty()) qFatal("Missing latency samples");
    std::sort(values.begin(),values.end());
    std::fprintf(stderr,"%s n=%zu p95_us=%lld max_us=%lld\n",name,values.size(),
        static_cast<long long>(values[(values.size()*95-1)/100]/1000),
        static_cast<long long>(values.back()/1000));
}
class Pressure final : public QObject {
    QTimer timer;
    QElapsedTimer clock;
    Samples keys,focus,resizes,paints,ticks;
    qint64 lastPaint=0,lastTick=0;
    QWidget *pane=nullptr;
    int sent=0,full=0;
    bool eventFilter(QObject *target,QEvent *event) override {
        if(target==pane && event->type()==QEvent::Paint) {
            if(static_cast<QPaintEvent *>(event)->region()==QRegion(pane->rect()))++full;
            const auto now=clock.nsecsElapsed();
            if(lastPaint) paints.push_back(now-lastPaint);
            lastPaint=now;
        }
        return false;
    }
    void tick() {
        if(!pane){
            if(!QFileInfo::exists("ready")||!QApplication::focusWidget())return;
            if(QGuiApplication::applicationDisplayName()!="MyTerm" ||
               QCoreApplication::applicationName()!="myterm")qFatal("App name mismatch");
            pane=QApplication::focusWidget();
            pane->installEventFilter(this);
            visits=0;
            clock.start();
        }
        const auto now=clock.nsecsElapsed();
        if(lastTick)ticks.push_back(now-lastTick);
        lastTick=now;
        if(sent==128) {
            if(QFileInfo::exists("failed"))qFatal("Unexpected synthetic input");
            if(!QFileInfo::exists("done"))return;
            timer.stop();
            report("key",keys);report("focus_pair",focus);report("resize",resizes);
            report("paint_gap",paints);report("event_gap",ticks);
            if(visits)qFatal("Empty alternate screen requested image layers");
            std::fprintf(stderr,"PTY_PRESSURE_PASS visits=%u full=%d\n",visits,full);
            QCoreApplication::exit(0);
            return;
        }
        if(sent%3==0) {
            const auto t=clock.nsecsElapsed();
            pane->window()->resize(720+(sent*37)%480,460+(sent*17)%300);
            resizes.push_back(clock.nsecsElapsed()-t);
        }
        if(sent%4==0) {
            const auto t=clock.nsecsElapsed();
            QFocusEvent out(QEvent::FocusOut),in(QEvent::FocusIn);
            QApplication::sendEvent(pane,&out);
            QApplication::sendEvent(pane,&in);
            focus.push_back(clock.nsecsElapsed()-t);
        }
        QKeyEvent down(QEvent::KeyPress,Qt::Key_X,Qt::NoModifier,"x");
        QKeyEvent up(QEvent::KeyRelease,Qt::Key_X,Qt::NoModifier,"x");
        const auto t=clock.nsecsElapsed();
        QApplication::sendEvent(pane,&down);
        QApplication::sendEvent(pane,&up);
        keys.push_back(clock.nsecsElapsed()-t);
        ++sent;
    }
public:
    Pressure():QObject(qApp) {
        timer.setTimerType(Qt::PreciseTimer);
        connect(&timer,&QTimer::timeout,this,[this]{tick();});
        timer.start(5);
    }
};
void start() {
    if(qEnvironmentVariable("QT_QPA_PLATFORM")!="offscreen")qFatal("Offscreen fixture only");
    new Pressure;
}
}
Q_COREAPP_STARTUP_FUNCTION(start)
