#!/usr/bin/env bash
# Build and run the whole test suite on Linux (Ubuntu 24.04, also WSL2):
# Rust unit and integration tests, the Python extension, the wxPython UI tests
# under a virtual X server, and the integration tests against GreenMail.
# Run scripts/linux-setup.sh once first.
#
#   scripts/linux-test.sh            # everything
#   scripts/linux-test.sh --no-it    # without the GreenMail integration tests
#
# From Windows (WSL), on a copy in the Linux file system (fast, and keeps the
# Windows build outputs apart):
#   wsl -d Ubuntu-24.04 -- bash -lc "rsync -a --delete --exclude target --exclude .venv \
#       --exclude '*.pyd' --exclude __pycache__ /mnt/d/dev/easymail/ ~/easymail/ \
#       && ~/easymail/scripts/linux-test.sh"
set -euo pipefail
cd "$(dirname "$0")/.."
# shellcheck disable=SC1091
source "$HOME/.cargo/env"
export PYO3_PYTHON="$PWD/.venv-linux/bin/python"
export VIRTUAL_ENV="$PWD/.venv-linux"
export PATH="$VIRTUAL_ENV/bin:$PATH"

step() { printf '\n==== %s\n' "$*"; }

step "toolchain"
rustc --version; python --version; python -c "import wx; print('wxPython', wx.version())"

step "cargo test --workspace"
cargo test --workspace

step "maturin develop"
maturin develop

step "pytest (Xvfb)"
xvfb-run -a -s "-screen 0 1280x1024x24" python -m pytest -q

if [[ "${1:-}" != "--no-it" ]]; then
    step "GreenMail integration tests"
    scripts/integration-server.sh
    trap 'scripts/integration-server.sh --stop' EXIT
    EASYMAIL_TEST_CA_PEM="$PWD/target/it-tools/tls/ca.pem" \
    EASYMAIL_IT_SERVER_P12="$PWD/target/it-tools/tls/server.p12" \
        cargo test -p easymail-core --features integration-tests --test greenmail
fi
step "all tests passed"
