#!/usr/bin/env bash
# Start EasyMail on Linux from the development environment made by
# scripts/linux-setup.sh, after checking that everything it needs is there.
# Guide: docs/linux.md
#
#   scripts/linux-run.sh                       # normal data directory ~/.easymail
#   scripts/linux-run.sh --data ~/.easymail-test   # separate data directory (testing)
#   scripts/linux-run.sh --check               # only check the environment, do not start
#   scripts/linux-run.sh --debug               # also print the log to the terminal on exit
#
# The database key and passwords always go to the Secret Service of the
# desktop session (GNOME Keyring, KWallet); a separate data directory gets its
# own database but uses the same keyring entries (service "EasyMail").
set -uo pipefail
cd "$(dirname "$0")/.."

VENV=.venv-linux
CHECK_ONLY=0
DEBUG=0
DATA_DIR="${EASYMAIL_DATA_DIR:-}"
while [[ $# -gt 0 ]]; do
    case "$1" in
        --check) CHECK_ONLY=1 ;;
        --debug) DEBUG=1 ;;
        --data) shift; DATA_DIR="${1:?--data needs a directory}" ;;
        --data=*) DATA_DIR="${1#--data=}" ;;
        -h|--help) sed -n '2,15p' "$0"; exit 0 ;;
        *) echo "Unknown option: $1 (see --help)" >&2; exit 2 ;;
    esac
    shift
done

PY="$PWD/$VENV/bin/python"
problems=0
ok() { printf '  [ OK ] %s\n' "$*"; }
warn() { printf '  [WARN] %s\n' "$*"; }
bad() { printf '  [FAIL] %s\n' "$*"; problems=$((problems + 1)); }

echo "EasyMail environment check"

# --- Python environment, wxPython, the Rust core
if [[ -x "$PY" ]]; then
    ok "$("$PY" --version 2>&1) in $VENV"
    if wxv="$("$PY" -c 'import wx; print(wx.version())' 2>&1)"; then ok "wxPython $wxv"; else bad "wxPython cannot be imported: ${wxv##*$'\n'}"; fi
    if "$PY" -c 'import wx.html2' >/dev/null 2>&1; then ok "WebView (wx.html2) available"; else warn "WebView (wx.html2) missing: the experimental HTML view is off (plain text works)"; fi
    if core="$(PYTHONPATH="$PWD/python" "$PY" -c 'import easymail.easymail_python as m; print(m.__file__)' 2>&1)"; then
        ok "Rust core: ${core#"$PWD/"}"
    else
        bad "Rust core is not built: run scripts/linux-setup.sh (or: maturin develop --release)"
    fi
else
    bad "$VENV is missing: run scripts/linux-setup.sh first"
fi

# --- Desktop session
if [[ -n "${WAYLAND_DISPLAY:-}" ]]; then ok "display: Wayland ($WAYLAND_DISPLAY)${DISPLAY:+, XWayland $DISPLAY}"
elif [[ -n "${DISPLAY:-}" ]]; then ok "display: X11 ($DISPLAY)"
else bad "no graphical session (DISPLAY / WAYLAND_DISPLAY not set); start from a terminal inside the desktop"; fi

# --- Secret Service (database key and passwords; §5.2). No fallback to files.
if [[ -z "${DBUS_SESSION_BUS_ADDRESS:-}" && ! -S "${XDG_RUNTIME_DIR:-/run/user/$(id -u)}/bus" ]]; then
    bad "no D-Bus session bus: EasyMail cannot reach the Secret Service"
elif command -v gdbus >/dev/null; then
    names="$(gdbus call --session --dest org.freedesktop.DBus --object-path /org/freedesktop/DBus \
        --method org.freedesktop.DBus.ListNames 2>/dev/null)$(gdbus call --session --dest org.freedesktop.DBus \
        --object-path /org/freedesktop/DBus --method org.freedesktop.DBus.ListActivatableNames 2>/dev/null)"
    if [[ "$names" == *"'org.freedesktop.secrets'"* ]]; then
        ok "Secret Service (org.freedesktop.secrets) available"
    else
        bad "no Secret Service: install and unlock GNOME Keyring (gnome-keyring) or KWallet; see docs/linux.md"
    fi
else
    warn "gdbus missing: cannot check the Secret Service"
fi

# --- Helpers (optional)
command -v xdg-open >/dev/null && ok "xdg-open (browser for OAuth and links)" || warn "xdg-open missing: links and OAuth sign-in cannot open the browser"
command -v canberra-gtk-play >/dev/null && ok "canberra-gtk-play (sounds)" || warn "canberra-gtk-play missing: only the system bell is used for sounds"

# --- Accessibility (Orca uses AT-SPI2)
if command -v gsettings >/dev/null; then
    a11y="$(gsettings get org.gnome.desktop.interface toolkit-accessibility 2>/dev/null || echo unknown)"
    if [[ "$a11y" == true ]]; then ok "toolkit accessibility enabled"
    elif [[ "$a11y" == false ]]; then warn "toolkit-accessibility is off; Orca turns it on when it starts (or: gsettings set org.gnome.desktop.interface toolkit-accessibility true)"
    fi
fi
pgrep -x orca >/dev/null 2>&1 && ok "Orca is running" || warn "Orca is not running (Super+Alt+S in GNOME, or: orca &)"

effective="${DATA_DIR:-$HOME/.easymail}"
echo "  data directory: $effective"

if [[ "$CHECK_ONLY" == 1 ]]; then
    [[ $problems -eq 0 ]] && echo "Environment OK." || echo "$problems problem(s) found."
    exit $(( problems > 0 ))
fi
if [[ $problems -gt 0 ]]; then
    echo "Not starting: $problems problem(s) above." >&2
    exit 1
fi

[[ -n "$DATA_DIR" ]] && export EASYMAIL_DATA_DIR="$DATA_DIR"
export PYTHONPATH="$PWD/python${PYTHONPATH:+:$PYTHONPATH}"
echo "Starting EasyMail..."
"$PY" -m easymail
code=$?
if [[ "$DEBUG" == 1 || $code -ne 0 ]]; then
    echo "EasyMail ended with exit code $code. Log: $effective/logs/easymail.log"
    [[ "$DEBUG" == 1 && -f "$effective/logs/easymail.log" ]] && tail -n 40 "$effective/logs/easymail.log"
fi
exit $code
