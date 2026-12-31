// Offscreen-only driver linked with the release application's main.o.
#include <QApplication>
#include <QClipboard>
#include <QFile>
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
    bool resumedPaint=false;
    int sent=0,full=0,stage=0;
    static void overviewKey(QWidget *target,bool repeat=false) {
        QKeyEvent down(QEvent::KeyPress,Qt::Key_Space,Qt::ControlModifier," ",repeat);
        QApplication::sendEvent(target,&down);
        QKeyEvent up(QEvent::KeyRelease,Qt::Key_Space,Qt::ControlModifier," ",repeat);
        auto *focused=QApplication::focusWidget();
        if(!focused)qFatal("Missing focus after Ctrl+Space");
        QApplication::sendEvent(focused,&up);
    }
    bool eventFilter(QObject *target,QEvent *event) override {
        if(target==pane && event->type()==QEvent::Paint) {
            if(static_cast<QPaintEvent *>(event)->region()==QRegion(pane->rect()))++full;
            if(stage==2)resumedPaint=true;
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
            if(stage==0) {
                if(QApplication::clipboard()->text()!="visible")return;
                if(visits)qFatal("Empty alternate screen requested image layers");
                overviewKey(pane);
                auto *overview=QApplication::focusWidget();
                if(!overview||overview==pane||pane->isVisible())qFatal("Overview did not open");
                overviewKey(overview,true);
                if(QApplication::focusWidget()!=overview)qFatal("Ctrl+Space repeat closed overview");
                QFile entered("entered");
                if(!entered.open(QIODevice::WriteOnly|QIODevice::NewOnly))qFatal("Checkpoint failed");
                stage=1;
                return;
            }
            if(stage==1) {
                if(QApplication::clipboard()->text()!="hidden")return;
                pane->window()->resize(853,519);
                overviewKey(QApplication::focusWidget());
                if(!pane->isVisible()||QApplication::focusWidget()!=pane)qFatal("Pane did not regain focus");
                // Exercise native clipboard conversion and a partial PTY write
                // before the next ordinary key, with a fake closing delimiter.
                QApplication::clipboard()->setText(QString(48*1024,'p')+QStringLiteral("\n\té\033[201~"));
                const auto mods=Qt::ControlModifier|Qt::ShiftModifier;
                QKeyEvent paste(QEvent::KeyPress,Qt::Key_V,mods,"V");
                QKeyEvent pasteUp(QEvent::KeyRelease,Qt::Key_V,mods,"V");
                QApplication::sendEvent(pane,&paste);
                QApplication::sendEvent(pane,&pasteUp);
                QKeyEvent key(QEvent::KeyPress,Qt::Key_Z,Qt::NoModifier,"z");
                QKeyEvent release(QEvent::KeyRelease,Qt::Key_Z,Qt::NoModifier,"z");
                QApplication::sendEvent(pane,&key);
                QApplication::sendEvent(pane,&release);
                stage=2;
                return;
            }
            if(!QFileInfo::exists("done")||!resumedPaint)return;
            timer.stop();
            report("key",keys);report("focus_pair",focus);report("resize",resizes);
            report("paint_gap",paints);report("event_gap",ticks);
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
