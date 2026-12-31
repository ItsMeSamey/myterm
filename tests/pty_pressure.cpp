// Offscreen-only driver linked with the release application's main.o.
#include <QApplication>
#include <QClipboard>
#include <QMimeData>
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
#include <future>
#include <thread>
#include <sys/resource.h>

// Count visits at the public C ABI without adding production counters.
static unsigned visits;
static thread_local unsigned lookups;
static unsigned placements;
struct GhosttyKittyGraphicsImpl;
struct GhosttyKittyGraphicsImageImpl;
extern "C" const GhosttyKittyGraphicsImageImpl *__real_ghostty_kitty_graphics_image(
    GhosttyKittyGraphicsImpl *,uint32_t);
extern "C" const GhosttyKittyGraphicsImageImpl *__wrap_ghostty_kitty_graphics_image(
    GhosttyKittyGraphicsImpl *storage,uint32_t id){
    ++lookups;
    return __real_ghostty_kitty_graphics_image(storage,id);
}
static MytermSession *paintSession;
extern "C" size_t __real_myterm_visit_images(MytermSession*,uint32_t,MytermImageFn,void*);
extern "C" int __real_myterm_visit_images_at(MytermSession*,uint32_t,uint64_t,MytermImageFn,void*);
extern "C" size_t __wrap_myterm_visit_images(MytermSession *s,uint32_t layer,MytermImageFn cb,void *p) {
    paintSession=s;
    ++visits;
    return __real_myterm_visit_images(s,layer,cb,p);
}
extern "C" int __wrap_myterm_visit_images_at(MytermSession *s,uint32_t layer,uint64_t rev,MytermImageFn cb,void *p) {
    paintSession=s;
    ++visits;
    struct Forward { MytermImageFn cb; void *context; } forward{cb,p};
    return __real_myterm_visit_images_at(s,layer,rev,[](void *opaque,const MytermImage *image){
        auto &target=*static_cast<Forward *>(opaque);
        ++placements;
        target.cb(target.context,image);
    },&forward);
}

namespace {
// The image visitor borrows model pixels under the same mutex as PTY
// parsing. Hold that mutex on a helper thread, then paint unrelated text
// without processing any further GUI events or changing the viewport.
struct BusyImage {
    std::promise<void> entered,release;
    static void hold(void *opaque,const MytermImage *) {
        auto &state=*static_cast<BusyImage *>(opaque);
        state.entered.set_value();
        state.release.get_future().wait_for(std::chrono::milliseconds(150));
    }
};
void verifyTextPaint(QWidget *pane,const QImage &full) {
    BusyImage gate;
    auto entered=gate.entered.get_future();
    auto *session=paintSession;
    std::thread owner([&]{
        for(unsigned layer=0;layer<3;++layer)
            if(__real_myterm_visit_images(session,layer,BusyImage::hold,&gate))return;
    });
    if(entered.wait_for(std::chrono::seconds(2))!=std::future_status::ready)
        qFatal("No image to hold for contention check");
    // QWidget grabs use logical coordinates, QImage copies use device pixels.
    const auto pixels=[&](const QRect &rect){
        return QTransform::fromScale(full.devicePixelRatio(),full.devicePixelRatio()).mapRect(rect);
    };
    const QRect text(100,100,96,40);
    visits=0;
    QElapsedTimer elapsed;
    elapsed.start();
    const auto partial=pane->grab(text).toImage();
    const auto ns=elapsed.nsecsElapsed();
    if(visits||partial!=full.copy(pixels(text)))qFatal("Unrelated text locked Kitty or rendered incorrectly");
    const QRect image(0,0,40,60);
    elapsed.restart();
    const auto overlap=pane->grab(image).toImage();
    const auto overlapNs=elapsed.nsecsElapsed();
    gate.release.set_value();
    owner.join();
    std::fprintf(stderr,"unrelated_text_us=%lld overlap_us=%lld visits=%u\n",
                 static_cast<long long>(ns/1000),static_cast<long long>(overlapNs/1000),visits);
    if(visits||overlap!=full.copy(pixels(image)))qFatal("Small overlay locked Kitty or rendered incorrectly");
}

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
    QElapsedTimer clock,startup;
    qint64 firstPaint=0,earlyInput=0,dsr=0;
    Samples keys,focus,resizes,paints,ticks,feedback;
    qint64 keyStart=0;
    void sendProbeKey(){
        QKeyEvent down(QEvent::KeyPress,Qt::Key_Q,Qt::NoModifier,"q");
        QKeyEvent up(QEvent::KeyRelease,Qt::Key_Q,Qt::NoModifier,"q");
        keyStart=clock.nsecsElapsed();
        QApplication::sendEvent(pane,&down);
        QApplication::sendEvent(pane,&up);
    }
    qint64 lastPaint=0,lastTick=0;
    QWidget *pane=nullptr;
    bool resumedPaint=false,heldPaint=false,afterKeyPaint=false;
    static bool hasColor(const QImage &image,QColor color){
        for(int y=0;y<std::min(qRound(60*image.devicePixelRatio()),image.height());++y)
            for(int x=0;x<std::min(qRound(32*image.devicePixelRatio()),image.width());++x)
                if(image.pixelColor(x,y)==color)return true;
        return false;
    }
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
        if(!firstPaint&&event->type()==QEvent::Paint&&target==QApplication::focusWidget())
            firstPaint=startup.nsecsElapsed();
        if(!pane&&earlyInput&&event->type()==QEvent::Paint&&target==QApplication::focusWidget())
            afterKeyPaint=true;
        if(target==pane && event->type()==QEvent::Paint) {
            if(static_cast<QPaintEvent *>(event)->region()==QRegion(pane->rect()))++full;
            if(stage==2)resumedPaint=true;
            if(stage==3)heldPaint=true;
            const auto now=clock.nsecsElapsed();
            if(lastPaint) paints.push_back(now-lastPaint);
            lastPaint=now;
        }
        return false;
    }
    void tick() {
        if(!pane){
            auto *focused=QApplication::focusWidget();
            if(!focused||!firstPaint)return;
            // The raw child emits nothing until it receives this exact key.
            if(!earlyInput){
                if(!QFileInfo::exists("waiting"))return;
                earlyInput=startup.nsecsElapsed();
                QKeyEvent down(QEvent::KeyPress,Qt::Key_E,Qt::NoModifier,"e");
                QKeyEvent up(QEvent::KeyRelease,Qt::Key_E,Qt::NoModifier,"e");
                QApplication::sendEvent(focused,&down);
                QApplication::sendEvent(focused,&up);
                return;
            }
            if(!QFileInfo::exists("ready"))return;
            if(!dsr)dsr=startup.nsecsElapsed();
            if(!afterKeyPaint)return;
            const auto frame=focused->grab(QRect(0,0,96,60)).toImage();
            afterKeyPaint=false;
            if(!hasColor(frame,QColor(14,56,96))||!hasColor(frame,Qt::white))return;
            const auto useful=startup.nsecsElapsed();
            std::fprintf(stderr,"startup_to_verified_text_us=%lld early_key_to_text_us=%lld\n",
                         static_cast<long long>(useful/1000),static_cast<long long>((useful-earlyInput)/1000));
            std::fprintf(stderr,"startup_to_first_paint_us=%lld early_key_to_dsr_us=%lld\n",
                         static_cast<long long>(firstPaint/1000),
                         static_cast<long long>((dsr-earlyInput)/1000));
            rusage usage{};
            if(getrusage(RUSAGE_SELF,&usage)==0)
                std::fprintf(stderr,"startup_peak_rss_kib=%ld\n",usage.ru_maxrss);
            if(QGuiApplication::applicationDisplayName()!="MyTerm" ||
               QCoreApplication::applicationName()!="myterm")qFatal("App name mismatch");
            pane=QApplication::focusWidget();
            qApp->removeEventFilter(this);
            pane->installEventFilter(this);
            visits=0;
            clock.start();
        }
        const auto now=clock.nsecsElapsed();
        if(lastTick)ticks.push_back(now-lastTick);
        lastTick=now;
        if(sent==128) {
            if(QFileInfo::exists("stale"))qFatal("Stale paste reached the PTY after focus loss");
            if(QFileInfo::exists("failed"))qFatal("Unexpected synthetic input");
            if(stage==0) {
                if(QApplication::clipboard()->text()!="visible")return;
                if(visits)qFatal("Empty alternate screen requested image layers");
                // Clipboard providers can dispatch focus changes before
                // returning bytes. A focus round trip must cancel the old paste.
                class DelayedText final : public QMimeData {
                    QWidget *target;
                    mutable bool switched=false;
                public:
                    explicit DelayedText(QWidget *w):target(w){setText("STALE");}
                    QVariant retrieveData(const QString &format,QMetaType type)const override{
                        if(!switched){
                            switched=true;
                            overviewKey(target);
                            auto *overview=QApplication::focusWidget();
                            if(!overview||overview==target||target->isVisible())qFatal("Paste focus did not move");
                            overviewKey(overview);
                            if(QApplication::focusWidget()!=target||!target->isVisible())qFatal("Focus did not return");
                        }
                        return QMimeData::retrieveData(format,type);
                    }
                };
                QApplication::clipboard()->setMimeData(new DelayedText(pane));
                const auto mods=Qt::ControlModifier|Qt::ShiftModifier;
                QKeyEvent paste(QEvent::KeyPress,Qt::Key_V,mods,"V");
                QKeyEvent release(QEvent::KeyRelease,Qt::Key_V,mods,"V");
                QApplication::sendEvent(pane,&paste);
                QApplication::sendEvent(pane,&release);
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
                QFile queued("queued");
                if(!queued.open(QIODevice::WriteOnly|QIODevice::NewOnly))qFatal("Queue checkpoint failed");
                stage=2;
                return;
            }
            if(stage==2){
                if(!QFileInfo::exists("done")||!resumedPaint)return;
                if(QApplication::clipboard()->text()!="scroll")return;
                const auto page=[this](int key){
                    QKeyEvent down(QEvent::KeyPress,key,Qt::ShiftModifier);
                    QKeyEvent up(QEvent::KeyRelease,key,Qt::ShiftModifier);
                    QApplication::sendEvent(pane,&down);
                    QApplication::sendEvent(pane,&up);
                };
                for(int cycle=0;cycle<4;++cycle){
                    page(Qt::Key_PageUp);
                    visits=0;
                    const auto top=pane->grab().toImage();
                    if(!visits||top.isNull())qFatal("Scrollback did not restore Kitty layers");
                    if(!hasColor(top,Qt::red))qFatal("Missing red Kitty pixel in scrollback");
                    if(QFileInfo::exists("multi")||QFileInfo::exists("large")){
                        if(QFileInfo::exists("multi")&&!hasColor(top,Qt::blue))qFatal("Missing second placement");
                        visits=lookups=placements=0;
                        if(pane->grab().toImage()!=top||visits!=1)qFatal("Borrowed layer parity failed");
                        const bool multi=QFileInfo::exists("multi");
                        if(placements!=(multi?258u:1u))qFatal("Lost placements, painted %u",placements);
                        const unsigned expected=multi?2:1;
                        if(lookups!=expected)qFatal("Expected %u image lookups, got %u",expected,lookups);
                    }else if(!cycle)verifyTextPaint(pane,top);
                    page(Qt::Key_PageDown);
                    visits=0;
                    const auto bottom=pane->grab().toImage();
                    if(hasColor(bottom,Qt::red))qFatal("Stale image after scrolling down");
                    if(bottom.isNull()||visits)qFatal("Scrolled-out Kitty image requested %u paint locks",visits);
                }
                stage=3;
                sendProbeKey();
                return;
            }
            // Inspect only after a real paint event. A grab alone can
            // trigger a refresh and conceal a missed timeout notification.
            if(!heldPaint)return;
            const auto recovered=pane->grab().toImage();
            heldPaint=false;
            if(feedback.size()<20){
                if(!hasColor(recovered,QColor(90,40,100+int(feedback.size()))))return;
                feedback.push_back(clock.nsecsElapsed()-keyStart);
                sendProbeKey();
                return;
            }
            if(!hasColor(recovered,QColor(1,230,4)))return;
            if(visits)qFatal("History-only image locked during timeout recovery");
            timer.stop();
            report("key_to_verified_frame",feedback);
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
        startup.start();
        qApp->installEventFilter(this);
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
