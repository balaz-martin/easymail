# 0015 — Linux desktop conventions: Ctrl+Q, Settings in Edit, left Alt

* Status: accepted, 2026-11-29 (decision of the project owner, Martin Baláž,
  after testing on Fedora 43 with Orca)
* Specification: §25 (shortcut table: Mark read/unread = Ctrl+Q), §26.1
  (Exit = Alt+F4), §26.5 (Options and settings in Tools). This ADR is a
  recorded deviation on Linux only; Windows keeps the specification.

## Problem

On Linux desktops (GNOME, MATE, KDE) and in Thunderbird, Ctrl+Q quits an
application and Preferences are in the Edit menu. The specification follows
Windows and Outlook: Ctrl+Q marks a message read/unread, Exit is Alt+F4 and
Settings are in Tools. GTK also does not open the menu bar when Alt is
pressed and released alone (Windows does), it uses F10.

## Decision

1. **Shortcuts per platform.** `Action.linux_shortcut` overrides the
   default shortcut on Linux (`create_default_actions(platform)`,
   `ActionRegistry(platform=...)`, `sys.platform` when not given):
   * `app.exit` — Ctrl+Q (Windows: Alt+F4; on Linux the window manager
     still closes the window with Alt+F4);
   * `msg.mark_read` — Ctrl+Shift+M (Windows: Ctrl+Q). The single-letter
     alternative M is unchanged (off by default).
   Both stay reassignable in the shortcut manager; "Výchozí" there shows
   the platform default.
2. **Settings menu item.** `menu_layout(platform)`: on Linux
   `tools.settings` is the last item of Úpravy (after a separator), on
   Windows the last item of Nástroje. Ctrl+, opens it everywhere. The manual
   names the right menu (`{settings_menu}` in `help_text`).
3. **Left Alt opens the menu bar (GTK).** `easymail.ui.alt_menu.AltTap` in
   `wx.App.FilterEvent`: a press and release of the left Alt (keysym
   `Alt_L`) with no other key, modifier, mouse button or focus loss in
   between opens the first menu (Soubor) of the active frame's menu bar,
   exactly as Alt+S does (`gtk_widget_mnemonic_activate` on the first
   `GtkMenuItem`). It runs during the Alt release event: GTK 3 pops a menu up
   with its keyboard grab only while handling an event. The right Alt is
   AltGr on the Czech keyboard and never opens anything. Windows does this
   natively; nothing changes there.
4. **Quitting never loses a draft.** Because Ctrl+Q quits from anywhere,
   the main window closes the open composers first; when the user keeps
   one open ("Pokračovat v úpravách", or a draft that could not be saved),
   EasyMail does not quit and that composer comes to the front. Before, the
   main window closed anyway.

## Consequences

* The menus differ between Windows and Linux in one item; the manual follows
  the platform.
* Tests: `tests/python/test_linux_conventions.py` (both platforms' defaults
  without collisions, the menu layouts, the manual, the Alt tap rules, the
  cancelled quit). The menu opening itself was checked with Alt key events
  passed to GTK (`gtk_main_do_event`): the left Alt opens Soubor and selects
  its first item, AltGr and Alt+S do not trigger it. It has not been checked
  with a physical key and Orca in this ADR's session.
