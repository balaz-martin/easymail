# Accessibility test plan

Normative source: specification §11, §18.3, §29. A serious defect in a primary
workflow blocks the release.

## Matrix

For every run, record: OS and version, screen reader and version, wxPython /
wxWidgets version, Braille display (model, driver), expected and actual behaviour.

| Workflow | Keyboard | NVDA | JAWS | Narrator | Orca | Braille |
|---|---|---|---|---|---|---|
| First start and account setup (password, OAuth) | pass (password; Fedora 43; Windows 11) | pass (Windows 11) | pass (Windows 11) | not run | pass (password; Fedora 43) | not run |
| Folder tree: navigation, expand/collapse, nested folders, `\Noselect` folders | pass (Fedora 43, Windows 11) | pass (Windows 11) | pass (Windows 11) | not run | pass (Fedora 43) | not run |
| Message list and reading (headers, security summary, body) | pass (Fedora 43, Windows 11) | pass (Windows 11) | pass (Windows 11) | not run | pass (Fedora 43) | not run |
| Attachments (Alt+1, save) | pass (Fedora 43, Windows 11) | pass (Windows 11) | pass (Windows 11) | not run | pass (Fedora 43) | not run |
| Compose, send, undo-send, drafts | pass (Fedora 43, Windows 11) | pass (Windows 11) | pass (Windows 11) | not run | pass (Fedora 43) | not run |
| Outbox: delivery unknown, check in Sent, resend | pass (Fedora 43, Windows 11) | pass (Windows 11) | pass (Windows 11) | not run | pass (Fedora 43) | not run |
| Search (Ctrl+Shift+F, quick filter, local folders) | pass (Fedora 43, Windows 11) | pass (Windows 11) | pass (Windows 11) | not run | pass (Fedora 43) | not run |
| Offline work and recovery after connection loss | pass (Fedora 43, Windows 11) | pass (Windows 11) | pass (Windows 11) | not run | pass (Fedora 43) | not run |
| Shortcut manager (capture, conflicts) and settings | pass (Fedora 43, Windows 11) | pass (Windows 11) | pass (Windows 11) | not run | pass (Fedora 43) | not run |
| Rules, import/export, contacts | pass (Fedora 43, Windows 11) | pass (Windows 11) | pass (Windows 11) | not run | pass (Fedora 43) | not run |

**Status:** keyboard, NVDA and JAWS on Windows 11 and keyboard and Orca on
Linux: every workflow passed (see below). Not verified: Narrator and a Braille
display. The
automated tests check names, labels, focus targets, texts of states and
keyboard routing only.

## Checks per workflow

* Every control announces name, role, value and state; labels are associated.
* Tab order is logical, no focus traps; Escape closes dialogs predictably.
* Background events never move focus; critical states (delivery unknown, data
  removed) are announced, routine progress can be turned off.
* States are spelled out in text (e.g. "Nová, s hvězdičkou, čeká na připojení"),
  never by colour or symbol alone.
* Compact Braille mode shortens texts but never changes the meaning of states.
* Single-letter shortcuts do nothing until the safe mode is switched off and the
  letter is enabled.
* Ctrl+1 / Ctrl+2 / Ctrl+3 move focus to tree / list / preview.

## Recording results

Add a section per run below with date, tester, configuration and findings
(with workflow, steps, expected, actual, severity).

### Before 2026-12-01: Windows 11, NVDA and JAWS (project owner)

* Configuration: Windows 11 x64 (the development platform); NVDA and JAWS
  (versions not recorded); no Braille display.
* Result: the project owner tested accessibility with NVDA and with JAWS
  throughout development and reports it as passed (recorded 2026-12-02 on the
  owner's statement). Not run: Narrator (the owner expects it to work, not
  verified), Braille display.

### 2026-11-29: Fedora 43, Orca (project owner)

* Configuration: Fedora 43 (MATE, X11), kernel 7.3.6, Python 3.14.10,
  wxPython 4.2.4 / wxWidgets 3.2.8 (Fedora package), Orca 49.7, AT-SPI2 2.58.9;
  no Braille display; IMAP account (seznam.cz, SSL/TLS, password), about
  31 000 messages.
* Result: the project owner went through the whole Linux test protocol
  ([run record](test-runs/2026-11-fedora43.md)) and reports every check as
  passed ("orca na linuxu bez problémů přístupnost, všechny kontroly jsou
  ok"). Not run: Braille display (none connected), Wayland (X11 only).
* Observation, later fixed: Tab also stopped on the column headers of a
  table (GtkTreeView). First accepted, then fixed on the owner's request (see
  below).
* Defects found and fixed during the run: Orca silent on lists and trees
  (native GTK controls, ADR 0013); the process stayed alive without a window
  after closing while a large sync was running; Left / Right did not collapse
  or expand the folder tree; Tab order in the main window verified over AT-SPI
  (tree, search, message list, preview); Tab stopped on the column headers of
  the message list (fixed, ADR 0013 item 4, confirmed by the owner with Orca);
  quitting did not wait for a composer kept open (fixed, ADR 0015).
* Linux conventions on the owner's request (ADR 0015), confirmed with Orca:
  Ctrl+Q quits, Ctrl+Shift+M toggles read, the left Alt alone opens the menu
  bar, Settings at the end of the Edit menu.

### 2026-11-29 (evening): Fedora 43, AT-SPI audit with Orca running

* Same configuration; commit `fb96c6a`. An automated walk over AT-SPI (what
  Orca reads) of the main window and 19 windows and dialogs, real Tab /
  Shift+Tab key presses in 13 of them; real core, throwaway data, local
  GreenMail. Details: [run record](test-runs/2026-11-fedora43.md).
* Result: every control named (or labelled by its label), logical Tab order
  without traps, initial focus as designed, table headers and cells, menu
  items with shortcuts and check states exposed. Dialogs carry the role
  "frame" (window type dialog, modal); the owner confirmed by ear that Orca
  presents them, and the combo boxes, correctly.
* Owner's verdict: accessibility with Orca on Linux meets the requirements.
* Minor, not blocking: menu items have no mnemonics (menus and submenus do);
  empty column headers (status column, Columns dialog, manual chapters);
  the Settings tabs have no group name.
