#pragma once
#include <QObject>
#include <QDBusConnection>
#include <QDBusMessage>
#include <QDBusPendingCallWatcher>
#include <QDBusPendingReply>
#include <QDBusServiceWatcher>
#include <QHash>
#include <QVariantMap>
#include <functional>
#include <optional>
#include <cstdint>
#include <algorithm>

// Bounded native notification-receipt state, independent of Qt window lifetime.
// IDs are only meaningful for one daemon owner generation.
class NotificationRoutes {
public:
    struct Route{uint32_t pane;uint64_t order;QString token;};
    static constexpr qsizetype limit=256;
    void remember(uint id,uint32_t pane){
        if(!id||!pane)return;
        if(!routes_.contains(id)&&routes_.size()>=limit){
            auto oldest=std::min_element(routes_.begin(),routes_.end(),
                [](const Route &a,const Route &b){return a.order<b.order;});
            if(oldest!=routes_.end())routes_.erase(oldest);
        }
        routes_.insert(id,Route{pane,++order_,{}});
    }
    void forget(uint32_t pane){
        for(auto it=routes_.begin();it!=routes_.end();)
            if(it->pane==pane)it=routes_.erase(it);else ++it;
    }
    void token(uint id,const QString &value){
        auto it=routes_.find(id);
        if(it!=routes_.end()&&value.size()<=4096)it->token=value;
    }
    std::optional<Route> take(uint id){
        auto it=routes_.find(id);if(it==routes_.end())return {};
        Route route=std::move(*it);routes_.erase(it);return route;
    }
    void close(uint id){routes_.remove(id);}
    void reset(){routes_.clear();order_=0;}
    qsizetype size()const{return routes_.size();}
private:
    QHash<uint,Route> routes_;
    uint64_t order_=0;
};

// Native D-Bus adapter. The Rust UI model owns topology and stable pane IDs.
// No notification signal can create a pane or target a replacement pane.
class NotificationRouter final : public QObject {
    Q_OBJECT
public:
    explicit NotificationRouter(QObject *parent=nullptr):QObject(parent),ownerWatch_(service(),
        QDBusConnection::sessionBus(),QDBusServiceWatcher::WatchForOwnerChange,this) {
        auto bus=QDBusConnection::sessionBus();
        bus.connect(service(),path(),service(),"ActionInvoked",this,SLOT(invoked(uint,QString)));
        bus.connect(service(),path(),service(),"ActivationToken",this,SLOT(token(uint,QString)));
        bus.connect(service(),path(),service(),"NotificationClosed",this,SLOT(closed(uint,uint)));
        connect(&ownerWatch_,&QDBusServiceWatcher::serviceOwnerChanged,this,
            [this](const QString&,const QString &oldOwner,const QString &newOwner){
                // First activation of a daemon is not a restart of an old one.
                if(!oldOwner.isEmpty()){++generation_;routes_.reset();}
                owner_=newOwner;
            });
    }
    std::function<void(uint32_t,const QString&)> activate;
    std::function<bool(uint32_t)> live;
    void forget(uint32_t pane){routes_.forget(pane);}
    void send(uint32_t pane,const QString &title,const QString &body){
        // A hung daemon cannot turn unbounded terminal output into pending calls.
        if(!pane||pending_>=64)return;
        auto msg=QDBusMessage::createMethodCall(service(),path(),service(),"Notify");
        msg.setArguments({QString("MyTerm"),QVariant::fromValue(quint32(0)),QString("myterm"),
            // The freedesktop summary is plain UTF-8, not body markup.
            // Escaping it leaks literal entities into titles (e.g. A &amp; B).
            title,body.toHtmlEscaped(),QStringList{"default","Open terminal"},
            QVariantMap{{"desktop-entry",QString("myterm")}},int(-1)});
        const auto epoch=generation_;++pending_;
        auto *watch=new QDBusPendingCallWatcher(QDBusConnection::sessionBus().asyncCall(msg,5000),this);
        connect(watch,&QDBusPendingCallWatcher::finished,this,[this,watch,epoch,pane]{
            --pending_;
            QDBusPendingReply<uint> reply=*watch;
            const QString sender=watch->reply().service();
            watch->deleteLater();
            if(reply.isError()||!reply.value()||epoch!=generation_)return;
            if(!owner_.isEmpty()&&sender.startsWith(':')&&sender!=owner_)return;
            if(owner_.isEmpty()&&sender.startsWith(':'))owner_=sender;
            // A validated receipt supersedes the previous ID and token even
            // when its originating pane closed while Notify was pending.
            if(!live||!live(pane)){routes_.close(reply.value());return;}
            routes_.remember(reply.value(),pane);
        });
    }
private slots:
    void token(uint id,const QString &value){routes_.token(id,value);}
    void invoked(uint id,const QString &action){
        if(action!="default")return;
        auto route=routes_.take(id);
        if(route&&activate&&live&&live(route->pane))activate(route->pane,route->token);
    }
    void closed(uint id,uint){routes_.close(id);}
private:
    static QString service(){return QStringLiteral("org.freedesktop.Notifications");}
    static QString path(){return QStringLiteral("/org/freedesktop/Notifications");}
    QDBusServiceWatcher ownerWatch_;
    NotificationRoutes routes_;
    QString owner_;
    uint64_t generation_=0;
    unsigned pending_=0;
};
