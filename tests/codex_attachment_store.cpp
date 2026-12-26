#include "codex_attachment_store.hpp"
#include <QCoreApplication>
#include <QFile>
#include <QFileInfo>
#include <QTemporaryDir>
#include <cstdio>
#include <cstdlib>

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
        require(a.append("123456","png",record(a1))==Result::Stored,"first pane file");
        require(a.append("7890","jpeg",record(a2))==Result::Stored,"exact pane byte cap");
        const auto before=files(a1);
        require(a.append("1","png",never)==Result::PaneLimit&&files(a1)==before,"pane refusal before write");
        require(b.append("xy","webp",record(b1))==Result::Stored,"second pane global byte cap");
        const auto bBefore=files(b1);
        require(b.append("1","png",never)==Result::ProcessLimit&&files(b1)==bBefore,"global refusal before write");
        Store denied(budget,root.path());
        const auto directories=dirs(root);
        require(denied.append("1234567","png",never)==Result::TooLarge,"single attachment cap");
        require(denied.append("1","png",never)==Result::ProcessLimit&&dirs(root)==directories,"refusal creates no directory");
        require(exact(a1,"123456")&&exact(a2,"7890")&&exact(b1,"xy"),"older draft paths intact");
        require(usageIs(a.usage(),10,2)&&usageIs(budget.usage(),12,3),"exact byte/slot receipt");
        a.close();a.close();
        require(absent(a1)&&absent(a2)&&exact(b1,"xy")&&usageIs(budget.usage(),2,1),"only closed pane releases once");
        require(a.append("1","png",never)==Result::Closed,"closed pane cannot write");
        require(b.append("67890","png",record(b2))==Result::Stored&&usageIs(budget.usage(),7,2),"other pane reuses released quota");
        require(exact(b1,"xy")&&exact(b2,"67890"),"other pane draft intact");
    }
    require(dirs(root).isEmpty(),"destructor retires remaining pane");
    {
        Budget budget({6,20,2,30,3});
        Store a(budget,root.path()),b(budget,root.path());
        QByteArray a1,a2,b1,rejected,shortWrite,late;
        auto record=[](QByteArray &out){return [&out](const QByteArray &path){out=path;return true;};};
        auto never=[](const QByteArray &){require(false,"denied path sent");return false;};
        require(a.append("a","png",record(a1))==Result::Stored&&a.append("b","png",record(a2))==Result::Stored,"exact pane file cap");
        require(a.append("c","png",never)==Result::PaneLimit&&files(a1).size()==2,"tiny-file pane cap");
        require(b.append("d","png",record(b1))==Result::Stored,"exact global file cap");
        require(b.append("e","png",never)==Result::ProcessLimit&&files(b1).size()==1,"tiny-file global cap");
        a.close();
        require(usageIs(budget.usage(),1,1),"file slots released");
        const auto existing=files(b1);
        require(b.append("bad","png",[&](const QByteArray &path){rejected=path;require(exact(path,"bad"),"failed-send sees complete file");return false;})==Result::InputRejected,"failed send");
        require(absent(rejected)&&files(b1)==existing&&usageIs(budget.usage(),1,1),"failed-send reservation released on unlink");
        require(b.append("bad","png",never,[&](QTemporaryFile &file,const QByteArray &data){
            shortWrite=file.fileName().toUtf8();require(file.write(data.left(1))==1,"short write fixture");return false;
        })==Result::IoError,"write failure");
        require(absent(shortWrite)&&files(b1)==existing&&usageIs(budget.usage(),1,1),"short write never publishes and releases quota");
        require(b.append("ok","png",[&](const QByteArray &path){late=path;b.close();require(exact(path,"ok")&&exact(b1,"d"),"reentrant close keeps paths until send returns");return true;})==Result::Stored,"close during send");
        require(absent(late)&&absent(b1)&&usageIs(budget.usage(),0,0),"deferred close releases exactly once");
    }
    require(dirs(root).isEmpty(),"all owned fixture directories removed");
    {
        Budget budget({6,10,4,12,6});
        Store unavailable(budget,root.filePath("absent-parent"));
        require(unavailable.append("a","png",[](const QByteArray &){require(false,"failed directory published");return false;})==Result::IoError,
                "directory creation failure");
        require(usageIs(unavailable.usage(),0,0)&&usageIs(budget.usage(),0,0)&&dirs(root).isEmpty(),
                "failed directory creation does not retain a reservation");
    }
    std::puts("MYTERM_CODEX_ATTACHMENT_BUDGET_PASS");
    return 0;
}
