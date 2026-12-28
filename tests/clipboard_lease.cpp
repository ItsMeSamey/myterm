// Native Qt event-loop and real nonblocking Unix socket fixture. A synthetic
// pane supplies only an identity and socket endpoint (no shell, display,
// compositor, clipboard data or credentials).
#include "clipboard_pane_lease.hpp"
#include <QCoreApplication>
#include <QEventLoop>
#include <QThread>
#include <cstdio>

class FixturePane final : public QObject {
public:
    uint32_t pid=101;
    int opened=0;
    int peer=-1;
    ~FixturePane() override { dropPeer(); }
    uint32_t clipboardShell() const { return pid; }
    int openClipboardLease() {
        int pair[2];
        if(!pid||peer>=0||::socketpair(AF_UNIX,SOCK_STREAM|SOCK_NONBLOCK|SOCK_CLOEXEC,0,pair)!=0)return -1;
        peer=pair[1];++opened;return pair[0];
    }
    bool ack() const {
        constexpr char message[]="{\"ok\":true}\n";
        return peer>=0&&::send(peer,message,sizeof(message)-1,MSG_NOSIGNAL)==sizeof(message)-1;
    }
    bool eof() const {
        char byte;
        return peer>=0&&::recv(peer,&byte,1,MSG_DONTWAIT)==0;
    }
    void dropPeer() { if(peer>=0){::close(peer);peer=-1;} }
};

static void pump(int ms) {
    QElapsedTimer timer;timer.start();
    do {
        QCoreApplication::processEvents(QEventLoop::AllEvents,20);
        QThread::msleep(2);
    } while(timer.elapsed()<ms);
}
template<class Predicate>
static bool waitFor(Predicate predicate,int ms=2000) {
    QElapsedTimer timer;timer.start();
    while(!predicate()&&timer.elapsed()<ms)pump(10);
    return predicate();
}
#define CHECK(condition) do { if(!(condition)){fprintf(stderr,"CLIPBOARD_LEASE FAIL line %d: %s\n",__LINE__,#condition);return 1;} } while(false)

int main(int argc,char **argv) {
    QCoreApplication app(argc,argv);
    FixturePane pane,replacement;
    ClipboardPaneLease<FixturePane> lease(&app);
    lease.select(&pane);
    CHECK(pane.opened==1);
    // A stable valid ACK is a positive control. Repeated genuine transport
    // loss must recover with no focus cycle, even beyond the old lifetime
    // maximum of three connections. An ignored ACK would time out and
    // increase opened, failing the stability assertion.
    for(int epoch=1;epoch<=5;++epoch) {
        CHECK(pane.opened==epoch&&pane.ack());
        pump(850);
        CHECK(pane.opened==epoch&&!pane.eof());
        pane.dropPeer();
        CHECK(waitFor([&]{return pane.opened==epoch+1;}));
    }
    lease.select(nullptr);
    CHECK(pane.eof());pane.dropPeer();
    fprintf(stderr,"CLIPBOARD_LEASE stable ACK/EOF five epochs without focus cycle PASS\n");

    // Immediate ACK/EOF is not a stable epoch; it cannot reset the circuit.
    const int old=pane.opened;
    lease.select(&pane);
    for(int attempt=1;attempt<=3;++attempt) {
        CHECK(pane.opened==old+attempt&&pane.ack());
        pump(20);
        CHECK(pane.opened==old+attempt);
        pane.dropPeer();
        if(attempt<3)CHECK(waitFor([&]{return pane.opened==old+attempt+1;}));
    }
    pump(20);
    lease.retryOnUserInput(&pane);
    CHECK(pane.opened==old+3);
    // Cooldown alone must never create a connection. A new input edge
    // from the exact active pane, not from another pane, can retry.
    pump(1600);
    CHECK(pane.opened==old+3);
    replacement.pid=pane.pid;
    lease.retryOnUserInput(&replacement);
    CHECK(pane.opened==old+3&&replacement.opened==0);
    lease.retryOnUserInput(&pane);
    CHECK(pane.opened==old+4&&pane.ack());
    pump(20);
    lease.retryOnUserInput(&pane);
    CHECK(pane.opened==old+4&&!pane.eof());
    lease.select(nullptr);
    CHECK(pane.eof());pane.dropPeer();
    fprintf(stderr,"CLIPBOARD_LEASE rapid ACK/EOF three-attempt bound PASS\n");
    fprintf(stderr,"CLIPBOARD_LEASE only eligible input after cooldown recovers exhausted lease PASS\n");

    // A silent peer must be closed after the actual ACK timeout, not
    // retained indefinitely or mistaken for a stable epoch. Release the
    // peer endpoint as soon as EOF arrives before allowing the next retry.
    const int silent=pane.opened;
    lease.select(&pane);
    for(int attempt=1;attempt<=3;++attempt) {
        CHECK(pane.opened==silent+attempt&&pane.peer>=0);
        CHECK(waitFor([&]{return pane.eof();},1500));
        pane.dropPeer();
        if(attempt<3)CHECK(waitFor([&]{return pane.opened==silent+attempt+1;}));
    }
    pump(1600);
    CHECK(pane.opened==silent+3);
    // A now-retired or different PTY must not rearm the old lease, even
    // after the elapsed cooldown and even for the same pane object.
    pane.pid=0;
    lease.retryOnUserInput(&pane);
    CHECK(pane.opened==silent+3);
    pane.pid=202;
    lease.retryOnUserInput(&pane);
    CHECK(pane.opened==silent+3);
    lease.select(nullptr);
    pane.pid=101;
    lease.retryOnUserInput(&pane);
    CHECK(pane.opened==silent+3);
    fprintf(stderr,"CLIPBOARD_LEASE no-ACK timeout closes peer and bounds three attempts PASS\n");

    // A pending ACK for an old identity cannot revive it or retry against a
    // replacement. Explicit selection of the current identity is separate.
    lease.select(&pane);
    const int stale=pane.opened;
    pane.pid=202;
    CHECK(pane.ack());
    CHECK(waitFor([&]{return pane.eof();}));
    pane.dropPeer();pump(350);
    CHECK(pane.opened==stale);
    lease.select(&pane);
    CHECK(pane.opened==stale+1&&pane.ack());
    pump(20);
    // Even equal numeric identities cannot preserve a different pane's FD.
    replacement.pid=pane.pid;
    lease.select(&replacement);
    CHECK(pane.eof()&&replacement.opened==1);
    pane.dropPeer();
    CHECK(replacement.ack());
    pump(20);
    lease.select(nullptr);
    CHECK(replacement.eof());
    replacement.dropPeer();pump(350);
    CHECK(pane.opened==stale+1&&replacement.opened==1);
    fprintf(stderr,"CLIPBOARD_LEASE stale identity, distinct pane and revoke PASS\n");
    return 0;
}
