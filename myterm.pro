QT += widgets dbus
CONFIG += c++17 release
CONFIG -= debug
TEMPLATE = app
TARGET = myterm
SOURCES += $$PWD/ui/main.cpp
HEADERS += $$PWD/include/myterm.h $$PWD/include/myterm_ui.h $$PWD/ui/notification_router.hpp $$PWD/ui/native_icon_theme.hpp $$PWD/ui/system_palette.hpp $$PWD/ui/overview_scroll_style.hpp $$PWD/ui/file_drop.hpp $$PWD/ui/codex_attachment_store.hpp $$PWD/ui/clipboard_pane_lease.hpp
INCLUDEPATH += $$PWD/include
isEmpty(MYTERM_RUST_LIB): MYTERM_RUST_LIB = $$PWD/target/release/libmyterm_core.a
isEmpty(MYTERM_BUILD_VERSION): MYTERM_BUILD_VERSION = 0.1.0
DEFINES += MYTERM_BUILD_VERSION=\\\"$$MYTERM_BUILD_VERSION\\\"
LIBS += $$MYTERM_RUST_LIB -ldl -lpthread -lm -lzstd
PRE_TARGETDEPS += $$MYTERM_RUST_LIB
QMAKE_CXXFLAGS_RELEASE += -ffunction-sections -fdata-sections
QMAKE_LFLAGS_RELEASE += -Wl,--gc-sections
