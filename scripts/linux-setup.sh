#!/usr/bin/env bash
# One-time setup of a build, run and test environment on Linux.
# Supported: Fedora 43, Ubuntu 26.04 LTS, Ubuntu 24.04 LTS (also WSL2), x86-64.
# Guide: docs/linux.md
#
#   scripts/linux-setup.sh               # system packages, Rust, .venv-linux, release build
#   scripts/linux-setup.sh --wx-source   # build the locked wxPython from source instead of
#                                        # the distribution package (30-60 minutes)
#   scripts/linux-setup.sh --no-build    # everything except building the Rust extension
#
# What it does (nothing outside the project directory except system packages
# and ~/.cargo, ~/.rustup):
#   1. installs build tools and runtime packages with dnf / apt (asks for sudo),
#   2. installs Rust with rustup (user-local) when cargo is missing or too old,
#   3. creates the virtual environment .venv-linux; by default it sees the
#      distribution's wxPython (--system-site-packages), because PyPI has no
#      Linux wheels of wxPython,
#   4. installs maturin, pytest and ruff with the versions and hashes from
#      requirements-dev.lock,
#   5. builds the Rust core into python/easymail (maturin develop --release),
#   6. checks the environment (scripts/linux-run.sh --check).
set -euo pipefail
cd "$(dirname "$0")/.."

WX_SOURCE=0
BUILD=1
for arg in "$@"; do
    case "$arg" in
        --wx-source) WX_SOURCE=1 ;;
        --no-build) BUILD=0 ;;
        -h|--help) sed -n '2,22p' "$0"; exit 0 ;;
        *) echo "Unknown option: $arg (see --help)" >&2; exit 2 ;;
    esac
done

VENV=.venv-linux
MIN_RUST=1.85
step() { printf '\n==== %s\n' "$*"; }
die() { printf 'ERROR: %s\n' "$*" >&2; exit 1; }

[[ "$(uname -m)" == "x86_64" ]] || echo "WARNING: only x86-64 is supported; continuing on $(uname -m)." >&2
[[ -r /etc/os-release ]] || die "/etc/os-release is missing; unknown distribution."
# shellcheck disable=SC1091
. /etc/os-release
DISTRO="${ID:-unknown}"
case "$DISTRO" in
    fedora) FAMILY=fedora ;;
    ubuntu|debian) FAMILY=debian ;;
    *)
        case " ${ID_LIKE:-} " in
            *" fedora "*|*" rhel "*) FAMILY=fedora ;;
            *" ubuntu "*|*" debian "*) FAMILY=debian ;;
            *) die "Unsupported distribution '$DISTRO'. Supported: Fedora, Ubuntu (see docs/linux.md)." ;;
        esac
        echo "WARNING: '$PRETTY_NAME' is not a tested distribution; using the $FAMILY package names." >&2
        ;;
esac
step "distribution: ${PRETTY_NAME:-$DISTRO} ($FAMILY)"

# ---------------------------------------------------------------- 1. packages
# Build: C/C++ compiler, make, perl (OpenSSL and SQLCipher are compiled from
# source by the crates), pkg-config + D-Bus headers (Secret Service client).
# Runtime: Python 3, wxPython (GTK 3), optional WebView for the experimental
# HTML view, xdg-utils (browser for OAuth and links), canberra-gtk-play (sounds).
# Tests: Xvfb, openssl + curl (GreenMail test server), secret-tool (diagnostics).
if [[ "$FAMILY" == fedora ]]; then
    PKGS=(gcc gcc-c++ make perl pkgconf-pkg-config dbus-devel openssl curl git ca-certificates
          python3 python3-devel python3-pip xdg-utils xorg-x11-server-Xvfb procps-ng)
    OPTIONAL=(libcanberra-gtk3 libsecret xorg-x11-xauth)
    WX_PKGS=(python3-wxpython4)
    WX_OPTIONAL=(python3-wxpython4-webview)
    WX_BUILD=(gtk3-devel webkit2gtk4.1-devel libnotify-devel SDL2-devel freeglut-devel
              libjpeg-turbo-devel libpng-devel libtiff-devel)
    pkg_install() { sudo dnf install -y "$@"; }
    install_optional() { sudo dnf install -y --skip-unavailable "$@" || true; }
    step "dnf install"
else
    PKGS=(build-essential pkg-config perl libdbus-1-dev openssl curl git ca-certificates
          python3 python3-dev python3-venv python3-pip xdg-utils xvfb xauth procps)
    OPTIONAL=(gnome-session-canberra libsecret-tools)
    WX_PKGS=(python3-wxgtk4.0)
    WX_OPTIONAL=(python3-wxgtk-webview4.0)
    WX_BUILD=(libgtk-3-dev libwebkit2gtk-4.1-dev libnotify-dev libsdl2-dev freeglut3-dev
              libjpeg-dev libpng-dev libtiff-dev)
    pkg_install() { sudo apt-get install -y --no-install-recommends "$@"; }
    install_optional() {
        local p
        for p in "$@"; do pkg_install "$p" || echo "NOTE: optional package $p not installed." >&2; done
    }
    step "apt-get install"
    sudo apt-get update
fi
pkg_install "${PKGS[@]}"
install_optional "${OPTIONAL[@]}"
if [[ "$WX_SOURCE" == 1 ]]; then
    pkg_install "${WX_BUILD[@]}"
else
    pkg_install "${WX_PKGS[@]}"
    install_optional "${WX_OPTIONAL[@]}"
fi

# ---------------------------------------------------------------- 2. Rust
step "Rust (>= $MIN_RUST)"
if [[ -f "$HOME/.cargo/env" ]]; then
    # shellcheck disable=SC1091
    source "$HOME/.cargo/env"
fi
rust_ok() {
    command -v rustc >/dev/null || return 1
    local have; have="$(rustc --version | awk '{print $2}')"
    [[ "$(printf '%s\n%s\n' "$MIN_RUST" "$have" | sort -V | head -1)" == "$MIN_RUST" ]]
}
if command -v rustup >/dev/null; then
    rustup update stable
elif ! rust_ok; then
    curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs | sh -s -- -y --profile minimal
    # shellcheck disable=SC1091
    source "$HOME/.cargo/env"
fi
rust_ok || die "Rust $MIN_RUST or newer is needed (found: $(rustc --version 2>/dev/null || echo none))."
if command -v rustup >/dev/null; then rustup component add rustfmt clippy >/dev/null || true; fi
rustc --version

# ---------------------------------------------------------------- 3. Python environment
step "Python environment $VENV"
python3 --version
if [[ "$WX_SOURCE" == 1 ]]; then
    python3 -m venv "$VENV"
else
    python3 -m venv --system-site-packages "$VENV"
fi
PY="$PWD/$VENV/bin/python"
"$PY" -m pip install --quiet --upgrade pip

# ---------------------------------------------------------------- 4. pinned tools
# Take the hashed entries of the tools (and their dependencies) from the lock
# file, so Linux uses exactly the versions tested on Windows.
step "maturin, pytest, ruff from requirements-dev.lock"
WANT="maturin pytest ruff pluggy iniconfig packaging pygments"
[[ "$WX_SOURCE" == 1 ]] && WANT="$WANT wxpython numpy"
LOCK_SUBSET="$(mktemp)"
trap 'rm -f "$LOCK_SUBSET"' EXIT
awk -v want="$WANT" '
    BEGIN { n = split(want, a, " "); for (i = 1; i <= n; i++) w[a[i]] = 1 }
    /^[A-Za-z0-9]/ { split($1, p, "=="); keep = (tolower(p[1]) in w) }
    keep && !/^[[:space:]]*#/ { print }
' requirements-dev.lock > "$LOCK_SUBSET"
"$PY" -m pip install --require-hashes -r "$LOCK_SUBSET"

"$PY" - <<'EOF' || die "wxPython cannot be imported; see docs/linux.md, section Troubleshooting."
import wx
print("wxPython", wx.version())
major, minor = (int(x) for x in wx.__version__.split(".")[:2])
if (major, minor) < (4, 2):
    raise SystemExit("wxPython 4.2.1 or newer is needed")
try:
    import wx.html2  # noqa: F401
    print("wx.html2 (WebView): available")
except Exception as exc:  # optional
    print("wx.html2 (WebView): not available -", exc)
EOF

# ---------------------------------------------------------------- 5. build
if [[ "$BUILD" == 1 ]]; then
    step "maturin develop --release (first build: several minutes)"
    export PYO3_PYTHON="$PY" VIRTUAL_ENV="$PWD/$VENV"
    export PATH="$VIRTUAL_ENV/bin:$PATH"
    maturin develop --release
fi

# ---------------------------------------------------------------- 6. check
step "environment check"
scripts/linux-run.sh --check || true

cat <<EOF

Setup done.
  Start (separate test data):  scripts/linux-run.sh --data ~/.easymail-test
  Start (normal data):         scripts/linux-run.sh
  All tests:                   scripts/linux-test.sh
EOF
