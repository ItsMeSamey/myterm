#include "page_stack.hpp"
#include <QApplication>
#include <QMainWindow>
#include <cstdio>

class MockPane final : public QWidget {
public:
    explicit MockPane(bool compact):compact_(compact){setSizePolicy(QSizePolicy::Expanding,QSizePolicy::Expanding);}
    QSize sizeHint() const override{return QSize(800,500);}
    QSize minimumSizeHint() const override{return compact_?terminalPaneMinimumHint():QSize(18,21);}
private:
    bool compact_;
};
static void drain(){QCoreApplication::processEvents();QCoreApplication::sendPostedEvents();QCoreApplication::processEvents();}
int main(int argc,char**argv){
    QApplication app(argc,argv);
    {
        QMainWindow window;
        auto *stack=new QStackedWidget(&window);
        auto *small=new MockPane(false);stack->addWidget(small);
        auto *large=new QSplitter(Qt::Horizontal);large->setChildrenCollapsible(false);large->setHandleWidth(1);
        for(int i=0;i<120;++i)large->addWidget(new MockPane(false));
        stack->addWidget(large);window.setCentralWidget(stack);window.resize(800,450);window.show();drain();
        const auto min=window.minimumSizeHint();
        fprintf(stderr,"STOCK_STACK minimum=%dx%d actual=%dx%d\n",min.width(),min.height(),window.width(),window.height());
        if(min.width()<=800)return 1; // actual known layout-pressure reproducer
    }
    QMainWindow window;
    auto *surface=new CurrentPageStack(&window),*tabs=new CurrentPageStack(surface);
    surface->addWidget(tabs);auto *overview=new QWidget;surface->addWidget(overview);
    auto *normal=createTerminalSplitter(Qt::Horizontal,tabs);normal->addWidget(new MockPane(true));tabs->addWidget(normal);
    auto *large=createTerminalSplitter(Qt::Horizontal,tabs);tabs->addWidget(large);
    window.setCentralWidget(surface);window.resize(800,450);window.show();drain();
    const auto wanted=window.size();if(wanted!=QSize(800,450))return 2;
    tabs->setCurrentWidget(large);
    for(int i=0;i<120;++i){large->addWidget(new MockPane(true));large->setSizes(QList<int>(large->count(),1));}
    drain();if(window.size()!=wanted||window.minimumSizeHint().width()>wanted.width())return 3;
    surface->setCurrentWidget(overview);drain();if(window.size()!=wanted)return 4;
    tabs->setCurrentWidget(normal);surface->setCurrentWidget(tabs);drain();if(window.size()!=wanted)return 5;
    tabs->setCurrentWidget(large);drain();if(window.size()!=wanted)return 6;
    fprintf(stderr,"CURRENT_STACK PASS 120 mock split panes; visible/overview/other group size %dx%d\n",wanted.width(),wanted.height());
    return 0;
}
