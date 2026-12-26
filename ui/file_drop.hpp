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
    if(limit<=0||!mime||!mime->hasFormat(QStringLiteral("text/uri-list"))||
       !event.possibleActions().testFlag(Qt::CopyAction))return {};
    // Parse the original URI-list, not Qt's possibly filtered/normalized
    // URL view or a text/plain fallback. Bound parse work as well as output.
    const auto raw=mime->data(QStringLiteral("text/uri-list"));
    if(raw.isEmpty()||raw.size()/4>limit)return {};
    QByteArray text;
    auto add=[&](QByteArrayView part){
        if(part.size()>limit-text.size())return false;
        text.append(part.data(),part.size());return true;
    };
    for(auto line:raw.split('\n')){
        if(line.endsWith('\r'))line.chop(1);
        if(line.isEmpty()||line.startsWith('#'))continue;
        const auto encoded=QString::fromUtf8(line);
        if(encoded.toUtf8()!=line)return {};
        for(auto ch:encoded)if(ch.isSpace()||ch.isNull()||ch.category()==QChar::Other_Control)return {};
        QUrl url(encoded,QUrl::StrictMode);
        if(!url.isValid()||!url.isLocalFile()||url.hasQuery()||url.hasFragment()||
           !url.userInfo().isEmpty()||url.port()!=-1)return {};
        // Admit only an empty raw authority or literal localhost, including
        // refusal of empty userinfo delimiters and explicit/empty ports.
        const auto tail=encoded.mid(encoded.indexOf(':')+1);
        if(tail.startsWith("//")){
            const auto authority=tail.mid(2).section('/',0,0);
            if(!authority.isEmpty()&&authority.compare(QStringLiteral("localhost"),Qt::CaseInsensitive)!=0)return {};
        }
        if(!url.host().isEmpty()){
            if(url.host().compare(QStringLiteral("localhost"),Qt::CaseInsensitive)!=0)return {};
            url.setHost(QString());
        }
        const auto path=url.toLocalFile();
        const auto decoded=QByteArray::fromPercentEncoding(url.path(QUrl::FullyEncoded).toUtf8());
        if(decoded!=path.toUtf8()||QString::fromUtf8(decoded)!=path||
           !path.startsWith(QChar('/'))||path.size()>limit-text.size())return {};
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
    if(text.isEmpty())return {};
    return text;
}
inline void finish(QDropEvent &event,bool accepted){
    event.setDropAction(accepted?Qt::CopyAction:Qt::IgnoreAction);
    if(accepted)event.accept();else event.ignore();
}
}
