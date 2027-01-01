#!/usr/bin/env python3
# AI-hint: Disposable GTK4 fields for OSK QA. Never prints field contents.
"""Disposable GTK4 fields for OSK QA. Never prints field contents."""
import gi

gi.require_version("Gtk", "4.0")
from gi.repository import Gtk


def on_activate(app):
    win = Gtk.ApplicationWindow(application=app, title="mios-osk-qa-gtk4")
    win.set_default_size(360, 200)
    box = Gtk.Box(orientation=Gtk.Orientation.VERTICAL, spacing=6)
    entry = Gtk.Entry()
    entry.set_placeholder_text("editable")
    password = Gtk.PasswordEntry()
    box.append(entry)
    box.append(password)
    win.set_child(box)
    win.present()
    entry.grab_focus()


if __name__ == "__main__":
    app = Gtk.Application(application_id="mios.osk.qa.gtk4")
    app.connect("activate", on_activate)
    raise SystemExit(app.run(None))
