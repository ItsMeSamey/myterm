#pragma once
#include <QStackedWidget>
#include <QSizePolicy>
#include <QSplitter>

// A hidden tab must not enlarge the window. The active page is the only
// relevant geometry hint; an explicitly ignored splitter may be clipped
// within the available surface rather than making its global window huge.
class CurrentPageStack final : public QStackedWidget {
public:
    explicit CurrentPageStack(QWidget *parent=nullptr) : QStackedWidget(parent) {
        connect(this,&QStackedWidget::currentChanged,this,[this]{updateGeometry();});
    }
    QSize sizeHint() const override {
        auto *page=currentWidget();
        return page?page->sizeHint():QSize(0,0);
    }
    QSize minimumSizeHint() const override {
        auto *page=currentWidget();
        if(!page)return QSize(0,0);
        const auto explicitMinimum=page->minimumSize();
        auto hint=page->minimumSizeHint().expandedTo(explicitMinimum);
        if(page->sizePolicy().horizontalPolicy()==QSizePolicy::Ignored)hint.setWidth(explicitMinimum.width());
        if(page->sizePolicy().verticalPolicy()==QSizePolicy::Ignored)hint.setHeight(explicitMinimum.height());
        return hint;
    }
};
inline QSize terminalPaneMinimumHint(){return QSize(1,1);}
inline QSplitter *createTerminalSplitter(Qt::Orientation orientation,QWidget *parent=nullptr){
    auto *split=new QSplitter(orientation,parent);
    split->setChildrenCollapsible(false);
    split->setHandleWidth(1);
    split->setSizePolicy(QSizePolicy::Ignored,QSizePolicy::Ignored);
    return split;
}
