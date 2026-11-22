# 0009 — Licence: GNU GPL version 3 or later

* Status: accepted (project owner, 2026-11-22)
* Replaces: the earlier, inconsistent statements (Cargo `MIT`, About dialog
  "proprietární software")

## Decision

* EasyMail is licensed under the **GNU General Public License, version 3 or
  (at your option) any later version** (`GPL-3.0-or-later`). The full text is
  `LICENSE` (FSF text of 29 June 2007).
* Recorded in `Cargo.toml` (`workspace.package.license`), `pyproject.toml`,
  the About dialog and the installer (licence page before installing,
  `LICENSE.txt` in the program folder).
* Source code: <https://github.com/balaz-martin/easymail>.

## Why version 3

The application ships OpenSSL 3 (Apache License 2.0), which is compatible with
GPL version 3 but not with version 2. The other components (wxWidgets'
wxWindows Library Licence, PSF License, SQLCipher's BSD licence, MIT / Apache
Rust crates) are compatible with GPL 3.

## Consequences

* Whoever distributes the installer must also offer the corresponding source
  code (the GitHub repository at the released tag).
* Contributions are accepted under the same licence (CONTRIBUTING.md).
