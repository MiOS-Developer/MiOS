// AI-hint: A Qt 6 Widgets app with a menubar and a second window without one; it writes its bus name and each activated item to a file.
// AI-related: src/mios-rs/mios-tests/src/dock_and_shell_qml/app_menus.rs, src/mios-rs/miosd/src/appmenu.rs
// usage: appmenu_qt MARKER_FILE [own], where own keeps the menubar inside the window, so only accessibility offers it
#include <QDBusConnection>
#include <QActionGroup>
#include <QApplication>
#include <QFile>
#include <QMainWindow>
#include <QMenuBar>

int main(int argc, char **argv) {
    QApplication app(argc, argv);
    auto mark = [path = app.arguments().at(1)](const QString &line) {
        QFile f(path);
        if (f.open(QIODevice::Append))
            f.write((line + "\n").toUtf8());
    };
    QMainWindow win;
    win.setWindowTitle("Main window");
    win.resize(520, 340);
    win.menuBar()->setNativeMenuBar(!app.arguments().contains("own"));
    auto add = [&](QMenu *menu, const char *label, const char *keys = "", int checked = -1) {
        QAction *a = menu->addAction(label);
        a->setShortcut(QKeySequence(keys));
        if (checked >= 0) {
            a->setCheckable(true);
            a->setChecked(checked);
        }
        QObject::connect(a, &QAction::triggered, [=](bool on) { mark(QString(label).remove('&') + (checked < 0 ? "" : on ? " on" : " off")); });
        return a;
    };
    QMenu *file = win.menuBar()->addMenu("&File"), *view = win.menuBar()->addMenu("&View");
    add(file, "&Open", "Ctrl+O");
    // Filled only when it is about to show, as many Qt apps do.
    QMenu *recent = file->addMenu("&Recent");
    QObject::connect(recent, &QMenu::aboutToShow, [=] { if (recent->isEmpty()) add(recent, "one.txt"); });
    file->addSeparator();
    add(file, "Disabled Item")->setEnabled(false);
    add(view, "Show &Grid", "Ctrl+G", 1);
    view->addSeparator();
    QActionGroup zoom(&win);
    zoom.addAction(add(view, "Zoom 100%", "", 1));
    zoom.addAction(add(view, "Zoom 200%", "", 0));
    win.show();
    QWidget tool;
    tool.setWindowTitle("Tool window");
    tool.show();
    mark(QDBusConnection::sessionBus().baseService());
    return app.exec();
}
