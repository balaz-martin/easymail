#!/usr/bin/env bash
# One-time setup of a build and test environment on Ubuntu 24.04 (also WSL2).
# Installs the system packages, Rust (rustup, user-local) and a Python 3.12
# virtual environment in .venv-linux with wxPython, maturin and pytest.
#
#   scripts/linux-setup.sh
set -euo pipefail
cd "$(dirname "$0")/.."

sudo apt-get update
# Build tools (SQLCipher and OpenSSL are compiled from source by the crates),
# Python, GTK 3 runtime for wxPython, a virtual X server for the UI tests,
# openssl + curl for the integration-test server, D-Bus for Secret Service.
sudo apt-get install -y --no-install-recommends \
    build-essential pkg-config perl curl ca-certificates git rsync openssl \
    python3 python3-dev python3-venv python3-pip \
    libgtk-3-0t64 libnotify4 libsdl2-2.0-0 libxtst6 libsm6 libjpeg-turbo8 libtiff6 \
    xvfb xauth dbus-x11 \
    procps

if ! command -v cargo >/dev/null && [[ ! -x "$HOME/.cargo/bin/cargo" ]]; then
    curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs | sh -s -- -y --profile minimal
fi
# shellcheck disable=SC1091
source "$HOME/.cargo/env"
rustup update stable

python3 -m venv .venv-linux
.venv-linux/bin/python -m pip install --upgrade pip
.venv-linux/bin/python -m pip install "maturin>=1.5,<2.0" pytest
# wxPython has no Linux wheels on PyPI; the project publishes them per distribution.
WX_EXTRAS="https://extras.wxpython.org/wxPython4/extras/linux/gtk3/ubuntu-24.04/"
if ! .venv-linux/bin/python -m pip install --only-binary wxPython -f "$WX_EXTRAS" "wxPython>=4.2.1"; then
    echo "No prebuilt wxPython wheel found; building from source (takes a long time)." >&2
    sudo apt-get install -y libgtk-3-dev libwebkit2gtk-4.1-dev libnotify-dev libsdl2-dev freeglut3-dev
    .venv-linux/bin/python -m pip install "wxPython>=4.2.1"
fi
.venv-linux/bin/python -c "import wx; print('wxPython', wx.version())"
echo "Setup done. Run scripts/linux-test.sh"
