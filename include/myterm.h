#ifndef MYTERM_H
#define MYTERM_H
#include <stddef.h>
#include <stdint.h>
#include <stdbool.h>
#ifdef __cplusplus
extern "C" {
#endif
typedef struct MytermSession MytermSession;
typedef struct MytermGraphemes MytermGraphemes;
enum {
 MYTERM_BOLD = 1u << 0, MYTERM_ITALIC = 1u << 1,
 MYTERM_UNDERLINE = 1u << 2, MYTERM_STRIKE = 1u << 3,
 MYTERM_WIDE = 1u << 4, MYTERM_SPACER = 1u << 5,
 MYTERM_DIM = 1u << 6, MYTERM_DEFAULT_BG = 1u << 7,
 MYTERM_WRAPPED_ROW = 1u << 8, /* only on last cell of a soft-wrapped row */
 MYTERM_GRAPHEME_OVERFLOW = 1u << 9 /* suffix in corresponding sparse store */
};
enum {
 MYTERM_APP_CURSOR = 1u << 0, MYTERM_APP_KEYPAD = 1u << 1,
 MYTERM_BRACKETED_PASTE = 1u << 2, MYTERM_ALT_SCREEN = 1u << 3,
 MYTERM_MOUSE_CLICK = 1u << 4, MYTERM_MOUSE_DRAG = 1u << 5,
 MYTERM_MOUSE_MOTION = 1u << 6, MYTERM_MOUSE_SGR = 1u << 7,
 MYTERM_FOCUS_REPORT = 1u << 8
};
enum {
 MYTERM_CURSOR_HIDDEN = 0, MYTERM_CURSOR_BLOCK = 1,
 MYTERM_CURSOR_UNDERLINE = 2, MYTERM_CURSOR_BEAM = 3,
 MYTERM_CURSOR_HOLLOW = 4
};
typedef struct MytermCell {
 uint32_t ch;             /* Unicode scalar, zero for empty/spacer */
 uint32_t fg, bg;         /* RGB 0x00RRGGBB; inverse already applied */
 uint32_t flags;
 uint32_t combining[2];   /* two trailing combining scalars, zero terminated */
} MytermCell;
/* High marker distinguishes explicit black from an unset cursor color. */
enum { MYTERM_CURSOR_COLOR_EXPLICIT = 1u << 24 };
typedef struct MytermSnapshot {
 uint32_t cols, rows;
 uint32_t cursor_col, cursor_row; /* visible coordinates */
 uint32_t cursor_shape;
 uint32_t mode;
 uint32_t history_size, display_offset;
 uint32_t exited;        /* 1 after child exit, 0 running */
 uint32_t exit_code;     /* 0xffffffff if unavailable */
 uint32_t has_images;    /* avoid accessing graphics on ordinary text frames */
 uint32_t mouse_shape;    /* Ghostty OSC 22 shape, 0=default, 8=text */
 uint32_t default_bg;     /* authoritative terminal palette, even with no default cells */
 uint32_t selection_state,selection_visible,selection_first,selection_last;
 uint32_t cursor_color; /* zero = existing cell-foreground fallback; otherwise marked RGB */
 uint64_t generation; /* displayed terminal generation for mouse selection */
} MytermSnapshot;
typedef struct MytermDamageSpan { uint16_t first,last; } MytermDamageSpan;
typedef struct MytermImageDamage {
 uint64_t revision, previous;
 int64_t x0,y0,x1,y1;
 uint32_t kind;
} MytermImageDamage;

/* Null cwd/shell uses inherited cwd and user's shell. 2..512 cols, 1..256 rows;
   history is capped by core. Null on error; inspect myterm_last_error(). */
MytermSession *myterm_new(uint32_t cols, uint32_t rows, uint32_t history,
                          const char *cwd, const char *shell);
/* Enable primary selection before the first PTY read. myterm_new defaults to off. */
MytermSession *myterm_new_with_primary(uint32_t cols, uint32_t rows, uint32_t history,
                                      const char *cwd, const char *shell, uint8_t primary);
const char *myterm_last_error(void); /* thread local until next call */
void myterm_stop(MytermSession *session); /* nonblocking, idempotent */
void myterm_free(MytermSession *session); /* asynchronously retires PTY worker */
/* Only after destroying every session on process shutdown; bounded wait. */
int myterm_wait_workers(uint32_t timeout_ms);
size_t myterm_cwd(MytermSession *, uint8_t *out, size_t capacity);
enum { MYTERM_CLOSE_SAFE=0, MYTERM_CLOSE_RUNNING=1, MYTERM_CLOSE_UNKNOWN=2 };
/* Explicit close-only, nonmutating process-state snapshot. Unknown requires
   confirmation. Exited or already-retiring pane returns SAFE. */
uint32_t myterm_close_risk(const MytermSession *);
uint32_t myterm_foreground_codex(MytermSession *);
/* Optional compositor active-pane lease. Returns nonblocking owned socket
   on success; caller waits for ACK and MUST shutdown/close on pane change,
   focus loss or child exit. Null/retired/exited returns -1. */
uint32_t myterm_clipboard_shell(const MytermSession *);
bool myterm_worker_exited(const MytermSession *);
int myterm_publish_clipboard_pane(const MytermSession *);
int myterm_emit_gallery(void);
int myterm_word_range(MytermSession *, uint32_t index, uint32_t *first, uint32_t *last);
typedef struct MytermNotice {
 uint32_t kind, title_len, body_len;
 uint8_t title[256], body[2048];
} MytermNotice;
int myterm_take_notification(MytermSession *, MytermNotice *);
int myterm_fd(MytermSession *session); /* readable after model changes; borrowed, consume only with myterm_drain */
void myterm_drain(MytermSession *session);
/* Current backend generation for readiness admission; 0 means unknown/busy.
   This never waits for the terminal lock or certifies a rendered snapshot. */
uint64_t myterm_preview_generation(const MytermSession *session);
/* Hidden views may park visual-only wakeups. PTY/model, exit, title,
   clipboard and notices continue; resubscribing publishes a catch-up edge. */
void myterm_set_render_interest(MytermSession *session, bool interested);
/* Returns 1 when accepted, 0 if bounded queue full/stopped. */
int myterm_input(MytermSession *, const uint8_t *bytes, size_t len);
int myterm_resize(MytermSession *, uint32_t cols, uint32_t rows);
void myterm_scroll(MytermSession *, int32_t lines); /* positive=back */
void myterm_scroll_fraction(MytermSession *,uint32_t numerator,uint32_t denominator);
void myterm_scroll_bottom(MytermSession *);
/* Returns required cells. Writes metadata and cells into caller's buffer
   iff capacity >= required; use 0 capacity to query size; row-major. */
size_t myterm_snapshot(MytermSession *, MytermCell *cells, size_t capacity,
                       MytermSnapshot *meta);
/* Stable libghostty-vt 1.1 physical key constants. */
enum {
 MYTERM_KEY_UNIDENTIFIED = 0,
 MYTERM_KEY_BACKQUOTE = 1,
 MYTERM_KEY_BACKSLASH = 2,
 MYTERM_KEY_BRACKET_LEFT = 3,
 MYTERM_KEY_BRACKET_RIGHT = 4,
 MYTERM_KEY_COMMA = 5,
 MYTERM_KEY_DIGIT_0 = 6,
 MYTERM_KEY_DIGIT_1 = 7,
 MYTERM_KEY_DIGIT_2 = 8,
 MYTERM_KEY_DIGIT_3 = 9,
 MYTERM_KEY_DIGIT_4 = 10,
 MYTERM_KEY_DIGIT_5 = 11,
 MYTERM_KEY_DIGIT_6 = 12,
 MYTERM_KEY_DIGIT_7 = 13,
 MYTERM_KEY_DIGIT_8 = 14,
 MYTERM_KEY_DIGIT_9 = 15,
 MYTERM_KEY_EQUAL = 16,
 MYTERM_KEY_INTL_BACKSLASH = 17,
 MYTERM_KEY_INTL_RO = 18,
 MYTERM_KEY_INTL_YEN = 19,
 MYTERM_KEY_A = 20,
 MYTERM_KEY_B = 21,
 MYTERM_KEY_C = 22,
 MYTERM_KEY_D = 23,
 MYTERM_KEY_E = 24,
 MYTERM_KEY_F = 25,
 MYTERM_KEY_G = 26,
 MYTERM_KEY_H = 27,
 MYTERM_KEY_I = 28,
 MYTERM_KEY_J = 29,
 MYTERM_KEY_K = 30,
 MYTERM_KEY_L = 31,
 MYTERM_KEY_M = 32,
 MYTERM_KEY_N = 33,
 MYTERM_KEY_O = 34,
 MYTERM_KEY_P = 35,
 MYTERM_KEY_Q = 36,
 MYTERM_KEY_R = 37,
 MYTERM_KEY_S = 38,
 MYTERM_KEY_T = 39,
 MYTERM_KEY_U = 40,
 MYTERM_KEY_V = 41,
 MYTERM_KEY_W = 42,
 MYTERM_KEY_X = 43,
 MYTERM_KEY_Y = 44,
 MYTERM_KEY_Z = 45,
 MYTERM_KEY_MINUS = 46,
 MYTERM_KEY_PERIOD = 47,
 MYTERM_KEY_QUOTE = 48,
 MYTERM_KEY_SEMICOLON = 49,
 MYTERM_KEY_SLASH = 50,
 MYTERM_KEY_ALT_LEFT = 51,
 MYTERM_KEY_ALT_RIGHT = 52,
 MYTERM_KEY_BACKSPACE = 53,
 MYTERM_KEY_CAPS_LOCK = 54,
 MYTERM_KEY_CONTEXT_MENU = 55,
 MYTERM_KEY_CONTROL_LEFT = 56,
 MYTERM_KEY_CONTROL_RIGHT = 57,
 MYTERM_KEY_ENTER = 58,
 MYTERM_KEY_META_LEFT = 59,
 MYTERM_KEY_META_RIGHT = 60,
 MYTERM_KEY_SHIFT_LEFT = 61,
 MYTERM_KEY_SHIFT_RIGHT = 62,
 MYTERM_KEY_SPACE = 63,
 MYTERM_KEY_TAB = 64,
 MYTERM_KEY_CONVERT = 65,
 MYTERM_KEY_KANA_MODE = 66,
 MYTERM_KEY_NON_CONVERT = 67,
 MYTERM_KEY_DELETE = 68,
 MYTERM_KEY_END = 69,
 MYTERM_KEY_HELP = 70,
 MYTERM_KEY_HOME = 71,
 MYTERM_KEY_INSERT = 72,
 MYTERM_KEY_PAGE_DOWN = 73,
 MYTERM_KEY_PAGE_UP = 74,
 MYTERM_KEY_ARROW_DOWN = 75,
 MYTERM_KEY_ARROW_LEFT = 76,
 MYTERM_KEY_ARROW_RIGHT = 77,
 MYTERM_KEY_ARROW_UP = 78,
 MYTERM_KEY_NUM_LOCK = 79,
 MYTERM_KEY_NUMPAD_0 = 80,
 MYTERM_KEY_NUMPAD_1 = 81,
 MYTERM_KEY_NUMPAD_2 = 82,
 MYTERM_KEY_NUMPAD_3 = 83,
 MYTERM_KEY_NUMPAD_4 = 84,
 MYTERM_KEY_NUMPAD_5 = 85,
 MYTERM_KEY_NUMPAD_6 = 86,
 MYTERM_KEY_NUMPAD_7 = 87,
 MYTERM_KEY_NUMPAD_8 = 88,
 MYTERM_KEY_NUMPAD_9 = 89,
 MYTERM_KEY_NUMPAD_ADD = 90,
 MYTERM_KEY_NUMPAD_BACKSPACE = 91,
 MYTERM_KEY_NUMPAD_CLEAR = 92,
 MYTERM_KEY_NUMPAD_CLEAR_ENTRY = 93,
 MYTERM_KEY_NUMPAD_COMMA = 94,
 MYTERM_KEY_NUMPAD_DECIMAL = 95,
 MYTERM_KEY_NUMPAD_DIVIDE = 96,
 MYTERM_KEY_NUMPAD_ENTER = 97,
 MYTERM_KEY_NUMPAD_EQUAL = 98,
 MYTERM_KEY_NUMPAD_MEMORY_ADD = 99,
 MYTERM_KEY_NUMPAD_MEMORY_CLEAR = 100,
 MYTERM_KEY_NUMPAD_MEMORY_RECALL = 101,
 MYTERM_KEY_NUMPAD_MEMORY_STORE = 102,
 MYTERM_KEY_NUMPAD_MEMORY_SUBTRACT = 103,
 MYTERM_KEY_NUMPAD_MULTIPLY = 104,
 MYTERM_KEY_NUMPAD_PAREN_LEFT = 105,
 MYTERM_KEY_NUMPAD_PAREN_RIGHT = 106,
 MYTERM_KEY_NUMPAD_SUBTRACT = 107,
 MYTERM_KEY_NUMPAD_SEPARATOR = 108,
 MYTERM_KEY_NUMPAD_UP = 109,
 MYTERM_KEY_NUMPAD_DOWN = 110,
 MYTERM_KEY_NUMPAD_RIGHT = 111,
 MYTERM_KEY_NUMPAD_LEFT = 112,
 MYTERM_KEY_NUMPAD_BEGIN = 113,
 MYTERM_KEY_NUMPAD_HOME = 114,
 MYTERM_KEY_NUMPAD_END = 115,
 MYTERM_KEY_NUMPAD_INSERT = 116,
 MYTERM_KEY_NUMPAD_DELETE = 117,
 MYTERM_KEY_NUMPAD_PAGE_UP = 118,
 MYTERM_KEY_NUMPAD_PAGE_DOWN = 119,
 MYTERM_KEY_ESCAPE = 120,
 MYTERM_KEY_F1 = 121,
 MYTERM_KEY_F2 = 122,
 MYTERM_KEY_F3 = 123,
 MYTERM_KEY_F4 = 124,
 MYTERM_KEY_F5 = 125,
 MYTERM_KEY_F6 = 126,
 MYTERM_KEY_F7 = 127,
 MYTERM_KEY_F8 = 128,
 MYTERM_KEY_F9 = 129,
 MYTERM_KEY_F10 = 130,
 MYTERM_KEY_F11 = 131,
 MYTERM_KEY_F12 = 132,
 MYTERM_KEY_F13 = 133,
 MYTERM_KEY_F14 = 134,
 MYTERM_KEY_F15 = 135,
 MYTERM_KEY_F16 = 136,
 MYTERM_KEY_F17 = 137,
 MYTERM_KEY_F18 = 138,
 MYTERM_KEY_F19 = 139,
 MYTERM_KEY_F20 = 140,
 MYTERM_KEY_F21 = 141,
 MYTERM_KEY_F22 = 142,
 MYTERM_KEY_F23 = 143,
 MYTERM_KEY_F24 = 144,
 MYTERM_KEY_F25 = 145,
 MYTERM_KEY_FN = 146,
 MYTERM_KEY_FN_LOCK = 147,
 MYTERM_KEY_PRINT_SCREEN = 148,
 MYTERM_KEY_SCROLL_LOCK = 149,
 MYTERM_KEY_PAUSE = 150,
 MYTERM_KEY_BROWSER_BACK = 151,
 MYTERM_KEY_BROWSER_FAVORITES = 152,
 MYTERM_KEY_BROWSER_FORWARD = 153,
 MYTERM_KEY_BROWSER_HOME = 154,
 MYTERM_KEY_BROWSER_REFRESH = 155,
 MYTERM_KEY_BROWSER_SEARCH = 156,
 MYTERM_KEY_BROWSER_STOP = 157,
 MYTERM_KEY_EJECT = 158,
 MYTERM_KEY_LAUNCH_APP_1 = 159,
 MYTERM_KEY_LAUNCH_APP_2 = 160,
 MYTERM_KEY_LAUNCH_MAIL = 161,
 MYTERM_KEY_MEDIA_PLAY_PAUSE = 162,
 MYTERM_KEY_MEDIA_SELECT = 163,
 MYTERM_KEY_MEDIA_STOP = 164,
 MYTERM_KEY_MEDIA_TRACK_NEXT = 165,
 MYTERM_KEY_MEDIA_TRACK_PREVIOUS = 166,
 MYTERM_KEY_POWER = 167,
 MYTERM_KEY_SLEEP = 168,
 MYTERM_KEY_AUDIO_VOLUME_DOWN = 169,
 MYTERM_KEY_AUDIO_VOLUME_MUTE = 170,
 MYTERM_KEY_AUDIO_VOLUME_UP = 171,
 MYTERM_KEY_WAKE_UP = 172,
 MYTERM_KEY_COPY = 173,
 MYTERM_KEY_CUT = 174,
 MYTERM_KEY_PASTE = 175
};
/* Action: release=0, press=1, repeat=2. Mods: shift/ctrl/alt/super/caps/num bits 0..5. Return: 1 accepted, 2 accepted/release needed, 0 busy, -1 unsupported. */
enum { MYTERM_MOUSE_PRESS=0, MYTERM_MOUSE_RELEASE=1, MYTERM_MOUSE_MOVE=2 };
enum { MYTERM_MOUSE_NONE=0, MYTERM_MOUSE_LEFT=1, MYTERM_MOUSE_RIGHT=2, MYTERM_MOUSE_MIDDLE=3,
       MYTERM_MOUSE_WHEEL_UP=4, MYTERM_MOUSE_WHEEL_DOWN=5, MYTERM_MOUSE_WHEEL_LEFT=6, MYTERM_MOUSE_WHEEL_RIGHT=7 };
int myterm_mouse(MytermSession*,uint32_t action,uint32_t button,uint16_t mods,bool pressed,float x,float y,uint32_t cell_width,uint32_t cell_height);
int myterm_key(MytermSession*,uint32_t action,uint32_t key,uint16_t mods,uint16_t consumed,uint32_t unshifted,const uint8_t *utf8,size_t len);
uint32_t myterm_kitty_keyboard_flags(MytermSession*);
/* Borrowed pixel views: callback must not reenter this session, retain or mutate pixels. */
typedef struct MytermImage {
 const uint8_t *pixels; size_t len;
 uint32_t width,height,format,layer;
 int32_t z,col,row;
 uint32_t offset_x,offset_y,dest_w,dest_h,src_x,src_y,src_w,src_h;
} MytermImage;
typedef void (*MytermImageFn)(void*,const MytermImage*);
typedef struct MytermMemory {uint64_t resident_bytes,virtual_bytes,compressed_bytes,compressed_pages,image_bytes; uint32_t compression_supported;} MytermMemory;
int myterm_set_cell_size(MytermSession*,uint32_t,uint32_t);
/* Persistent viewport; damage is four uint64_t row masks (up to 256 rows).
 * Pass previous dimensions=0 on first use or any invalidated buffer. */
size_t myterm_snapshot_update(MytermSession*,MytermCell*,size_t,MytermSnapshot*,uint32_t previous_cols,uint32_t previous_rows,uint64_t *damage);
size_t myterm_snapshot_update_spans(MytermSession*,MytermCell*,size_t,MytermSnapshot*,uint32_t previous_cols,uint32_t previous_rows,uint64_t *damage,MytermDamageSpan *spans);
size_t myterm_snapshot_update_spans_images(MytermSession*,MytermCell*,size_t,MytermSnapshot*,uint32_t,uint32_t,uint64_t*,MytermDamageSpan*,uint64_t,uint64_t*);
size_t myterm_snapshot_update_image_damage(MytermSession*,MytermCell*,size_t,MytermSnapshot*,uint32_t,uint32_t,uint64_t*,MytermDamageSpan*,uint64_t,MytermImageDamage*);
/* A store belongs to one persistent viewport; start with NULL. It is
 * allocated only when a cluster exceeds the inline cell and freed when empty.
 * Suffix pointers are borrowed until the next update/free. Preview uses its
 * own store; never share it with the live incremental cell buffer. */
size_t myterm_snapshot_graphemes(MytermSession*,MytermCell*,size_t,MytermSnapshot*,MytermGraphemes**);
size_t myterm_try_preview_snapshot(MytermSession*,MytermCell*,size_t,MytermSnapshot*,MytermGraphemes**,uint64_t*);
size_t myterm_snapshot_update_graphemes(MytermSession*,MytermCell*,size_t,MytermSnapshot*,uint32_t,uint32_t,uint64_t*,MytermDamageSpan*,uint64_t,MytermImageDamage*,MytermGraphemes**);
/* Frame-only nonblocking snapshot: SIZE_MAX means busy; a returned count
 * larger than capacity is a size query (including space for a failed reflow).
 * Neither mutates any output. When previous_exited is zero, exit_cols/rows
 * admit footer geometry atomically; a failed reflow reports actual geometry. */
size_t myterm_try_snapshot_update_graphemes(MytermSession*,MytermCell*,size_t,MytermSnapshot*,uint32_t,uint32_t,uint64_t*,MytermDamageSpan*,uint64_t,MytermImageDamage*,MytermGraphemes**,uint32_t previous_exited,uint32_t exit_cols,uint32_t exit_rows);
const uint32_t *myterm_graphemes_suffix(const MytermGraphemes*,size_t index,size_t *len);
void myterm_graphemes_free(MytermGraphemes*);
size_t myterm_graphemes_bytes(const MytermGraphemes*);
uint64_t myterm_release_render_cache(MytermSession*);
bool myterm_retry_render_cache_release(MytermSession*, uint64_t token);
size_t myterm_visit_images(MytermSession*,uint32_t,MytermImageFn,void*);
int myterm_visit_images_at(MytermSession*, uint32_t, uint64_t, void (*)(void*,const MytermImage*), void*);
int myterm_try_preview_images_at(MytermSession*,uint32_t,uint64_t,void (*)(void*,const MytermImage*),void*);
int myterm_memory(MytermSession*,MytermMemory*);
#ifdef __cplusplus
}
#endif
#endif
