// AI-hint: Browser settings for the test card: no first-run pages, portals, animation, chat panel or sidebar.
// AI-related: src/mios-rs/mios-tests/src/hyprland_and_3d/live/spawn.rs
user_pref("browser.startup.homepage_override.mstone", "ignore");
user_pref("browser.aboutwelcome.enabled", false);
user_pref("browser.sessionstore.resume_from_crash", false);
user_pref("browser.shell.checkDefaultBrowser", false);
user_pref("datareporting.policy.dataSubmissionEnabled", false);
user_pref("toolkit.telemetry.enabled", false);
user_pref("widget.use-xdg-desktop-portal.file-picker", 0);
user_pref("widget.use-xdg-desktop-portal.mime-handler", 0);
user_pref("widget.use-xdg-desktop-portal.settings", 0);
user_pref("widget.use-xdg-desktop-portal.location", 0);
user_pref("widget.use-xdg-desktop-portal.open-uri", 0);
user_pref("widget.use-xdg-desktop-portal.native-messaging", 0);
user_pref("general.smoothScroll", false);
user_pref("ui.prefersReducedMotion", 1);
user_pref("layout.css.devPixelsPerPx", "-1.0");
user_pref("mios.portal.chat.autohide", false);
user_pref("sidebar.revamp", false);
user_pref("sidebar.verticalTabs", false);
