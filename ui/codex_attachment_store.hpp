#pragma once

#include <QByteArray>
#include <QDir>
#include <QScopeGuard>
#include <QTemporaryDir>
#include <QTemporaryFile>
#include <cstddef>
#include <memory>
#include <utility>

namespace codex_attachments {
struct Limits {
    size_t singleBytes, paneBytes, paneFiles, totalBytes, totalFiles;
};
struct Usage {
    size_t bytes=0, files=0;
};

// Owned by the GUI thread, shared across all panes/windows. Accounting
// measures the bytes and file slots admitted by MyTerm, not external edits.
class Budget {
public:
    explicit Budget(Limits limits):limits_(limits){}
    Budget(const Budget &)=delete;
    Budget &operator=(const Budget &)=delete;
    Usage usage() const{return used_;}
private:
    friend class Store;
    Limits limits_;
    Usage used_;
};
inline Budget &processBudget(){
    static Budget budget({32*1024*1024,64*1024*1024,32,256*1024*1024,128});
    return budget;
}

enum class Result {Stored, TooLarge, PaneLimit, ProcessLimit, IoError, InputRejected, Closed};

struct WriteData {
    bool operator()(QTemporaryFile &file,const QByteArray &data)const{
        return file.write(data)==data.size()&&file.flush();
    }
};

class Store {
public:
    explicit Store(Budget &budget=processBudget(),QString parent={})
        :budget_(budget),parent_(std::move(parent)){}
    ~Store(){close();}
    Store(const Store &)=delete;
    Store &operator=(const Store &)=delete;
    Usage usage()const{return used_;}

    // A successful path may be part of an unsent Codex prompt; never evict
    // it just because the next attachment would exceed a budget.
    template<class Send,class Write=WriteData>
    Result append(const QByteArray &data,const QString &suffix,Send &&send,Write write={}){
        if(closed_||writing_)return Result::Closed;
        if(data.isEmpty())return Result::IoError;
        const auto bytes=size_t(data.size());
        const auto &limit=budget_.limits_;
        if(bytes>limit.singleBytes)return Result::TooLarge;
        if(used_.files>=limit.paneFiles||bytes>limit.paneBytes-used_.bytes)
            return Result::PaneLimit;
        if(budget_.used_.files>=limit.totalFiles||bytes>limit.totalBytes-budget_.used_.bytes)
            return Result::ProcessLimit;
        // Admission happens before any filesystem creation or write.
        used_.bytes+=bytes;++used_.files;
        budget_.used_.bytes+=bytes;++budget_.used_.files;
        writing_=true;
        auto finish=qScopeGuard([this]{writing_=false;if(closed_)clear();});

        if(!dir_)dir_=std::make_unique<QTemporaryDir>(
            (parent_.isEmpty()?QDir::tempPath():parent_)+"/myterm-codex-XXXXXX");
        if(!dir_->isValid()){release(bytes);dir_.reset();return Result::IoError;}

        QTemporaryFile file(dir_->filePath("image-XXXXXX."+suffix));
        bool keep=false;
        auto undo=qScopeGuard([&]{
            if(keep)return;
            // An unsuccessful unlink still occupies the reservation until
            // directory retirement proves it is gone. Never undercount it.
            file.close();
            if(file.fileName().isEmpty()||file.remove()){
                file.setAutoRemove(false);
                release(bytes);
            }
        });
        if(!file.open()||!write(file,data))
            return Result::IoError;
        const auto path=file.fileName().toUtf8();
        file.close();
        if(!send(path))return Result::InputRejected;
        file.setAutoRemove(false);
        keep=true;
        return Result::Stored;
    }

    // Closure can occur inside the send callback. Keep that path valid
    // until the callback returns, then remove this pane's directory.
    void close(){
        closed_=true;
        if(!writing_)clear();
    }

private:
    void release(size_t bytes){
        used_.bytes-=bytes;--used_.files;
        budget_.used_.bytes-=bytes;--budget_.used_.files;
    }
    void clear(){
        if(dir_){
            if(!dir_->remove())return;
            dir_->setAutoRemove(false);
            dir_.reset();
        }
        budget_.used_.bytes-=used_.bytes;
        budget_.used_.files-=used_.files;
        used_={};
    }
    Budget &budget_;
    QString parent_;
    Usage used_;
    std::unique_ptr<QTemporaryDir> dir_;
    bool writing_=false,closed_=false;
};
}
