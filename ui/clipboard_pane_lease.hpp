#pragma once
#include <QByteArray>
#include <QElapsedTimer>
#include <QJsonDocument>
#include <QJsonObject>
#include <QObject>
#include <QPointer>
#include <QSocketNotifier>
#include <QTimer>
#include <cerrno>
#include <cstdint>
#include <sys/socket.h>
#include <unistd.h>

// MyWM's optional clipboard authority is a lease tied to the control
// connection, not a grant that survives a dropped replacement message. The
// previous socket is shut down synchronously before switching panes. The only
// idle resource is the acknowledged socket; no periodic timer, polling or
// clipboard contents are involved.
template<class Pane>
class ClipboardPaneLease final : public QObject {
public:
    explicit ClipboardPaneLease(QObject *parent):QObject(parent),notifier_(QSocketNotifier::Read,this){
        notifier_.setEnabled(false);
        timer_.setSingleShot(true);
        connect(&notifier_,&QSocketNotifier::activated,this,[this]{readReady();});
        connect(&timer_,&QTimer::timeout,this,[this]{
            if(fd_>=0)failed();else attempt();
        });
    }
    ~ClipboardPaneLease()override{closeSocket();}
    void select(Pane *view,bool refresh=false){
        const uint32_t pid=view?view->clipboardShell():0;
        if(!pid)view=nullptr;
        if(view==desired_&&pid==pid_&&!refresh)return;
        // Revoke even an in-flight old registration. The compositor checks
        // EOF on every authorization; no stale lease if its queue is full.
        closeSocket();desired_=view;pid_=pid;attempts_=0;
        if(desired_)attempt();
    }
private:
    void closeSocket(){
        timer_.stop();
        if(fd_>=0){notifier_.setEnabled(false);::shutdown(fd_,SHUT_RDWR);::close(fd_);fd_=-1;}
        acknowledged_=false;acknowledgedAge_.invalidate();reply_.clear();
    }
    void attempt(){
        if(!desired_||desired_->clipboardShell()!=pid_||attempts_>=3)return;
        ++attempts_;
        fd_=desired_->openClipboardLease();
        if(fd_<0){failed();return;}
        notifier_.setSocket(fd_);notifier_.setEnabled(true);
        timer_.start(ackTimeoutMs); // only for an outstanding ACK; never repeats idle
    }
    void failed(){
        // Retry budget belongs to an outage, not to the pane's lifetime.
        // Only a valid ACK that survived a full ACK-timeout interval can
        // establish a stable connection epoch. Short ACK/EOF churn consumes
        // the same finite three attempts as connect/ACK failures.
        const bool stable=acknowledged_&&acknowledgedAge_.isValid()
            &&acknowledgedAge_.elapsed()>=ackTimeoutMs;
        closeSocket();
        if(!desired_||!pid_||desired_->clipboardShell()!=pid_)return;
        if(stable)attempts_=0;
        if(attempts_<3)timer_.start(attempts_==1?40:150);
    }
    void readReady(){
        if(fd_<0)return;
        // ACK/readiness never admits a retired or replaced local pane.
        // The compositor still authenticates every new lease independently.
        if(!desired_||!pid_||desired_->clipboardShell()!=pid_){failed();return;}
        char buf[256];
        const auto n=::recv(fd_,buf,sizeof(buf),MSG_DONTWAIT);
        if(n<0&&(errno==EAGAIN||errno==EWOULDBLOCK||errno==EINTR))return;
        if(n<=0||acknowledged_||reply_.size()+n>1024){failed();return;}
        reply_.append(buf,qsizetype(n));
        const auto newline=reply_.indexOf('\n');
        if(newline<0)return;
        // Only accept a single response line; no extra application data.
        const auto response=QJsonDocument::fromJson(reply_.left(newline));
        if(newline!=reply_.size()-1||!response.isObject()||
            !response.object().value(QStringLiteral("ok")).toBool()){failed();return;}
        acknowledged_=true;acknowledgedAge_.start();timer_.stop();reply_.clear();
        // Keep read notifier active so compositor revocation/HUP invalidates
        // this local lease. No additional requests on the acknowledged stream.
    }
    static constexpr int ackTimeoutMs=750;
    QElapsedTimer acknowledgedAge_;
    QPointer<Pane> desired_;
    uint32_t pid_=0;
    int fd_=-1,attempts_=0;
    bool acknowledged_=false;
    QSocketNotifier notifier_;
    QTimer timer_;
    QByteArray reply_;
};
