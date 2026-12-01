#!/usr/bin/env bash
# Build the EasyMail RPM for Fedora (ADR 0014).
#
#   scripts/build-rpm.sh            build target/rpm/RPMS/x86_64/easymail-*.rpm
#   scripts/build-rpm.sh --deps     only list the packages needed for the build
#   scripts/build-rpm.sh --worktree test build from the working tree (tracked and
#                                   new files, not ignored ones); release gets ".dirty"
#
# Steps:
#   1. checks the build tools (prints the dnf command when something is missing),
#   2. source tarball from the current git commit (git archive) plus the
#      vendored crates (cargo vendor), so rpmbuild needs no network,
#   3. rpmbuild -ba with packaging/linux/easymail.spec under target/rpm,
#   4. rpmlint on the result.
#
# By default only committed files go into the package; uncommitted changes are reported.
# The result is an unsigned preview build ("nepodepsaný předběžný build"):
# install it for testing, do not distribute it (specification §19, §24).
set -euo pipefail
cd "$(dirname "$0")/.."

DEPS=(rpm-build rpmlint rust cargo maturin python3-devel python3-pip gcc gcc-c++ make
      perl-interpreter perl-FindBin perl-IPC-Cmd perl-File-Compare perl-File-Copy perl-Time-Piece
      dbus-devel desktop-file-utils libappstream-glib git python3-wxpython4)

missing=()
for p in "${DEPS[@]}"; do
    rpm -q "$p" >/dev/null 2>&1 || missing+=("$p")
done
MODE="${1:-}"
case "$MODE" in ""|--deps|--worktree) ;; *) echo "Unknown option: $MODE" >&2; exit 2 ;; esac
if [[ "$MODE" == "--deps" ]]; then
    echo "Build packages: ${DEPS[*]}"
    [[ ${#missing[@]} -eq 0 ]] && echo "All installed." || echo "Missing: sudo dnf install ${missing[*]}"
    exit 0
fi
if [[ ${#missing[@]} -gt 0 ]]; then
    echo "Missing build packages. Install them with:" >&2
    echo "  sudo dnf install ${missing[*]}" >&2
    exit 1
fi

VERSION="$(sed -n 's/^version *= *"\([^"]*\)".*/\1/p' pyproject.toml | head -1)"
[[ -n "$VERSION" ]] || { echo "No version in pyproject.toml" >&2; exit 1; }
# RPM version: a PEP 440 pre-release (1.0.0b1, 1.0.0rc2) gets "~" so that it
# sorts before the final release (1.0.0~b1 < 1.0.0).
RPM_VERSION="$(printf '%s' "$VERSION" | sed -E 's/^([0-9.]+)(a|b|rc)([0-9]+)$/\1~\2\3/')"
COMMIT="$(git rev-parse --short=10 HEAD)"
STAMP="$(git log -1 --format=%cd --date=format:%Y%m%d%H%M HEAD)"
RELEASE="${STAMP}.git${COMMIT}"
if [[ "$MODE" == "--worktree" ]]; then
    RELEASE="$(date +%Y%m%d%H%M).git${COMMIT}.dirty"
elif [[ -n "$(git status --porcelain)" ]]; then
    echo "NOTE: uncommitted changes are NOT in the package (built from commit $COMMIT)."
fi

TOP="$PWD/target/rpm"
WORK="$TOP/work"
NAME="easymail-$VERSION"
rm -rf "$WORK" "$TOP/SOURCES"
mkdir -p "$WORK" "$TOP/SOURCES" "$TOP/SPECS"

echo "== source tarball ($NAME, commit $COMMIT)"
if [[ "$MODE" == "--worktree" ]]; then
    mkdir -p "$WORK/$NAME"
    git ls-files -z --cached --others --exclude-standard | while IFS= read -r -d '' f; do
        if [[ -e "$f" ]]; then printf '%s\0' "$f"; fi   # deleted but still tracked: skipped
    done | tar --null -T - -cf - | tar -x -C "$WORK/$NAME"
else
    git archive --format=tar --prefix="$NAME/" HEAD | tar -x -C "$WORK"
fi
echo "== cargo vendor (crates for an offline build)"
(cd "$WORK/$NAME" && cargo vendor --locked --versioned-dirs vendor >/dev/null)
tar -C "$WORK" -czf "$TOP/SOURCES/$NAME.tar.gz" "$NAME"
cp packaging/linux/easymail.spec "$TOP/SPECS/"

echo "== rpmbuild (release build of the Rust core: several minutes)"
rpmbuild -ba "$TOP/SPECS/easymail.spec" \
    --define "_topdir $TOP" \
    --define "easymail_version $RPM_VERSION" \
    --define "easymail_upstream $VERSION" \
    --define "easymail_release $RELEASE"

RPM="$(ls -t "$TOP"/RPMS/x86_64/easymail-"$RPM_VERSION"-0."$RELEASE".*.rpm | head -1)"
echo "== rpmlint"
rpmlint "$RPM" || echo "(rpmlint reported the findings above; review them)"

echo
echo "Built: $RPM"
echo "Unsigned preview build (nepodepsaný předběžný build): for testing, not for distribution."
echo "Install:   sudo dnf install $RPM"
echo "Uninstall: easymail --remove-local-data   (optional: secrets and local data)"
echo "           sudo dnf remove easymail"
