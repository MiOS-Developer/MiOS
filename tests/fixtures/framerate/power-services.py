# AI-hint: Stand-ins for the power profile, tuned, battery and GameMode services on the private bus given as an address; lines on stdin change them.
# AI-related: src/mios-rs/mios-tests/src/hyprland_and_3d/live/framerate.rs
import sys

import gi

gi.require_version("Gio", "2.0")
from gi.repository import Gio, GLib

FLAGS = Gio.DBusConnectionFlags
BUS = Gio.DBusConnection.new_for_address_sync(sys.argv[1], FLAGS.AUTHENTICATION_CLIENT | FLAGS.MESSAGE_BUS_CONNECTION, None, None)
# Unbuffered: a buffer would take two lines at once, and nothing would wake the loop for the second.
STDIN = open(0, "rb", buffering=0)
TUNED = "com.redhat.tuned"
SERVICES = {  # stdin word: name (and interface), object, property, its type, how a line's value is read
    "profile": ("net.hadess.PowerProfiles", "/net/hadess/PowerProfiles", "ActiveProfile", "s", str),
    "battery": ("org.freedesktop.UPower", "/org/freedesktop/UPower", "OnBattery", "b", lambda word: word == "true"),
    "games": ("com.feralinteractive.GameMode", "/com/feralinteractive/GameMode", "ClientCount", "i", int),
}
now = {"profile": "power-saver", "battery": False, "games": 0, "tuned": ""}


def ask(method, *args):
    kinds = {str: "s", int: "u"}
    body = GLib.Variant("(" + "".join(kinds[type(arg)] for arg in args) + ")", args)
    BUS.call_sync("org.freedesktop.DBus", "/org/freedesktop/DBus", "org.freedesktop.DBus", method, body, None, 0, -1, None)


def serve(path, name, inside, on_call, on_get):
    node = Gio.DBusNodeInfo.new_for_xml(f'<node><interface name="{name}">{inside}</interface></node>')
    BUS.register_object(path, node.interfaces[0], on_call, on_get, None)


def line(_source, _condition):
    word, _, value = STDIN.readline().decode().strip().partition(" ")
    if word == "tuned":  # a host with TuneD and no power profile service
        now[word] = value
        ask("ReleaseName", SERVICES["profile"][0])
        BUS.emit_signal(None, "/Tuned", TUNED + ".control", "profile_changed", GLib.Variant("(sbs)", (value, True, "")))
    elif word in SERVICES:
        name, path, prop, kind, read = SERVICES[word]
        now[word] = read(value)
        ask("RequestName", name, 4)
        changed = GLib.Variant("(sa{sv}as)", (name, {prop: GLib.Variant(kind, now[word])}, []))
        BUS.emit_signal(None, path, "org.freedesktop.DBus.Properties", "PropertiesChanged", changed)
    else:
        sys.exit()
    return True


for word, (name, path, prop, kind, _) in SERVICES.items():
    get = lambda *_, word=word, kind=kind: GLib.Variant(kind, now[word])
    serve(path, name, f'<property name="{prop}" type="{kind}" access="read"/>', None, get)
    ask("RequestName", name, 4)
serve(
    "/Tuned",
    TUNED + ".control",
    '<method name="active_profile"><arg type="s" direction="out"/></method>',
    lambda *call: call[-1].return_value(GLib.Variant("(s)", (now["tuned"],))),
    None,
)
ask("RequestName", TUNED, 4)
print("ready", flush=True)
GLib.io_add_watch(STDIN.fileno(), GLib.IO_IN | GLib.IO_HUP, line)
GLib.MainLoop().run()
