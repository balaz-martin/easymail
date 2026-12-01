# 0016 — Linux: DEB packages and a package repository (planned)

* Status: proposed (project owner, 2026-12-01: the first release is for
  Windows only; DEB packages and possibly a package repository are planned
  for Linux)
* Specification: §1 (Ubuntu 24.04 LTS is the reference distribution), §19, §24
* Related: ADR 0014 (Fedora RPM), ADR 0007 (signing)

## Context

`1.0.0-beta.1` is released for Windows only. On Linux EasyMail runs on
Fedora 43 from the source tree and as an unsigned RPM built locally
(ADR 0014). Ubuntu, the reference distribution of the specification, has no
package and no run on real hardware yet.

## Plan

1. **Ubuntu run first:** build and run on real Ubuntu 24.04 LTS and 26.04 LTS
   with Orca, record it with `docs/linux-test-protocol.md`. A DEB is built only
   for a combination that passed.
2. **Native DEB** (`packaging/debian/`, built by a `scripts/build-deb.sh`
   modelled on `scripts/build-rpm.sh`): system Python 3 and
   `python3-wxgtk4.0` (≥ 4.2.1) of the distribution, the Rust core compiled
   offline from vendored crates; same desktop file, AppStream metadata and
   icon as the RPM. Version mapping like the RPM: PEP 440 pre-release `b1`
   becomes `~b1` (`1.0.0~b1` sorts before `1.0.0`). One package per Ubuntu
   release, because Python and wxPython differ between them.
3. **Package repository** (optional, after the DEB works): an APT repository
   (and, for Fedora, COPR or a DNF repository) so that updates arrive through
   the system package manager. Packages and repository metadata are signed
   with a project OpenPGP key whose fingerprint is published in the README and
   the release notes; installation documented with a `signed-by` keyring, never
   `apt-key` or `trusted=yes`. Hosting options to decide: GitHub Pages / release
   assets, Launchpad PPA (builds from source on Launchpad), Cloudsmith or
   packagecloud (free tiers for open source).

## Open decisions for the project owner

* Hosting of the repository (PPA, GitHub Pages, third-party service).
* Key management of the repository signing key (who holds it, where it is
  backed up, rotation).
* Whether Flatpak (Flathub) is also wanted; it would bundle wxPython and
  needs separate accessibility verification with Orca.

## Consequences

* Until a signed package exists, Linux packages are labelled unsigned preview
  builds and are not attached to releases.
* The release checklist item "Installer and uninstaller exist" stays open for
  Ubuntu until the DEB passes install / start / uninstall and the Orca run.
