#ifndef MYTERM_UI_H
#define MYTERM_UI_H
#include <stdint.h>
#include <stddef.h>
#include "myterm.h"
#ifdef __cplusplus
extern "C" {
#endif
typedef struct MytermUiModel MytermUiModel;
typedef struct MytermUiAction {uint32_t kind,a,b,c,d;} MytermUiAction;
typedef struct MytermUiEntry {uint32_t pane,group,pane_index,font;} MytermUiEntry;
typedef struct MytermUiRect {int32_t x,y,w,h;} MytermUiRect;
typedef struct MytermUiState {
 uint32_t group,pane,group_index,groups,panes,zoom,overview,overview_selected,font;
} MytermUiState;
enum {
 MYTERM_UI_ADD_GROUP=1,MYTERM_UI_ADD_SPLIT,MYTERM_UI_ADD_PANE,MYTERM_UI_WRAP_PANE,
 MYTERM_UI_ORIENT,MYTERM_UI_EQUALIZE,MYTERM_UI_REMOVE_PANE,MYTERM_UI_COLLAPSE,
 MYTERM_UI_REMOVE_SPLIT,MYTERM_UI_REMOVE_GROUP,MYTERM_UI_SET_GROUP,MYTERM_UI_FOCUS,
 MYTERM_UI_RESTORE_ZOOM,MYTERM_UI_SET_ZOOM,MYTERM_UI_SHOW_OVERVIEW,MYTERM_UI_HIDE_OVERVIEW,
 MYTERM_UI_REFRESH_OVERVIEW,MYTERM_UI_SET_FONT,MYTERM_UI_CLOSE_WINDOW,MYTERM_UI_BEEP,
 MYTERM_UI_FORGET_NODE,MYTERM_UI_SELECT_OVERVIEW
};
enum {
 MYTERM_UI_NEW_GROUP=1,MYTERM_UI_SPLIT,MYTERM_UI_CLOSE_GROUP,MYTERM_UI_CLOSE_PANE,
 MYTERM_UI_SWITCH_GROUP,MYTERM_UI_SWITCH_GROUP_DIRECT,MYTERM_UI_CYCLE_PANE,MYTERM_UI_FOCUS_INDEX,
 MYTERM_UI_TOGGLE_ZOOM,MYTERM_UI_TOGGLE_OVERVIEW,MYTERM_UI_CHOOSE_PREVIEW,MYTERM_UI_CLOSE_OVERVIEW,
 MYTERM_UI_OVERVIEW_CYCLE,MYTERM_UI_FONT_ALL,MYTERM_UI_FONT_PANE,MYTERM_UI_FOCUS_CHANGED,
 MYTERM_UI_SELECT_GROUP,MYTERM_UI_UNZOOM,MYTERM_UI_ACTIVATE_NOTICE_PANE
};

/* UI model is owned by one GUI thread; no callback or widget pointer is stored.
   event() returns a borrowed action batch valid until finish_event(), next event() or free.
   The caller must finish projection before dispatching another event. */
MytermUiModel *myterm_ui_new(uint32_t font);
void myterm_ui_free(MytermUiModel *);
size_t myterm_ui_event(MytermUiModel *,uint32_t kind,uint32_t id,int32_t arg,const MytermUiAction **);
void myterm_ui_finish_event(MytermUiModel *);
int myterm_ui_state(const MytermUiModel *,MytermUiState *);
size_t myterm_ui_group_panes(const MytermUiModel *,uint32_t group,uint32_t *,size_t capacity);
uint32_t myterm_ui_group_id(const MytermUiModel *,uint32_t index);
uint32_t myterm_ui_pane_font(const MytermUiModel *,uint32_t pane);
size_t myterm_ui_overview_entries(const MytermUiModel *,MytermUiEntry *,size_t capacity);
int32_t myterm_ui_group_cards(const MytermUiEntry*,size_t count,int32_t width,int32_t height,int32_t header_height,MytermUiRect *panes,MytermUiRect *groups,size_t group_capacity);
int32_t myterm_ui_card_neighbor(const MytermUiRect*,size_t count,size_t selected,uint8_t direction);
int32_t myterm_ui_hit_card(const MytermUiRect *,size_t count,int32_t x,int32_t y);
typedef struct MytermPaneUi MytermPaneUi;
typedef struct {uint32_t active,anchor,end;} MytermSelection;
enum { MYTERM_WHEEL_PIXEL_SOURCE=1,MYTERM_WHEEL_GESTURE_BEGIN=2,MYTERM_WHEEL_GESTURE_END=4 };
typedef struct {uint32_t kind,button,buttons,mods,mode,exited,display_offset,cols,rows,wheel_flags;double x,y;uint32_t cell_w,cell_h;int32_t angle_x,angle_y,pixel_x,pixel_y;uint32_t double_click_ms,drag_distance;uint64_t generation;uint32_t protocol_cell_w,protocol_cell_h;} MytermPaneMouseEvent;
typedef struct {uint32_t action,button,pressed,mods;double x,y;} MytermPaneMouseReport;
enum { MYTERM_SELECTION_PROJECTION_CLEAR=2 };
/* Queued local movement has an admitted intent, not a new render snapshot. */
enum { MYTERM_MOUSE_REFRESH_QUEUED_SCROLL=2 };
typedef struct {uint32_t handled,focus,paste,return_bottom;int32_t scroll,zoom;uint32_t reports,projection_valid;MytermSelection selection;int32_t autoscroll;uint32_t refresh_required;} MytermPaneMousePlan;
typedef struct {uint8_t *ptr;size_t len,cap;} MytermOwnedBytes;
MytermPaneUi *myterm_pane_ui_new(void);
void myterm_pane_ui_free(MytermPaneUi *);
void myterm_pane_selection_clear(MytermPaneUi *,MytermSession *);
void myterm_pane_selection_clear_deferred(MytermPaneUi *,MytermSession *);
void myterm_pane_reset_click(MytermPaneUi *);
int myterm_pane_mouse(MytermPaneUi *,MytermSession *,const MytermPaneMouseEvent *,MytermPaneMousePlan *,MytermPaneMouseReport *,size_t);
uint32_t myterm_pane_pointer_route(const MytermPaneUi *,const MytermSession *,uint32_t kind,uint32_t mods);
uint64_t myterm_pane_reserve_paste(MytermSession *);
int myterm_pane_resolve_paste(MytermSession *,uint64_t,const uint8_t *,size_t);
int myterm_pane_context_owned(MytermPaneUi *,uint32_t,uint32_t,uint32_t);
int myterm_pane_scroll_thumb_allowed(const MytermPaneUi *,uint32_t mode,uint32_t exited,uint32_t mods);
int myterm_pane_pointer_local(const MytermPaneUi *,uint32_t,uint32_t);
/* Native key boundary: Qt supplies key/scancode, normalized modifier bits,
   lowercased Unicode scalar for non-ASCII key names and borrowed UTF-16 text.
   Rust returns the logical/physical key, policy and protocol text disposition
   in one bounded plan; no foreign pointers survive the call. */
enum { MYTERM_NATIVE_KEYPAD=1,MYTERM_NATIVE_GROUP_SWITCH=2,MYTERM_NATIVE_EVDEV_SCAN=4,MYTERM_NATIVE_RELEASE=8 };
enum { MYTERM_NATIVE_TEXT_NONE,MYTERM_NATIVE_TEXT_ORIGINAL,MYTERM_NATIVE_TEXT_SYNTHESIZED };
typedef struct {
 uint32_t qt_key,native_scan,unicode_lower;
 uint16_t modifiers,right_mods;
 uint32_t flags,exited;
} MytermNativeKeyInput;
typedef struct {
 uint32_t logical,key,base,policy;
 uint16_t mods,consumed;
 uint8_t text_kind,text_len,text_bytes[4],reserved[2];
} MytermNativeKeyPlan;
uint32_t myterm_native_logical_key(uint32_t qt_key,uint8_t keypad);
int myterm_native_key_plan(const MytermNativeKeyInput *,const uint16_t *text,size_t len,MytermNativeKeyPlan *);
uint16_t myterm_pane_right_mods(const MytermPaneUi *);
int myterm_pane_key_send(MytermPaneUi *,MytermSession *,uint32_t,uint32_t,uint16_t,uint16_t,uint32_t,const uint8_t *,size_t);
/* 0 rejected, 1 accepted, 2 accepted and old local selection retired. */
enum { MYTERM_POST_KEY_REJECTED=0,MYTERM_POST_KEY_ACCEPTED=1,MYTERM_POST_KEY_SELECTION_CLEAR=2 };
int myterm_pane_post_key(MytermPaneUi *,MytermSession *,uint32_t,uint32_t,uint16_t,uint16_t,uint32_t,const uint8_t *,size_t,uint32_t,uint32_t,uint32_t,uint32_t,uint32_t,const uint8_t *,size_t,uint32_t selection_active);
int myterm_pane_post_release(MytermPaneUi *,MytermSession *,uint32_t,uint16_t);
int myterm_pane_post_focus(MytermPaneUi *,MytermSession *,uint32_t);
int myterm_pane_post_raw(MytermSession *,const uint8_t *,size_t,uint32_t,uint32_t);
void myterm_pane_retire_local_selection(MytermPaneUi *);
int myterm_pane_post_paste(MytermSession *,const uint8_t *,size_t);
int myterm_take_frontend_rejected(MytermSession *);
int myterm_take_frontend_view_scrolled(MytermSession *);
int myterm_pane_key_release(MytermPaneUi *,MytermSession *,uint32_t,uint16_t);
void myterm_pane_release_keys(MytermPaneUi *,MytermSession *);
enum { MYTERM_PANE_PROTOCOL,MYTERM_PANE_CLOSE_EXIT,MYTERM_PANE_GROUP_NEXT,MYTERM_PANE_GROUP_PREV,MYTERM_PANE_OVERVIEW,MYTERM_PANE_CODEX_PASTE,MYTERM_PANE_COPY,MYTERM_PANE_PASTE,MYTERM_PANE_PRIMARY,MYTERM_PANE_PAGE_UP,MYTERM_PANE_PAGE_DOWN,MYTERM_PANE_FONT_UP,MYTERM_PANE_FONT_DOWN,MYTERM_PANE_IGNORE_EXIT };
int myterm_pane_take_notice(MytermSession *,MytermNotice *);
uint32_t myterm_overview_key(uint32_t,uint32_t,uint32_t,int32_t,int32_t *);
uint32_t myterm_pane_key_policy(uint32_t,uint32_t,uint32_t,uint32_t,uint32_t);
int myterm_pane_modifier_only(uint32_t);
uint32_t myterm_pane_copy(MytermSession *,MytermOwnedBytes *);
int myterm_pane_take_title(MytermSession *,uint8_t *buffer,size_t capacity);
uint64_t myterm_clipboard_serial(void);
void myterm_pane_clipboard_primary(MytermSession *,uint8_t supported);
int myterm_pane_take_clipboard(MytermSession *,uint32_t *location,uint64_t *serial,MytermOwnedBytes *);
int myterm_pane_paste(MytermPaneUi *,MytermSession *,const uint8_t *,size_t);
void myterm_pane_focus_report(MytermSession *,uint32_t);
void myterm_ui_bytes_free(MytermOwnedBytes);
int myterm_pane_input(MytermPaneUi *,MytermSession *,const uint8_t *,size_t,uint32_t,uint32_t);
MytermOwnedBytes myterm_pane_legacy_key(uint32_t,uint32_t,uint32_t,uint32_t,uint32_t,uint32_t,const uint8_t *,size_t);
#ifdef __cplusplus
}
#endif
#endif
