#pragma once
#include <QByteArray>
#include <QByteArrayView>
#include <QDropEvent>
#include <QMimeData>
#include <QUrl>
#include <optional>

namespace terminal_file_drop {
// A local URI list is pasted as POSIX-shell-quoted words, never a command
// or a synthetic key press. Do not transform control/ambiguous paths into
// different files. No stat/open/copy of the dropped files is required.
inline std::optional<QByteArray> payload(const QDropEvent &event,qsizetype limit){
    const auto *mime=event.mimeData();
    if(limit<=0||!mime||!mime->hasUrls()||!event.possibleActions().testFlag(Qt::CopyAction))return {};
    const auto urls=mime->urls();
    if(urls.isEmpty())return {};
    QByteArray text;
    auto add=[&](QByteArrayView part){
        if(part.size()>limit-text.size())return false;
        text.append(part.data(),part.size());return true;
    };
    for(auto url:urls){
        if(!url.isValid()||!url.isLocalFile()||url.hasQuery()||url.hasFragment())return {};
        if(!url.host().isEmpty()){
            if(url.host().compare(QStringLiteral("localhost"),Qt::CaseInsensitive)!=0)return {};
            url.setHost(QString());
        }
        const auto path=url.toLocalFile();
        if(!path.startsWith(QChar('/'))||path.size()>limit-text.size())return {};
        for(const auto ch:path){
            const auto c=ch.unicode();
            if(c<=0x1f||(c>=0x7f&&c<=0x9f)||c==0xfffd||c==0x2028||c==0x2029)return {};
        }
        const auto utf8=path.toUtf8();
        if(QString::fromUtf8(utf8)!=path)return {};
        if(!text.isEmpty()&&!add(" "))return {};
        if(!add("'"))return {};
        // Append runs, not one allocation per byte.
        qsizetype start=0;
        for(qsizetype i=0;i<utf8.size();++i){
            if(utf8[i]!='\'')continue;
            if(!add(QByteArrayView(utf8).sliced(start,i-start))||!add("'\\''"))return {};
            start=i+1;
        }
        if(!add(QByteArrayView(utf8).sliced(start))||!add("'"))return {};
    }
    return text;
}
inline void finish(QDropEvent &event,bool accepted){
    event.setDropAction(accepted?Qt::CopyAction:Qt::IgnoreAction);
    if(accepted)event.accept();else event.ignore();
}
}
