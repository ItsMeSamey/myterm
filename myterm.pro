CONFIG += c++17 release
CONFIG -= debug
TEMPLATE = app
TARGET = myterm
equals(MYTERM_QA, 1) {
    TARGET = myterm-qa
    DEFINES += MYTERM_QA_FIXTURES
}
HEADERS += $$PWD/include/myterm.h $$PWD/include/myterm_ui.h
isEmpty(SMALLTHINGZ_UI): error("Set SMALLTHINGZ_UI to the verified pinned UI source stage")
!include($$quote($$SMALLTHINGZ_UI/native/applications/myterm/myterm.pri)): error("Missing authoritative MyTerm UI module")
INCLUDEPATH += $$PWD/include $$SMALLTHINGZ_UI/qt/include
isEmpty(MYTERM_RUST_LIB): MYTERM_RUST_LIB = $$PWD/target/release/libmyterm_core.a
isEmpty(MYTERM_BUILD_VERSION): MYTERM_BUILD_VERSION = 0.1.0
DEFINES += MYTERM_BUILD_VERSION=\\\"$$MYTERM_BUILD_VERSION\\\"
LIBS += $$MYTERM_RUST_LIB -ldl -lpthread -lm -lzstd
PRE_TARGETDEPS += $$MYTERM_RUST_LIB
QMAKE_CXXFLAGS_RELEASE -= -O2
QMAKE_CXXFLAGS_RELEASE += -O3 -ffunction-sections -fdata-sections
QMAKE_LFLAGS_RELEASE += -Wl,--gc-sections
# Arch package targets glibc >= 2.36. Keep direct builds compatible with
# older loaders unless the packager explicitly selects packed relocations.
MYTERM_PACK_RELR = $$(MYTERM_PACK_RELR)
equals(MYTERM_PACK_RELR, 1): QMAKE_LFLAGS_RELEASE += -Wl,-z,pack-relative-relocs
