// Include the actual adapter in a dedicated test translation unit. No
// production changes; all widgets/PTYs belong to this disposable test.
#define main myterm_original_main
#define MYTERM_BUILD_VERSION "lifetime-test"
#define MYTERM_QA_FIXTURES
#include "main.cpp"
#undef main
#include <QTemporaryDir>
static QAction *action(Window &w,const char *name){
 for(auto *a:w.actions())if(a->text()==QString::fromUtf8(name))return a;
 return nullptr;
}
static bool overviewVisible(Window &w){
 for(auto *child:w.findChildren<QWidget*>())if(auto *o=dynamic_cast<Overview*>(child))return o->isVisible();
 return false;
}
static void postKey(TerminalView *v,int k,Qt::KeyboardModifiers mods){
 QCoreApplication::postEvent(v,new QKeyEvent(QEvent::KeyPress,k,mods));
}
int main(int argc,char **argv){
 QApplication app(argc,argv);
 if(qEnvironmentVariable("QT_QPA_PLATFORM")!="offscreen" ||
    qEnvironmentVariable("MYTERM_PRIVATE_TEST_BUS")!="1")return 2;
 QTemporaryDir tmp;
 if(!tmp.isValid())return 2;
 Window w(tmp.path().toUtf8(),"/bin/sh",100,1,false,QSize(640,320),12,false);
 w.show();
 auto *newGroup=action(w,"New tab"),*closeGroup=action(w,"Close tab");
 auto *split=action(w,"Split horizontally"),*closePane=action(w,"Close pane / tab");
 if(!newGroup||!closeGroup||!split||!closePane)return 2;
 // Queue key delivery on retiring pane, then close/recreate synchronously in
 // the same event-loop turn; QObject has not processed DeferredDelete.
 split->trigger();
 QPointer<TerminalView> old=w.activeView();
 // The real close policy must have settled on an idle shell before
 // deliberately queuing stale input. Never bypass a confirmation dialog.
 if(!Window::waitCloseRisk(old,MYTERM_CLOSE_SAFE))return 2;
 const auto oldId=old->paneId();
 postKey(old,Qt::Key_Space,Qt::ControlModifier);
 closePane->trigger();
 split->trigger();
 auto *replacement=w.activeView();
 if(!old||!replacement||replacement->paneId()==oldId||replacement==old)return 2;
 QCoreApplication::sendPostedEvents(old,QEvent::KeyPress);
 const bool staleOverview=overviewVisible(w);
 fprintf(stderr,"retired pane=%u replacement=%u stale overview=%d\n",oldId,replacement->paneId(),staleOverview);
 if(staleOverview)action(w,"Pane overview")->trigger();
 QCoreApplication::sendPostedEvents(nullptr,QEvent::DeferredDelete);
 if(old){fprintf(stderr,"retired pane never destroyed\n");return 2;}
 // Same test for whole groups (FORGET_NODE / REMOVE_GROUP path).
 newGroup->trigger();newGroup->trigger();
 old=w.activeView();
 if(!Window::waitCloseRisk(old,MYTERM_CLOSE_SAFE))return 2;
 const auto oldGroupPane=old->paneId();
 postKey(old,Qt::Key_Tab,Qt::ControlModifier);
 closeGroup->trigger();
 newGroup->trigger();
 replacement=w.activeView();
 if(!old||!replacement||replacement->paneId()==oldGroupPane||replacement==old)return 2;
 QCoreApplication::sendPostedEvents(old,QEvent::KeyPress);
 const bool staleGroup=w.activeView()!=replacement;
 fprintf(stderr,"retired group pane=%u replacement=%u stale group switch=%d\n",oldGroupPane,replacement->paneId(),staleGroup);
 QCoreApplication::sendPostedEvents(nullptr,QEvent::DeferredDelete);
 if(old)return 2;
 // Positive control: live notifications reach private test bus.
 TestNotificationSink sink;
 auto bus=QDBusConnection::sessionBus();
 if(!bus.registerService("org.freedesktop.Notifications")||
    !bus.registerVirtualObject("/org/freedesktop/Notifications",&sink))return 2;
 auto spin=[&](int ms){QElapsedTimer time;time.start();do{
   QCoreApplication::processEvents();QThread::msleep(5);
 }while(time.elapsed()<ms);};
 if(!Window::waitCloseRisk(replacement,MYTERM_CLOSE_SAFE)||
    !replacement->sendInput("printf '\\033]9;fixture-one\\007'\n"))return 2;
 {QElapsedTimer wait;wait.start();while(!sink.received&&wait.elapsed()<1800)spin(30);}
 if(sink.received!=1||!sink.correct){fprintf(stderr,"live notification control failed count=%d\n",sink.received);return 2;}
 // Queue a socket notifier activation belonging to a retired pane before
 // logical close. Do not pump the Qt loop while the PTY worker receives it.
 split->trigger();old=w.activeView();
 if(!Window::waitCloseRisk(old,MYTERM_CLOSE_SAFE))return 2;
 auto *notifier=old->findChild<QSocketNotifier*>();
 if(!notifier||!old->sendInput("printf '\\033]777;notify;Codex;fixture-two\\007'\n"))return 2;
 QThread::msleep(250);
 // Wait for the synthetic printf to finish without dispatching its
 // pending GUI notification. The stale queued notifier is the test.
 QElapsedTimer closeReady;closeReady.start();
 while(old->closeRisk()!=MYTERM_CLOSE_SAFE&&closeReady.elapsed()<2000)QThread::msleep(5);
 if(old->closeRisk()!=MYTERM_CLOSE_SAFE)return 2;
 QCoreApplication::postEvent(notifier,new QEvent(QEvent::SockAct));
 closePane->trigger();split->trigger();
 if(!old)return 2;
 const bool staleNotifierEnabled=notifier->isEnabled()||old->ready();
 QCoreApplication::sendPostedEvents(notifier,QEvent::SockAct);
 // Explicitly dispatch the queued bus request and verify no retired notice.
 spin(350);
 const bool staleNotice=sink.received!=1;
 fprintf(stderr,"live notice=1, retired notice count=%d, retired notifier/ready=%d\n",sink.received,staleNotifierEnabled);
 QCoreApplication::sendPostedEvents(nullptr,QEvent::DeferredDelete);
 // Retired context-menu event must not enter a nested menu on the
 // replacement window. A zero timer closes any erroneously opened menu.
 split->trigger();old=w.activeView();
 if(!Window::waitCloseRisk(old,MYTERM_CLOSE_SAFE))return 2;
 QCoreApplication::postEvent(old,new QContextMenuEvent(QContextMenuEvent::Mouse,QPoint(1,1),old->mapToGlobal(QPoint(1,1))));
 closePane->trigger();split->trigger();
 bool staleMenu=false;
 QTimer::singleShot(0,&w,[&]{
   for(auto *widget:QApplication::topLevelWidgets()){
     auto *menu=qobject_cast<QMenu*>(widget);
     if(menu&&menu->isVisible()){staleMenu=true;menu->close();}
   }
 });
 QCoreApplication::sendPostedEvents(old,QEvent::ContextMenu);
 QCoreApplication::processEvents();
 fprintf(stderr,"retired context menu=%d\n",staleMenu);
 QCoreApplication::sendPostedEvents(nullptr,QEvent::DeferredDelete);
 // The old context menu can already have entered exec() before a
 // queued close runs. Retiring its originating pane must dismiss the menu.
 replacement=w.activeView();
 if(!Window::waitCloseRisk(replacement,MYTERM_CLOSE_SAFE))return 2;
 bool nestedSurvives=false,nestedSeen=false;
 QTimer::singleShot(0,&w,[&]{
   QPointer<QMenu> menu;
   for(auto *widget:QApplication::topLevelWidgets())if(auto *m=qobject_cast<QMenu*>(widget);m&&m->isVisible())menu=m;
   if(!menu)return;
   nestedSeen=true;
   closePane->trigger();split->trigger();
   nestedSurvives=menu&&menu->isVisible();
   if(menu&&menu->isVisible())menu->close();
 });
 QContextMenuEvent ctx(QContextMenuEvent::Mouse,QPoint(1,1),replacement->mapToGlobal(QPoint(1,1)));
 QCoreApplication::sendEvent(replacement,&ctx);
 if(!nestedSeen){fprintf(stderr,"live context menu control failed\n");return 2;}
 fprintf(stderr,"live nested menu survives owning pane retirement=%d\n",nestedSurvives);
 QCoreApplication::sendPostedEvents(nullptr,QEvent::DeferredDelete);
 const bool failed=staleOverview||staleGroup||staleNotice||staleNotifierEnabled||staleMenu||nestedSurvives;
 fprintf(stderr,"PANE_LIFETIME %s\n",failed?"FAIL":"PASS");
 return failed?1:0;
}
