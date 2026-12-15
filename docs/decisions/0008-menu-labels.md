# 0008 — Menu labels: "Nastavení…" and "Pravidla zpráv…"

* Status: accepted (project owner, 2026-11-22)
* Specification: §9 (menus), §14 (rules); the specification text names
  "Pravidla a filtry zpráv"

## Decision

* Tools menu: **"Nastavení..."** (was "Předvolby a nastavení...") and
  **"Pravidla zpráv..."** (was "Pravidla a filtry zpráv..."). The dialogs carry
  the same titles and accessible names; messages that point the user there
  say "v nabídce Nástroje, Pravidla zpráv".
* One word for one thing: "filtr" stays only for the view filter
  (Zobrazit, Filtr; Rychlý filtr seznamu), so rules are never called filters.
* Labels contain no slash ("Zobrazit nebo skrýt …", "přečtené nebo
  nepřečtené"): screen readers read "/" aloud as "lomeno".

Action ids (`tools.settings`, `tools.rules`) and keyboard shortcuts are
unchanged, so stored key bindings keep working.
