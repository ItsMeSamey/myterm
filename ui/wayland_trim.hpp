#pragma once
#include <QWidget>
#include <QCoreApplication>
#include <QGuiApplication>
#include <QLibrary>
#include <cstring>
namespace myterm_shm {
struct Plugin {
    QLibrary library;
    using Trim=int(*)(QWidget*);
    using Activate=void(*)(QWidget*,const QString&);
    Trim trim=nullptr;
    Activate activate=nullptr;
    Plugin() {
        const QString dir=QCoreApplication::applicationDirPath();
        for(const QString &path:{dir+"/libmyterm-wayland-trim.so",dir+"/../lib/myterm/libmyterm-wayland-trim.so"}){
            library.setFileName(path);
            if(library.load()){
                trim=reinterpret_cast<Trim>(library.resolve("myterm_trim_wayland_buffers"));
                activate=reinterpret_cast<Activate>(library.resolve("myterm_set_activation_token"));
                if(trim||activate)break;
                library.unload();
            }
        }
    }
};
inline Plugin *plugin(){
    // Optional exact-version private integration, never link it into the app.
    if(std::strcmp(qVersion(),"6.12.1")||!QGuiApplication::platformName().startsWith("wayland"))return nullptr;
    static Plugin instance;
    return &instance;
}
inline int trim(QWidget *widget){
    auto *p=plugin();return p&&p->trim?p->trim(widget):0;
}
inline void activationToken(QWidget *widget,const QString &token){
    if(token.isEmpty())return;
    auto *p=plugin();if(p&&p->activate)p->activate(widget,token);
}
}
