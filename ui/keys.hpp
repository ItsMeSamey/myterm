#pragma once
#include <QKeyEvent>
#include <QGuiApplication>
#include <QStringView>
#include "myterm_ui.h"

static_assert(sizeof(MytermNativeKeyInput)==24 && sizeof(MytermNativeKeyPlan)==28,
              "Native key ABI");

inline uint32_t logicalKey(int k,bool keypad) {
    return myterm_native_logical_key(uint32_t(k),uint8_t(keypad));
}

// Qt supplies only native facts. Linux Wayland/XCB expose XKB scancodes;
// Rust owns evdev translation, modifier ownership, key synthesis and policy.
inline MytermNativeKeyInput nativeKeyInput(const QKeyEvent &e,uint16_t down,
                                         bool release,bool evdev,uint32_t exited) {
    const auto mods=e.modifiers();
    MytermNativeKeyInput input{};
    input.qt_key=uint32_t(e.key());
    input.native_scan=e.nativeScanCode();
    input.modifiers=(mods.testFlag(Qt::ShiftModifier)?1:0)
        |(mods.testFlag(Qt::ControlModifier)?2:0)
        |(mods.testFlag(Qt::AltModifier)?4:0)
        |(mods.testFlag(Qt::MetaModifier)?8:0);
    input.right_mods=down;
    input.flags=(mods.testFlag(Qt::KeypadModifier)?MYTERM_NATIVE_KEYPAD:0)
        |(mods.testFlag(Qt::GroupSwitchModifier)?MYTERM_NATIVE_GROUP_SWITCH:0)
        |(evdev?MYTERM_NATIVE_EVDEV_SCAN:0)
        |(release?MYTERM_NATIVE_RELEASE:0);
    input.exited=exited;
    // Keep Qt's own Unicode case table as the native fact. This runs only
    // for non-ASCII key names, not for ordinary protocol keys or keycodes.
    if(input.qt_key>=0x80&&input.qt_key<=0x10ffff){
        const char32_t cp=char32_t(input.qt_key);
        const auto lower=QString::fromUcs4(&cp,1).toLower().toUcs4();
        if(lower.size()==1)input.unicode_lower=lower[0];
    }
    return input;
}
inline MytermNativeKeyPlan termKey(const QKeyEvent &event,QStringView text,
                                 uint16_t down,bool release,uint32_t exited=0) {
    static const bool evdev=[]{
        const auto platform=QGuiApplication::platformName();
        return platform.startsWith("wayland")||platform=="xcb";
    }();
    const auto input=nativeKeyInput(event,down,release,evdev,exited);
    MytermNativeKeyPlan plan{};
    static_assert(sizeof(QChar)==sizeof(uint16_t),"Qt UTF-16 ABI");
    myterm_native_key_plan(&input,reinterpret_cast<const uint16_t*>(text.data()),
                           size_t(text.size()),&plan);
    return plan;
}
