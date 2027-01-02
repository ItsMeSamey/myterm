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
# Keep the pinned source cache immutable. Production and QA compile the
# same build-local correction until it is part of the shared UI revision.
MYTERM_FRONTEND = $$SMALLTHINGZ_UI/native/applications/myterm
MYTERM_MAIN = $$MYTERM_FRONTEND/main.cpp
SOURCES -= $$MYTERM_MAIN
INCLUDEPATH += $$MYTERM_FRONTEND
frontend_patch.input = MYTERM_MAIN
frontend_patch.output = patched/main.cpp
MYTERM_PATCH = $$PWD/patches/myterm/frontend.patch
MYTERM_COMPOSER = $$PWD/scripts/compose-frontend.sh
frontend_patch.depends = $$MYTERM_PATCH $$MYTERM_COMPOSER $$HEADERS
frontend_patch.commands = sh $$shell_quote($$MYTERM_COMPOSER) ${QMAKE_FILE_IN} $$shell_quote($$MYTERM_PATCH) ${QMAKE_FILE_OUT}
frontend_patch.variable_out = SOURCES
frontend_patch.CONFIG += target_predeps
QMAKE_EXTRA_COMPILERS += frontend_patch
INCLUDEPATH += $$PWD/include $$SMALLTHINGZ_UI/qt/include
isEmpty(MYTERM_RUST_LIB): MYTERM_RUST_LIB = $$PWD/target/release/libmyterm_core.a
isEmpty(MYTERM_BUILD_VERSION): MYTERM_BUILD_VERSION = 0.1.0
DEFINES += MYTERM_BUILD_VERSION=\\\"$$MYTERM_BUILD_VERSION\\\"
LIBS += $$MYTERM_RUST_LIB -ldl -lpthread -lm -lzstd
PRE_TARGETDEPS += $$MYTERM_RUST_LIB
# Arch Qt exports protected data. PIE alone can emit COPY relocations
# for Qt metaobjects. Use GOT-based references even in executable objects.
linux: QMAKE_CXXFLAGS += -fPIC
QMAKE_CXXFLAGS_RELEASE -= -O2
QMAKE_CXXFLAGS_RELEASE += -O3 -ffunction-sections -fdata-sections
QMAKE_LFLAGS_RELEASE += -Wl,--gc-sections
# Arch package targets glibc >= 2.36. Keep direct builds compatible with
# older loaders unless the packager explicitly selects packed relocations.
MYTERM_PACK_RELR = $$(MYTERM_PACK_RELR)
equals(MYTERM_PACK_RELR, 1): QMAKE_LFLAGS_RELEASE += -Wl,-z,pack-relative-relocs
