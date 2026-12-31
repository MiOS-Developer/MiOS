// AI-hint: An app that exports a GTK-shaped menubar (org.gtk.Menus and org.gtk.Actions) without opening a window; it writes each activated item to a file.
// AI-related: src/mios-rs/mios-tests/src/dock_and_shell_qml/app_menus.rs, src/mios-rs/miosd/src/appmenu.rs
// usage: appmenu_gio MARKER_FILE
#include <gio/gio.h>
#include <stdio.h>

static const char *marker;
static void mark(GSimpleAction *action, GVariant *arg, gpointer data) {
    (void)data;
    FILE *f = fopen(marker, "a");
    fprintf(f, "%s%s%s\n", g_action_get_name(G_ACTION(action)), arg ? " " : "", arg ? g_variant_get_string(arg, NULL) : "");
    fclose(f);
    if (g_action_get_state_type(G_ACTION(action)))
        g_simple_action_set_state(action, arg ? arg : g_variant_new_boolean(!g_variant_get_boolean(g_action_get_state(G_ACTION(action)))));
}
static GSimpleAction *action(GSimpleActionGroup *group, const char *name, const char *type, GVariant *state) {
    GVariantType *t = type ? g_variant_type_new(type) : NULL;
    GSimpleAction *a = state ? g_simple_action_new_stateful(name, t, state) : g_simple_action_new(name, t);
    g_signal_connect(a, "activate", G_CALLBACK(mark), NULL);
    g_action_map_add_action(G_ACTION_MAP(group), G_ACTION(a));
    return a;
}

int main(int argc, char **argv) {
    if (argc != 2)
        return 2;
    marker = argv[1];
    GSimpleActionGroup *app = g_simple_action_group_new(), *win = g_simple_action_group_new();
    action(app, "open", NULL, NULL);
    action(app, "recent", "s", NULL);
    g_simple_action_set_enabled(action(app, "disabled", NULL, NULL), FALSE);
    action(win, "grid", NULL, g_variant_new_boolean(TRUE));
    action(win, "zoom", "s", g_variant_new_string("100"));

    GMenu *bar = g_menu_new(), *file = g_menu_new(), *recent = g_menu_new(), *view = g_menu_new(), *zoom = g_menu_new(), *rest = g_menu_new();
    GMenuItem *open = g_menu_item_new("_Open", "app.open");
    g_menu_item_set_attribute(open, "accel", "s", "<Control>o");
    g_menu_append_item(file, open);
    g_menu_append(recent, "one.txt", "app.recent::one.txt");
    g_menu_append_submenu(file, "_Recent", G_MENU_MODEL(recent));
    g_menu_append(rest, "Disabled Item", "app.disabled");
    g_menu_append_section(file, NULL, G_MENU_MODEL(rest));
    g_menu_append(view, "Show _Grid", "win.grid");
    g_menu_append(zoom, "Zoom 100%", "win.zoom::100");
    g_menu_append(zoom, "Zoom 200%", "win.zoom::200");
    g_menu_append_section(view, NULL, G_MENU_MODEL(zoom));
    g_menu_append_submenu(bar, "_File", G_MENU_MODEL(file));
    g_menu_append_submenu(bar, "_View", G_MENU_MODEL(view));

    GError *error = NULL;
    GDBusConnection *bus = g_bus_get_sync(G_BUS_TYPE_SESSION, NULL, &error);
    if (!bus)
        g_error("session bus: %s", error->message);
    g_dbus_connection_export_action_group(bus, "/org/mios/Fixture", G_ACTION_GROUP(app), NULL);
    g_dbus_connection_export_action_group(bus, "/org/mios/Fixture/window/1", G_ACTION_GROUP(win), NULL);
    g_dbus_connection_export_menu_model(bus, "/org/mios/Fixture/menus/menubar", G_MENU_MODEL(bar), NULL);
    fclose(fopen(marker, "a")); // ready
    g_main_loop_run(g_main_loop_new(NULL, FALSE));
}
