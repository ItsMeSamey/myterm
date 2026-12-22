#pragma once
#include <QWidget>
#include <QCoreApplication>
#include <QGuiApplication>
#include <QLibrary>
#include <cstring>
namespace myterm_shm {
inline int trim(QWidget *widget) {
    // Optional version-specific plug-in; the main binary never links private
    // Qt APIs and remains runnable after a Qt upgrade.
    if(std::strcmp(qVersion(),"6.12.1") || !QGuiApplication::platformName().startsWith("wayland"))return 0;
    using Fn=int(*)(QWidget*);
    struct Plugin {
        QLibrary library;
        Fn function=nullptr;
        Plugin() {
            const QString dir=QCoreApplication::applicationDirPath();
            for(const QString &path:{dir+"/libmyterm-wayland-trim.so",dir+"/../lib/myterm/libmyterm-wayland-trim.so"}){
                library.setFileName(path);
                if(library.load()){function=reinterpret_cast<Fn>(library.resolve("myterm_trim_wayland_buffers"));if(function)break;library.unload();}
            }
        }
    };
    static Plugin plugin;
    return plugin.function?plugin.function(widget):0;
}
}
