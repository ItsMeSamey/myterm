// Differential oracle: compare the actual native Rust ABI against the frozen
// v18 Qt implementation across physical/scancode, Unicode and modifier paths.
// No PTY or compositor is needed; Wayland/XCB scan facts are explicit.
#include "../ui/keys.hpp"
#include "native_key_reference.hpp"
#include <array>
#include <cstdlib>
#include <cstdio>
#include <vector>

struct Case {
    int key;
    uint32_t scan;
    Qt::KeyboardModifiers modifiers;
    QString text;
    uint16_t down=0;
    bool release=false;
    uint32_t exited=0;
};
int main(int argc,char **argv) {
    QGuiApplication app(argc,argv);
    size_t tested=0;
    auto compare=[&](const Case &c,const QString &platform) {
        QKeyEvent event(c.release?QEvent::KeyRelease:QEvent::KeyPress,c.key,c.modifiers,
                        c.scan,0,0,c.text,false,1);
        const auto expected=v18_reference::termKey(&event,c.down,c.release,platform);
        const auto source=event.text();
        const auto input=nativeKeyInput(event,c.down,c.release,
                                        platform.startsWith("wayland")||platform=="xcb",c.exited);
        MytermNativeKeyPlan actual{};
        if(!myterm_native_key_plan(&input,reinterpret_cast<const uint16_t*>(source.constData()),
                                  size_t(source.size()),&actual))std::abort();
        const auto logical=v18_reference::logicalKey(c.key,c.modifiers.testFlag(Qt::KeypadModifier));
        const auto expectedPolicy=c.release?0:myterm_pane_key_policy(logical,input.modifiers,
            c.key>=0&&c.key<=0x10ffff?uint32_t(c.key):0,c.key==Qt::Key_Backtab,c.exited);
        QByteArray text;
        if(actual.text_kind==MYTERM_NATIVE_TEXT_ORIGINAL)text=source.toUtf8();
        else if(actual.text_kind==MYTERM_NATIVE_TEXT_SYNTHESIZED)
            text=QByteArray(reinterpret_cast<const char*>(actual.text_bytes),actual.text_len);
        if(actual.logical!=logical||logicalKey(c.key,c.modifiers.testFlag(Qt::KeypadModifier))!=logical||
           actual.key!=expected.key||actual.base!=expected.base||actual.mods!=expected.mods||
           actual.consumed!=expected.consumed||actual.policy!=expectedPolicy||text!=expected.text){
            fprintf(stderr,"KEY PARITY FAIL key=%x scan=%u platform=%s mods=%x down=%x release=%d text=%s\n"
                   "  expected key/base/mods/consumed=%u/%u/%x/%x text=%s\n"
                   "  actual   key/base/mods/consumed=%u/%u/%x/%x text=%s policy=%u/%u logical=%u/%u\n",
                   c.key,c.scan,qPrintable(platform),unsigned(c.modifiers),unsigned(c.down),c.release,
                   c.text.toUtf8().toHex().constData(),expected.key,expected.base,expected.mods,expected.consumed,
                   expected.text.toHex().constData(),actual.key,actual.base,actual.mods,actual.consumed,
                   text.toHex().constData(),actual.policy,expectedPolicy,actual.logical,logical);
            std::exit(1);
        }
        ++tested;
    };
    const std::array<QString,3> platforms{QStringLiteral("wayland"),QStringLiteral("xcb"),QStringLiteral("offscreen")};
    const std::array<Qt::KeyboardModifiers,8> modifiers{
        Qt::NoModifier,Qt::ShiftModifier,Qt::ControlModifier,Qt::ControlModifier|Qt::ShiftModifier,
        Qt::AltModifier,Qt::MetaModifier,Qt::KeypadModifier,Qt::ControlModifier|Qt::AltModifier|Qt::GroupSwitchModifier
    };
    // Every v18 evdev mapping and unmapped neighboring code, including scan
    // underflow/unknown. Compare both XKB platforms and no-native fallback.
    for(const auto &platform:platforms)
        for(uint32_t scan=0;scan<=263;++scan)
            for(bool release:{false,true})compare({Qt::Key_unknown,scan,Qt::NoModifier,{},0,release},platform);
    // Every ASCII logical key and the contiguous documented Qt special
    // range. Qt native zero/portable keyboard fallback is exactly retained.
    for(const auto &platform:platforms)
        for(const auto mods:modifiers)
            for(uint32_t key=0;key<=0x7f;++key)
                compare({int(key),0,mods,QString(QChar(ushort(key)))},platform);
    for(const auto &platform:platforms)
        for(const auto mods:modifiers)
            for(uint32_t key=0x01000000;key<=0x01000060;++key)
                compare({int(key),0,mods,{}},platform);
    const std::vector<Case> cases{
        {Qt::Key_Q,30+8,Qt::NoModifier,"q"}, // AZERTY physical/logical mismatch
        {Qt::Key_Q,16+8,Qt::ControlModifier|Qt::AltModifier|Qt::GroupSwitchModifier,"@",1<<8},
        {Qt::Key_Backtab,15+8,Qt::ControlModifier,{}},
        {Qt::Key_Backtab,15+8,Qt::ControlModifier|Qt::ShiftModifier,{}},
        {Qt::Key_Shift,54+8,Qt::NoModifier,{},0,false},
        {Qt::Key_Shift,54+8,Qt::ShiftModifier,{},1<<6,true},
        {Qt::Key_Control,97+8,Qt::NoModifier,{},0,false},
        {Qt::Key_Control,97+8,Qt::ControlModifier,{},1<<7,true},
        {Qt::Key_AltGr,100+8,Qt::ControlModifier|Qt::AltModifier|Qt::GroupSwitchModifier,{},1<<8,true},
        {Qt::Key_Meta,126+8,Qt::MetaModifier,{},1<<9,true},
        {Qt::Key_C,46+8,Qt::ControlModifier|Qt::ShiftModifier,QString(QChar(3)),1<<7},
        {Qt::Key_V,47+8,Qt::ControlModifier|Qt::ShiftModifier,QString(QChar(22)),1<<7},
        {Qt::Key_A,30+8,Qt::NoModifier,"A"},
        {Qt::Key_A,30+8,Qt::ShiftModifier,"a"},
        {Qt::Key_A,30+8,Qt::ShiftModifier,"A"},
        {Qt::Key_4,75+8,Qt::KeypadModifier,"4"},
        {Qt::Key_Left,75+8,Qt::KeypadModifier,{}},
        {Qt::Key_PageUp,73+8,Qt::KeypadModifier|Qt::ShiftModifier,{}},
        {Qt::Key_Enter,96+8,Qt::KeypadModifier,{},0,false,1},
        {Qt::Key_Return,28+8,Qt::NoModifier,{},0,false,1},
        {Qt::Key_Dead_Acute,0,Qt::NoModifier,{}},
        {0,0,Qt::NoModifier,QStringLiteral("e\u0301")},
        {0,0,Qt::NoModifier,QStringLiteral("😀")},
        {0x00c9,0,Qt::MetaModifier,{}},
        {0x0130,0,Qt::ControlModifier,{}},
        {0x03a3,0,Qt::ShiftModifier,QStringLiteral("Σ")},
        {0x212a,0,Qt::MetaModifier,{}},
        {0x10400,0,Qt::ShiftModifier,QStringLiteral("\U00010400")},
        {0x1f600,0,Qt::ShiftModifier,QStringLiteral("😀")},
        {Qt::Key_A,0,Qt::ShiftModifier,QString(QChar(0xd800))},
        {Qt::Key_A,0,Qt::ShiftModifier,QString(QChar(0xdc00))},
        {Qt::Key_A,0,Qt::NoModifier,QStringLiteral("abc")+QChar(127)},
        {Qt::Key_unknown,0xffffffff,Qt::NoModifier,QStringLiteral("漢字")},
        {Qt::Key_Space,57+8,Qt::ControlModifier," "},
    };
    for(const auto &platform:platforms)for(const auto &c:cases)compare(c,platform);
    // Native positive selection override: modifier-only events remain
    // modifiers, Ctrl+Shift+C/V are copy/paste policy, not protocol input.
    for(const auto &platform:platforms) {
        for(auto key:{Qt::Key_Control,Qt::Key_Shift}){
            QKeyEvent e(QEvent::KeyPress,key,Qt::ControlModifier|Qt::ShiftModifier);
            const auto input=nativeKeyInput(e,0,false,platform!="offscreen",0);
            MytermNativeKeyPlan p{};
            if(!myterm_native_key_plan(&input,nullptr,0,&p)||!myterm_pane_modifier_only(p.logical))
                return 2;
        }
        for(auto key:{Qt::Key_C,Qt::Key_V}){
            QKeyEvent e(QEvent::KeyPress,key,Qt::ControlModifier|Qt::ShiftModifier);
            const auto input=nativeKeyInput(e,0,false,platform!="offscreen",0);
            MytermNativeKeyPlan p{};
            if(!myterm_native_key_plan(&input,nullptr,0,&p)||
               p.policy!=(key==Qt::Key_C?MYTERM_PANE_COPY:MYTERM_PANE_PASTE))
                return 2;
        }
    }
    fprintf(stderr,"NATIVE_KEY_PARITY PASS %zu exact Qt v18 comparisons; Ctrl+Shift selection policy PASS\n",tested);
    return 0;
}
