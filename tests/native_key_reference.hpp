// Frozen v18 Qt key-protocol oracle, used only by the differential test.
#pragma once
#include <QKeyEvent>
#include <QGuiApplication>
#include <bitset>
#include <array>
#include <linux/input-event-codes.h>
#include "myterm.h"
namespace v18_reference {
struct TermKey { uint32_t key=0, base=0; uint16_t mods=0,consumed=0; QByteArray text; };
inline uint32_t evdevKey(uint32_t x) {
#define MAP(a,b) case KEY_##a:return MYTERM_KEY_##b;
 switch(x){MAP(ESC,ESCAPE) MAP(1,DIGIT_1) MAP(2,DIGIT_2) MAP(3,DIGIT_3) MAP(4,DIGIT_4) MAP(5,DIGIT_5) MAP(6,DIGIT_6) MAP(7,DIGIT_7) MAP(8,DIGIT_8) MAP(9,DIGIT_9) MAP(0,DIGIT_0) MAP(MINUS,MINUS) MAP(EQUAL,EQUAL) MAP(BACKSPACE,BACKSPACE) MAP(TAB,TAB) MAP(Q,Q) MAP(W,W) MAP(E,E) MAP(R,R) MAP(T,T) MAP(Y,Y) MAP(U,U) MAP(I,I) MAP(O,O) MAP(P,P) MAP(LEFTBRACE,BRACKET_LEFT) MAP(RIGHTBRACE,BRACKET_RIGHT) MAP(ENTER,ENTER) MAP(LEFTCTRL,CONTROL_LEFT) MAP(A,A) MAP(S,S) MAP(D,D) MAP(F,F) MAP(G,G) MAP(H,H) MAP(J,J) MAP(K,K) MAP(L,L) MAP(SEMICOLON,SEMICOLON) MAP(APOSTROPHE,QUOTE) MAP(GRAVE,BACKQUOTE) MAP(LEFTSHIFT,SHIFT_LEFT) MAP(BACKSLASH,BACKSLASH) MAP(Z,Z) MAP(X,X) MAP(C,C) MAP(V,V) MAP(B,B) MAP(N,N) MAP(M,M) MAP(COMMA,COMMA) MAP(DOT,PERIOD) MAP(SLASH,SLASH) MAP(RIGHTSHIFT,SHIFT_RIGHT) MAP(KPASTERISK,NUMPAD_MULTIPLY) MAP(LEFTALT,ALT_LEFT) MAP(SPACE,SPACE) MAP(CAPSLOCK,CAPS_LOCK) MAP(F1,F1) MAP(F2,F2) MAP(F3,F3) MAP(F4,F4) MAP(F5,F5) MAP(F6,F6) MAP(F7,F7) MAP(F8,F8) MAP(F9,F9) MAP(F10,F10) MAP(F11,F11) MAP(F12,F12) MAP(F13,F13) MAP(F14,F14) MAP(F15,F15) MAP(F16,F16) MAP(F17,F17) MAP(F18,F18) MAP(F19,F19) MAP(F20,F20) MAP(F21,F21) MAP(F22,F22) MAP(F23,F23) MAP(F24,F24) MAP(NUMLOCK,NUM_LOCK) MAP(SCROLLLOCK,SCROLL_LOCK) MAP(KP7,NUMPAD_7) MAP(KP8,NUMPAD_8) MAP(KP9,NUMPAD_9) MAP(KPMINUS,NUMPAD_SUBTRACT) MAP(KP4,NUMPAD_4) MAP(KP5,NUMPAD_5) MAP(KP6,NUMPAD_6) MAP(KPPLUS,NUMPAD_ADD) MAP(KP1,NUMPAD_1) MAP(KP2,NUMPAD_2) MAP(KP3,NUMPAD_3) MAP(KP0,NUMPAD_0) MAP(KPDOT,NUMPAD_DECIMAL) MAP(KPENTER,NUMPAD_ENTER) MAP(KPSLASH,NUMPAD_DIVIDE) MAP(RIGHTCTRL,CONTROL_RIGHT) MAP(RIGHTALT,ALT_RIGHT) MAP(HOME,HOME) MAP(UP,ARROW_UP) MAP(PAGEUP,PAGE_UP) MAP(LEFT,ARROW_LEFT) MAP(RIGHT,ARROW_RIGHT) MAP(END,END) MAP(DOWN,ARROW_DOWN) MAP(PAGEDOWN,PAGE_DOWN) MAP(INSERT,INSERT) MAP(DELETE,DELETE) MAP(LEFTMETA,META_LEFT) MAP(RIGHTMETA,META_RIGHT) MAP(COMPOSE,CONTEXT_MENU) MAP(PAUSE,PAUSE) MAP(SYSRQ,PRINT_SCREEN) MAP(102ND,INTL_BACKSLASH) MAP(KPEQUAL,NUMPAD_EQUAL) MAP(KPCOMMA,NUMPAD_COMMA) default:return 0;}
#undef MAP
}
inline uint32_t logicalKey(int k,bool keypad){
 if(k>=Qt::Key_A&&k<=Qt::Key_Z)return MYTERM_KEY_A+k-Qt::Key_A;
 if(k>=Qt::Key_0&&k<=Qt::Key_9)return (keypad?MYTERM_KEY_NUMPAD_0:MYTERM_KEY_DIGIT_0)+k-Qt::Key_0;
 if(k>=Qt::Key_F1&&k<=Qt::Key_F25)return MYTERM_KEY_F1+k-Qt::Key_F1;
 switch(k){case Qt::Key_Escape:return MYTERM_KEY_ESCAPE;case Qt::Key_Backspace:return MYTERM_KEY_BACKSPACE;case Qt::Key_Return:return MYTERM_KEY_ENTER;case Qt::Key_Enter:return MYTERM_KEY_NUMPAD_ENTER;case Qt::Key_Tab:case Qt::Key_Backtab:return MYTERM_KEY_TAB;case Qt::Key_Insert:return keypad?MYTERM_KEY_NUMPAD_INSERT:MYTERM_KEY_INSERT;case Qt::Key_Delete:return keypad?MYTERM_KEY_NUMPAD_DELETE:MYTERM_KEY_DELETE;case Qt::Key_Home:return keypad?MYTERM_KEY_NUMPAD_HOME:MYTERM_KEY_HOME;case Qt::Key_End:return keypad?MYTERM_KEY_NUMPAD_END:MYTERM_KEY_END;case Qt::Key_PageUp:return keypad?MYTERM_KEY_NUMPAD_PAGE_UP:MYTERM_KEY_PAGE_UP;case Qt::Key_PageDown:return keypad?MYTERM_KEY_NUMPAD_PAGE_DOWN:MYTERM_KEY_PAGE_DOWN;case Qt::Key_Left:return keypad?MYTERM_KEY_NUMPAD_LEFT:MYTERM_KEY_ARROW_LEFT;case Qt::Key_Right:return keypad?MYTERM_KEY_NUMPAD_RIGHT:MYTERM_KEY_ARROW_RIGHT;case Qt::Key_Up:return keypad?MYTERM_KEY_NUMPAD_UP:MYTERM_KEY_ARROW_UP;case Qt::Key_Down:return keypad?MYTERM_KEY_NUMPAD_DOWN:MYTERM_KEY_ARROW_DOWN;case Qt::Key_Space:return MYTERM_KEY_SPACE;case Qt::Key_Shift:return MYTERM_KEY_SHIFT_LEFT;case Qt::Key_Control:return MYTERM_KEY_CONTROL_LEFT;case Qt::Key_Alt:return MYTERM_KEY_ALT_LEFT;case Qt::Key_AltGr:return MYTERM_KEY_ALT_RIGHT;case Qt::Key_Meta:return MYTERM_KEY_META_LEFT;case Qt::Key_CapsLock:return MYTERM_KEY_CAPS_LOCK;case Qt::Key_NumLock:return MYTERM_KEY_NUM_LOCK;case Qt::Key_ScrollLock:return MYTERM_KEY_SCROLL_LOCK;case Qt::Key_Menu:return MYTERM_KEY_CONTEXT_MENU;case Qt::Key_Pause:return MYTERM_KEY_PAUSE;case Qt::Key_Print:return MYTERM_KEY_PRINT_SCREEN;
 case '!':return MYTERM_KEY_DIGIT_1;case '@':return MYTERM_KEY_DIGIT_2;case '#':return MYTERM_KEY_DIGIT_3;case '$':return MYTERM_KEY_DIGIT_4;case '%':return MYTERM_KEY_DIGIT_5;case '^':return MYTERM_KEY_DIGIT_6;case '&':return MYTERM_KEY_DIGIT_7;case '*':return keypad?MYTERM_KEY_NUMPAD_MULTIPLY:MYTERM_KEY_DIGIT_8;case '(':return MYTERM_KEY_DIGIT_9;case ')':return MYTERM_KEY_DIGIT_0;case '-':case '_':return keypad?MYTERM_KEY_NUMPAD_SUBTRACT:MYTERM_KEY_MINUS;case '=':case '+':return keypad?MYTERM_KEY_NUMPAD_ADD:MYTERM_KEY_EQUAL;case '[':case '{':return MYTERM_KEY_BRACKET_LEFT;case ']':case '}':return MYTERM_KEY_BRACKET_RIGHT;case '\\':case '|':return MYTERM_KEY_BACKSLASH;case ';':case ':':return MYTERM_KEY_SEMICOLON;case '\'':case '"':return MYTERM_KEY_QUOTE;case '`':case '~':return MYTERM_KEY_BACKQUOTE;case ',':case '<':return MYTERM_KEY_COMMA;case '.':case '>':return keypad?MYTERM_KEY_NUMPAD_DECIMAL:MYTERM_KEY_PERIOD;case '/':case '?':return keypad?MYTERM_KEY_NUMPAD_DIVIDE:MYTERM_KEY_SLASH;default:return 0;}}
inline uint32_t baseAscii(uint32_t k){if(k>=MYTERM_KEY_A&&k<=MYTERM_KEY_Z)return 'a'+k-MYTERM_KEY_A;if(k>=MYTERM_KEY_DIGIT_0&&k<=MYTERM_KEY_DIGIT_9)return '0'+k-MYTERM_KEY_DIGIT_0;if(k>=MYTERM_KEY_NUMPAD_0&&k<=MYTERM_KEY_NUMPAD_9)return '0'+k-MYTERM_KEY_NUMPAD_0;switch(k){case MYTERM_KEY_SPACE:return ' ';case MYTERM_KEY_BACKQUOTE:return '`';case MYTERM_KEY_BACKSLASH:return '\\';case MYTERM_KEY_BRACKET_LEFT:return '[';case MYTERM_KEY_BRACKET_RIGHT:return ']';case MYTERM_KEY_COMMA:return ',';case MYTERM_KEY_EQUAL:return '=';case MYTERM_KEY_MINUS:return '-';case MYTERM_KEY_PERIOD:return '.';case MYTERM_KEY_QUOTE:return '\'';case MYTERM_KEY_SEMICOLON:return ';';case MYTERM_KEY_SLASH:return '/';default:return 0;}}
inline TermKey termKey(QKeyEvent *e,uint16_t down,bool release,const QString &platform){
 TermKey r;const auto mods=e->modifiers();const bool keypad=mods.testFlag(Qt::KeypadModifier);const uint32_t logical=logicalKey(e->key(),keypad);const auto scan=e->nativeScanCode();
 if((platform.startsWith("wayland")||platform=="xcb")&&scan>=8)r.key=evdevKey(scan-8);
 if(!r.key)r.key=logical;
 if(keypad && logical>=MYTERM_KEY_NUMPAD_UP && logical<=MYTERM_KEY_NUMPAD_PAGE_DOWN) r.key=logical;
 if(mods.testFlag(Qt::ShiftModifier)||e->key()==Qt::Key_Backtab)r.mods|=1;
 if(mods.testFlag(Qt::ControlModifier))r.mods|=2;
 if(mods.testFlag(Qt::AltModifier))r.mods|=4;
 if(mods.testFlag(Qt::MetaModifier))r.mods|=8;
 if(keypad&&e->key()>=Qt::Key_0&&e->key()<=Qt::Key_9)r.mods|=32;
 int own=r.key==MYTERM_KEY_SHIFT_LEFT||r.key==MYTERM_KEY_SHIFT_RIGHT?1:r.key==MYTERM_KEY_CONTROL_LEFT||r.key==MYTERM_KEY_CONTROL_RIGHT?2:r.key==MYTERM_KEY_ALT_LEFT||r.key==MYTERM_KEY_ALT_RIGHT?4:r.key==MYTERM_KEY_META_LEFT||r.key==MYTERM_KEY_META_RIGHT?8:0;
 if(own){if(release)r.mods&=~own;else r.mods|=own;}
 if((r.mods&1)&&((down&(1<<6))||r.key==MYTERM_KEY_SHIFT_RIGHT))r.mods|=1<<6;
 if((r.mods&2)&&((down&(1<<7))||r.key==MYTERM_KEY_CONTROL_RIGHT))r.mods|=1<<7;
 if((r.mods&4)&&((down&(1<<8))||r.key==MYTERM_KEY_ALT_RIGHT))r.mods|=1<<8;
 if((r.mods&8)&&((down&(1<<9))||r.key==MYTERM_KEY_META_RIGHT))r.mods|=1<<9;
 if(e->key()>=Qt::Key_A&&e->key()<=Qt::Key_Z)r.base='a'+e->key()-Qt::Key_A;
 else if(logical&&logical==r.key)r.base=baseAscii(logical);
 else if(e->key()>=0x20&&e->key()<=0x10ffff&&e->key()!=0x7f){char32_t cp=char32_t(e->key());const auto lower=QString::fromUcs4(&cp,1).toLower().toUcs4();if(lower.size()==1)r.base=lower[0];}
 if(!release){QString t=e->text();bool control=false;for(QChar c:t){if(c.unicode()<32||c.unicode()==127){control=true;break;}}if(control)t.clear();
 if(t.isEmpty()&&r.base&&(r.mods&(2|8))){char32_t cp=r.base;if((r.mods&1)&&cp>='a'&&cp<='z')cp-=32;t=QString::fromUcs4(&cp,1);}
 const auto chars=t.toUcs4();if(chars.size()==1&&r.base>='a'&&r.base<='z'){const auto upper=chars[0]>='A'&&chars[0]<='Z';if(upper!=bool(r.mods&1))r.mods|=16;}if((r.mods&1)&&chars.size()==1&&r.base&&chars[0]!=r.base)r.consumed|=1;if(mods.testFlag(Qt::GroupSwitchModifier)&&!t.isEmpty())r.consumed|=r.mods&(2|4);r.text=t.toUtf8();}
 return r;
}

} // namespace v18_reference
