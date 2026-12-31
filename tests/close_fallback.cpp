// Linked only into a private offscreen test executable. Exercise the real
// window and dialog on kernels that cannot enumerate a shell's children.
#include <QApplication>
#include <QFileInfo>
#include <QMainWindow>
#include <QMessageBox>
#include <QPushButton>
#include <QTimer>
#include <cstdio>

namespace {
void checkFallback() {
    if (qEnvironmentVariable("QT_QPA_PLATFORM") != "offscreen" ||
        QFileInfo::exists("/proc/thread-self/children"))
        qFatal("Expected an offscreen fixture without procfs child lists");
    QTimer::singleShot(500, [] {
        QMainWindow *window = nullptr;
        for (auto *widget : QApplication::topLevelWidgets())
            if (auto *candidate = qobject_cast<QMainWindow *>(widget); candidate && candidate->isVisible())
                window = candidate;
        if (!window) qFatal("No visible terminal window");
        for (bool confirm : {false, true}) {
            bool shown = false;
            QTimer timer;
            timer.setSingleShot(true);
            QObject::connect(&timer, &QTimer::timeout, window, [&] {
                auto *box = qobject_cast<QMessageBox *>(QApplication::activeModalWidget());
                if (!box || box->objectName() != "mytermRunningClose" ||
                    !box->text().contains("cannot determine"))
                    qFatal("Expected unknown-job warning");
                auto *cancel = box->button(QMessageBox::Cancel);
                auto *accept = box->findChild<QPushButton *>("mytermConfirmClose");
                if (!cancel || !accept || box->defaultButton() != cancel ||
                    box->escapeButton() != cancel || box->buttonRole(accept) != QMessageBox::DestructiveRole)
                    qFatal("Unexpected close confirmation actions");
                shown = true;
                if (confirm) accept->click();
                else cancel->click();
            });
            timer.start(0);
            const bool closed = window->close();
            if (!shown || closed != confirm || window->isVisible() == confirm)
                qFatal("Cancel or confirm produced the wrong window state");
        }
        std::fprintf(stderr, "Unknown job warning, cancel and explicit close PASS\n");
        QCoreApplication::quit();
    });
}
}
Q_COREAPP_STARTUP_FUNCTION(checkFallback)
