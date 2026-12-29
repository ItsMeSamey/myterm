#include "codex_attachment_store.hpp"
#include <QCoreApplication>
#include <QFile>
#include <QFileInfo>
#include <QTemporaryDir>
#include <cstdio>
#include <cstdlib>
#ifdef Q_OS_LINUX
#include <csignal>
#include <cstring>
#include <cerrno>
#include <sys/resource.h>
#endif

using namespace codex_attachments;
static void require(bool ok,const char *message){
    if(!ok){std::fprintf(stderr,"attachment fixture: %s\n",message);std::exit(1);}
}
static bool exact(const QByteArray &file,const QByteArray &data){
    QFile f(QString::fromUtf8(file));
    return f.open(QIODevice::ReadOnly)&&f.readAll()==data;
}
static bool absent(const QByteArray &file){return !QFileInfo::exists(QString::fromUtf8(file));}
static bool usageIs(Usage usage,size_t bytes,size_t files){return usage.bytes==bytes&&usage.files==files;}
static QStringList dirs(const QTemporaryDir &root){
    return QDir(root.path()).entryList(QDir::Dirs|QDir::NoDotAndDotDot|QDir::Hidden,QDir::Name);
}
static QStringList files(const QByteArray &path){
    return QDir(QFileInfo(QString::fromUtf8(path)).absolutePath()).entryList(QDir::Files|QDir::Hidden,QDir::Name);
}

int main(int argc,char **argv){
    QCoreApplication app(argc,argv);
    QTemporaryDir root(QDir::tempPath()+"/myterm-attachment-fixture-XXXXXX");
    require(root.isValid(),"private fixture directory");
    {
        Budget budget({6,10,4,12,6});
        Store a(budget,root.path()),b(budget,root.path());
        QByteArray a1,a2,b1,b2;
        auto record=[](QByteArray &out){return [&out](const QByteArray &path){out=path;return true;};};
        auto never=[](const QByteArray &){require(false,"denied path sent");return false;};
        require(a.append("123456","png",record(a1)).code==Result::Stored,"first pane file");
        require(a.append("7890","jpeg",record(a2)).code==Result::Stored,"exact pane byte cap");
        const auto before=files(a1);
        require(a.append("1","png",never).code==Result::PaneLimit&&files(a1)==before,"pane refusal before write");
        require(b.append("xy","webp",record(b1)).code==Result::Stored,"second pane global byte cap");
        const auto bBefore=files(b1);
        require(b.append("1","png",never).code==Result::ProcessLimit&&files(b1)==bBefore,"global refusal before write");
        Store denied(budget,root.path());
        const auto directories=dirs(root);
        require(denied.append("1234567","png",never).code==Result::TooLarge,"single attachment cap");
        require(denied.append("1","png",never).code==Result::ProcessLimit&&dirs(root)==directories,"refusal creates no directory");
        require(exact(a1,"123456")&&exact(a2,"7890")&&exact(b1,"xy"),"older draft paths intact");
        require(usageIs(a.usage(),10,2)&&usageIs(budget.usage(),12,3),"exact byte/slot receipt");
        a.close();a.close();
        require(absent(a1)&&absent(a2)&&exact(b1,"xy")&&usageIs(budget.usage(),2,1),"only closed pane releases once");
        require(a.append("1","png",never).code==Result::Closed,"closed pane cannot write");
        require(b.append("67890","png",record(b2)).code==Result::Stored&&usageIs(budget.usage(),7,2),"other pane reuses released quota");
        require(exact(b1,"xy")&&exact(b2,"67890"),"other pane draft intact");
    }
    require(dirs(root).isEmpty(),"destructor retires remaining pane");
    {
        Budget budget({6,20,2,30,3});
        Store a(budget,root.path()),b(budget,root.path());
        QByteArray a1,a2,b1,rejected,shortWrite,late;
        auto record=[](QByteArray &out){return [&out](const QByteArray &path){out=path;return true;};};
        auto never=[](const QByteArray &){require(false,"denied path sent");return false;};
        require(a.append("a","png",record(a1)).code==Result::Stored&&a.append("b","png",record(a2)).code==Result::Stored,"exact pane file cap");
        require(a.append("c","png",never).code==Result::PaneLimit&&files(a1).size()==2,"tiny-file pane cap");
        require(b.append("d","png",record(b1)).code==Result::Stored,"exact global file cap");
        require(b.append("e","png",never).code==Result::ProcessLimit&&files(b1).size()==1,"tiny-file global cap");
        a.close();
        require(usageIs(budget.usage(),1,1),"file slots released");
        const auto existing=files(b1);
        require(b.append("bad","png",[&](const QByteArray &path){rejected=path;require(exact(path,"bad"),"failed-send sees complete file");return false;}).code==Result::InputRejected,"failed send");
        require(absent(rejected)&&files(b1)==existing&&usageIs(budget.usage(),1,1),"failed-send reservation released on unlink");
        const auto shortResult=b.append("bad","png",never,[&](QTemporaryFile &file,const QByteArray &data){
            shortWrite=file.fileName().toUtf8();require(file.write(data.left(1))==1,"short write fixture");
            return QStringLiteral("Fixture wrote 1 of %1 bytes").arg(data.size());
        });
        require(shortResult.code==Result::IoError&&shortResult.detail=="Fixture wrote 1 of 3 bytes","exact short-write detail");
        require(absent(shortWrite)&&files(b1)==existing&&usageIs(budget.usage(),1,1),"short write never publishes and releases quota");
        require(b.append("ok","png",[&](const QByteArray &path){late=path;b.close();require(exact(path,"ok")&&exact(b1,"d"),"reentrant close keeps paths until send returns");return true;}).code==Result::Stored,"close during send");
        require(absent(late)&&absent(b1)&&usageIs(budget.usage(),0,0),"deferred close releases exactly once");
    }
    require(dirs(root).isEmpty(),"all owned fixture directories removed");
    {
        Budget budget({6,10,4,12,6});
        const auto parent=root.filePath("absent-parent");
        Store unavailable(budget,parent);
        const auto never=[](const QByteArray &){require(false,"failed attachment published");return false;};
        QTemporaryDir native(parent+"/myterm-codex-XXXXXX");
        require(!native.isValid()&&!native.errorString().isEmpty(),"actual Qt directory error");
        const auto missing=unavailable.append("a","png",never);
        require(missing.code==Result::IoError&&missing.detail.contains(parent)&&missing.detail.contains(native.errorString()),
                "directory creation failure preserves exact Qt error and parent");
        require(usageIs(unavailable.usage(),0,0)&&usageIs(budget.usage(),0,0)&&dirs(root).isEmpty(),
                "failed directory creation does not retain a reservation");
        Store openFailure(budget,root.path());
        const auto badOpen=openFailure.append("a","no-such-dir/png",never);
        QTemporaryFile nativeOpen(root.filePath("no-such-dir/image-XXXXXX.png"));
        require(!nativeOpen.open()&&!nativeOpen.errorString().isEmpty(),"actual Qt open error");
        require(badOpen.code==Result::IoError&&badOpen.detail.startsWith("Open attachment file ")&&
                badOpen.detail.contains("no-such-dir/png")&&badOpen.detail.contains(nativeOpen.errorString()),
                "actual Qt attachment file-open failure preserves native cause");
        require(usageIs(openFailure.usage(),0,0)&&usageIs(budget.usage(),0,0),"failed open releases reservation");
        const auto closedWrite=openFailure.append("a","png",never,[](QTemporaryFile &file,const QByteArray &data){
            file.close();
            return WriteData{}(file,data);
        });
        require(closedWrite.code==Result::IoError&&closedWrite.detail.startsWith("Attachment file is not open: "),
                "write to a closed file preserves exact operation");
        require(usageIs(openFailure.usage(),0,0)&&usageIs(budget.usage(),0,0),"failed write releases reservation");
        const auto rejected=openFailure.append("ok","png",[](const QByteArray &){return false;});
        require(rejected.code==Result::InputRejected&&rejected.detail=="Terminal did not queue the attachment path",
                "rejected path is not represented as a successful paste");
        require(usageIs(openFailure.usage(),0,0)&&usageIs(budget.usage(),0,0),"rejected path releases reservation");
    }
#ifdef Q_OS_LINUX
    // Exercise actual kernel partial-write/EFBIG and buffered flush errors.
    // The limit is confined to this synthetic test process, never the app.
    {
        struct rlimit saved{};
        require(getrlimit(RLIMIT_FSIZE,&saved)==0,"read process fixture write limit");
        const auto oldSignal=std::signal(SIGXFSZ,SIG_IGN);
        require(oldSignal!=SIG_ERR,"ignore process-local fixture write-limit signal");
        auto restore=qScopeGuard([&]{require(setrlimit(RLIMIT_FSIZE,&saved)==0,"restore fixture write limit");std::signal(SIGXFSZ,oldSignal);});
        struct rlimit limited=saved;
        limited.rlim_cur=2;
        require(setrlimit(RLIMIT_FSIZE,&limited)==0,"set process-local fixture write limit");
        struct Unbuffered : QTemporaryFile {
            using QTemporaryFile::QTemporaryFile;
            using QTemporaryFile::open;
        } direct(root.filePath("actual-short-XXXXXX"));
        require(direct.open(QIODevice::ReadWrite|QIODevice::Unbuffered),"native unbuffered fixture");
        const auto shortError=WriteData{}(direct,"abc");
        require(shortError.startsWith("Write attachment file ")&&
                (shortError.contains("wrote 2 of 3 bytes")||
                 (direct.error()!=QFileDevice::NoError&&shortError.contains(direct.errorString()))),
                "actual kernel short write retains byte count or native error");
        direct.close();

        QTemporaryFile nativeFlush(root.filePath("actual-flush-XXXXXX"));
        require(nativeFlush.open(),"native buffered fixture");
        require(nativeFlush.write("abc")==3,"buffered write");
        errno=0;
        const bool flushed=nativeFlush.flush();
        const auto flushErrno=errno;
        require(!flushed&&flushErrno==EFBIG,"actual native flush reports EFBIG despite generic Qt wording");
        const auto qtFlushError=nativeFlush.errorString();
        nativeFlush.close();
        Budget budget({6,10,4,12,6});
        Store buffered(budget,root.path());
        const auto failed=buffered.append("abc","png",[](const QByteArray &){require(false,"failed flush published");return false;});
        require(failed.code==Result::IoError&&failed.detail.startsWith("Flush attachment file ")&&
                failed.detail.contains(QString::fromLocal8Bit(std::strerror(EFBIG)))&&failed.detail.contains(qtFlushError),
                "actual buffered flush retains kernel error");
        require(usageIs(buffered.usage(),0,0)&&usageIs(budget.usage(),0,0),"actual write-limit failure preserves budget");
    }
#endif
    std::puts("MYTERM_CODEX_ATTACHMENT_BUDGET_PASS");
    return 0;
}
