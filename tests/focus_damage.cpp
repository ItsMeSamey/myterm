// Linked with the production frontend. Only the fixture owns the focus target.
#include <QApplication>
#include <QPaintEvent>
#include <QMouseEvent>
#include <QTimer>
#include <QFileInfo>
#include <QWidget>
#include <cstdio>

namespace {
struct Probe final : QObject {
    QWidget *pane=nullptr;
    QRegion dirty;
    bool eventFilter(QObject *target,QEvent *event) override {
        if(target==pane && event->type()==QEvent::Paint)
            dirty+=static_cast<QPaintEvent*>(event)->region();
        return false;
    }
    void waitReady() {
        if(QApplication::focusWidget()&&QFileInfo::exists("ready"))
            QTimer::singleShot(100,this,[this]{run();});
        else QTimer::singleShot(20,this,[this]{waitReady();});
    }
    void run() {
        pane=QApplication::focusWidget();
        if(!pane)qFatal("No focused terminal");
        qApp->installEventFilter(this);
        const auto first=pane->grab().toImage();
        auto previous=first;
        bool ok=true;
        for(bool focus:{false,true}){
            dirty={};
            if(focus)pane->setFocus();else pane->clearFocus();
            for(int i=0;i<5;++i)QCoreApplication::processEvents();
            const auto damage=dirty;
            auto full=pane->grab().toImage();
            if(full==previous||pane->hasFocus()!=focus)qFatal("Missing cursor transition");
            auto partial=previous;
            if(!damage.isEmpty())pane->render(&partial,damage.boundingRect().topLeft(),damage);
            auto box=damage.boundingRect();
            fprintf(stderr,"focus=%d damage=%dx%d pane=%dx%d parity=%d\n",focus,
                    box.width(),box.height(),pane->width(),pane->height(),partial==full);
            ok &= partial==full && box.width()<pane->width()/2 && box.height()<pane->height()/2;
            previous=full;
        }
        ok &= first==previous;
        dirty={};
        const auto mouse=[&](QEvent::Type type,int x){
            const QPoint point(x,7);
            QMouseEvent event(type,point,pane->mapToGlobal(point),
                type==QEvent::MouseMove?Qt::NoButton:Qt::LeftButton,
                type==QEvent::MouseButtonRelease?Qt::NoButton:Qt::LeftButton,Qt::NoModifier);
            QApplication::sendEvent(pane,&event);
        };
        mouse(QEvent::MouseButtonPress,19);
        for(int x:{42,65,37}){
            mouse(QEvent::MouseMove,x);
            for(int i=0;i<5;++i)QCoreApplication::processEvents();
            const auto damage=dirty;
            auto full=pane->grab().toImage();
            auto partial=previous;
            if(!damage.isEmpty())pane->render(&partial,damage.boundingRect().topLeft(),damage);
            auto box=damage.boundingRect();
            fprintf(stderr,"selection damage=%dx%d parity=%d\n",box.width(),box.height(),partial==full);
            ok &= previous!=full && partial==full && box.width()<pane->width()/2;
            previous=full;
            dirty={};
        }
        mouse(QEvent::MouseButtonRelease,37);
        qApp->exit(ok?0:1);
    }
};
void start(){
    if(qEnvironmentVariable("QT_QPA_PLATFORM")!="offscreen")qFatal("Offscreen only");
    auto p=new Probe;
    p->setParent(qApp);
    QTimer::singleShot(0,p,[p]{p->waitReady();});
}
}
Q_COREAPP_STARTUP_FUNCTION(start)
