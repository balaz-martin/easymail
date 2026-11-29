# Accessibility test plan

Normative source: specification §11, §18.3, §29. A serious defect in a primary
workflow blocks the release.

## Matrix

For every run, record: OS and version, screen reader and version, wxPython /
wxWidgets version, Braille display (model, driver), expected and actual behaviour.

| Workflow | Keyboard | NVDA | JAWS | Narrator | Orca | Braille |
|---|---|---|---|---|---|---|
| First start and account setup (password, OAuth) | pass (password; Fedora 43) | not run | not run | not run | pass (password; Fedora 43) | not run |
| Folder tree: navigation, expand/collapse, nested folders, `\Noselect` folders | pass (Fedora 43) | not run | not run | not run | pass (Fedora 43) | not run |
| Message list and reading (headers, security summary, body) | pass (Fedora 43) | not run | not run | not run | pass (Fedora 43) | not run |
| Attachments (Alt+1, save) | not run | not run | not run | not run | not run | not run |
| Compose, send, undo-send, drafts | not run | not run | not run | not run | not run | not run |
| Outbox: delivery unknown, check in Sent, resend | not run | not run | not run | not run | not run | not run |
| Search (Ctrl+Shift+F, quick filter, local folders) | not run | not run | not run | not run | not run | not run |
| Offline work and recovery after connection loss | not run | not run | not run | not run | not run | not run |
| Shortcut manager (capture, conflicts) and settings | not run | not run | not run | not run | not run | not run |
| Rules, import/export, contacts | not run | not run | not run | not run | not run | not run |

**Status:** first manual run with Orca on Linux (2026-11-29, see below); no
other manual screen-reader or Braille run has been recorded yet. The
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

### 2026-11-29: Fedora 43, Orca (project owner)

* Configuration: Fedora 43 (MATE, X11), kernel 7.3.6, Python 3.14.10,
  wxPython 4.2.4 / wxWidgets 3.2.8 (Fedora package), Orca 49.7, AT-SPI2 2.58.9;
  no Braille display; IMAP account (seznam.cz, SSL/TLS, password), about
  31 000 messages.
* Result: the project owner reports keyboard and Orca use as working ("vše
  funguje jak má"); testing continues. Only the workflows marked "pass" above
  were exercised.
* Defects found and fixed during the run: Orca silent on lists and trees
  (native GTK controls, ADR 0013); the process stayed alive without a window
  after closing while a large sync was running; Left / Right did not collapse
  or expand the folder tree; Tab order in the main window verified over AT-SPI
  (tree, search, message list, preview; no stop on column headers).
