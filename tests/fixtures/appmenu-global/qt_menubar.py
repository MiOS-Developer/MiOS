#!/usr/bin/env python3
# AI-hint: Qt 6 Widgets global-menu fixture for src/mios-rs/mios-tests/src/hyprland_and_3d/live/shell/menus.rs (PySide6, else PyQt6).
# AI-related: src/mios-rs/miosd/src/appmenu.rs, usr/share/mios/hyprland/plugins/mios-appmenu/main.cpp, src/mios-rs/mios-tests/src/hyprland_and_3d/live/shell/menus.rs
# AI-functions: main
"""Usage: qt_menubar.py APP_ID MARKER_FILE [--tool-window]

A native Wayland QMainWindow whose QMenuBar Qt exports as com.canonical.dbusmenu (/MenuBar/<n>, created only while
com.canonical.AppMenu.Registrar is on the bus) and, under a compositor with org_kde_kwin_appmenu (the mios-appmenu
plugin), announces per surface. The export is Qt's own platform code, so the binding does not change what the bus sees.
Menus: File (Open... Ctrl+O, a "Recent" submenu filled lazily on aboutToShow, a disabled item), View (checkable
"Show Grid" Ctrl+G, an exclusive Zoom radio group). --tool-window also maps a second toplevel WITHOUT a menubar, which
must get no menu pills. Each triggered action is appended to the marker file as "<text>[ <checked>]".
"""

import sys

try:
    from PySide6.QtGui import QActionGroup, QGuiApplication, QKeySequence
    from PySide6.QtWidgets import QApplication, QLabel, QMainWindow, QWidget
except ImportError:
    from PyQt6.QtGui import QActionGroup, QGuiApplication, QKeySequence
    from PyQt6.QtWidgets import QApplication, QLabel, QMainWindow, QWidget


def main():
    app = QApplication(sys.argv)
    args = app.arguments()
    if len(args) < 3:
        sys.stderr.write("usage: qt_menubar APP_ID MARKER_FILE [--tool-window]\n")
        return 2
    QGuiApplication.setDesktopFileName(args[1])  # the Wayland app_id
    marker = args[2]

    def mark(line):
        with open(marker, "a", encoding="utf-8") as f:
            f.write(line + "\n")

    win = QMainWindow()
    win.setWindowTitle("Qt menubar fixture")
    win.setCentralWidget(QLabel("Qt menubar fixture"))
    win.resize(520, 340)
    file_menu = win.menuBar().addMenu("&File")
    open_action = file_menu.addAction("&Open…")
    open_action.setShortcut(QKeySequence("Ctrl+O"))
    open_action.triggered.connect(lambda *_: mark("Open…"))
    recent = file_menu.addMenu("&Recent")

    def fill_recent():
        if not recent.isEmpty():
            return
        one = recent.addAction("one.txt")
        one.triggered.connect(lambda *_: mark("one.txt"))

    recent.aboutToShow.connect(fill_recent)
    file_menu.addSeparator()
    disabled = file_menu.addAction("Disabled Item")
    disabled.setEnabled(False)

    view = win.menuBar().addMenu("&View")
    grid = view.addAction("Show &Grid")
    grid.setCheckable(True)
    grid.setChecked(True)
    grid.setShortcut(QKeySequence("Ctrl+G"))
    grid.triggered.connect(lambda on: mark("Show Grid " + ("on" if on else "off")))
    view.addSeparator()
    zoom = QActionGroup(win)
    zoom.setExclusive(True)
    for label in ("Zoom 100%", "Zoom 200%"):
        a = view.addAction(label)
        a.setCheckable(True)
        a.setChecked(label == "Zoom 100%")
        zoom.addAction(a)
        a.triggered.connect(lambda *_, text=label: mark(text))
    win.show()

    tool = QWidget()
    if "--tool-window" in args:
        tool.setWindowTitle("Qt tool window")
        tool.resize(300, 200)
        tool.show()
    return app.exec()


if __name__ == "__main__":
    sys.exit(main())
