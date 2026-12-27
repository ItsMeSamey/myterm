#pragma once
#include <QObject>
#include <QSocketNotifier>
#include <QTimer>
#include <systemd/sd-bus.h>
#include <poll.h>
#include <time.h>
#include <climits>
#include <cstring>
#include <memory>
#include <unordered_set>
#include <QHash>
#include <QString>
#include <QByteArray>
#include <functional>
#include <optional>
#include <cstdint>
#include <algorithm>
#include <deque>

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

// Native bus transport. Qt's QDBusMessage::service() deliberately hides
// reply senders; a pending-call cookie alone is not sender authentication.
// Keep all notification calls and unicast action signals on one connection.
class NotificationRouter final : public QObject {
public:
    explicit NotificationRouter(QObject *parent=nullptr):QObject(parent) {
        deadline_.setSingleShot(true);
        connect(&deadline_,&QTimer::timeout,this,[this]{pump();});
    }
    ~NotificationRouter() override {disconnectBus();}
    std::function<void(uint32_t,const QString&)> activate;
    std::function<bool(uint32_t)> live;
    void forget(uint32_t pane){
        routes_.forget(pane);
        waiting_.erase(std::remove_if(waiting_.begin(),waiting_.end(),
            [pane](const Notice &n){return n.pane==pane;}),waiting_.end());
    }
    void send(uint32_t pane,const QString &title,const QString &body){
        if(!pane||pending_+waiting_.size()>=64)return;
        waiting_.push_back({pane,title,body});
        if(!bus_&&!connectBus()){waiting_.clear();return;}
        if(!pumping_)pump();
    }
private:
    enum class BodyMode {Unknown,Escaped,Literal};
    enum class Kind {Owner,Start,Capabilities,Notify};
    struct Notice {uint32_t pane;QString title,body;};
    struct Call {
        NotificationRouter *router; Kind kind; uint64_t epoch;
        QByteArray target; uint32_t pane; sd_bus_slot *slot=nullptr;
    };
    static constexpr const char *service="org.freedesktop.Notifications";
    static constexpr const char *path="/org/freedesktop/Notifications";
    static constexpr const char *daemon="org.freedesktop.DBus";
    static constexpr const char *daemonPath="/org/freedesktop/DBus";
    static bool eq(const char *a,const char *b){return a&&b&&std::strcmp(a,b)==0;}
    static bool unique(const QByteArray &name){return name.startsWith(':')&&sd_bus_service_name_is_valid(name.constData())>0;}
    static bool authentic(sd_bus_message *m,const char *sender,uint8_t type,const char *signature){
        uint8_t actual=0;
        return eq(sd_bus_message_get_sender(m),sender)&&sd_bus_message_get_type(m,&actual)>=0&&actual==type&&
            eq(sd_bus_message_get_signature(m,1),signature);
    }
    bool connectBus(){
        if(sd_bus_open_user(&bus_)<0){bus_=nullptr;return false;}
        if(sd_bus_set_exit_on_disconnect(bus_,0)<0||
           sd_bus_add_match_async(bus_,&ownerMatch_,
              "type='signal',sender='org.freedesktop.DBus',path='/org/freedesktop/DBus',interface='org.freedesktop.DBus',member='NameOwnerChanged',arg0='org.freedesktop.Notifications'",
              &ownerSignal,&matchInstalled,this)<0||
           sd_bus_add_match_async(bus_,&noticeMatch_,
              "type='signal',sender='org.freedesktop.Notifications',path='/org/freedesktop/Notifications',interface='org.freedesktop.Notifications'",
              &noticeSignal,&matchInstalled,this)<0){
            disconnectBus();return false;
        }
        return true;
    }
    void disconnectBus(){
        deadline_.stop();retireNotifier(read_);retireNotifier(write_);
        fd_=-1;
        for(auto *call:calls_){sd_bus_slot_unref(call->slot);delete call;}
        calls_.clear();
        ownerMatch_=sd_bus_slot_unref(ownerMatch_);noticeMatch_=sd_bus_slot_unref(noticeMatch_);
        bus_=sd_bus_close_unref(bus_);
        waiting_.clear();pending_=0;matches_=0;queryPending_=false;
        ownerChecked_=false;startAttempted_=false;failed_=false;
        owner_.clear();bodyMode_=BodyMode::Unknown;++generation_;routes_.reset();
    }
    void retireNotifier(QSocketNotifier *&notifier){
        if(notifier){notifier->setEnabled(false);notifier->deleteLater();notifier=nullptr;}
    }
    void refreshEvents(){
        if(!bus_)return;
        if(failed_){disconnectBus();return;}
        const int fd=sd_bus_get_fd(bus_),events=sd_bus_get_events(bus_);
        uint64_t deadline=UINT64_MAX;
        if(fd<0||events<0||sd_bus_get_timeout(bus_,&deadline)<0){disconnectBus();return;}
        if(fd_!=fd){
            retireNotifier(read_);retireNotifier(write_);fd_=fd;
            read_=new QSocketNotifier(fd,QSocketNotifier::Read,this);
            write_=new QSocketNotifier(fd,QSocketNotifier::Write,this);
            connect(read_,&QSocketNotifier::activated,this,[this]{pump();});
            connect(write_,&QSocketNotifier::activated,this,[this]{pump();});
        }
        read_->setEnabled(events&POLLIN);write_->setEnabled(events&POLLOUT);
        deadline_.stop();
        if(deadline!=UINT64_MAX){
            timespec now{};
            if(clock_gettime(CLOCK_MONOTONIC,&now)<0){disconnectBus();return;}
            const uint64_t us=uint64_t(now.tv_sec)*1000000+uint64_t(now.tv_nsec)/1000;
            const uint64_t remaining=deadline>us?deadline-us:0;
            deadline_.start(int(std::min<uint64_t>(INT_MAX,remaining/1000+(remaining%1000!=0))));
        }
    }
    void pump(){
        if(!bus_||pumping_)return;
        pumping_=true;
        unsigned processed=0;
        for(;processed<64&&!failed_;++processed){
            const int r=sd_bus_process(bus_,nullptr);
            if(r<0){failed_=true;break;}
            if(r==0)break;
        }
        // A positive result may have consumed input already buffered in sd-bus,
        // not necessarily still readable on its FD. Yield, then continue only
        // after productive processing, never a repeating speculative poll.
        // Never submit based on a partially drained batch: a buffered
        // NameOwnerChanged may revoke the previous owner's authority.
        // Reentrant send() only queues; the enclosing pump decides when
        // the receive side has really drained.
        if(!failed_&&processed<64)drive();
        pumping_=false;
        refreshEvents();
        if(bus_&&processed==64)deadline_.start(0);
    }
    static int matchInstalled(sd_bus_message *m,void *userdata,sd_bus_error *){
        auto &self=*static_cast<NotificationRouter*>(userdata);
        if(!authentic(m,daemon,SD_BUS_MESSAGE_METHOD_RETURN,""))self.failed_=true;
        else ++self.matches_;
        return 1;
    }
    void setOwner(const QByteArray &next){
        if(owner_!=next){
            owner_=next;++generation_;routes_.reset();bodyMode_=BodyMode::Unknown;
        }
        ownerChecked_=true;
        if(!owner_.isEmpty())startAttempted_=false;
    }
    static int ownerSignal(sd_bus_message *m,void *userdata,sd_bus_error *){
        auto &self=*static_cast<NotificationRouter*>(userdata);
        const char *name=nullptr,*oldOwner=nullptr,*next=nullptr;
        if(authentic(m,daemon,SD_BUS_MESSAGE_SIGNAL,"sss")&&
           eq(sd_bus_message_get_path(m),daemonPath)&&eq(sd_bus_message_get_interface(m),daemon)&&
           eq(sd_bus_message_get_member(m),"NameOwnerChanged")&&
           sd_bus_message_read(m,"sss",&name,&oldOwner,&next)>0&&eq(name,service)){
            const QByteArray old(oldOwner),replacement(next);
            if((old.isEmpty()||unique(old))&&(replacement.isEmpty()||unique(replacement))){
                // A startup query may not yet have established the previous
                // owner. The authenticated daemon event is authoritative.
                self.setOwner(replacement);
            }
        }
        return 1;
    }
    static int noticeSignal(sd_bus_message *m,void *userdata,sd_bus_error *){
        auto &self=*static_cast<NotificationRouter*>(userdata);
        if(self.owner_.isEmpty()||!eq(sd_bus_message_get_path(m),path)||
           !eq(sd_bus_message_get_interface(m),service))return 0;
        const char *member=sd_bus_message_get_member(m),*value=nullptr;
        uint32_t id=0,reason=0;
        if(authentic(m,self.owner_.constData(),SD_BUS_MESSAGE_SIGNAL,"us")&&
           sd_bus_message_read(m,"us",&id,&value)>0){
            if(eq(member,"ActivationToken"))self.routes_.token(id,QString::fromUtf8(value));
            else if(eq(member,"ActionInvoked")&&eq(value,"default")){
                auto route=self.routes_.take(id);
                if(route&&self.activate&&self.live&&self.live(route->pane))self.activate(route->pane,route->token);
            }
        }else if(eq(member,"NotificationClosed")&&
                 authentic(m,self.owner_.constData(),SD_BUS_MESSAGE_SIGNAL,"uu")&&
                 sd_bus_message_read(m,"uu",&id,&reason)>0)self.routes_.close(id);
        return 1;
    }
    static int reply(sd_bus_message *m,void *userdata,sd_bus_error *){
        auto *call=static_cast<Call*>(userdata);
        auto &self=*call->router;
        self.calls_.erase(call);
        std::unique_ptr<Call> guard(call);
        if(call->kind==Kind::Notify)--self.pending_;else self.queryPending_=false;
        self.finish(*call,m);
        sd_bus_slot_unref(call->slot);
        return 1;
    }
    bool submit(Kind kind,const QByteArray &destination,const char *member,const Notice *notice=nullptr){
        sd_bus_message *m=nullptr;
        const bool daemonCall=kind==Kind::Owner||kind==Kind::Start;
        int r=sd_bus_message_new_method_call(bus_,&m,destination.constData(),daemonCall?daemonPath:path,
                                               daemonCall?daemon:service,member);
        if(r>=0){
            if(kind==Kind::Owner)r=sd_bus_message_append(m,"s",service);
            else if(kind==Kind::Start)r=sd_bus_message_append(m,"su",service,uint32_t(0));
            else if(kind==Kind::Notify){
                const auto title=notice->title.toUtf8(),body=(bodyMode_==BodyMode::Literal?
                    notice->body:notice->body.toHtmlEscaped()).toUtf8();
                r=sd_bus_message_append(m,"susss","MyTerm",uint32_t(0),"myterm",title.constData(),body.constData());
                if(r>=0)r=sd_bus_message_append(m,"as",2,"default","Open terminal");
                if(r>=0)r=sd_bus_message_open_container(m,'a',"{sv}");
                if(r>=0)r=sd_bus_message_open_container(m,'e',"sv");
                if(r>=0)r=sd_bus_message_append(m,"sv","desktop-entry","s","myterm");
                if(r>=0)r=sd_bus_message_close_container(m);
                if(r>=0)r=sd_bus_message_close_container(m);
                if(r>=0)r=sd_bus_message_append(m,"i",int32_t(-1));
            }
        }
        auto call=std::make_unique<Call>(Call{this,kind,generation_,destination,notice?notice->pane:0});
        if(r>=0)r=sd_bus_call_async(bus_,&call->slot,m,&reply,call.get(),5000000);
        sd_bus_message_unref(m);
        if(r<0){sd_bus_slot_unref(call->slot);failed_=true;return false;}
        calls_.insert(call.release());
        if(kind==Kind::Notify)++pending_;else queryPending_=true;
        return true;
    }
    void finish(const Call &call,sd_bus_message *m){
        if(call.epoch!=generation_)return;
        if(call.kind==Kind::Owner){
            const char *sender=nullptr;
            if(authentic(m,daemon,SD_BUS_MESSAGE_METHOD_RETURN,"s")&&
               sd_bus_message_read(m,"s",&sender)>0&&unique(QByteArray(sender)))setOwner(sender);
            else {
                const auto *error=sd_bus_message_get_error(m);
                // Only the authenticated daemon may authorize activation.
                if(eq(sd_bus_message_get_sender(m),daemon)&&error&&eq(error->name,
                    "org.freedesktop.DBus.Error.NameHasNoOwner"))ownerChecked_=true;
                else {waiting_.clear();ownerChecked_=false;}
            }
        }else if(call.kind==Kind::Start){
            uint32_t result=0;
            if(authentic(m,daemon,SD_BUS_MESSAGE_METHOD_RETURN,"u")&&
               sd_bus_message_read(m,"u",&result)>0&&(result==1||result==2))ownerChecked_=false;
            else {waiting_.clear();ownerChecked_=false;startAttempted_=false;}
        }else if(call.kind==Kind::Capabilities){
            bodyMode_=BodyMode::Escaped;
            if(owner_!=call.target||!authentic(m,call.target.constData(),SD_BUS_MESSAGE_METHOD_RETURN,"as"))return;
            bool markup=false;unsigned count=0;
            if(sd_bus_message_enter_container(m,'a',"s")<=0)return;
            const char *cap=nullptr;int r=0;
            while((r=sd_bus_message_read(m,"s",&cap))>0){
                if(++count>256)return;
                markup|=eq(cap,"body-markup");
            }
            if(r==0&&sd_bus_message_exit_container(m)>=0&&!markup)bodyMode_=BodyMode::Literal;
        }else{
            uint32_t id=0;
            if(owner_!=call.target||!authentic(m,call.target.constData(),SD_BUS_MESSAGE_METHOD_RETURN,"u")||
               sd_bus_message_read(m,"u",&id)<=0||!id)return;
            if(!live||!live(call.pane)){routes_.close(id);return;}
            routes_.remember(id,call.pane);
        }
    }
    void drive(){
        if(failed_||matches_!=2||waiting_.empty())return;
        if(owner_.isEmpty()){
            if(queryPending_)return;
            if(!ownerChecked_)submit(Kind::Owner,daemon,"GetNameOwner");
            else if(!startAttempted_){startAttempted_=true;submit(Kind::Start,daemon,"StartServiceByName");}
            else {waiting_.clear();ownerChecked_=false;startAttempted_=false;}
            return;
        }
        if(bodyMode_==BodyMode::Unknown){
            if(!queryPending_)submit(Kind::Capabilities,owner_,"GetCapabilities");
            return;
        }
        while(!waiting_.empty()&&!failed_&&pending_<64){
            auto next=std::move(waiting_.front());waiting_.pop_front();
            if(live&&live(next.pane))submit(Kind::Notify,owner_,"Notify",&next);
        }
    }
    sd_bus *bus_=nullptr;
    sd_bus_slot *ownerMatch_=nullptr,*noticeMatch_=nullptr;
    std::unordered_set<Call*> calls_;
    QSocketNotifier *read_=nullptr,*write_=nullptr;
    QTimer deadline_;
    int fd_=-1;
    unsigned pending_=0,matches_=0;
    bool queryPending_=false,ownerChecked_=false,startAttempted_=false,failed_=false,pumping_=false;
    QByteArray owner_;
    uint64_t generation_=0;
    NotificationRoutes routes_;
    BodyMode bodyMode_=BodyMode::Unknown;
    std::deque<Notice> waiting_;
};
