#!/usr/bin/env python3
# AI-hint: Disposable GTK3 fields for OSK QA. Never prints field contents.
"""Disposable GTK3 fields for OSK QA. Never prints field contents."""
import gi

gi.require_version("Gtk", "3.0")
from gi.repository import Gtk


class App(Gtk.Window):
    def __init__(self):
        super().__init__(title="mios-osk-qa-gtk3")
        self.set_default_size(360, 200)
        box = Gtk.Box(orientation=Gtk.Orientation.VERTICAL, spacing=6)
        self.entry = Gtk.Entry()
        self.entry.set_placeholder_text("editable")
        self.password = Gtk.Entry()
        self.password.set_visibility(False)
        self.readonly = Gtk.Entry()
        self.readonly.set_editable(False)
        for widget in (self.entry, self.password, self.readonly):
            box.pack_start(widget, False, False, 0)
        self.add(box)
        self.connect("destroy", Gtk.main_quit)
        self.show_all()
        self.entry.grab_focus()


if __name__ == "__main__":
    App()
    Gtk.main()
