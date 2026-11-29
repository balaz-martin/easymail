# 0014 — Linux package: native RPM for Fedora first

* Status: accepted (project owner, 2026-11-29: Fedora first, native RPM,
  distributed as an `.rpm` file)
* Specification: §19 ("Linux: package for the reference distribution and
  documentation of runtime dependencies"), §24

## Context

EasyMail runs on Fedora 43 and was checked there with Orca (2026-11-29,
`docs/test-runs/2026-11-fedora43.md`), with the Python and wxPython of the
distribution. The specification names Ubuntu 24.04 as the reference
distribution; the project owner chose Fedora as the first package because
that is where EasyMail is tested now. A DEB for Ubuntu stays open.

## Decision

* **Native RPM** (`packaging/linux/easymail.spec`) on the system Python 3 and
  `python3-wxpython4` (≥ 4.2.1), the combination verified with Orca. Only the
  Rust core is compiled (maturin, release build) into the package; SQLCipher
  and OpenSSL are compiled from source by the crates as in every other build.
* **Offline build:** `scripts/build-rpm.sh` packs the git commit and the
  vendored crates (`cargo vendor`) into the source tarball; rpmbuild uses
  them only (`net.offline`). The same tarball can later be built in mock or
  COPR.
* **Version:** from `pyproject.toml`; release
  `0.<commit time YYYYMMDDHHMM>.git<commit>` so a later build upgrades an earlier
  one with `dnf`. `--worktree` builds a test package from the working tree
  (release suffix `.dirty`).
* **Files:** Python package and Rust extension in the system `site-packages`
  (`/usr/lib64/python3.x`), `/usr/bin/easymail`, desktop entry, AppStream
  metadata and a scalable icon under the id `io.github.balaz_martin.EasyMail`.
* **Dependencies:** requires wxPython (generated from the wheel metadata,
  `python3.14dist(wxpython) >= 4.2.1`), `python(abi)` and xdg-utils; recommends a Secret
  Service provider (GNOME Keyring or KWallet) and libcanberra-gtk3; suggests
  the WebView package for the experimental HTML view.
* **Local data on removal:** an RPM cannot reach the users' home folders or
  their Secret Service. `easymail --remove-local-data` (the same command the
  Windows uninstaller runs) removes the secrets and the data of the current
  user; it is documented before `dnf remove`. Data is kept otherwise.
* **Not signed yet:** the package is an unsigned preview build
  ("nepodepsaný předběžný build") for testing, not for distribution, until it
  is signed with a GPG key (§19). No repository and no automatic updates.

## Consequences

* A new Fedora release with a new Python version needs a rebuilt package (the
  extension is built for one Python ABI; rpm records `python(abi)`).
* OpenSSL (TLS) and SQLCipher's OpenSSL are compiled into the extension
  (vendored crates), as on Windows. They do not follow the Fedora crypto
  policies (`rpmlint: crypto-policy-non-compliance-openssl`) and do not get
  OpenSSL security updates through `dnf`: an OpenSSL advisory needs a new
  EasyMail build. Linking the system OpenSSL in the RPM is a follow-up.
* Open: GPG signing, a COPR repository, a DEB for Ubuntu 24.04 / 26.04,
  the system OpenSSL.
