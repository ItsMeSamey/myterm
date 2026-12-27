#include "myterm.h"
#include "myterm_ui.h"
#include "keys.hpp"
#include "frame_retirement.hpp"
#include "wayland_trim.hpp"
#include "page_stack.hpp"
#include "notification_router.hpp"
#include <smallthingz/desktop_ui.hpp>
#include "overview_scroll_style.hpp"
#include "overview_preview.hpp"
#include "file_drop.hpp"
#include "codex_attachment_store.hpp"
#include "clipboard_pane_lease.hpp"

#include <string_view>
#include <QAction>
#include <QApplication>
#include <QByteArray>
#include <QBuffer>
#include <QClipboard>
#include <QCommandLineParser>
#include <QContextMenuEvent>
#include <QCloseEvent>
#include <QMessageBox>
#include <QPushButton>
#include <QScopedValueRollback>
#include <QFocusEvent>
#include <QFontDatabase>
#include <QFontMetrics>
#include <QInputMethodEvent>
#include <QKeyEvent>
#include <QMainWindow>
#include <QMenu>
#include <QStyle>
#include <QStyleFactory>
#include <QSaveFile>
#include <QFile>
#include <QFileInfo>
#include <unordered_map>
#include <QMouseEvent>
#include <QPainter>
#include <QtMath>
#include <QPointer>
#include <QFontMetricsF>
#include <QHash>
#include <QImage>
#include <QJsonDocument>
#include <QJsonObject>
#include <QResizeEvent>
#include <QScrollBar>
#include <QSocketNotifier>
#include <QSplitter>
#include <QStackedWidget>
#include <QWindow>
#include <QRegion>
#include <QDBusConnection>
#include <QDBusPendingCall>
#include <QDBusServiceWatcher>
#include <QDBusVirtualObject>
#include <QDBusMessage>
#include <QVariantMap>
#include <QFontInfo>
#include <QMimeData>
#include <QDir>
#include <QProcess>

#include <QTimer>
#include <QBasicTimer>
#include <QTimerEvent>
#include <QToolTip>
#include <QElapsedTimer>
#include <QThread>
#include <QWheelEvent>

#include <algorithm>
#include <array>
#include <cstdint>
#include <memory>
#include <optional>
#include <functional>
#include <limits>
#include <cstddef>
#include <cmath>
#include <vector>
#include <utility>
#include <cerrno>
#include <signal.h>
#include <sys/socket.h>
#include <unistd.h>
#if defined(__GLIBC__)
#include <malloc.h>
#endif

namespace {
constexpr int margin = 0;
constexpr int maxCols = 512;
constexpr int maxRows = 256;
constexpr int maxPasteBytes = 64 * 1024;
constexpr QRgb background = 0xff000000;


std::array<uint64_t,2> clipboardSerial{};
void setClipboardText(QClipboard::Mode mode,QString text,uint64_t serial){
    const size_t slot=mode==QClipboard::Selection?1:0;
    if(serial<=clipboardSerial[slot])return;
    clipboardSerial[slot]=serial;
    QApplication::clipboard()->setText(std::move(text),mode);
}
QColor rgb(uint32_t value) { return QColor::fromRgb(value & 0xffffffu); }
// Shade only chrome, towards the theme's own foreground. Dark palettes get
// subtly lighter surfaces and light palettes darker ones; terminal VT cells
// and the pure-black canvas never consult these helpers.
QColor chromeSurface(const QPalette &palette,QPalette::ColorGroup group){
    constexpr int percent=6; // One shared raised chrome tone.
    const auto background=palette.color(group,QPalette::Window);
    const auto foreground=palette.color(group,QPalette::WindowText);
    auto blend=[percent](int from,int to){return (from*(100-percent)+to*percent+50)/100;};
    return QColor(blend(background.red(),foreground.red()),blend(background.green(),foreground.green()),
                  blend(background.blue(),foreground.blue()));
}
QColor chromeSurface(const QPalette &palette){return chromeSurface(palette,palette.currentColorGroup());}
QPalette contextMenuPalette(){
    auto palette=QApplication::palette("QMenu");
    const auto base=QApplication::palette();
    for(auto group:{QPalette::Active,QPalette::Inactive,QPalette::Disabled}){
        const auto surface=chromeSurface(base,group);
        for(auto role:{QPalette::Window,QPalette::Base,QPalette::Button})palette.setColor(group,role,surface);
    }
    return palette;
}
class TerminalContextMenu final:public QMenu{
public:
    explicit TerminalContextMenu(QWidget *parent):QMenu(parent){
        // A popup has an explicitly adjusted palette. Qt may not propagate
        // application palette changes to it as to an ordinary child widget.
        // Its owner still receives the platform/application notification;
        // watch only that owner for this short-lived popup's lifetime.
        if(parent)parent->installEventFilter(this);
        refreshChrome();
    }
    bool chromeRefreshPending() const{return refreshPending_||refreshing_;}
protected:
    bool event(QEvent *event)override{
        const bool result=QMenu::event(event);
        if(chromeEvent(event->type()))queueChromeRefresh();
        return result;
    }
    bool eventFilter(QObject *watched,QEvent *event)override{
        if(watched==parentWidget()&&chromeEvent(event->type()))queueChromeRefresh();
        return QMenu::eventFilter(watched,event);
    }
private:
    static bool chromeEvent(QEvent::Type type){
        switch(type){
        case QEvent::ApplicationPaletteChange:case QEvent::PaletteChange:
        case QEvent::ThemeChange:case QEvent::StyleChange:
        case QEvent::FontChange:case QEvent::ApplicationFontChange:
        case QEvent::ActivationChange:case QEvent::Show:return true;
        default:return false;
        }
    }
    void queueChromeRefresh(){
        // Apply after Qt has propagated the new palette/style. Coalesce a
        // burst of related events and ignore our own synchronous repolish.
        if(refreshing_||refreshPending_)return;
        refreshPending_=true;
        QMetaObject::invokeMethod(this,[this]{refreshPending_=false;refreshChrome();},Qt::QueuedConnection);
    }
    void refreshChrome(){
        if(refreshing_)return;
        refreshing_=true;
        const auto next=contextMenuPalette();
        const auto group=isActiveWindow()?QPalette::Active:QPalette::Inactive;
        const auto effective=palette();
        bool matching=true;
        for(auto g:{QPalette::Active,QPalette::Inactive,QPalette::Disabled})
            for(auto role:{QPalette::Window,QPalette::Base,QPalette::Button})
                matching&=effective.color(g,role)==next.color(g,role);
        if(!applied_||*applied_!=next||!matching){applied_=next;setPalette(next);}

        // Resolve the live theme roles when the popup's chrome changes.
        // Qt's stylesheet cache can retain a palette(window) brush across a
        // palette transition. Explicit current role values are regenerated
        // only on actual events, not at paint time or on an idle timer.
        // Keep native QMenu action/shortcut geometry and keyboard handling.
        const int iconGutter=std::max(24,QApplication::style()->pixelMetric(QStyle::PM_SmallIconSize,nullptr,this)+8);
        const auto surface=next.color(group,QPalette::Window).name();
        const auto edge=next.color(group,QPalette::Mid).name();
        const auto selected=next.color(group,QPalette::Highlight).name();
        const auto selectedText=next.color(group,QPalette::HighlightedText).name();
        const auto rules=QStringLiteral(
            "QMenu{background:%2;border:1px solid %3;border-radius:0;padding:0;}"
            "QMenu::item{border:0;border-radius:0;padding:4px 14px 4px %1px;background:%2;}"
            "QMenu::item:selected:enabled{background:%4;color:%5;}"
            "QMenu::icon{padding-left:4px;}"
            "QMenu::separator{height:1px;background:%3;margin:3px 8px;}")
            .arg(iconGutter).arg(surface,edge,selected,selectedText);
        const bool changed=styleSheet()!=rules;
        if(changed)setStyleSheet(rules);
        if(!matching||changed)update();
        refreshing_=false;
    }
    std::optional<QPalette> applied_;
    bool refreshing_=false,refreshPending_=false;
};

struct SessionDeleter {
    void operator()(MytermSession *session) const { myterm_free(session); }
};
using Session = std::unique_ptr<MytermSession, SessionDeleter>;
struct GraphemeViewport {
    MytermGraphemes *store=nullptr;
    GraphemeViewport()=default;
    GraphemeViewport(const GraphemeViewport&)=delete;
    GraphemeViewport&operator=(const GraphemeViewport&)=delete;
    ~GraphemeViewport(){reset();}
    void reset(){myterm_graphemes_free(store);store=nullptr;}
};
struct FrozenPreview {
    MytermSnapshot meta{};
    // Only through the last non-default blank on each row. The shared
    // overview scratch decodes this on repaint; no per-pane pixel surface.
    std::vector<MytermCell> cells;
    std::vector<uint32_t> rowOffsets;
    GraphemeViewport graphemes;
};


// Braille is often used as a 2x4 subcell graphics grid. Font glyph ink
// occupies only its em box, leaving an extra seam at every cell boundary.
// Place the dots on the periodic cell grid instead, independently of
// baseline, font stretch, style, DPI or pane preview transform. No sprite,
// texture, shaping run or per-cell allocation is needed.
bool drawBrailleCell(QPainter &painter,const MytermCell &cell,int x,int y,int w,int h,QColor color) {
    if(cell.ch<0x2800||cell.ch>0x28ff||cell.combining[0]||cell.combining[1])return false;
    const unsigned mask=cell.ch-0x2800;
    const qreal dx=w/2.,dy=h/4.,dot=std::min(dx,dy)*.6;
    constexpr unsigned bits[4][2]={{0,3},{1,4},{2,5},{6,7}};
    for(unsigned row=0;row<4;++row) {
        const qreal top=y+(row+.5)*dy-dot/2;
        for(unsigned col=0;col<2;++col)if(mask&(1u<<bits[row][col]))
            painter.fillRect(QRectF(x+(col+.5)*dx-dot/2,top,dot,dot),color);
    }
    return true;
}


// Solid block elements are geometric subdivisions, not font ink. The
// font's glyph advance rounds independently of adjacent cell boundaries at
// fractional DPI, creating dark seams even between solid U+2588 cells.
// Keep shades (U+2591..2593) and combined Unicode on the shaped text path.
struct CellGrid {
    qreal sx=1,sy=1,tx=0,ty=0;
    bool snap=false;
    explicit CellGrid(const QPainter &painter) {
        const auto m=painter.deviceTransform();
        if(m.type()<=QTransform::TxScale&&m.m11()>0&&m.m22()>0){
            sx=m.m11();sy=m.m22();tx=m.dx();ty=m.dy();snap=true;
        }
    }
    // Snap absolute shared endpoints, never the per-cell advance. This
    // partitions the same pixels at odd sizes and fractional device scales,
    // including the tile preview's translated and scaled painter.
    qreal x(qreal v)const{return snap?(std::round(v*sx+tx)-tx)/sx:v;}
    qreal y(qreal v)const{return snap?(std::round(v*sy+ty)-ty)/sy:v;}
};
bool drawCellGlyph(QPainter &painter,const CellGrid &grid,const MytermCell &cell,int x,int y,int w,int h,QColor color) {
    if(drawBrailleCell(painter,cell,x,y,w,h,color))return true;
    const auto cp=cell.ch;
    if(cp<0x2580||cp>0x259f||cell.combining[0]||cell.combining[1]||(cp>=0x2591&&cp<=0x2593))return false;
    const auto fill=[&](qreal left,qreal top,qreal right,qreal bottom) {
        const qreal l=grid.x(x+left*w),t=grid.y(y+top*h),r=grid.x(x+right*w),b=grid.y(y+bottom*h);
        if(r>l&&b>t)painter.fillRect(QRectF(l,t,r-l,b-t),color);
    };
    if(cp==0x2580)fill(0,0,1,.5);
    else if(cp<=0x2588)fill(0,(0x2588-cp)/8.,1,1);
    else if(cp<=0x258f)fill(0,0,(0x2590-cp)/8.,1);
    else if(cp==0x2590)fill(.5,0,1,1);
    else if(cp==0x2594)fill(0,0,1,.125);
    else if(cp==0x2595)fill(.875,0,1,1);
    else {
        // Bits are upper left/right, lower left/right.
        constexpr unsigned masks[]={4,8,1,13,9,7,11,2,6,14};
        const auto mask=masks[cp-0x2596];
        for(unsigned row=0;row<2;++row) {
            const unsigned bits=(mask>>(2*row))&3;
            if(bits)fill(bits==2?.5:0,row/2.,bits==1?.5:1,(row+1)/2.);
        }
    }
    return true;
}

// Shared weak cache of font style configurations, no pane-owned atlas.
struct FontSet {
    QFont normal, styles[4];
    int cellWidth, cellHeight, baseline;
    uint32_t horizontalBleed = 2;
};
using FontCache = QHash<QString, std::weak_ptr<const FontSet>>;
FontCache &fontCache() { static FontCache cache; return cache; }
void pruneFontSets() {
    auto &cache = fontCache();
    for (auto it = cache.begin(); it != cache.end();) {
        if (it.value().expired()) it = cache.erase(it);
        else ++it;
    }
}
std::shared_ptr<const FontSet> sharedFonts(int points, const QPaintDevice *device) {
    QFont normal = QFontDatabase::systemFont(QFontDatabase::FixedFont);
    if (QFontDatabase::families().contains(QStringLiteral("JetBrains Mono"))) normal.setFamily(QStringLiteral("JetBrains Mono"));
    normal.setStyleHint(QFont::Monospace);
    normal.setFixedPitch(true);
    normal.setKerning(false);
    // Ghostty's Linux default is 12pt. Match its widest visible ASCII
    // advance and line-height rounding. Stretch the glyph itself, not only
    // its advance, for the workstation's compact 93% Kitty preference.
    normal.setPointSize(points);
    normal.setStretch(93);
    const QString key = normal.key() + QStringLiteral("|%1/%2/%3")
        .arg(device->logicalDpiX()).arg(device->logicalDpiY()).arg(device->devicePixelRatioF(), 0, 'g', 10);
    pruneFontSets();
    auto &cache = fontCache();
    if (auto existing = cache.value(key).lock()) return existing;
    auto set = std::make_shared<FontSet>();
    set->normal = normal;
    const QFontMetricsF metrics(normal, device);
    qreal maxAdvance=0;
    for(int ch=32;ch<127;++ch)maxAdvance=std::max(maxAdvance,metrics.horizontalAdvance(QChar(ch)));
    set->cellWidth=std::max(1,qRound(maxAdvance));
    set->cellHeight=std::max(1,qRound(metrics.ascent()+metrics.descent()+metrics.leading()));
    set->baseline=qRound(metrics.ascent()+metrics.leading()/2+(set->cellHeight-metrics.height()-metrics.leading())/2);
    for (int i = 0; i < 4; ++i) {
        QFont &font = set->styles[i];
        font = normal;
        font.setBold(i & 1);
        font.setItalic(i & 2);
        const qreal advance = QFontMetricsF(font, device).horizontalAdvance(QLatin1Char('M'));
        font.setLetterSpacing(QFont::AbsoluteSpacing, set->cellWidth - advance);
        // Fixed-pitch ASCII shaping stays anchored to the full run below.
        // If a font substitution is not fixed pitch, keep full-row text work
        // rather than assume bounded lateral ink on the fallback face.
        if (!QFontInfo(font).fixedPitch()) set->horizontalBleed = maxCols;
        else {
            const QFontMetricsF styled(font,device);
            qreal maxDrift=0,maxOverhang=0;
            for(int c=32;c<127;++c) {
                const QRectF ink=styled.boundingRect(QChar(c));
                maxOverhang=std::max({maxOverhang,-ink.left(),ink.right()-set->cellWidth});
                maxDrift=std::max(maxDrift,std::abs(styled.horizontalAdvance(QChar(c))-set->cellWidth));
            }
            // Per-glyph fractional advance can accumulate over an entire run.
            set->horizontalBleed=std::max(set->horizontalBleed,uint32_t(std::clamp(
                std::ceil((maxOverhang+maxDrift*maxCols)/set->cellWidth)+1.,2.,double(maxCols))));
        }
#if QT_VERSION >= QT_VERSION_CHECK(6, 7, 0)
        // Honor JetBrains Mono’s default ligature features.
#endif
    }
    cache.insert(key, set);
    return set;
}


// Exceptional post-reap resize failure: publish the actual complete grid
// and exit status, never overlay the footer on text. A later real readiness
// edge permits one additional attempt, not a timer or perpetual retry.
struct ExitFooterRetry {
    bool pending=false,ready=false;
    constexpr void readiness(){if(pending)ready=true;}
    constexpr bool admitted()const{return pending&&ready;}
    constexpr void clear(){pending=false;ready=false;}
    constexpr void complete(bool firstExit,bool retried,bool exact){
        if(firstExit){pending=!exact;ready=false;}
        else if(retried||exact)clear();
    }
};
static_assert([]{
    ExitFooterRetry p;
    p.complete(true,false,false); // synthetic resize failure
    if(p.admitted())return false; // no retry from the same receipt
    p.readiness();
    if(!p.admitted())return false;
    p.complete(false,true,false); // second failure consumes the one retry
    p.readiness();
    if(p.admitted())return false;
    p.complete(true,false,false); // independent first-exit admission
    p.complete(false,false,true); // changed geometry already succeeded
    p.readiness();
    return !p.admitted();
}());

class TerminalView final : public QWidget {
    struct PaintWork { size_t bgCells=0, fgCells=0, grayPixels=0; };
    // Non-null only during the explicit private native file-drop fixture.
    struct FileDropProbe { unsigned attempts=0,copy=0; };
    FileDropProbe *fileDropProbe_=nullptr;
public:
    explicit TerminalView(const QByteArray &cwd, const QByteArray &shell,
                          unsigned history, unsigned fontSize, QWidget *parent = nullptr)
        : QWidget(parent), session_(myterm_new_with_primary(80, 24, history,
                    cwd.isEmpty() ? nullptr : cwd.constData(),
                    shell.isEmpty() ? nullptr : shell.constData(),
                    QApplication::clipboard()->supportsSelection())) {
        setFocusPolicy(Qt::StrongFocus);
        setAttribute(Qt::WA_OpaquePaintEvent);
        setAttribute(Qt::WA_InputMethodEnabled);
        setMouseTracking(true);
        setAcceptDrops(true);
        setSizePolicy(QSizePolicy::Expanding, QSizePolicy::Expanding);
        fontSize_ = static_cast<int>(fontSize);
        updateMetrics();
        if (!session_) {
            error_ = QString::fromUtf8(myterm_last_error());
            if (error_.isEmpty()) error_ = QStringLiteral("Unable to open terminal session");
            return;
        }

        myterm_set_render_interest(session_.get(),false);
        const int fd = myterm_fd(session_.get());
        if (fd >= 0) {
            notifier_ = new QSocketNotifier(fd, QSocketNotifier::Read, this);
            connect(notifier_, &QSocketNotifier::activated, this, [this] {
                if(retired_)return;
                // Drain the edge even for hidden panes. Hidden panes retain the
                // terminal model/PTY, but allocate no UI grid.
                myterm_drain(session_.get());
                dispatchNotices();dispatchClipboard();dispatchTitle();
                // This atomic getter does not inspect output or poll /proc.
                // One final worker readiness edge announces child retirement.
                if(!clipboardRetirementReported_&&!clipboardShell()){
                    clipboardRetirementReported_=true;
                    if(clipboardRetired_)clipboardRetired_();
                }
                // Clipboard authority may be unavailable while a worker is
                // live. Only the separately published exit admits fallback.
                if(!renderExitReported_&&myterm_worker_exited(session_.get())){
                    renderExitReported_=true;
                    armReleasedWorkerCacheRetry();
                }
                snapshotDirty_=true;exitFooterRetry_.readiness();
                if(visualSuspended_)return;
                if(isVisible()){
                    if(refreshCallback_)refreshCallback_();
                    else deferRefresh();
                }else if(previewChanged_)previewChanged_();
            });
        } else {
            error_ = QStringLiteral("Terminal readiness descriptor unavailable");
        }
    }

    ~TerminalView() override {
        if (notifier_) notifier_->setEnabled(false);
    }

    QSize sizeHint() const override { return {80 * cellWidth_ + 2 * margin, 24 * cellHeight_ + 2 * margin}; }
    QSize minimumSizeHint() const override { return terminalPaneMinimumHint(); }

    // Logical lifetime ends synchronously when the Rust model removes the
    // pane. QObject/session destruction is deferred until the current event
    // returns, but queued input and notifier work must not survive retirement.
    void retire() {
        if(retired_)return;
        retired_=true;
        selectionScrollTimer_.stop();hideScrollThumb();
        if(notifier_)notifier_->setEnabled(false);
        // Do not acquire the terminal mutex or wait for the PTY child on
        // logical retirement. The worker owns its backend and cleanup.
        if(session_){myterm_set_render_interest(session_.get(),false);myterm_stop(session_.get());}
        snapshotDirty_=false;
        graphemes_.reset();livePreview_=false;
        std::vector<MytermCell>().swap(cells_);fontSet_.reset();
        attachmentStore_.close();
        if(contextMenu_)contextMenu_->close();
    }
    bool retired() const{return retired_;}
    uint32_t closeRisk() const{return retired_||!session_?MYTERM_CLOSE_SAFE:myterm_close_risk(session_.get());}
    uint32_t clipboardShell() const{return retired_?0:myterm_clipboard_shell(session_.get());}
    int openClipboardLease() const{return retired_?-1:myterm_publish_clipboard_pane(session_.get());}
    void setClipboardRetiredCallback(std::function<void()> cb){clipboardRetired_=std::move(cb);}
    void setOpenContextMenu(QMenu *menu){contextMenu_=menu;}
    bool ready() const { return !retired_ && session_ != nullptr && error_.isEmpty(); }
    bool exited() const { return meta_.exited != 0; }
    uint32_t exitCode() const { return meta_.exit_code; }
    void setExitCallback(std::function<void()> cb) {exitCallback_=std::move(cb);}
    const FontSet *fontIdentity() const {return fontSet_.get();}
    std::shared_ptr<const FontSet> fontLease() const {return fontSet_;}
    void reportFont() const {if(fontSet_)fprintf(stderr,"MyTerm font %s %dpt, grid %dx%d, DPI %d\n",QFontInfo(fontSet_->normal).family().toUtf8().constData(),fontSize_,cellWidth_,cellHeight_,logicalDpiY());}
    void setPaneId(uint32_t id){paneId_=id;}
    uint32_t paneId() const{return paneId_;}
    void setFocusCallback(std::function<void()> cb){focusCallback_=std::move(cb);}
    void setTitleCallback(std::function<void()> cb){titleCallback_=std::move(cb);}
    const QString &terminalTitle()const{return terminalTitle_;}
    void dispatchTitle(){
        if(retired_||!session_)return;
        std::array<uint8_t,256> buf;const int n=myterm_pane_take_title(session_.get(),buf.data(),buf.size());
        if(n<0)return;terminalTitle_=QString::fromUtf8(reinterpret_cast<const char*>(buf.data()),n);if(titleCallback_)titleCallback_();
    }
    void setFontCallback(std::function<void(int)> cb){fontCallback_=std::move(cb);}
    void setZoomCallback(std::function<void()> cb) {zoomCallback_=std::move(cb);}
    void setGroupCallback(std::function<void(int)> cb){groupCallback_=std::move(cb);}
    void setNoticeCallback(std::function<void(const QString&,const QString&)> cb){noticeCallback_=std::move(cb);}
    void dispatchNotices() {
        if(retired_)return;
        MytermNotice notice{};
        while(session_ && myterm_pane_take_notice(session_.get(), &notice)) {
            QString title=QString::fromUtf8(reinterpret_cast<const char*>(notice.title),notice.title_len);
            QString body=QString::fromUtf8(reinterpret_cast<const char*>(notice.body),notice.body_len);
            if(noticeCallback_)noticeCallback_(title,body);
        }
    }
    void dispatchClipboard(){
        if(retired_||!session_)return;
        uint32_t location;uint64_t serial;MytermOwnedBytes bytes{};
        for(int i=0;i<2&&myterm_pane_take_clipboard(session_.get(),&location,&serial,&bytes);++i){
            if(location&&!QApplication::clipboard()->supportsSelection()){myterm_ui_bytes_free(bytes);continue;}
            const auto mode=location?QClipboard::Selection:QClipboard::Clipboard;
            const QString text=bytes.len?QString::fromUtf8(reinterpret_cast<const char*>(bytes.ptr),qsizetype(bytes.len)):QString();
            myterm_ui_bytes_free(bytes);setClipboardText(mode,text,serial);
        }
    }
    void setDamageCallback(std::function<void(const QRegion &)> cb) {damageCallback_=std::move(cb);}
    void setPreviewCallback(std::function<void()> cb){previewChanged_=std::move(cb);}
    void setRefreshCallback(std::function<void()> cb){refreshCallback_=std::move(cb);}
    void requestRenderRelease(){
        if(retired_||!session_)return;
        releaseToken_=myterm_release_render_cache(session_.get());
        armReleasedWorkerCacheRetry();
    }
    void armReleasedWorkerCacheRetry(int remaining=12){
        if(!releaseToken_||releaseRetryToken_==releaseToken_||retired_||!session_||!myterm_worker_exited(session_.get())||remaining<=0)return;
        if(isVisible()&&!visualSuspended_)return;
        const auto token=releaseToken_;
        releaseRetryToken_=token;
        QTimer::singleShot(25,this,[this,token,remaining]{
            if(releaseRetryToken_==token)releaseRetryToken_=0;
            if(retired_||!session_||releaseToken_!=token||(isVisible()&&!visualSuspended_))return;
            if(myterm_retry_render_cache_release(session_.get(),token))releaseToken_=0;
            else armReleasedWorkerCacheRetry(remaining-1);
        });
    }
    void refreshPending(){if(!retired_&&!visualSuspended_&&isVisible()&&snapshotDirty_)refresh(true,true);}
    void deferRefresh(){
        if(snapshotQueued_||visualSuspended_||retired_)return;
        snapshotQueued_=true;QTimer::singleShot(0,this,[this]{snapshotQueued_=false;refreshPending();});
    }
    bool visualSuspended()const{return visualSuspended_;}
    void setLivePreview(bool live){
        if(livePreview_==live)return;livePreview_=live;
        if(session_)myterm_set_render_interest(session_.get(),!retired_&&!visualSuspended_&&(isVisible()||live));
        if(!live&&session_&&!isVisible())requestRenderRelease();
    }
    size_t visualCells()const{return cells_.size();}
    bool visualHasImages()const{return meta_.has_images!=0;}
    void setVisualSuspended(bool suspended){
        if(visualSuspended_==suspended||retired_)return;
        visualSuspended_=suspended;
        if(session_)myterm_set_render_interest(session_.get(),!suspended&&(isVisible()||livePreview_));
        if(suspended){
            finishMouseGesture();selectionScrollTimer_.stop();hideScrollThumb();
            // Keep logical selection and PTY state. Only release GUI data.
            std::vector<MytermCell>().swap(cells_);graphemes_.reset();fontSet_.reset();
            pruneFontSets();imageRevision_=0;snapshotDirty_=true;
            if(session_)requestRenderRelease();
        }else if(isVisible()){
            updateMetrics();resizeModel();refresh();schedulePaint();
        }
    }
    int previewFontSize()const{return fontSize_;}
    bool capturePreview(MytermSnapshot &meta,std::vector<MytermCell> &scratch,GraphemeViewport &graphemes){
        if(retired_||visualSuspended_||!session_)return false;
        size_t n=myterm_snapshot_graphemes(session_.get(),scratch.data(),scratch.size(),&meta,&graphemes.store);
        if(n>size_t(maxCols)*maxRows||!n)return false;
        if(n>scratch.size()){scratch.resize(n);n=myterm_snapshot_graphemes(session_.get(),scratch.data(),scratch.size(),&meta,&graphemes.store);}
        if(n>scratch.size()||n!=size_t(meta.cols)*meta.rows||!meta.cols||!meta.rows){if(!isVisible())requestRenderRelease();return false;}
        scratch.resize(n);
        return true;
    }
    bool freezePreview(FrozenPreview &snapshot,std::vector<MytermCell> &scratch,size_t budget){
        const bool ok=capturePreview(snapshot.meta,scratch,snapshot.graphemes);
        if(session_&&!isVisible())requestRenderRelease();
        if(!ok)return false;
        const auto cols=snapshot.meta.cols,rows=snapshot.meta.rows;
        snapshot.rowOffsets.resize(size_t(rows)+1);
        size_t used=0;
        const auto blank=[&](const MytermCell &c){return !c.ch&&!c.combining[0]&&!c.combining[1]&&
            c.bg==snapshot.meta.default_bg&&c.flags==MYTERM_DEFAULT_BG;};
        for(size_t y=0;y<rows;++y){
            size_t n=cols;const auto *row=scratch.data()+y*cols;
            while(n&&blank(row[n-1]))--n;
            used+=n;snapshot.rowOffsets[y+1]=uint32_t(used);
        }
        // Bound pathological all-colored grids; never retain huge inactive
        // previews indefinitely. Ordinary blank-heavy viewports use very
        // little metadata. Keep a stable placeholder if budget exhausted.
        if(used*sizeof(MytermCell)+snapshot.rowOffsets.size()*sizeof(uint32_t)+
           myterm_graphemes_bytes(snapshot.graphemes.store)>budget)return false;
        snapshot.cells.resize(used);
        for(size_t y=0;y<rows;++y){
            const auto first=snapshot.rowOffsets[y],last=snapshot.rowOffsets[y+1];
            if(last>first)std::copy_n(scratch.data()+y*cols,last-first,snapshot.cells.data()+first);
        }
        return true;
    }
    bool paintPreview(QPainter &painter,const QRect &target,std::vector<MytermCell> &scratch,GraphemeViewport &graphemes,QString &text,const std::shared_ptr<const FontSet>&font) {
        if(retired_||visualSuspended_||!session_||target.isEmpty())return false;
        MytermSnapshot meta{};
        // A live preview borrows current image pixels only for this paint.
        struct Release {TerminalView *view;bool hidden;~Release(){if(hidden)view->requestRenderRelease();} } release{this,!isVisible()&&!livePreview_};
        if(!capturePreview(meta,scratch,graphemes))return false;
        return paintPreviewCells(painter,target,meta,scratch,graphemes,text,font,true);
    }
    bool paintFrozenPreview(QPainter &painter,const QRect &target,FrozenPreview &f,
                            std::vector<MytermCell> &scratch,QString &text,const std::shared_ptr<const FontSet>&font){
        if(retired_||visualSuspended_)return false;
        const size_t n=size_t(f.meta.cols)*f.meta.rows;
        if(!n||f.rowOffsets.size()!=size_t(f.meta.rows)+1)return false;
        scratch.assign(n,MytermCell{0,0xffffff,f.meta.default_bg,MYTERM_DEFAULT_BG,{}});
        for(size_t y=0;y<f.meta.rows;++y){
            const auto first=f.rowOffsets[y],last=f.rowOffsets[y+1];
            if(last>first)std::copy_n(f.cells.data()+first,last-first,scratch.data()+y*f.meta.cols);
        }
        return paintPreviewCells(painter,target,f.meta,scratch,f.graphemes,text,font,false);
    }
    bool paintPreviewCells(QPainter &painter,const QRect &target,const MytermSnapshot &meta,
                           const std::vector<MytermCell> &scratch,const GraphemeViewport &graphemes,
                           QString &text,const std::shared_ptr<const FontSet>&font,bool liveImages){
        if(!font||target.isEmpty()||!meta.cols||!meta.rows||scratch.size()!=size_t(meta.cols)*meta.rows)return false;
        const qreal baseWidth=meta.cols*font->cellWidth,baseHeight=meta.rows*font->cellHeight;
        const qreal scale=std::min(target.width()/baseWidth,target.height()/baseHeight);
        if(scale<=0)return false;
        painter.save();painter.setClipRect(target,Qt::IntersectClip);
        painter.fillRect(target,Qt::black);
        painter.translate(target.x()+(target.width()-baseWidth*scale)/2,target.y()+(target.height()-baseHeight*scale)/2);
        painter.scale(scale,scale);
        const int cw=font->cellWidth,ch=font->cellHeight;
        const CellGrid glyphGrid(painter);
        const auto images=[&](uint32_t layer){
            if(!meta.has_images||!liveImages)return;
            ImageContext context{painter,QRectF(0,0,baseWidth,baseHeight),cw,ch,
                qreal(cw)/std::max(1,sentCellWidth_),qreal(ch)/std::max(1,sentCellHeight_)};
            myterm_visit_images(session_.get(),layer,visitImage,&context);
        };
        images(0);
        for(uint32_t row=0;row<meta.rows;++row){
            const auto *cells=scratch.data()+size_t(row)*meta.cols;
            // Merge runs of background colors. Most cells have black/default bg.
            for(uint32_t col=0;col<meta.cols;){
                uint32_t first=col,bg=cells[col].bg;
                const bool defaultBg=cells[col].flags&MYTERM_DEFAULT_BG;
                do{++col;}while(col<meta.cols&&cells[col].bg==bg&&bool(cells[col].flags&MYTERM_DEFAULT_BG)==defaultBg);
                if(bg!=0||!defaultBg)painter.fillRect(QRect(int(first)*cw,int(row)*ch,int(col-first)*cw,ch),rgb(bg));
            }
        }
        images(1);
        for(uint32_t row=0;row<meta.rows;++row){
            const auto *cells=scratch.data()+size_t(row)*meta.cols;
            for(uint32_t col=0;col<meta.cols;){
                const auto &cell=cells[col];
                if(!cell.ch || (cell.ch==' '&&!cell.combining[0]) || (cell.flags&MYTERM_SPACER)){++col;continue;}
                const uint32_t fg=cell.fg, style=cell.flags&(MYTERM_BOLD|MYTERM_ITALIC);
                const int x=int(col)*cw;
                const int span=(cell.flags&MYTERM_WIDE)&&col+1<meta.cols?2:1;
                if(drawCellGlyph(painter,glyphGrid,cell,x,int(row)*ch,span*cw,ch,rgb(fg))){++col;continue;}
                painter.setPen(rgb(fg));
                painter.setFont(font->styles[(style&MYTERM_BOLD?1:0)|(style&MYTERM_ITALIC?2:0)]);
                text.clear();
                if(asciiCell(cell)){
                    do{appendCell(text,cells[col]);++col;}while(col<meta.cols&&asciiCell(cells[col])&&cells[col].fg==fg&&(cells[col].flags&(MYTERM_BOLD|MYTERM_ITALIC))==style);
                }else{
                    appendCell(text,cell,graphemes.store,size_t(row)*meta.cols+col);++col;
                    painter.save();painter.setClipRect(QRect(x,int(row)*ch,span*cw,ch),Qt::IntersectClip);
                    painter.drawText(QPointF(x,int(row)*ch+font->baseline),text);painter.restore();continue;
                }
                painter.drawText(QPointF(x,int(row)*ch+font->baseline),text);
            }
        }
        images(2);
        painter.restore();
        if(meta.has_images&&!liveImages){
            // No frozen decoded pixel copy. Stable small label while the
            // inactive group remains frozen; the live pane still owns images.
            painter.save();painter.setClipRect(target,Qt::IntersectClip);painter.setFont(QApplication::font());
            const auto label=QStringLiteral("Image preview paused");
            const QRect box(target.x(),target.bottom()-20,std::min(target.width(),painter.fontMetrics().horizontalAdvance(label)+8),21);
            painter.fillRect(box,palette().color(QPalette::Window));painter.setPen(palette().color(QPalette::WindowText));
            painter.drawText(box,Qt::AlignCenter,painter.fontMetrics().elidedText(label,Qt::ElideRight,box.width()-4));painter.restore();
        }
        return true;
    }
    void schedulePaint(const QRegion &damage) {
        if(retired_||visualSuspended_||damage.isEmpty())return;
        if(damageCallback_)damageCallback_(damage);else update(damage);
    }
    void schedulePaint() {schedulePaint(QRegion(rect()));}
    QByteArray currentDirectory() const {
        if(retired_)return {};
        QByteArray path(4096, Qt::Uninitialized);
        size_t len = myterm_cwd(session_.get(), reinterpret_cast<uint8_t *>(path.data()), size_t(path.size()));
        if (!len || len > size_t(path.size())) return {};
        path.resize(qsizetype(len)); return path;
    }
    bool verifyAppMouseRouting() {
        // A real PTY consumer enables OpenCode-style tracking and prints the
        // exact bytes it received. No hook substitutes for the GUI dispatcher.
        if(!sendInput("stty -echo -icanon min 0 time 10; printf '\\033[?1003h\\033[?1006h\\033]22;pointer\\007%s%s\\n' MYTERM_MOUSE_ READY; dd bs=1 status=none | od -An -tx1 -v; stty sane; printf '\\033[?1003l\\033[?1006l\\033]22;\\007%s%s\\n' MYTERM_MOUSE_ DONE\n"))return false;
        auto waitFor=[&](QStringView marker,int ms){QElapsedTimer t;t.start();while(t.elapsed()<ms){QApplication::processEvents();repaint();if(visibleText().contains(marker))return true;QThread::msleep(5);}return false;};
        if(!waitFor(u"MYTERM_MOUSE_READY",2000) || !(meta_.mode & MYTERM_MOUSE_MOTION) || meta_.mouse_shape!=3){fprintf(stderr,"mouse fixture not ready: mode=%u shape=%u cursor=%d\n",meta_.mode,meta_.mouse_shape,int(cursor().shape()));return false;}
        updatePointer(Qt::NoModifier);if(cursor().shape()!=Qt::PointingHandCursor)return false;
        const auto point=[&](int x,int y){return QPointF(x*cellWidth_+1,y*cellHeight_+1);};
        const auto mouse=[&](QEvent::Type type,int x,int y,Qt::MouseButton button,Qt::MouseButtons buttons,Qt::KeyboardModifiers mods=Qt::NoModifier){
            const auto at=point(x,y);QMouseEvent e(type,at,mapToGlobal(at.toPoint()),button,buttons,mods);QApplication::sendEvent(this,&e);
        };
        QByteArray want;
        const auto seq=[&](int code,int x,int y,bool release=false){want+="\x1b[<"+QByteArray::number(code)+';'+QByteArray::number(x+1)+';'+QByteArray::number(y+1)+(release?'m':'M');};
        // Hover/dedup, app right click despite Ctrl, and a context event after
        // modifiers change. It must never open the terminal's own menu.
        mouse(QEvent::MouseMove,4,5,Qt::NoButton,Qt::NoButton);seq(35,4,5);
        mouse(QEvent::MouseMove,4,5,Qt::NoButton,Qt::NoButton);
        mouse(QEvent::MouseButtonPress,4,5,Qt::RightButton,Qt::RightButton,Qt::ControlModifier);seq(18,4,5);
        mouse(QEvent::MouseButtonRelease,4,5,Qt::RightButton,Qt::NoButton,Qt::ControlModifier|Qt::ShiftModifier);seq(22,4,5,true);
        QContextMenuEvent context(QContextMenuEvent::Mouse,point(4,5).toPoint(),mapToGlobal(point(4,5).toPoint()),Qt::ControlModifier|Qt::ShiftModifier);
        QApplication::sendEvent(this,&context);
        // Shift alone must be delivered. Changing modifiers mid-drag must
        // retain app ownership and deliver a matching release.
        mouse(QEvent::MouseButtonPress,3,3,Qt::LeftButton,Qt::LeftButton,Qt::ShiftModifier);seq(4,3,3);
        mouse(QEvent::MouseMove,5,3,Qt::NoButton,Qt::LeftButton,Qt::ControlModifier|Qt::ShiftModifier);seq(52,5,3);
        mouse(QEvent::MouseButtonRelease,5,3,Qt::LeftButton,Qt::NoButton);seq(0,5,3,true);
        // Ctrl+Shift starts an ordinary local selection even if the app owns
        // mouse mode; releasing the modifiers mid-gesture cannot leak bytes.
        mouse(QEvent::MouseButtonPress,1,1,Qt::LeftButton,Qt::LeftButton,Qt::ControlModifier|Qt::ShiftModifier);
        if(cursor().shape()!=Qt::IBeamCursor){fprintf(stderr,"mouse override cursor=%d\n",int(cursor().shape()));return false;}
        mouse(QEvent::MouseMove,5,1,Qt::NoButton,Qt::LeftButton);
        mouse(QEvent::MouseButtonRelease,5,1,Qt::LeftButton,Qt::NoButton);
        if(!selection_.active || selectionRange().second-selectionRange().first!=4){fprintf(stderr,"mouse local selection: active=%d span=%zu\n",int(selection_.active),selectionRange().second-selectionRange().first);return false;}
        mouse(QEvent::MouseButtonPress,2,2,Qt::LeftButton,Qt::LeftButton);seq(0,2,2);
        if(selection_.active){fprintf(stderr,"app press did not clear local selection\n");return false;}
        mouse(QEvent::MouseButtonRelease,2,2,Qt::LeftButton,Qt::NoButton);seq(0,2,2,true);
        // Ctrl scroll is application input, not an in-terminal font change;
        // horizontal scroll is also passed through the negotiated encoder.
        const auto at=point(4,4);int original=fontSize_;
        QWheelEvent wheel(at,mapToGlobal(at.toPoint()),QPoint(),QPoint(120,120),Qt::NoButton,Qt::ControlModifier,Qt::NoScrollPhase,false);
        QApplication::sendEvent(this,&wheel);seq(80,4,4);seq(82,4,4);
        if(fontSize_!=original){fprintf(stderr,"mouse app wheel zoomed\n");return false;}
        if(!waitFor(u"MYTERM_MOUSE_DONE",4000)){fprintf(stderr,"mouse fixture did not finish\n");return false;}
        const auto text=visibleText();const auto start=text.lastIndexOf("MYTERM_MOUSE_READY"),end=text.lastIndexOf("MYTERM_MOUSE_DONE");
        if(start<0 || end<=start){fprintf(stderr,"mouse fixture missing markers\n");return false;}
        const auto found=text.mid(start+QStringLiteral("MYTERM_MOUSE_READY").size(),end-start-QStringLiteral("MYTERM_MOUSE_READY").size()).simplified();
        const auto expected=QString::fromLatin1(want.toHex(' '));
        if(found!=expected){fprintf(stderr,"Mouse bytes mismatch: got '%s', expected '%s'\n",found.toUtf8().constData(),expected.toUtf8().constData());return false;}
        if((meta_.mode & MYTERM_MOUSE_MOTION) || meta_.mouse_shape!=8){fprintf(stderr,"mouse fixture did not restore mode/shape\n");return false;}
        return true;
    }
    bool verifySelectionMarker(QStringView marker) {
        if(!meta_.cols || marker.isEmpty())return false;
        const size_t n=size_t(marker.size());
        for(size_t start=0;start+n<=cells_.size();++start) {
            if(start/meta_.cols!=(start+n-1)/meta_.cols)continue;
            bool match=true;
            for(size_t i=0;i<n;++i)if(cells_[start+i].ch!=marker[qsizetype(i)].unicode()){match=false;break;}
            if(!match)continue;
            const auto point=[this](size_t index){return QPointF((index%meta_.cols)*cellWidth_+cellWidth_/2,(index/meta_.cols)*cellHeight_+cellHeight_/2);};
            const auto a=point(start),b=point(start+n-1);
            QMouseEvent press(QEvent::MouseButtonPress,a,mapToGlobal(a.toPoint()),Qt::LeftButton,Qt::LeftButton,Qt::NoModifier);
            QApplication::sendEvent(this,&press);
            if(selection_.active)return false;
            QMouseEvent clickRelease(QEvent::MouseButtonRelease,a,mapToGlobal(a.toPoint()),Qt::LeftButton,Qt::NoButton,Qt::NoModifier);
            QApplication::sendEvent(this,&clickRelease);
            MytermOwnedBytes clickBytes{};const auto clickStatus=myterm_pane_copy(session_.get(),&clickBytes);myterm_ui_bytes_free(clickBytes);
            if(selection_.active||clickStatus!=0)return false;
            QApplication::sendEvent(this,&press);
            QMouseEvent move(QEvent::MouseMove,b,mapToGlobal(b.toPoint()),Qt::NoButton,Qt::LeftButton,Qt::NoModifier);
            QApplication::sendEvent(this,&move);
            QMouseEvent release(QEvent::MouseButtonRelease,b,mapToGlobal(b.toPoint()),Qt::LeftButton,Qt::NoButton,Qt::NoModifier);
            QApplication::sendEvent(this,&release);
            const QColor fg=effectiveFg(start),bg=effectiveBg(start);
            const bool exact=selection_.active && selectionRange()==std::make_pair(start,start+n-1)
                && fg.red()>fg.green()+20 && fg.red()>fg.blue()+20 && bg==QColor(48,48,57);
            if(exact && QGuiApplication::platformName()=="offscreen"){
                copy();
                if(QApplication::clipboard()->text()!=marker){clearSelection();return false;}
            }
            if(!exact){clearSelection();return false;}
            const auto mid=point(start+n/2);
            QMouseEvent dbl(QEvent::MouseButtonDblClick,mid,mapToGlobal(mid.toPoint()),Qt::LeftButton,Qt::LeftButton,Qt::NoModifier);
            QApplication::sendEvent(this,&dbl);
            QMouseEvent up(QEvent::MouseButtonRelease,mid,mapToGlobal(mid.toPoint()),Qt::LeftButton,Qt::NoButton,Qt::NoModifier);
            QApplication::sendEvent(this,&up);
            if(!selection_.active||selectionRange()!=std::make_pair(start,start+n-1)){clearSelection();return false;}
            QKeyEvent ctrl(QEvent::KeyPress,Qt::Key_Control,Qt::ControlModifier);
            QKeyEvent shift(QEvent::KeyPress,Qt::Key_Shift,Qt::ControlModifier|Qt::ShiftModifier);
            QApplication::sendEvent(this,&ctrl);QApplication::sendEvent(this,&shift);
            if(!selection_.active||selectionRange()!=std::make_pair(start,start+n-1)){clearSelection();return false;}
            QKeyEvent copyKey(QEvent::KeyPress,Qt::Key_C,Qt::ControlModifier|Qt::ShiftModifier);
            QApplication::sendEvent(this,&copyKey);
            if(QGuiApplication::platformName()=="offscreen"&&QApplication::clipboard()->text()!=marker){clearSelection();return false;}
            QKeyEvent shiftUp(QEvent::KeyRelease,Qt::Key_Shift,Qt::ControlModifier);
            QKeyEvent ctrlUp(QEvent::KeyRelease,Qt::Key_Control,Qt::NoModifier);
            QApplication::sendEvent(this,&shiftUp);QApplication::sendEvent(this,&ctrlUp);
            const bool kept=selection_.active&&selectionRange()==std::make_pair(start,start+n-1);
            if(!kept){clearSelectionDamage();return false;}
            syncPending();
            if(!selection_.active)return false;
            const QRegion oldDamage=rangeRows(selectionRange());
            QRegion localDamage;
            auto previousCallback=std::move(damageCallback_);
            damageCallback_=[&](const QRegion &r){
                localDamage+=r;
                if(previousCallback)previousCallback(r);else update(r);
            };
            const auto pressKey=[this](int code){
                QKeyEvent p(QEvent::KeyPress,code,Qt::NoModifier);
                QApplication::sendEvent(this,&p);
                QKeyEvent r(QEvent::KeyRelease,code,Qt::NoModifier);
                QApplication::sendEvent(this,&r);
            };
            pressKey(Qt::Key_Left);
            const bool cleared=!selection_.active&&localDamage==oldDamage;
            localDamage=QRegion{};
            pressKey(Qt::Key_Right);
            const bool noRedundantPaint=localDamage.isEmpty();
            damageCallback_=std::move(previousCallback);
            myterm_pane_reset_click(paneUi_.get());
            fprintf(stderr,"MyTerm key damage cleared_rows=%d no_redundant_paint=%d\n",int(cleared),int(noRedundantPaint));
            return cleared&&noRedundantPaint;
        }
        return false;
    }
    bool verifyExitedHistory(){
        if(!exited()||!meta_.history_size||!meta_.cols)return false;
        const auto footer=exitFooterRect();
        if(footer.isEmpty()||footer.left()!=0||footer.bottom()!=height()-1||
           footer.top()<margin+int(meta_.rows)*cellHeight_)return false;
        const QByteArray marker("MYTERM_EXIT_MARKER");
        for(size_t start=0;start+size_t(marker.size())<=cells_.size();++start){
            const size_t end=start+size_t(marker.size())-1;
            if(start/meta_.cols!=end/meta_.cols)continue;
            bool match=true;
            for(qsizetype n=0;n<marker.size();++n)if(cells_[start+size_t(n)].ch!=uint8_t(marker[n])){match=false;break;}
            if(!match)continue;
            const auto point=[this](size_t i){return QPointF((i%meta_.cols)*cellWidth_+cellWidth_/2,(i/meta_.cols)*cellHeight_+cellHeight_/2);};
            const auto a=point(start),b=point(end);
            QMouseEvent press(QEvent::MouseButtonPress,a,mapToGlobal(a.toPoint()),Qt::LeftButton,Qt::LeftButton,Qt::NoModifier);
            QMouseEvent move(QEvent::MouseMove,b,mapToGlobal(b.toPoint()),Qt::NoButton,Qt::LeftButton,Qt::NoModifier);
            QMouseEvent release(QEvent::MouseButtonRelease,b,mapToGlobal(b.toPoint()),Qt::LeftButton,Qt::NoButton,Qt::NoModifier);
            QApplication::sendEvent(this,&press);QApplication::sendEvent(this,&move);QApplication::sendEvent(this,&release);
            const auto exactCopy=[&]{MytermOwnedBytes bytes{};const auto rc=myterm_pane_copy(session_.get(),&bytes);
                const bool ok=rc==1&&QByteArray::fromRawData(reinterpret_cast<const char*>(bytes.ptr),qsizetype(bytes.len))==marker;
                myterm_ui_bytes_free(bytes);return ok;};
            if(!exactCopy())return false;
            const auto wheel=[&](int delta){QWheelEvent e(a,mapToGlobal(a.toPoint()),QPoint(),QPoint(0,delta),
                Qt::NoButton,Qt::NoModifier,Qt::NoScrollPhase,false,Qt::MouseEventNotSynthesized);QApplication::sendEvent(this,&e);};
            wheel(120);
            if(!meta_.display_offset||!exactCopy())return false;
            wheel(-120);
            if(meta_.display_offset||!exactCopy())return false;
            clearSelection();myterm_pane_reset_click(paneUi_.get());return true;
        }
        return false;
    }
    bool verifyScrollThumb(){
        if(!ready()||!meta_.history_size)return false;
        myterm_scroll_bottom(session_.get());refresh();hideScrollThumb();const auto geometry=size();const auto grid=QSize(int(meta_.cols),int(meta_.rows));
        // Actual native probe delivered angle=12*pixel for continuous
        // Wayland axes, and angle300/pixel38 for accelerated physical wheel.
        // Exercise those same QWheelEvent fields through the real pane.
        const QPoint center(width()/2,height()/2);
        const auto continuous=[&](int pixels,Qt::ScrollPhase phase=Qt::NoScrollPhase){
            QWheelEvent e(QPointF(center),mapToGlobal(center),QPoint(0,pixels),QPoint(0,12*pixels),Qt::NoButton,Qt::NoModifier,phase,false,Qt::MouseEventSynthesizedBySystem);
            QApplication::sendEvent(this,&e);
        };
        continuous(cellHeight_/2,Qt::ScrollBegin);if(meta_.display_offset!=0)return false;
        continuous(cellHeight_-cellHeight_/2);if(meta_.display_offset!=1)return false;
        continuous(0,Qt::ScrollEnd);
        myterm_scroll_bottom(session_.get());refresh();hideScrollThumb();
        auto detent=[&](int px){
            QWheelEvent e(QPointF(center),mapToGlobal(center),QPoint(0,px),QPoint(0,300),Qt::NoButton,Qt::NoModifier,Qt::NoScrollPhase,false,Qt::MouseEventNotSynthesized);
            QApplication::sendEvent(this,&e);
        };
        if(meta_.history_size>=15){
            detent(38);if(meta_.display_offset!=6)return false;
            detent(37);if(meta_.display_offset!=15)return false;
            myterm_scroll_bottom(session_.get());refresh();hideScrollThumb();
        }
        fprintf(stderr,"MyTerm native continuous pixel scroll and physical wheel sensitivity PASS\n");
        QWheelEvent wheel(QPointF(width()/2,height()/2),mapToGlobal(QPoint(width()/2,height()/2)),QPoint(),QPoint(0,120),Qt::NoButton,Qt::NoModifier,Qt::NoScrollPhase,false);
        QApplication::sendEvent(this,&wheel);
        if(!scrollThumbVisible_||!meta_.display_offset||scrollThumbRect().width()!=3)return false;
        auto thumb=scrollThumbRect();QPointF start(thumb.center());
        QMouseEvent press(QEvent::MouseButtonPress,start,mapToGlobal(start.toPoint()),Qt::LeftButton,Qt::LeftButton,Qt::NoModifier);
        QApplication::sendEvent(this,&press);
        if(!scrollDragging_||scrollThumbTimer_.isActive())return false;
        const auto move=[&](int y){const QPointF p(width()-2,y);
            QMouseEvent e(QEvent::MouseMove,p,mapToGlobal(p.toPoint()),Qt::NoButton,Qt::LeftButton,Qt::NoModifier);QApplication::sendEvent(this,&e);};
        move(-height());if(meta_.display_offset!=meta_.history_size)return false;
        move(height()/2);if(meta_.display_offset==0||meta_.display_offset>=meta_.history_size)return false;
        move(height()*2);if(meta_.display_offset!=0)return false;
        QMouseEvent release(QEvent::MouseButtonRelease,start,mapToGlobal(start.toPoint()),Qt::LeftButton,Qt::NoButton,Qt::NoModifier);
        QApplication::sendEvent(this,&release);
        if(scrollDragging_||!scrollThumbTimer_.isActive())return false;
        if(size()!=geometry||QSize(int(meta_.cols),int(meta_.rows))!=grid)return false;
        QElapsedTimer wait;wait.start();while(scrollThumbVisible_&&wait.elapsed()<1100){QCoreApplication::processEvents();QThread::msleep(5);}
        if(scrollThumbVisible_||scrollThumbTimer_.isActive())return false;
        for(int scenario=0;scenario<3;++scenario){
            QApplication::sendEvent(this,&wheel);
            if(!scrollThumbVisible_)return false;
            QPointF at(scrollThumbRect().center());
            QMouseEvent start(scenario==2?QEvent::MouseButtonDblClick:QEvent::MouseButtonPress,at,mapToGlobal(at.toPoint()),Qt::LeftButton,Qt::LeftButton,Qt::NoModifier);
            QApplication::sendEvent(this,&start);
            if(!scrollDragging_)return false;
            if(scenario==0){QEvent ungrab(QEvent::UngrabMouse);QApplication::sendEvent(this,&ungrab);}
            if(scenario==1){QFocusEvent out(QEvent::FocusOut,Qt::OtherFocusReason);QApplication::sendEvent(this,&out);}
            const auto offset=meta_.display_offset;const QPointF p(width()-2,-height());
            QMouseEvent noButton(QEvent::MouseMove,p,mapToGlobal(p.toPoint()),Qt::NoButton,Qt::NoButton,Qt::NoModifier);
            QApplication::sendEvent(this,&noButton);
            if(scrollDragging_||scrollThumbVisible_||scrollThumbTimer_.isActive()||meta_.display_offset!=offset)return false;
            myterm_scroll_bottom(session_.get());refresh();
        }
        return true;
    }

    bool verifyLongHistoryScrollThumb(){
        // A real private PTY with the full configured 10K retention budget.
        // No clipboard or screenshot of a live user's shell is involved.
        if(!sendInput("stty -echo; seq 1 10100; printf '%s%s\\n' MYTERM_SCROLL_ READY; read -r x; stty echo; exit 0\n"))return false;
        const auto wait=[&](auto condition,int timeout=5000){
            QElapsedTimer timer;timer.start();
            while(timer.elapsed()<timeout){
                QCoreApplication::processEvents();refresh();
                if(condition())return true;
                QThread::msleep(5);
            }
            return false;
        };
        const auto fail=[&](const char *stage){
            fprintf(stderr,"MyTerm long-history thumb fixture failed: %s history=%u offset=%u rows=%u height=%d dragging=%d\n",
                    stage,meta_.history_size,meta_.display_offset,meta_.rows,height(),int(scrollDragging_));
            return false;
        };
        if(!wait([&]{return meta_.history_size>=9000&&visibleText().contains(u"MYTERM_SCROLL_READY");}))return fail("history");
        myterm_scroll_bottom(session_.get());myterm_scroll(session_.get(),3);refresh();
        if(meta_.display_offset!=3)return fail("initial offset");
        showScrollThumb();
        const auto thumb=scrollThumbRect();const int travel=scrollTrackHeight()-thumb.height();
        const auto grid=QSize(int(meta_.cols),int(meta_.rows)),geometry=size();
        const auto selection=selection_;
        const uint32_t history=meta_.history_size;
        // Require a truly lossy round-trip for the former absolute mapping.
        if(!scrollThumbVisible_||travel<=5||thumb.top()<6||
           history-uint32_t(uint64_t(history)*thumb.top()/travel)==3)return fail("quantization precondition");
        const QPoint start=thumb.center();
        const auto event=[&](QEvent::Type type,QPoint p,Qt::MouseButton button,Qt::MouseButtons buttons){
            QMouseEvent e(type,QPointF(p),mapToGlobal(p),button,buttons,Qt::NoModifier);
            QApplication::sendEvent(this,&e);
        };
        const auto move=[&](int y){event(QEvent::MouseMove,QPoint(start.x(),y),Qt::NoButton,Qt::LeftButton);};
        event(QEvent::MouseButtonPress,start,Qt::LeftButton,Qt::LeftButton);
        if(!scrollDragging_||scrollThumbTimer_.isActive()||meta_.display_offset!=3)return fail("thumb press");
        move(start.y());if(meta_.display_offset!=3)return fail("stationary move");
        move(start.y()-5);
        if(meta_.display_offset!=3+uint32_t((int64_t(5)*history+travel/2)/travel))return fail("relative drag");
        move(start.y());if(meta_.display_offset!=3)return fail("anchor return");
        move(-height());if(meta_.display_offset!=meta_.history_size)return fail("top endpoint");
        move(height()*2);if(meta_.display_offset!=0)return fail("bottom endpoint");
        event(QEvent::MouseButtonRelease,QPoint(start.x(),height()*2),Qt::LeftButton,Qt::NoButton);
        if(scrollDragging_||!scrollThumbTimer_.isActive()||size()!=geometry||QSize(int(meta_.cols),int(meta_.rows))!=grid||
           selection_.active!=selection.active||selection_.anchor!=selection.anchor||selection_.end!=selection.end)return fail("release geometry/selection");
        // The same real view is genuinely squeezed to a 12-pixel pane (its
        // declared minimum is 1x1); a full-track thumb cannot drag. Normal
        // text click, wheel and retained history remain available, even after
        // this exact fixture shell exits. No synthetic snapshot substitution.
        const int oldMin=minimumHeight(),oldMax=maximumHeight();
        setFixedHeight(12);
        const auto tiny=[&]{
            if(!wait([&]{return height()==12&&meta_.rows==1&&meta_.history_size>3;}))return fail("tiny geometry");
            myterm_scroll_bottom(session_.get());myterm_scroll(session_.get(),3);refresh();showScrollThumb();
            const auto bulb=scrollThumbRect();
            if(!scrollThumbVisible_||bulb.height()!=scrollTrackHeight()||meta_.display_offset!=3)return fail("tiny overlay");
            const QPoint at=bulb.center();
            event(QEvent::MouseButtonPress,at,Qt::LeftButton,Qt::LeftButton);
            if(scrollDragging_||meta_.display_offset!=3)return fail("tiny press");
            event(QEvent::MouseButtonRelease,at,Qt::LeftButton,Qt::NoButton);
            if(meta_.display_offset!=3||selection_.active)return fail("tiny release");
            QWheelEvent wheel(QPointF(width()/2,height()/2),mapToGlobal(QPoint(width()/2,height()/2)),
                QPoint(),QPoint(0,120),Qt::NoButton,Qt::NoModifier,Qt::NoScrollPhase,false);
            QApplication::sendEvent(this,&wheel);
            return (!scrollDragging_&&meta_.display_offset>3)||fail("tiny wheel");
        };
        bool ok=tiny();
        if(ok)ok=(sendInput("\n",false)&&wait([&]{return exited();}))?tiny():fail("fixture exit");
        setMaximumHeight(oldMax);setMinimumHeight(oldMin);
        if(ok)fprintf(stderr,"MyTerm long-history thumb anchor, exact endpoints, tiny running/exited pane PASS history=%u\n",history);
        return ok;
    }

    bool verifyCrossScrollSelection(){
        if(!meta_.cols||meta_.cols<12||meta_.rows<2)return false;
        clearSelection();
        if(!sendInput(R"(i=0; while [ $i -lt 80 ]; do printf 'SELROW%03d\n' "$i"; i=$((i+1)); done; printf '%s%s\n' SELECTION_ READY)" "\n"))return false;
        const auto marker=[this](int number)->std::optional<size_t>{
            const QString label=QStringLiteral("SELROW%1").arg(number,3,10,QLatin1Char('0'));
            for(size_t i=0;i+size_t(label.size())<=cells_.size();++i){
                if(i/meta_.cols!=(i+size_t(label.size())-1)/meta_.cols)continue;
                bool same=true;for(qsizetype j=0;j<label.size();++j)if(cells_[i+size_t(j)].ch!=label[j].unicode()){same=false;break;}
                if(same)return i;
            }return {};
        };
        QElapsedTimer wait;wait.start();
        while((!marker(79)||!visibleText().contains(QStringLiteral("SELECTION_READY")))&&wait.elapsed()<1500){QCoreApplication::processEvents();QThread::msleep(5);refresh();}
        auto start=marker(79);if(!start)return false;
        const auto point=[this](size_t i){return QPointF(margin+(i%meta_.cols)*cellWidth_+cellWidth_/2,margin+(i/meta_.cols)*cellHeight_+cellHeight_/2);};
        const auto a=point(*start+8);
        QMouseEvent press(QEvent::MouseButtonPress,a,mapToGlobal(a.toPoint()),Qt::LeftButton,Qt::LeftButton,Qt::NoModifier);
        QApplication::sendEvent(this,&press);
        const int steps=(int(meta_.rows)+8)/3;
        const auto wheel=[this](QPointF at,int amount,Qt::MouseButtons buttons){
            QWheelEvent e(at,mapToGlobal(at.toPoint()),QPoint(),QPoint(0,amount),buttons,Qt::NoModifier,Qt::NoScrollPhase,false);
            QApplication::sendEvent(this,&e);
        };
        wheel(a,120*steps,Qt::LeftButton);
        if(!meta_.display_offset)return false;
        const QPointF above(margin+cellWidth_/2,margin-5);
        QMouseEvent outside(QEvent::MouseMove,above,mapToGlobal(above.toPoint()),Qt::NoButton,Qt::LeftButton,Qt::NoModifier);
        QApplication::sendEvent(this,&outside);
        const auto before=meta_.display_offset;QElapsedTimer dwell;dwell.start();
        while(meta_.display_offset==before&&dwell.elapsed()<500){QCoreApplication::processEvents();QThread::msleep(5);}
        if(meta_.display_offset<=before)return false;
        int first=-1;std::optional<size_t> target;
        for(int n=0;n<79;++n)if(auto i=marker(n)){first=n;target=i;break;}
        if(!target)return false;
        const auto b=point(*target);
        QMouseEvent move(QEvent::MouseMove,b,mapToGlobal(b.toPoint()),Qt::NoButton,Qt::LeftButton,Qt::NoModifier);
        QApplication::sendEvent(this,&move);
        QMouseEvent release(QEvent::MouseButtonRelease,b,mapToGlobal(b.toPoint()),Qt::LeftButton,Qt::NoButton,Qt::NoModifier);
        QApplication::sendEvent(this,&release);
        if(selectionScrollTimer_.isActive()||first<0||!selection_.active)return false;
        QByteArray expected;
        for(int n=first;n<=79;++n){if(n!=first)expected+='\n';expected+=QStringLiteral("SELROW%1").arg(n,3,10,QLatin1Char('0')).toUtf8();}
        const auto exactCopy=[&]{MytermOwnedBytes bytes{};const auto rc=myterm_pane_copy(session_.get(),&bytes);
            const auto match=rc==1&&QByteArray::fromRawData(reinterpret_cast<const char*>(bytes.ptr),qsizetype(bytes.len))==expected;
            myterm_ui_bytes_free(bytes);return match;};
        if(!exactCopy())return false;
        // Scrolling after release must preserve the full selection and copy.
        wheel(b,-120*steps,Qt::NoButton);
        QKeyEvent page(QEvent::KeyPress,Qt::Key_PageUp,Qt::ShiftModifier);
        QApplication::sendEvent(this,&page);
        if(!exactCopy())return false;
        if(QGuiApplication::platformName()=="offscreen"){
            QKeyEvent copyKey(QEvent::KeyPress,Qt::Key_C,Qt::ControlModifier|Qt::ShiftModifier);
            QApplication::sendEvent(this,&copyKey);
            if(QApplication::clipboard()->text().toUtf8()!=expected)return false;
        }
        fprintf(stderr,"MyTerm cross-scroll selection rows=%d clipboard=%lld bytes autoscroll=PASS\n",80-first,static_cast<long long>(expected.size()));
        clearSelectionDamage();myterm_scroll_bottom(session_.get());refresh();return true;
    }
    // A deterministic raster oracle uses the same paintContents/visitImage
    // entry points as the widget, with no readback or counters in normal use.
    bool verifyGraphemeOverflow() {
        const auto full=QStringLiteral("a\u0301\u0327\u0308");
        const auto prefix=QStringLiteral("a\u0301\u0327");
        const auto emoji=QStringLiteral("👩🏽‍💻");
        const auto family=QStringLiteral("👨‍👩‍👧‍👦");
        // Real PTY/terminal/parser, not a synthetic cell. Clear command
        // echo before placing the two clusters at identical columns.
        const QByteArray cmd="printf '\\033[2J\\033[H\\033[?25l"+full.toUtf8()+"|LONG\\r\\n"
            +prefix.toUtf8()+"|SHORT\\r\\n"+emoji.toUtf8()+"|EMOJI\\r\\n"+family.toUtf8()+"|FAMILY\\r\\n'\n";
        if(!sendInput(cmd))return false;
        QElapsedTimer wait;wait.start();
        while(wait.elapsed()<1800 && !visibleText().contains(family+"|FAMILY")){
            QCoreApplication::processEvents();QThread::msleep(5);refresh(false);
        }
        if(!visibleText().contains(full+"|LONG") || !visibleText().contains(prefix+"|SHORT") ||
            !visibleText().contains(emoji+"|EMOJI")||!visibleText().contains(family+"|FAMILY")||
            cells_.empty() || !(cells_[0].flags&MYTERM_GRAPHEME_OVERFLOW)||meta_.rows<4||meta_.cols<3)return false;
        for(size_t row:{2u,3u}){
            const size_t i=row*meta_.cols;
            if(!(cells_[i].flags&MYTERM_GRAPHEME_OVERFLOW)||!(cells_[i].flags&MYTERM_WIDE)||
                !(cells_[i+1].flags&MYTERM_SPACER)||cells_[i+2].ch!='|')return false;
        }
        QString actual;appendCell(actual,cells_[0],graphemes_.store,0);
        if(actual!=full)return false;
        // A separate overview scratch has the same complete cluster and
        // does not mutate the live store. Render both via production painter.
        std::vector<MytermCell> previewCells;
        GraphemeViewport previewStore;QString previewText;
        const QSize rasterSize(int(meta_.cols)*cellWidth_,int(meta_.rows)*cellHeight_);
        if(rasterSize.isEmpty())return false;
        QImage preview(rasterSize,QImage::Format_RGB32);preview.fill(Qt::black);
        {QPainter p(&preview);if(!paintPreview(p,QRect(QPoint(),rasterSize),previewCells,previewStore,previewText,fontSet_))return false;}
        actual.clear();appendCell(actual,previewCells[0],previewStore.store,0);
        if(actual!=full)return false;
        for(size_t row:{2u,3u}){
            const size_t i=row*meta_.cols;actual.clear();
            appendCell(actual,previewCells[i],previewStore.store,i);
            if(actual!=(row==2?emoji:family)||previewCells[i+2].ch!='|')return false;
        }
        const QRect cellBox(margin,margin,cellWidth_,cellHeight_);
        QImage original(size(),QImage::Format_RGB32),truncated(size(),QImage::Format_RGB32);
        original.fill(Qt::black);truncated.fill(Qt::black);
        {QPainter p(&original);paintContents(p,QRegion(rect()));}
        const auto saved=cells_[0];cells_[0].flags&=~MYTERM_GRAPHEME_OVERFLOW;
        {QPainter p(&truncated);paintContents(p,QRegion(rect()));}
        cells_[0]=saved;
        const auto fullInk=original.copy(cellBox),prefixInk=truncated.copy(cellBox);
        // Font engines are allowed to produce identical ink for a mark with
        // no supported glyph. Explicitly distinguish this from pixel proof.
        const bool distinct=fullInk!=prefixInk;
        if(distinct && preview.copy(QRect(0,0,cellWidth_,cellHeight_))==prefixInk)return false;
        fprintf(stderr,"Full Grapheme visible/preview UTF-16 and two-cell emoji/family width PASS; combining raster %s\n",
                distinct?"different from truncated prefix PASS":"indistinguishable with current font (text parity PASS)");
        return sendInput("printf '\\033[?25h'\n");
    }
    bool verifyBrailleGrid() {
        const auto savedMeta=meta_;auto savedCells=std::move(cells_);
        const auto savedSelection=selection_;const auto savedBg=defaultBg_;
        const bool pass=[&]() {
            constexpr int cols=16,rows=20;
            meta_={};meta_.cols=cols;meta_.rows=rows;meta_.cursor_shape=MYTERM_CURSOR_HIDDEN;
            defaultBg_=Qt::black;
            cells_.assign(cols*rows,MytermCell{0,0xffffff,0,MYTERM_DEFAULT_BG,{}});
            for(unsigned i=0;i<256;++i) {
                // Different colors, explicit background and font styles
                // prove that the geometry is independent of styling.
                cells_[i]={0x2800+i,0x30c080+(i%3)*0x100a03,0x142030,
                           uint32_t((i%4)|((i%2)?MYTERM_DEFAULT_BG:0)),{}};
            }
            MytermSelection sel{};sel.active=1;sel.anchor=0;sel.end=127;setSelectionFixture(sel);
            for(int r=16;r<18;++r)for(int c=0;c<2;++c)cells_[r*cols+c]={0x28ff,0xffffff,0,MYTERM_DEFAULT_BG,{}};
            // Non-braille symbols and braille+combining marks stay on the
            // previous text path. Include genuinely wide fallback cells.
            const uint32_t mixed[]={0x2500,0x2502,0x253c,0x25a0,0x2592,0xe0b0,0xe0b2,0x754c,0,0x1f642,0,0x28ff,0x03bb};
            for(unsigned c=0;c<std::size(mixed);++c) {
                auto &cell=cells_[18*cols+c];cell.ch=mixed[c];cell.fg=0xffb376;
                if(c==7||c==9)cell.flags|=MYTERM_WIDE;
                if(c==8||c==10)cell.flags|=MYTERM_SPACER;
                if(c==11)cell.combining[0]=0x301;
            }
            cells_[19*cols]={0x28ff,0x88eeff,0,MYTERM_DEFAULT_BG|MYTERM_WIDE,{}};
            cells_[19*cols+1].flags|=MYTERM_SPACER;
            const QRect grid(0,0,cols*cellWidth_,rows*cellHeight_);
            const unsigned bits[4][2]={{0,3},{1,4},{2,5},{6,7}};
            for(qreal dpr:{1.,1.25,2.})for(qreal scale:{1.,.72}) {
                const qreal factor=dpr*scale;
                if(std::min(cellWidth_/2.,cellHeight_/4.)*factor<2.)continue;
                QImage rendered(QSize(qCeil(grid.width()*factor),qCeil(grid.height()*factor)),QImage::Format_ARGB32_Premultiplied);
                rendered.setDevicePixelRatio(dpr);rendered.fill(Qt::black);
                {QPainter p(&rendered);p.scale(scale,scale);paintContents(p,QRegion(grid));}
                auto bin=[&](qreal l,qreal r){return std::pair<int,int>{qCeil(l*factor-.5),qCeil(r*factor-.5)};};
                auto pattern=[&](int x,int y,int w,int h,unsigned mask,QColor fg,QColor bg) {
                    for(unsigned r=0;r<4;++r)for(unsigned c=0;c<2;++c) {
                        const auto [l,rr]=bin(x+c*w/2.,x+(c+1)*w/2.);
                        const auto [t,b]=bin(y+r*h/4.,y+(r+1)*h/4.);
                        int ink=0; qreal sumX=0,sumY=0;
                        for(int yy=t;yy<b;++yy)for(int xx=l;xx<rr;++xx) {
                            const auto color=rendered.pixelColor(xx,yy);
                            if(color==fg){++ink;sumX+=xx+.5;sumY+=yy+.5;}
                            else if(color!=bg) {
                                const qreal lx=(xx+.5)/factor-x,ly=(yy+.5)/factor-y;
                                // Qt's non-antialiased fractional rectangle fill
                                // can assign a boundary pixel to the neighboring
                                // cell's differently colored background.
                                if(lx>1./factor&&lx<w-1./factor&&ly>1./factor&&ly<h-1./factor){
                                    fprintf(stderr,"Braille unexpected interior color %d,%d actual=%08x expected=%08x\n",xx,yy,color.rgba(),bg.rgba());return false;
                                }
                            }
                        }
                        const bool set=mask&(1u<<bits[r][c]);
                        if(set!=bool(ink))return false;
                        if(ink&&(std::abs(sumX/ink-(x+(c+.5)*w/2.)*factor)>1.01||
                                 std::abs(sumY/ink-(y+(r+.5)*h/4.)*factor)>1.01))return false;
                    }return true;
                };
                for(unsigned i=0;i<256;++i) {
                    const auto &cell=cells_[i];
                    const QColor bg=selected(i)?effectiveBg(i):(cell.flags&MYTERM_DEFAULT_BG?defaultBg_:rgb(cell.bg));
                    if(!pattern(int(i%cols)*cellWidth_,int(i/cols)*cellHeight_,cellWidth_,cellHeight_,i,effectiveFg(i),bg)) {
                        fprintf(stderr,"Braille pattern %02x failed dpr=%.2f scale=%.2f\n",i,double(dpr),double(scale));return false;
                    }
                }
                if(!pattern(0,19*cellHeight_,2*cellWidth_,cellHeight_,255,rgb(cells_[19*cols].fg),defaultBg_))return false;
                // Adjacent fully populated cells have the same pitch across
                // boundaries as within a cell. Raster quantization can vary
                // neighboring center distances by at most one pixel.
                auto gaps=[&](bool vertical) {
                    const int fixed=qFloor((vertical?cellWidth_/4.:(16+1./8)*cellHeight_)*factor);
                    const auto [lo,hi]=vertical?bin(16*cellHeight_,18*cellHeight_):bin(0,2*cellWidth_);
                    std::vector<double> centers;
                    for(int i=lo;i<hi;) {
                        auto ink=[&](int at){return rendered.pixelColor(vertical?fixed:at,vertical?at:fixed)==Qt::white;};
                        if(!ink(i)){++i;continue;}const int from=i;
                        while(i<hi&&ink(i))++i;
                        centers.push_back((from+i)/2.);
                    }
                    if(centers.size()!=(vertical?8u:4u))return false;
                    const double pitch=(vertical?cellHeight_/4.:cellWidth_/2.)*factor;
                    for(size_t i=1;i<centers.size();++i)if(std::abs(centers[i]-centers[i-1]-pitch)>1.01)return false;
                    return true;
                };
                if(!gaps(true)||!gaps(false)){fprintf(stderr,"Braille seam failed dpr=%.2f scale=%.2f\n",double(dpr),double(scale));return false;}
                // Compare all mixed non-braille pixels with the exact former
                // Qt drawText/clip path, with the same fractional transform.
                QImage reference(rendered.size(),rendered.format());reference.setDevicePixelRatio(dpr);reference.fill(Qt::black);
                {
                    QPainter p(&reference);p.scale(scale,scale);QString text;
                    for(unsigned c=0;c<std::size(mixed);++c) {
                        const auto &cell=cells_[18*cols+c];if(!cell.ch)continue;
                        const int x=int(c)*cellWidth_,y=18*cellHeight_,span=(cell.flags&MYTERM_WIDE)?2:1;
                        p.setPen(rgb(cell.fg));p.setFont(fontSet_->styles[0]);text.clear();appendCell(text,cell);
                        p.save();p.setClipRect(QRect(x,y,span*cellWidth_,cellHeight_),Qt::IntersectClip);
                        p.drawText(QPointF(x,y+baseline_),text);p.restore();
                    }
                }
                const auto [top,bottom]=bin(18*cellHeight_,19*cellHeight_);
                for(int y=top;y<bottom;++y)for(int x=0;x<rendered.width();++x)
                    if(rendered.pixel(x,y)!=reference.pixel(x,y)){fprintf(stderr,"Braille regression mixed x=%d y=%d\n",x,y);return false;}
                // Dirty cell repaint, including a selected dot cell and a
                // wide trailing spacer, must exactly match complete paint.
                if(scale==1.) {
                    QRegion dirty(QRect(3*cellWidth_,2*cellHeight_,cellWidth_,cellHeight_));
                    dirty+=QRect(cellWidth_,19*cellHeight_,cellWidth_,cellHeight_);
                    QImage partial=rendered.copy();partial.setDevicePixelRatio(dpr);
                    {QPainter p(&partial);p.setClipRegion(dirty);p.fillRect(grid,Qt::magenta);paintContents(p,dirty);}
                    if(partial!=rendered){fprintf(stderr,"Braille damage mismatch DPR %.2f\n",double(dpr));return false;}
                }
            }
            // Actual paint loop, repeated full cells, vs the old clipped
            // font shaping path. Same target and warm caches.
            QImage bench(QSize(80*cellWidth_,24*cellHeight_),QImage::Format_ARGB32_Premultiplied);
            MytermCell full{0x28ff,0xffffff,0,MYTERM_DEFAULT_BG,{}};
            auto raster=[&](bool procedural){
                QElapsedTimer timer;timer.start();
                for(int repeat=0;repeat<12;++repeat){
                    QPainter p(&bench);p.fillRect(bench.rect(),Qt::black);p.setPen(Qt::white);p.setFont(fontSet_->styles[0]);
                    const QString text(QChar(0x28ff));
                    for(int r=0;r<24;++r)for(int c=0;c<80;++c) {
                        const int x=c*cellWidth_,y=r*cellHeight_;
                        if(procedural)drawBrailleCell(p,full,x,y,cellWidth_,cellHeight_,Qt::white);
                        else {p.save();p.setClipRect(QRect(x,y,cellWidth_,cellHeight_),Qt::IntersectClip);p.drawText(QPointF(x,y+baseline_),text);p.restore();}
                    }
                }return timer.nsecsElapsed()/1000;
            };
            const auto old=raster(false),now=raster(true);
            fprintf(stderr,"Braille grid all 256 patterns, seams, mixed glyphs, wide, selection, fractional DPR/scale, damage PASS; %dx%d legacy=%lldus procedural=%lldus\n",
                    cellWidth_,cellHeight_,(long long)old,(long long)now);
            return true;
        }();
        meta_=savedMeta;cells_=std::move(savedCells);setSelectionFixture(savedSelection);defaultBg_=savedBg;
        return pass;
    }
    bool verifyBlockGrid() {
        window()->activateWindow();setFocus(Qt::OtherFocusReason);QApplication::processEvents();
        const auto savedMeta=meta_;auto savedCells=std::move(cells_);
        const auto savedSelection=selection_;const auto savedBg=defaultBg_;
        const bool pass=[&]() {
            constexpr int cols=32,rows=6;
            meta_={};meta_.cols=cols;meta_.rows=rows;meta_.cursor_shape=MYTERM_CURSOR_HIDDEN;
            defaultBg_=Qt::black;
            cells_.assign(cols*rows,MytermCell{0,0xffffff,0,MYTERM_DEFAULT_BG,{}});
            for(int r=0;r<2;++r)for(int c=0;c<cols;++c)cells_[r*cols+c].ch=0x2588;
            for(int c=0;c<cols;++c)cells_[2*cols+c].ch=c%2?0x2584:0x2580;
            for(int r=3;r<5;++r)for(unsigned c=0;c<cols;++c) {
                auto &cell=cells_[r*cols+c];cell.ch=0x2580+c;
                if(cell.ch>=0x2591&&cell.ch<=0x2593)cell.ch=0; // shades tested by previous glyph oracle
                cell.fg=(c%2)?0xef9f45:0x58c5ed;cell.bg=0x243546;
                cell.flags=(c%2)?MYTERM_DEFAULT_BG:MYTERM_BOLD|MYTERM_ITALIC;
            }
            cells_[5*cols]={0x2588,0x80e0f0,0,MYTERM_WIDE|MYTERM_DEFAULT_BG,{}};
            cells_[5*cols+1].flags|=MYTERM_SPACER;
            MytermSelection sel{};sel.active=1;sel.anchor=4*cols;sel.end=5*cols-1;setSelectionFixture(sel);
            const QRect rect(0,0,cols*cellWidth_,rows*cellHeight_);
            // An independent 8x8 occupancy model; rounds absolute shared
            // endpoints in device pixels, including odd-size halves.
            auto lit=[](unsigned ch,int x,int y) {
                if(ch==0x2580)return y<4;
                if(ch>=0x2581&&ch<=0x2588)return y>=int(0x2588-ch);
                if(ch>=0x2589&&ch<=0x258f)return x<int(0x2590-ch);
                if(ch==0x2590)return x>=4;
                if(ch==0x2594)return y==0;
                if(ch==0x2595)return x==7;
                const bool left=x<4,top=y<4;
                switch(ch){
                case 0x2596:return left&&!top;
                case 0x2597:return !left&&!top;
                case 0x2598:return left&&top;
                case 0x2599:return left||!top;
                case 0x259a:return left==top;
                case 0x259b:return left||top;
                case 0x259c:return !left||top;
                case 0x259d:return !left&&top;
                case 0x259e:return left!=top;
                case 0x259f:return !left||!top;
                default:return false;
                }
            };
            for(qreal dpr:{1.,1.25,1.5,2.})for(qreal scale:{1.,.73}) {
                const QPointF origin=scale==1.?QPointF():QPointF(.37,.61);
                const auto px=[&](qreal x){return qRound((origin.x()+scale*x)*dpr);};
                const auto py=[&](qreal y){return qRound((origin.y()+scale*y)*dpr);};
                QImage image(QSize(qCeil((origin.x()+rect.width()*scale)*dpr)+2,qCeil((origin.y()+rect.height()*scale)*dpr)+2),QImage::Format_ARGB32_Premultiplied);
                image.setDevicePixelRatio(dpr);image.fill(Qt::magenta);
                {QPainter p(&image);p.translate(origin);p.scale(scale,scale);paintContents(p,QRegion(rect));}
                auto verify=[&](const QImage &target,bool cursor) {
                    for(int r=0;r<rows;++r)for(int c=0;c<cols;++c) {
                        const size_t i=size_t(r)*cols+c;const auto &cell=cells_[i];
                        if(cell.flags&MYTERM_SPACER)continue;
                        const int span=cell.flags&MYTERM_WIDE?2:1;
                        QColor fg=effectiveFg(i),bg=selected(i)?effectiveBg(i):(cell.flags&MYTERM_DEFAULT_BG?defaultBg_:rgb(cell.bg));
                        if(cursor&&r==3&&c==0){fg=rgb(cell.bg);bg=rgb(cell.fg);}
                        for(int sy=0;sy<8;++sy)for(int sx=0;sx<8;++sx){
                            const auto expected=lit(cell.ch,sx,sy)?fg:bg;
                            for(int yy=py((r+sy/8.)*cellHeight_);yy<py((r+(sy+1)/8.)*cellHeight_);++yy)
                                for(int xx=px((c+sx*span/8.)*cellWidth_);xx<px((c+(sx+1)*span/8.)*cellWidth_);++xx)
                                    if(target.pixelColor(xx,yy)!=expected) {
                                        fprintf(stderr,"Block grid U+%04x pixel(%d,%d) expected=%08x got=%08x DPR %.2f scale %.2f cursor=%d\n",
                                            cell.ch,xx,yy,expected.rgba(),target.pixelColor(xx,yy).rgba(),double(dpr),double(scale),int(cursor));
                                        return false;
                                    }
                        }
                    }
                    // No spill into a neighbor or outside the terminal.
                    for(int y=0;y<target.height();++y)for(int x=0;x<target.width();++x)
                        if((x<px(0)||y<py(0)||x>=px(rect.width())||y>=py(rect.height()))&&target.pixelColor(x,y)!=Qt::magenta)return false;
                    return true;
                };
                if(!verify(image,false))return false;
                if(scale==1.) {
                    // Distinct colored neighbor, selected lower block and
                    // wide trailing spacer. Fractional clip and shared edges
                    // must exactly match a complete production paint.
                    QRegion dirty(QRect(11*cellWidth_,3*cellHeight_,cellWidth_,cellHeight_));
                    dirty+=QRect(23*cellWidth_,4*cellHeight_,cellWidth_,cellHeight_);
                    dirty+=QRect(cellWidth_,5*cellHeight_,cellWidth_,cellHeight_);
                    QImage partial=image.copy();partial.setDevicePixelRatio(dpr);
                    {QPainter p(&partial);p.setClipRegion(dirty);p.fillRect(rect,Qt::yellow);paintContents(p,dirty);}
                    if(partial!=image){fprintf(stderr,"Block grid dirty mismatch DPR %.2f\n",double(dpr));return false;}
                    if(hasFocus()) {
                        meta_.cursor_shape=MYTERM_CURSOR_BLOCK;meta_.cursor_row=3;meta_.cursor_col=0;
                        QImage cursor=image.copy();cursor.setDevicePixelRatio(dpr);
                        {QPainter p(&cursor);paintContents(p,QRegion(rect));}
                        meta_.cursor_shape=MYTERM_CURSOR_HIDDEN;
                        if(!verify(cursor,true))return false;
                    }
                }
            }
            // Same 80x24 raster workload as the Braille benchmark, using
            // the former font path and the production shared-edge painter.
            QImage bench(QSize(80*cellWidth_,24*cellHeight_),QImage::Format_ARGB32_Premultiplied);
            const MytermCell solid{0x2588,0xffffff,0,MYTERM_DEFAULT_BG,{}};
            auto raster=[&](bool procedural) {
                QElapsedTimer timer;timer.start();
                for(int repeat=0;repeat<12;++repeat){
                    QPainter p(&bench);p.fillRect(bench.rect(),Qt::black);p.setPen(Qt::white);p.setFont(fontSet_->styles[0]);
                    const QString text(QChar(0x2588));const CellGrid grid(p);
                    for(int r=0;r<24;++r)for(int c=0;c<80;++c){
                        const int x=c*cellWidth_,y=r*cellHeight_;
                        if(procedural)drawCellGlyph(p,grid,solid,x,y,cellWidth_,cellHeight_,Qt::white);
                        else{p.save();p.setClipRect(QRect(x,y,cellWidth_,cellHeight_),Qt::IntersectClip);p.drawText(QPointF(x,y+baseline_),text);p.restore();}
                    }
                }return timer.nsecsElapsed()/1000;
            };
            const auto old=raster(false),now=raster(true);
            fprintf(stderr,"Block grid all solid fractions/quadrants, full/half seams, colors, wide, selection, fractional DPR/preview transforms and dirty parity PASS (cursor focus=%d), legacy=%lldus procedural=%lldus\n",int(hasFocus()),(long long)old,(long long)now);
            return true;
        }();
        meta_=savedMeta;cells_=std::move(savedCells);setSelectionFixture(savedSelection);defaultBg_=savedBg;
        return pass;
    }
    bool verifyBlockPreview() {
        // A real PTY updates the production overview snapshot. Use a
        // fractional overview tile and color, not a synthetic painter-only
        // invocation, to check that neither horizontal nor vertical seams
        // reappear after scaling.
        const auto blocks=QString(20,QChar(0x2588)).toUtf8();
        auto command=QByteArray("stty -echo; printf '\\033[2J\\033[38;2;255;255;255m\\033[1;1H%s\\033[2;1H%s\\033[0m\\033[4;1H%s%s' '")+blocks+"' '"+blocks+"' BLOCK_ READY; read -r x; stty echo\n";
        if(!sendInput(command))return false;
        QElapsedTimer wait;wait.start();
        while(wait.elapsed()<2000){QApplication::processEvents();refresh();if(visibleText().contains(u"BLOCK_READY"))break;QThread::msleep(5);}
        if(!visibleText().contains(u"BLOCK_READY")||meta_.cols<20||meta_.rows<4)return false;
        const auto font=fontSet_;
        const qreal bw=meta_.cols*font->cellWidth,bh=meta_.rows*font->cellHeight;
        const QRect target(3,5,qRound(bw*.73),qRound(bh*.73));
        const qreal scale=std::min(target.width()/bw,target.height()/bh);
        std::vector<MytermCell> scratch;GraphemeViewport graphemes;QString text;
        for(qreal dpr:{1.25,1.5,2.}) {
            QImage image(QSize(qCeil((target.right()+3)*dpr),qCeil((target.bottom()+3)*dpr)),QImage::Format_ARGB32_Premultiplied);
            image.setDevicePixelRatio(dpr);image.fill(Qt::magenta);
            {QPainter p(&image);if(!paintPreview(p,target,scratch,graphemes,text,font))return false;}
            const qreal x=target.x()+(target.width()-bw*scale)/2,y=target.y()+(target.height()-bh*scale)/2;
            const int l=qRound(x*dpr),rr=qRound((x+20*font->cellWidth*scale)*dpr),t=qRound(y*dpr),b=qRound((y+2*font->cellHeight*scale)*dpr);
            for(int yy=t;yy<b;++yy)for(int xx=l;xx<rr;++xx)if(image.pixelColor(xx,yy)!=Qt::white) {
                fprintf(stderr,"Block preview seam %d,%d DPR %.2f got=%08x\n",xx,yy,double(dpr),image.pixelColor(xx,yy).rgba());return false;
            }
        }
        sendInput("\n",false);fprintf(stderr,"Block grid actual PTY overview scaling PASS\n");return true;
    }
    bool verifyCursorColor() {
        // A private PTY changes only cursor color; the cursor never moves and
        // the text is identical. Test actual callback/metadata-to-paint damage.
        if(!sendInput(QByteArray(R"(stty -echo; printf '\033[0m\033]112\007\033[2J\033[H%s%s\033[?25h\033[6 q\033[3;3H' CURSOR_ COLOR_READY; read -r x; printf '\033]12;#ff1234\007'; read -r x; printf '\033]12;#000000\033\\'; read -r x; printf '\033]112\007'; read -r x; stty echo)")+"\n"))return false;
        const auto wait=[&](uint32_t color,bool ready) {
            QElapsedTimer timer;timer.start();
            while(timer.elapsed()<2000) {
                QApplication::processEvents();refresh();
                if(meta_.cursor_color==color&&meta_.cursor_col==2&&meta_.cursor_row==2
                   &&meta_.cursor_shape==MYTERM_CURSOR_BEAM&&(!ready||visibleText().contains(u"CURSOR_COLOR_READY")))return true;
                QThread::msleep(5);
            }
            return false;
        };
        if(!wait(0,true))return false;
        const QPoint pixel(margin+2*cellWidth_,margin+2*cellHeight_);
        if(!rect().contains(pixel))return false;
        QImage incremental(size(),QImage::Format_ARGB32_Premultiplied);incremental.fill(Qt::black);
        {QPainter p(&incremental);paintContents(p,QRegion(rect()));}
        const QColor fallback=rgb(cells_[size_t(2)*meta_.cols+2].fg);
        if(incremental.pixelColor(pixel)!=fallback)return false;

        const uint32_t states[]={MYTERM_CURSOR_COLOR_EXPLICIT|0xff1234u,MYTERM_CURSOR_COLOR_EXPLICIT,0};
        const QColor expected[]={rgb(0xff1234),Qt::black,fallback};
        for(size_t i=0;i<3;++i) {
            auto saved=std::move(damageCallback_);
            QRegion dirty;
            damageCallback_=[&](const QRegion&r){dirty+=r;};
            const bool arrived=sendInput("\n",false)&&wait(states[i],false);
            damageCallback_=std::move(saved);
            if(!arrived||dirty.isEmpty()||!dirty.contains(pixel)||dirty.boundingRect()==rect())return false;
            QImage full(size(),QImage::Format_ARGB32_Premultiplied);full.fill(Qt::black);
            {QPainter p(&full);paintContents(p,QRegion(rect()));}
            {QPainter p(&incremental);p.setClipRegion(dirty);paintContents(p,dirty);}
            if(full.pixelColor(pixel)!=expected[i]||incremental!=full)return false;
        }
        sendInput("\n",false);
        fprintf(stderr,"MyTerm stationary OSC12/112 explicit color, black, reset and local paint parity PASS\n");
        return true;
    }
    bool verifyDamagePainting() {
        const auto savedMeta=meta_;
        auto savedCells=std::move(cells_);
        const auto savedSelection=selection_;
        meta_={};meta_.cols=240;meta_.rows=12;meta_.cursor_shape=MYTERM_CURSOR_HIDDEN;
        setSelectionFixture({});
        cells_.assign(size_t(meta_.cols)*meta_.rows,MytermCell{0,0xd5d5d5,0,MYTERM_DEFAULT_BG,{}});
        const auto put=[&](uint32_t row,uint32_t col,const QString &text,uint32_t flags,uint32_t fg) {
            for(QChar ch:text) {
                if(col>=meta_.cols)break;
                cells_[size_t(row)*meta_.cols+col++]={ch.unicode(),fg,0,flags|MYTERM_DEFAULT_BG,{}};
            }
        };
        for(uint32_t row=0;row<meta_.rows;++row) {
            put(row,0,QString(35,u'N'),0,0x80d090);
            put(row,190,QString(35,u'X'),MYTERM_BOLD,0x9388cc);
        }
        put(2,60,QStringLiteral("       != == -> => === <= >= ffi       "),MYTERM_ITALIC|MYTERM_UNDERLINE,0xeedd99);
        put(3,70,QStringLiteral("bold -> => !=="),MYTERM_BOLD|MYTERM_STRIKE,0xeeeeee);
        cells_[size_t(5)*meta_.cols+90]={0x754c,0xfafafa,0x112233,MYTERM_WIDE,{}};
        cells_[size_t(5)*meta_.cols+91]={0,0xfafafa,0x112233,MYTERM_SPACER,{}};
        cells_[size_t(7)*meta_.cols+100]={0x1f642,0xfafafa,0,MYTERM_WIDE|MYTERM_DEFAULT_BG,{}};
        cells_[size_t(7)*meta_.cols+101]={0,0xfafafa,0,MYTERM_SPACER|MYTERM_DEFAULT_BG,{}};
        for(uint32_t col=40;col<120;++col)cells_[size_t(9)*meta_.cols+col]={0,0x9988aa,0x243344,0,{}};
        const QRect grid(0,0,int(meta_.cols)*cellWidth_,int(meta_.rows)*cellHeight_);
        const auto cellRect=[&](int col,int row){return QRect(col*cellWidth_,row*cellHeight_,cellWidth_,cellHeight_);};
        QRegion dirty(cellRect(69,2));dirty+=cellRect(75,3);dirty+=cellRect(91,5);dirty+=cellRect(101,7);
        dirty+=cellRect(48,9);dirty+=cellRect(113,9);dirty+=cellRect(115,10);
        PaintWork fullWork{},partialWork{};
        QImage full(grid.size(),QImage::Format_ARGB32_Premultiplied);full.fill(Qt::black);
        {QPainter paint(&full);paintContents(paint,QRegion(grid),&fullWork);}
        QImage partial=full.copy();
        {QPainter paint(&partial);paint.setClipRegion(dirty);paint.fillRect(grid,QColor(250,0,255));
            paintContents(paint,dirty,&partialWork);}
        bool same=full==partial;
        if(!same)for(int y=0;y<full.height();++y)for(int x=0;x<full.width();++x)
            if(full.pixel(x,y)!=partial.pixel(x,y)){fprintf(stderr,"damage cell mismatch x=%d y=%d\n",x,y);y=full.height();break;}
        meta_=savedMeta;cells_=std::move(savedCells);setSelectionFixture(savedSelection);

        // Exercise the Gray+alpha route directly; PNG decoders can otherwise
        // normalize grayscale into RGBA and accidentally miss this branch.
        constexpr uint32_t w=5200,h=120;
        QByteArray pixels(qsizetype(w)*h*2,Qt::Uninitialized);
        for(uint32_t y=0;y<h;++y)for(uint32_t x=0;x<w;++x) {
            const size_t at=(size_t(y)*w+x)*2;
            pixels[qsizetype(at)]=char((x*13+y*3)%256);
            pixels[qsizetype(at+1)]=char((x*7+y*11)%256);
        }
        MytermImage image{};image.pixels=reinterpret_cast<const uint8_t*>(pixels.constData());image.len=size_t(pixels.size());
        image.width=w;image.height=h;image.format=3;image.col=-2;image.row=1;image.offset_x=3;image.offset_y=2;
        image.dest_w=5009;image.dest_h=217;image.src_x=5;image.src_y=3;image.src_w=w-9;image.src_h=h-7;
        const QRect imageGrid(0,0,600,260);
        QRegion imageDirty(QRect(83,40,12,8));imageDirty+=QRect(101,64,9,5);
        PaintWork imageFull{},imagePartial{};
        for(qreal dpr:{1.,1.25}) {
            QImage baseline(QSize(qRound(imageGrid.width()*dpr),qRound(imageGrid.height()*dpr)),QImage::Format_ARGB32_Premultiplied);
            baseline.setDevicePixelRatio(dpr);baseline.fill(Qt::black);
            {QPainter paint(&baseline);paint.setClipRect(imageGrid);ImageContext ctx{paint,QRectF(imageGrid),8,18,.119,.93,nullptr,&imageFull};
                visitImage(&ctx,&image);}
            QImage candidate=baseline.copy();
            {QPainter paint(&candidate);paint.setClipRegion(imageDirty);paint.fillRect(imageGrid,Qt::black);
                ImageContext ctx{paint,QRectF(imageGrid),8,18,.119,.93,&imageDirty,&imagePartial};
                visitImage(&ctx,&image);}
            if(baseline!=candidate) {
                same=false;
                for(int y=0;y<baseline.height();++y)for(int x=0;x<baseline.width();++x)
                    if(baseline.pixel(x,y)!=candidate.pixel(x,y)){
                        fprintf(stderr,"damage Gray+alpha mismatch dpr=%.2f x=%d y=%d\n",double(dpr),x,y);y=baseline.height();break;}
            }
        }
        fprintf(stderr,"MyTerm damage parity=%d bg=%zu/%zu fg=%zu/%zu gray=%zu/%zu bleed=%u\n",int(same),
            partialWork.bgCells,fullWork.bgCells,partialWork.fgCells,fullWork.fgCells,imagePartial.grayPixels,imageFull.grayPixels,fontSet_->horizontalBleed);
        return same&&partialWork.bgCells<fullWork.bgCells&&partialWork.fgCells<fullWork.fgCells
            &&imagePartial.grayPixels<imageFull.grayPixels;
    }
    bool verifyStaticImageDamage(){
        // A real PTY renders a Kitty placement, then waits for an input
        // line before changing unrelated terminal cells.
        if(!sendInput(QByteArray(R"(stty -echo; printf '\033[2J\033[3;2H\033_Ga=T,t=d,f=32,s=1,v=1,i=42,c=2,r=2,C=1,q=2;/wAA/w==\033\\\033[10;10H%s%s' IMG_ READY; read -r x; printf '\033[12;20H%s%s' IMG_ CHANGE; read -r x; printf '\033[3;2H\033_Ga=T,t=d,f=32,s=1,v=1,i=42,c=2,r=2,C=1,q=2;AP8A/w==\033\\\033[12;20H%s%s' IMG_ REPLACE; read -r x; stty echo)")+"\n"))return false;
        auto wait=[&](QStringView marker){QElapsedTimer t;t.start();while(t.elapsed()<2000){QApplication::processEvents();refresh();if(meta_.has_images&&imageRevision_&&visibleText().contains(marker))return true;QThread::msleep(5);}return false;};
        if(!wait(u"IMG_READY")){fprintf(stderr,"static image fixture not ready: image=%u revision=%llu text=%s\n",meta_.has_images,(unsigned long long)imageRevision_,visibleText().toUtf8().constData());return false;}
        const auto revision=imageRevision_;
        QImage old(size(),QImage::Format_ARGB32_Premultiplied);old.fill(Qt::black);
        {QPainter p(&old);paintContents(p,QRegion(rect()));}
        const QPoint pixel(margin+cellWidth_+cellWidth_/2,margin+2*cellHeight_+cellHeight_/2);
        auto red=old.pixelColor(pixel);
        if(red.red()<200||red.green()>30){fprintf(stderr,"static fixture pixel %d %d %d\n",red.red(),red.green(),red.blue());return false;}
        auto saved=std::move(damageCallback_);
        QRegion dirty;damageCallback_=[&](const QRegion &r){dirty+=r;};
        if(!sendInput("\n",false)||!wait(u"IMG_CHANGE")){damageCallback_=std::move(saved);return false;}
        damageCallback_=std::move(saved);
        if(imageRevision_!=revision||dirty.isEmpty()||dirty.boundingRect()==rect()){
            fprintf(stderr,"static image damage revision %llu -> %llu, changed %dx%d / %dx%d\n",(unsigned long long)revision,(unsigned long long)imageRevision_,dirty.boundingRect().width(),dirty.boundingRect().height(),width(),height());return false;
        }
        QImage full(size(),QImage::Format_ARGB32_Premultiplied);full.fill(Qt::black);
        PaintWork allWork{},dirtyWork{};
        {QPainter p(&full);paintContents(p,QRegion(rect()),&allWork);}
        {QPainter p(&old);p.setClipRegion(dirty);paintContents(p,dirty,&dirtyWork);}
        const bool same=old==full;
        fprintf(stderr,"Static image damage parity=%d dirty=%dx%d / %dx%d, bg=%zu/%zu fg=%zu/%zu\n",int(same),dirty.boundingRect().width(),dirty.boundingRect().height(),width(),height(),dirtyWork.bgCells,allWork.bgCells,dirtyWork.fgCells,allWork.fgCells);
        if(!same||dirtyWork.bgCells>=allWork.bgCells||dirtyWork.fgCells>=allWork.fgCells)return false;
        saved=std::move(damageCallback_);dirty=QRegion{};damageCallback_=[&](const QRegion &r){dirty+=r;};
        if(!sendInput("\n",false)||!wait(u"IMG_REPLACE")){damageCallback_=std::move(saved);return false;}
        damageCallback_=std::move(saved);
        if(imageRevision_==revision||dirty.isEmpty()||dirty.boundingRect()==rect())return false;
        QImage replaced(size(),QImage::Format_ARGB32_Premultiplied);replaced.fill(Qt::black);
        PaintWork replacedFull{},replacedPartial{};
        {QPainter p(&replaced);paintContents(p,QRegion(rect()),&replacedFull);}
        {QPainter p(&full);p.setClipRegion(dirty);paintContents(p,dirty,&replacedPartial);}
        const auto green=replaced.pixelColor(pixel);
        const bool exact=full==replaced&&green.green()>200&&green.red()<30;
        fprintf(stderr,"Changed image bounds parity=%d dirty=%dx%d / %dx%d, bg=%zu/%zu fg=%zu/%zu\n",int(exact),dirty.boundingRect().width(),dirty.boundingRect().height(),width(),height(),replacedPartial.bgCells,replacedFull.bgCells,replacedPartial.fgCells,replacedFull.fgCells);
        sendInput("\n",false);
        return exact&&replacedPartial.bgCells<replacedFull.bgCells&&replacedPartial.fgCells<replacedFull.fgCells;
    }
    bool verifySelectionPerformance() {
        if(!meta_.rows || !meta_.cols || cells_.empty())return false;
        const int steps=std::min<int>(60,meta_.rows-1);
        if(steps<4)return false;
        std::vector<qint64> full,partial;
        auto run=[&](bool fullPaint,std::vector<qint64> &times) {
            MytermSelection st{};st.active=1;setSelectionFixture(st);
            repaint();
            for(int row=1;row<=steps;++row) {
                QElapsedTimer timer;timer.start();
                const size_t next=size_t(row)*meta_.cols+meta_.cols/2;
                const std::pair<size_t,size_t> changed=std::minmax(size_t(selection_.end),next);
                st.end=uint32_t(next);setSelectionFixture(st);
                if(fullPaint)repaint();else repaint(rangeRows(changed));
                times.push_back(timer.nsecsElapsed());
            }
            clearSelection();repaint();
        };
        run(true,full);run(false,partial);
        const auto quantile=[](std::vector<qint64> v,double q) {std::sort(v.begin(),v.end());return v[size_t(q*(v.size()-1))]/1e6;};
        fprintf(stderr,"MyTerm selection raster benchmark moves=%d full_p50=%.3fms full_p95=%.3fms partial_p50=%.3fms partial_p95=%.3fms\n",steps,quantile(full,.5),quantile(full,.95),quantile(partial,.5),quantile(partial,.95));
        return true;
    }
    bool verifyFileDrop(){
        using terminal_file_drop::payload;
        const bool native=qEnvironmentVariable("MYTERM_NATIVE_FILE_DROP")=="1";
        // Native Qt Wayland offers keep the direct URI-list QByteArray.
        // Base QMimeData::setData normalizes URI-list into QUrl objects;
        // use a native-like raw format provider for malformed-wire tests.
        class RawUriMime final:public QMimeData{
            QByteArray wire_;
        public:
            explicit RawUriMime(QByteArray wire):wire_(std::move(wire)){}
            QStringList formats()const override{
                auto formats=QMimeData::formats();
                if(!formats.contains(QStringLiteral("text/uri-list")))formats.prepend(QStringLiteral("text/uri-list"));
                return formats;
            }
        protected:
            QVariant retrieveData(const QString &format,QMetaType type)const override{
                if(format==QStringLiteral("text/uri-list"))return wire_;
                return QMimeData::retrieveData(format,type);
            }
        };
        QMimeData paths;
        paths.setUrls({QUrl::fromLocalFile(QStringLiteral("/a b")),
                       QUrl::fromLocalFile(QStringLiteral("/x'"))});
        const auto actions=Qt::CopyAction|Qt::MoveAction;
        const QPoint point(10,10);
        const QByteArray expected="'/a b' '/x'\\'''";
        QDropEvent proposed(point,actions,&paths,Qt::LeftButton,Qt::ShiftModifier);
        if(payload(proposed,maxPasteBytes)!=expected||payload(proposed,expected.size()-1))return false;
        QMimeData controls;controls.setUrls({QUrl::fromLocalFile(QStringLiteral("/bad\nname"))});
        QMimeData remote;remote.setUrls({QUrl::fromLocalFile(QStringLiteral("/a")),
                                        QUrl(QStringLiteral("https://example.invalid"))});
        QDropEvent controlDrop(point,actions,&controls,Qt::LeftButton,Qt::NoModifier);
        QDropEvent remoteDrop(point,actions,&remote,Qt::LeftButton,Qt::NoModifier);
        if(payload(controlDrop,maxPasteBytes)||payload(remoteDrop,maxPasteBytes))return false;
        for(const auto raw:{"file://user:pass@localhost:123/path","file://@localhost/path",
                            "file://localhost:9/path","file://localhost:/path","file://remote/path",
                            "file:///%FF","file:///a?query","file:///a#fragment","file:///bad%GG"}){
            const auto wire=QByteArray(raw)+"\r\n";
            RawUriMime malformed(wire);
            malformed.setText("file:///valid");
            QDropEvent invalid(point,actions,&malformed,Qt::LeftButton,Qt::NoModifier);
            if(malformed.data("text/uri-list")!=wire||payload(invalid,maxPasteBytes))return false;
        }
        const QByteArray localhostWire="file://localhost/a%20b\r\n";
        RawUriMime localhost(localhostWire);
        QDropEvent localHostDrop(point,actions,&localhost,Qt::LeftButton,Qt::NoModifier);
        if(localhost.data("text/uri-list")!=localhostWire||payload(localHostDrop,maxPasteBytes)!=QByteArray("'/a b'"))return false;
        QMimeData unicode;unicode.setUrls({QUrl::fromLocalFile(QStringLiteral("/é $()"))});
        QDropEvent unicodeDrop(point,Qt::CopyAction,&unicode,Qt::LeftButton,Qt::NoModifier);
        if(payload(unicodeDrop,maxPasteBytes)!=QStringLiteral("'/é $()'").toUtf8())return false;
        if(!native){
            QDragEnterEvent moveOnly(point,Qt::MoveAction,&paths,Qt::LeftButton,Qt::ShiftModifier);
            QApplication::sendEvent(this,&moveOnly);
            if(moveOnly.isAccepted())return false;
            QDragEnterEvent bad(point,actions,&controls,Qt::LeftButton,Qt::ShiftModifier);
            QApplication::sendEvent(this,&bad);
            if(bad.isAccepted())return false;
        }
        // A disposable private shell reads raw PTY bytes, not a command
        // execution. The timed extra-byte control also detects any Enter.
        const QByteArray wire="\x1b[200~"+expected+"\x1b[201~";
        const auto count=QByteArray::number(wire.size());
        const auto command=QByteArray("stty -echo -icanon min 1 time 0; printf '\\033[?2004h%s%s\\n' DROP_ READY; h=$(dd bs=1 count=")+count+
          " status=none | od -An -v -tx1 | tr -d ' \\n'); stty min 0 time 1; x=$(dd bs=1 count=1 status=none | od -An -v -tx1 | tr -d ' \\n'); stty sane; printf '\\033[?2004l\\n%s%s:%s:%s:END\\n' DROP_ RESULT \"$h\" \"$x\"\n";
        if(!sendInput(command))return false;
        auto wait=[&](const QString &marker,int limit=2500){
            QElapsedTimer timer;timer.start();
            while(timer.elapsed()<limit){
                QApplication::processEvents();refresh();
                if(visibleText(true).contains(marker))return true;
                QThread::msleep(5);
            }
            return false;
        };
        if(!wait(QStringLiteral("DROP_READY")))return false;
        FileDropProbe receipt;
        QScopedValueRollback<FileDropProbe*> observed(fileDropProbe_,native?&receipt:nullptr);
        if(native){
            // A different private Wayland client now offers the exact
            // URI-list and initiates a real seat drag into this pane.
            // Do not inject any QDrag/DropEvent on this test branch.
            fprintf(stderr,"MYTERM_NATIVE_FILE_DROP_READY\n");
            fflush(stderr);
        }else{
            QDragEnterEvent enter(point,actions,&paths,Qt::LeftButton,Qt::ShiftModifier);
            QApplication::sendEvent(this,&enter);
            if(!enter.isAccepted()||enter.dropAction()!=Qt::CopyAction)return false;
            QDragMoveEvent move(point,actions,&paths,Qt::LeftButton,Qt::ShiftModifier);
            QApplication::sendEvent(this,&move);
            if(!move.isAccepted()||move.dropAction()!=Qt::CopyAction)return false;
            QApplication::sendEvent(this,&proposed);
            if(!proposed.isAccepted()||proposed.dropAction()!=Qt::CopyAction)return false;
        }
        // The hex receipt can span several grid rows. Keep hard line breaks
        // and wait for a suffix after the extra-byte field, even when empty.
        const QString expectedLine=QStringLiteral("DROP_RESULT:")+QString::fromLatin1(wire.toHex())+QStringLiteral("::END");
        if(!wait(expectedLine,native?15000:2500))return false;
        if(native&&(receipt.attempts!=1||receipt.copy!=1))return false;
        const auto result=visibleText(true).split('\n').filter(QStringLiteral("DROP_RESULT:"));
        if(result.size()!=1||result.front().trimmed()!=expectedLine)return false;
        if(!native && qEnvironmentVariable("MYTERM_CHECK_DROP_SELECTION")=="1"){
            // Independently read the actual selection across the same soft wrap.
            const auto rows=visibleText().split('\n');
            int row=0;
            while(row<rows.size()&&!rows[row].startsWith("DROP_RESULT:"))++row;
            if(row>=int(meta_.rows))return false;
            const size_t first=size_t(row)*meta_.cols,last=first+size_t(expectedLine.size())-1;
            if(last>=cells_.size())return false;
            const auto pointFor=[this](size_t i){
                return QPointF(margin+(i%meta_.cols)*cellWidth_+cellWidth_/2,
                               margin+(i/meta_.cols)*cellHeight_+cellHeight_/2);
            };
            const auto a=pointFor(first),b=pointFor(last);
            QMouseEvent press(QEvent::MouseButtonPress,a,mapToGlobal(a.toPoint()),Qt::LeftButton,Qt::LeftButton,Qt::NoModifier);
            QMouseEvent move(QEvent::MouseMove,b,mapToGlobal(b.toPoint()),Qt::NoButton,Qt::LeftButton,Qt::NoModifier);
            QMouseEvent release(QEvent::MouseButtonRelease,b,mapToGlobal(b.toPoint()),Qt::LeftButton,Qt::NoButton,Qt::NoModifier);
            QApplication::sendEvent(this,&press);
            QApplication::sendEvent(this,&move);
            QApplication::sendEvent(this,&release);
            MytermOwnedBytes bytes{};
            const auto rc=myterm_pane_copy(session_.get(),&bytes);
            const bool exact=rc==1&&QByteArray::fromRawData(reinterpret_cast<const char*>(bytes.ptr),qsizetype(bytes.len))==expectedLine.toLatin1();
            myterm_ui_bytes_free(bytes);
            fprintf(stderr,"drop grid=%ux%u rows=%zu selection_exact=%d receipt=%s\\n",
                    meta_.cols,meta_.rows,last/meta_.cols-first/meta_.cols+1,int(exact),qPrintable(expectedLine));
            if(!exact)return false;
        }
        fprintf(stderr,native?"MYTERM_NATIVE_FILE_PATH_DROP_PTY_PASS\n":"MYTERM_FILE_PATH_DROP_PTY_PASS\n");
        return true;
    }

    bool pasteForCodex() {
        if (retired_ || !session_ || !myterm_foreground_codex(session_.get())) return false;
        const auto *mime = QApplication::clipboard()->mimeData();
        if (!mime) return true;
        for (const auto &format : {QStringLiteral("image/png"), QStringLiteral("image/jpeg"), QStringLiteral("image/webp")}) {
            if (!mime->hasFormat(format)) continue;
            const QByteArray data = mime->data(format);
            if (data.isEmpty()) continue;
            using codex_attachments::Result;
            const auto result=attachmentStore_.append(data,format.section('/',1),
                [this](const QByteArray &path){return sendInput(path);});
            QString error;
            switch(result){
            case Result::TooLarge:
                error=QStringLiteral("Image attachment exceeds the 32 MiB limit");break;
            case Result::PaneLimit:
                error=QStringLiteral("Image would exceed this pane's 64 MiB or 32-file limit. Existing draft paths are kept.");break;
            case Result::ProcessLimit:
                error=QStringLiteral("Image would exceed MyTerm's 256 MiB or 128-file limit. Close an unused pane to release its attachments.");break;
            case Result::IoError:
                error=QStringLiteral("Unable to save image attachment");break;
            default:break;
            }
            if(!retired_&&!error.isEmpty()){
                QApplication::beep();QToolTip::showText(mapToGlobal(QPoint(margin,margin)),error,this);
            }
            return true;
        }
        paste(); return true;
    }

    bool sendInput(const QByteArray &bytes, bool returnToBottom = true) {
        if (!ready() || exited() || bytes.isEmpty()) return false;
        int rc=myterm_pane_input(paneUi_.get(),session_.get(),reinterpret_cast<const uint8_t*>(bytes.constData()),size_t(bytes.size()),returnToBottom,meta_.display_offset);
        if(!rc){QApplication::beep();return false;}
        if(rc==2)refresh();
        return true;
    }

    QString visibleText(bool joinSoftWraps=false) const {
        QString result;
        if (!meta_.cols || !meta_.rows || cells_.size() != static_cast<size_t>(meta_.cols) * meta_.rows)
            return result;
        for (uint32_t row = 0; row < meta_.rows; ++row) {
            for (uint32_t col = 0; col < meta_.cols; ++col) {
                auto &cell = cells_[static_cast<size_t>(row) * meta_.cols + col];
                if (cell.flags & MYTERM_SPACER) continue;
                appendCell(result, cell,graphemes_.store,size_t(row)*meta_.cols+col);
            }
            if(joinSoftWraps && (cells_[(size_t(row)+1)*meta_.cols-1].flags & MYTERM_WRAPPED_ROW))continue;
            result.append(QLatin1Char('\n'));
        }
        return result;
    }

    bool visibleColoredMarker(QStringView marker) const {
        if (!meta_.cols || marker.isEmpty()) return false;
        const size_t len = static_cast<size_t>(marker.size());
        if (len > meta_.cols) return false;
        for (uint32_t row = 0; row < meta_.rows; ++row) {
            for (uint32_t col = 0; col + len <= meta_.cols; ++col) {
                size_t start = static_cast<size_t>(row) * meta_.cols + col;
                if (start + len > cells_.size()) return false;
                bool match = true;
                for (size_t i = 0; i < len; ++i) {
                    const auto &cell = cells_[start + i];
                    const uint32_t c = cell.fg;
                    if (cell.ch != marker[static_cast<qsizetype>(i)].unicode()
                        || ((c >> 16) & 0xff) <= ((c >> 8) & 0xff) + 24
                        || ((c >> 16) & 0xff) <= (c & 0xff) + 24) {
                        match = false; break;
                    }
                }
                if (match) return true;
            }
        }
        return false;
    }

    // Only called by --self-test. No ordinary frame is read back or captured.
    bool visibleGraphicsMarker() {
        const QImage image = grab().toImage().convertToFormat(QImage::Format_RGBA8888);
        // The bottom right is an unused grid cell in this fixture, not chrome.
        if (image.isNull() || image.pixelColor(image.width()-1,image.height()-1) != QColor(Qt::black)) return false;
        bool raw=false, png=false;
        for (int y = 0; y < image.height(); ++y) {
            const uchar *row = image.constScanLine(y);
            for (int x = 0; x < image.width(); ++x) {
                const uchar *px = row + x * 4;
                if (px[0] == 17 && px[1] == 231 && px[2] == 73 && px[3] == 255) raw=true;
                if (px[0] == 111 && px[1] == 39 && px[2] == 219 && px[3] == 255) png=true;
                if(raw&&png)return true;
            }
        }
        return false;
    }

    void copy() {
        if(retired_)return;
        syncPending();
        MytermOwnedBytes bytes{};
        const auto status=myterm_pane_copy(session_.get(),&bytes);
        if(status==1&&bytes.len)setClipboardText(QClipboard::Clipboard,QString::fromUtf8(reinterpret_cast<const char*>(bytes.ptr),qsizetype(bytes.len)),myterm_clipboard_serial());
        else if(status>=2){
            const QString error=status==2?QStringLiteral("Selected history is no longer retained"):status==3?QStringLiteral("Selection exceeds the 16 MiB clipboard limit"):QStringLiteral("Unable to copy selection");
            QApplication::beep();QToolTip::showText(mapToGlobal(QPoint(margin,margin)),error,this);
        }
        myterm_ui_bytes_free(bytes);
    }
    void paste(QClipboard::Mode source = QClipboard::Clipboard) {
        if(retired_)return;
        syncPending();
        const auto text=QApplication::clipboard()->text(source);
        if(text.size()>maxPasteBytes){QApplication::beep();return;}
        const auto utf8=text.toUtf8();
        if(utf8.isEmpty())return;
        if(!submitPaste(utf8))QApplication::beep();
    }
    bool submitPaste(const QByteArray &utf8){
        if(retired_||utf8.isEmpty())return false;
        const int rc=myterm_pane_paste(paneUi_.get(),session_.get(),reinterpret_cast<const uint8_t*>(utf8.constData()),size_t(utf8.size()));
        if(rc==2)refresh();
        return rc!=0;
    }

    void changeFont(int steps) { if(fontCallback_)fontCallback_(steps);else setFontPoints(fontSize_ + steps); }
    void setFontPoints(int requested) {
        if(retired_)return;
        const int points = std::clamp(requested, 7, 30);
        if (points == fontSize_) return;
        fontSize_ = points;
        if (!isVisible()) return;
        updateMetrics();
        updateGeometry();
        resizeModel();
        schedulePaint();
    }

protected:
    void dragEnterEvent(QDragEnterEvent *event) override {
        terminal_file_drop::finish(*event,ready()&&!exited()&&
            terminal_file_drop::payload(*event,maxPasteBytes).has_value());
    }
    void dragMoveEvent(QDragMoveEvent *event) override {
        // Enter has validated the URI list; do not quote it again on
        // every pointer motion. Drop revalidates the current exact list.
        terminal_file_drop::finish(*event,ready()&&!exited()&&
            event->mimeData()&&event->mimeData()->hasFormat(QStringLiteral("text/uri-list"))&&
            event->possibleActions().testFlag(Qt::CopyAction));
    }
    void dropEvent(QDropEvent *event) override {
        if(fileDropProbe_)++fileDropProbe_->attempts;
        if(!ready()||exited()){event->ignore();return;}
        const auto data=terminal_file_drop::payload(*event,maxPasteBytes);
        if(!data){event->ignore();return;}
        syncPending();
        // Bound to this pane's actual session, not the focused/global pane.
        // The native paste ABI decides live bracketed-paste framing and
        // atomically admits the input. Never append an Enter.
        const bool accepted=ready()&&!exited()&&submitPaste(*data);
        terminal_file_drop::finish(*event,accepted);
        if(fileDropProbe_&&event->isAccepted()&&event->dropAction()==Qt::CopyAction)++fileDropProbe_->copy;
        if(!accepted)QApplication::beep();
    }
    void paintEvent(QPaintEvent *event) override {
        if(retired_||visualSuspended_)return;
        // An unrelated expose/cursor/selection damage can reach paint even
        // after frame dispatch deferred a contended snapshot. Do not turn
        // that BUSY receipt back into a blocking input synchronization:
        // paint the previous complete viewport until the unlock edge.
        if (!fontSet_) updateMetrics();
        if(snapshotDirty_)refresh(true,true);
        QPainter painter(this);
        paintContents(painter,event->region());
        if(scrollThumbVisible_&&meta_.history_size){
            auto accent=chromeForegroundOnTerminal(QPalette::Highlight);
            accent.setAlpha(210);painter.fillRect(scrollThumbRect(),accent);
        }
    }

    QColor chromeForegroundOnTerminal(QPalette::ColorRole role)const{
        // Chrome uses live system roles, not the ANSI palette. A light
        // system theme's normal text can be dark over the deliberately
        // black terminal; choose the most contrasting available role.
        auto color=palette().color(role);
        const auto luminance=[](const QColor &c){
            return (54*c.red()+183*c.green()+19*c.blue())/256;
        };
        const auto backgroundLuminance=luminance(defaultBg_);
        if(std::abs(luminance(color)-backgroundLuminance)<80){
            for(auto alternative:{QPalette::HighlightedText,QPalette::ToolTipText,QPalette::WindowText,QPalette::Highlight}){
                const auto candidate=palette().color(alternative);
                if(std::abs(luminance(candidate)-backgroundLuminance)>
                   std::abs(luminance(color)-backgroundLuminance))color=candidate;
            }
        }
        return color;
    }

    // QPainter already has the system damage clip. Limit model traversal and
    // image conversion too, while retaining complete shaped ASCII runs.
    void paintContents(QPainter &painter,const QRegion &damage,PaintWork *work=nullptr) {
        if(damage.isEmpty())return;
        const QRect dirty=damage.boundingRect();
        painter.fillRect(dirty, defaultBg_);
        if (!error_.isEmpty()) {
            painter.setFont(fontSet_->normal);
            painter.setPen(chromeForegroundOnTerminal(QPalette::Text));
            painter.drawText(rect().adjusted(margin, margin, -margin, -margin),
                             Qt::AlignLeft | Qt::TextWordWrap, error_);
            return;
        }
        if (!meta_.cols || cells_.size() != static_cast<size_t>(meta_.cols) * meta_.rows)
            return;

        const int firstRow = std::clamp((dirty.top() - margin) / cellHeight_, 0, static_cast<int>(meta_.rows) - 1);
        const int lastRow = std::clamp((dirty.bottom() - margin) / cellHeight_, 0, static_cast<int>(meta_.rows) - 1);
        const auto columnsInRow=[&](int y)->std::pair<uint32_t,uint32_t> {
            const int gridWidth=int(meta_.cols)*cellWidth_;
            int left=margin+gridWidth,right=margin;
            const auto add=[&](const QRect &r) {
                if(r.top()<y+cellHeight_&&r.bottom()>=y) {
                    left=std::min(left,r.left());right=std::max(right,r.right()+1);
                }
            };
            if(damage.rectCount()==1)add(dirty);
            else for(const QRect &r:damage)add(r);
            left=std::clamp(left-margin,0,gridWidth);
            right=std::clamp(right-margin,0,gridWidth);
            if(left>=right)return {0,0};
            return {uint32_t(left/cellWidth_),uint32_t((right+cellWidth_-1)/cellWidth_)};
        };
        if(!drawImages(painter, 0, damage,work))return;
        for (int row = firstRow; row <= lastRow; ++row) {
            const int y = margin + row * cellHeight_;
            const size_t rowStart = static_cast<size_t>(row) * meta_.cols;
            const auto paintBg = [&](uint32_t col) {
                size_t index = rowStart + col;
                return selected(index) || !(cells_[index].flags & MYTERM_DEFAULT_BG);
            };
            const auto [lo,hi]=columnsInRow(y);
            if(work)work->bgCells+=hi-lo;
            for (uint32_t col = lo; col < hi;) {
                if (!paintBg(col)) {
                    do { ++col; } while (col < hi && !paintBg(col));
                    continue;
                }
                const uint32_t start = col;
                const QColor color = effectiveBg(rowStart + col);
                do { ++col; } while (col < hi && paintBg(col) && effectiveBg(rowStart + col) == color);
                painter.fillRect(QRect(margin + static_cast<int>(start) * cellWidth_, y,
                                      static_cast<int>(col - start) * cellWidth_, cellHeight_), color);
            }
        }
        if(!drawImages(painter, 1, damage,work))return;
        const CellGrid glyphGrid(painter);
        for (int row = firstRow; row <= lastRow; ++row) {
            const int y = margin + row * cellHeight_;
            const size_t rowStart = static_cast<size_t>(row) * meta_.cols;
            // Text uses arbitrary fallback fonts for codepoints outside ASCII.
            // They are constrained to exact cell coordinates to maintain a grid.
            // Common ASCII text is drawn as a reusable contiguous run.
            const auto [lo,hi]=columnsInRow(y);
            if(lo==hi)continue;
            const uint32_t bleed=fontSet_->horizontalBleed;
            uint32_t first=lo>bleed?lo-bleed:0;
            const uint32_t last=std::min(meta_.cols,hi+bleed);
            constexpr uint32_t runStyle=MYTERM_BOLD|MYTERM_ITALIC|MYTERM_UNDERLINE|MYTERM_STRIKE;
            // Never restart shaping in the middle of a ligature or shift the
            // origin of a run laid out at fractional font advances. Expand
            // only the first intersecting run back to its original start.
            if(first && asciiCell(cells_[rowStart+first])) {
                const uint32_t style=cells_[rowStart+first].flags&runStyle;
                const QColor color=effectiveFg(rowStart+first);
                uint32_t start=first;
                while(start) {
                    const size_t index=rowStart+start-1;
                    const auto &cell=cells_[index];
                    if(!asciiCell(cell)||(cell.flags&runStyle)!=style||effectiveFg(index)!=color)break;
                    --start;
                }
                // The original outer loop skips leading spaces, while an
                // existing ASCII group can include trailing/internal spaces.
                while(start<first&&cells_[rowStart+start].ch==' ')++start;
                first=start;
            }
            for (uint32_t col = first; col < last;) {
                const size_t index = rowStart + col;
                const MytermCell &cell = cells_[index];
                if (cell.flags & MYTERM_SPACER || cell.ch == 0 || (cell.ch == ' '&&!cell.combining[0])) {
                    if ((cell.flags & (MYTERM_UNDERLINE | MYTERM_STRIKE)) && !(cell.flags & MYTERM_SPACER))
                        drawDecorations(painter, cell.flags, effectiveFg(index),
                                        margin + static_cast<int>(col) * cellWidth_, y, cellWidth_);
                    if(work)++work->fgCells;
                    ++col;
                    continue;
                }
                const QColor color = effectiveFg(index);
                const uint32_t style = cell.flags & (MYTERM_BOLD | MYTERM_ITALIC | MYTERM_UNDERLINE | MYTERM_STRIKE);
                const int x = margin + static_cast<int>(col) * cellWidth_;
                const int span=(cell.flags&MYTERM_WIDE)&&col+1<meta_.cols?2:1;
                if(drawCellGlyph(painter,glyphGrid,cell,x,y,span*cellWidth_,cellHeight_,color)) {
                    drawDecorations(painter,style,color,x,y,span*cellWidth_);
                    if(work)++work->fgCells;
                    ++col;
                    continue;
                }
                painter.setPen(color);
                painter.setFont(fontSet_->styles[(style & MYTERM_BOLD ? 1 : 0) | (style & MYTERM_ITALIC ? 2 : 0)]);
                if (asciiCell(cell)) {
                    const uint32_t start = col;
                    run_.clear();
                    do {
                        run_.append(QChar(static_cast<ushort>(cells_[rowStart + col].ch)));
                        ++col;
                    } while (col < meta_.cols && asciiCell(cells_[rowStart + col])
                             && (cells_[rowStart + col].flags & (MYTERM_BOLD | MYTERM_ITALIC | MYTERM_UNDERLINE | MYTERM_STRIKE)) == style
                             && effectiveFg(rowStart + col) == color);
                    if(work)work->fgCells+=col-start;
                    painter.drawText(QPointF(x, y + baseline_), run_);
                    drawDecorations(painter, style, color, x, y,
                                    static_cast<int>(col - start) * cellWidth_);
                } else {
                    glyph_.clear();
                    appendCell(glyph_, cell,graphemes_.store,index);
                    painter.save();
                    painter.setClipRect(QRect(x, y, span * cellWidth_, cellHeight_), Qt::IntersectClip);
                    painter.drawText(QPointF(x, y + baseline_), glyph_);
                    painter.restore();
                    drawDecorations(painter, style, color, x, y, span * cellWidth_);
                    if(work)++work->fgCells;
                    ++col;
                }
            }
        }
        if(!drawImages(painter, 2, damage,work))return;
        drawCursor(painter,glyphGrid);
        const QRect footer=exitFooterRect();
        if (!footer.isEmpty() && damage.intersects(footer)) {
            painter.setFont(fontSet_->normal);
            painter.setPen(chromeForegroundOnTerminal(QPalette::Text));
            const QString status = meta_.exit_code == UINT32_MAX
                ? QStringLiteral("Shell exited — Enter / Esc / Ctrl+D to close")
                : QStringLiteral("Shell exited (%1) — Enter / Esc / Ctrl+D to close").arg(meta_.exit_code);
            const QRect text=footer.adjusted(3,0,-3,0);
            painter.fillRect(footer,defaultBg_);
            if(text.width()>0)painter.drawText(text,Qt::AlignLeft|Qt::AlignVCenter,
                QFontMetrics(fontSet_->normal,this).elidedText(status,Qt::ElideRight,text.width()));
        }
    }

    bool event(QEvent *event) override {
        if(retired_){
            // ShortcutOverride must be accepted as well as the key itself:
            // otherwise Qt can dispatch the old key to the window's now
            // active replacement pane through a shared QAction.
            switch(event->type()){
            case QEvent::ShortcutOverride:case QEvent::Shortcut:
            case QEvent::KeyPress:case QEvent::KeyRelease:
            case QEvent::MouseButtonPress:case QEvent::MouseButtonRelease:
            case QEvent::MouseButtonDblClick:case QEvent::MouseMove:
            case QEvent::Wheel:case QEvent::ContextMenu:case QEvent::InputMethod:
            case QEvent::UngrabMouse:
                event->accept();return true;
            default:break;
            }
        }
        if(event->type()==QEvent::UngrabMouse){if(scrollDragging_)hideScrollThumb();finishMouseGesture();}
        if(event->type()==QEvent::ContextMenu) {
            auto *menu=static_cast<QContextMenuEvent*>(event);
            syncPending();
            if(menu->reason()==QContextMenuEvent::Mouse) {
                const bool owned=myterm_pane_context_owned(paneUi_.get(),meta_.mode,meta_.exited,modBits(menu->modifiers()));
                if(owned){event->accept();return true;}
            }
        }
#if QT_VERSION >= QT_VERSION_CHECK(6, 6, 0)
        if (event->type() == QEvent::DevicePixelRatioChange && isVisible()&&!visualSuspended_) {
            QTimer::singleShot(0, this, [this] {
                if (!retired_&&isVisible()&&!visualSuspended_) { updateMetrics(); resizeModel(); refresh(); }
            });
        }
#endif
        return QWidget::event(event);
    }

    void resizeEvent(QResizeEvent *event) override {
        QWidget::resizeEvent(event);
        if (isVisible()&&!visualSuspended_) resizeModel();
    }

    void hideEvent(QHideEvent *event) override {
        finishMouseGesture();
        hideScrollThumb();QWidget::hideEvent(event);
        if(session_)myterm_set_render_interest(session_.get(),!retired_&&!visualSuspended_&&livePreview_);
        // Hidden tabs retain only the Rust model, not a duplicate visual grid.
        std::vector<MytermCell>().swap(cells_);
        graphemes_.reset();
        meta_ = {};exitFooterRetry_.clear();
        if(!retired_&&!visualSuspended_)clearSelection();
        fontSet_.reset();
        pruneFontSets();
        if (!retired_&&session_) requestRenderRelease();
    }

    void showEvent(QShowEvent *event) override {
        QWidget::showEvent(event);
        if(retired_||visualSuspended_)return;
        if(session_)myterm_set_render_interest(session_.get(),true);
        updateMetrics();
        resizeModel();
        refresh();
    }

    void focusInEvent(QFocusEvent *event) override {
        if(retired_){QWidget::focusInEvent(event);return;}
        syncPending();
        QWidget::focusInEvent(event);
        if(focusCallback_)focusCallback_();
        myterm_pane_focus_report(session_.get(),1);
        schedulePaint();
    }

    void focusOutEvent(QFocusEvent *event) override {
        if(retired_){QWidget::focusOutEvent(event);return;}
        syncPending();
        if(scrollDragging_)hideScrollThumb();finishMouseGesture();
        myterm_pane_release_keys(paneUi_.get(),session_.get());
        myterm_pane_focus_report(session_.get(),0);
        QWidget::focusOutEvent(event);
        schedulePaint();
    }

    bool focusNextPrevChild(bool) override { return false; }

    void keyPressEvent(QKeyEvent *event) override {
        syncPending();const auto mods=event->modifiers();updatePointer(mods);
        const auto bits=modBits(mods);
        const bool keypad=mods.testFlag(Qt::KeypadModifier), backtab=event->key()==Qt::Key_Backtab;
        const auto text=event->text();
        const auto k=termKey(*event,text,myterm_pane_right_mods(paneUi_.get()),false,meta_.exited);
        const uint32_t key=k.logical,scalar=event->key()>=0&&event->key()<=0x10ffff?uint32_t(event->key()):0;
        const auto policy=k.policy;
        switch(policy){
        case MYTERM_PANE_CLOSE_EXIT: if(!event->isAutoRepeat()&&exited()&&exitCallback_)exitCallback_();event->accept();return;
        case MYTERM_PANE_GROUP_NEXT:case MYTERM_PANE_GROUP_PREV:if(groupCallback_){if(!event->isAutoRepeat())groupCallback_(policy==MYTERM_PANE_GROUP_PREV?-1:1);event->accept();return;}break;
        case MYTERM_PANE_OVERVIEW:if(zoomCallback_){if(!event->isAutoRepeat())zoomCallback_();event->accept();return;}break;
        case MYTERM_PANE_CODEX_PASTE:if(pasteForCodex()){event->accept();return;}break;
        case MYTERM_PANE_COPY:copy();event->accept();return;
        case MYTERM_PANE_PASTE:paste();event->accept();return;
        case MYTERM_PANE_PRIMARY:paste(QApplication::clipboard()->supportsSelection()?QClipboard::Selection:QClipboard::Clipboard);event->accept();return;
        case MYTERM_PANE_PAGE_UP:case MYTERM_PANE_PAGE_DOWN:if(session_){const auto before=meta_.display_offset;const int delta=std::max(1,int(meta_.rows)-1);myterm_scroll(session_.get(),policy==MYTERM_PANE_PAGE_UP?delta:-delta);refresh();if(meta_.display_offset!=before)showScrollThumb();}event->accept();return;
        case MYTERM_PANE_FONT_UP:case MYTERM_PANE_FONT_DOWN:changeFont(policy==MYTERM_PANE_FONT_DOWN?-1:1);event->accept();return;
        case MYTERM_PANE_IGNORE_EXIT:event->accept();return;
        default:break;
        }
        if(exited()){event->accept();return;}
        if(!event->key()&&text.size()>1){if(sendInput(text.toUtf8()))clearSelectionDamage();event->accept();return;}
        const QByteArray original=k.text_kind==MYTERM_NATIVE_TEXT_ORIGINAL?text.toUtf8():QByteArray{};
        const auto *protocolText=k.text_kind==MYTERM_NATIVE_TEXT_SYNTHESIZED
            ?k.text_bytes:reinterpret_cast<const uint8_t*>(original.constData());
        const size_t protocolLen=k.text_kind==MYTERM_NATIVE_TEXT_SYNTHESIZED?k.text_len:size_t(original.size());
        if(session_&&(k.key||protocolLen)){
            int rc=myterm_pane_key_send(paneUi_.get(),session_.get(),event->isAutoRepeat()?2:1,k.key,k.mods,k.consumed,k.base,protocolText,protocolLen);
            if(rc>=0){if(rc>0){if(!myterm_pane_modifier_only(key))clearSelectionDamage();}else QApplication::beep();event->accept();return;}
            if(myterm_kitty_keyboard_flags(session_.get())){event->accept();return;}
        }
        const auto utf8=k.text_kind==MYTERM_NATIVE_TEXT_ORIGINAL?original:text.toUtf8();
        auto bytes=myterm_pane_legacy_key(key,scalar,bits,meta_.mode,backtab,keypad,reinterpret_cast<const uint8_t*>(utf8.constData()),size_t(utf8.size()));
        if(bytes.len){if(sendInput(QByteArray::fromRawData(reinterpret_cast<const char*>(bytes.ptr),qsizetype(bytes.len))))clearSelectionDamage();event->accept();}
        else QWidget::keyPressEvent(event);
        myterm_ui_bytes_free(bytes);
    }
    void keyReleaseEvent(QKeyEvent *event) override {
        auto mods=event->modifiers();
        if(event->key()==Qt::Key_Control)mods.setFlag(Qt::ControlModifier,false);
        if(event->key()==Qt::Key_Shift)mods.setFlag(Qt::ShiftModifier,false);
        updatePointer(mods);
        if(event->isAutoRepeat()){event->accept();return;}
        const auto k=termKey(*event,{},myterm_pane_right_mods(paneUi_.get()),true);
        if(myterm_pane_key_release(paneUi_.get(),session_.get(),k.key,k.mods)){event->accept();return;}
        QWidget::keyReleaseEvent(event);
    }
    void inputMethodEvent(QInputMethodEvent *event) override {
        if (!exited() && !event->commitString().isEmpty() && sendInput(event->commitString().toUtf8())) clearSelectionDamage();
        event->accept();
    }

    QVariant inputMethodQuery(Qt::InputMethodQuery query) const override {
        if (query == Qt::ImCursorRectangle)
            return QRect(margin + static_cast<int>(meta_.cursor_col) * cellWidth_,
                         margin + static_cast<int>(meta_.cursor_row) * cellHeight_, cellWidth_, cellHeight_);
        if (query == Qt::ImEnabled) return true;
        return QWidget::inputMethodQuery(query);
    }

    bool beginThumbDrag(QMouseEvent *e){
        if(scrollThumbVisible_)syncPending();
        if(!scrollThumbVisible_||e->button()!=Qt::LeftButton||e->position().x()<width()-7||e->position().y()>=scrollTrackHeight()||!meta_.history_size||
           !myterm_pane_scroll_thumb_allowed(paneUi_.get(),meta_.mode,meta_.exited,modBits(e->modifiers())))return false;
        auto thumb=scrollThumbRect();
        const int travel=scrollTrackHeight()-thumb.height();
        // A full-track thumb in an extremely short pane has no drag range.
        // Do not swallow ordinary terminal clicks or invent a one-pixel range.
        if(travel<=0)return false;
        const QPoint point=e->position().toPoint();
        scrollDragging_=true;scrollThumbTimer_.stop();
        if(!thumb.contains(point)){
            // Clicking the track intentionally jumps; pressing the thumb
            // itself must NOT round-trip its quantized top to a new line.
            const int top=std::clamp(point.y()-thumb.height()/2,0,travel);
            myterm_scroll_fraction(session_.get(),uint32_t(top),uint32_t(travel));
            refresh();
            if(!scrollDragging_||!meta_.history_size||scrollTrackHeight()<=scrollThumbRect().height()){
                hideScrollThumb();e->accept();return true;
            }
            thumb=scrollThumbRect();showScrollThumb();
        }
        dragOffset_=std::clamp(point.y()-thumb.top(),0,std::max(0,thumb.height()-1));
        dragStartY_=dragLastY_=point.y();
        dragStartHistory_=meta_.history_size;
        dragStartPosition_=dragStartHistory_-std::min(dragStartHistory_,meta_.display_offset);
        e->accept();return true;
    }
    void mousePressEvent(QMouseEvent *e) override {
        if(beginThumbDrag(e))return;
        if(mouseEventPlan(1,e))e->accept();else QWidget::mousePressEvent(e);
    }
    void mouseDoubleClickEvent(QMouseEvent *e) override {if(beginThumbDrag(e))return;if(mouseEventPlan(2,e))e->accept();else QWidget::mouseDoubleClickEvent(e);}
    void mouseMoveEvent(QMouseEvent *e) override {
        if(scrollDragging_){
            if(e->buttons().testFlag(Qt::LeftButton)){dragScroll(e->position().toPoint().y());e->accept();return;}
            hideScrollThumb();
        }
        if(mouseEventPlan(3,e))e->accept();else QWidget::mouseMoveEvent(e);
    }
    void mouseReleaseEvent(QMouseEvent *e) override {if(scrollDragging_&&e->button()==Qt::LeftButton){scrollDragging_=false;showScrollThumb();e->accept();return;}if(mouseEventPlan(4,e))e->accept();else QWidget::mouseReleaseEvent(e);}
    void timerEvent(QTimerEvent *e)override{
        if(e->timerId()==scrollThumbTimer_.timerId()){hideScrollThumb();return;}
        if(e->timerId()==selectionScrollTimer_.timerId()){
            if(!retired_&&isVisible())runMousePlan(mouseEventBase(7,{},QApplication::keyboardModifiers()));
            else selectionScrollTimer_.stop();
            return;
        }
        QWidget::timerEvent(e);
    }
    void wheelEvent(QWheelEvent *e) override {
        syncPending();if(!ready())return;
        static_assert(sizeof(MytermPaneMouseEvent)==96&&offsetof(MytermPaneMouseEvent,x)==40,"mouse event ABI");
        auto m=mouseEventBase(5,e->position(),e->modifiers());
        m.angle_x=e->angleDelta().x();m.angle_y=e->angleDelta().y();m.pixel_x=e->pixelDelta().x();m.pixel_y=e->pixelDelta().y();
        // Native continuous Wayland axes carry SynthesizedBySystem;
        // physical detents carry NotSynthesized even with pixel deltas.
        if(e->source()==Qt::MouseEventSynthesizedBySystem||e->phase()!=Qt::NoScrollPhase)
            m.wheel_flags|=MYTERM_WHEEL_PIXEL_SOURCE;
        if(e->phase()==Qt::ScrollBegin)m.wheel_flags|=MYTERM_WHEEL_GESTURE_BEGIN;
        if(e->phase()==Qt::ScrollEnd)m.wheel_flags|=MYTERM_WHEEL_GESTURE_END;
        runMousePlan(m);e->accept();
    }

private:
    int exitFooterHeight(bool exiting=false)const{
        // Extremely short panes keep their sole text row, never cover it.
        return (exiting||meta_.exited)&&height()>=2*cellHeight_?cellHeight_:0;
    }
    QRect exitFooterRect()const{
        const int h=exitFooterHeight(),top=height()-h;
        if(!h||top<margin+int(meta_.rows)*cellHeight_)return {};
        return QRect(0,top,width(),h);
    }
    int scrollTrackHeight()const{return std::max(1,height()-exitFooterRect().height());}
    QRect scrollThumbRect()const{
        const int h=scrollTrackHeight();
        const uint64_t total=uint64_t(meta_.history_size)+meta_.rows;
        const int len=std::clamp<int>(int(uint64_t(h)*meta_.rows/std::max<uint64_t>(1,total)),std::min(12,h),h);
        const auto travel=h-len;
        const int y=int(uint64_t(travel)*(meta_.history_size-std::min(meta_.history_size,meta_.display_offset))/std::max(1u,meta_.history_size));
        return QRect(std::max(0,width()-3),y,3,len);
    }
    QRect scrollThumbStrip()const{return QRect(std::max(0,width()-3),0,3,scrollTrackHeight());}
    void showScrollThumb(){
        if(!meta_.history_size||width()<12||height()<12||!isVisible()||visualSuspended_||retired_)return;
        scrollThumbVisible_=true;if(!scrollDragging_)scrollThumbTimer_.start(850,this);
        schedulePaint(scrollThumbStrip());
    }
    void hideScrollThumb(){
        scrollThumbTimer_.stop();scrollDragging_=false;
        if(scrollThumbVisible_){scrollThumbVisible_=false;if(isVisible()&&!visualSuspended_&&!retired_)schedulePaint(scrollThumbStrip());}
    }
    void dragScroll(int y){
        if(!ready())return;
        const int travel=scrollTrackHeight()-scrollThumbRect().height();
        if(travel<=0||!dragStartHistory_){hideScrollThumb();return;}
        if(y==dragLastY_)return;
        dragLastY_=y;
        const int64_t top=int64_t(y)-dragOffset_;
        if(y!=dragStartY_&&top<=0)myterm_scroll_fraction(session_.get(),0,1);
        else if(y!=dragStartY_&&top>=travel)myterm_scroll_fraction(session_.get(),1,1);
        else{
            // Anchor in exact history rows, not the rounded visual thumb
            // position. Relative motion then returns precisely to the
            // initial fraction, even for 10K rows on a short track. The
            // existing Rust API maps that fraction to current retained
            // history under its terminal lock if output arrived meanwhile.
            const int64_t delta=(int64_t(y)-dragStartY_)*dragStartHistory_;
            const int64_t steps=(delta>=0?delta+travel/2:delta-travel/2)/travel;
            const auto target=uint32_t(std::clamp(int64_t(dragStartPosition_)+steps,int64_t(0),int64_t(dragStartHistory_)));
            myterm_scroll_fraction(session_.get(),target,dragStartHistory_);
        }
        refresh();showScrollThumb();
    }
    void updateMetrics() {
        fontSet_ = sharedFonts(fontSize_, this);
        pruneFontSets();
        cellWidth_ = fontSet_->cellWidth;
        cellHeight_ = fontSet_->cellHeight;
        baseline_ = fontSet_->baseline;
    }

    struct ImageContext {
        QPainter &painter;
        QRectF grid;
        int cellWidth, cellHeight;
        qreal logicalPerPixelX, logicalPerPixelY;
        const QRegion *damage=nullptr;
        PaintWork *work=nullptr;
    };
    static void visitImage(void *opaque, const MytermImage *image) noexcept {
        if (!opaque || !image || !image->pixels || !image->width || !image->height
                || !image->src_w || !image->src_h || !image->dest_w || !image->dest_h
                || image->src_x > image->width || image->src_w > image->width - image->src_x
                || image->src_y > image->height || image->src_h > image->height - image->src_y
                || image->width > static_cast<uint32_t>(std::numeric_limits<int>::max())
                || image->height > static_cast<uint32_t>(std::numeric_limits<int>::max())) return;
        auto &ctx = *static_cast<ImageContext *>(opaque);
        size_t bpp = 0;
        QImage::Format format = QImage::Format_Invalid;
        switch (image->format) {
            case 0: bpp = 3; format = QImage::Format_RGB888; break;
            case 1: bpp = 4; format = QImage::Format_RGBA8888; break;
            case 4: bpp = 1; format = QImage::Format_Grayscale8; break;
            case 3: bpp = 2; break;
            default: return;
        }
        if (image->width > std::numeric_limits<size_t>::max() / bpp) return;
        const size_t stride = static_cast<size_t>(image->width) * bpp;
        if (!stride || stride > static_cast<size_t>(std::numeric_limits<qsizetype>::max())
                || image->height > image->len / stride) return;
        const QRectF dest(margin + static_cast<qreal>(image->col) * ctx.cellWidth + image->offset_x * ctx.logicalPerPixelX,
                          margin + static_cast<qreal>(image->row) * ctx.cellHeight + image->offset_y * ctx.logicalPerPixelY,
                          image->dest_w * ctx.logicalPerPixelX, image->dest_h * ctx.logicalPerPixelY);
        const QRectF gridVisible=dest.intersected(ctx.grid);
        if(gridVisible.isEmpty())return;
        // Keep the original image origin and scaling. A logical-pixel fringe
        // is conservative at fractional DPR and nearest-sample boundaries.
        QRectF visible=gridVisible;
        if(ctx.damage) {
            if(!ctx.damage->intersects(gridVisible.adjusted(-1,-1,1,1).toAlignedRect()))return;
            visible=visible.intersected(QRectF(ctx.damage->boundingRect()).adjusted(-1,-1,1,1));
            if(visible.isEmpty())return;
        }
        const QRectF source(image->src_x, image->src_y, image->src_w, image->src_h);
        if (format != QImage::Format_Invalid) {
            const QImage view(image->pixels, static_cast<int>(image->width),
                static_cast<int>(image->height), static_cast<qsizetype>(stride), format);
            if (!view.isNull()) ctx.painter.drawImage(dest, view, source);
            return;
        }
        // Gray+alpha conversion uses a bounded row chunk only.
        constexpr uint32_t chunkPixels = 4096;
        alignas(4) uchar rgba[chunkPixels * 4];
        const qreal sx = dest.width() / image->src_w, sy = dest.height() / image->src_h;
        const uint32_t firstRow = static_cast<uint32_t>(std::clamp(std::floor((visible.top() - dest.top()) / sy), 0.0, static_cast<double>(image->src_h)));
        const uint32_t lastRow = static_cast<uint32_t>(std::clamp(std::ceil((visible.bottom() - dest.top()) / sy), 0.0, static_cast<double>(image->src_h)));
        const uint32_t gridFirstCol=static_cast<uint32_t>(std::clamp(std::floor((gridVisible.left()-dest.left())/sx),0.0,double(image->src_w)));
        const uint32_t gridLastCol=static_cast<uint32_t>(std::clamp(std::ceil((gridVisible.right()-dest.left())/sx),0.0,double(image->src_w)));
        const uint32_t visibleFirstCol=static_cast<uint32_t>(std::clamp(std::floor((visible.left()-dest.left())/sx),0.0,double(image->src_w)));
        const uint32_t visibleLastCol=static_cast<uint32_t>(std::clamp(std::ceil((visible.right()-dest.left())/sx),0.0,double(image->src_w)));
        // Preserve the original chunk destinations so QPainter's fixed-point
        // scaling and alpha interpolation are identical to a complete paint.
        const uint32_t firstCol=gridFirstCol+((visibleFirstCol-gridFirstCol)/chunkPixels)*chunkPixels;
        for (uint32_t y = firstRow; y < lastRow; ++y) {
            const uchar *row = image->pixels + static_cast<size_t>(image->src_y + y) * stride;
            for (uint32_t x = firstCol; x < visibleLastCol;) {
                const uint32_t count = std::min(chunkPixels, gridLastCol - x);
                if(ctx.work)ctx.work->grayPixels+=count;
                const uchar *in = row + static_cast<size_t>(image->src_x + x) * 2;
                for (uint32_t n = 0; n < count; ++n) {
                    const uchar gray = in[n * 2];
                    rgba[n * 4] = gray; rgba[n * 4 + 1] = gray; rgba[n * 4 + 2] = gray;
                    rgba[n * 4 + 3] = in[n * 2 + 1];
                }
                const QImage view(static_cast<const uchar *>(rgba), static_cast<int>(count), 1,
                                  static_cast<qsizetype>(count * 4), QImage::Format_RGBA8888);
                ctx.painter.drawImage(QRectF(dest.x() + x * sx, dest.y() + y * sy, count * sx, sy), view);
                x += count;
            }
        }
    }

    bool drawImages(QPainter &painter, uint32_t layer,const QRegion &damage,PaintWork *work) {
        if (!session_ || !meta_.cols || !meta_.rows || !meta_.has_images) return true;
        const QRectF grid(margin, margin, meta_.cols * cellWidth_, meta_.rows * cellHeight_);
        painter.save();
        painter.setClipRect(grid, Qt::IntersectClip);
        const qreal sx=static_cast<qreal>(cellWidth_)/std::max(1,sentCellWidth_);
        const qreal sy=static_cast<qreal>(cellHeight_)/std::max(1,sentCellHeight_);
        ImageContext context{painter, grid, cellWidth_, cellHeight_,sx,sy,&damage,work};
        const bool stable=imageRevision_?myterm_visit_images_at(session_.get(),layer,imageRevision_,visitImage,&context)!=0:
            (myterm_visit_images(session_.get(),layer,visitImage,&context),true);
        painter.restore();
        if(!stable){
            // A PTY mutation between snapshot and a paint layer must never
            // leave partial pixels from an unexpected image generation.
            snapshotDirty_=true;
            if(!imageRecoveryQueued_){
                imageRecoveryQueued_=true;
                QTimer::singleShot(0,this,[this]{
                    imageRecoveryQueued_=false;
                    if(isVisible()&&ready()&&!visualSuspended_){refresh();schedulePaint();}
                });
            }
        }
        return stable;
    }

    void resizeModel(bool exiting=false) {
        if (!ready()) return;
        const int pw=std::max(1,qRound(cellWidth_*devicePixelRatioF()));
        const int ph=std::max(1,qRound(cellHeight_*devicePixelRatioF()));
        if (pw != sentCellWidth_ || ph != sentCellHeight_) {
            if (myterm_set_cell_size(session_.get(), pw, ph)) {
                sentCellWidth_ = pw; sentCellHeight_ = ph;
            }
        }
        const int cols = std::clamp((width() - 2 * margin) / cellWidth_, 2, maxCols);
        const int rows = std::clamp((height() - 2 * margin - exitFooterHeight(exiting)) / cellHeight_, 1, maxRows);
        if (cols != requestedCols_ || rows != requestedRows_ || exiting) {
            if (myterm_resize(session_.get(), cols, rows)) {
                requestedCols_ = cols; requestedRows_ = rows;
                selection_={};selectionScrollTimer_.stop();
            }
        }
    }

    void syncPending() {
        if(!snapshotDirty_)return;
        if(visualSuspended_&&ready()){
            MytermSnapshot state{};
            myterm_snapshot(session_.get(),nullptr,0,&state);
            meta_.mode=state.mode;meta_.exited=state.exited;meta_.exit_code=state.exit_code;
        }else refresh();
    }
    void refresh(bool repaint=true,bool nonblocking=false) {
        if (!ready() || !isVisible()||visualSuspended_) return;
        MytermSnapshot current{};
        std::array<uint64_t,4> rows{};std::array<MytermDamageSpan,maxRows> spans{};
        const auto previous=meta_;
        MytermImageDamage graphics{};
        const auto previousImage=imageRevision_;
        const int exitCols=std::clamp((width()-2*margin)/cellWidth_,2,maxCols);
        const int exitRows=std::clamp((height()-2*margin-exitFooterHeight(true))/cellHeight_,1,maxRows);
        const bool footerRetry=nonblocking&&previous.exited&&exitFooterRetry_.admitted();
        const auto snapshot=[&](bool force){
            if(nonblocking)return myterm_try_snapshot_update_graphemes(session_.get(),cells_.data(),cells_.size(),&current,
                force?0:previous.cols,force?0:previous.rows,rows.data(),spans.data(),force?0:previousImage,&graphics,&graphemes_.store,
                footerRetry?0:previous.exited,exitCols,exitRows);
            return myterm_snapshot_update_graphemes(session_.get(),cells_.data(),cells_.size(),&current,
                force?0:previous.cols,force?0:previous.rows,rows.data(),spans.data(),force?0:previousImage,&graphics,&graphemes_.store);
        };
        const auto oldSize=cells_.size();
        size_t required=snapshot(cells_.empty());
        if(!nonblocking&&current.exited&&!previous.exited){
            // Explicit input synchronization retains the synchronous route.
            resizeModel(true);
            required=snapshot(true);
        }
        if(nonblocking&&required==SIZE_MAX){snapshotDirty_=true;return;}
        if(required>static_cast<size_t>(maxCols)*maxRows)return;
        if(required>cells_.size()){
            cells_.resize(required);required=snapshot(true);
            if(nonblocking&&(required==SIZE_MAX||required>cells_.size())){
                // The capacity-only call wrote nothing. Keep the complete
                // previous snapshot (including its logical vector size).
                cells_.resize(oldSize);snapshotDirty_=true;
                // Busy is re-admitted by the background unlock edge. A
                // second size change needs only one coalesced next frame.
                if(required!=SIZE_MAX){
                    if(refreshCallback_)refreshCallback_();
                    else deferRefresh();
                }
                return;
            }
            if(required>cells_.size()){cells_.clear();graphemes_.reset();return;}
        }
        if(!required || required!=size_t(current.cols)*current.rows)return;
        snapshotDirty_=false;
        if(current.exited){
            const bool firstExit=!previous.exited;
            const bool exact=current.cols==uint32_t(exitCols)&&current.rows==uint32_t(exitRows);
            exitFooterRetry_.complete(firstExit,footerRetry,exact);
            if(nonblocking&&(firstExit||footerRetry)){
                // A successful reflow admitted real footer geometry in the
                // same snapshot. On failure retain the actual old dimensions
                // so a later real widget resize can still admit the target.
                requestedCols_=int(current.cols);requestedRows_=int(current.rows);
                selectionScrollTimer_.stop();
            }
        }
        const bool geometry=current.cols!=previous.cols||current.rows!=previous.rows;
        const bool moved=current.display_offset!=previous.display_offset;
        const MytermSelection nextSelection{current.selection_visible,current.selection_first,current.selection_last};
        const QRegion selectionDamage=(geometry||moved)?QRegion{}:selectionChange(nextSelection);
        selection_=nextSelection;
        cells_.resize(required);
        if(cells_.capacity()>8192 && cells_.capacity()>required*3)std::vector<MytermCell>(cells_).swap(cells_);
        const auto imageRevision=graphics.revision;
        meta_=current;imageRevision_=imageRevision;updatePointer(QApplication::keyboardModifiers());
        QRegion damage=selectionDamage;
        const auto rowDamage=[&](uint32_t y){if(y<current.rows)damage+=QRect(0,margin+int(y)*cellHeight_,width(),cellHeight_);};
        const auto oldBg=defaultBg_;defaultBg_=rgb(current.default_bg);
        const bool imagesChanged=(current.has_images||previous.has_images)&&
            (current.has_images!=previous.has_images||!imageRevision||imageRevision!=previousImage);
        const bool graphicsFull=imagesChanged&&(current.has_images!=previous.has_images||!imageRevision||graphics.kind==2);
        if(oldBg!=defaultBg_||geometry||moved||current.exited!=previous.exited||current.exit_code!=previous.exit_code||graphicsFull)damage=rect();
        else {
            if(imagesChanged&&graphics.kind==1){
                const qreal sx=qreal(cellWidth_)/std::max(1,sentCellWidth_),sy=qreal(cellHeight_)/std::max(1,sentCellHeight_);
                QRectF box(margin+graphics.x0*sx,margin+graphics.y0*sy,(graphics.x1-graphics.x0)*sx,(graphics.y1-graphics.y0)*sy);
                damage+=box.toAlignedRect().adjusted(-1,-1,1,1).intersected(rect());
            }
            const int halo=int(fontSet_->horizontalBleed)+1;
            for(uint32_t y=0;y<current.rows;++y){const auto span=spans[y];if(span.first>=span.last)continue;
                const int lo=std::max(0,int(span.first)-halo),hi=std::min(int(current.cols),int(span.last)+halo);
                damage+=QRect(margin+lo*cellWidth_,margin+int(y)*cellHeight_,(hi-lo)*cellWidth_,cellHeight_);
            }
            static_assert(sizeof(MytermSnapshot)==80 && offsetof(MytermSnapshot,cursor_color)==68 && offsetof(MytermSnapshot,generation)==72,
                          "cursor color snapshot ABI");
            if(current.cursor_row!=previous.cursor_row||current.cursor_col!=previous.cursor_col||current.cursor_shape!=previous.cursor_shape
                    ||current.cursor_color!=previous.cursor_color){
                const auto cursorDamage=[&](const MytermSnapshot &m) {
                    if(!m.cursor_shape||m.cursor_row>=current.rows||m.cursor_col>=current.cols)return;
                    const auto &cell=cells_[size_t(m.cursor_row)*current.cols+m.cursor_col];
                    // A block cursor redraws its glyph without a cell clip.
                    // Keep the prior whole-row damage for complex fallback
                    // glyphs, but narrow ordinary cursor motion and blanks.
                    if(m.cursor_shape==MYTERM_CURSOR_BLOCK && cell.ch && cell.ch!=' ' && !asciiCell(cell)) {
                        rowDamage(m.cursor_row);return;
                    }
                    const int span=(cell.flags&MYTERM_WIDE)&&m.cursor_col+1<current.cols?2:1;
                    const int x=margin+int(m.cursor_col)*cellWidth_,y=margin+int(m.cursor_row)*cellHeight_;
                    const int bleed=m.cursor_shape==MYTERM_CURSOR_BLOCK?int(fontSet_->horizontalBleed)*cellWidth_:0;
                    damage+=QRect(x-bleed,y,span*cellWidth_+2*bleed,cellHeight_).intersected(rect());
                };
                cursorDamage(previous);cursorDamage(current);
            }
        }
        if(scrollThumbVisible_&&(current.history_size!=previous.history_size||moved||geometry)){damage+=scrollThumbStrip();if(!current.history_size)hideScrollThumb();}
        if(repaint)schedulePaint(damage);
    }

    static void appendCell(QString &target, const MytermCell &cell,const MytermGraphemes *store=nullptr,size_t index=0) {
        // No temporary QString per cell, including UTF-16 surrogate pairs.
        const auto appendScalar=[&target](uint32_t cp) {
            if(cp<=0xffff&&(cp<0xd800||cp>0xdfff))target.append(QChar(ushort(cp)));
            else if(cp>=0x10000&&cp<=0x10ffff){target.append(QChar::highSurrogate(cp));target.append(QChar::lowSurrogate(cp));}
            else target.append(QChar::ReplacementCharacter);
        };
        if(cell.flags&MYTERM_GRAPHEME_OVERFLOW){
            size_t n=0;const auto *suffix=myterm_graphemes_suffix(store,index,&n);
            if(!suffix||!n){appendScalar(0xfffd);return;}
            appendScalar(cell.ch?cell.ch:' ');
            for(auto cp:cell.combining)if(cp)appendScalar(cp);
            for(size_t i=0;i<n;++i)appendScalar(suffix[i]);
        }else{
            appendScalar(cell.ch?cell.ch:' ');
            for(auto cp:cell.combining)if(cp)appendScalar(cp);
        }
    }

    static bool asciiCell(const MytermCell &cell) {
        return cell.ch >= ' ' && cell.ch <= '~' && !cell.combining[0]
            && !(cell.flags & (MYTERM_WIDE | MYTERM_SPACER | MYTERM_GRAPHEME_OVERFLOW));
    }

    std::pair<size_t, size_t> selectionRange() const {
        return std::minmax(size_t(selection_.anchor),size_t(selection_.end));
    }
    bool selected(size_t index) const {
        if (!selection_.active) return false;
        const auto [first, last] = selectionRange();
        return index >= first && index <= last;
    }
    static QColor selectionBg(const MytermCell &cell) {
        // Retain a quarter of an explicitly colored cell background.
        if(cell.flags&MYTERM_DEFAULT_BG)return QColor(48,48,57);
        const QColor original=rgb(cell.bg);
        return QColor((3*48+original.red()+2)/4,(3*48+original.green()+2)/4,(3*57+original.blue()+2)/4);
    }
    static QColor selectionFg(const MytermCell &cell) {
        const QColor original=rgb(cell.fg), bg=selectionBg(cell);
        const auto luma=[](int r,int g,int b){return (54*r+183*g+19*b+128)>>8;};
        const int grey=luma(original.red(),original.green(),original.blue());
        // Desaturate only slightly. Dark ANSI colors are lifted toward white
        // enough to remain readable on the selected background.
        int r=(7*original.red()+grey+4)/8,g=(7*original.green()+grey+4)/8,b=(7*original.blue()+grey+4)/8;
        const int current=luma(r,g,b),floor=std::min(215,std::max(136,luma(bg.red(),bg.green(),bg.blue())+95));
        if(current<floor){
            const int d=255-current,n=floor-current;
            r+=(255-r)*n/d;g+=(255-g)*n/d;b+=(255-b)*n/d;
        }
        return QColor(r,g,b);
    }
    QColor effectiveFg(size_t index) const {
        return selected(index)?selectionFg(cells_[index]):rgb(cells_[index].fg);
    }
    QColor effectiveBg(size_t index) const {
        return selected(index)?selectionBg(cells_[index]):rgb(cells_[index].bg);
    }
    QRegion rangeRows(std::pair<size_t,size_t> range) const {
        if(!meta_.cols)return {};
        const int first=int(range.first/meta_.cols),last=int(range.second/meta_.cols);
        return QRegion(QRect(0,margin+first*cellHeight_,width(),(last-first+1)*cellHeight_));
    }
    void setSelectionFixture(MytermSelection st){selection_=st;}
    void clearSelection(){myterm_pane_selection_clear(paneUi_.get(),session_.get());selection_={};meta_.selection_state=0;selectionScrollTimer_.stop();}
    void clearSelectionDamage(){
        // No selection is the normal typing path: avoid another terminal
        // mutex acquisition just to clear an already empty model.
        if(!selection_.active&&!meta_.selection_state&&!selectionScrollTimer_.isActive())return;
        const QRegion old=selection_.active?rangeRows(selectionRange()):QRegion{};
        clearSelection();schedulePaint(old);
    }
    QRegion selectionChange(const MytermSelection &next)const{
        const bool active=selection_.active;const auto before=selectionRange();
        QRegion changed;const std::pair<size_t,size_t> after=std::minmax(size_t(next.anchor),size_t(next.end));
        if(active&&next.active){
            if(before.first!=after.first)changed+=rangeRows(std::minmax(before.first,after.first));
            if(before.second!=after.second)changed+=rangeRows(std::minmax(before.second,after.second));
        }else if(active)changed=rangeRows(before);else if(next.active)changed=rangeRows(after);
        return changed;
    }
    void drawDecorations(QPainter &painter, uint32_t style, QColor color, int x, int y, int width) const {
        if (!(style & (MYTERM_UNDERLINE | MYTERM_STRIKE))) return;
        painter.setPen(color);
        if (style & MYTERM_UNDERLINE) painter.drawLine(x, y + cellHeight_ - 2, x + width - 1, y + cellHeight_ - 2);
        if (style & MYTERM_STRIKE) painter.drawLine(x, y + baseline_ / 2, x + width - 1, y + baseline_ / 2);
    }

    void drawCursor(QPainter &painter,const CellGrid &glyphGrid) const {
        if (meta_.exited || meta_.display_offset || meta_.cursor_shape == MYTERM_CURSOR_HIDDEN
                || meta_.cursor_col >= meta_.cols || meta_.cursor_row >= meta_.rows) return;
        const size_t index = static_cast<size_t>(meta_.cursor_row) * meta_.cols + meta_.cursor_col;
        if (index >= cells_.size()) return;
        const MytermCell &cell = cells_[index];
        const int span = (cell.flags & MYTERM_WIDE) && meta_.cursor_col + 1 < meta_.cols ? 2 : 1;
        const QRect box(margin + static_cast<int>(meta_.cursor_col) * cellWidth_,
                        margin + static_cast<int>(meta_.cursor_row) * cellHeight_, cellWidth_ * span, cellHeight_);
        const QColor cursor = rgb((meta_.cursor_color & MYTERM_CURSOR_COLOR_EXPLICIT)
                                  ? meta_.cursor_color : cell.fg);
        if (!hasFocus() || meta_.cursor_shape == MYTERM_CURSOR_HOLLOW) {
            painter.setPen(cursor);
            painter.drawRect(box.adjusted(0, 0, -1, -1));
        } else if (meta_.cursor_shape == MYTERM_CURSOR_BEAM) {
            painter.fillRect(box.x(), box.y(), 2, box.height(), cursor);
        } else if (meta_.cursor_shape == MYTERM_CURSOR_UNDERLINE) {
            painter.fillRect(box.x(), box.bottom() - 1, box.width(), 2, cursor);
        } else {
            painter.fillRect(box, cursor);
            if (!(cell.flags & MYTERM_SPACER) && cell.ch) {
                if(drawCellGlyph(painter,glyphGrid,cell,box.x(),box.y(),box.width(),box.height(),rgb(cell.bg)))return;
                painter.setPen(rgb(cell.bg));
                painter.setFont(fontSet_->styles[(cell.flags & MYTERM_BOLD ? 1 : 0) | (cell.flags & MYTERM_ITALIC ? 2 : 0)]);
                QString glyph;
                appendCell(glyph, cell,graphemes_.store,index);
                if(cell.flags&MYTERM_GRAPHEME_OVERFLOW){
                    painter.save();painter.setClipRect(box,Qt::IntersectClip);
                    painter.drawText(QPointF(box.x(), box.y() + baseline_),glyph);painter.restore();
                }else painter.drawText(QPointF(box.x(), box.y() + baseline_), glyph);
            }
        }
    }

    void updatePointer(Qt::KeyboardModifiers mods) {
        Qt::CursorShape shape=Qt::ArrowCursor;
        if(myterm_pane_pointer_local(paneUi_.get(),meta_.exited,modBits(mods)))shape=Qt::IBeamCursor;
        else switch(meta_.mouse_shape) {
            case 2:shape=Qt::WhatsThisCursor;break;
            case 3:shape=Qt::PointingHandCursor;break;
            case 4:shape=Qt::BusyCursor;break;
            case 5:shape=Qt::WaitCursor;break;
            case 6:case 7:shape=Qt::CrossCursor;break;
            case 8:case 9:shape=Qt::IBeamCursor;break;
            case 10:shape=Qt::DragLinkCursor;break;
            case 11:shape=Qt::DragCopyCursor;break;
            case 12:case 17:shape=Qt::SizeAllCursor;break;
            case 13:case 14:shape=Qt::ForbiddenCursor;break;
            case 15:shape=Qt::OpenHandCursor;break;
            case 16:shape=Qt::ClosedHandCursor;break;
            case 18:case 21:case 23:case 28:shape=Qt::SizeHorCursor;break;
            case 19:case 20:case 22:case 29:shape=Qt::SizeVerCursor;break;
            case 24:case 27:case 30:shape=Qt::SizeBDiagCursor;break;
            case 25:case 26:case 31:shape=Qt::SizeFDiagCursor;break;
            default:break;
        }
        if(cursor().shape()!=shape)setCursor(shape);
    }
    static uint32_t modBits(Qt::KeyboardModifiers m){return (m.testFlag(Qt::ShiftModifier)?1:0)|(m.testFlag(Qt::ControlModifier)?2:0)|(m.testFlag(Qt::AltModifier)?4:0)|(m.testFlag(Qt::MetaModifier)?8:0);}
    MytermPaneMouseEvent mouseEventBase(uint32_t kind,QPointF pos,Qt::KeyboardModifiers mods)const{
        MytermPaneMouseEvent m{};m.kind=kind;m.mods=modBits(mods);m.mode=meta_.mode;m.exited=meta_.exited;m.display_offset=meta_.display_offset;
        m.cols=meta_.cols;m.rows=meta_.rows;m.x=pos.x()-margin;m.y=pos.y()-margin;m.cell_w=std::max(1,cellWidth_);m.cell_h=std::max(1,cellHeight_);
        m.double_click_ms=QApplication::doubleClickInterval();m.drag_distance=QApplication::startDragDistance();m.generation=meta_.generation;return m;
    }
    bool mouseEventPlan(uint32_t kind,QMouseEvent *e){
        syncPending();
        if((kind==1||kind==2)&&exitFooterRect().contains(e->position().toPoint()))return true;
        auto m=mouseEventBase(kind,e->position(),e->modifiers());m.button=uint32_t(e->button());m.buttons=uint32_t(e->buttons().toInt());
        const bool handled=runMousePlan(m);updatePointer(e->modifiers());return handled;
    }
    void finishMouseGesture(){if(!retired_)runMousePlan(mouseEventBase(6,{},QApplication::keyboardModifiers()));}
    bool runMousePlan(MytermPaneMouseEvent m){
        MytermPaneMousePlan plan{};std::array<MytermPaneMouseReport,64> reports;
        int rc=0;
        for(int attempt=0;attempt<3;++attempt){
            rc=myterm_pane_mouse(paneUi_.get(),session_.get(),&m,&plan,reports.data(),reports.size());
            if(rc>=0)break;
            refresh();
            m.generation=meta_.generation;m.cols=meta_.cols;m.rows=meta_.rows;m.mode=meta_.mode;m.exited=meta_.exited;m.display_offset=meta_.display_offset;
            m.cell_w=std::max(1,cellWidth_);m.cell_h=std::max(1,cellHeight_);
        }
        if(rc<0){if(m.kind==4||m.kind==7)finishMouseGesture();return true;}
        if(!rc)return false;
        if(plan.projection_valid){const auto damage=selectionChange(plan.selection);selection_=plan.selection;schedulePaint(damage);}
        if(plan.autoscroll){if(!selectionScrollTimer_.isActive())selectionScrollTimer_.start(30,this);}
        else selectionScrollTimer_.stop();
        if(plan.focus)setFocus(Qt::MouseFocusReason);
        if(plan.paste)paste(QApplication::clipboard()->supportsSelection()?QClipboard::Selection:QClipboard::Clipboard);
        if(plan.zoom)changeFont(plan.zoom);
        const auto beforeScroll=meta_.display_offset;
        if((plan.scroll||plan.refresh_required)&&session_)refresh();
        if(plan.scroll&&beforeScroll!=meta_.display_offset)showScrollThumb();
        if(plan.return_bottom&&ready()&&!exited()){myterm_scroll_bottom(session_.get());refresh();}
        if(ready()&&!exited()&&meta_.cols&&meta_.rows){
            const unsigned w=std::max(1,sentCellWidth_),h=std::max(1,sentCellHeight_);
            for(uint32_t i=0;i<plan.reports;++i){const auto&r=reports[i];
                const float x=float(r.x*w/std::max(1,cellWidth_)),y=float(r.y*h/std::max(1,cellHeight_));
                if(myterm_mouse(session_.get(),r.action,r.button,uint16_t(r.mods),r.pressed,x,y,w,h)<0&&r.action!=MYTERM_MOUSE_MOVE)QApplication::beep();
            }
        }
        return plan.handled;
    }

    std::function<void(const QRegion &)> damageCallback_;
    std::function<void()> previewChanged_,refreshCallback_;
    Session session_;
    codex_attachments::Store attachmentStore_;
    QSocketNotifier *notifier_ = nullptr;
    QPointer<QMenu> contextMenu_;
    std::function<void()> clipboardRetired_;
    bool clipboardRetirementReported_=false,renderExitReported_=false;
    bool retired_=false;
    QString error_;
    std::shared_ptr<const FontSet> fontSet_;
    uint32_t paneId_=0;
    std::function<void()> zoomCallback_,exitCallback_,focusCallback_,titleCallback_;
    std::function<void(const QString&,const QString&)> noticeCallback_;
    QString terminalTitle_;
    std::function<void(int)> fontCallback_;
    std::function<void(int)> groupCallback_;
    QColor defaultBg_ = QColor::fromRgba(background);
    int fontSize_ = 12;
    QString run_, glyph_;
    MytermSnapshot meta_{};
    std::vector<MytermCell> cells_;
    GraphemeViewport graphemes_;
    std::unique_ptr<MytermPaneUi,decltype(&myterm_pane_ui_free)> paneUi_{myterm_pane_ui_new(),myterm_pane_ui_free};
    MytermSelection selection_{};
    QBasicTimer selectionScrollTimer_,scrollThumbTimer_;
    bool scrollThumbVisible_=false,scrollDragging_=false;
    int dragOffset_=0,dragStartY_=0,dragLastY_=0;
    uint32_t dragStartHistory_=0,dragStartPosition_=0;
    int cellWidth_ = 8, cellHeight_ = 16, baseline_ = 12;
    int requestedCols_ = 80, requestedRows_ = 24;
    int sentCellWidth_ = 0, sentCellHeight_ = 0;
    bool snapshotDirty_=false,snapshotQueued_=false,imageRecoveryQueued_=false,visualSuspended_=false,livePreview_=false;
    uint64_t imageRevision_=0,releaseToken_=0,releaseRetryToken_=0;
    ExitFooterRetry exitFooterRetry_;
};

class Overview final : public QWidget {
public:
    struct Entry {QPointer<TerminalView> view; int group; int pane; bool live; QString title;};
    explicit Overview(QWidget *parent=nullptr):QWidget(parent) {
        setFocusPolicy(Qt::StrongFocus);setAttribute(Qt::WA_OpaquePaintEvent);
        setMouseTracking(true);
        scroll_=new QScrollBar(Qt::Vertical,this);
        auto *scrollStyle=new OverviewScrollStyle;scrollStyle->setParent(scroll_);scroll_->setStyle(scrollStyle);
        scroll_->setFocusPolicy(Qt::NoFocus);
        connect(scroll_,&QScrollBar::valueChanged,this,[this]{hovered_=closeHovered_=-1;updateLive();if(!visualSuspended_)update();});
    }
    void setCallbacks(std::function<void(int)> choose,std::function<void()> close,std::function<void(int)> remove,std::function<void()> add,std::function<void(int)> cycle,std::function<void(const QRegion&)> paint) {
        choose_=std::move(choose);close_=std::move(close);remove_=std::move(remove);add_=std::move(add);cycle_=std::move(cycle);damage_=std::move(paint);
    }
    void setEntries(QList<Entry> entries,int selected){
        entries_=std::move(entries);selected_=selected;hovered_=closeHovered_=-1;addHovered_=false;
        previewDirty_.assign(size_t(entries_.size()),false);
        index_.clear();for(int i=0;i<entries_.size();++i)if(entries_[i].view)index_.insert(entries_[i].view->paneId(),i);
        overview_preview::prune(frozen_,frozenBytes_,[this](uint32_t id){
            const int i=index_.value(id,-1);
            return i>=0&&!entries_[i].live;
        },charge);
        if(frozen_.bucket_count()>256&&frozen_.size()<frozen_.bucket_count()/4)frozen_.rehash(frozen_.size());
        if(index_.capacity()>256&&index_.size()<index_.capacity()/4)index_.squeeze();trimVector(previewDirty_);
        layoutCards();if(isVisible())ensureVisible(selected_);if(!visualSuspended_)update();
    }
    void projectSelection(int index){setSelected(index);}
    const QList<Entry> &entries()const{return entries_;}
    int selected()const{return selected_;}
    int renderedTiles()const{return renderedTiles_;}
    QRect cardRect(int i)const{return cards_.value(i).translated(0,toolbarHeight_-scroll_->value());}
    int visibleTiles()const{auto [a,b]=visibleRange();int count=0;for(int i=a;i<b;++i)if(previewVisible(i))++count;return count;}
    QRect closeRect(int i)const{
        const auto card=cardRect(i);
        const int extent=std::min({closeSize,card.width()/3,card.height()/2});
        // Do not make a tiny unreadable close overlay consume the whole tile.
        // Middle click and the close shortcut remain available.
        if(extent<7)return {};
        return QRect(card.right()-extent+1,card.top(),extent,extent).intersected(card);
    }
    QRect addRect()const{
        const int extent=std::min(width(),addWidth_);
        return QRect(width()-extent,0,extent,std::min(toolbarHeight_,height()));
    }
    QRect toolbarTitleRect()const{return QRect(0,0,addRect().left(),std::min(toolbarHeight_,height()));}
    QRect groupTitleRect(int g)const{
        if(g<0||g>=groupCards_.size()||size_t(g)>=groupFirst_.size())return {};
        const auto group=groupCards_[g].translated(0,toolbarHeight_-scroll_->value());
        // Match the actual card edge instead of painting a continuous strip
        // across the gaps between neighboring one-pane groups.
        const int first=groupFirst_[size_t(g)];
        const int step=viewport().width()/std::max(1,columns_);
        const int gap=std::max(0,step-cards_.value(first).width());
        return QRect(group.x(),group.y(),std::max(0,group.width()-gap),std::min(headerHeight_,group.height()));
    }
    bool verifyZeroPadding()const{
        if(cards_.isEmpty()||groupCards_.isEmpty()||scroll_->width()!=scrollWidth()||
           scrollWidth()!=std::min(6,std::max(0,width()/6))||viewport().width()!=std::max(0,width()-scrollWidth()))return false;
        const auto size=cards_[0].size();
        QRegion occupied;
        for(int i=0;i<entries_.size();++i){
            const auto card=cards_[i],box=groupCards_[entries_[i].group];
            if(card.size()!=size||!box.contains(card)||occupied.intersects(card))return false;
            if(card.top()<box.top()+headerHeight_||previewRect(i)!=cardRect(i).adjusted(1,1,-1,-1))return false;
            if(entries_[i].pane==0&&groupTitleRect(entries_[i].group).left()!=cardRect(i).left())return false;
            occupied+=card;
        }
        return size.width()<width()/3 && size.height()<height()/2;
    }
    void ensureVisible(int i){
        const int page=viewportHeight();
        if(i<0||i>=cards_.size()||page<=0)return;
        const auto r=cards_[i];if(r.isEmpty())return;
        // If a scaled heading and tile cannot both fit, prioritize the tile.
        // Keeping an entire preceding heading used to scroll the selected
        // card completely out of view at short window heights.
        if(r.height()>=page)scroll_->setValue(r.top());
        else if(r.top()<scroll_->value())
            scroll_->setValue(std::max(0,r.top()-std::min(headerHeight_,page-r.height())));
        else if(r.bottom()>=qint64(scroll_->value())+page)
            scroll_->setValue(r.bottom()-page+1);
    }
    bool verifyAdaptiveChrome()const{
        if(headerHeight_>std::max(1,viewportHeight())||toolbarHeight_>height()/2||
            viewportHeight()!=height()-toolbarHeight_||
            scroll_->isVisible()!=(scroll_->maximum()>0&&viewportHeight()>0&&scrollWidth()>0)||
            addRect().height()!=toolbarHeight_)return false;
        if(headerHeight_>=8&&QFontMetrics(groupFont_,this).height()>headerHeight_)return false;
        if(selected_>=0&&selected_<cards_.size()&&viewportHeight()>0&&!viewport().intersects(cardRect(selected_)))return false;
        return true;
    }
    bool isFrozen(int i)const{
        const auto e=entries_.value(i);if(!e.view)return false;
        auto it=frozen_.find(e.view->paneId());return it!=frozen_.end()&&bool(it->second);
    }
    bool frozenHasImage(int i)const{
        const auto e=entries_.value(i);if(!e.view)return false;
        const auto it=frozen_.find(e.view->paneId());return it!=frozen_.end()&&it->second&&it->second->meta.has_images;
    }
    size_t frozenCells()const{size_t n=0;for(const auto&item:frozen_)if(item.second)n+=item.second->cells.size();return n;}
    static size_t charge(const FrozenPreview &f){return f.cells.size()*sizeof(MytermCell)+f.rowOffsets.size()*sizeof(uint32_t)+myterm_graphemes_bytes(f.graphemes.store);}
    size_t frozenBytes()const{return frozenBytes_;}
    bool releasedGeometry()const{return entries_.capacity()==0&&cards_.capacity()==0&&groupCards_.capacity()==0&&modelGeometry_.capacity()==0&&cardGeometry_.capacity()==0&&groupGeometry_.capacity()==0&&groupFirst_.capacity()==0&&previewDirty_.capacity()==0&&frozen_.empty()&&frozenBytes_==0;}
    bool snapshotText(int i,QStringView marker)const{
        const auto e=entries_.value(i);if(!e.view)return false;
        auto it=frozen_.find(e.view->paneId());if(it==frozen_.end()||!it->second)return false;
        QString text;
        for(const auto &c:it->second->cells)if(c.ch&&c.ch<128)text.append(QChar(ushort(c.ch)));else text.append(QLatin1Char(' '));
        return text.contains(marker);
    }
    void refreshChrome(bool geometry){
        chromeGeometryDirty_|=geometry;
        if(visualSuspended_||!isVisible())return;
        if(chromeGeometryDirty_){chromeGeometryDirty_=false;layoutCards();ensureVisible(selected_);}
        damage(QRegion(rect()));
    }
    void setVisualSuspended(bool b){
        if(visualSuspended_==b)return;visualSuspended_=b;std::fill(previewDirty_.begin(),previewDirty_.end(),false);
        if(b){
            fonts_.clear();std::vector<MytermCell>().swap(scratch_);graphemes_.reset();QString().swap(text_);
            // Frozen previews are visual copies, not the pane's authoritative
            // terminal state. If the entire window cannot be observed, return
            // their memory too. Visible overview sessions still freeze inactive
            // panes; after exposure we take fresh snapshots only as painted.
            std::unordered_map<uint32_t,std::unique_ptr<FrozenPreview>>().swap(frozen_);
            frozenBytes_=0;
        }
        else if(isVisible()){
            if(chromeGeometryDirty_){chromeGeometryDirty_=false;layoutCards();ensureVisible(selected_);}
            update();
        }
        updateLive();
    }
    void outputChanged(TerminalView *view){
        if(visualSuspended_||!isVisible())return;
        const int i=index_.value(view->paneId(),-1);
        if(i>=0&&entries_[i].live&&!previewDirty_[size_t(i)]&&previewVisible(i)){
            previewDirty_[size_t(i)]=true;damage(QRegion(previewRect(i)).intersected(viewport()));
        }
    }
    bool verifyPartialPaint() {
        if(entries_.isEmpty())return false;
        ensureVisible(0);
        if(QGuiApplication::platformName().startsWith("wayland"))return !borderRegion(0).intersects(previewRect(0).adjusted(0,closeSize,0,0));
        // Drain initial full expose/update before deliberately measuring partial
        // damage. This is test-only; production does not spin an event loop.
        QCoreApplication::processEvents();
        repaint(borderRegion(0));if(renderedTiles_!=0){fprintf(stderr,"overview border repaint rendered %d tiles\n",renderedTiles_);return false;}
        repaint(previewRect(0));if(renderedTiles_!=1){fprintf(stderr,"overview tile repaint rendered %d tiles\n",renderedTiles_);return false;}return true;
    }
    void cycle(int delta){if(cycle_)cycle_(delta);}
    void release() {
        for(const auto&e:entries_)if(e.view)e.view->setLivePreview(false);
        QList<Entry>().swap(entries_);QList<QRect>().swap(cards_);QList<QRect>().swap(groupCards_);QList<QPointer<TerminalView>>().swap(liveVisible_);QHash<uint32_t,int>().swap(index_);scroll_->setRange(0,0);scroll_->hide();std::fill(previewDirty_.begin(),previewDirty_.end(),false);fonts_.clear();std::unordered_map<uint32_t,std::unique_ptr<FrozenPreview>>().swap(frozen_);frozenBytes_=0;
        std::vector<MytermUiEntry>().swap(modelGeometry_);std::vector<MytermUiRect>().swap(cardGeometry_);std::vector<MytermUiRect>().swap(groupGeometry_);std::vector<int>().swap(groupFirst_);std::vector<bool>().swap(previewDirty_);
        // No screenshot/texture cache; transient cells release on overview close.
        std::vector<MytermCell>().swap(scratch_);graphemes_.reset();QString().swap(text_);
    }
protected:
    void showEvent(QShowEvent *event)override{QWidget::showEvent(event);chromeGeometryDirty_=false;layoutCards();ensureVisible(selected_);updateLive();}
    void hideEvent(QHideEvent *event)override{for(auto &v:liveVisible_)if(v)v->setLivePreview(false);liveVisible_.clear();QWidget::hideEvent(event);}
    void wheelEvent(QWheelEvent *event)override{
        const int delta=event->pixelDelta().y()?event->pixelDelta().y():event->angleDelta().y()/2;
        scroll_->setValue(int(std::clamp<int64_t>(int64_t(scroll_->value())-delta,0,scroll_->maximum())));event->accept();
    }
    void resizeEvent(QResizeEvent*)override{std::fill(previewDirty_.begin(),previewDirty_.end(),false);layoutCards();ensureVisible(selected_);}
    bool event(QEvent *event)override{
#if QT_VERSION >= QT_VERSION_CHECK(6,6,0)
        if(event->type()==QEvent::DevicePixelRatioChange){fonts_.clear();update();}
#endif
        return QWidget::event(event);
    }
    void paintEvent(QPaintEvent *event)override {
        if(visualSuspended_)return;
        QPainter painter(this);auto pal=palette();
        pal.setCurrentColorGroup(!isEnabled()?QPalette::Disabled:isActiveWindow()?QPalette::Active:QPalette::Inactive);
        painter.fillRect(event->rect(),pal.window());
        painter.fillRect(event->rect().intersected(QRect(0,0,width(),std::min(toolbarHeight_,height()))),chromeSurface(pal));
        painter.setRenderHint(QPainter::Antialiasing,false);renderedTiles_=0;
        const QFont normal=QApplication::font();
        QFont section=normal;section.setWeight(QFont::DemiBold);
        painter.setFont(section);
        const QRect toolbarTitle=toolbarTitleRect().adjusted(8,0,-4,0);
        if(event->region().intersects(toolbarTitle)&&toolbarTitle.width()>0&&toolbarTitle.height()>=painter.fontMetrics().height()){
            painter.setPen(pal.windowText().color());
            painter.drawText(toolbarTitle,Qt::AlignVCenter|Qt::AlignLeft,
                painter.fontMetrics().elidedText(QStringLiteral("Panes"),Qt::ElideRight,toolbarTitle.width()));
        }
        painter.setFont(normal);
        if(event->region().intersects(addRect())){
            painter.fillRect(addRect(),addHovered_?pal.highlight():QBrush(chromeSurface(pal)));
            painter.setPen(addHovered_?pal.highlightedText().color():pal.buttonText().color());
            const auto label=QStringLiteral("+  New tab");
            const QRect add=addRect();
            if(add.height()>=painter.fontMetrics().height()&&painter.fontMetrics().horizontalAdvance(label)+8<=add.width())
                painter.drawText(add,Qt::AlignCenter,label);
            else if(!add.isEmpty()){
                // On a genuinely tiny window, retain an unclipped plus hit
                // target rather than forcing a giant label into the canvas.
                const QPoint c=add.center();
                const int extent=std::max(0,std::min(add.width(),add.height())/3);
                painter.drawLine(c-QPoint(extent,0),c+QPoint(extent,0));
                painter.drawLine(c-QPoint(0,extent),c+QPoint(0,extent));
            }
        }
        const QRegion visibleDamage=event->region().intersected(viewport());if(visibleDamage.isEmpty())return;
        painter.setClipRegion(visibleDamage,Qt::IntersectClip);
        const int offset=scroll_->value();
        const auto start=std::lower_bound(groupCards_.cbegin(),groupCards_.cend(),offset,[](const QRect&r,int y){return r.bottom()<y;});
        for(int g=int(start-groupCards_.cbegin());g<groupCards_.size()&&groupCards_[g].top()<qint64(offset)+viewportHeight();++g){
            const QRect title=groupTitleRect(g);
            if(!visibleDamage.intersects(title))continue;
            painter.fillRect(title,chromeSurface(pal));
            const auto it=entries_.cbegin()+groupFirst_[size_t(g)];
            painter.setPen(pal.windowText().color());painter.setFont(groupFont_);
            const auto labelRect=title.adjusted(6,0,-6,0);
            if(labelRect.width()>0&&labelRect.height()>=painter.fontMetrics().height())
                painter.drawText(labelRect,Qt::AlignVCenter|Qt::AlignLeft,
                painter.fontMetrics().elidedText(it->title,Qt::ElideRight,labelRect.width()));
        }
        painter.setFont(normal);
        const auto [first,last]=visibleRange();size_t peakScratch=0;
        for(int i=first;i<last;++i){
            const QRect card=cardRect(i);
            if(!visibleDamage.intersects(card))continue;
            const bool selected=i==selected_,hovered=i==hovered_;
            const QRect preview=previewRect(i),close=closeRect(i);
            const auto border=selected?pal.highlight().color():hovered?pal.midlight().color():pal.mid().color();
            // Only paint the one-pixel border (no card padding).
            for(const QRect &r:QRegion(card).subtracted(preview))painter.fillRect(r,border);
            const QRegion content=QRegion(preview).subtracted(close);
            if(entries_[i].view&&!preview.isEmpty()&&visibleDamage.intersects(content)){
                painter.fillRect(preview,Qt::black);
                auto *view=entries_[i].view.data();const int size=view->previewFontSize();
                auto &font=fonts_[size];if(!font)font=sharedFonts(size,this);
                if(entries_[i].live){
                    previewDirty_[size_t(i)]=false;
                    if(view->paintPreview(painter,preview,scratch_,graphemes_,text_,font))++renderedTiles_;
                }else{
                    auto [found,inserted]=frozen_.try_emplace(view->paneId());auto &f=found->second;
                    if(inserted){
                        constexpr size_t budget=8*1024*1024;
                        if(frozenBytes_<budget){
                            auto fresh=std::make_unique<FrozenPreview>();
                            if(view->freezePreview(*fresh,scratch_,budget-frozenBytes_)){frozenBytes_+=charge(*fresh);f=std::move(fresh);}
                        }
                    }
                    if(f&&view->paintFrozenPreview(painter,preview,*f,scratch_,text_,font))++renderedTiles_;
                    else if(!f){painter.setPen(Qt::white);painter.setFont(QApplication::font());painter.drawText(preview,Qt::AlignCenter,QStringLiteral("Preview paused"));++renderedTiles_;}
                }
            }
            if(visibleDamage.intersects(content))peakScratch=std::max(peakScratch,scratch_.size());
            if(visibleDamage.intersects(close)){
                const bool closeHot=i==closeHovered_;
                painter.fillRect(close,closeHot?pal.highlight():QBrush(chromeSurface(pal)));
                painter.setPen(closeHot?pal.highlightedText().color():pal.buttonText().color());
                const int inset=std::max(2,close.width()/4);
                painter.drawLine(close.topLeft()+QPoint(inset,inset),close.bottomRight()-QPoint(inset,inset));
                painter.drawLine(close.topRight()+QPoint(-inset,inset),close.bottomLeft()+QPoint(inset,-inset));
            }
        }
        if(visibleDamage.contains(viewport())&&peakScratch&&scratch_.capacity()>8192&&peakScratch<scratch_.capacity()/4){scratch_.resize(peakScratch);std::vector<MytermCell>(scratch_).swap(scratch_);}
    }
    void mouseMoveEvent(QMouseEvent *event)override {
        const QPoint point=event->position().toPoint();
        const bool addHover=addRect().contains(point);
        QRegion changed;
        if(addHover!=addHovered_){addHovered_=addHover;changed+=addRect();}
        const int next=indexAt(point);
        if(next!=hovered_){const int before=hovered_;hovered_=next;changed+=borderRegion(before);changed+=borderRegion(next);}
        const int closeNext=next>=0&&closeRect(next).contains(point)?next:-1;
        if(closeNext!=closeHovered_){
            if(closeHovered_>=0)changed+=closeRect(closeHovered_);
            closeHovered_=closeNext;
            if(closeHovered_>=0)changed+=closeRect(closeHovered_);
        }
        damage(changed);
    }
    void leaveEvent(QEvent *event)override {const int old=hovered_;hovered_=closeHovered_=-1;QRegion changed=borderRegion(old);if(addHovered_){addHovered_=false;changed+=addRect();}damage(changed);QWidget::leaveEvent(event);}
    void mousePressEvent(QMouseEvent *event)override {
        const QPoint point=event->position().toPoint();
        const bool left=event->button()==Qt::LeftButton,middle=event->button()==Qt::MiddleButton;
        if(left||middle){
            const int index=indexAt(point);
            event->accept();
            if(left&&addRect().contains(point)){if(add_)add_();return;}
            if(index>=0){
                if(middle||closeRect(index).contains(point)){if(remove_)remove_(index);}
                else if(left&&choose_)choose_(index);
            }
            return;
        }
        QWidget::mousePressEvent(event);
    }
    void keyPressEvent(QKeyEvent *event)override {
        const auto mods=event->modifiers();
        const uint32_t bits=(mods.testFlag(Qt::ShiftModifier)?1:0)|(mods.testFlag(Qt::ControlModifier)?2:0);
        int32_t delta=0;
        switch(myterm_overview_key(logicalKey(event->key(),mods.testFlag(Qt::KeypadModifier)),bits,event->key()==Qt::Key_Backtab,columns_,&delta)){
        case 1:if(close_)close_();break;
        case 2:if(choose_)choose_(selected_);break;
        case 3:{
            const int k=event->key();
            if(k==Qt::Key_Left||k==Qt::Key_Right||k==Qt::Key_Up||k==Qt::Key_Down)
                delta=myterm_ui_card_neighbor(cardGeometry_.data(),size_t(cards_.size()),size_t(std::max(0,selected_)),
                        k==Qt::Key_Left?0:k==Qt::Key_Right?1:k==Qt::Key_Up?2:3);
            if(delta)cycle(delta);break;
        }
        default:QWidget::keyPressEvent(event);return;
        }
        event->accept();
    }
private:
    template<class T>static void trimVector(std::vector<T>&v){
        if(v.capacity()>256&&v.size()<v.capacity()/4)std::vector<T>(v).swap(v);
    }
    template<class T>static void trimList(QList<T>&v){
        if(v.capacity()>256&&v.size()<v.capacity()/4)v.squeeze();
    }
    void damage(const QRegion &r){if(!r.isEmpty()){if(damage_)damage_(r);else update(r);}}
    QRect previewRect(int i)const{return cardRect(i).adjusted(1,1,-1,-1);}
    bool previewVisible(int i)const{return overview_preview::visible(viewport(),previewRect(i));}
    QRegion borderRegion(int i)const{return QRegion(cardRect(i)).subtracted(previewRect(i))+closeRect(i);}
    void setSelected(int index){if(index==selected_)return;QRegion r=borderRegion(selected_);selected_=index;ensureVisible(index);r+=borderRegion(selected_);damage(r);}
    int viewportHeight()const{return std::max(0,height()-toolbarHeight_);}
    QRect viewport()const{return QRect(0,toolbarHeight_,std::max(0,width()-scrollWidth()),viewportHeight());}
    int scrollWidth()const{return std::min(OverviewScrollStyle::extent(),std::max(0,width()/6));}
    std::pair<int,int> visibleRange()const{
        const int y=scroll_->value();const qint64 end=qint64(y)+viewportHeight();
        auto first=std::lower_bound(cards_.cbegin(),cards_.cend(),y,[](const QRect&r,int y){return r.bottom()<y;});
        auto last=std::lower_bound(first,cards_.cend(),end,[](const QRect&r,qint64 y){return r.top()<y;});
        return {int(first-cards_.cbegin()),int(last-cards_.cbegin())};
    }
    int indexAt(const QPoint &p)const{
        if(!viewport().contains(p))return -1;
        const auto [first,last]=visibleRange();
        for(int i=first;i<last;++i)if(cardRect(i).contains(p))return i;
        return -1;
    }
    void updateLive(){
        QList<QPointer<TerminalView>> next;
        if(!visualSuspended_&&isVisible()){
            const auto [first,last]=visibleRange();
            for(int i=first;i<last;++i)if(entries_[i].live&&entries_[i].view&&previewVisible(i))next.append(entries_[i].view);
        }
        for(auto &v:liveVisible_)if(v&&!next.contains(v))v->setLivePreview(false);
        for(auto &v:next)if(v&&!liveVisible_.contains(v))v->setLivePreview(true);
        liveVisible_=std::move(next);
    }
    void layoutCards(){
        // Only recompute chrome measurements on actual layout/font changes,
        // never during paint, mouse motion or scrolling.
        const QFont normal=QApplication::font();groupFont_=normal;groupFont_.setWeight(QFont::DemiBold);
        const QFontMetrics normalMetrics(normal,this),sectionMetrics(groupFont_,this);
        toolbarHeight_=std::min(std::max(28,std::clamp(normalMetrics.height(),1,4096)+8),std::max(0,height()/2));
        headerHeight_=std::min(std::clamp(sectionMetrics.height(),18,4092)+4,std::max(1,viewportHeight()));
        if(sectionMetrics.height()>headerHeight_){
            // A viewport shorter than one line of the system UI font cannot
            // display it at full scale. Fit only this heading, preserving the
            // real terminal font and tile aspect, and never clip its glyphs.
            const int desired=std::max(1,headerHeight_-2);
            int px=int(std::clamp(qint64(std::max(1,QFontInfo(groupFont_).pixelSize()))*desired/std::max(1,sectionMetrics.height()),qint64(1),qint64(desired)));
            groupFont_.setPixelSize(px);
            while(px>1&&QFontMetrics(groupFont_,this).height()>desired)groupFont_.setPixelSize(--px);
        }
        addWidth_=int(std::clamp(qint64(normalMetrics.horizontalAdvance(QStringLiteral("+  New tab")))+16,qint64(96),qint64(std::numeric_limits<int>::max())));
        cards_.clear();groupCards_.clear();const auto count=size_t(entries_.size());size_t groupCount=0;
        modelGeometry_.resize(count);cardGeometry_.resize(count);
        groupFirst_.clear();
        for(size_t i=0;i<count;++i){const auto &e=entries_[qsizetype(i)];modelGeometry_[i]={e.view?e.view->paneId():0,uint32_t(e.group),uint32_t(e.pane),0};groupCount=std::max(groupCount,size_t(e.group+1));if(e.pane==0)groupFirst_.push_back(int(i));}
        groupGeometry_.resize(groupCount);
        columns_=myterm_ui_group_cards(modelGeometry_.data(),count,viewport().width(),int(int64_t(height())*viewport().width()/std::max(1,width())),headerHeight_,cardGeometry_.data(),groupGeometry_.data(),groupCount);
        cards_.reserve(qsizetype(count));groupCards_.reserve(qsizetype(groupCount));
        int bottom=0;
        for(size_t i=0;i<count;++i){const auto &r=cardGeometry_[i];cards_.append(QRect(r.x,r.y,r.w,r.h));bottom=std::max(bottom,r.y+r.h);}
        for(size_t i=0;i<groupCount;++i){const auto &r=groupGeometry_[i];groupCards_.append(QRect(r.x,r.y,r.w,r.h));}
        trimVector(modelGeometry_);trimVector(cardGeometry_);trimVector(groupGeometry_);trimVector(groupFirst_);trimList(cards_);trimList(groupCards_);
        scroll_->setGeometry(width()-scrollWidth(),toolbarHeight_,scrollWidth(),viewportHeight());
        scroll_->setPageStep(viewportHeight());scroll_->setRange(0,std::max(0,bottom-viewportHeight()));
        scroll_->setVisible(scroll_->maximum()>0&&viewportHeight()>0&&scrollWidth()>0);
        updateLive();
    }
    std::vector<MytermUiEntry> modelGeometry_;
    std::vector<MytermUiRect> cardGeometry_,groupGeometry_;
    std::vector<bool> previewDirty_;
    std::vector<int> groupFirst_;
    QHash<uint32_t,int> index_;
    QList<QPointer<TerminalView>> liveVisible_;
    QScrollBar *scroll_;
    QList<Entry> entries_;QList<QRect> cards_,groupCards_;std::vector<MytermCell> scratch_;GraphemeViewport graphemes_;QString text_;
    std::unordered_map<uint32_t,std::unique_ptr<FrozenPreview>> frozen_;size_t frozenBytes_=0;
    static constexpr int closeSize=19;
    int toolbarHeight_=28,headerHeight_=22,addWidth_=96;
    QFont groupFont_;
    int selected_=0,hovered_=-1,closeHovered_=-1,columns_=1,renderedTiles_=0;bool addHovered_=false,visualSuspended_=false,chromeGeometryDirty_=false;
    QHash<int,std::shared_ptr<const FontSet>> fonts_;
    std::function<void(int)> choose_,remove_,cycle_;std::function<void()> close_,add_;std::function<void(const QRegion&)> damage_;
};

class TestNotificationSink final : public QDBusVirtualObject {
public:
    int received=0,capabilityQueries=0; bool correct=true;
    bool markup=false,holdCapabilities=false,switchFixture=false,rejectCapabilities=false;
    std::optional<QDBusMessage> delayedCapabilities,delayedNotice;
    QString lastCaller,lastCapabilitiesCaller;
    bool holdNotice=false;
    bool releaseNotice(const QDBusConnection &connection){
        if(!delayedNotice)return false;
        auto request=std::move(*delayedNotice);delayedNotice.reset();
        return connection.send(request.createReply(QVariant::fromValue(quint32(received))));
    }
    QStringList caps()const{
        QStringList capabilities{"actions","body"};
        if(markup)capabilities.append(QStringLiteral("body-markup"));
        return capabilities;
    }
    bool releaseCapabilities(const QDBusConnection &connection){
        if(!delayedCapabilities)return false;
        const auto request=std::move(*delayedCapabilities);delayedCapabilities.reset();
        return connection.send(request.createReply(QVariant::fromValue(caps())));
    }
    QString introspect(const QString &) const override {
        return QStringLiteral("<interface name=\"org.freedesktop.Notifications\">"
                              "<method name=\"GetCapabilities\"><arg direction=\"out\" type=\"as\"/></method>"
                              "<method name=\"Notify\"><arg direction=\"out\" type=\"u\"/></method></interface>");
    }
    bool handleMessage(const QDBusMessage &message,const QDBusConnection &connection) override {
        if(message.member()=="GetCapabilities"){
            ++capabilityQueries;lastCapabilitiesCaller=message.service();
            if(holdCapabilities){
                if(delayedCapabilities)correct=false;
                message.setDelayedReply(true);
                delayedCapabilities=message;
            }else if(rejectCapabilities)
                connection.send(message.createErrorReply(QStringLiteral("org.freedesktop.DBus.Error.UnknownMethod"),
                                                        QStringLiteral("Fixture capability query unsupported")));
            else connection.send(message.createReply(QVariant::fromValue(caps())));
            return true;
        }
        if(message.member()!="Notify")return false;
        lastCaller=message.service();
        const auto args=message.arguments();
        if(args.size()!=8 || args[0].toString()!="MyTerm" ||
           args[5].toStringList()!=QStringList{"default","Open terminal"})correct=false;
        else if(switchFixture){
            const QString expected=markup?QStringLiteral("Ready &amp; &lt;done&gt;"):QStringLiteral("Ready & <done>");
            if(args[3].toString()!="owner switch"||args[4].toString()!=expected)correct=false;
        }else if(received==0 && (args[3].toString()!="MyTerm" || args[4].toString()!="fixture-one"))correct=false;
        else if(received==1 && (args[3].toString()!="Codex <done> & ready" || args[4].toString()!="fixture-two & <done>"))correct=false;
        else if(received==2 && args[3].toString()!="fixture-three")correct=false;
        else if(received==3 && (args[3].toString()!="hidden origin" || args[4].toString()!="task done"))correct=false;
        else if(received==4 && (args[3].toString()!="old origin" || args[4].toString()!="close me"))correct=false;
        ++received;
        if(holdNotice){
            if(delayedNotice)correct=false;
            message.setDelayedReply(true);delayedNotice=message;
        }else connection.send(message.createReply(QVariant::fromValue(quint32(received))));
        return true;
    }
};

class Window final : public QMainWindow {
    struct UiDeleter {void operator()(MytermUiModel *m)const{myterm_ui_free(m);}};
public:
    void desktopThemeChanged(smallthingz::EffectiveThemeRevision change){
        if(change.paletteChanged||change.fontChanged)smallthingz::refreshTooltipPalette(QApplication::palette());
        if(change.paletteChanged||change.iconsChanged||change.fontChanged)deferChromeRefresh(change.fontChanged);
    }
    Window(QByteArray cwd, QByteArray shell, unsigned history, unsigned initialPanes,
           bool focused, QSize initialSize, unsigned fontSize, bool managedTheme)
        : model_(myterm_ui_new(fontSize)),cwd_(std::move(cwd)), shell_(std::move(shell)), history_(history) {
        setWindowTitle(QStringLiteral("MyTerm"));
        managedTheme_=managedTheme;
        notices_.live=[this](uint32_t pane){return livePane(pane)!=nullptr;};
        notices_.activate=[this](uint32_t pane,const QString &token){
            if(!livePane(pane))return;
            dispatchUi(MYTERM_UI_ACTIVATE_NOTICE_PANE,pane);
            if(!livePane(pane)||activeView()!=livePane(pane))return;
            if(isMinimized())setWindowState(windowState()&~Qt::WindowMinimized);
            show();
            if(!QGuiApplication::platformName().startsWith("wayland"))raise();
            myterm_shm::activationToken(this,token);
            activateWindow();
        };
        trimTimer_.setSingleShot(true);
        connect(&trimTimer_,&QTimer::timeout,this,[this] {
            if(!pendingDamage_.isEmpty()&&windowHandle()&&windowHandle()->isExposed())return;
            const auto left=lastFrameActivity_.isValid()?3000-lastFrameActivity_.elapsed():0;
            if(left>0){trimTimer_.start(int(left));return;}
            myterm_shm::trim(this);
            if(trimRetry_){trimRetry_=false;trimTimer_.start(400);}
        });
        setWindowFlag(Qt::FramelessWindowHint);
        tabs_ = new CurrentPageStack(this);
        tabs_->setFrameShape(QFrame::NoFrame);
        surface_=new CurrentPageStack(this);
        surface_->setFrameShape(QFrame::NoFrame);
        surface_->addWidget(tabs_);
        overview_=new Overview(surface_);
        surface_->addWidget(overview_);
        surface_->setCurrentWidget(tabs_);
        setCentralWidget(surface_);
        clipboardFocusConnection_=connect(qApp,&QApplication::focusChanged,this,[this](QWidget*,QWidget*){
            updateClipboardLease();
        });
        overview_->setCallbacks([this](int i){choosePreview(i);},[this]{hideOverview();},
            [this](int i){if(i>=0&&i<overview_->entries().size()){auto view=overview_->entries()[i].view;if(view)closePane(view);}},
            [this]{newTab(1,true);},[this](int delta){dispatchUi(MYTERM_UI_OVERVIEW_CYCLE,0,delta);},
            [this](const QRegion &r){queueDamage(overview_,r);});
        newTabAction_ = shortcut(QStringLiteral("New tab"), QKeySequence(QStringLiteral("Ctrl+Shift+T")), [this] { newTab(1, true); });
        shortcut("Close tab", QKeySequence("Ctrl+Shift+Q"), [this] {closeTab(tabs_->currentIndex());})->setAutoRepeat(false);
        shortcut("New OS window", QKeySequence("Ctrl+Shift+N"), [this] { QProcess::startDetached(QCoreApplication::applicationFilePath(), {}); });
        closeAction_ = shortcut(QStringLiteral("Close pane / tab"), QKeySequence(QStringLiteral("Ctrl+Shift+W")), [this] { closePane(); });
        closeAction_->setAutoRepeat(false);
        hSplitAction_ = shortcut(QStringLiteral("Split horizontally"), QKeySequence(QStringLiteral("Ctrl+Shift+Return")), [this] { split(Qt::Horizontal); });
        vSplitAction_ = shortcut(QStringLiteral("Split vertically"), QKeySequence(QStringLiteral("Ctrl+Alt+Return")), [this] { split(Qt::Vertical); });
        shortcut(QStringLiteral("Next tab"), QKeySequence(QStringLiteral("Ctrl+PageDown")), [this] {
            dispatchUi(MYTERM_UI_SWITCH_GROUP_DIRECT,0,1);
        });
        shortcut(QStringLiteral("Previous tab"), QKeySequence(QStringLiteral("Ctrl+PageUp")), [this] {
            dispatchUi(MYTERM_UI_SWITCH_GROUP_DIRECT,0,-1);
        });
        shortcut("Next tab (Ctrl+Tab)", QKeySequence("Ctrl+Tab"), [this] {switchGroup(1);});
        shortcut("Previous tab (Ctrl+Shift+Tab)", QKeySequence("Ctrl+Shift+Tab"), [this] {switchGroup(-1);});
        shortcut("Next pane", QKeySequence("Ctrl+Shift+]"), [this] {cyclePane(1);});
        shortcut("Previous pane", QKeySequence("Ctrl+Shift+["), [this] {cyclePane(-1);});
        for(int i=0;i<10;++i) shortcut("Focus pane",QKeySequence(QString("Ctrl+Shift+%1").arg((i+1)%10)),[this,i]{dispatchUi(MYTERM_UI_FOCUS_INDEX,0,i);});
        shortcut("Next layout",QKeySequence("Ctrl+Shift+L"),[this]{toggleZoom();});
        zoomAction_ = shortcut(QStringLiteral("Pane overview"), QKeySequence(QStringLiteral("Ctrl+Space")), [this] { toggleOverview(); });
        zoomAction_->setAutoRepeat(false);
        refreshChromeIcons();
        shortcut("Increase font size",QKeySequence("Ctrl+Shift+="),[this]{changeAllFonts(2);});
        shortcut("Increase font size (+)",QKeySequence("Ctrl+Shift++"),[this]{changeAllFonts(2);});
        shortcut("Decrease font size",QKeySequence("Ctrl+Shift+-"),[this]{changeAllFonts(-2);});
        shortcut("Reset font size",QKeySequence("Ctrl+Shift+Backspace"),[this]{changeAllFonts(0);});
        newTab(initialPanes);
        resize(initialSize);
        if (focused && initialPanes > 1) QTimer::singleShot(0, this, [this] { toggleZoom(); });
    }

    ~Window()override{
        QObject::disconnect(clipboardFocusConnection_);
        clipboardLease_.select(nullptr);
    }

    TerminalView *activeView() const {
        return paneWidget(uiState().pane);
    }
    void updateActiveTitle(){const auto *view=activeView();const QString title=view&&!view->terminalTitle().isEmpty()?view->terminalTitle():QStringLiteral("MyTerm");if(windowTitle()!=title)setWindowTitle(title);}

    static bool waitCloseRisk(TerminalView *view,uint32_t risk){
        if(!view)return false;
        QElapsedTimer timer;timer.start();
        while(timer.elapsed()<2000){
            QCoreApplication::processEvents();
            if(view->closeRisk()==risk)return true;
            QThread::msleep(5);
        }
        return false;
    }

    bool verifyKittyBindings(bool dispatchKeyEvents) {
        auto *original = activeView(); if(!original) return false;
        const int before=tabs_->count(), index=tabs_->currentIndex();
        const auto key=[&](TerminalView *target, int k, Qt::KeyboardModifiers mods) {
            if(!dispatchKeyEvents) {
                // Isolated Wayland kiosks may have no input seat. Validate the
                // registered shortcut and dispatch its action directly there.
                const QKeySequence shortcut(QKeyCombination(mods,Qt::Key(k)));
                for (auto *action:actions()) if(action->shortcut()==shortcut) { action->trigger(); return; }
                return;
            }
            QPointer<TerminalView> guard(target);
            QKeyEvent event(QEvent::KeyPress,k,mods); QApplication::sendEvent(target,&event);
            if(guard){ QKeyEvent release(QEvent::KeyRelease,k,mods); QApplication::sendEvent(guard,&release); }
        };
        const auto mod=Qt::ControlModifier|Qt::ShiftModifier;
        key(original,Qt::Key_T,mod);
        if(tabs_->count()!=before+1 || tabs_->currentIndex()!=index+1) {fprintf(stderr,"new group failed\n");return false;}
        auto *added=activeView(); if(!added || added==original) return false;
        // The real overview must include separate groups, not merely split
        // panes in the active group. Select the old group by clicking its tile.
        key(added,Qt::Key_Space,Qt::ControlModifier);
        if(surface_->currentWidget()!=overview_ || overview_->entries().size()!=totalViews())return false;
        int target=-1;
        for(int i=0;i<overview_->entries().size();++i)if(overview_->entries()[i].view==original){target=i;break;}
        if(target<0)return false;
        overview_->ensureVisible(target);
        const auto previewPixels=overview_->grab().toImage();
        if(previewPixels.isNull() || overview_->renderedTiles()!=overview_->visibleTiles())return false;
        const QPoint point=overview_->cardRect(target).center();
        QMouseEvent click(QEvent::MouseButtonPress,point,overview_->mapToGlobal(point),Qt::LeftButton,Qt::LeftButton,Qt::NoModifier);
        QApplication::sendEvent(overview_,&click);
        if(surface_->currentWidget()!=tabs_ || tabs_->currentIndex()!=index)return false;
        switchGroup(1);
        if(tabs_->currentIndex()!=index+1)return false;
        // Ctrl+Shift+Tab is delivered as either Tab or Backtab depending on
        // compositor and keymap. Exercise both direct translations.
        if(dispatchKeyEvents) {
            key(added,Qt::Key_Backtab,mod);
            if(tabs_->currentIndex()!=index) return false;
            key(activeView(),Qt::Key_Tab,Qt::ControlModifier);
        } else { switchGroup(-1);switchGroup(1); }
        if(tabs_->currentIndex()!=index+1) return false;
        if(!waitCloseRisk(added,MYTERM_CLOSE_SAFE))return false;
        key(added,Qt::Key_Q,mod);
        return tabs_->count()==before && tabs_->currentIndex()==index;
    }

    bool verifyDamageRequestCoalescing(){
        if(!wayland_||!windowHandle()||!windowHandle()->isExposed())return true;
        auto *view=activeView();if(!view)return false;
        // Scope the existing gate to one frame and verify repeated damage
        // keeps one merged entry and one outstanding native request.
        QCoreApplication::processEvents();
        if(!pendingDamage_.isEmpty()&&requestedHandle_!=windowHandle())return false;
        for(int i=0;i<1000;++i){queueDamage(view,QRegion(QRect(0,0,8+i%4,8)));queueRefresh(view);}
        const auto found=std::count_if(pendingDamage_.cbegin(),pendingDamage_.cend(),[view](const auto& e){return e.first==view;});
        const auto refreshes=std::count_if(pendingRefresh_.cbegin(),pendingRefresh_.cend(),[view](const auto& e){return e==view;});
        if(found!=1||refreshes!=1||requestedHandle_!=windowHandle())return false;
        return true;
    }

    bool verifyFrozenOverview(){
        const auto originalGroup=uiState().group;const auto before=totalViews();
        auto waitText=[](TerminalView *view,QStringView marker){
            QElapsedTimer elapsed;elapsed.start();
            while(elapsed.elapsed()<1800){QCoreApplication::processEvents();view->repaint();if(view->visibleText().contains(marker))return true;QThread::msleep(5);}
            return false;
        };
        newTab(1,true);QPointer<TerminalView> inactive=activeView();
        if(!inactive||!inactive->sendInput(QByteArray(R"(printf '\033[2J\033[H\033[?25l%s%s\033[3;1H\033_Ga=T,t=d,f=32,s=1,v=1,i=73,c=2,r=2,C=1,q=2;/wAA/w==\033\\' FROZEN_ OLD)")+ "\n") ||
           !waitText(inactive,u"FROZEN_OLD"))return false;
        {QElapsedTimer imageWait;imageWait.start();while(!inactive->visualHasImages()&&imageWait.elapsed()<1200){
            QCoreApplication::processEvents();inactive->repaint();QThread::msleep(5);
        }if(!inactive->visualHasImages())return false;}
        newTab(1,true);QPointer<TerminalView> active=activeView();
        if(!active||!active->sendInput("printf '\\033[2J\\033[H\\033[?25l%s%s' ACTIVE_ OLD\n")||!waitText(active,u"ACTIVE_OLD"))return false;
        toggleOverview();const auto find=[&](TerminalView*view){for(int i=0;i<overview_->entries().size();++i)if(overview_->entries()[i].view==view)return i;return -1;};
        const int frozenIndex=find(inactive),liveIndex=find(active);
        if(frozenIndex<0||liveIndex<0||!overview_->verifyZeroPadding())return false;
        const auto first=overview_->grab().toImage();
        if(first.isNull()||!overview_->isFrozen(frozenIndex)||overview_->isFrozen(liveIndex)||
            !overview_->snapshotText(frozenIndex,u"FROZEN_OLD")||!overview_->frozenHasImage(frozenIndex))return false;
        const auto frozenRect=overview_->cardRect(frozenIndex),activeRect=overview_->cardRect(liveIndex);
        const auto frozenPixels=first.copy(frozenRect),activePixels=first.copy(activeRect);
        const size_t retained=overview_->frozenBytes();
        if(!retained||retained>8*1024*1024)return false;
        if(!inactive->sendInput(QByteArray(R"(printf '\033[2J\033[H%s%s\033[3;1H\033_Ga=T,t=d,f=32,s=1,v=1,i=73,c=2,r=2,C=1,q=2;AP8A/w==\033\\' FROZEN_ NEW)")+ "\n")||
            !active->sendInput("printf '\\033[2J\\033[H%s%s' ACTIVE_ NEW\n"))return false;
        bool liveChanged=false;QElapsedTimer wait;wait.start();
        while(wait.elapsed()<1800){QCoreApplication::processEvents();const auto next=overview_->grab().toImage();
            if(next.copy(frozenRect)!=frozenPixels)return false;
            if(next.copy(activeRect)!=activePixels){liveChanged=true;break;}
            QThread::msleep(5);
        }
        if(!liveChanged||overview_->frozenBytes()!=retained||!overview_->snapshotText(frozenIndex,u"FROZEN_OLD")||
            overview_->snapshotText(frozenIndex,u"FROZEN_NEW"))return false;
        // The whole window is now unexposed. Its overview must not pin
        // inactive visual copies even though Ctrl+Space remains selected.
        setVisualSuspended(true);
        if(overview_->frozenBytes()!=0||overview_->frozenCells()!=0||overview_->isFrozen(frozenIndex))return false;
        if(!inactive->sendInput("printf '\\033[2J\\033[H%s%s' FROZEN_ HIDDEN\n"))return false;
        QCoreApplication::processEvents();overview_->grab();
        if(overview_->frozenBytes()!=0||overview_->frozenCells()!=0)return false;
        setVisualSuspended(false);
        if(surface_->currentWidget()!=overview_||overview_->grab().isNull()||
           !overview_->isFrozen(frozenIndex)||overview_->frozenBytes()==0)return false;
        // Selecting the inactive preview drops all frozen data and shows
        // the current PTY state, including output produced while hidden.
        choosePreview(frozenIndex);
        if(surface_->currentWidget()!=tabs_||overview_->frozenCells()!=0||activeView()!=inactive||
            !waitText(inactive,u"FROZEN_HIDDEN"))return false;
        if(!waitCloseRisk(inactive,MYTERM_CLOSE_SAFE)||!waitCloseRisk(active,MYTERM_CLOSE_SAFE))return false;
        closePane(inactive);if(active&&!active->retired())closePane(active);
        dispatchUi(MYTERM_UI_SELECT_GROUP,originalGroup);
        fprintf(stderr,"Overview compact groups live/frozen PTY, Kitty placeholder, cache release PASS (retained=%zu bytes)\n",retained);
        return totalViews()==before;
    }

    bool verifyHiddenVisualResume(){
        auto*view=activeView();if(!view||!view->ready()||!view->visualCells())return false;
        setVisualSuspended(true);
        if(!view->visualSuspended()||view->visualCells()!=0||view->fontIdentity()!=nullptr||!pendingDamage_.isEmpty()||!pendingRefresh_.isEmpty())return false;
        if(!view->sendInput("printf '\\033[2J\\033[H%s%s' HIDDEN_ MARKER\n"))return false;
        QElapsedTimer wait;wait.start();
        while(wait.elapsed()<160){QCoreApplication::processEvents();QThread::msleep(5);}
        if(view->visualCells()!=0||!pendingDamage_.isEmpty()||!pendingRefresh_.isEmpty())return false;
        setVisualSuspended(false);
        wait.restart();
        while(wait.elapsed()<1800&&!view->visibleText().contains(u"HIDDEN_MARKER")){QCoreApplication::processEvents();view->repaint();QThread::msleep(5);}
        if(view->visualSuspended()||!view->fontIdentity()||!view->visibleText().contains(u"HIDDEN_MARKER"))return false;
        // Also exercise actual QWidget hide/show (not just the admission
        // model). Native Wayland xdg-suspended is qualified separately.
        hide();QCoreApplication::processEvents();
        if(!view->visualSuspended()||view->visualCells()!=0||!view->sendInput("printf '\\033[2J\\033[H%s%s' REMAP_ MARKER\n"))return false;
        wait.restart();while(wait.elapsed()<120){QCoreApplication::processEvents();QThread::msleep(5);}
        if(view->visualCells()!=0)return false;
        show();wait.restart();
        while(wait.elapsed()<1800&&!view->visibleText().contains(u"REMAP_MARKER")){QCoreApplication::processEvents();view->repaint();QThread::msleep(5);}
        const bool ok=!view->visualSuspended()&&view->fontIdentity()!=nullptr&&view->visibleText().contains(u"REMAP_MARKER");
        if(ok)fprintf(stderr,"Unexposed visual release, actual hide/show, hidden PTY continuation, resume current snapshot PASS\n");
        return ok;
    }

    // Test-only: real live application palette/style notifications must
    // repaint native chrome without recoloring terminal content or changing
    // the active pane/selection. No theme polling or private Qt API.
    bool verifyOverviewScrollStyle(){
        // Real QScrollBar input and rendered pixels for both orientations;
        // no terminal PTY/model allocation or simulated slider math.
        for(auto orientation:{Qt::Vertical,Qt::Horizontal}){
            QScrollBar bar(orientation);auto *style=new OverviewScrollStyle;style->setParent(&bar);bar.setStyle(style);
            const bool vertical=orientation==Qt::Vertical;bar.resize(vertical?QSize(6,180):QSize(180,6));bar.setRange(-10,990);bar.setPageStep(100);bar.setValue(-10);bar.show();QCoreApplication::processEvents();
            const auto option=[&]{QStyleOptionSlider o;o.initFrom(&bar);o.rect=bar.rect();o.orientation=orientation;o.minimum=bar.minimum();o.maximum=bar.maximum();o.pageStep=bar.pageStep();o.sliderValue=bar.value();o.sliderPosition=bar.sliderPosition();o.upsideDown=bar.invertedAppearance();o.subControls=QStyle::SC_All;return o;};
            const auto part=[&](QStyle::SubControl sub){auto o=option();return style->subControlRect(QStyle::CC_ScrollBar,&o,sub,&bar);};
            if(style->pixelMetric(QStyle::PM_ScrollBarExtent,nullptr,&bar)!=6||part(QStyle::SC_ScrollBarGroove)!=bar.rect()||
               !part(QStyle::SC_ScrollBarAddLine).isEmpty()||!part(QStyle::SC_ScrollBarSubLine).isEmpty())return false;
            // Extreme dimensions still produce bounded geometry, and a
            // range-free bar has one full-size thumb (painted track only).
            {
                auto tiny=option();tiny.rect=vertical?QRect(0,0,1,5):QRect(0,0,5,1);
                const auto shortThumb=style->subControlRect(QStyle::CC_ScrollBar,&tiny,QStyle::SC_ScrollBarSlider,&bar);
                if(shortThumb!=tiny.rect)return false;
                tiny.rect=QRect();
                if(!style->subControlRect(QStyle::CC_ScrollBar,&tiny,QStyle::SC_ScrollBarSlider,&bar).isEmpty())return false;
                auto empty=option();empty.maximum=empty.minimum;empty.sliderPosition=empty.minimum;
                if(style->subControlRect(QStyle::CC_ScrollBar,&empty,QStyle::SC_ScrollBarSlider,&bar)!=bar.rect())return false;
            }
            const auto begin=part(QStyle::SC_ScrollBarSlider).center(); const auto end=bar.rect().center();
            auto send=[&](QEvent::Type type,QPoint pos,Qt::MouseButton button,Qt::MouseButtons buttons){
                QMouseEvent e(type,QPointF(pos),QPointF(bar.mapToGlobal(pos)),button,buttons,Qt::NoModifier);QApplication::sendEvent(&bar,&e);
            };
            send(QEvent::MouseButtonPress,begin,Qt::LeftButton,Qt::LeftButton);
            if(!bar.isSliderDown())return false;
            send(QEvent::MouseMove,end,Qt::NoButton,Qt::LeftButton);
            send(QEvent::MouseButtonRelease,end,Qt::LeftButton,Qt::NoButton);
            if(bar.isSliderDown()||bar.value()<=bar.minimum())return false;
            bar.setInvertedAppearance(true);bar.setValue(bar.minimum());
            const auto thumb=part(QStyle::SC_ScrollBarSlider);
            if((vertical?thumb.bottom():thumb.right())!=(vertical?bar.rect().bottom():bar.rect().right()))return false;
            bar.setLayoutDirection(Qt::RightToLeft);
            for(bool dark:{false,true}){
                auto o=option();o.state=QStyle::State_Enabled;o.palette.setColor(QPalette::Window,dark?QColor(25,26,27):QColor(245,246,247));o.palette.setColor(QPalette::Text,dark?QColor(245,246,247):QColor(25,26,27));o.palette.setColor(QPalette::Mid,QColor(120,130,140));
                const qreal dpr=bar.devicePixelRatioF();QImage image(bar.size()*dpr,QImage::Format_ARGB32_Premultiplied);image.setDevicePixelRatio(dpr);image.fill(Qt::transparent);
                {QPainter p(&image);style->drawComplexControl(QStyle::CC_ScrollBar,&o,&p,&bar);}
                const auto center=thumb.center();const QPoint c(qBound(0,int((center.x()+.5)*dpr),image.width()-1),qBound(0,int((center.y()+.5)*dpr),image.height()-1));
                const auto a=vertical?image.pixelColor(0,c.y()):image.pixelColor(c.x(),0),b=vertical?image.pixelColor(image.width()-1,c.y()):image.pixelColor(c.x(),image.height()-1);
                if(a==b||a==o.palette.color(QPalette::Window)||b==o.palette.color(QPalette::Window))return false;
            }
        }
        fprintf(stderr,"Overview scrollbar 6px native drag, inverted layout and live-palette glossy pixels PASS\n");return true;
    }
    bool verifyLiveTheme(){
        if(!verifyConfiguredIconTheme()||!verifyOverviewScrollStyle())return false;
        auto *view=activeView();if(!view||!view->ready())return false;
        const auto saved=QApplication::palette();
        const QString initialStyle=QApplication::style()->objectName();
        const QSize terminalSize=view->size();
        auto paletteFor=[&](QColor window,QColor button,QColor highlight){
            auto p=saved;p.setColor(QPalette::Window,window);p.setColor(QPalette::Button,button);
            p.setColor(QPalette::Highlight,highlight);p.setColor(QPalette::WindowText,QColor(240,241,242));
            p.setColor(QPalette::ButtonText,QColor(250,251,252));p.setColor(QPalette::HighlightedText,QColor(17,18,19));
            p.setColor(QPalette::Inactive,QPalette::Window,window.darker(108));
            return p;
        };
        auto sample=[](const QImage &image,QPoint p){
            const auto scale=image.devicePixelRatio();
            return image.pixelColor(qBound(0,qRound(p.x()*scale),image.width()-1),
                                    qBound(0,qRound(p.y()*scale),image.height()-1));
        };
        const auto first=paletteFor(QColor(17,87,111),QColor(50,100,150),QColor(190,55,84));
        const auto second=paletteFor(QColor(190,200,210),QColor(65,115,85),QColor(65,45,190));
        auto settleChrome=[&]{
            for(unsigned i=0;i<4;++i){QCoreApplication::processEvents();if(!chromeRefreshPending_)break;}
        };
        const bool ok=[&]{
            toggleOverview();if(surface_->currentWidget()!=overview_)return false;
            QEvent leave(QEvent::Leave);QApplication::sendEvent(overview_,&leave);
            const auto selected=overview_->selected();
            if(selected<0||selected>=overview_->entries().size())return false;
            overview_->ensureVisible(selected);
            const auto card=overview_->cardRect(selected);
            if(card.isEmpty()||!overview_->rect().contains(card.topLeft()))return false;
            auto check=[&](const QPalette &p){
                QApplication::setPalette(p);settleChrome();
                const auto tooltip=QToolTip::palette();
                for(auto group:{QPalette::Active,QPalette::Inactive,QPalette::Disabled}){
                    const auto actualTip=tooltip.color(group,QPalette::ToolTipBase), expectedTip=chromeSurface(p,group);
                    if(qMax(qAbs(actualTip.red()-expectedTip.red()),qMax(qAbs(actualTip.green()-expectedTip.green()),qAbs(actualTip.blue()-expectedTip.blue())))>1||
                       tooltip.color(group,QPalette::ToolTipText)!=p.color(group,QPalette::WindowText))return false;
                }
                overview_->repaint();const auto image=overview_->grab().toImage();
                if(image.isNull()||chromeRefreshPending_)return false;
                const auto title=overview_->groupTitleRect(overview_->entries()[selected].group);
                const bool titleVisible=overview_->rect().contains(title.bottomRight())&&title.top()>=overview_->addRect().bottom()+1;
                const auto raised=chromeSurface(p,overview_->isActiveWindow()?QPalette::Active:QPalette::Inactive);
                return sample(image,QPoint(1,1))==raised
                    &&(!titleVisible||sample(image,title.bottomRight())==raised)
                    && sample(image,overview_->addRect().topLeft()+QPoint(2,2))==raised
                    && sample(image,overview_->cardRect(selected).topLeft())==p.color(QPalette::Highlight)
                    && overview_->cardRect(selected)==card&&activeView()==view;
            };
            if(!check(first)||!check(second)||QApplication::style()->objectName()!=initialStyle)return false;
            // Switch a real Qt style when two installed styles are available.
            // The test restores the original style before exiting.
            const auto styles=QStyleFactory::keys();
            const auto original=std::find_if(styles.begin(),styles.end(),[&](const QString& x){return x.compare(initialStyle,Qt::CaseInsensitive)==0;});
            const auto alternative=std::find_if(styles.begin(),styles.end(),[&](const QString& x){return x.compare(initialStyle,Qt::CaseInsensitive)!=0;});
            if(original!=styles.end()&&alternative!=styles.end()){
                if(QApplication::setStyle(*alternative)==nullptr)return false;
                settleChrome();
                const bool switched=!chromeRefreshPending_&&!newTabAction_->icon().isNull()
                    &&overview_->selected()==selected&&activeView()==view;
                if(QApplication::setStyle(*original)==nullptr)return false;
                settleChrome();if(!switched)return false;
            }
            // Actual Qt geometry with a large system UI font. Restoring the
            // original size/font is mandatory even when an assertion fails.
            const QFont originalFont=QApplication::font();
            const QSize originalSize=size();
            QFont large=originalFont;large.setPixelSize(36);
            QApplication::setFont(large);settleChrome();
            bool scaled=true;
            for(const QSize target:{QSize(240,100),QSize(160,36),originalSize}){
                resize(target);settleChrome();overview_->ensureVisible(selected);
                if(size()!=target||overview_->grab().isNull()||!overview_->verifyAdaptiveChrome()){
                    scaled=false;break;
                }
            }
            resize(originalSize);settleChrome();hideOverview();settleChrome();
            const bool menuRows=scaled&&verifyMenuRowsFit();
            QApplication::setFont(originalFont);resize(originalSize);settleChrome();
            if(!scaled||!menuRows)return false;
            fprintf(stderr,"MyTerm adaptive overview 36px font, short viewport, visible selection and native menu rows PASS\n");
            view->repaint();
            const auto image=view->grab().toImage();
            return activeView()==view&&view->size()==terminalSize&&!image.isNull()
                &&image.pixelColor(image.width()-1,image.height()-1)==Qt::black
                &&verifyLiveMenuSurface(first,second);
        }();
        if(surface_->currentWidget()==overview_)hideOverview();
        QApplication::setPalette(saved);settleChrome();
        if(ok)fprintf(stderr,"MyTerm live palette/style chrome and pure black terminal PASS (style=%s)\n",qPrintable(initialStyle));
        return ok;
    }

    bool verifyMenuRowsFit(){
        auto *view=activeView();if(!view)return false;
        bool checked=false,ok=false;
        QTimer timer;timer.setSingleShot(true);
        connect(&timer,&QTimer::timeout,&timer,[&]{
            auto *menu=findChild<QMenu*>(QStringLiteral("terminalContextMenu"));
            if(!menu)return;
            checked=true;ok=true;QRegion occupied;
            const QFontMetrics metrics(menu->font(),menu);
            const int icon=menu->style()->pixelMetric(QStyle::PM_SmallIconSize,nullptr,menu);
            for(auto *action:menu->actions())if(!action->isSeparator()){
                const auto row=menu->actionGeometry(action);
                ok=ok&&row.height()>=metrics.height()&&row.width()>=metrics.horizontalAdvance(action->text().section('\t',0,0))+icon&&!occupied.intersects(row);
                occupied+=row;
            }
            menu->close();
        });timer.start(0);
        QContextMenuEvent event(QContextMenuEvent::Keyboard,QPoint(4,4),view->mapToGlobal(QPoint(4,4)));
        QApplication::sendEvent(view,&event);
        return checked&&ok;
    }

    bool verifyLiveMenuSurface(const QPalette &first,const QPalette &second){
        auto *view=activeView();if(!view)return false;
        bool checked=false,ok=false;
        QTimer timer;timer.setSingleShot(true);
        connect(&timer,&QTimer::timeout,&timer,[&]{
            auto *menu=findChild<QMenu*>(QStringLiteral("terminalContextMenu"));
            if(!menu)return;
            checked=true;
            auto measure=[&](const QPalette &p)->std::optional<QColor>{
                QApplication::setPalette(p);
                // The popup and real owning Window each coalesce platform
                // palette/style changes. A single nested processEvents call
                // can run a palette event which posts the actual refresh for
                // the following event cycle. Settle only that bounded work;
                // a stale application, owner or popup still fails the gate.
                bool converged=false;
                auto *popup=static_cast<TerminalContextMenu*>(menu);
                auto group=QPalette::Active;
                QColor expected;
                for(int cycle=1;cycle<=6;++cycle){
                    QCoreApplication::processEvents();
                    if(!menu->isVisible()||menu->actions().isEmpty())return {};
                    group=menu->isActiveWindow()?QPalette::Active:QPalette::Inactive;
                    expected=chromeSurface(p,group);
                    const auto appRole=QApplication::palette().color(group,QPalette::Window);
                    const auto ownerRole=palette().color(group,QPalette::Window);
                    const auto menuRole=menu->palette().color(group,QPalette::Window);
                    fprintf(stderr,"Context menu transition cycle=%d app=%s owner=%s popup=%s expected=%s pending=%d/%d\n",
                        cycle,qPrintable(appRole.name()),qPrintable(ownerRole.name()),qPrintable(menuRole.name()),qPrintable(expected.name()),int(chromeRefreshPending_),int(popup->chromeRefreshPending()));
                    if(appRole==p.color(group,QPalette::Window)&&ownerRole==appRole&&menuRole==expected&&
                        !chromeRefreshPending_&&!popup->chromeRefreshPending()){converged=true;break;}
                }
                if(!converged){fprintf(stderr,"Context menu palette failed bounded event convergence\n");return {};}
                menu->setActiveAction(nullptr);menu->repaint();
                const auto image=menu->grab().toImage();
                const auto action=menu->actionGeometry(menu->actions().front());
                if(image.isNull()||action.width()<20||action.height()<QFontMetrics(menu->font()).height())return {};
                // Count the exact role color over the actual row interior.
                // Text/icons remain unconstrained, but the solid theme
                // background must occupy a strict majority. A stale palette
                // or transparent row cannot pass by a lucky single sample.
                auto majority=[&](const QImage &img,const QColor &color){
                    const auto dpr=img.devicePixelRatio();
                    const QRect interior=action.adjusted(1,1,-1,-1);
                    const QRect pixels(QPoint(qCeil(interior.left()*dpr),qCeil(interior.top()*dpr)),
                        QPoint(qFloor((interior.right()+1)*dpr)-1,qFloor((interior.bottom()+1)*dpr)-1));
                    const QRect area=pixels.intersected(img.rect());
                    int64_t count=0,total=0;
                    for(int y=area.top();y<=area.bottom();++y)for(int x=area.left();x<=area.right();++x){
                        ++total;if(img.pixelColor(x,y)==color)++count;
                    }
                    if(total==0||count*2<=total){
                        const auto actual=area.isEmpty()?QColor():img.pixelColor(area.bottomRight());
                        fprintf(stderr,"Context menu row color mismatch: expected %s, observed edge %s, %lld/%lld matching pixels\n",
                            qPrintable(color.name()),qPrintable(actual.name()),static_cast<long long>(count),static_cast<long long>(total));
                        return false;
                    }
                    return true;
                };
                if(!majority(image,expected))return {};
                const auto current=contextMenuPalette();
                // Verify the real menu's current role values independently
                // from its raster output: neither alone proves refresh.
                if(menu->palette().color(group,QPalette::Window)!=current.color(group,QPalette::Window))return {};
                menu->setActiveAction(menu->actions().front());menu->repaint();
                const auto highlighted=menu->grab().toImage();
                if(highlighted.isNull())return {};
                const auto selected=current.color(group,QPalette::Highlight);
                const auto dpr=highlighted.devicePixelRatio();
                const auto edge=highlighted.pixelColor(qBound(0,qRound((action.left()+1)*dpr),highlighted.width()-1),qBound(0,qRound((action.top()+1)*dpr),highlighted.height()-1));
                if(edge!=selected||!majority(highlighted,selected))return {};
                return expected;
            };
            const auto a=measure(first),b=measure(second);
            ok=a&&b&&(std::abs(a->red()-b->red())+std::abs(a->green()-b->green())+std::abs(a->blue()-b->blue())>100);
            menu->close();
        });timer.start(0);
        QContextMenuEvent event(QContextMenuEvent::Keyboard,QPoint(4,4),view->mapToGlobal(QPoint(4,4)));
        QApplication::sendEvent(view,&event);
        return checked&&ok;
    }

    bool verifyConfiguredIconTheme(){
        // The normal --theme-test is read-only. The package fixture opts in
        // with an exact, freshly created private configuration directory.
        const auto configDir=QStandardPaths::writableLocation(QStandardPaths::GenericConfigLocation);
        const auto privateDir=qEnvironmentVariable("MYTERM_PRIVATE_ICON_CONFIG");
        if(privateDir.isEmpty())return true;
        if(privateDir!=configDir||privateDir!=qEnvironmentVariable("XDG_CONFIG_HOME")||!managedTheme_)return false;
        const auto config=QDir(configDir).filePath("kdeglobals");
        if(QFileInfo::exists(config))return false;
        const auto native=QIcon::themeName();const auto palette=QApplication::palette();
        const auto root=QDir(QStandardPaths::writableLocation(QStandardPaths::GenericDataLocation)).filePath("icons");
        const QString a="myterm-private-icon-a",b="myterm-private-icon-b";
        auto make=[&](const QString &name,const QColor &color){
            const auto base=QDir(root).filePath(name);
            if(!QDir().mkpath(base+"/16x16/actions"))return false;
            QFile index(base+"/index.theme");
            if(!index.open(QIODevice::WriteOnly)||index.write("[Icon Theme]\nName="+name.toUtf8()+"\nDirectories=16x16/actions\n[16x16/actions]\nSize=16\nType=Fixed\nContext=Actions\n")<0)return false;
            index.close();QPixmap glyph(16,16);glyph.fill(color);
            return glyph.save(base+"/16x16/actions/tab-new.png","PNG");
        };
        if(!make(a,Qt::red)||!make(b,Qt::green))return false;
        auto write=[&](const QString &name){
            QSaveFile output(config);
            const auto data="[Icons]\nTheme="+name.toUtf8()+"\n";
            return output.open(QIODevice::WriteOnly)&&output.write(data)==data.size()&&output.commit();
        };
        auto await=[&](const QString &theme,const QColor &expected){
            QElapsedTimer clock;clock.start();
            while(clock.elapsed()<1800){
                QCoreApplication::processEvents();
                if(QIcon::themeName()==theme&&!chromeRefreshPending_){
                    if(!expected.isValid())return true;
                    const auto pm=newTabAction_->icon().pixmap(16,16).toImage();
                    if(!pm.isNull()&&pm.pixelColor(pm.width()/2,pm.height()/2)==expected)return true;
                }
                QThread::msleep(5);
            }
            return false;
        };
        const bool ok=write(a)&&await(a,Qt::red)&&write(b)&&await(b,Qt::green)&&
            write("../invalid-theme")&&await(native,{})&&QIcon::themeSearchPaths().contains(root)&&
            write(a)&&await(a,Qt::red)&&QFile::remove(config)&&await(native,{})&&
            QIcon::themeSearchPaths().contains(root)&&QApplication::palette()==palette;
        // Opt in with generic MyWM environment in this already private
        // fixture; test the same watched system palette transitions.
        if(ok&&smallthingz::SystemPalette::needsKdeFallback()){
            auto scheme=[](bool dark){
        const QByteArray window=dark?"29,32,35":"228,231,233",view=dark?"18,20,22":"246,248,250",button=dark?"37,41,44":"216,220,223",ink=dark?"243,241,239":"26,29,31";
        return QByteArray("[Icons]\nTheme=breeze-dark\n[Colors:Window]\nBackgroundNormal=")+window+"\nForegroundNormal="+ink+
            "\n[Colors:View]\nBackgroundNormal="+view+"\nForegroundNormal="+ink+
            "\n[Colors:Button]\nBackgroundNormal="+button+"\nForegroundNormal="+ink+
            "\n[Colors:Selection]\nBackgroundNormal=42,110,168\nForegroundNormal=251,252,253\n";
    };
            auto setScheme=[&](bool dark){QSaveFile output(config);const auto bytes=scheme(dark);return output.open(QIODevice::WriteOnly)&&output.write(bytes)==bytes.size()&&output.commit();};
            auto awaitPalette=[&](bool dark){
                QElapsedTimer elapsed;elapsed.start();
                const auto expected=dark?QColor(29,32,35):QColor(228,231,233),base=dark?QColor(18,20,22):QColor(246,248,250),ink=dark?QColor(243,241,239):QColor(26,29,31);
                const QString icon=dark?"breeze-dark":"breeze";
                const bool available=QFileInfo("/usr/share/icons/"+icon+"/index.theme").isFile();
                while(elapsed.elapsed()<1800){
                    QCoreApplication::processEvents();
                    const auto p=qApp->palette();
                    if(!chromeRefreshPending_&&p.color(QPalette::Window)==expected&&p.color(QPalette::Base)==base&&p.color(QPalette::WindowText)==ink&&(!available||QIcon::themeName()==icon))return true;
                    QThread::msleep(5);
                }
                return false;
            };
            if(!setScheme(true)||!awaitPalette(true)||!setScheme(false)||!awaitPalette(false)||!QFile::remove(config)||!await(native,{})||qApp->palette()!=palette)return false;
            fprintf(stderr,"SYSTEM_PALETTE PASS MyTerm generic MyWM dark/light and native restoration\n");
        }
        if(ok)fprintf(stderr,"MyTerm live configured icon theme, atomic replace and invalid/delete fallback PASS\n");
        return ok;
    }

    bool verifyMenuIcons(){
        auto *view=activeView();if(!view)return false;
        bool checked=false,ok=false;
        QTimer timer;timer.setSingleShot(true);
        connect(&timer,&QTimer::timeout,&timer,[&]{
            auto *menu=findChild<QMenu*>(QStringLiteral("terminalContextMenu"));
            if(!menu)return;
            checked=true;ok=true;int n=0;
            const auto expectedPalette=contextMenuPalette();
            for(auto group:{QPalette::Active,QPalette::Inactive,QPalette::Disabled})
                for(auto role:{QPalette::Window,QPalette::Base,QPalette::Button})
                    ok&=menu->palette().color(group,role)==expectedPalette.color(group,role);
            const auto expected=qEnvironmentVariable("MYTERM_EXPECT_ICON_THEME");
            const std::array<QString,7> names{"edit-copy","edit-paste","tab-new","view-split-left-right","view-split-top-bottom","view-grid","window-close"};
            for(auto *a:menu->actions())if(!a->isSeparator()){
                ok&=!a->icon().isNull()&&a->isIconVisibleInMenu();
                if(!expected.isEmpty()&&n<int(names.size())){
                    const auto native=QIcon::fromTheme(names[size_t(n)]);
                    const auto size=menu->style()->pixelMetric(QStyle::PM_SmallIconSize,nullptr,menu);
                    const auto dpr=menu->devicePixelRatioF();
                    ok&=!native.isNull()&&a->icon().pixmap(QSize(size,size),dpr).toImage()==native.pixmap(QSize(size,size),dpr).toImage();
                }
                ++n;
            }
            ok&=n==7;if(!expected.isEmpty())ok&=QIcon::themeName()==expected;menu->close();
        });timer.start(0);
        QContextMenuEvent event(QContextMenuEvent::Keyboard,QPoint(4,4),view->mapToGlobal(QPoint(4,4)));
        QApplication::sendEvent(view,&event);
        QCoreApplication::processEvents();
        if(checked&&ok)fprintf(stderr,"Native context menu action icons PASS\n");
        return checked&&ok;
    }

    bool verifyOverviewActions(){
        const int original=tabs_->currentIndex(),before=tabs_->count();
        auto *originalView=activeView(); const unsigned total=totalViews();
        auto click=[&](QPoint pt,Qt::MouseButton button){
            QMouseEvent e(QEvent::MouseButtonPress,pt,overview_->mapToGlobal(pt),button,button,Qt::NoModifier);
            QApplication::sendEvent(overview_,&e);
        };
        auto find=[&](TerminalView *v){for(int i=0;i<overview_->entries().size();++i)if(overview_->entries()[i].view==v)return i;return -1;};
        toggleOverview();
        if(surface_->currentWidget()!=overview_||!overview_->verifyZeroPadding())return false;
        // Hovering a card must not make its separate close hit target hot.
        // The existing damage check confirms this does not require preview renders.
        const auto originalIndex=find(originalView);
        if(originalIndex<0)return false;
        overview_->ensureVisible(originalIndex);
        const auto close=overview_->closeRect(originalIndex);
        if(!close.isEmpty()){
            auto move=[&](QPoint p){QMouseEvent e(QEvent::MouseMove,p,overview_->mapToGlobal(p),Qt::NoButton,Qt::NoButton,Qt::NoModifier);QApplication::sendEvent(overview_,&e);};
            auto sample=[&](){const auto image=overview_->grab().toImage();const qreal dpr=image.devicePixelRatio();return image.pixelColor(qRound((close.left()+1)*dpr),qRound((close.top()+1)*dpr));};
            move(overview_->cardRect(originalIndex).center());
            const auto idle=sample();
            move(close.center());
            const auto hot=sample();
            if(idle==hot)return false;
        }
        click(overview_->addRect().center(),Qt::LeftButton);
        if(surface_->currentWidget()!=tabs_||tabs_->count()!=before+1||totalViews()!=total+1)return false;
        auto *added=activeView();
        split(Qt::Vertical);
        if(totalViews()!=total+2)return false;
        // A headless Wayland kiosk may have no keyboard seat, so
        // QApplication::focusWidget() need not track the newly created pane.
        auto views=currentViews();auto *splitView=views.value(0)==added?views.value(1):views.value(0);
        if(!splitView||splitView==added)return false;
        dispatchUi(MYTERM_UI_SELECT_GROUP,myterm_ui_group_id(model_.get(),uint32_t(original)),0); originalView->setFocus();
        toggleOverview();
        int i=find(splitView);if(i<0)return false;
        if(!waitCloseRisk(splitView,MYTERM_CLOSE_SAFE)||!waitCloseRisk(added,MYTERM_CLOSE_SAFE))return false;
        overview_->ensureVisible(i);click(overview_->cardRect(i).center(),Qt::MiddleButton);
        if(surface_->currentWidget()!=overview_||totalViews()!=total+1||find(splitView)>=0||find(originalView)<0||find(added)<0||!overview_->verifyZeroPadding())return false;
        i=find(added);overview_->ensureVisible(i);click(overview_->closeRect(i).center(),Qt::LeftButton);
        if(surface_->currentWidget()!=overview_||tabs_->count()!=before||totalViews()!=total||find(added)>=0||!overview_->verifyZeroPadding())return false;
        hideOverview();
        return overview_->releasedGeometry()&&surface_->currentWidget()==tabs_&&tabs_->currentIndex()==original&&activeView()==originalView;
    }

    static bool finishTestShell(TerminalView *view,bool history=false) {
        if(!view)return false;
        QByteArray command;
        if(history)command="n=0; while [ \"$n\" -lt 100 ]; do printf 'exit history %s\\n' \"$n\"; n=$((n+1)); done; printf '\\033[?1003h\\033[?1006h'; ";
        command+="printf '%s%s\\n' MYTERM_EXIT_ MARKER; exit 17\n";
        if(!view->sendInput(command))return false;
        QElapsedTimer elapsed;elapsed.start();
        while(!view->exited() && elapsed.elapsed()<2000) {
            QApplication::processEvents();view->repaint();QThread::msleep(5);
        }
        return view->exited() && view->exitCode()==17 && view->visibleText().contains("MYTERM_EXIT_MARKER");
    }

    bool verifyLastExitedSession() {
        if(tabs_->count()!=1 || currentViews().size()!=1)return true;
        auto *view=currentViews().front();
        if(!finishTestShell(view) || !isVisible())return false;
        QKeyEvent enter(QEvent::KeyPress,Qt::Key_Return,Qt::NoModifier);
        QApplication::sendEvent(view,&enter);
        return !isVisible() && tabs_->count()==0;
    }

    static bool verifyNotificationReceiptBounds(){
        NotificationRoutes routes;
        for(uint i=1;i<=300;++i)routes.remember(i,i+1000);
        if(routes.size()!=NotificationRoutes::limit||routes.take(1))return false;
        routes.token(300,QString(4097,'x'));routes.token(299,"trusted-token");
        auto newest=routes.take(300),tokened=routes.take(299);
        if(!newest||newest->pane!=1300||!newest->token.isEmpty()||
           !tokened||tokened->token!="trusted-token"||routes.take(299))return false;
        routes.forget(1298);if(routes.take(298))return false;
        routes.close(297);if(routes.take(297))return false;
        routes.reset();return routes.size()==0&&!routes.take(296);
    }
    bool verifyNotificationActions(TestNotificationSink &sink,const QDBusConnection &serviceBus){
        newTab(1,true);auto *origin=activeView();if(!origin)return false;
        const auto originId=origin->paneId();
        newTab(1,true);auto *other=activeView();if(!other||other==origin)return false;
        const auto wait=[&](auto condition){
            QElapsedTimer timer;timer.start();
            while(timer.elapsed()<1800){
                QCoreApplication::processEvents();
                if(condition())return true;
                QThread::msleep(5);
            }
            return false;
        };
        const auto sendAction=[](uint id,const QDBusConnection &bus){
            auto msg=QDBusMessage::createSignal("/org/freedesktop/Notifications",
                "org.freedesktop.Notifications","ActionInvoked");
            msg.setArguments({QVariant::fromValue(id),QString("default")});
            return bus.send(msg);
        };
        const int before=sink.received;
        // Hidden origin must still deliver text and clicking while overview is
        // visible must select precisely the same pane, not a newly launched tab.
        if(!origin->sendInput("printf '\\033]777;notify;hidden origin;task done\\007'\n")
           ||!wait([&]{return sink.received==before+1;}))return false;
        // The reply and its asynchronous watcher are delivered before click.
        QCoreApplication::processEvents();
        toggleOverview();
        const QString spoofName="myterm-private-untrusted-sender";
        auto spoof=QDBusConnection::connectToBus(QDBusConnection::SessionBus,spoofName);
        const bool spoofSent=spoof.isConnected()&&sendAction(uint(before+1),spoof);
        QElapsedTimer spoofWait;spoofWait.start();while(spoofWait.elapsed()<120){
            QCoreApplication::processEvents();QThread::msleep(5);
        }
        QDBusConnection::disconnectFromBus(spoofName);
        if(!spoofSent||activeView()!=other||!uiState().overview)return false;
        if(!sendAction(uint(before+1),serviceBus)||
           !wait([&]{return activeView()==origin&&!uiState().overview;}))return false;
        if(uiState().pane!=originId)return false;
        // A still-visible notification from a closed pane cannot select a
        // replacement, even if the widget has not processed DeferredDelete.
        if(!origin->sendInput("printf '\\033]777;notify;old origin;close me\\007'\n")
           ||!wait([&]{return sink.received==before+2;}))return false;
        QCoreApplication::processEvents();
        if(!waitCloseRisk(origin,MYTERM_CLOSE_SAFE))return false;
        closePane(origin);
        if(activeView()!=other)return false;
        newTab(1,true);auto *replacement=activeView();
        if(!replacement||replacement==other||replacement->paneId()==originId)return false;
        if(!sendAction(uint(before+2),serviceBus))return false;
        QElapsedTimer settle;settle.start();while(settle.elapsed()<120){
            QCoreApplication::processEvents();QThread::msleep(5);
        }
        return activeView()==replacement&&sink.correct;
    }
    bool verifyNotificationOwnerChange(TestNotificationSink &first,QDBusConnection firstBus){
        // Private bus only: the first real owner verified literal text; hold
        // a second owner's capability reply across an actual service-name
        // transfer, then make the third owner advertise markup. No notice may
        // be sent to the stale unique owner or inherit its literal authority.
        if(first.capabilityQueries!=1)return false;
        const QString service="org.freedesktop.Notifications",path="/org/freedesktop/Notifications";
        const QString secondName="myterm-private-notification-stale-owner",thirdName="myterm-private-notification-markup-owner",
                      fourthName="myterm-private-notification-unknown-owner";
        auto secondBus=QDBusConnection::connectToBus(QDBusConnection::SessionBus,secondName);
        auto thirdBus=QDBusConnection::connectToBus(QDBusConnection::SessionBus,thirdName);
        auto fourthBus=QDBusConnection::connectToBus(QDBusConnection::SessionBus,fourthName);
        if(!secondBus.isConnected()||!thirdBus.isConnected()||!fourthBus.isConnected())return false;
        TestNotificationSink second,third,fourth;
        second.holdCapabilities=true;second.switchFixture=true;
        third.markup=true;third.switchFixture=true;
        fourth.markup=true;fourth.switchFixture=true;fourth.rejectCapabilities=true;
        if(!secondBus.registerVirtualObject(path,&second)||!thirdBus.registerVirtualObject(path,&third)||
           !fourthBus.registerVirtualObject(path,&fourth))return false;
        QString observed;
        QDBusServiceWatcher watcher(service,QDBusConnection::sessionBus(),QDBusServiceWatcher::WatchForOwnerChange);
        connect(&watcher,&QDBusServiceWatcher::serviceOwnerChanged,this,
            [&](const QString&,const QString&,const QString &owner){observed=owner;});
        const auto wait=[](auto condition){
            QElapsedTimer timer;timer.start();
            while(timer.elapsed()<1800){
                QCoreApplication::processEvents();
                if(condition())return true;
                QThread::msleep(5);
            }
            return false;
        };
        if(!firstBus.unregisterService(service)||!secondBus.registerService(service)||
           !wait([&]{return observed==secondBus.baseService();}))return false;
        auto *view=activeView();
        if(!view||!view->sendInput("printf '\\033]777;notify;owner switch;Ready & <done>\\007'\n")||
           !wait([&]{return second.delayedCapabilities.has_value();}))return false;
        if(second.received||second.capabilityQueries!=1)return false;
        if(!secondBus.unregisterService(service)||!thirdBus.registerService(service)||
           !wait([&]{return observed==thirdBus.baseService();}))return false;
        // The old owner still has its unique connection and can issue this
        // delayed reply; it must not authorize any submissions.
        if(!second.releaseCapabilities(secondBus)||!wait([&]{return third.received==1;}))return false;
        if(!second.correct||!third.correct||second.received||third.capabilityQueries!=1)return false;
        // An unsupported/error response does NOT permit raw markup. Use a
        // fourth real owner, rejecting its capability query, to test fallback.
        if(!thirdBus.unregisterService(service)||!fourthBus.registerService(service)||
           !wait([&]{return observed==fourthBus.baseService();}))return false;
        if(!view->sendInput("printf '\\033]777;notify;owner switch;Ready & <done>\\007'\n")||
           !wait([&]{return fourth.received==1;}))return false;
        const bool ok=fourth.correct&&fourth.capabilityQueries==1;
        fourthBus.unregisterService(service);
        secondBus.unregisterObject(path);thirdBus.unregisterObject(path);fourthBus.unregisterObject(path);
        QDBusConnection::disconnectFromBus(secondName);
        QDBusConnection::disconnectFromBus(thirdName);
        QDBusConnection::disconnectFromBus(fourthName);
        if(ok)fprintf(stderr,"MyTerm notification literal/markup policy, stale owner and error fallback PASS\n");
        return ok;
    }
    bool verifyNotificationBufferedOwnerChange(){
        const QString service="org.freedesktop.Notifications",path="/org/freedesktop/Notifications";
        const QString retiredName="myterm-private-notification-buffered-owner",
                      replacementName="myterm-private-notification-buffered-replacement";
        auto retiredBus=QDBusConnection::connectToBus(QDBusConnection::SessionBus,retiredName);
        auto replacementBus=QDBusConnection::connectToBus(QDBusConnection::SessionBus,replacementName);
        TestNotificationSink retired,replacement;
        retired.holdCapabilities=true;retired.switchFixture=true;
        replacement.markup=true;replacement.switchFixture=true;
        if(!retiredBus.isConnected()||!replacementBus.isConnected()||
           !retiredBus.registerVirtualObject(path,&retired)||!replacementBus.registerVirtualObject(path,&replacement)||
           !retiredBus.registerService(service))return false;
        const auto wait=[](auto condition){
            QElapsedTimer timer;timer.start();
            while(timer.elapsed()<1800){
                QCoreApplication::processEvents();
                if(condition())return true;
                QThread::msleep(5);
            }
            return false;
        };
        auto *view=activeView();
        if(!view||!view->sendInput("printf '\\033]777;notify;owner switch;Ready & <done>\\007'\n")||
           !wait([&]{return retired.delayedCapabilities.has_value();})||
           !retired.lastCapabilitiesCaller.startsWith(':'))return false;
        // Queue the authentic literal-capability reply followed by more than
        // one native pump batch of harmless, targeted signals, then transfer
        // the service name. All method calls below use the blocking D-Bus
        // thread, not a nested GUI event loop: the receiver has not drained.
        if(!retired.releaseCapabilities(retiredBus))return false;
        for(uint i=0;i<80;++i){
            auto signal=QDBusMessage::createTargetedSignal(retired.lastCapabilitiesCaller,path,service,"NotificationClosed");
            signal.setArguments({QVariant::fromValue(uint(1000+i)),QVariant::fromValue(uint(2))});
            if(!retiredBus.send(signal))return false;
        }
        const auto barrier=retiredBus.call(QDBusMessage::createMethodCall("org.freedesktop.DBus",
            "/org/freedesktop/DBus","org.freedesktop.DBus","GetId"),QDBus::Block,1000);
        if(barrier.type()!=QDBusMessage::ReplyMessage||
           !retiredBus.unregisterService(service)||!replacementBus.registerService(service))return false;
        if(!wait([&]{return replacement.received==1||retired.received!=0;}))return false;
        const bool ok=!retired.received&&replacement.received==1&&replacement.capabilityQueries==1&&
                      retired.correct&&replacement.correct;
        replacementBus.unregisterService(service);
        retiredBus.unregisterObject(path);replacementBus.unregisterObject(path);
        QDBusConnection::disconnectFromBus(retiredName);
        QDBusConnection::disconnectFromBus(replacementName);
        if(ok)fprintf(stderr,"MyTerm buffered owner transition beyond one pump batch PASS\n");
        return ok;
    }
    bool verifyNotificationSpoof(){
        // Run only in --self-test-notifications' private bus. A third unique
        // connection observes real cookies through the broker's test-only
        // eavesdrop rule, then sends a forged method return to each caller.
        const QString service="org.freedesktop.Notifications",path="/org/freedesktop/Notifications";
        const QString ownerName="myterm-private-notification-spoof-fixture";
        auto ownerBus=QDBusConnection::connectToBus(QDBusConnection::SessionBus,ownerName);
        TestNotificationSink owner;
        owner.markup=true;owner.switchFixture=true;owner.holdCapabilities=true;owner.holdNotice=true;
        if(!ownerBus.isConnected()||!ownerBus.registerVirtualObject(path,&owner)||
           !ownerBus.registerService(service))return false;
        struct Attacker {
            sd_bus *bus=nullptr;
            ~Attacker(){sd_bus_close_unref(bus);}
        } attacker;
        if(sd_bus_open_user(&attacker.bus)<0)return false;
        sd_bus_message *matchReply=nullptr;
        const int matched=sd_bus_call_method(attacker.bus,"org.freedesktop.DBus","/org/freedesktop/DBus",
            "org.freedesktop.DBus","AddMatch",nullptr,&matchReply,"s",
            "type='method_call',path='/org/freedesktop/Notifications',interface='org.freedesktop.Notifications',eavesdrop='true'");
        sd_bus_message_unref(matchReply);
        if(matched<0)return false;
        const auto wait=[](auto condition){
            QElapsedTimer timer;timer.start();
            while(timer.elapsed()<1800){
                QCoreApplication::processEvents();
                if(condition())return true;
                QThread::msleep(5);
            }
            return false;
        };
        const auto settle=[]{
            QElapsedTimer timer;timer.start();
            while(timer.elapsed()<120){QCoreApplication::processEvents();QThread::msleep(5);}
        };
        const auto forge=[&](const char *member,bool capabilities){
            bool forged=false,failed=false;
            const bool observed=wait([&]{
                for(unsigned i=0;i<32;++i){
                    sd_bus_message *m=nullptr;
                    const int r=sd_bus_process(attacker.bus,&m);
                    if(r<0){failed=true;return true;}
                    if(r==0)return false;
                    if(!m)continue;
                    const char *actual=sd_bus_message_get_member(m);
                    if(actual&&std::strcmp(member,actual)==0){
                        sd_bus_message *reply=nullptr;
                        int status=sd_bus_message_new_method_return(m,&reply);
                        if(status>=0)status=capabilities?sd_bus_message_append(reply,"as",2,"actions","body"):
                            sd_bus_message_append(reply,"u",uint32_t(999));
                        if(status>=0)status=sd_bus_send(attacker.bus,reply,nullptr);
                        if(status>=0)status=sd_bus_flush(attacker.bus);
                        sd_bus_message_unref(reply);sd_bus_message_unref(m);
                        failed=status<0;forged=!failed;return true;
                    }
                    sd_bus_message_unref(m);
                }
                return false;
            });
            return observed&&forged&&!failed;
        };
        const auto sendSignal=[&](const QDBusConnection &sender,const char *member,uint id,const QVariant &value){
            // MyWM addresses action signals to the sender that submitted
            // Notify. Test the same direct delivery, not only broadcasts.
            if(!owner.lastCaller.startsWith(':'))return false;
            auto msg=QDBusMessage::createTargetedSignal(owner.lastCaller,path,service,QString::fromLatin1(member));
            msg.setArguments({QVariant::fromValue(id),value});
            return sender.send(msg);
        };
        const auto sendAction=[&](uint id){
            return sendSignal(ownerBus,"ActionInvoked",id,QString("default"));
        };
        const auto attackerName=QStringLiteral("myterm-private-notification-targeted-spoof");
        auto attackerBus=QDBusConnection::connectToBus(QDBusConnection::SessionBus,attackerName);
        if(!attackerBus.isConnected())return false;
        QString observedToken;
        unsigned activations=0;
        auto previousActivate=notices_.activate;
        QScopedValueRollback<std::function<void(uint32_t,const QString&)>> capture(notices_.activate,
            [&](uint32_t pane,const QString &token){
                ++activations;observedToken=token;
                if(previousActivate)previousActivate(pane,token);
            });
        newTab(1,true);auto *origin=activeView();
        newTab(1,true);auto *other=activeView();
        if(!origin||!other||origin==other)return false;
        if(!origin->sendInput("printf '\\033]777;notify;owner switch;Ready & <done>\\007'\n")||
           !wait([&]{return owner.delayedCapabilities.has_value();})||!forge("GetCapabilities",true))return false;
        settle();
        // Either reject counterfeit and accept the real markup capabilities,
        // or reject counterfeit and fail safe to escaped. Never send literal.
        if(!owner.releaseCapabilities(ownerBus)||!wait([&]{return owner.delayedNotice.has_value();})||
           !owner.correct||!forge("Notify",false))return false;
        settle();
        const auto originalCaller=owner.lastCaller;
        if(!sendAction(999))return false;
        settle();
        if(activeView()!=other||!owner.releaseNotice(ownerBus))return false;
        settle();
        // A new authentic receipt must still route after this entire episode.
        owner.holdNotice=false;
        if(!origin->sendInput("printf '\\033]777;notify;owner switch;Ready & <done>\\007'\n")||
           !wait([&]{return owner.received==2;}))return false;
        settle();
        if(owner.lastCaller!=originalCaller||
           !sendSignal(ownerBus,"ActivationToken",2,QString("private-fixture-token")))return false;
        settle();
        // The unrelated sender must neither overwrite a real token nor
        // remove a genuine receipt via an untrusted targeted close.
        if(!sendSignal(attackerBus,"ActivationToken",2,QString("untrusted-token"))||
           !sendSignal(attackerBus,"NotificationClosed",2,QVariant::fromValue(uint(2))))return false;
        settle();
        if(!sendAction(2)||!wait([&]{return activeView()==origin;})||
           activations!=1||observedToken!="private-fixture-token")return false;
        // An authentic daemon close must invalidate a different live route.
        if(!origin->sendInput("printf '\\033]777;notify;owner switch;Ready & <done>\\007'\n")||
           !wait([&]{return owner.received==3;}))return false;
        settle();newTab(1,true);auto *last=activeView();
        if(!last||last==origin||
           !sendSignal(ownerBus,"NotificationClosed",3,QVariant::fromValue(uint(2))))return false;
        settle();
        if(!sendAction(3))return false;
        settle();
        if(activeView()!=last||activations!=1)return false;
        ownerBus.unregisterService(service);ownerBus.unregisterObject(path);
        QDBusConnection::disconnectFromBus(ownerName);
        QDBusConnection::disconnectFromBus(attackerName);
        if(owner.correct)fprintf(stderr,"MyTerm real same-cookie capability and Notify spoof rejection, valid next action PASS\n"
            "MyTerm targeted authentic token/action/close and spoofed signals PASS\n");
        return owner.correct;
    }
    static bool verifyNotificationTransportReconnect(){
        // Only called from the private notification fixture. Start and stop
        // two test-owned brokers; never stop the surrounding test session.
        const QString service="org.freedesktop.Notifications",path="/org/freedesktop/Notifications";
        struct RestoreAddress {
            QByteArray original=qgetenv("DBUS_SESSION_BUS_ADDRESS");
            ~RestoreAddress(){qputenv("DBUS_SESSION_BUS_ADDRESS",original);}
        } restore;
        struct Broker {
            QProcess process;
            QByteArray address;
            bool start(){
                process.start("dbus-daemon",{"--session","--nofork","--print-address=1"});
                if(!process.waitForStarted(1000))return false;
                QElapsedTimer timer;timer.start();
                while(!process.canReadLine()&&timer.elapsed()<1000)process.waitForReadyRead(100);
                address=process.readLine().trimmed();
                return !address.isEmpty()&&qputenv("DBUS_SESSION_BUS_ADDRESS",address);
            }
            bool stop(){
                if(process.state()==QProcess::NotRunning)return true;
                process.terminate();
                return process.waitForFinished(1000);
            }
            ~Broker(){
                if(!stop()){process.kill();process.waitForFinished(1000);}
            }
        } first,second;
        const auto wait=[](auto condition){
            QElapsedTimer timer;timer.start();
            while(timer.elapsed()<1800){
                QCoreApplication::processEvents();
                if(condition())return true;
                QThread::msleep(5);
            }
            return false;
        };
        const auto settle=[]{
            QElapsedTimer timer;timer.start();
            while(timer.elapsed()<120){QCoreApplication::processEvents();QThread::msleep(5);}
        };
        if(!first.start())return false;
        const QString firstName="myterm-private-reconnect-first",secondName="myterm-private-reconnect-second";
        auto firstBus=QDBusConnection::connectToBus(QString::fromUtf8(first.address),firstName);
        TestNotificationSink oldOwner;
        oldOwner.markup=true;oldOwner.switchFixture=true;
        if(!firstBus.isConnected()||!firstBus.registerVirtualObject(path,&oldOwner)||
           !firstBus.registerService(service))return false;
        NotificationRouter router;
        uint32_t activated=0;
        router.live=[](uint32_t pane){return pane==101||pane==202;};
        router.activate=[&](uint32_t pane,const QString&){activated=pane;};
        router.send(101,"owner switch","Ready & <done>");
        if(!wait([&]{return oldOwner.received==1;}))return false;
        settle();
        oldOwner.holdNotice=true;
        router.send(101,"owner switch","Ready & <done>");
        if(!wait([&]{return oldOwner.delayedNotice.has_value();})||!first.stop())return false;
        // Process actual native socket disconnect with one unresolved call
        // and one confirmed receipt, without a production test escape hatch.
        settle();
        QDBusConnection::disconnectFromBus(firstName);
        if(!second.start())return false;
        auto secondBus=QDBusConnection::connectToBus(QString::fromUtf8(second.address),secondName);
        TestNotificationSink newOwner;
        newOwner.markup=true;newOwner.switchFixture=true;newOwner.holdNotice=true;
        if(!secondBus.isConnected()||!secondBus.registerVirtualObject(path,&newOwner)||
           !secondBus.registerService(service))return false;
        router.send(202,"owner switch","Ready & <done>");
        if(!wait([&]{return newOwner.delayedNotice.has_value();})||!newOwner.lastCaller.startsWith(':'))return false;
        const auto action=[&]{
            auto msg=QDBusMessage::createTargetedSignal(newOwner.lastCaller,path,service,"ActionInvoked");
            msg.setArguments({QVariant::fromValue(uint(1)),QString("default")});
            return secondBus.send(msg);
        };
        // New brokers can reuse both unique names and notification IDs.
        // No old receipt may survive until the new actual ID is confirmed.
        if(!action())return false;
        settle();
        if(activated||!newOwner.releaseNotice(secondBus))return false;
        settle();
        if(!action()||!wait([&]{return activated==202;})||!oldOwner.correct||!newOwner.correct)return false;
        secondBus.unregisterObject(path);
        QDBusConnection::disconnectFromBus(secondName);
        if(!second.stop())return false;
        fprintf(stderr,"MyTerm private broker disconnect, pending receipt retirement and reconnect PASS\n");
        return true;
    }
    bool verifyFontTransitionReuse(){
        auto *first=activeView();if(!first||!first->fontIdentity()||visualSuspended_)return false;
        const int before=tabs_->count(),original=tabs_->currentIndex(),points=first->previewFontSize();
        std::weak_ptr<const FontSet> originalFont=first->fontLease();
        newTab(1,true);auto *second=activeView();
        if(!second||second==first||tabs_->count()!=before+1||first->fontIdentity()!=nullptr||
           !second->fontIdentity()||originalFont.lock().get()!=second->fontIdentity())return false;
        // Weak oracle does not pin the resource: only production handoff can
        // preserve this exact object through the hide/show sequence.
        for(int i=0;i<8;++i){
            switchGroup(-1);
            if(activeView()!=first||second->fontIdentity()!=nullptr||!first->fontIdentity()||
               originalFont.lock().get()!=first->fontIdentity())return false;
            switchGroup(1);
            if(activeView()!=second||first->fontIdentity()!=nullptr||!second->fontIdentity()||
               originalFont.lock().get()!=second->fontIdentity())return false;
        }
        const int changed=points==30?29:points+1;
        dispatchUi(MYTERM_UI_FONT_PANE,second->paneId(),changed-points);
        if(!second->fontIdentity()||second->fontIdentity()->normal.pointSize()!=changed||!originalFont.expired())return false;
        std::weak_ptr<const FontSet> changedFont=second->fontLease();
        switchGroup(-1);
        if(activeView()!=first||!first->fontIdentity()||first->fontIdentity()->normal.pointSize()!=points||
           !changedFont.expired()||second->fontIdentity()!=nullptr)return false;
        // Different device metrics must not alias a live cached font. Use a
        // synthetic paint device so the self-test never changes desktop scale.
        {
            QImage scaled(1,1,QImage::Format_RGB32);
            scaled.setDotsPerMeterX(qRound(first->logicalDpiX()*2/0.0254));
            scaled.setDotsPerMeterY(qRound(first->logicalDpiY()*2/0.0254));
            scaled.setDevicePixelRatio(first->devicePixelRatioF()*2);
            auto font=sharedFonts(points,&scaled);
            if(!font||font.get()==first->fontIdentity())return false;
        }
        pruneFontSets();
        switchGroup(1);if(activeView()!=second||!waitCloseRisk(second,MYTERM_CLOSE_SAFE))return false;
        closeTab(tabs_->currentIndex());
        if(activeView()!=first||!first->fontIdentity()||tabs_->count()!=before||tabs_->currentIndex()!=original)return false;
        std::weak_ptr<const FontSet> lastFont=first->fontLease();
        setVisualSuspended(true);
        if(first->fontIdentity()!=nullptr||!lastFont.expired())return false;
        setVisualSuspended(false);
        if(!first->fontIdentity()||first->fontIdentity()->normal.pointSize()!=points)return false;
        fprintf(stderr,"MyTerm same-font tab handoff identity, different point/DPI keys, suspended eviction PASS\n");
        return true;
    }
    bool verifyActiveTitle(){
        const auto before=tabs_->count();newTab(1,true);auto *first=activeView();if(!first)return false;
        const auto wait=[&](auto condition){QElapsedTimer t;t.start();while(t.elapsed()<1500){QCoreApplication::processEvents();if(condition())return true;QThread::msleep(5);}return false;};
        if(!first->sendInput("printf '\\033]2;MyTerm title one\\007'\n")||!wait([&]{return windowTitle()=="MyTerm title one";}))return false;
        newTab(1,true);auto *second=activeView();if(!second||second==first)return false;
        if(!second->sendInput("printf '\\033]2;MyTerm title two\\007'\n")||!wait([&]{return windowTitle()=="MyTerm title two";}))return false;
        if(!first->sendInput("printf '\\033]2;MyTerm title hidden\\007'\n")||!wait([&]{return first->terminalTitle()=="MyTerm title hidden";})||windowTitle()!="MyTerm title two")return false;
        if(!waitCloseRisk(second,MYTERM_CLOSE_SAFE))return false;
        closeTab(tabs_->currentIndex());if(activeView()!=first||windowTitle()!="MyTerm title hidden")return false;
        if(!first->sendInput("printf '\\033c'\n")||!wait([&]{return windowTitle()=="MyTerm";}))return false;
        if(!waitCloseRisk(first,MYTERM_CLOSE_SAFE))return false;
        closeTab(tabs_->currentIndex());return tabs_->count()==before;
    }
    bool verifyAppMouse() {
        const int before=tabs_->count(),original=tabs_->currentIndex();
        newTab(1,true);
        if(tabs_->count()!=before+1)return false;
        auto *view=currentViews().value(0);
        const bool ok=view && view->verifyAppMouseRouting();
        if(!waitCloseRisk(view,MYTERM_CLOSE_SAFE))return false;
        closeTab(tabs_->currentIndex());
        return ok && tabs_->count()==before && tabs_->currentIndex()==original;
    }

    bool verifyPendingFrameRetirement(){
        if(QGuiApplication::platformName()!=QStringLiteral("offscreen")||!windowHandle())return false;
        auto *survivor=activeView();const auto before=totalViews();
        if(!survivor||!survivor->ready())return false;
        newTab(2,true);
        const auto views=currentViews();if(views.size()!=2||totalViews()!=before+2)return false;
        auto *first=views.at(0),*second=views.at(1);
        if(!first||!second||!first->ready()||!second->ready())return false;
        const auto group=uiState().group;
        const QPointer<TerminalView> firstLife(first),secondLife(second);
        // Create actual pending Qt entries, but deliberately deliver no frame.
        // The offscreen fixture isolates retirement from a compositor clock.
        pendingRefresh_.clear();pendingDamage_.clear();
        const QRegion keep(QRect(0,0,9,7)),discard(QRect(1,1,3,5));
        pendingRefresh_.append(QPointer<TerminalView>(survivor));
        pendingRefresh_.append(QPointer<TerminalView>(first));
        pendingRefresh_.append(QPointer<TerminalView>(second));
        pendingDamage_.push_back({QPointer<QWidget>(survivor),keep});
        pendingDamage_.push_back({QPointer<QWidget>(first),discard});
        pendingDamage_.push_back({QPointer<QWidget>(second),discard});
        requestedHandle_=windowHandle();const auto request=requestedHandle_;
        // These fixture PTYs are private. Exercise the actual admitted UI
        // reducer projections without adding modal-close event-loop receipts.
        dispatchUi(MYTERM_UI_CLOSE_PANE,first->paneId());
        if(totalViews()!=before+1||!firstLife||!firstLife->retired()||
           pendingRefresh_.size()!=2||pendingRefresh_.at(0)!=survivor||pendingRefresh_.at(1)!=second||
           pendingDamage_.size()!=2||pendingDamage_.at(0).first!=survivor||pendingDamage_.at(0).second!=keep||
           pendingDamage_.at(1).first!=second||pendingDamage_.at(1).second!=discard||requestedHandle_!=request)return false;
        dispatchUi(MYTERM_UI_CLOSE_GROUP,group);
        if(totalViews()!=before||activeView()!=survivor||!secondLife||!secondLife->retired()||
           pendingRefresh_.size()!=1||pendingRefresh_.at(0)!=survivor||pendingDamage_.size()!=1||
           pendingDamage_.at(0).first!=survivor||pendingDamage_.at(0).second!=keep||requestedHandle_!=request)return false;
        QCoreApplication::sendPostedEvents(nullptr,QEvent::DeferredDelete);
        if(firstLife||secondLife)return false;
        pendingRefresh_.clear();pendingDamage_.clear();requestedHandle_.clear();
        fprintf(stderr,"MyTerm actual Qt pane/group projection retires pending frame queues PASS\n");return true;
    }

    bool verifyNonblockingRetire() {
        const int before=tabs_->count();
        const auto original=activeView();
        if(!original||!original->ready())return false;
        newTab(2,true);
        auto views=currentViews();if(views.size()!=2||tabs_->count()!=before+1)return false;
        std::vector<QPointer<TerminalView>> retired;
        for(auto *view:views){
            if(!view||!view->ready()||!view->sendInput("trap '' HUP; printf '\\033]2;retire-%u\\007' \"$$\"; while :; do sleep 1; done\n"))return false;
            retired.emplace_back(view);
        }
        const auto spin=[](auto predicate,int timeout){
            QElapsedTimer timer;timer.start();
            while(!predicate()&&timer.elapsed()<timeout){QCoreApplication::processEvents();QThread::msleep(2);}
            return predicate();
        };
        std::vector<pid_t> pids;
        if(!spin([&]{
            pids.clear();
            for(const auto &view:retired){
                if(!view||!view->terminalTitle().startsWith("retire-"))return false;
                bool ok=false;const int pid=view->terminalTitle().mid(7).toInt(&ok);
                if(!ok||pid<=1||::kill(pid,0)!=0)return false;
                pids.push_back(pid);
            }
            return pids.size()==2;
        },3000))return false;
        // Both shells have ignored HUP and entered a live loop; a synchronous
        // destructor would wait the 150ms grace twice. Force deferred deletion
        // here, exactly as the Qt event loop would on returning from close.
        QElapsedTimer close;bool confirmed=false;
        QTimer response;response.setSingleShot(true);
        connect(&response,&QTimer::timeout,&response,[&]{
            if(auto *box=findChild<QMessageBox*>(QStringLiteral("mytermRunningClose"))){
                if(auto *button=box->findChild<QPushButton*>(QStringLiteral("mytermConfirmClose"))){
                    confirmed=true;close.start();button->click();
                }else box->reject();
            }
        });response.start(0);
        closeTab(tabs_->currentIndex());
        if(!confirmed)return false;
        QCoreApplication::sendPostedEvents(nullptr,QEvent::DeferredDelete);
        const auto elapsed=close.elapsed();
        if(tabs_->count()!=before||activeView()!=original||retired[0]||retired[1])return false;
        bool tick=false;QTimer tickTimer;tickTimer.setSingleShot(true);
        QObject::connect(&tickTimer,&QTimer::timeout,&tickTimer,[&tick]{tick=true;});
        tickTimer.start(0);
        if(!spin([&]{return tick;},500))return false;
        // Normal interactive close should not reach even one full HUP grace.
        // The real asynchronous reap below is independently asserted, so a
        // fast exit alone must not satisfy the test.
        if(elapsed>=150){fprintf(stderr,"MyTerm retire blocked GUI for %lldms\n",static_cast<long long>(elapsed));return false;}
        if(!spin([&]{
            for(pid_t pid:pids)if(::kill(pid,0)!=-1||errno!=ESRCH)return false;
            return true;
        },2000))return false;
        fprintf(stderr,"MyTerm real two-pane retirement PASS (GUI close %lldms, both shells reaped)\n",static_cast<long long>(elapsed));
        return true;
    }

    bool verifyCloseConfirmation(){
        if(qEnvironmentVariable("MYTERM_PRIVATE_CLOSE_TEST")!="1"||
           qEnvironmentVariable("HOME")!="/fixture/home"||QFileInfo::exists("/home/a"))return false;
        const int before=tabs_->count();
        const unsigned total=totalViews();
        auto respond=[](Window &owner,bool expected,bool accept,auto action){
            bool shown=false,correct=false;
            QTimer timer;timer.setSingleShot(true);
            QObject::connect(&timer,&QTimer::timeout,&timer,[&]{
                auto *box=owner.findChild<QMessageBox*>(QStringLiteral("mytermRunningClose"));
                if(!box){
                    if(auto *other=qobject_cast<QMessageBox*>(QApplication::activeModalWidget()))other->reject();
                    return;
                }
                shown=true;
                auto *cancel=box->button(QMessageBox::Cancel);
                auto *yes=box->findChild<QPushButton*>(QStringLiteral("mytermConfirmClose"));
                correct=cancel&&yes&&box->defaultButton()==cancel&&box->escapeButton()==cancel;
                if(correct){if(accept)yes->click();else cancel->click();}
                else box->reject();
            });
            timer.start(0);action();
            return shown==expected&&(!shown||correct);
        };
        auto busy=[&](TerminalView *view,const QByteArray &command){
            return waitCloseRisk(view,MYTERM_CLOSE_SAFE)&&view->sendInput(command)&&waitCloseRisk(view,MYTERM_CLOSE_RUNNING);
        };
        auto idleClose=[&]{
            newTab(1,true);auto *view=activeView();
            return waitCloseRisk(view,MYTERM_CLOSE_SAFE)&&respond(*this,false,false,[&]{closeTab(tabs_->currentIndex());})&&tabs_->count()==before;
        };
        if(!idleClose())return false;

        newTab(1,true);QPointer<TerminalView> view=activeView();
        if(!view||!busy(view,"sleep 30\n"))return false;
        const auto id=view->paneId();
        if(!respond(*this,true,false,[&]{closeAction_->trigger();})||!view||view->retired()||activeView()!=view||view->closeRisk()!=MYTERM_CLOSE_RUNNING)return false;
        if(!view->sendInput(QByteArray(1,char(3)))||!waitCloseRisk(view,MYTERM_CLOSE_SAFE)||!busy(view,"sleep 30 &\n"))return false;
        // Middle click and X both address the captured overview pane, not
        // whatever currently has keyboard focus. Cancel preserves the job.
        toggleOverview();
        auto index=[&]{for(int i=0;i<overview_->entries().size();++i)if(overview_->entries()[i].view==view)return i;return -1;};
        auto click=[&](QPoint point,Qt::MouseButton button){
            QMouseEvent e(QEvent::MouseButtonPress,point,overview_->mapToGlobal(point),button,button,Qt::NoModifier);
            QApplication::sendEvent(overview_,&e);
        };
        int i=index();if(i<0)return false;overview_->ensureVisible(i);
        if(!respond(*this,true,false,[&]{click(overview_->cardRect(i).center(),Qt::MiddleButton);})||index()<0||!uiState().overview||view->retired())return false;
        i=index();overview_->ensureVisible(i);
        if(!respond(*this,true,false,[&]{click(overview_->closeRect(i).center(),Qt::LeftButton);})||index()<0||!uiState().overview||view->closeRisk()!=MYTERM_CLOSE_RUNNING)return false;
        hideOverview();
        if(!view->sendInput("kill $!; wait $! 2>/dev/null\n")||!waitCloseRisk(view,MYTERM_CLOSE_SAFE))return false;
        if(!respond(*this,false,false,[&]{closeAction_->trigger();})||livePane(id)||totalViews()!=total)return false;

        // One group confirmation protects all panes, with actual Cancel
        // leaving both foreground jobs untouched and Accept retiring them.
        newTab(2,true);auto group=currentViews();
        if(group.size()!=2)return false;
        for(auto *pane:group)if(!busy(pane,"sleep 30\n"))return false;
        QAction *tabClose=nullptr;
        for(auto *action:actions())if(action->shortcut()==QKeySequence("Ctrl+Shift+Q"))tabClose=action;
        if(!tabClose||!respond(*this,true,false,[&]{tabClose->trigger();})||currentViews()!=group)return false;
        for(auto *pane:group)if(pane->retired()||pane->closeRisk()!=MYTERM_CLOSE_RUNNING)return false;
        if(!respond(*this,true,true,[&]{tabClose->trigger();})||tabs_->count()!=before||totalViews()!=total)return false;
        fprintf(stderr,"MYTERM_CLOSE_CONFIRM_PANE_OVERVIEW_TAB_PASS\n");

        // A real separate window's closeEvent has the same aggregate
        // prompt, including the window-manager close route.
        Window separate(QByteArray("/"),QByteArray("/bin/sh"),32,2,false,QSize(640,400),uiState().font,managedTheme_);
        separate.show();auto panes=separate.currentViews();
        if(panes.size()!=2)return false;
        for(auto *pane:panes)if(!busy(pane,"sleep 30\n"))return false;
        bool closed=false;
        if(!respond(separate,true,false,[&]{closed=separate.close();})||closed||!separate.isVisible()||separate.totalViews()!=2)return false;
        for(auto *pane:panes)if(pane->retired()||pane->closeRisk()!=MYTERM_CLOSE_RUNNING)return false;
        if(!respond(separate,true,true,[&]{closed=separate.close();})||!closed||separate.isVisible())return false;
        fprintf(stderr,"MYTERM_CLOSE_CONFIRM_WINDOW_AGGREGATE_PASS\n");
        return true;
    }

    bool verifyExitedSession() {
        const auto before=tabs_->count();
        const int original=tabs_->currentIndex();
        const auto sendKey=[](TerminalView *view,int key,Qt::KeyboardModifiers mods=Qt::NoModifier,bool repeat=false) {
            QKeyEvent event(QEvent::KeyPress,key,mods,QString(),repeat);
            QApplication::sendEvent(view,&event);
        };
        newTab(1,true);
        if(tabs_->count()!=before+1)return false;
        auto *tab=currentViews().value(0);
        if(!finishTestShell(tab,true)||!tab->verifyExitedHistory())return false;
        sendKey(tab,Qt::Key_A);
        sendKey(tab,Qt::Key_Return,Qt::ShiftModifier);
        sendKey(tab,Qt::Key_Return,Qt::NoModifier,true);
        if(tabs_->count()!=before+1 || !tab->exited())return false;
        sendKey(tab,Qt::Key_Return);
        if(tabs_->count()!=before || tabs_->currentIndex()!=original)return false;
        // An exited split closes itself, not a neighboring shell or group.
        newTab(2,true);
        auto views=currentViews();
        if(views.size()!=2 || !finishTestShell(views[1]))return false;
        sendKey(views[1],Qt::Key_Escape);
        if(tabs_->count()!=before+1 || currentViews().size()!=1 || currentViews()[0]!=views[0] || views[0]->exited())return false;
        if(!waitCloseRisk(views[0],MYTERM_CLOSE_SAFE))return false;
        closeTab(tabs_->currentIndex());
        if(tabs_->count()!=before||tabs_->currentIndex()!=original)return false;
        // Real interactive shell EOF: the first Ctrl+D belongs to the live
        // PTY. Even if the child exits immediately, that event may not close
        // the pane. Only a subsequent non-repeated press is a local close.
        newTab(1,true);
        if(tabs_->count()!=before+1)return false;
        auto *eof=currentViews().value(0);
        if(!eof||!eof->sendInput("printf '%s%s\\n' MYTERM_EOF_ READY\n"))return false;
        QElapsedTimer wait;wait.start();
        while(!eof->visibleText().contains("MYTERM_EOF_READY")&&wait.elapsed()<2000){
            QApplication::processEvents();eof->repaint();QThread::msleep(5);
        }
        if(eof->exited()||!eof->visibleText().contains("MYTERM_EOF_READY"))return false;
        sendKey(eof,Qt::Key_D,Qt::ControlModifier);
        if(tabs_->count()!=before+1)return false;
        wait.restart();
        while(!eof->exited()&&wait.elapsed()<2000){QApplication::processEvents();eof->repaint();QThread::msleep(5);}
        if(!eof->exited()||tabs_->count()!=before+1)return false;
        sendKey(eof,Qt::Key_D,Qt::ControlModifier,true);
        if(tabs_->count()!=before+1)return false;
        QKeyEvent eofRelease(QEvent::KeyRelease,Qt::Key_D,Qt::ControlModifier);
        QApplication::sendEvent(eof,&eofRelease);
        sendKey(eof,Qt::Key_D,Qt::ControlModifier);
        return tabs_->count()==before && tabs_->currentIndex()==original;
    }

    bool verifyZoom() {
        auto views=currentViews();
        if(views.isEmpty())return false;
        if(zoomRoot_)restoreAllPanes();
        auto *focused=activeView();if(!focused)return false;
        const auto countVisible=[&]{qsizetype n=0;for(auto*v:views)n+=v->isVisible();return n;};
        const FontSet *shared=focused->fontIdentity();
        if(!shared||countVisible()!=views.size())return false;
        for(auto*v:views)if(v->fontIdentity()!=shared)return false;
        focused->setFocus();
        QKeyEvent open(QEvent::KeyPress,Qt::Key_Space,Qt::ControlModifier);
        QApplication::sendEvent(focused,&open);
        if(surface_->currentWidget()!=overview_||overview_->entries().size()!=totalViews()||countVisible()!=0)return false;
        for(auto*v:views)if(v->fontIdentity()!=nullptr)return false;
        auto pixels=overview_->grab().toImage();
        if(pixels.isNull()||overview_->renderedTiles()!=overview_->visibleTiles()||!overview_->verifyPartialPaint())return false;
        QKeyEvent close(QEvent::KeyPress,Qt::Key_Space,Qt::ControlModifier);
        QApplication::sendEvent(overview_,&close);
        if(surface_->currentWidget()!=tabs_||countVisible()!=views.size())return false;
        if(views.size()==1)return true;
        toggleZoom();
        if(countVisible()!=1)return false;
        toggleZoom();
        return countVisible()==views.size();
    }

    bool verifyPreviewContent() {
        toggleOverview();
        if(surface_->currentWidget()!=overview_)return false;
        const QImage image=overview_->grab().toImage().convertToFormat(QImage::Format_RGBA8888);
        bool raw=false,png=false;
        for(int y=0;y<image.height()&&!(raw&&png);++y){
            const uchar *row=image.constScanLine(y);
            for(int x=0;x<image.width();++x){const auto *p=row+x*4;
                raw|=p[0]==17&&p[1]==231&&p[2]==73&&p[3]==255;
                png|=p[0]==111&&p[1]==39&&p[2]==219&&p[3]==255;
            }
        }
        hideOverview();return raw&&png;
    }

protected:
    void closeEvent(QCloseEvent *event)override{
        // The reducer already retired every pane before its final window
        // close. Do not prompt a second time after an admitted pane/group.
        if(projecting_&&uiState().panes==0){QMainWindow::closeEvent(event);return;}
        if(projecting_||confirmingClose_){event->ignore();return;}
        const auto ids=allPaneIds();
        if(ids.size()!=uiState().panes||!confirmClose(ids,CloseScope::Window)||ids!=allPaneIds()){event->ignore();return;}
        QMainWindow::closeEvent(event);
    }
    void showEvent(QShowEvent *event) override {
        QMainWindow::showEvent(event);
        if(windowHandle()){
            windowHandle()->installEventFilter(this);
            if(windowHandle()->isExposed()){hasBeenExposed_=true;setVisualSuspended(false);}
            requestDamageFrame(windowHandle());
        }
    }
    void hideEvent(QHideEvent *event)override{
        setVisualSuspended(true);QMainWindow::hideEvent(event);
    }
    void changeEvent(QEvent *event)override{
        QMainWindow::changeEvent(event);
        const auto type=event->type();
        if(type==QEvent::PaletteChange||type==QEvent::ApplicationPaletteChange||type==QEvent::StyleChange||
           type==QEvent::ThemeChange||type==QEvent::FontChange||type==QEvent::ApplicationFontChange)
            deferChromeRefresh(type!=QEvent::PaletteChange&&type!=QEvent::ApplicationPaletteChange);
        // QWidget palette roles may differ when the surrounding window loses
        // focus, even when no palette-change notification is emitted. Repaint
        // the overview chrome without rebuilding fonts, icons or geometry.
        if(type==QEvent::ActivationChange){
            if(overview_)overview_->refreshChrome(false);
            updateClipboardLease(isActiveWindow());
        }
        if(type==QEvent::WindowStateChange){
            if(isMinimized())setVisualSuspended(true);
            else if(isVisible()&&windowHandle()&&windowHandle()->isExposed())setVisualSuspended(false);
        }
    }
    bool eventFilter(QObject *object,QEvent *event) override {
        if(object==windowHandle()&&event->type()==QEvent::ThemeChange)deferChromeRefresh(true);
        if(object==windowHandle()&&event->type()==QEvent::Expose){
            if(!windowHandle()->isExposed()){
                requestedHandle_.clear();
                if(hasBeenExposed_||isMinimized())setVisualSuspended(true);
            }else{
                hasBeenExposed_=true;
                if(!isMinimized()&&isVisible())setVisualSuspended(false);
                requestDamageFrame(windowHandle());
            }
        }
        if(object==windowHandle()&&event->type()==QEvent::UpdateRequest){
            requestedHandle_.clear();
            if(!visualSuspended_&&(!pendingRefresh_.isEmpty()||!pendingDamage_.isEmpty())){
                frameDispatching_=true;
                // On mapped Wayland surfaces receiving no frame receipt, PTY
                // callbacks only mark one pending snapshot per pane. A real
                // update request admits snapshot conversion and paint work.
                decltype(pendingRefresh_) refreshes;refreshes.swap(pendingRefresh_);
                for(auto &view:refreshes)if(view&&view->isVisible())view->refreshPending();
                decltype(pendingDamage_) damage;damage.swap(pendingDamage_);
                for(auto &entry:damage)if(entry.first&&entry.first->isVisible())entry.first->update(entry.second);
                if(!damage.isEmpty()){
                    QCoreApplication::sendPostedEvents(this,QEvent::UpdateRequest);
                    armTrim();
                }
                frameDispatching_=false;
                requestDamageFrame(windowHandle());
                return true;
            }
        }
        return QMainWindow::eventFilter(object,event);
    }
private:
    void refreshChromeIcons(){
        const auto icon=[this](QAction *action,const QString &theme,QStyle::StandardPixmap fallback){
            if(!action)return;
            action->setIcon(QIcon::fromTheme(theme,style()->standardIcon(fallback)));
            action->setIconVisibleInMenu(true);
        };
        icon(newTabAction_,"tab-new",QStyle::SP_FileIcon);
        icon(hSplitAction_,"view-split-left-right",QStyle::SP_TitleBarShadeButton);
        icon(vSplitAction_,"view-split-top-bottom",QStyle::SP_TitleBarUnshadeButton);
        icon(zoomAction_,"view-grid",QStyle::SP_TitleBarMaxButton);
        icon(closeAction_,"window-close",QStyle::SP_TitleBarCloseButton);
    }
    void deferChromeRefresh(bool geometry){
        chromeGeometryPending_|=geometry;
        if(chromeRefreshPending_)return;
        chromeRefreshPending_=true;
        QTimer::singleShot(0,this,[this]{
            chromeRefreshPending_=false;
            const bool geometry=std::exchange(chromeGeometryPending_,false);
            if(!managedTheme_)smallthingz::refreshTooltipPalette(QApplication::palette());
            refreshChromeIcons();
            if(overview_)overview_->refreshChrome(geometry);
        });
    }
    void setVisualSuspended(bool suspended){
        if(visualSuspended_==suspended)return;
        visualSuspended_=suspended;
        if(suspended){
            pendingRefresh_.clear();pendingDamage_.clear();requestedHandle_.clear();
            trimTimer_.stop();trimRetry_=false;
        }
        if(overview_)overview_->setVisualSuspended(suspended);
        for(auto widget:widgets_)if(auto*view=dynamic_cast<TerminalView*>(widget.data()))view->setVisualSuspended(suspended);
        // Only release Qt buffers which the compositor already released;
        // never zero out the active/busy scanout buffer.
        if(suspended&&wayland_)QTimer::singleShot(0,this,[this]{if(visualSuspended_)myterm_shm::trim(this);});
        updateClipboardLease();
    }
    void updateClipboardLease(bool refresh=false){
        if(!clipboardLeaseEnabled_||projecting_||!surface_)return;
        auto *view=activeView();
        // Overview, hidden/unexposed window, other widget/app focus, or an
        // exited root shell must never keep foreground clipboard authority.
        if(visualSuspended_||!isVisible()||!isActiveWindow()||
            surface_->currentWidget()!=tabs_||!view||!view->hasFocus()||!view->isVisible())
            view=nullptr;
        clipboardLease_.select(view,refresh);
    }
    void requestDamageFrame(QWindow* handle){
        if(visualSuspended_||frameDispatching_||!wayland_||!handle||!handle->isExposed()||
            (pendingDamage_.isEmpty()&&pendingRefresh_.isEmpty())||requestedHandle_==handle)return;
        requestedHandle_=handle;handle->requestUpdate();
    }
    void queueRefresh(TerminalView *view){
        if(visualSuspended_||!view||!view->isVisible())return;
        auto*handle=windowHandle();
        if(!wayland_||!handle||!handle->isExposed()){view->deferRefresh();return;}
        if(std::none_of(pendingRefresh_.cbegin(),pendingRefresh_.cend(),[view](const auto&e){return e==view;}))pendingRefresh_.append(QPointer<TerminalView>(view));
        requestDamageFrame(handle);
    }
    void queueDamage(QWidget *view,const QRegion &r) {
        if(visualSuspended_||!view->isVisible()||r.isEmpty())return;
        auto *handle=windowHandle();
        if(!handle || !handle->isExposed() || !wayland_) {view->update(r);return;}
        auto found=std::find_if(pendingDamage_.begin(),pendingDamage_.end(),[view](const auto &entry){return entry.first==view;});
        if(found==pendingDamage_.end())pendingDamage_.push_back({QPointer<QWidget>(view),r});
        else found->second+=r;
        requestDamageFrame(handle);
    }
    void armTrim() {
        if(!wayland_||visualSuspended_)return;
        trimRetry_=true;lastFrameActivity_.start();
        // Do not cancel/re-register a timer for every active frame. The
        // timeout checks the monotonic quiet deadline before reclaiming.
        if(!trimTimer_.isActive())trimTimer_.start(3000);
    }
    const bool wayland_=QGuiApplication::platformName().startsWith("wayland");
    const bool clipboardLeaseEnabled_=wayland_&&qEnvironmentVariable("XDG_CURRENT_DESKTOP").split(':').contains("mywm",Qt::CaseInsensitive);
    QPointer<QWindow> requestedHandle_;
    QElapsedTimer lastFrameActivity_;
    QTimer trimTimer_;
    bool trimRetry_=false,visualSuspended_=false,hasBeenExposed_=false,frameDispatching_=false;
    bool chromeRefreshPending_=false,chromeGeometryPending_=false;
    bool managedTheme_=false;
    QList<QPointer<TerminalView>> pendingRefresh_;
    QList<std::pair<QPointer<QWidget>,QRegion>> pendingDamage_;

    template<class F>
    QAction *shortcut(const QString &label, const QKeySequence &keys, F fun) {
        auto *action = new QAction(label, this);
        action->setShortcut(keys);
        action->setShortcutContext(Qt::WidgetWithChildrenShortcut);
        addAction(action);
        connect(action, &QAction::triggered, this, std::move(fun));
        return action;
    }

    MytermUiState uiState()const{MytermUiState state{};myterm_ui_state(model_.get(),&state);return state;}
    QWidget *nodeWidget(uint32_t id)const{return widgets_.value(id).data();}
    TerminalView *paneWidget(uint32_t id)const{return dynamic_cast<TerminalView *>(nodeWidget(id));}
    TerminalView *livePane(uint32_t id)const{
        auto *view=projecting_?nullptr:paneWidget(id);
        return view&&!view->retired()?view:nullptr;
    }
    QSplitter *splitWidget(uint32_t id)const{return qobject_cast<QSplitter*>(nodeWidget(id));}
    static Qt::Orientation orientation(uint32_t o){return o==2?Qt::Vertical:Qt::Horizontal;}

    QList<TerminalView *> currentViews() const {
        const auto count=myterm_ui_group_panes(model_.get(),0,nullptr,0);
        std::vector<uint32_t> ids(count);myterm_ui_group_panes(model_.get(),0,ids.data(),ids.size());
        QList<TerminalView *> result;result.reserve(qsizetype(count));
        for(size_t i=0;i<count;++i)if(auto *view=paneWidget(ids[i]))result.append(view);
        return result;
    }

    TerminalView *makeView(QWidget *parent,uint32_t id,const QByteArray &dir = {}) {
        auto *view=new TerminalView(dir.isEmpty()?cwd_:dir,shell_,history_,myterm_ui_pane_font(model_.get(),id),parent);
        view->setPaneId(id);
        view->setNoticeCallback([this,id](const QString &title,const QString &body){
            if(livePane(id))notices_.send(id,title,body);
        });
        view->setFocusCallback([this,id]{if(livePane(id)){dispatchUi(MYTERM_UI_FOCUS_CHANGED,id,0);updateActiveTitle();}});
        view->setClipboardRetiredCallback([this,id]{if(activeView()==paneWidget(id))updateClipboardLease();});
        view->setTitleCallback([this,id]{if(livePane(id)==activeView())updateActiveTitle();});
        view->setFontCallback([this,id](int delta){if(livePane(id))dispatchUi(MYTERM_UI_FONT_PANE,id,delta);});
        view->setZoomCallback([this,id] {if(livePane(id))toggleOverview();});
        view->setPreviewCallback([this,view]{if(overview_)overview_->outputChanged(view);});
        view->setRefreshCallback([this,view]{queueRefresh(view);});
        view->setVisualSuspended(visualSuspended_);
        view->setGroupCallback([this,id](int delta){if(livePane(id))switchGroup(delta);});
        view->setExitCallback([this,id]{if(livePane(id))dispatchUi(MYTERM_UI_CLOSE_PANE,id);});
        view->setDamageCallback([this,view](const QRegion &r){queueDamage(view,r);});
        view->setContextMenuPolicy(Qt::CustomContextMenu);
        connect(view,&QWidget::customContextMenuRequested,this,[this,id](const QPoint &pos){
            auto *view=livePane(id);if(!view)return;
            view->setFocus();
            TerminalContextMenu menu(this);menu.setObjectName(QStringLiteral("terminalContextMenu"));menu.setSeparatorsCollapsible(true);
            auto *copy=menu.addAction(QIcon::fromTheme("edit-copy",style()->standardIcon(QStyle::SP_FileIcon)),QStringLiteral("Copy"),view,[view]{view->copy();});
            auto *paste=menu.addAction(QIcon::fromTheme("edit-paste",style()->standardIcon(QStyle::SP_DialogOpenButton)),QStringLiteral("Paste"),view,[view]{view->paste();});
            copy->setIconVisibleInMenu(true);paste->setIconVisibleInMenu(true);
            menu.addSeparator();
            for(auto *action:{newTabAction_,hSplitAction_,vSplitAction_,zoomAction_,closeAction_})menu.addAction(action);
            const QPointer<TerminalView> alive(view);
            view->setOpenContextMenu(&menu);
            menu.exec(view->mapToGlobal(pos));
            if(alive)alive->setOpenContextMenu(nullptr);
        });
        return view;
    }
    void dispatchUi(uint32_t event,uint32_t id=0,int32_t arg=0){
        Q_ASSERT(!projecting_);if(projecting_)return;
        // The stack hides the old page before showing the new one. Keep only
        // the active font configuration alive during that synchronous handoff
        // so the same font/DPI can be reused instead of recalculating hundreds
        // of glyph metrics at every Ctrl+Tab. No hidden pane owns a FontSet.
        const auto beforeState=uiState();
        auto *before=paneWidget(beforeState.pane);
        auto previousFont=before?before->fontLease():std::shared_ptr<const FontSet>{};
        const MytermUiAction *actions=nullptr;
        const size_t count=myterm_ui_event(model_.get(),event,id,arg,&actions);
        if(clipboardLeaseEnabled_){
            const auto afterState=uiState();
            // The Rust reducer determines the next active pane. Revoke before
            // projecting any visibility/focus change, not after the new pane
            // can already accept input from the user.
            if(beforeState.pane!=afterState.pane||beforeState.overview!=afterState.overview)
                clipboardLease_.select(nullptr);
        }
        projecting_=true;
        for(size_t i=0;i<count;++i)project(actions[i]);
        myterm_ui_finish_event(model_.get());projecting_=false;
        updateClipboardLease();
        // If the newly visible configuration differs (or nothing is visible),
        // do not let a dead weak-cache key survive this handoff.
        if(previousFont&&previousFont.use_count()==1){previousFont.reset();pruneFontSets();}
    }
    void retirePane(TerminalView *view){
        discardPaneFrame(pendingRefresh_,pendingDamage_,view);
        view->retire();
    }
    void project(const MytermUiAction &a){
        // Widget topology is only the rendering projection of the validated
        // Rust reducer. Any missing node here is an internal invariant failure.
        switch(a.kind){
        case MYTERM_UI_ADD_GROUP:{
            auto *root=createTerminalSplitter(orientation(a.d),tabs_);
            widgets_.insert(a.b,root);groupRoots_.insert(a.a,root);tabs_->insertWidget(int(a.c),root);break;}
        case MYTERM_UI_ADD_SPLIT:{
            auto *parent=splitWidget(a.b);Q_ASSERT(parent);
            auto *split=createTerminalSplitter(orientation(a.d));
            widgets_.insert(a.a,split);parent->insertWidget(int(a.c),split);break;}
        case MYTERM_UI_ADD_PANE:{
            auto *parent=splitWidget(a.b);Q_ASSERT(parent);
            auto *source=paneWidget(a.d);auto *view=makeView(parent,a.a,source?source->currentDirectory():QByteArray());
            widgets_.insert(a.a,view);parent->insertWidget(int(a.c),view);break;}
        case MYTERM_UI_WRAP_PANE:{
            auto *parent=splitWidget(a.b);auto *original=paneWidget(a.c);Q_ASSERT(parent&&original);
            auto *nested=createTerminalSplitter(orientation(a.d));
            const auto index=parent->indexOf(original);Q_ASSERT(index>=0);
            QWidget *old=parent->replaceWidget(index,nested);
            if(old!=original)qFatal("MyTerm UI projection failed to wrap pane");
            nested->addWidget(original);widgets_.insert(a.a,nested);break;}
        case MYTERM_UI_ORIENT:{auto *split=splitWidget(a.a);Q_ASSERT(split);split->setOrientation(orientation(a.b));break;}
        case MYTERM_UI_EQUALIZE:{auto *split=splitWidget(a.a);Q_ASSERT(split);split->setSizes(QList<int>(split->count(),1));break;}
        case MYTERM_UI_REMOVE_PANE:{auto *view=paneWidget(a.a);Q_ASSERT(view);retirePane(view);notices_.forget(a.a);widgets_.remove(a.a);view->hide();view->setParent(this);view->deleteLater();break;}
        case MYTERM_UI_COLLAPSE:{
            auto *split=splitWidget(a.a);auto *grand=splitWidget(a.b);auto *child=nodeWidget(a.c);Q_ASSERT(split&&grand&&child);
            const int index=grand->indexOf(split);Q_ASSERT(index>=0);
            child->setParent(nullptr);auto *old=grand->replaceWidget(index,child);
            if(old!=split)qFatal("MyTerm UI projection failed to collapse splitter");
            widgets_.remove(a.a);delete old;child->show();break;}
        case MYTERM_UI_REMOVE_SPLIT:{auto *split=splitWidget(a.a);Q_ASSERT(split);widgets_.remove(a.a);delete split;break;}
        case MYTERM_UI_FORGET_NODE:if(auto *view=paneWidget(a.a)){retirePane(view);notices_.forget(a.a);}widgets_.remove(a.a);break;
        case MYTERM_UI_REMOVE_GROUP:{
            auto *page=groupRoots_.value(a.a).data();Q_ASSERT(page);groupRoots_.remove(a.a);
            tabs_->removeWidget(page);page->deleteLater();break;}
        case MYTERM_UI_SET_GROUP:{auto *page=groupRoots_.value(a.a).data();Q_ASSERT(page);tabs_->setCurrentWidget(page);updateActiveTitle();break;}
        case MYTERM_UI_FOCUS:{auto *view=paneWidget(a.a);Q_ASSERT(view);view->setFocus(Qt::ShortcutFocusReason);updateActiveTitle();break;}
        case MYTERM_UI_RESTORE_ZOOM:projectRestoreZoom();break;
        case MYTERM_UI_SET_ZOOM:projectZoom(nodeWidget(a.a),paneWidget(a.b));break;
        case MYTERM_UI_REFRESH_OVERVIEW:projectOverview(a.a);break;
        case MYTERM_UI_SHOW_OVERVIEW:surface_->setCurrentWidget(overview_);overview_->setFocus(Qt::ShortcutFocusReason);break;
        case MYTERM_UI_HIDE_OVERVIEW:surface_->setCurrentWidget(tabs_);overview_->release();break;
        case MYTERM_UI_SELECT_OVERVIEW:overview_->projectSelection(int(a.a));break;
        case MYTERM_UI_SET_FONT:{auto *view=paneWidget(a.a);Q_ASSERT(view);view->setFontPoints(int(a.b));break;}
        case MYTERM_UI_CLOSE_WINDOW:overview_->release();close();break;
        case MYTERM_UI_BEEP:QApplication::beep();break;
        default:qFatal("Unknown MyTerm UI action");
        }
    }
    void newTab(unsigned panes=1,bool inherit=false){dispatchUi(MYTERM_UI_NEW_GROUP,unsigned(inherit),int32_t(panes));}
    void switchGroup(int offset){dispatchUi(MYTERM_UI_SWITCH_GROUP,0,offset);}
    void cyclePane(int offset){dispatchUi(MYTERM_UI_CYCLE_PANE,0,offset);}
    void split(Qt::Orientation value){dispatchUi(MYTERM_UI_SPLIT,0,value==Qt::Vertical?2:1);}
    enum class CloseScope{Pane,Tab,Window};
    std::vector<uint32_t> groupPaneIds(uint32_t group)const{
        if(!group)return {};
        const auto count=myterm_ui_group_panes(model_.get(),group,nullptr,0);
        std::vector<uint32_t> ids(count);
        if(count)myterm_ui_group_panes(model_.get(),group,ids.data(),ids.size());
        return ids;
    }
    std::vector<uint32_t> allPaneIds()const{
        const auto state=uiState();std::vector<uint32_t> ids;ids.reserve(state.panes);
        for(uint32_t i=0;i<state.groups;++i){
            const auto group=groupPaneIds(myterm_ui_group_id(model_.get(),i));
            ids.insert(ids.end(),group.begin(),group.end());
        }
        return ids;
    }
    bool confirmClose(const std::vector<uint32_t> &ids,CloseScope scope){
        if(confirmingClose_)return false;
        uint32_t risk=MYTERM_CLOSE_SAFE;
        for(uint32_t id:ids){
            auto *view=paneWidget(id);
            if(!view)return false;
            const auto current=view->closeRisk();
            if(current==MYTERM_CLOSE_RUNNING){risk=current;break;}
            if(current!=MYTERM_CLOSE_SAFE)risk=MYTERM_CLOSE_UNKNOWN;
        }
        if(risk==MYTERM_CLOSE_SAFE)return true;
        QScopedValueRollback<bool> guard(confirmingClose_,true);
        const QString label=scope==CloseScope::Pane?tr("Close Pane"):
            scope==CloseScope::Tab?tr("Close Tab"):tr("Close Window");
        QMessageBox box(QMessageBox::Warning,label+QStringLiteral("?"),
            risk==MYTERM_CLOSE_RUNNING?
                tr("Commands are still running. Closing this terminal may interrupt them."):
                tr("MyTerm cannot determine whether commands are still running. Closing this terminal may interrupt them."),
            QMessageBox::NoButton,this);
        box.setObjectName(QStringLiteral("mytermRunningClose"));
        box.setTextFormat(Qt::PlainText);
        auto *cancel=box.addButton(QMessageBox::Cancel);
        auto *accept=box.addButton(label,QMessageBox::DestructiveRole);
        accept->setObjectName(QStringLiteral("mytermConfirmClose"));
        box.setDefaultButton(cancel);box.setEscapeButton(cancel);
        box.exec();
        return box.clickedButton()==accept;
    }
    void closeTab(int index){
        if(index<0||confirmingClose_)return;
        const auto id=myterm_ui_group_id(model_.get(),uint32_t(index));
        const auto ids=groupPaneIds(id);
        if(!ids.empty()&&confirmClose(ids,CloseScope::Tab)&&ids==groupPaneIds(id))
            dispatchUi(MYTERM_UI_CLOSE_GROUP,id);
    }
    void closePane(TerminalView *requested=nullptr){
        if(confirmingClose_)return;
        // Freeze the actual target before entering a modal loop. A
        // notification/focus change cannot redirect an accepted close.
        const auto state=uiState();
        const uint32_t id=requested?requested->paneId():(state.overview?state.overview_selected:state.pane);
        if(!livePane(id))return;
        if(confirmClose({id},CloseScope::Pane)&&livePane(id))dispatchUi(MYTERM_UI_CLOSE_PANE,id);
    }
    void changeAllFonts(int step){dispatchUi(MYTERM_UI_FONT_ALL,0,step);}
    unsigned totalViews()const{return uiState().panes;}
    void restoreAllPanes(){dispatchUi(MYTERM_UI_UNZOOM);}
    void toggleOverview(){dispatchUi(MYTERM_UI_TOGGLE_OVERVIEW);}
    void hideOverview(){dispatchUi(MYTERM_UI_CLOSE_OVERVIEW);}
    void choosePreview(int index){
        auto *view=overview_->entries().value(index).view.data();if(view)dispatchUi(MYTERM_UI_CHOOSE_PREVIEW,view->paneId());
    }
    void toggleZoom(){dispatchUi(MYTERM_UI_TOGGLE_ZOOM);}
    void projectOverview(uint32_t selected){
        const auto count=myterm_ui_overview_entries(model_.get(),nullptr,0);
        std::vector<MytermUiEntry> entries(count);myterm_ui_overview_entries(model_.get(),entries.data(),entries.size());
        QList<Overview::Entry> projection;projection.reserve(qsizetype(count));int index=0;
        const auto activeGroup=uiState().group_index;
        QString title;
        for(size_t i=0;i<count;++i){
            const auto &e=entries[i];auto *view=paneWidget(e.pane);Q_ASSERT(view);
            if(e.pane_index==0){
                title=QStringLiteral("Group %1").arg(e.group+1);
                const auto dir=QFileInfo(QString::fromUtf8(view->currentDirectory())).fileName();
                if(!dir.isEmpty())title+=QStringLiteral("  ·  ")+dir;
            }
            projection.append({view,int(e.group),int(e.pane_index),e.group==activeGroup,title});if(e.pane==selected)index=int(i);
        }
        overview_->setEntries(std::move(projection),index);
        if(surface_->currentWidget()==overview_)overview_->setFocus(Qt::ShortcutFocusReason);
    }
    void saveSplitters(QWidget *widget){
        if(auto *splitter=qobject_cast<QSplitter*>(widget)){
            zoomStates_.push_back({splitter,splitter->saveState()});
            for(int i=0;i<splitter->count();++i)saveSplitters(splitter->widget(i));
        }
    }
    static void revealChildren(QWidget *widget){
        if(auto *splitter=qobject_cast<QSplitter*>(widget))
            for(int i=0;i<splitter->count();++i){auto *child=splitter->widget(i);child->show();revealChildren(child);}
    }
    void projectRestoreZoom(){
        if(!zoomRoot_)return;
        QWidget *root=zoomRoot_;zoomRoot_=nullptr;zoomPane_=nullptr;
        revealChildren(root);
        for(auto &state:zoomStates_)if(state.first)state.first->restoreState(state.second);
        zoomStates_.clear();
    }
    void projectZoom(QWidget *root,TerminalView *focus){
        Q_ASSERT(root&&focus);zoomRoot_=root;zoomPane_=focus;saveSplitters(root);
        QWidget *branch=focus;
        while(auto *parent=qobject_cast<QSplitter*>(branch->parentWidget())){
            for(int i=0;i<parent->count();++i)if(parent->widget(i)!=branch)parent->widget(i)->hide();
            if(parent==root)break;
            branch=parent;
        }
    }

    NotificationRouter notices_{this};
    ClipboardPaneLease<TerminalView> clipboardLease_{this};
    QMetaObject::Connection clipboardFocusConnection_;
    QPointer<QWidget> zoomRoot_;
    QPointer<TerminalView> zoomPane_;
    QList<std::pair<QPointer<QSplitter>, QByteArray>> zoomStates_;
    QStackedWidget *tabs_ = nullptr;
    QStackedWidget *surface_=nullptr;
    Overview *overview_=nullptr;
    std::unique_ptr<MytermUiModel,UiDeleter> model_;
    QHash<uint32_t,QPointer<QWidget>> widgets_,groupRoots_;
    bool projecting_=false,confirmingClose_=false;
    QAction *newTabAction_ = nullptr, *closeAction_ = nullptr,
            *hSplitAction_ = nullptr, *vSplitAction_ = nullptr, *zoomAction_ = nullptr;
    QByteArray cwd_, shell_;
    unsigned history_;

};

} // namespace

int main(int argc, char **argv) {
#if defined(__GLIBC__)
    // The GUI and bounded PTY workers do not need one 64 MiB glibc arena
    // reservation per helper thread. Keep an explicit user override intact.
    if(!qEnvironmentVariableIsSet("MALLOC_ARENA_MAX")&&!qEnvironmentVariableIsSet("GLIBC_TUNABLES"))mallopt(M_ARENA_MAX,2);
#endif
    if (QByteArray(argv[0]).split('/').last()=="myterm-test") {
        if(argc==1) return myterm_protocol_test(0);
        if(argc==2 && QByteArray(argv[1])=="--visual") return myterm_protocol_test(1);
        fprintf(argc==2 && QByteArray(argv[1])=="--help"?stdout:stderr,"Usage: myterm-test [--visual]\nRun automatic protocol assertions, or print a live terminal gallery.\n");
        return argc==2 && QByteArray(argv[1])=="--help"?0:2;
    }
    // These modes must never fall through to GUI or shell startup, even
    // when mixed with options that QApplication would consume.
    for (int i = 1; i < argc; ++i) {
        const std::string_view arg(argv[i]);
        if (arg == "--protocol-test" || arg == "--emit-test") {
            if (argc == 2) return myterm_protocol_test(arg == "--emit-test" ? 1 : 0);
            fprintf(stderr, "Use --protocol-test or --emit-test on its own.\n");
            return 2;
        }
    }
    // Leave the application style/palette to the platform theme and the
    // user's configured overrides, so Qt can apply live changes. Terminal
    // glyph/background colors are explicit Ghostty RGB values.
    // Optional Fusion escape hatch only for isolated test environments.
    const bool minimalTheme=qEnvironmentVariable("MYTERM_DESKTOP_THEME")=="0";
    const bool hadTheme=qEnvironmentVariableIsSet("QT_QPA_PLATFORMTHEME"),hadStyle=qEnvironmentVariableIsSet("QT_STYLE_OVERRIDE");
    const QByteArray originalTheme=qgetenv("QT_QPA_PLATFORMTHEME"),originalStyle=qgetenv("QT_STYLE_OVERRIDE");
    if(minimalTheme){qputenv("QT_QPA_PLATFORMTHEME","generic");qputenv("QT_STYLE_OVERRIDE","Fusion");}
    QApplication app(argc, argv);
    if(minimalTheme){
        app.setStyle("Fusion");
        if(hadTheme)qputenv("QT_QPA_PLATFORMTHEME",originalTheme);else qunsetenv("QT_QPA_PLATFORMTHEME");
        if(hadStyle)qputenv("QT_STYLE_OVERRIDE",originalStyle);else qunsetenv("QT_STYLE_OVERRIDE");
    }
    // One process-owned controller, native Qt chrome and one real revision.
    // The guarded target outlives the controller; before Window construction
    // and after destruction no app-specific QAction cache can be touched.
    QPointer<Window> themeWindow;
    std::unique_ptr<smallthingz::DesktopUi> desktopUi;
    if(!minimalTheme){
        smallthingz::DesktopThemeOptions options;
        options.stylePolicy=smallthingz::DesktopStylePolicy::Native;
        options.onRevision=[&themeWindow](smallthingz::EffectiveThemeRevision change){
            if(themeWindow)themeWindow->desktopThemeChanged(change);
        };
        desktopUi=std::make_unique<smallthingz::DesktopUi>(app,std::move(options));
    }else smallthingz::refreshTooltipPalette(app.palette());
    QCoreApplication::setApplicationName(QStringLiteral("myterm"));
#ifdef MYTERM_BUILD_VERSION
    QCoreApplication::setApplicationVersion(QStringLiteral(MYTERM_BUILD_VERSION));
#else
    QCoreApplication::setApplicationVersion(QStringLiteral("0.1.0"));
#endif
    QCommandLineParser parser;
    parser.setApplicationDescription(QStringLiteral("Lean native terminal emulator"));
    parser.addHelpOption();
    parser.addVersionOption();
    QCommandLineOption cwd(QStringList{QStringLiteral("d"), QStringLiteral("cwd")},
                           QStringLiteral("Initial shell directory"), QStringLiteral("directory"));
    QCommandLineOption shell(QStringLiteral("shell"), QStringLiteral("Shell executable"), QStringLiteral("path"));
    QCommandLineOption history(QStringLiteral("history"), QStringLiteral("Maximum scrollback lines"), QStringLiteral("lines"), QStringLiteral("2000"));
    QCommandLineOption selfTest(QStringLiteral("self-test"), QStringLiteral("Run isolated graphical/PTY smoke test and exit"));
    QCommandLineOption panes(QStringLiteral("panes"), QStringLiteral("Initial pane count"), QStringLiteral("count"), QStringLiteral("1"));
    QCommandLineOption focused(QStringLiteral("focused"), QStringLiteral("Start with the focused pane expanded"));
    QCommandLineOption allPanes(QStringLiteral("all-panes"), QStringLiteral("Show all panes initially (default)"));
    QCommandLineOption size(QStringLiteral("size"), QStringLiteral("Initial logical window size WIDTHxHEIGHT"), QStringLiteral("size"), QStringLiteral("900x600"));
    QCommandLineOption fontSize(QStringLiteral("font-size"), QStringLiteral("Terminal point size (7..30)"), QStringLiteral("points"), QStringLiteral("12"));
    QCommandLineOption selectionTest("selection-bench","Compare full-window versus damaged-row selection raster work in a fixture");
    QCommandLineOption damageTest("damage-test","Verify partial paint parity and count raster traversal in a fixture");
    QCommandLineOption themeTest("theme-test","Verify real live platform palette and style changes using a private application fixture");
    QCommandLineOption notificationTest("self-test-notifications","Verify actual D-Bus delivery on an expressly private test bus");
    QCommandLineOption retireTest("retire-test","Verify nonblocking pane-group retirement and PTY reaping (private fixture)");
    QCommandLineOption closeTest("close-confirmation-test","Verify native close confirmations on owned synthetic PTYs (private fixture)");
    QCommandLineOption dropTest("file-drop-test","Verify native local URI drop to own private synthetic PTY");
    QCommandLineOption protocolTest("protocol-test","Run deterministic VT and image protocol assertions without a display");
    QCommandLineOption emitTest("emit-test","Display a color/Unicode/Kitty PNG gallery in the current terminal");
    parser.addOptions({cwd, shell, history, selfTest, panes, focused, allPanes, size, fontSize, protocolTest, emitTest, notificationTest, selectionTest, damageTest, themeTest, retireTest, closeTest, dropTest});
    parser.process(app);
    if (parser.isSet(protocolTest) || parser.isSet(emitTest)
            || !parser.positionalArguments().isEmpty()) {
        qCritical("Unexpected arguments. See myterm --help for usage.");
        return 2;
    }
    bool ok = false;
    uint lines = parser.value(history).toUInt(&ok);
    if (!ok || lines > 10000) {
        qCritical("Invalid scrollback budget (0..10000 lines)");
        return 2;
    }
    bool panesOk = false, fontOk = false, widthOk = false, heightOk = false;
    uint paneCount = parser.value(panes).toUInt(&panesOk);
    uint points = parser.value(fontSize).toUInt(&fontOk);
    const auto dimensions = parser.value(size).split(QLatin1Char('x'));
    int width = dimensions.size() == 2 ? dimensions[0].toInt(&widthOk) : 0;
    int height = dimensions.size() == 2 ? dimensions[1].toInt(&heightOk) : 0;
    if (!panesOk || paneCount < 1 || paneCount > INT32_MAX || !fontOk || points < 7 || points > 30
            || !widthOk || !heightOk || width < 160 || height < 100 || width > 8192 || height > 8192
            || (parser.isSet(focused) && parser.isSet(allPanes))) {
        qCritical("Invalid pane count, font size, window size or focus mode");
        return 2;
    }
    const bool notificationTesting=parser.isSet(notificationTest);
    if(notificationTesting && qEnvironmentVariable("MYTERM_PRIVATE_TEST_BUS")!="1") return 2;
    const bool selectionTesting=parser.isSet(selectionTest);
    const bool damageTesting=parser.isSet(damageTest);
    const bool themeTesting=parser.isSet(themeTest);
    const bool retireTesting=parser.isSet(retireTest);
    const bool closeTesting=parser.isSet(closeTest);
    if(closeTesting&&(qEnvironmentVariable("MYTERM_PRIVATE_CLOSE_TEST")!="1"||qEnvironmentVariable("HOME")!="/fixture/home"||QFileInfo::exists("/home/a")))return 2;
    const bool dropTesting=parser.isSet(dropTest);
    if(dropTesting){
        const bool native=qEnvironmentVariable("MYTERM_NATIVE_FILE_DROP")=="1";
        if(qEnvironmentVariable("MYTERM_PRIVATE_DROP_TEST")!="1")return 2;
        if(native){
            if(!QGuiApplication::platformName().startsWith("wayland")||QFileInfo::exists("/home/a")||
               !qEnvironmentVariableIsSet("WAYLAND_DISPLAY"))return 2;
        }else if(!QGuiApplication::platformName().startsWith("offscreen"))return 2;
    }
    const bool testing = parser.isSet(selfTest) || notificationTesting || selectionTesting || damageTesting || themeTesting || retireTesting || closeTesting || dropTesting;
    // Declared before Window so Qt destroys all widgets/sessions first (also
    // on early return). Only process exit, not a pane close or event, waits
    // for the existing PTY workers to finish their bounded shutdown grace.
    struct WaitWorkersOnExit{~WaitWorkersOnExit(){myterm_wait_workers(1000);}} waitWorkers;
    Window window(parser.value(cwd).toUtf8(),
                  testing ? QByteArray("/bin/sh") : parser.value(shell).toUtf8(), lines,
                  paneCount, parser.isSet(focused), QSize(width, height), points, bool(desktopUi));
    themeWindow=&window;
    if(!window.activeView()){qCritical("Cannot allocate the requested initial pane topology");return 2;}
    window.show();
    TestNotificationSink sink;
    // Keep the release gate focused on the changed frozen overview lifetime;
    // the ordinary self-test continues to cover the full historical suite.
    if(parser.isSet(selfTest)&&qEnvironmentVariable("MYTERM_TEST_EXITED_PANE_ONLY")=="1"){
        app.processEvents();
        const bool ok=paneCount==1&&window.verifyExitedSession()&&window.verifyLastExitedSession();
        if(ok)fprintf(stderr,"MyTerm real exited-pane EOF/Enter/Escape, selection, scroll and footer PASS\n");
        return ok?0:1;
    }
    if(parser.isSet(selfTest)&&qEnvironmentVariable("MYTERM_TEST_OVERVIEW_RETENTION_ONLY")=="1"){
        app.processEvents();
        return paneCount==1&&window.verifyFrozenOverview()?0:1;
    }
    if(dropTesting){
        app.processEvents();
        return paneCount==1&&window.activeView()->verifyFileDrop()?0:1;
    }
    if(retireTesting){
        if(qEnvironmentVariable("MYTERM_TEST_FRAME_RETIRE_ONLY")=="1"){
            app.processEvents();return paneCount==1&&window.verifyPendingFrameRetirement()?0:1;
        }
        return window.verifyNonblockingRetire()?0:1;
    }
    if(closeTesting){
        return paneCount==1&&window.verifyCloseConfirmation()?0:1;
    }
    if(themeTesting){
        const auto requested=qEnvironmentVariable("QT_STYLE_OVERRIDE");
        if(!minimalTheme&&!requested.isEmpty()&&app.style()->objectName().compare(requested,Qt::CaseInsensitive)!=0){
            qCritical("MyTerm did not honor requested native Qt style");return 1;
        }
        QCoreApplication::processEvents();
        const auto iconTheme=qEnvironmentVariable("MYTERM_EXPECT_ICON_THEME");
        if(!iconTheme.isEmpty()&&(QIcon::themeName()!=iconTheme||!window.verifyMenuIcons()))return 1;
        if(!iconTheme.isEmpty())fprintf(stderr,"MyTerm exact native seven menu icon pixmaps PASS (theme=%s)\n",qPrintable(iconTheme));
        return window.verifyLiveTheme()?0:1;
    }
    if(damageTesting&&qEnvironmentVariable("MYTERM_TEST_SCROLL_THUMB_ONLY")=="1"){
        auto *view=window.activeView();if(!view||!view->ready())return 1;
        return view->verifyLongHistoryScrollThumb()?0:1;
    }
    if(damageTesting) {
        auto *view=window.activeView();if(!view||!view->ready())return 1;
        if(qEnvironmentVariable("MYTERM_TEST_CURSOR_COLOR_ONLY")=="1")return view->verifyCursorColor()?0:1;
        return view->verifyBrailleGrid()&&view->verifyBlockGrid()&&view->verifyBlockPreview()&&view->verifyDamagePainting()&&view->verifyGraphemeOverflow()&&view->verifyStaticImageDamage()&&view->verifyCursorColor()?0:1;
    }
    if(notificationTesting) {
        // Separate authentic private service owner, like a desktop daemon,
        // so method receipts have the real unique D-Bus sender.
        auto bus=QDBusConnection::connectToBus(QDBusConnection::SessionBus,"myterm-private-notification-owner");
        if(!bus.isConnected()||!bus.registerService("org.freedesktop.Notifications") || !bus.registerVirtualObject("/org/freedesktop/Notifications",&sink))return 2;
        auto *view=window.activeView();if(!view||!view->ready())return 1;
        QTimer::singleShot(80,view,[view] {
            view->sendInput("printf '\\033]9;fixture-one\\007\\033]777;notify;Codex <done> & ready;fixture-two & <done>\\007\\033]99;;fixture-three\\007\\033]9;4;1;50\\007\\007'\n");
        });
        QTimer::singleShot(700,&window,[&sink,&window,bus] {
            if(sink.correct && sink.received==3 && Window::verifyNotificationReceiptBounds() && window.verifyNotificationActions(sink,bus)
               && window.verifyNotificationOwnerChange(sink,bus)&&window.verifyNotificationBufferedOwnerChange()&&window.verifyNotificationSpoof()&&Window::verifyNotificationTransportReconnect()){
                fprintf(stderr,"MyTerm real D-Bus notification text and stable hidden pane action PASS\n");QCoreApplication::exit(0);
            }
            else{fprintf(stderr,"MyTerm notification failure count=%d correct=%d\n",sink.received,int(sink.correct));QCoreApplication::exit(1);}
        });
        return app.exec();
    }
    if(selectionTesting) {
        auto *view=window.activeView();if(!view||!view->ready())return 1;
        QTimer::singleShot(50,view,[view] {
            view->sendInput("i=0; while [ $i -lt 130 ]; do printf 'A quick brown fox jumps over a lazy dog - line %03d: 0123456789 abcdefghijklmnopqrstuvwxyz\\n' \"$i\"; i=$((i+1)); done; printf '\\033[31m%s%s\\033[0m\\n' MYTERM_SELECTION_ READY\n");
        });
        auto *timer=new QTimer(&window);timer->setInterval(20);
        QObject::connect(timer,&QTimer::timeout,&window,[view,timer]{
            if(!view->visibleColoredMarker(QStringView(u"MYTERM_SELECTION_READY")))return;
            timer->stop();QCoreApplication::exit(view->verifySelectionPerformance()?0:1);
        });timer->start();
        QTimer::singleShot(5000,&window,[]{QCoreApplication::exit(1);});
        return app.exec();
    }
    if (testing) {
        window.activateWindow();
        QElapsedTimer activation; activation.start();
        while(!window.isActiveWindow() && activation.elapsed()<200) {app.processEvents(); QThread::msleep(5);}
        app.processEvents();
        if (!window.verifyKittyBindings(window.isActiveWindow())) { fprintf(stderr,"MyTerm Kitty tab bindings self-test failed\n"); return 1; }
        if(!window.verifyDamageRequestCoalescing()){fprintf(stderr,"MyTerm damage request coalescing failed\n");return 1;}
        if(!window.verifyOverviewActions()){fprintf(stderr,"MyTerm overview close/new/compact group self-test failed\n");return 1;}
        if(paneCount==1&&(!window.verifyFrozenOverview()||!window.verifyHiddenVisualResume()||!window.verifyMenuIcons())){
            fprintf(stderr,"MyTerm frozen overview/hidden resume/native menu self-test failed\n");return 1;
        }
        if(paneCount==1&&!window.verifyFontTransitionReuse()){fprintf(stderr,"MyTerm font handoff/eviction self-test failed\n");return 1;}
        if(paneCount==1&&!window.verifyActiveTitle()){fprintf(stderr,"MyTerm active title self-test failed\n");return 1;}
        if (!window.verifyAppMouse()) { fprintf(stderr,"MyTerm app mouse routing self-test failed\n"); return 1; }
        if (!window.verifyExitedSession()) { fprintf(stderr,"MyTerm exited session retention/Enter/Escape/Ctrl+D close self-test failed\n"); return 1; }
        if (!window.verifyZoom()) { fprintf(stderr,"MyTerm pane zoom/restore self-test failed\n"); return 1; }
        auto *view = window.activeView();
        if(view)view->reportFont();
        if (!view || !view->ready()) { qCritical("MyTerm self-test could not create shell"); return 1; }
        if(!view->verifyDamagePainting())return 1;
        // Exercise the same input handler and render buffer as interactive use;
        // split the sentinel in the command so PTY echo cannot satisfy it.
        QByteArray pixels;
        for (int n = 0; n < 4; ++n) pixels.append("\x11\xe7\x49\xff", 4);
        QImage fixture(2,2,QImage::Format_RGBA8888); fixture.fill(QColor(111,39,219));
        QByteArray png; QBuffer buffer(&png); buffer.open(QIODevice::WriteOnly);
        if(!fixture.save(&buffer,"PNG")) return 1;
        const QString cmd = QStringLiteral("printf '\\033[31m%s%s\\033[0m\\n' MYTERM_UI_ PASS; printf '\\033_Ga=T,f=32,s=2,v=2,c=1,r=1,q=2;%s\\033\\\\' '%1'; printf '\\033_Ga=T,f=100,c=1,r=1,q=2;%s\\033\\\\' '%2'")
            .arg(QString::fromLatin1(pixels.toBase64()),QString::fromLatin1(png.toBase64()));
        QTimer::singleShot(50, view, [view, cmd] {
            QKeyEvent text(QEvent::KeyPress, 0, Qt::NoModifier, cmd);
            QApplication::sendEvent(view, &text);
            QKeyEvent enter(QEvent::KeyPress, Qt::Key_Return, Qt::NoModifier);
            QApplication::sendEvent(view, &enter);
        });
        auto *timer = new QTimer(&window);
        timer->setInterval(20);
        QObject::connect(timer, &QTimer::timeout, &window, [view, timer, &window] {
            if (view->visibleColoredMarker(QStringView(u"MYTERM_UI_PASS")) && view->visibleGraphicsMarker()) {
                timer->stop();
                if(!view->verifySelectionMarker(QStringView(u"MYTERM_UI_PASS"))){fprintf(stderr,"MyTerm selection marker test failed\n");QCoreApplication::exit(1);return;}
                if(!window.verifyPreviewContent()){fprintf(stderr,"MyTerm overview image pixel test failed\n");QCoreApplication::exit(1);return;}
                if(!view->verifyCrossScrollSelection()){fprintf(stderr,"MyTerm cross-scroll selection test failed\n");QCoreApplication::exit(1);return;}
                if(!view->verifyScrollThumb()){fprintf(stderr,"MyTerm scroll overlay test failed\n");QCoreApplication::exit(1);return;}
                view->repaint();
                if(!window.verifyLastExitedSession()){fprintf(stderr,"MyTerm closing final exited session failed\n");QCoreApplication::exit(1);return;}
                qInfo("MyTerm graphical/PTY smoke test PASS (colored cells, pure black and rendered Kitty RGBA/PNG pixels)");
                QCoreApplication::exit(0);
            }
        });
        timer->start();
        QTimer::singleShot(4000, &window, [] {
            qCritical("MyTerm graphical/PTY smoke test timed out");
            QCoreApplication::exit(1);
        });
    }
    return app.exec();
}
