#!/usr/bin/env bash
# Build and run the whole test suite on Linux (Fedora 43, Ubuntu 26.04 / 24.04,
# also WSL2): the same steps as scripts/check.ps1 on Windows.
# Run scripts/linux-setup.sh once first. Guide: docs/linux.md
#
#   scripts/linux-test.sh             # everything
#   scripts/linux-test.sh --no-it     # without the GreenMail integration tests
#   scripts/linux-test.sh --no-lint   # without rustfmt / clippy / ruff
#
# Steps: rustfmt, clippy -D warnings, cargo test, the real Secret Service
# (only when the desktop session provides one), maturin develop --release,
# ruff, pytest (under Xvfb when available, so no windows appear), GreenMail.
# A summary at the end lists every step with OK / FAILED / SKIPPED; the exit
# code is 1 when any step failed.
#
# From Windows (WSL), on a copy in the Linux file system:
#   wsl -d Ubuntu-24.04 -- bash -lc "rsync -a --delete --exclude target --exclude .venv \
#       --exclude .venv-linux --exclude '*.pyd' --exclude __pycache__ /mnt/d/dev/easymail/ ~/easymail/ \
#       && ~/easymail/scripts/linux-setup.sh && ~/easymail/scripts/linux-test.sh"
set -uo pipefail
cd "$(dirname "$0")/.."

IT=1
LINT=1
for arg in "$@"; do
    case "$arg" in
        --no-it) IT=0 ;;
        --no-lint) LINT=0 ;;
        -h|--help) sed -n '2,20p' "$0"; exit 0 ;;
        *) echo "Unknown option: $arg (see --help)" >&2; exit 2 ;;
    esac
done

# shellcheck disable=SC1091
[[ -f "$HOME/.cargo/env" ]] && source "$HOME/.cargo/env"
VENV="$PWD/.venv-linux"
[[ -x "$VENV/bin/python" ]] || { echo "ERROR: .venv-linux is missing; run scripts/linux-setup.sh first." >&2; exit 1; }
export PYO3_PYTHON="$VENV/bin/python"
export VIRTUAL_ENV="$VENV"
export PATH="$VENV/bin:$PATH"

LOG_DIR="$PWD/target/linux-test"
mkdir -p "$LOG_DIR"
SUMMARY=()
FAILED=0

# run NAME COMMAND... : runs a step, tees its output to target/linux-test/NAME.log
run() {
    local name="$1"; shift
    local log="$LOG_DIR/${name// /_}.log"
    printf '\n==== %s\n' "$name"
    local start=$SECONDS
    "$@" 2>&1 | tee "$log"
    local code=${PIPESTATUS[0]}
    local took=$((SECONDS - start))
    if [[ $code -eq 0 ]]; then
        SUMMARY+=("OK      $name (${took} s)")
    else
        SUMMARY+=("FAILED  $name (${took} s, exit $code, log: ${log#"$PWD/"})")
        FAILED=1
    fi
}
skip() { SUMMARY+=("SKIPPED $1: $2"); printf '\n==== %s: skipped (%s)\n' "$1" "$2"; }

printf '==== toolchain\n'
grep -h '^PRETTY_NAME=' /etc/os-release 2>/dev/null || true
rustc --version; cargo --version; python --version
python -c "import wx; print('wxPython', wx.version())" || { echo "ERROR: wxPython missing" >&2; exit 1; }

if [[ "$LINT" == 1 ]]; then
    if cargo fmt --version >/dev/null 2>&1; then run "cargo fmt" cargo fmt --all -- --check
    else skip "cargo fmt" "rustfmt not installed (rustup component add rustfmt)"; fi
    if cargo clippy --version >/dev/null 2>&1; then
        run "cargo clippy" cargo clippy --workspace --all-targets \
            --features easymail-core/integration-tests,easymail-python/integration-tests -- -D warnings
    else skip "cargo clippy" "clippy not installed (rustup component add clippy)"; fi
fi

run "cargo test" cargo test --workspace

# Real Secret Service: only inside a desktop session that offers one. Uses its
# own random service name and removes its entry (tests/os_secret_store.rs).
if [[ -n "${DBUS_SESSION_BUS_ADDRESS:-}" ]] && gdbus call --session --dest org.freedesktop.DBus \
        --object-path /org/freedesktop/DBus --method org.freedesktop.DBus.ListActivatableNames 2>/dev/null \
        | grep -q "'org.freedesktop.secrets'"; then
    run "Secret Service" cargo test -p easymail-crypto --test os_secret_store -- --ignored
else
    skip "Secret Service" "no Secret Service in this session (run from a terminal in the desktop)"
fi

run "maturin develop" maturin develop --release

if [[ "$LINT" == 1 ]]; then
    if [[ -x "$VENV/bin/ruff" ]]; then run "ruff" "$VENV/bin/ruff" check python tests
    else skip "ruff" "not installed in .venv-linux"; fi
fi

if command -v xvfb-run >/dev/null; then
    run "pytest" xvfb-run -a -s "-screen 0 1280x1024x24" python -m pytest -q
elif [[ -n "${DISPLAY:-}${WAYLAND_DISPLAY:-}" ]]; then
    echo "NOTE: xvfb-run not found; the UI tests open windows on this display. Do not type meanwhile."
    run "pytest" python -m pytest -q
else
    skip "pytest" "neither xvfb-run nor a display"
fi

# Keyboard focus needs the real desktop (window manager): Tab order of the main window.
if [[ -n "${DISPLAY:-}${WAYLAND_DISPLAY:-}" ]]; then
    run "Tab order (desktop)" env EASYMAIL_FOCUS_TESTS=1 python -m pytest -q tests/python/test_tab_order.py
else
    skip "Tab order (desktop)" "no desktop session"
fi

if [[ "$IT" == 1 ]]; then
    it() {
        scripts/integration-server.sh || return 1
        local code=0
        EASYMAIL_TEST_CA_PEM="$PWD/target/it-tools/tls/ca.pem" \
        EASYMAIL_IT_SERVER_P12="$PWD/target/it-tools/tls/server.p12" \
            cargo test -p easymail-core --features integration-tests --test greenmail || code=$?
        if [[ $code -eq 0 ]]; then
            # Pending offline flag changes reach the server (persistence layer).
            EASYMAIL_TEST_CA_PEM="$PWD/target/it-tools/tls/ca.pem" \
            EASYMAIL_IT_SERVER_P12="$PWD/target/it-tools/tls/server.p12" \
                cargo test -p easymail-python --features integration-tests pending_flags_integration || code=$?
        fi
        scripts/integration-server.sh --stop
        return $code
    }
    run "GreenMail integration" it
else
    skip "GreenMail integration" "--no-it"
fi

printf '\n==== summary (logs: target/linux-test/)\n'
printf '  %s\n' "${SUMMARY[@]}"
if [[ $FAILED -ne 0 ]]; then
    echo "SOME STEPS FAILED."
    exit 1
fi
echo "All steps passed."
