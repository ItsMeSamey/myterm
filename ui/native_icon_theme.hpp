#pragma once
#include <QDir>
#include <QFileInfo>
#include <QFileSystemWatcher>
#include <QIcon>
#include <QSettings>
#include <QStandardPaths>
#include <QTimer>
#include "system_palette.hpp"
#include <functional>
#include <utility>

// Qt's GTK3 platform on Wayland can report Adwaita even when the desktop
// explicitly chose another installed icon theme. Respect that configured
// KDE icon choice locally. Generic MyWM Qt also needs configured system colors.
class NativeIconTheme final : public QObject {
public:
    explicit NativeIconTheme(QObject *parent,std::function<void()> changed)
        :QObject(parent),changed_(std::move(changed)){
        enabled_=qEnvironmentVariable("MYTERM_DESKTOP_THEME")!="0";
        if(!enabled_)return;
        config_=QDir(QStandardPaths::writableLocation(QStandardPaths::GenericConfigLocation)).filePath("kdeglobals");
        delay_.setSingleShot(true);delay_.setInterval(100);
        connect(&watcher_,&QFileSystemWatcher::fileChanged,this,[this]{delay_.start();});
        // Atomic replacement and new/deleted configuration files.
        connect(&watcher_,&QFileSystemWatcher::directoryChanged,this,[this]{
            // Ignore unrelated config-directory writes while the file is
            // still watched; fileChanged covers in-place modifications.
            if(QFileInfo(config_).isFile()!=watcher_.files().contains(config_))delay_.start();
        });
        connect(&delay_,&QTimer::timeout,this,[this]{
            watchConfig();
            const auto old=qApp->palette();
            systemPalette_=SystemPalette::apply();
            if((apply()||old!=qApp->palette())&&changed_)changed_();
        });
        watchConfig();systemPalette_=SystemPalette::apply();apply();
    }
    static QString configured(const QStringList &roots){
        for(const auto &location:QStandardPaths::standardLocations(QStandardPaths::GenericConfigLocation)){
            QSettings settings(QDir(location).filePath("kdeglobals"),QSettings::IniFormat);
            const auto name=settings.value("Icons/Theme").toString().trimmed();
            if(name.isEmpty())continue;
            if(name=="."||name==".."||name.contains('/')||name.contains('\\'))return {};
            for(const auto &root:roots)
                if(QFileInfo(QDir(root).filePath(name+"/index.theme")).isFile())return name;
            return {}; // Invalid explicit choice: native Qt fallback.
        }
        return {};
    }
    bool apply(){
        if(!enabled_)return false;
        auto roots=QIcon::themeSearchPaths();
        for(const auto &root:QStandardPaths::locateAll(QStandardPaths::GenericDataLocation,"icons",QStandardPaths::LocateDirectory))
            if(!roots.contains(root))roots<<root;
        const auto before=QIcon::themeName();
        const bool rootsChanged=roots!=QIcon::themeSearchPaths();
        if(rootsChanged)QIcon::setThemeSearchPaths(roots);
        auto selected=configured(roots);
        if(systemPalette_&&(selected=="breeze"||selected=="breeze-dark")){
            const auto p=qApp->palette();
            const auto variant=p.color(QPalette::Window).lightness()<p.color(QPalette::WindowText).lightness()?QStringLiteral("breeze-dark"):QStringLiteral("breeze");
            for(const auto &root:roots)if(QFileInfo(QDir(root).filePath(variant+"/index.theme")).isFile()){selected=variant;break;}
        }
        if(!selected.isEmpty()){
            if(QIcon::themeName()!=selected){
                QIcon::setThemeName(selected);overridden_=true;
            }
        }else if(overridden_){
            QIcon::setThemeName(QString());overridden_=false;
        }
        // Some Qt platform loaders reset the path list to :/icons when
        // an explicit theme is cleared. Keep the validated native roots.
        if(roots!=QIcon::themeSearchPaths())QIcon::setThemeSearchPaths(roots);
        return rootsChanged||before!=QIcon::themeName();
    }
private:
    void watchConfig(){
        const auto directory=QFileInfo(config_).absolutePath();
        if(QFileInfo(directory).isDir()&&!watcher_.directories().contains(directory))watcher_.addPath(directory);
        if(QFileInfo(config_).isFile()&&!watcher_.files().contains(config_))watcher_.addPath(config_);
    }
    QFileSystemWatcher watcher_;
    QTimer delay_;
    std::function<void()> changed_;
    QString config_;
    bool enabled_=false,overridden_=false,systemPalette_=false;
};
