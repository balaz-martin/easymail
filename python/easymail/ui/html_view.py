"""Experimental HTML view of a message (ADR 0010, exception to §9.2).

The page comes from the core already sanitized (allowlist, ammonia) and
carries a Content-Security-Policy that forbids scripts and every load. This
view adds the third wall: the embedded browser (Microsoft Edge WebView2 on
Windows, WebKitGTK on Linux) may show only that page. Every navigation (a
link, a redirect, a new window) is stopped here; a link the user activates
goes through the same check as the link list (Alt+2) and opens in the
system browser. No context menu, no developer tools, no history.

Screen readers read the page in browse mode (NVDA, JAWS, Narrator): arrows,
Tab and the link keys move through the text and its links.
"""

import json
from typing import Any, Callable, Iterable, Optional

import wx

try:  # wx.html2 is optional; without it the plain-text view stays.
    import wx.html2 as webview
except Exception:  # pragma: no cover - depends on the wx build
    webview = None  # type: ignore[assignment]

# What our own page load looks like in the navigation events.
_OWN_PAGE_PREFIXES = ("about:blank", "data:text/html")

# Name of the channel the application's own key script talks to it through.
KEY_CHANNEL = "easymailKeys"

_MODIFIERS = ("CTRL", "ALT", "SHIFT")


def normalize_shortcut(text: str) -> str:
    """`ctrl+shift+h` and `Shift+Ctrl+H` → `CTRL+SHIFT+H` (modifiers in a fixed order)."""
    parts = [p.strip().upper() for p in str(text or "").split("+") if p.strip()]
    mods = [m for m in _MODIFIERS if m in parts]
    keys = [p for p in parts if p not in _MODIFIERS]
    return "+".join(mods + keys[-1:]) if keys else ""


def key_script(shortcuts: Iterable[str]) -> str:
    """The application's own script (the page's scripts stay blocked): keys
    that are shortcuts of the reading window, and Escape, go to the window
    instead of the page; every other key (copy, moving) stays with the page."""
    wanted = sorted({normalize_shortcut(s) for s in shortcuts if normalize_shortcut(s)} | {"ESCAPE"})
    return (
        "(function(){if(window.__easymailKeys)return;window.__easymailKeys=1;"
        f"var wanted={json.dumps(wanted)};"
        "document.addEventListener('keydown',function(e){"
        "var c=e.code||'',k=c.indexOf('Key')===0?c.slice(3):c.indexOf('Digit')===0?c.slice(5):(e.key||'');"
        "k=k.toUpperCase();if(k==='CONTROL'||k==='ALT'||k==='SHIFT')return;"
        "var combo=(e.ctrlKey?'CTRL+':'')+(e.altKey?'ALT+':'')+(e.shiftKey?'SHIFT+':'')+k;"
        "if(wanted.indexOf(combo)<0)return;e.preventDefault();e.stopPropagation();"
        f"window.{KEY_CHANNEL}.postMessage(combo);"
        "},true);})();"
    )


def html_view_available() -> bool:
    if webview is None:
        return False
    try:
        if wx.Platform == "__WXMSW__":
            return bool(webview.WebView.IsBackendAvailable(webview.WebViewBackendEdge))
        return bool(webview.WebView.IsBackendAvailable(webview.WebViewBackendDefault))
    except Exception:
        return False


class SafeHtmlView:
    """A WebView that shows one sanitized page and never navigates."""

    def __init__(self, parent: wx.Window, open_link: Callable[[str], None]):
        backend = webview.WebViewBackendEdge if wx.Platform == "__WXMSW__" else webview.WebViewBackendDefault
        self.ctrl = webview.WebView.New(parent, backend=backend)
        self.ctrl.SetName("Text zprávy (HTML)")
        self.open_link = open_link
        self._loading_own_page = False
        self.on_key: Optional[Callable[[str], None]] = None
        self._key_script = key_script(())
        try:
            self.ctrl.AddScriptMessageHandler(KEY_CHANNEL)
            self.ctrl.Bind(webview.EVT_WEBVIEW_SCRIPT_MESSAGE_RECEIVED, self.on_script_message)
        except Exception:
            pass  # without it the window's keys need Tab out of the page first
        for setup in (lambda: self.ctrl.EnableContextMenu(False), lambda: self.ctrl.EnableHistory(False),
                      lambda: self.ctrl.EnableAccessToDevTools(False)):
            try:
                setup()
            except Exception:
                pass
        self.ctrl.Bind(webview.EVT_WEBVIEW_NAVIGATING, self.on_navigating)
        self.ctrl.Bind(webview.EVT_WEBVIEW_LOADED, self.on_loaded)
        if hasattr(webview, "EVT_WEBVIEW_NEWWINDOW"):
            self.ctrl.Bind(webview.EVT_WEBVIEW_NEWWINDOW, self.on_new_window)

    def show(self, document: str) -> None:
        self._loading_own_page = True
        self.ctrl.SetPage(document, "about:blank")

    def set_keys(self, shortcuts: Iterable[str], on_key: Callable[[str], None]) -> None:
        """Keys the window handles itself while focus is in the page."""
        self._key_script = key_script(shortcuts)
        self.on_key = on_key

    def on_loaded(self, _event: Any) -> None:
        self._loading_own_page = False
        try:
            self.ctrl.RunScript(self._key_script)
        except Exception:
            pass

    def on_script_message(self, event: Any) -> None:
        combo = normalize_shortcut(str(event.GetString() or ""))
        if combo and self.on_key is not None:
            wx.CallAfter(self.on_key, combo)

    @staticmethod
    def is_own_page(url: str) -> bool:
        return str(url or "").lower().startswith(_OWN_PAGE_PREFIXES)

    def on_navigating(self, event: Any) -> None:
        url = str(event.GetURL() or "")
        if self._loading_own_page and self.is_own_page(url):
            return  # our sanitized page itself
        event.Veto()  # never leave the page: links go through the check below
        if url and not self.is_own_page(url) and not url.startswith("#"):
            wx.CallAfter(self.open_link, url)

    def on_new_window(self, event: Any) -> None:
        url = str(event.GetURL() or "")
        try:
            event.Veto()
        except Exception:
            pass
        if url and not self.is_own_page(url):
            wx.CallAfter(self.open_link, url)


def create_html_view(parent: wx.Window, open_link: Callable[[str], None]) -> Optional[SafeHtmlView]:
    if not html_view_available():
        return None
    try:
        return SafeHtmlView(parent, open_link)
    except Exception:
        return None
