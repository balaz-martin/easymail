# Accessibility test plan

Normative source: specification §11, §18.3, §29. A serious defect in a primary
workflow blocks the release.

## Matrix

For every run, record: OS and version, screen reader and version, wxPython /
wxWidgets version, Braille display (model, driver), expected and actual behaviour.

| Workflow | Keyboard | NVDA | JAWS | Narrator | Orca | Braille |
|---|---|---|---|---|---|---|
| First start and account setup (password, OAuth) | not run | not run | not run | not run | not run | not run |
| Folder tree: navigation, expand/collapse, nested folders, `\Noselect` folders | not run | not run | not run | not run | not run | not run |
| Message list and reading (headers, security summary, body) | not run | not run | not run | not run | not run | not run |
| Attachments (Alt+1, save) | not run | not run | not run | not run | not run | not run |
| Compose, send, undo-send, drafts | not run | not run | not run | not run | not run | not run |
| Outbox: delivery unknown, check in Sent, resend | not run | not run | not run | not run | not run | not run |
| Search (Ctrl+Shift+F, quick filter, local folders) | not run | not run | not run | not run | not run | not run |
| Offline work and recovery after connection loss | not run | not run | not run | not run | not run | not run |
| Shortcut manager (capture, conflicts) and settings | not run | not run | not run | not run | not run | not run |
| Rules, import/export, contacts | not run | not run | not run | not run | not run | not run |

**Status:** no manual screen-reader or Braille run has been done yet. The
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
