#include "myterm.h"
#include "keys.hpp"
#include "wayland_trim.hpp"

#include <QAction>
#include <QApplication>
#include <QByteArray>
#include <QBuffer>
#include <QClipboard>
#include <QCommandLineParser>
#include <QContextMenuEvent>
#include <QFocusEvent>
#include <QFontDatabase>
#include <QFontMetrics>
#include <QInputMethodEvent>
#include <QKeyEvent>
#include <QMainWindow>
#include <QMenu>
#include <QMouseEvent>
#include <QPainter>
#include <QPointer>
#include <QFontMetricsF>
#include <QHash>
#include <QImage>
#include <QResizeEvent>
#include <QScrollBar>
#include <QSocketNotifier>
#include <QSplitter>
#include <QStackedWidget>
#include <QWindow>
#include <QRegion>
#include <QDBusConnection>
#include <QDBusPendingCall>
#include <QDBusVirtualObject>
#include <QDBusMessage>
#include <QVariantMap>
#include <QFontInfo>
#include <QTemporaryDir>
#include <QTemporaryFile>
#include <QMimeData>
#include <QDir>
#include <QProcess>

#include <QTimer>
#include <QElapsedTimer>
#include <QThread>
#include <QWheelEvent>

#include <algorithm>
#include <cstdint>
#include <memory>
#include <optional>
#include <functional>
#include <limits>
#include <cmath>
#include <vector>
#if defined(__GLIBC__)
#include <malloc.h>
#endif

namespace {
constexpr int margin = 0;
constexpr int maxCols = 512;
constexpr int maxRows = 256;
constexpr int maxPasteBytes = 64 * 1024;
constexpr QRgb background = 0xff000000;


QColor rgb(uint32_t value) { return QColor::fromRgb(value & 0xffffffu); }
struct SessionDeleter {
    void operator()(MytermSession *session) const { myterm_free(session); }
};
using Session = std::unique_ptr<MytermSession, SessionDeleter>;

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


class TerminalView final : public QWidget {
    struct PaintWork { size_t bgCells=0, fgCells=0, grayPixels=0; };
public:
    explicit TerminalView(const QByteArray &cwd, const QByteArray &shell,
                          unsigned history, unsigned fontSize, QWidget *parent = nullptr)
        : QWidget(parent), session_(myterm_new(80, 24, history,
                    cwd.isEmpty() ? nullptr : cwd.constData(),
                    shell.isEmpty() ? nullptr : shell.constData())) {
        setFocusPolicy(Qt::StrongFocus);
        setAttribute(Qt::WA_OpaquePaintEvent);
        setAttribute(Qt::WA_InputMethodEnabled);
        setMouseTracking(true);
        setSizePolicy(QSizePolicy::Expanding, QSizePolicy::Expanding);
        fontSize_ = static_cast<int>(fontSize);
        updateMetrics();
        if (!session_) {
            error_ = QString::fromUtf8(myterm_last_error());
            if (error_.isEmpty()) error_ = QStringLiteral("Unable to open terminal session");
            return;
        }

        const int fd = myterm_fd(session_.get());
        if (fd >= 0) {
            notifier_ = new QSocketNotifier(fd, QSocketNotifier::Read, this);
            connect(notifier_, &QSocketNotifier::activated, this, [this] {
                // Drain the edge even for hidden panes. Hidden panes retain the
                // terminal model/PTY, but allocate no UI grid.
                myterm_drain(session_.get());
                dispatchNotices();
                if (isVisible()) {
                    snapshotDirty_=true;
                    if(!snapshotQueued_){snapshotQueued_=true;QTimer::singleShot(0,this,[this]{snapshotQueued_=false;if(isVisible()&&snapshotDirty_)refresh();});}
                }
                else if(previewChanged_) previewChanged_();
            });
        } else {
            error_ = QStringLiteral("Terminal readiness descriptor unavailable");
        }
    }

    ~TerminalView() override {
        if (notifier_) notifier_->setEnabled(false);
    }

    QSize sizeHint() const override { return {80 * cellWidth_ + 2 * margin, 24 * cellHeight_ + 2 * margin}; }
    QSize minimumSizeHint() const override { return {2 * cellWidth_ + 2 * margin, cellHeight_ + 2 * margin}; }

    bool ready() const { return session_ != nullptr && error_.isEmpty(); }
    bool exited() const { return meta_.exited != 0; }
    uint32_t exitCode() const { return meta_.exit_code; }
    void setExitCallback(std::function<void()> cb) {exitCallback_=std::move(cb);}
    const FontSet *fontIdentity() const {return fontSet_.get();}
    void reportFont() const {if(fontSet_)fprintf(stderr,"MyTerm font %s %dpt, grid %dx%d, DPI %d\n",QFontInfo(fontSet_->normal).family().toUtf8().constData(),fontSize_,cellWidth_,cellHeight_,logicalDpiY());}
    void setZoomCallback(std::function<void()> cb) {zoomCallback_=std::move(cb);}
    void setGroupCallback(std::function<void(int)> cb){groupCallback_=std::move(cb);}
    void dispatchNotices() {
        MytermNotice notice{};
        while(session_ && myterm_take_notification(session_.get(), &notice)) {
            if(notice.kind==2 && !myterm_foreground_codex(session_.get())) continue;
            QString title=QString::fromUtf8(reinterpret_cast<const char*>(notice.title),notice.title_len);
            QString body=QString::fromUtf8(reinterpret_cast<const char*>(notice.body),notice.body_len);
            if(notice.kind==2){title="Codex";body="Codex needs attention.";}
            if(title.isEmpty())title="MyTerm";
            QDBusMessage message=QDBusMessage::createMethodCall("org.freedesktop.Notifications","/org/freedesktop/Notifications","org.freedesktop.Notifications","Notify");
            message.setArguments({QString("MyTerm"),QVariant::fromValue(quint32(0)),QString("myterm"),title.toHtmlEscaped(),body.toHtmlEscaped(),QStringList{},QVariantMap{{"desktop-entry",QString("myterm")}},int(-1)});
            QDBusConnection::sessionBus().asyncCall(message);
        }
    }
    void setDamageCallback(std::function<void(const QRegion &)> cb) {damageCallback_=std::move(cb);}
    void setPreviewCallback(std::function<void()> cb){previewChanged_=std::move(cb);}
    int previewFontSize()const{return fontSize_;}
    bool paintPreview(QPainter &painter,const QRect &target,std::vector<MytermCell> &scratch,QString &text,const std::shared_ptr<const FontSet>&font) {
        if(!session_ || target.isEmpty())return false;
        MytermSnapshot meta{};
        size_t n=myterm_snapshot(session_.get(),scratch.data(),scratch.size(),&meta);
        if(n>size_t(maxCols)*maxRows || !n)return false;
        if(n>scratch.size()){scratch.resize(n);n=myterm_snapshot(session_.get(),scratch.data(),scratch.size(),&meta);}
        // Hidden groups never retain an extra Ghostty render state or font set
        // merely because they were previewed. The scratch vector is shared.
        struct Release {MytermSession *session;bool hidden;~Release(){if(hidden)myterm_release_render_cache(session);} } release{session_.get(),!isVisible()};
        if(n>scratch.size() || n!=size_t(meta.cols)*meta.rows || !meta.cols || !meta.rows)return false;
        if(!font)return false;
        const qreal baseWidth=meta.cols*font->cellWidth,baseHeight=meta.rows*font->cellHeight;
        const qreal scale=std::min(target.width()/baseWidth,target.height()/baseHeight);
        if(scale<=0)return false;
        painter.save();painter.setClipRect(target,Qt::IntersectClip);
        painter.fillRect(target,Qt::black);
        painter.translate(target.x()+(target.width()-baseWidth*scale)/2,target.y()+(target.height()-baseHeight*scale)/2);
        painter.scale(scale,scale);
        const int cw=font->cellWidth,ch=font->cellHeight;
        const auto images=[&](uint32_t layer){
            if(!meta.has_images)return;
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
                if(!cell.ch || cell.ch==' ' || (cell.flags&MYTERM_SPACER)){++col;continue;}
                const uint32_t fg=cell.fg, style=cell.flags&(MYTERM_BOLD|MYTERM_ITALIC);
                const int x=int(col)*cw;
                painter.setPen(rgb(fg));
                painter.setFont(font->styles[(style&MYTERM_BOLD?1:0)|(style&MYTERM_ITALIC?2:0)]);
                text.clear();
                if(asciiCell(cell)){
                    do{appendCell(text,cells[col]);++col;}while(col<meta.cols&&asciiCell(cells[col])&&cells[col].fg==fg&&(cells[col].flags&(MYTERM_BOLD|MYTERM_ITALIC))==style);
                }else{appendCell(text,cell);++col;}
                painter.drawText(QPointF(x,int(row)*ch+font->baseline),text);
            }
        }
        images(2);
        painter.restore();
        return true;
    }
    void schedulePaint(const QRegion &damage) {
        if(damage.isEmpty())return;
        if(damageCallback_)damageCallback_(damage);else update(damage);
    }
    void schedulePaint() {schedulePaint(QRegion(rect()));}
    QByteArray currentDirectory() const {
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
        if(!selectionActive_ || selectionRange().second-selectionRange().first!=4){fprintf(stderr,"mouse local selection: active=%d span=%zu\n",int(selectionActive_),selectionRange().second-selectionRange().first);return false;}
        clearSelection();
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
            QMouseEvent move(QEvent::MouseMove,b,mapToGlobal(b.toPoint()),Qt::NoButton,Qt::LeftButton,Qt::NoModifier);
            QApplication::sendEvent(this,&move);
            QMouseEvent release(QEvent::MouseButtonRelease,b,mapToGlobal(b.toPoint()),Qt::LeftButton,Qt::NoButton,Qt::NoModifier);
            QApplication::sendEvent(this,&release);
            const QColor fg=effectiveFg(start),bg=effectiveBg(start);
            const bool exact=selectionActive_ && selectionRange()==std::make_pair(start,start+n-1)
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
            if(!selectionActive_||selectionRange()!=std::make_pair(start,start+n-1)){clearSelection();return false;}
            QKeyEvent ctrl(QEvent::KeyPress,Qt::Key_Control,Qt::ControlModifier);
            QKeyEvent shift(QEvent::KeyPress,Qt::Key_Shift,Qt::ControlModifier|Qt::ShiftModifier);
            QApplication::sendEvent(this,&ctrl);QApplication::sendEvent(this,&shift);
            if(!selectionActive_||selectionRange()!=std::make_pair(start,start+n-1)){clearSelection();return false;}
            QKeyEvent copyKey(QEvent::KeyPress,Qt::Key_C,Qt::ControlModifier|Qt::ShiftModifier);
            QApplication::sendEvent(this,&copyKey);
            if(QGuiApplication::platformName()=="offscreen"&&QApplication::clipboard()->text()!=marker){clearSelection();return false;}
            QKeyEvent shiftUp(QEvent::KeyRelease,Qt::Key_Shift,Qt::ControlModifier);
            QKeyEvent ctrlUp(QEvent::KeyRelease,Qt::Key_Control,Qt::NoModifier);
            QApplication::sendEvent(this,&shiftUp);QApplication::sendEvent(this,&ctrlUp);
            const bool kept=selectionActive_&&selectionRange()==std::make_pair(start,start+n-1);
            if(!kept){clearSelectionDamage();return false;}
            syncPending();
            if(!selectionActive_)return false;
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
            const bool cleared=!selectionActive_&&localDamage==oldDamage;
            localDamage=QRegion{};
            pressKey(Qt::Key_Right);
            const bool noRedundantPaint=localDamage.isEmpty();
            damageCallback_=std::move(previousCallback);
            lastDoubleClick_.invalidate();
            fprintf(stderr,"MyTerm key damage cleared_rows=%d no_redundant_paint=%d\n",int(cleared),int(noRedundantPaint));
            return cleared&&noRedundantPaint;
        }
        return false;
    }
    // A deterministic raster oracle uses the same paintContents/visitImage
    // entry points as the widget, with no readback or counters in normal use.
    bool verifyDamagePainting() {
        const auto savedMeta=meta_;
        auto savedCells=std::move(cells_);
        const bool savedSelection=selectionActive_;
        meta_={};meta_.cols=240;meta_.rows=12;meta_.cursor_shape=MYTERM_CURSOR_HIDDEN;
        selectionActive_=false;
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
        meta_=savedMeta;cells_=std::move(savedCells);selectionActive_=savedSelection;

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
            selectionActive_=true;selecting_=true;selectionAnchor_=selectionEnd_=0;
            repaint();
            for(int row=1;row<=steps;++row) {
                QElapsedTimer timer;timer.start();
                const size_t next=size_t(row)*meta_.cols+meta_.cols/2;
                const std::pair<size_t,size_t> changed=std::minmax(selectionEnd_,next);
                selectionEnd_=next;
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
    bool pasteForCodex() {
        if (!session_ || !myterm_foreground_codex(session_.get())) return false;
        const auto *mime = QApplication::clipboard()->mimeData();
        if (!mime) return true;
        for (const auto &format : {QStringLiteral("image/png"), QStringLiteral("image/jpeg"), QStringLiteral("image/webp")}) {
            if (!mime->hasFormat(format)) continue;
            const QByteArray data = mime->data(format);
            if (data.isEmpty()) continue;
            if (data.size() > 32 * 1024 * 1024) { QApplication::beep(); return true; }
            if (!attachmentDir_) attachmentDir_ = std::make_unique<QTemporaryDir>(QDir::tempPath()+"/myterm-codex-XXXXXX");
            if (!attachmentDir_->isValid()) { QApplication::beep(); return true; }
            const QString suffix = format.section('/', 1);
            QTemporaryFile file(attachmentDir_->filePath("image-XXXXXX."+suffix));
            if (!file.open() || file.write(data)!=data.size() || !file.flush()) { QApplication::beep(); return true; }
            const auto path = file.fileName().toUtf8();
            file.close();
            if (sendInput(path)) file.setAutoRemove(false);
            return true;
        }
        paste(); return true;
    }

    bool sendInput(const QByteArray &bytes, bool returnToBottom = true) {
        if (!ready() || exited() || bytes.isEmpty()) return false;
        if (!myterm_input(session_.get(), reinterpret_cast<const uint8_t *>(bytes.constData()),
                          static_cast<size_t>(bytes.size()))) {
            QApplication::beep();
            return false;
        }
        if (returnToBottom && meta_.display_offset) {
            myterm_scroll_bottom(session_.get());
            clearSelection();
            refresh();
        }
        return true;
    }

    QString visibleText() const {
        QString result;
        if (!meta_.cols || !meta_.rows || cells_.size() != static_cast<size_t>(meta_.cols) * meta_.rows)
            return result;
        for (uint32_t row = 0; row < meta_.rows; ++row) {
            for (uint32_t col = 0; col < meta_.cols; ++col) {
                auto &cell = cells_[static_cast<size_t>(row) * meta_.cols + col];
                if (cell.flags & MYTERM_SPACER) continue;
                appendCell(result, cell);
            }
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
        syncPending();
        if (!selectionActive_ || !meta_.cols || cells_.empty()) return;
        const auto [first, last] = selectionRange();
        QString result;
        result.reserve(qsizetype(std::min(last-first+1,cells_.size())));
        for (size_t index = first; index <= last && index < cells_.size(); ++index) {
            const MytermCell &cell = cells_[index];
            if (!(cell.flags & MYTERM_SPACER)) appendCell(result, cell);
            if ((index + 1) % meta_.cols == 0 && index != last && !(cell.flags&MYTERM_WRAPPED_ROW)) {
                while (result.endsWith(QLatin1Char(' '))) result.chop(1);
                result.append(QLatin1Char('\n'));
            }
        }
        while (result.endsWith(QLatin1Char(' '))) result.chop(1);
        if (!result.isEmpty()) QApplication::clipboard()->setText(result);
    }

    void paste(QClipboard::Mode source = QClipboard::Clipboard) {
        syncPending();
        const auto text = QApplication::clipboard()->text(source);
        if (text.size() > maxPasteBytes) { QApplication::beep(); return; }
        QByteArray bytes = text.toUtf8();
        if (bytes.isEmpty()) return;
        const bool bracketed = meta_.mode & MYTERM_BRACKETED_PASTE;
        // The bracket end marker is an executable terminal escape. Do not let
        // pasted escape sequences prematurely escape bracketed paste.
        if (bracketed) {
            bytes.replace(QByteArray("\x1b", 1), QByteArray());
            bytes.prepend("\x1b[200~");
            bytes.append("\x1b[201~");
        } else {
            bytes.replace("\r\n", "\n");
            bytes.replace('\n', '\r');
        }
        if (bytes.size() > maxPasteBytes) { QApplication::beep(); return; }
        sendInput(bytes);
    }

    void changeFont(int steps) { setFontPoints(fontSize_ + steps); }
    void setFontPoints(int requested) {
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
    void paintEvent(QPaintEvent *event) override {
        syncPending();
        if (!fontSet_) updateMetrics();
        QPainter painter(this);
        paintContents(painter,event->region());
    }

    // QPainter already has the system damage clip. Limit model traversal and
    // image conversion too, while retaining complete shaped ASCII runs.
    void paintContents(QPainter &painter,const QRegion &damage,PaintWork *work=nullptr) {
        if(damage.isEmpty())return;
        const QRect dirty=damage.boundingRect();
        painter.fillRect(dirty, defaultBg_);
        if (!error_.isEmpty()) {
            painter.setFont(fontSet_->normal);
            painter.setPen(QColor(255, 115, 115));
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
                if (cell.flags & MYTERM_SPACER || cell.ch == 0 || cell.ch == ' ') {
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
                    const int span = (cell.flags & MYTERM_WIDE) && col + 1 < meta_.cols ? 2 : 1;
                    glyph_.clear();
                    appendCell(glyph_, cell);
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
        drawCursor(painter);
        if (meta_.exited) {
            painter.setFont(fontSet_->normal);
            painter.setPen(QColor(210, 160, 110));
            const QString status = meta_.exit_code == UINT32_MAX ? QStringLiteral("Shell exited — Enter to close")
                : QStringLiteral("Shell exited (%1) — Enter to close").arg(meta_.exit_code);
            const QRect badge = QFontMetrics(fontSet_->normal, this).boundingRect(status).adjusted(-6, -4, 6, 4);
            const QRect box(std::max(margin,width() - badge.width() - margin), margin,
                            std::min(badge.width(),std::max(0,width()-2*margin)), badge.height());
            painter.fillRect(box, QColor::fromRgba(background));
            painter.drawText(box, Qt::AlignCenter, status);
        }
    }

    bool event(QEvent *event) override {
        if(event->type()==QEvent::UngrabMouse) finishMouseGesture();
        if(event->type()==QEvent::ContextMenu) {
            auto *menu=static_cast<QContextMenuEvent*>(event);
            syncPending();
            if(menu->reason()==QContextMenuEvent::Mouse) {
                const bool owned=rightGestureKnown_ ? rightAppOwned_ : reportsMouse(menu->modifiers());
                rightGestureKnown_=false;
                if(owned){event->accept();return true;}
            }
        }
#if QT_VERSION >= QT_VERSION_CHECK(6, 6, 0)
        if (event->type() == QEvent::DevicePixelRatioChange && isVisible()) {
            QTimer::singleShot(0, this, [this] {
                if (isVisible()) { updateMetrics(); resizeModel(); refresh(); }
            });
        }
#endif
        return QWidget::event(event);
    }

    void resizeEvent(QResizeEvent *event) override {
        QWidget::resizeEvent(event);
        if (isVisible()) resizeModel();
    }

    void hideEvent(QHideEvent *event) override {
        finishMouseGesture();
        QWidget::hideEvent(event);
        // Hidden tabs retain only the Rust model, not a duplicate visual grid.
        std::vector<MytermCell>().swap(cells_);
        meta_ = {};
        clearSelection();
        fontSet_.reset();
        pruneFontSets();
        if (session_) myterm_release_render_cache(session_.get());
    }

    void showEvent(QShowEvent *event) override {
        QWidget::showEvent(event);
        updateMetrics();
        resizeModel();
        refresh();
    }

    void focusInEvent(QFocusEvent *event) override {
        syncPending();
        QWidget::focusInEvent(event);
        if (meta_.mode & MYTERM_FOCUS_REPORT) sendInput("\x1b[I", false);
        schedulePaint();
    }

    void focusOutEvent(QFocusEvent *event) override {
        syncPending();
        finishMouseGesture();
        if (session_) for(size_t i=1;i<176;++i) if(keysReported.test(i))
            myterm_key(session_.get(),0,uint32_t(i),0,0,keyBases[i],nullptr,0);
        keysReported.reset();keysDown.reset();
        if (meta_.mode & MYTERM_FOCUS_REPORT) sendInput("\x1b[O", false);
        QWidget::focusOutEvent(event);
        schedulePaint();
    }

    bool focusNextPrevChild(bool) override { return false; }

    void keyPressEvent(QKeyEvent *event) override {
        syncPending();
        const auto mods = event->modifiers();
        updatePointer(mods);
        const bool ctrl = mods.testFlag(Qt::ControlModifier);
        const bool shift = mods.testFlag(Qt::ShiftModifier);
        const bool alt = mods.testFlag(Qt::AltModifier);
        // Keep the final screen selectable. Only an unmodified, deliberate
        // Enter closes this exact exited session; never close on key repeat.
        if(exited() && (event->key()==Qt::Key_Return || event->key()==Qt::Key_Enter)
                && !(mods & ~Qt::KeypadModifier)) {
            event->accept();
            if(!event->isAutoRepeat() && exitCallback_)exitCallback_();
            return;
        }
        if(ctrl && !alt && !mods.testFlag(Qt::MetaModifier) && (event->key()==Qt::Key_Tab || event->key()==Qt::Key_Backtab) && groupCallback_) {
            if(!event->isAutoRepeat())groupCallback_(shift || event->key()==Qt::Key_Backtab ? -1 : 1);
            event->accept(); return;
        }
        if (ctrl && !shift && !alt && !mods.testFlag(Qt::MetaModifier) && event->key()==Qt::Key_Space && zoomCallback_) {
            if (!event->isAutoRepeat()) zoomCallback_();
            event->accept(); return;
        }
        if (ctrl && !shift && !alt && !mods.testFlag(Qt::MetaModifier) && event->key() == Qt::Key_V && pasteForCodex()) {event->accept(); return;}
        if (ctrl && shift && event->key() == Qt::Key_C) { copy(); event->accept(); return; }
        if (ctrl && shift && event->key() == Qt::Key_V) { paste(); event->accept(); return; }
        if (shift && event->key() == Qt::Key_Insert) { paste(QApplication::clipboard()->supportsSelection() ? QClipboard::Selection : QClipboard::Clipboard); event->accept(); return; }
        if (shift && !alt && (event->key() == Qt::Key_PageUp || event->key() == Qt::Key_PageDown)) {
            if (session_) {
                const int delta = std::max(1, static_cast<int>(meta_.rows) - 1);
                myterm_scroll(session_.get(), event->key() == Qt::Key_PageUp ? delta : -delta);
                clearSelection();
                refresh();
            }
            event->accept();
            return;
        }
        if (ctrl && (event->key() == Qt::Key_Plus || event->key() == Qt::Key_Equal
                     || event->key() == Qt::Key_Minus)) {
            changeFont(event->key() == Qt::Key_Minus ? -1 : 1);
            event->accept(); return;
        }
        if(exited()) {event->accept();return;}
        // IME/pasted multi-character text is already composed, not a physical key.
        if(!event->key() && event->text().size()>1) {if(sendInput(event->text().toUtf8()))clearSelectionDamage();event->accept();return;}
        const bool modifierOnly=event->key()==Qt::Key_Control||event->key()==Qt::Key_Shift||event->key()==Qt::Key_Alt||event->key()==Qt::Key_Meta||event->key()==Qt::Key_AltGr||event->key()==Qt::Key_CapsLock||event->key()==Qt::Key_NumLock||event->key()==Qt::Key_ScrollLock;
        const auto k=termKey(event,keysDown,false);
        if(session_ && (k.key||!k.text.isEmpty())){
            const int rc=myterm_key(session_.get(),event->isAutoRepeat()?2:1,k.key,k.mods,k.consumed,k.base,reinterpret_cast<const uint8_t*>(k.text.constData()),size_t(k.text.size()));
            if(rc>=0){if(rc>0){if(k.key&&k.key<176){keysDown.set(k.key);keyBases[k.key]=k.base;if(rc==2)keysReported.set(k.key);}if(!modifierOnly)clearSelectionDamage();} else QApplication::beep();event->accept();return;}
            if(myterm_kitty_keyboard_flags(session_.get())){event->accept();return;}
        }
        const QByteArray bytes = encodeKey(event);
        if (!bytes.isEmpty()) {
            if(sendInput(bytes))clearSelectionDamage();
            event->accept();
        } else {
            QWidget::keyPressEvent(event);
        }
    }

    void keyReleaseEvent(QKeyEvent *event) override {
        auto mods=event->modifiers();
        if(event->key()==Qt::Key_Control)mods.setFlag(Qt::ControlModifier,false);
        if(event->key()==Qt::Key_Shift)mods.setFlag(Qt::ShiftModifier,false);
        updatePointer(mods);
        if(event->isAutoRepeat()){event->accept();return;}
        const auto k=termKey(event,keysDown,true);
        if(k.key&&k.key<176&&keysDown.test(k.key)){
            if(session_&&keysReported.test(k.key))myterm_key(session_.get(),0,k.key,k.mods,0,keyBases[k.key],nullptr,0);
            keysDown.reset(k.key);keysReported.reset(k.key);keyBases[k.key]=0;event->accept();return;
        }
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

    void mousePressEvent(QMouseEvent *event) override {
        syncPending();
        setFocus(Qt::MouseFocusReason);
        lastMousePosition_=event->position();
        updatePointer(event->modifiers());
        const auto button=mouseButton(event->button());
        const bool app=button && (appMouseButtons_ || reportsMouse(event->modifiers())) && !localMouseButtons_;
        if(event->button()==Qt::RightButton) {rightGestureKnown_=true;rightAppOwned_=app;}
        if(app) {
            // Bind each press to a destination until release, independently of
            // later modifier changes. Never leave a TUI's drag stuck.
            appMouseButtons_|=event->button();activeMouseButton_=event->button();
            lastDoubleClick_.invalidate();
            reportMouse(MYTERM_MOUSE_PRESS,button,lastMousePosition_,event->modifiers());
            event->accept();return;
        }
        localMouseButtons_|=event->button();
        if (event->button() == Qt::MiddleButton) {
            paste(QApplication::clipboard()->supportsSelection() ? QClipboard::Selection : QClipboard::Clipboard);
            event->accept(); return;
        }
        if (event->button() == Qt::LeftButton && !cells_.empty()) {
            const auto previous = selectionActive_ ? std::optional(selectionRange()) : std::nullopt;
            const auto index=indexAt(event->position());
            if(event->modifiers().testFlag(Qt::ShiftModifier) && !selectionOverride(event->modifiers()) && selectionActive_){
                wordSelecting_=false;selecting_=true;moveSelection(index);event->accept();return;
            }
            if(lastDoubleClick_.isValid() && lastDoubleClick_.elapsed()<=QApplication::doubleClickInterval() && (event->position()-lastDoublePoint_).manhattanLength()<QApplication::startDragDistance()){
                lastDoubleClick_.invalidate();
                auto bounds=lineRange(index);selectionAnchor_=bounds.first;selectionEnd_=bounds.second;wordOrigin_=bounds;wordSelecting_=true;lineSelecting_=true;
            }else{
                selectionAnchor_=selectionEnd_=index;wordSelecting_=false;lineSelecting_=false;
            }
            selectionActive_ = true;
            selecting_ = true;
            QRegion damage=rangeRows(selectionRange());
            if(previous)damage+=rangeRows(*previous);
            schedulePaint(damage);
            event->accept(); return;
        }
        QWidget::mousePressEvent(event);
    }

    void mouseDoubleClickEvent(QMouseEvent *event) override {
        syncPending();
        if(event->button()!=Qt::LeftButton || reportsMouse(event->modifiers()) || cells_.empty()){mousePressEvent(event);return;}
        localMouseButtons_|=Qt::LeftButton;lastMousePosition_=event->position();
        const auto old=selectionActive_?std::optional(selectionRange()):std::nullopt;
        wordOrigin_=wordRange(indexAt(event->position()));
        selectionAnchor_=wordOrigin_.first;selectionEnd_=wordOrigin_.second;
        wordSelecting_=true;lineSelecting_=false;selectionActive_=true;selecting_=true;
        lastDoubleClick_.restart();lastDoublePoint_=event->position();
        QRegion r=rangeRows(wordOrigin_);if(old)r+=rangeRows(*old);schedulePaint(r);event->accept();
    }
    void mouseMoveEvent(QMouseEvent *event) override {
        syncPending();lastMousePosition_=event->position();updatePointer(event->modifiers());
        if (selecting_ && localMouseButtons_.testFlag(Qt::LeftButton) && event->buttons().testFlag(Qt::LeftButton)) {
            moveSelection(indexAt(event->position()));event->accept();return;
        }
        if (!localMouseButtons_ && (appMouseButtons_ || (!event->buttons() && reportsMouse(event->modifiers())))) {
            reportMouse(MYTERM_MOUSE_MOVE, mouseButton(activeMouseButton_), lastMousePosition_,event->modifiers());
            event->accept();return;
        }
        QWidget::mouseMoveEvent(event);
    }

    void mouseReleaseEvent(QMouseEvent *event) override {
        syncPending();lastMousePosition_=event->position();
        if(appMouseButtons_.testFlag(event->button())) {
            appMouseButtons_.setFlag(event->button(),false);
            reportMouse(MYTERM_MOUSE_RELEASE,mouseButton(event->button()),lastMousePosition_,event->modifiers());
            if(activeMouseButton_==event->button()) activeMouseButton_=firstAppMouseButton();
            event->accept();return;
        }
        localMouseButtons_.setFlag(event->button(),false);
        updatePointer(event->modifiers());
        if (event->button() == Qt::LeftButton && selecting_) {
            selecting_ = false;
            moveSelection(indexAt(event->position()));
            event->accept(); return;
        }
        QWidget::mouseReleaseEvent(event);
    }

    void wheelEvent(QWheelEvent *event) override {
        syncPending();
        if (!ready()) return;
        const bool app=!localMouseButtons_ && (appMouseButtons_ || reportsMouse(event->modifiers()));
        // Ctrl+wheel is a local zoom gesture only if the application is not
        // capturing the mouse. Otherwise preserve its modifier and direction.
        if (!app && event->modifiers().testFlag(Qt::ControlModifier) && !selectionOverride(event->modifiers())) {
            if (event->angleDelta().y()) changeFont(event->angleDelta().y() > 0 ? 1 : -1);
            event->accept(); return;
        }
        if(app!=wheelApp_){wheelRemainder_=pixelRemainder_={};wheelApp_=app;}
        wheelRemainder_+=event->angleDelta();
        QPoint steps(wheelRemainder_.x()/120,wheelRemainder_.y()/120);
        wheelRemainder_=QPoint(wheelRemainder_.x()%120,wheelRemainder_.y()%120);
        if(event->angleDelta().isNull() && !event->pixelDelta().isNull()) {
            pixelRemainder_+=event->pixelDelta();
            steps=QPoint(pixelRemainder_.x()/std::max(1,cellWidth_),pixelRemainder_.y()/std::max(1,cellHeight_));
            pixelRemainder_=QPoint(pixelRemainder_.x()%std::max(1,cellWidth_),pixelRemainder_.y()%std::max(1,cellHeight_));
        }
        if(app) {
            const auto sendSteps=[&](int n,int positive,int negative) {
                for(int i=0;i<std::min(std::abs(n),32);++i)reportMouse(MYTERM_MOUSE_PRESS,n>0?positive:negative,event->position(),event->modifiers());
            };
            sendSteps(steps.y(),MYTERM_MOUSE_WHEEL_UP,MYTERM_MOUSE_WHEEL_DOWN);
            sendSteps(steps.x(),MYTERM_MOUSE_WHEEL_LEFT,MYTERM_MOUSE_WHEEL_RIGHT);
        } else if(steps.y()) {
            clearSelection();myterm_scroll(session_.get(),std::clamp(steps.y()*3,-96,96));refresh();
        }
        event->accept();
    }

private:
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
                    if(isVisible()&&ready()){refresh();schedulePaint();}
                });
            }
        }
        return stable;
    }

    void resizeModel() {
        if (!ready()) return;
        const int pw=std::max(1,qRound(cellWidth_*devicePixelRatioF()));
        const int ph=std::max(1,qRound(cellHeight_*devicePixelRatioF()));
        if (pw != sentCellWidth_ || ph != sentCellHeight_) {
            if (myterm_set_cell_size(session_.get(), pw, ph)) {
                sentCellWidth_ = pw; sentCellHeight_ = ph;
            }
        }
        const int cols = std::clamp((width() - 2 * margin) / cellWidth_, 2, maxCols);
        const int rows = std::clamp((height() - 2 * margin) / cellHeight_, 1, maxRows);
        if (cols != requestedCols_ || rows != requestedRows_) {
            if (myterm_resize(session_.get(), cols, rows)) {
                requestedCols_ = cols; requestedRows_ = rows;
                clearSelection();
            }
        }
    }

    void syncPending() {if(snapshotDirty_)refresh();}
    void refresh(bool repaint=true) {
        if (!ready() || !isVisible()) return;
        snapshotDirty_=false;
        MytermSnapshot current{};
        std::array<uint64_t,4> rows{};std::array<MytermDamageSpan,maxRows> spans{};
        const auto previous=meta_;
        MytermImageDamage graphics{};
        const auto previousImage=imageRevision_;
        const auto snapshot=[&](bool force){return myterm_snapshot_update_image_damage(session_.get(),cells_.data(),cells_.size(),&current,
            force?0:previous.cols,force?0:previous.rows,rows.data(),spans.data(),force?0:previousImage,&graphics);};
        size_t required=snapshot(cells_.empty());
        if(required>static_cast<size_t>(maxCols)*maxRows)return;
        if(required>cells_.size()){
            cells_.resize(required);required=snapshot(true);
            if(required>cells_.size()){cells_.clear();return;}
        }
        if(!required || required!=size_t(current.cols)*current.rows)return;
        const bool geometry=current.cols!=previous.cols||current.rows!=previous.rows;
        const bool moved=current.display_offset!=previous.display_offset;
        if(selectionActive_&&(moved||geometry))clearSelection();
        cells_.resize(required);
        if(cells_.capacity()>8192 && cells_.capacity()>required*3)std::vector<MytermCell>(cells_).swap(cells_);
        const auto imageRevision=graphics.revision;
        meta_=current;imageRevision_=imageRevision;updatePointer(QApplication::keyboardModifiers());
        QRegion damage;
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
            if(current.cursor_row!=previous.cursor_row||current.cursor_col!=previous.cursor_col||current.cursor_shape!=previous.cursor_shape){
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
        if(repaint)schedulePaint(damage);
    }

    static void appendCell(QString &target, const MytermCell &cell) {
        // No temporary QString per cell, including UTF-16 surrogate pairs.
        const auto appendScalar=[&target](uint32_t cp) {
            if(cp<=0xffff)target.append(QChar(ushort(cp)));
            else if(cp<=0x10ffff){target.append(QChar::highSurrogate(cp));target.append(QChar::lowSurrogate(cp));}
            else target.append(QChar::ReplacementCharacter);
        };
        appendScalar(cell.ch?cell.ch:' ');
        for(auto cp:cell.combining)if(cp)appendScalar(cp);
    }

    static bool asciiCell(const MytermCell &cell) {
        return cell.ch >= ' ' && cell.ch <= '~' && !cell.combining[0]
            && !(cell.flags & (MYTERM_WIDE | MYTERM_SPACER));
    }

    std::pair<size_t, size_t> selectionRange() const {
        return std::minmax(selectionAnchor_, selectionEnd_);
    }
    bool selected(size_t index) const {
        if (!selectionActive_) return false;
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
    std::pair<size_t,size_t> wordRange(size_t index) const {
        uint32_t first=uint32_t(index),last=first;
        if(session_)myterm_word_range(session_.get(),uint32_t(index),&first,&last);
        const size_t limit=cells_.empty()?0:cells_.size()-1;
        return {std::min<size_t>(first,limit),std::min<size_t>(last,limit)};
    }
    std::pair<size_t,size_t> lineRange(size_t index)const {
        if(!meta_.cols||cells_.empty())return {index,index};
        const size_t cols=meta_.cols;
        size_t first=(index/cols)*cols,last=std::min(first+cols-1,cells_.size()-1);
        while(first>=cols&&(cells_[first-1].flags&MYTERM_WRAPPED_ROW))first-=cols;
        while(last+cols<cells_.size()&&(cells_[last].flags&MYTERM_WRAPPED_ROW))last+=cols;
        return {first,last};
    }
    void moveSelection(size_t end) {
        const auto before=selectionRange();
        if(wordSelecting_){
            const auto target=lineSelecting_?lineRange(end):wordRange(end);
            if(end<wordOrigin_.first){selectionAnchor_=wordOrigin_.second;selectionEnd_=target.first;}
            else if(end>wordOrigin_.second){selectionAnchor_=wordOrigin_.first;selectionEnd_=target.second;}
            else{selectionAnchor_=wordOrigin_.first;selectionEnd_=wordOrigin_.second;}
        }else selectionEnd_=end;
        const auto after=selectionRange();
        if(before==after)return;
        QRegion changed;
        if(before.first!=after.first)changed+=rangeRows(std::minmax(before.first,after.first));
        if(before.second!=after.second)changed+=rangeRows(std::minmax(before.second,after.second));
        schedulePaint(changed);
    }
    void clearSelection() {
        selectionActive_ = false; selecting_ = false;wordSelecting_=false;lineSelecting_=false;
    }
    // Selection colors can split shaped ASCII runs, so erase the affected
    // rows, not just the selected cells. No selection means no local paint.
    void clearSelectionDamage() {
        const QRegion old = selectionActive_ ? rangeRows(selectionRange()) : QRegion{};
        clearSelection();
        schedulePaint(old);
    }
    size_t indexAt(const QPointF &pos) const {
        if (!meta_.cols || !meta_.rows) return 0;
        int col = std::clamp(static_cast<int>((pos.x() - margin) / cellWidth_), 0, static_cast<int>(meta_.cols) - 1);
        int row = std::clamp(static_cast<int>((pos.y() - margin) / cellHeight_), 0, static_cast<int>(meta_.rows) - 1);
        size_t index = static_cast<size_t>(row) * meta_.cols + col;
        if (index < cells_.size() && col > 0 && cells_[index].flags & MYTERM_SPACER) --index;
        return index;
    }

    void drawDecorations(QPainter &painter, uint32_t style, QColor color, int x, int y, int width) const {
        if (!(style & (MYTERM_UNDERLINE | MYTERM_STRIKE))) return;
        painter.setPen(color);
        if (style & MYTERM_UNDERLINE) painter.drawLine(x, y + cellHeight_ - 2, x + width - 1, y + cellHeight_ - 2);
        if (style & MYTERM_STRIKE) painter.drawLine(x, y + baseline_ / 2, x + width - 1, y + baseline_ / 2);
    }

    void drawCursor(QPainter &painter) const {
        if (meta_.exited || meta_.display_offset || meta_.cursor_shape == MYTERM_CURSOR_HIDDEN
                || meta_.cursor_col >= meta_.cols || meta_.cursor_row >= meta_.rows) return;
        const size_t index = static_cast<size_t>(meta_.cursor_row) * meta_.cols + meta_.cursor_col;
        if (index >= cells_.size()) return;
        const MytermCell &cell = cells_[index];
        const int span = (cell.flags & MYTERM_WIDE) && meta_.cursor_col + 1 < meta_.cols ? 2 : 1;
        const QRect box(margin + static_cast<int>(meta_.cursor_col) * cellWidth_,
                        margin + static_cast<int>(meta_.cursor_row) * cellHeight_, cellWidth_ * span, cellHeight_);
        const QColor cursor = rgb(cell.fg);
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
                painter.setPen(rgb(cell.bg));
                painter.setFont(fontSet_->styles[(cell.flags & MYTERM_BOLD ? 1 : 0) | (cell.flags & MYTERM_ITALIC ? 2 : 0)]);
                QString glyph;
                appendCell(glyph, cell);
                painter.drawText(QPointF(box.x(), box.y() + baseline_), glyph);
            }
        }
    }

    void updatePointer(Qt::KeyboardModifiers mods) {
        Qt::CursorShape shape=Qt::ArrowCursor;
        if(exited() || localMouseButtons_ || (selectionOverride(mods) && !appMouseButtons_))shape=Qt::IBeamCursor;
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
    static bool selectionOverride(Qt::KeyboardModifiers mods) {
        return mods.testFlag(Qt::ControlModifier) && mods.testFlag(Qt::ShiftModifier);
    }
    bool reportsMouse(Qt::KeyboardModifiers mods) const {
        return !exited() && !selectionOverride(mods)
            && (meta_.mode & (MYTERM_MOUSE_CLICK | MYTERM_MOUSE_DRAG | MYTERM_MOUSE_MOTION));
    }
    static unsigned mouseButton(Qt::MouseButton button) {
        switch(button){
        case Qt::LeftButton:return MYTERM_MOUSE_LEFT;
        case Qt::MiddleButton:return MYTERM_MOUSE_MIDDLE;
        case Qt::RightButton:return MYTERM_MOUSE_RIGHT;
        case Qt::BackButton:return 8;
        case Qt::ForwardButton:return 9;
        case Qt::ExtraButton3:return 10;
        case Qt::ExtraButton4:return 11;
        default:return MYTERM_MOUSE_NONE;
        }
    }
    Qt::MouseButton firstAppMouseButton() const {
        for(auto button:{Qt::LeftButton,Qt::RightButton,Qt::MiddleButton,Qt::BackButton,Qt::ForwardButton,Qt::ExtraButton3,Qt::ExtraButton4})
            if(appMouseButtons_.testFlag(button))return button;
        return Qt::NoButton;
    }
    void finishMouseGesture() {
        while(appMouseButtons_){
            auto button=firstAppMouseButton();if(button==Qt::NoButton)break;
            appMouseButtons_.setFlag(button,false);
            reportMouse(MYTERM_MOUSE_RELEASE,mouseButton(button),lastMousePosition_,QApplication::keyboardModifiers());
        }
        appMouseButtons_={};localMouseButtons_={};activeMouseButton_=Qt::NoButton;selecting_=false;
    }
    void reportMouse(unsigned action,unsigned button,const QPointF &pos,Qt::KeyboardModifiers mods) {
        if(!ready() || exited() || !meta_.cols || !meta_.rows)return;
        if(meta_.display_offset){myterm_scroll_bottom(session_.get());clearSelection();refresh();}
        const uint16_t flags=(mods.testFlag(Qt::ShiftModifier)?1:0)|(mods.testFlag(Qt::ControlModifier)?2:0)
            |(mods.testFlag(Qt::AltModifier)?4:0)|(mods.testFlag(Qt::MetaModifier)?8:0);
        const unsigned w=std::max(1,sentCellWidth_),h=std::max(1,sentCellHeight_);
        const float x=float((pos.x()-margin)*w/std::max(1,cellWidth_)),y=float((pos.y()-margin)*h/std::max(1,cellHeight_));
        const bool pressed=bool(appMouseButtons_)||action==MYTERM_MOUSE_PRESS;
        if(myterm_mouse(session_.get(),action,button,flags,pressed,x,y,w,h)<0 && action!=MYTERM_MOUSE_MOVE)QApplication::beep();
    }

    QByteArray encodeKey(QKeyEvent *event) const {
        const auto mods = event->modifiers();
        const bool shift = mods.testFlag(Qt::ShiftModifier);
        const bool alt = mods.testFlag(Qt::AltModifier);
        const bool ctrl = mods.testFlag(Qt::ControlModifier);
        const int modifier = 1 + (shift ? 1 : 0) + (alt ? 2 : 0) + (ctrl ? 4 : 0);
        const char *final = nullptr;
        int tilde = 0;
        bool ss3 = false;
        switch (event->key()) {
            case Qt::Key_Up: final = "A"; ss3 = meta_.mode & MYTERM_APP_CURSOR; break;
            case Qt::Key_Down: final = "B"; ss3 = meta_.mode & MYTERM_APP_CURSOR; break;
            case Qt::Key_Right: final = "C"; ss3 = meta_.mode & MYTERM_APP_CURSOR; break;
            case Qt::Key_Left: final = "D"; ss3 = meta_.mode & MYTERM_APP_CURSOR; break;
            case Qt::Key_Home: final = "H"; ss3 = meta_.mode & MYTERM_APP_CURSOR; break;
            case Qt::Key_End: final = "F"; ss3 = meta_.mode & MYTERM_APP_CURSOR; break;
            case Qt::Key_Insert: tilde = 2; break;
            case Qt::Key_Delete: tilde = 3; break;
            case Qt::Key_PageUp: tilde = 5; break;
            case Qt::Key_PageDown: tilde = 6; break;
            case Qt::Key_F1: final = "P"; ss3 = true; break;
            case Qt::Key_F2: final = "Q"; ss3 = true; break;
            case Qt::Key_F3: final = "R"; ss3 = true; break;
            case Qt::Key_F4: final = "S"; ss3 = true; break;
            case Qt::Key_F5: tilde = 15; break;
            case Qt::Key_F6: tilde = 17; break;
            case Qt::Key_F7: tilde = 18; break;
            case Qt::Key_F8: tilde = 19; break;
            case Qt::Key_F9: tilde = 20; break;
            case Qt::Key_F10: tilde = 21; break;
            case Qt::Key_F11: tilde = 23; break;
            case Qt::Key_F12: tilde = 24; break;
            default: break;
        }
        if (final) {
            if (modifier != 1) return "\x1b[1;" + QByteArray::number(modifier) + final;
            return QByteArray(ss3 ? "\x1bO" : "\x1b[") + final;
        }
        if (tilde) {
            QByteArray bytes = "\x1b[" + QByteArray::number(tilde);
            if (modifier != 1) bytes += ';' + QByteArray::number(modifier);
            return bytes + '~';
        }
        if (mods.testFlag(Qt::KeypadModifier) && (meta_.mode & MYTERM_APP_KEYPAD)) {
            const int key = event->key();
            if (key >= Qt::Key_0 && key <= Qt::Key_9)
                return QByteArray("\x1bO") + static_cast<char>('p' + key - Qt::Key_0);
            switch (key) {
                case Qt::Key_Enter: return "\x1bOM";
                case Qt::Key_Period: return "\x1bOn";
                case Qt::Key_Plus: return "\x1bOk";
                case Qt::Key_Minus: return "\x1bOm";
                case Qt::Key_Asterisk: return "\x1bOj";
                case Qt::Key_Slash: return "\x1bOo";
                default: break;
            }
        }
        QByteArray bytes;
        switch (event->key()) {
            case Qt::Key_Return: case Qt::Key_Enter: bytes = "\r"; break;
            case Qt::Key_Backspace: bytes = QByteArray(1, ctrl ? '\x08' : '\x7f'); break;
            case Qt::Key_Tab: bytes = shift ? "\x1b[Z" : "\t"; break;
            case Qt::Key_Backtab: bytes = "\x1b[Z"; break;
            case Qt::Key_Escape: bytes = "\x1b"; break;
            default:
                // Ctrl letters and ASCII punctuation have stable terminal codes.
                if (ctrl && event->key() >= Qt::Key_A && event->key() <= Qt::Key_Z)
                    bytes = QByteArray(1, static_cast<char>(event->key() - Qt::Key_A + 1));
                else if (ctrl) {
                    switch (event->key()) {
                        case Qt::Key_Space: case Qt::Key_At: case Qt::Key_2: bytes = QByteArray(1, '\0'); break;
                        case Qt::Key_BracketLeft: case Qt::Key_3: bytes = "\x1b"; break;
                        case Qt::Key_Backslash: case Qt::Key_4: bytes = "\x1c"; break;
                        case Qt::Key_BracketRight: case Qt::Key_5: bytes = "\x1d"; break;
                        case Qt::Key_AsciiCircum: case Qt::Key_6: bytes = "\x1e"; break;
                        case Qt::Key_Underscore: case Qt::Key_7: bytes = "\x1f"; break;
                        case Qt::Key_Question: case Qt::Key_8: bytes = "\x7f"; break;
                        default: bytes = event->text().toUtf8(); break;
                    }
                } else bytes = event->text().toUtf8();
                break;
        }
        if (alt && !bytes.isEmpty()) bytes.prepend('\x1b');
        return bytes;
    }

    std::function<void(const QRegion &)> damageCallback_;
    std::function<void()> previewChanged_;
    Session session_;
    std::unique_ptr<QTemporaryDir> attachmentDir_;
    QSocketNotifier *notifier_ = nullptr;
    QString error_;
    std::shared_ptr<const FontSet> fontSet_;
    std::function<void()> zoomCallback_,exitCallback_;
    std::function<void(int)> groupCallback_;
    QColor defaultBg_ = QColor::fromRgba(background);
    int fontSize_ = 12;
    QString run_, glyph_;
    MytermSnapshot meta_{};
    std::vector<MytermCell> cells_;
    std::bitset<176> keysDown,keysReported;
    std::array<uint32_t,176> keyBases{};
    int cellWidth_ = 8, cellHeight_ = 16, baseline_ = 12;
    int requestedCols_ = 80, requestedRows_ = 24;
    int sentCellWidth_ = 0, sentCellHeight_ = 0;
    Qt::MouseButtons appMouseButtons_,localMouseButtons_;
    Qt::MouseButton activeMouseButton_=Qt::NoButton;
    QPointF lastMousePosition_;
    QPoint wheelRemainder_,pixelRemainder_;
    bool wheelApp_=false,rightGestureKnown_=false,rightAppOwned_=false;
    bool selectionActive_ = false, selecting_ = false,wordSelecting_=false,lineSelecting_=false;
    std::pair<size_t,size_t> wordOrigin_{};QElapsedTimer lastDoubleClick_;QPointF lastDoublePoint_;
    bool snapshotDirty_=false,snapshotQueued_=false,imageRecoveryQueued_=false;
    uint64_t imageRevision_=0;
    size_t selectionAnchor_ = 0, selectionEnd_ = 0;
};

class Overview final : public QWidget {
public:
    struct Entry {QPointer<TerminalView> view; int group; int pane;};
    explicit Overview(QWidget *parent=nullptr):QWidget(parent) {
        setFocusPolicy(Qt::StrongFocus);setAttribute(Qt::WA_OpaquePaintEvent);
        setMouseTracking(true);refresh_.setSingleShot(true);
        connect(&refresh_,&QTimer::timeout,this,[this]{QRegion r;r.swap(pending_);if(isVisible())damage(r);});
    }
    void setCallbacks(std::function<void(int)> choose,std::function<void()> close,std::function<void(int)> remove,std::function<void()> add,std::function<void(const QRegion&)> paint) {
        choose_=std::move(choose);close_=std::move(close);remove_=std::move(remove);add_=std::move(add);damage_=std::move(paint);
    }
    void setEntries(QList<Entry> entries,TerminalView *active){
        refresh_.stop();pending_=QRegion();entries_=std::move(entries);selected_=0;hovered_=-1;addHovered_=false;
        for(int i=0;i<entries_.size();++i)if(entries_[i].view==active){selected_=i;break;}
        layoutCards();update();
    }
    const QList<Entry> &entries()const{return entries_;}
    int selected()const{return selected_;}
    int renderedTiles()const{return renderedTiles_;}
    QRect cardRect(int i)const{return cards_.value(i);}
    QRect closeRect(int i)const{const auto card=cardRect(i);return QRect(card.right()-footer+1,card.bottom()-footer+1,footer,footer).intersected(card);}
    QRect addRect()const{return QRect(std::max(0,width()-96),0,std::min(96,width()),toolbar);}
    bool verifyZeroPadding()const{
        if(cards_.isEmpty())return false;
        QRegion occupied;
        for(int i=0;i<cards_.size();++i){
            const auto card=cards_[i],preview=previewRect(i);
            if(preview.left()!=card.left()||preview.right()!=card.right()||preview.top()!=card.top())return false;
            occupied+=card;
        }
        return occupied==QRegion(QRect(0,toolbar,width(),std::max(0,height()-toolbar)));
    }
    void outputChanged(TerminalView *view){
        if(!isVisible())return;
        for(int i=0;i<entries_.size();++i)if(entries_[i].view==view){pending_+=previewRect(i);break;}
        if(!pending_.isEmpty()&&!refresh_.isActive())refresh_.start(66);
    }
    bool verifyPartialPaint() {
        if(entries_.isEmpty())return false;
        if(QGuiApplication::platformName().startsWith("wayland"))return !borderRegion(0).intersects(previewRect(0));
        // Drain initial full expose/update before deliberately measuring partial
        // damage. This is test-only; production does not spin an event loop.
        QCoreApplication::processEvents();
        repaint(borderRegion(0));if(renderedTiles_!=0){fprintf(stderr,"overview border repaint rendered %d tiles\n",renderedTiles_);return false;}
        repaint(previewRect(0));if(renderedTiles_!=1){fprintf(stderr,"overview tile repaint rendered %d tiles\n",renderedTiles_);return false;}return true;
    }
    void cycle(int delta){if(!entries_.isEmpty())setSelected((selected_+delta+entries_.size())%entries_.size());}
    void release() {
        refresh_.stop();entries_.clear();cards_.clear();pending_=QRegion();fonts_.clear();
        // No screenshot cache; release the shared scratch when not in overview.
        std::vector<MytermCell>().swap(scratch_);QString().swap(text_);
    }
protected:
    void resizeEvent(QResizeEvent*)override{pending_=QRegion();layoutCards();}
    bool event(QEvent *event)override{
#if QT_VERSION >= QT_VERSION_CHECK(6,6,0)
        if(event->type()==QEvent::DevicePixelRatioChange){fonts_.clear();update();}
#endif
        return QWidget::event(event);
    }
    void paintEvent(QPaintEvent *event)override {
        QPainter painter(this);painter.fillRect(event->rect(),Qt::black);
        painter.setRenderHint(QPainter::Antialiasing,false);
        renderedTiles_=0;
        painter.setFont(QApplication::font());
        if(event->region().intersects(addRect())){
            painter.fillRect(addRect(),addHovered_?QColor(55,55,65):QColor(24,24,28));
            painter.setPen(Qt::white);painter.drawText(addRect(),Qt::AlignCenter,QStringLiteral("+  New tab"));
        }
        for(int i=0;i<entries_.size();++i){
            const QRect card=cards_.value(i);
            if(!event->region().intersects(card))continue;
            const bool selected=i==selected_,hovered=i==hovered_;
            painter.fillRect(QRect(card.x(),card.bottom()-footer+1,card.width(),footer).intersected(card),selected?QColor(48,48,57):hovered?QColor(31,31,35):QColor(19,19,21));
            const QRect preview=previewRect(i);
            if(entries_[i].view && !preview.isEmpty() && event->region().intersects(preview)){
                const int size=entries_[i].view->previewFontSize();
                auto &font=fonts_[size];
                if(!font)font=sharedFonts(size,this);
                if(entries_[i].view->paintPreview(painter,preview,scratch_,text_,font))++renderedTiles_;
            }
            painter.setPen(selected?Qt::white:QColor(185,185,190));
            painter.setFont(QApplication::font());
            const QRect label(card.x()+4,card.bottom()-footer+1,std::max(0,card.width()-footer-4),footer);
            painter.drawText(label,Qt::AlignVCenter|Qt::AlignLeft,
                painter.fontMetrics().elidedText(QStringLiteral("Group %1  ·  Pane %2").arg(entries_[i].group+1).arg(entries_[i].pane+1),Qt::ElideRight,label.width()));
            painter.fillRect(closeRect(i),hovered?QColor(75,50,53):QColor(35,35,39));
            painter.setPen(Qt::white);painter.drawText(closeRect(i),Qt::AlignCenter,QStringLiteral("×"));
        }
    }
    void mouseMoveEvent(QMouseEvent *event)override {
        const QPoint point=event->position().toPoint();
        const bool addHover=addRect().contains(point);
        QRegion changed;
        if(addHover!=addHovered_){addHovered_=addHover;changed+=addRect();}
        const int next=indexAt(point);
        if(next!=hovered_){const int before=hovered_;hovered_=next;changed+=borderRegion(before);changed+=borderRegion(next);}
        damage(changed);
    }
    void leaveEvent(QEvent *event)override {const int old=hovered_;hovered_=-1;QRegion changed=borderRegion(old);if(addHovered_){addHovered_=false;changed+=addRect();}damage(changed);QWidget::leaveEvent(event);}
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
        const bool ctrl=event->modifiers().testFlag(Qt::ControlModifier),shift=event->modifiers().testFlag(Qt::ShiftModifier);
        if(event->key()==Qt::Key_Escape || (ctrl && event->key()==Qt::Key_Space)){if(close_)close_();event->accept();return;}
        if(event->key()==Qt::Key_Return || event->key()==Qt::Key_Enter || event->key()==Qt::Key_Space){if(choose_)choose_(selected_);event->accept();return;}
        if(event->key()==Qt::Key_Left)cycle(-1);
        else if(event->key()==Qt::Key_Right)cycle(1);
        else if(event->key()==Qt::Key_Up)cycle(-columns_);
        else if(event->key()==Qt::Key_Down)cycle(columns_);
        else if(event->key()==Qt::Key_Tab || event->key()==Qt::Key_Backtab)cycle(shift||event->key()==Qt::Key_Backtab?-1:1);
        else {QWidget::keyPressEvent(event);return;}
        event->accept();
    }
private:
    void damage(const QRegion &r){if(!r.isEmpty()){if(damage_)damage_(r);else update(r);}}
    QRect previewRect(int i)const{return cards_.value(i).adjusted(0,0,0,-footer);}
    QRegion borderRegion(int i)const{return QRegion(cards_.value(i)).subtracted(previewRect(i));}
    void setSelected(int index){if(index==selected_)return;QRegion r=borderRegion(selected_);selected_=index;r+=borderRegion(selected_);damage(r);}
    int indexAt(const QPoint &p)const{for(int i=0;i<cards_.size();++i)if(cards_[i].contains(p))return i;return -1;}
    void layoutCards(){
        cards_.clear();const int count=entries_.size();if(!count)return;
        const int available=std::max(0,height()-toolbar);
        const qreal ratio=qreal(std::max(1,width()))/std::max(1,available);
        columns_=std::clamp(int(std::ceil(std::sqrt(count*ratio/1.65))),1,count);
        const int rows=(count+columns_-1)/columns_;
        // Integer edge partitioning uses every pixel, including odd sizes.
        // Final partial rows expand rather than leaving empty padding.
        for(int i=0;i<count;++i){
            const int row=i/columns_,col=i%columns_,inRow=std::min(columns_,count-row*columns_);
            const int x=width()*col/inRow,right=width()*(col+1)/inRow;
            const int y=toolbar+available*row/rows,bottom=toolbar+available*(row+1)/rows;
            cards_.append(QRect(x,y,right-x,bottom-y));
        }
    }
    QList<Entry> entries_;QList<QRect> cards_;std::vector<MytermCell> scratch_;QString text_;
    static constexpr int toolbar=28,footer=24;
    int selected_=0,hovered_=-1,columns_=1,renderedTiles_=0;bool addHovered_=false;QTimer refresh_;
    QRegion pending_;QHash<int,std::shared_ptr<const FontSet>> fonts_;
    std::function<void(int)> choose_,remove_;std::function<void()> close_,add_;std::function<void(const QRegion&)> damage_;
};

class TestNotificationSink final : public QDBusVirtualObject {
public:
    int received=0; bool correct=true;
    QString introspect(const QString &) const override {
        return QStringLiteral("<interface name=\"org.freedesktop.Notifications\"><method name=\"Notify\"><arg direction=\"out\" type=\"u\"/></method></interface>");
    }
    bool handleMessage(const QDBusMessage &message,const QDBusConnection &connection) override {
        if(message.member()!="Notify")return false;
        const auto args=message.arguments();
        if(args.size()!=8 || args[0].toString()!="MyTerm")correct=false;
        else if(received==0 && (args[3].toString()!="MyTerm" || args[4].toString()!="fixture-one"))correct=false;
        else if(received==1 && (args[3].toString()!="Codex" || args[4].toString()!="fixture-two"))correct=false;
        else if(received==2 && args[3].toString()!="fixture-three")correct=false;
        ++received;
        connection.send(message.createReply(QVariant::fromValue(quint32(received))));
        return true;
    }
};

class Window final : public QMainWindow {
public:
    Window(QByteArray cwd, QByteArray shell, unsigned history, unsigned initialPanes,
           bool focused, QSize initialSize, unsigned fontSize)
        : cwd_(std::move(cwd)), shell_(std::move(shell)), history_(history), fontSize_(fontSize) {
        setWindowTitle(QStringLiteral("MyTerm"));
        trimTimer_.setSingleShot(true);
        connect(&trimTimer_,&QTimer::timeout,this,[this] {
            if(!pendingDamage_.isEmpty()&&windowHandle()&&windowHandle()->isExposed())return;
            const auto left=lastFrameActivity_.isValid()?3000-lastFrameActivity_.elapsed():0;
            if(left>0){trimTimer_.start(int(left));return;}
            myterm_shm::trim(this);
            if(trimRetry_){trimRetry_=false;trimTimer_.start(400);}
        });
        setWindowFlag(Qt::FramelessWindowHint);
        tabs_ = new QStackedWidget(this);
        tabs_->setStyleSheet("QStackedWidget { background:black; border:0; } QSplitter::handle { background:#303039; }");
        surface_=new QStackedWidget(this);
        surface_->addWidget(tabs_);
        overview_=new Overview(surface_);
        surface_->addWidget(overview_);
        surface_->setCurrentWidget(tabs_);
        setCentralWidget(surface_);
        overview_->setCallbacks([this](int i){choosePreview(i);},[this]{hideOverview();},
            [this](int i){if(i>=0&&i<overview_->entries().size()){auto view=overview_->entries()[i].view;if(view)closePane(view);}},
            [this]{newTab(1,true);},[this](const QRegion &r){queueDamage(overview_,r);});
        connect(tabs_, &QStackedWidget::currentChanged, this, [this](int) {
            restoreAllPanes();
            if(surface_->currentWidget()!=overview_)focusCurrent();
        });
        newTabAction_ = shortcut(QStringLiteral("New tab"), QKeySequence(QStringLiteral("Ctrl+Shift+T")), [this] { newTab(1, true); });
        shortcut("Close tab", QKeySequence("Ctrl+Shift+Q"), [this] {closeTab(tabs_->currentIndex());});
        shortcut("New OS window", QKeySequence("Ctrl+Shift+N"), [this] { QProcess::startDetached(QCoreApplication::applicationFilePath(), {}); });
        closeAction_ = shortcut(QStringLiteral("Close pane / tab"), QKeySequence(QStringLiteral("Ctrl+Shift+W")), [this] { closePane(); });
        hSplitAction_ = shortcut(QStringLiteral("Split horizontally"), QKeySequence(QStringLiteral("Ctrl+Shift+Return")), [this] { split(Qt::Horizontal); });
        vSplitAction_ = shortcut(QStringLiteral("Split vertically"), QKeySequence(QStringLiteral("Ctrl+Alt+Return")), [this] { split(Qt::Vertical); });
        shortcut(QStringLiteral("Next tab"), QKeySequence(QStringLiteral("Ctrl+PageDown")), [this] {
            if (tabs_->count()) tabs_->setCurrentIndex((tabs_->currentIndex() + 1) % tabs_->count());
        });
        shortcut(QStringLiteral("Previous tab"), QKeySequence(QStringLiteral("Ctrl+PageUp")), [this] {
            if (tabs_->count()) tabs_->setCurrentIndex((tabs_->currentIndex() + tabs_->count() - 1) % tabs_->count());
        });
        shortcut("Next tab (Ctrl+Tab)", QKeySequence("Ctrl+Tab"), [this] {switchGroup(1);});
        shortcut("Previous tab (Ctrl+Shift+Tab)", QKeySequence("Ctrl+Shift+Tab"), [this] {switchGroup(-1);});
        shortcut("Next pane", QKeySequence("Ctrl+Shift+]"), [this] {cyclePane(1);});
        shortcut("Previous pane", QKeySequence("Ctrl+Shift+["), [this] {cyclePane(-1);});
        for(int i=0;i<10;++i) shortcut("Focus pane",QKeySequence(QString("Ctrl+Shift+%1").arg((i+1)%10)),[this,i]{restoreAllPanes();auto views=currentViews();if(i<views.size())views[i]->setFocus();});
        shortcut("Next layout",QKeySequence("Ctrl+Shift+L"),[this]{toggleZoom();});
        zoomAction_ = shortcut(QStringLiteral("Pane overview"), QKeySequence(QStringLiteral("Ctrl+Space")), [this] { toggleOverview(); });
        zoomAction_->setAutoRepeat(false);
        shortcut("Increase font size",QKeySequence("Ctrl+Shift+="),[this]{changeAllFonts(2);});
        shortcut("Increase font size (+)",QKeySequence("Ctrl+Shift++"),[this]{changeAllFonts(2);});
        shortcut("Decrease font size",QKeySequence("Ctrl+Shift+-"),[this]{changeAllFonts(-2);});
        shortcut("Reset font size",QKeySequence("Ctrl+Shift+Backspace"),[this]{changeAllFonts(0);});
        newTab(initialPanes);
        resize(initialSize);
        if (focused && initialPanes > 1) QTimer::singleShot(0, this, [this] { toggleZoom(); });
    }

    TerminalView *activeView() const {
        auto views = currentViews();
        auto focused = dynamic_cast<TerminalView *>(QApplication::focusWidget());
        if (focused && views.contains(focused)) return focused;
        return views.isEmpty() ? nullptr : views.front();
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
        const auto previewPixels=overview_->grab().toImage();
        if(previewPixels.isNull() || unsigned(overview_->renderedTiles())!=totalViews())return false;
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
        for(int i=0;i<1000;++i)queueDamage(view,QRegion(QRect(0,0,8+i%4,8)));
        const auto found=std::count_if(pendingDamage_.cbegin(),pendingDamage_.cend(),[view](const auto& e){return e.first==view;});
        if(found!=1||requestedHandle_!=windowHandle())return false;
        return true;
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
        click(overview_->addRect().center(),Qt::LeftButton);
        if(surface_->currentWidget()!=tabs_||tabs_->count()!=before+1||totalViews()!=total+1)return false;
        auto *added=activeView();
        split(Qt::Vertical);
        if(totalViews()!=total+2)return false;
        // A headless Wayland kiosk may have no keyboard seat, so
        // QApplication::focusWidget() need not track the newly created pane.
        auto views=currentViews();auto *splitView=views.value(0)==added?views.value(1):views.value(0);
        if(!splitView||splitView==added)return false;
        tabs_->setCurrentIndex(original); originalView->setFocus();
        toggleOverview();
        int i=find(splitView);if(i<0)return false;
        click(overview_->cardRect(i).center(),Qt::MiddleButton);
        if(surface_->currentWidget()!=overview_||totalViews()!=total+1||find(splitView)>=0||find(originalView)<0||find(added)<0||!overview_->verifyZeroPadding())return false;
        i=find(added);click(overview_->closeRect(i).center(),Qt::LeftButton);
        if(surface_->currentWidget()!=overview_||tabs_->count()!=before||totalViews()!=total||find(added)>=0||!overview_->verifyZeroPadding())return false;
        hideOverview();
        return surface_->currentWidget()==tabs_&&tabs_->currentIndex()==original&&activeView()==originalView;
    }

    static bool finishTestShell(TerminalView *view) {
        if(!view || !view->sendInput("printf '%s%s\\n' MYTERM_EXIT_ MARKER; exit 17\n"))return false;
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

    bool verifyAppMouse() {
        const int before=tabs_->count(),original=tabs_->currentIndex();
        newTab(1,true);
        if(tabs_->count()!=before+1)return false;
        auto *view=currentViews().value(0);
        const bool ok=view && view->verifyAppMouseRouting();
        closeTab(tabs_->currentIndex());
        return ok && tabs_->count()==before && tabs_->currentIndex()==original;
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
        if(!finishTestShell(tab))return false;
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
        sendKey(views[1],Qt::Key_Enter,Qt::KeypadModifier);
        if(tabs_->count()!=before+1 || currentViews().size()!=1 || currentViews()[0]!=views[0] || views[0]->exited())return false;
        closeTab(tabs_->currentIndex());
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
        if(pixels.isNull()||unsigned(overview_->renderedTiles())!=totalViews()||!overview_->verifyPartialPaint())return false;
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
    void showEvent(QShowEvent *event) override {
        QMainWindow::showEvent(event);
        if(windowHandle()){windowHandle()->installEventFilter(this);requestDamageFrame(windowHandle());}
    }
    bool eventFilter(QObject *object,QEvent *event) override {
        if(object==windowHandle()&&event->type()==QEvent::Expose){
            if(!windowHandle()->isExposed())requestedHandle_.clear();
            else requestDamageFrame(windowHandle());
        }
        if(object==windowHandle()&&event->type()==QEvent::UpdateRequest)requestedHandle_.clear();
        if(object==windowHandle() && event->type()==QEvent::UpdateRequest && !pendingDamage_.isEmpty()) {
            decltype(pendingDamage_) damage; damage.swap(pendingDamage_);
            for(auto &entry:damage) if(entry.first && entry.first->isVisible()) entry.first->update(entry.second);
            // Qt's QWidget repaint manager aggregates dirty child regions at
            // the top level. Deliver that posted update once, rather than
            // repainting the opaque parent (which clips out its children).
            QCoreApplication::sendPostedEvents(this,QEvent::UpdateRequest);
            armTrim();
            return true;
        }
        return QMainWindow::eventFilter(object,event);
    }
private:
    void requestDamageFrame(QWindow* handle){
        if(!wayland_||!handle||!handle->isExposed()||pendingDamage_.isEmpty()||requestedHandle_==handle)return;
        requestedHandle_=handle;handle->requestUpdate();
    }
    void queueDamage(QWidget *view,const QRegion &r) {
        if(!view->isVisible()||r.isEmpty())return;
        auto *handle=windowHandle();
        if(!handle || !handle->isExposed() || !wayland_) {view->update(r);return;}
        auto found=std::find_if(pendingDamage_.begin(),pendingDamage_.end(),[view](const auto &entry){return entry.first==view;});
        if(found==pendingDamage_.end())pendingDamage_.push_back({QPointer<QWidget>(view),r});
        else found->second+=r;
        requestDamageFrame(handle);
    }
    void armTrim() {
        if(!wayland_)return;
        trimRetry_=true;lastFrameActivity_.start();
        // Do not cancel/re-register a timer for every active frame. The
        // timeout checks the monotonic quiet deadline before reclaiming.
        if(!trimTimer_.isActive())trimTimer_.start(3000);
    }
    const bool wayland_=QGuiApplication::platformName().startsWith("wayland");
    QPointer<QWindow> requestedHandle_;
    QElapsedTimer lastFrameActivity_;
    QTimer trimTimer_;
    bool trimRetry_=false;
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

    static void collect(QWidget *widget, QList<TerminalView *> &result) {
        if (!widget) return;
        if (auto *view = dynamic_cast<TerminalView *>(widget)) { result.push_back(view); return; }
        if (auto *splitter = qobject_cast<QSplitter *>(widget))
            for (int i = 0; i < splitter->count(); ++i) collect(splitter->widget(i), result);
    }

    QList<TerminalView *> currentViews() const {
        QList<TerminalView *> result;
        collect(tabs_->currentWidget(), result);
        return result;
    }

    TerminalView *makeView(QWidget *parent, const QByteArray &dir = {}) {
        auto *view = new TerminalView(dir.isEmpty()?cwd_:dir, shell_, history_, fontSize_, parent);
        view->setZoomCallback([this] {toggleOverview();});
        view->setPreviewCallback([this,view]{if(overview_)overview_->outputChanged(view);});
        view->setGroupCallback([this](int delta){switchGroup(delta);});
        view->setExitCallback([this,view]{closePane(view);});
        view->setDamageCallback([this,view](const QRegion &r){queueDamage(view,r);});
        view->setContextMenuPolicy(Qt::CustomContextMenu);
        connect(view, &QWidget::customContextMenuRequested, this, [this, view](const QPoint &pos) {
            view->setFocus();
            QMenu menu(this);
            menu.addAction(QStringLiteral("Copy"), view, [view] { view->copy(); });
            menu.addAction(QStringLiteral("Paste"), view, [view] { view->paste(); });
            menu.addSeparator();
            menu.addAction(newTabAction_);
            menu.addAction(hSplitAction_);
            menu.addAction(vSplitAction_);
            menu.addAction(zoomAction_);
            menu.addAction(closeAction_);
            menu.exec(view->mapToGlobal(pos));
        });
        return view;
    }

    void newTab(unsigned panes = 1, bool inherit = false) {
        if(surface_->currentWidget()==overview_)hideOverview();
        const auto dir = inherit && activeView() ? activeView()->currentDirectory() : QByteArray();
        const int neighbor = tabs_->currentIndex()+1;
        restoreAllPanes();
        if (tabs_->count() >= 16 || totalViews() + panes > 32) { QApplication::beep(); return; }
        auto *root = new QSplitter(Qt::Horizontal, tabs_);
        root->setChildrenCollapsible(false);
        TerminalView *view = nullptr;
        if (panes == 1) {
            view = makeView(root, dir);
            root->addWidget(view);
        } else {
            unsigned cols = 1;
            while (cols * cols < panes) ++cols;
            root->setOrientation(Qt::Vertical);
            for (unsigned i = 0; i < panes;) {
                auto *row = new QSplitter(Qt::Horizontal, root);
                row->setChildrenCollapsible(false);
                root->addWidget(row);
                for (unsigned c = 0; c < cols && i < panes; ++c, ++i) {
                    auto *terminal = makeView(row);
                    row->addWidget(terminal);
                    if (!view) view = terminal;
                }
                row->setSizes(QList<int>(row->count(), 1));
            }
            root->setSizes(QList<int>(root->count(), 1));
        }
        const int index = tabs_->insertWidget(inherit ? neighbor : tabs_->count(), root);
        tabs_->setCurrentIndex(index);
        view->setFocus();
    }

    void switchGroup(int offset) {
        if(surface_->currentWidget()==overview_){overview_->cycle(offset);return;}
        if(tabs_->count())tabs_->setCurrentIndex((tabs_->currentIndex()+offset+tabs_->count())%tabs_->count());
    }

    void focusCurrent() {
        if (auto *view = activeView()) view->setFocus();
    }

    void cyclePane(int offset) {
        restoreAllPanes();
        auto views = currentViews();
        if (views.isEmpty()) return;
        auto *active = activeView();
        auto index = views.indexOf(active);
        views[(index + offset + views.size()) % views.size()]->setFocus();
    }

    void split(Qt::Orientation orientation) {
        if(surface_->currentWidget()==overview_)hideOverview();
        restoreAllPanes();
        auto *active = activeView();
        if (!active || currentViews().size() >= 16 || totalViews() >= 32) { QApplication::beep(); return; }
        auto *parent = qobject_cast<QSplitter *>(active->parentWidget());
        if (!parent) return;
        const int index = parent->indexOf(active);
        TerminalView *view = nullptr;
        if (parent->orientation() == orientation || parent->count() == 1) {
            parent->setOrientation(orientation);
            view = makeView(parent);
            parent->insertWidget(index + 1, view);
            QList<int> sizes(parent->count(), 1);
            parent->setSizes(sizes);
        } else {
            auto *nested = new QSplitter(orientation);
            nested->setChildrenCollapsible(false);
            QWidget *original = parent->replaceWidget(index, nested);
            if (!original) { delete nested; return; }
            nested->addWidget(original);
            view = makeView(nested);
            nested->addWidget(view);
            nested->setSizes({1, 1});
        }
        view->show();
        view->setFocus();
    }

    void closeTab(int index) {
        const bool preview=surface_->currentWidget()==overview_;
        restoreAllPanes();
        if (index < 0 || index >= tabs_->count()) return;
        auto *page = tabs_->widget(index);
        tabs_->removeWidget(page);
        page->deleteLater(); // Avoid deleting a shortcut event receiver mid-dispatch.
        if (!tabs_->count()) {overview_->release();close();}
        else if(preview) refreshOverview();
        else focusCurrent();
    }

    void closePane(TerminalView *requested=nullptr) {
        const bool preview=surface_->currentWidget()==overview_;
        auto *view=requested?requested:preview?overview_->entries().value(overview_->selected()).view.data():activeView();
        if(!view)return;
        int group=-1;QList<TerminalView*> views;
        for(int i=0;i<tabs_->count();++i){views.clear();collect(tabs_->widget(i),views);if(views.contains(view)){group=i;break;}}
        if(group<0)return;
        restoreAllPanes();
        if(views.size()<=1){closeTab(group);return;}
        QWidget *root=tabs_->widget(group);
        auto *parent = qobject_cast<QSplitter *>(view->parentWidget());
        if (!parent) return;
        view->hide(); view->setParent(this); view->deleteLater();
        // Collapse redundant nested splitters so repeated edits don't leave
        // empty containers or a growing widget hierarchy.
        while (parent && parent != root && parent->count() <= 1) {
            auto *grandparent = qobject_cast<QSplitter *>(parent->parentWidget());
            if (!grandparent) break;
            int index = grandparent->indexOf(parent);
            if (parent->count() == 1) {
                QWidget *child = parent->widget(0);
                child->setParent(nullptr);
                QWidget *old = grandparent->replaceWidget(index, child);
                delete old;
                child->show();
            } else delete parent;
            parent = grandparent;
        }
        if(preview)refreshOverview();else focusCurrent();
    }

    void changeAllFonts(int step) {
        fontSize_=unsigned(std::clamp(step ? int(fontSize_)+step : 12,7,30));
        for(int i=0;i<tabs_->count();++i){ QList<TerminalView*> views;collect(tabs_->widget(i),views);for(auto *view:views)view->setFontPoints(int(fontSize_)); }
    }
    unsigned totalViews() const {
        unsigned count = 0;
        for (int i = 0; i < tabs_->count(); ++i) {
            QList<TerminalView *> views;
            collect(tabs_->widget(i), views);
            count += static_cast<unsigned>(views.size());
        }
        return count;
    }

    void saveSplitters(QWidget *widget) {
        if (auto *splitter = qobject_cast<QSplitter *>(widget)) {
            zoomStates_.push_back({splitter, splitter->saveState()});
            for (int i = 0; i < splitter->count(); ++i) saveSplitters(splitter->widget(i));
        }
    }

    static void revealChildren(QWidget *widget) {
        if (auto *splitter = qobject_cast<QSplitter *>(widget)) {
            for (int i = 0; i < splitter->count(); ++i) {
                QWidget *child = splitter->widget(i);
                child->show();
                revealChildren(child);
            }
        }
    }

    void restoreAllPanes() {
        if (!zoomRoot_) return;
        QPointer<TerminalView> focused = zoomPane_;
        QWidget *root = zoomRoot_;
        zoomRoot_ = nullptr;
        zoomPane_ = nullptr;
        revealChildren(root);
        for (auto &state : zoomStates_)
            if (state.first) state.first->restoreState(state.second);
        zoomStates_.clear();
        if (focused && root == tabs_->currentWidget()) focused->setFocus();
    }

    void toggleOverview(){
        if(surface_->currentWidget()==overview_){hideOverview();return;}
        auto *active=activeView();if(!active)return;
        overviewOrigin_=active;
        refreshOverview(active);
        surface_->setCurrentWidget(overview_);
        overview_->setFocus(Qt::ShortcutFocusReason);
    }
    void refreshOverview(TerminalView *selected=nullptr){
        if(!selected)selected=overview_->entries().value(overview_->selected()).view.data();
        QList<Overview::Entry> entries;
        for(int group=0;group<tabs_->count();++group){
            QList<TerminalView*> views;collect(tabs_->widget(group),views);
            for(int pane=0;pane<views.size();++pane)entries.push_back({views[pane],group,pane});
        }
        const auto contains=[&](TerminalView *v){return std::any_of(entries.cbegin(),entries.cend(),[v](const auto &e){return e.view==v;});};
        if(!contains(overviewOrigin_))overviewOrigin_=activeView();
        if(!contains(selected))selected=overviewOrigin_;
        overview_->setEntries(std::move(entries),selected);
        if(surface_->currentWidget()==overview_)overview_->setFocus(Qt::ShortcutFocusReason);
    }
    void hideOverview(){
        if(surface_->currentWidget()!=overview_)return;
        surface_->setCurrentWidget(tabs_);
        if(overviewOrigin_)overviewOrigin_->setFocus(Qt::ShortcutFocusReason);
        else focusCurrent();
        overviewOrigin_=nullptr;
        overview_->release();
    }
    void choosePreview(int index){
        if(index<0||index>=overview_->entries().size())return;
        const auto entry=overview_->entries()[index];
        hideOverview();
        if(!entry.view||entry.group>=tabs_->count())return;
        restoreAllPanes();
        tabs_->setCurrentIndex(entry.group);
        entry.view->setFocus(Qt::ShortcutFocusReason);
        if(currentViews().size()>1)toggleZoom();
    }

    void toggleZoom() {
        if (zoomRoot_) { restoreAllPanes(); return; }
        TerminalView *focus = activeView();
        if (!focus || currentViews().size() <= 1) return;
        zoomRoot_ = tabs_->currentWidget();
        zoomPane_ = focus;
        saveSplitters(zoomRoot_);
        QWidget *branch = focus;
        while (auto *parent = qobject_cast<QSplitter *>(branch->parentWidget())) {
            for (int i = 0; i < parent->count(); ++i)
                if (parent->widget(i) != branch) parent->widget(i)->hide();
            if (parent == zoomRoot_) break;
            branch = parent;
        }
        focus->setFocus();
    }

    QPointer<QWidget> zoomRoot_;
    QPointer<TerminalView> zoomPane_;
    QList<std::pair<QPointer<QSplitter>, QByteArray>> zoomStates_;
    QStackedWidget *tabs_ = nullptr;
    QStackedWidget *surface_=nullptr;
    Overview *overview_=nullptr;
    QPointer<TerminalView> overviewOrigin_;
    QAction *newTabAction_ = nullptr, *closeAction_ = nullptr,
            *hSplitAction_ = nullptr, *vSplitAction_ = nullptr, *zoomAction_ = nullptr;
    QByteArray cwd_, shell_;
    unsigned history_, fontSize_;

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
    if (argc == 2 && QByteArray(argv[1]) == "--protocol-test") return myterm_protocol_test(0);
    if (argc == 2 && QByteArray(argv[1]) == "--emit-test") return myterm_protocol_test(1);
    // MyWM normally exports GTK3/Breeze globally. This terminal already
    // supplies its own flat palette and raster UI; loading a second toolkit
    // only wastes memory. Preserve the original environment for PTY children.
    const bool minimalTheme=qEnvironmentVariable("MYTERM_DESKTOP_THEME")!="1";
    const bool hadTheme=qEnvironmentVariableIsSet("QT_QPA_PLATFORMTHEME"),hadStyle=qEnvironmentVariableIsSet("QT_STYLE_OVERRIDE");
    const QByteArray originalTheme=qgetenv("QT_QPA_PLATFORMTHEME"),originalStyle=qgetenv("QT_STYLE_OVERRIDE");
    if(minimalTheme){qputenv("QT_QPA_PLATFORMTHEME","generic");qputenv("QT_STYLE_OVERRIDE","Fusion");}
    QApplication app(argc, argv);
    if(minimalTheme){
        app.setStyle("Fusion");
        if(hadTheme)qputenv("QT_QPA_PLATFORMTHEME",originalTheme);else qunsetenv("QT_QPA_PLATFORMTHEME");
        if(hadStyle)qputenv("QT_STYLE_OVERRIDE",originalStyle);else qunsetenv("QT_STYLE_OVERRIDE");
    }
    QPalette palette=app.palette(); palette.setColor(QPalette::Window,Qt::black); palette.setColor(QPalette::Base,Qt::black); palette.setColor(QPalette::Text,Qt::white); palette.setColor(QPalette::WindowText,Qt::white); app.setPalette(palette);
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
    QCommandLineOption panes(QStringLiteral("panes"), QStringLiteral("Initial pane count (1..16)"), QStringLiteral("count"), QStringLiteral("1"));
    QCommandLineOption focused(QStringLiteral("focused"), QStringLiteral("Start with the focused pane expanded"));
    QCommandLineOption allPanes(QStringLiteral("all-panes"), QStringLiteral("Show all panes initially (default)"));
    QCommandLineOption size(QStringLiteral("size"), QStringLiteral("Initial logical window size WIDTHxHEIGHT"), QStringLiteral("size"), QStringLiteral("900x600"));
    QCommandLineOption fontSize(QStringLiteral("font-size"), QStringLiteral("Terminal point size (7..30)"), QStringLiteral("points"), QStringLiteral("12"));
    QCommandLineOption selectionTest("selection-bench","Compare full-window versus damaged-row selection raster work in a fixture");
    QCommandLineOption damageTest("damage-test","Verify partial paint parity and count raster traversal in a fixture");
    QCommandLineOption notificationTest("self-test-notifications","Verify actual D-Bus delivery on an expressly private test bus");
    QCommandLineOption protocolTest("protocol-test","Run deterministic VT and image protocol assertions without a display");
    QCommandLineOption emitTest("emit-test","Display a color/Unicode/Kitty PNG gallery in the current terminal");
    parser.addOptions({cwd, shell, history, selfTest, panes, focused, allPanes, size, fontSize, protocolTest, emitTest, notificationTest, selectionTest, damageTest});
    parser.process(app);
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
    if (!panesOk || paneCount < 1 || paneCount > 16 || !fontOk || points < 7 || points > 30
            || !widthOk || !heightOk || width < 160 || height < 100 || width > 8192 || height > 8192
            || (parser.isSet(focused) && parser.isSet(allPanes))) {
        qCritical("Invalid pane count, font size, window size or focus mode");
        return 2;
    }
    const bool notificationTesting=parser.isSet(notificationTest);
    if(notificationTesting && qEnvironmentVariable("MYTERM_PRIVATE_TEST_BUS")!="1") return 2;
    const bool selectionTesting=parser.isSet(selectionTest);
    const bool damageTesting=parser.isSet(damageTest);
    const bool testing = parser.isSet(selfTest) || notificationTesting || selectionTesting || damageTesting;
    Window window(parser.value(cwd).toUtf8(),
                  testing ? QByteArray("/bin/sh") : parser.value(shell).toUtf8(), lines,
                  paneCount, parser.isSet(focused), QSize(width, height), points);
    window.show();
    TestNotificationSink sink;
    if(damageTesting) {
        auto *view=window.activeView();if(!view||!view->ready())return 1;
        return view->verifyDamagePainting()&&view->verifyStaticImageDamage()?0:1;
    }
    if(notificationTesting) {
        auto bus=QDBusConnection::sessionBus();
        if(!bus.registerService("org.freedesktop.Notifications") || !bus.registerVirtualObject("/org/freedesktop/Notifications",&sink))return 2;
        auto *view=window.activeView();if(!view||!view->ready())return 1;
        QTimer::singleShot(80,view,[view] {
            view->sendInput("printf '\\033]9;fixture-one\\007\\033]777;notify;Codex;fixture-two\\007\\033]99;;fixture-three\\007\\033]9;4;1;50\\007\\007'\n");
        });
        QTimer::singleShot(700,&window,[&sink] {
            if(sink.correct && sink.received==3){fprintf(stderr,"MyTerm real D-Bus notification delivery PASS\n");QCoreApplication::exit(0);}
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
        if(!window.verifyOverviewActions()){fprintf(stderr,"MyTerm overview close/new/zero-padding self-test failed\n");return 1;}
        if (!window.verifyAppMouse()) { fprintf(stderr,"MyTerm app mouse routing self-test failed\n"); return 1; }
        if (!window.verifyExitedSession()) { fprintf(stderr,"MyTerm exited session retention/Enter close self-test failed\n"); return 1; }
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
