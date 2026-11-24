"""Reading tools shared by the main window preview and the reader window (§9.3, §26.3, §26.6).

* Find in message text (Ctrl+F) and find next (F3).
* Link list (Alt+2) showing link text and real destination, with phishing check.
* Message source (Ctrl+U) as inert, read-only text.
* Print (Ctrl+P) of headers and plain-text body through the system print dialog.
* Active keyboard shortcuts (F1) and the screen reader / audio test.

All dialogs use native controls with names and labels for assistive technology.
"""

import html
import json
import re
import webbrowser
from typing import Any, Callable, Dict, List, Optional, Tuple

import wx

from easymail.actions.registry import ActionRegistry, ActionScope

# Plain-text links; schemes other than http(s)/mailto are listed but never opened.
LINK_PATTERN = re.compile(r"(?:https?://|mailto:|www\.)[^\s<>\"'()\[\]]+", re.IGNORECASE)

SCOPE_LABELS = {
    ActionScope.GLOBAL: "Všude",
    ActionScope.FOLDER: "Strom složek",
    ActionScope.MESSAGE_LIST: "Seznam zpráv",
    ActionScope.READER: "Čtení zprávy",
    ActionScope.TEXT: "Textové pole",
    ActionScope.SEARCH: "Hledání",
    ActionScope.COMPOSER: "Editor zprávy",
}


def extract_links(text: str) -> List[str]:
    """Unique links in order of appearance; trailing punctuation is not part of a link."""
    seen, out = set(), []
    for match in LINK_PATTERN.findall(text or ""):
        url = match.rstrip(".,;:!?")
        if url.lower().startswith("www."):
            url = "https://" + url
        if url not in seen:
            seen.add(url)
            out.append(url)
    return out


def link_host(url: str) -> str:
    m = re.match(r"^[a-z][a-z0-9+.-]*://([^/:?#]+)", url, re.IGNORECASE)
    return m.group(1) if m else ""


# --- find in text -----------------------------------------------------------

class TextFinder:
    """Case-insensitive search in a read-only text control; remembers the term for F3."""

    def __init__(self) -> None:
        self.term = ""

    def find(self, parent: wx.Window, ctrl: wx.TextCtrl, announce: Callable[[str], None]) -> None:
        dlg = wx.TextEntryDialog(parent, "Hledaný text:", "Hledat v textu zprávy", self.term)
        dlg.SetName("Hledat v textu zprávy")
        try:
            if dlg.ShowModal() != wx.ID_OK:
                return
            self.term = dlg.GetValue().strip()
        finally:
            dlg.Destroy()
        if self.term:
            self.find_next(ctrl, announce, from_start=True)

    def find_next(self, ctrl: wx.TextCtrl, announce: Callable[[str], None], from_start: bool = False) -> bool:
        if not self.term:
            announce("Nejdříve zadejte hledaný text (Ctrl+F).")
            return False
        text = ctrl.GetValue()
        start = 0 if from_start else max(ctrl.GetSelection()[1], ctrl.GetInsertionPoint())
        pos = text.lower().find(self.term.lower(), start)
        wrapped = False
        if pos < 0 and start > 0:
            pos = text.lower().find(self.term.lower())
            wrapped = pos >= 0
        if pos < 0:
            announce(f"Text „{self.term}“ nebyl nalezen.")
            return False
        ctrl.SetFocus()
        ctrl.SetSelection(pos, pos + len(self.term))
        ctrl.ShowPosition(pos)
        line = text.count("\n", 0, pos) + 1
        announce(f"Nalezeno na řádku {line}." + (" Hledání pokračovalo od začátku." if wrapped else ""))
        return True


# --- links ---------------------------------------------------------------------

class LinkListDialog(wx.Dialog):
    """Links of a message with their real destination (§9.3)."""

    def __init__(self, parent: Optional[wx.Window], links: List[str], core: Optional[Any] = None):
        super().__init__(parent, title="Odkazy ve zprávě", size=(640, 420),
                         style=wx.DEFAULT_DIALOG_STYLE | wx.RESIZE_BORDER)
        self.SetName("Odkazy ve zprávě")
        self.links = links
        self.core = core
        self.copied: Optional[str] = None
        self.opened: Optional[str] = None
        self.analysis: Dict[str, Dict[str, Any]] = {url: self._analyse(url) for url in links}

        panel = wx.Panel(self)
        sizer = wx.BoxSizer(wx.VERTICAL)
        label = wx.StaticText(panel, label=f"Odkazy ve zprávě ({len(links)}). Cíl odkazu je uveden celý:")
        sizer.Add(label, 0, wx.ALL, 8)
        self.list_links = wx.ListBox(panel, choices=[self._row(i, u) for i, u in enumerate(links)], style=wx.LB_SINGLE)
        self.list_links.SetName("Seznam odkazů")
        if links:
            self.list_links.SetSelection(0)
        self.list_links.Bind(wx.EVT_LISTBOX_DCLICK, lambda _e: self.on_open(None))
        sizer.Add(self.list_links, 1, wx.EXPAND | wx.LEFT | wx.RIGHT, 8)

        buttons = wx.BoxSizer(wx.HORIZONTAL)
        self.btn_open = wx.Button(panel, label="&Otevřít v prohlížeči")
        self.btn_copy = wx.Button(panel, label="&Kopírovat adresu")
        btn_close = wx.Button(panel, wx.ID_CANCEL, label="Zavřít")
        for b in (self.btn_open, self.btn_copy):
            b.Enable(bool(links))
        self.btn_open.Bind(wx.EVT_BUTTON, self.on_open)
        self.btn_copy.Bind(wx.EVT_BUTTON, self.on_copy)
        for b in (self.btn_open, self.btn_copy, btn_close):
            buttons.Add(b, 0, wx.RIGHT, 6)
        sizer.Add(buttons, 0, wx.ALL, 8)
        panel.SetSizer(sizer)
        (self.list_links if links else btn_close).SetFocus()

    def _analyse(self, url: str) -> Dict[str, Any]:
        return analyse_link(self.core, url)

    def _row(self, index: int, url: str) -> str:
        warn = " — VAROVÁNÍ: podezřelý odkaz" if self.analysis[url].get("is_suspicious") else ""
        host = link_host(url)
        return f"{index + 1}. {url}" + (f" (server {host})" if host else "") + warn

    def selected(self) -> Optional[str]:
        sel = self.list_links.GetSelection()
        return self.links[sel] if sel != wx.NOT_FOUND else None

    def on_copy(self, _event: Optional[wx.CommandEvent]) -> None:
        url = self.selected()
        if url and wx.TheClipboard.Open():
            try:
                wx.TheClipboard.SetData(wx.TextDataObject(url))
            finally:
                wx.TheClipboard.Close()
            self.copied = url
            wx.MessageBox(f"Do schránky byl zkopírován skutečný cíl odkazu:\n{url}", "Adresa zkopírována",
                          wx.OK | wx.ICON_INFORMATION, self)

    def on_open(self, _event: Optional[wx.CommandEvent]) -> None:
        url = self.selected()
        if url and open_link_safely(self, url, self.analysis[url]):
            self.opened = url


def analyse_link(core: Optional[Any], url: str) -> Dict[str, Any]:
    """The core's phishing check of a link (§9.3), plus unusual schemes."""
    result: Dict[str, Any] = {"is_suspicious": False, "reasons": []}
    if core is not None:
        try:
            raw = core.query("security.check_link", json.dumps({"display_text": url, "destination_url": url}))
            parsed = json.loads(raw) if isinstance(raw, str) else raw
            if isinstance(parsed, dict):
                result.update(parsed)
        except Exception:
            pass
    if not url.lower().startswith(("http://", "https://", "mailto:")):
        result["is_suspicious"] = True
        result.setdefault("reasons", []).append("Neobvyklé schéma odkazu.")
    return result


def open_link_safely(parent: Optional[wx.Window], url: str, analysis: Dict[str, Any]) -> bool:
    """Open a link of a message in the system browser, the one way every view
    uses (link list, HTML view): only http(s) and mailto; a suspicious link
    first shows the warning with its reasons. True when it was opened."""
    if not url.lower().startswith(("http://", "https://", "mailto:")):
        wx.MessageBox(f"Odkazy s tímto schématem aplikace neotevírá:\n{url}", "Odkaz nelze otevřít",
                      wx.OK | wx.ICON_WARNING, parent)
        return False
    if analysis.get("is_suspicious"):
        from easymail.ui.link_security_dialog import SuspiciousLinkDialog
        dlg = SuspiciousLinkDialog(parent, url, url, warning_reasons=list(analysis.get("reasons") or []))
        try:
            if dlg.ShowModal() != wx.ID_OK:
                return False
        finally:
            dlg.Destroy()
    webbrowser.open(url)
    return True


# --- source, print, help --------------------------------------------------------

class ReadOnlyTextDialog(wx.Dialog):
    """Inert text view (message source, shortcut list, test text)."""

    def __init__(self, parent: Optional[wx.Window], title: str, text: str, name: str, size=(760, 560)):
        super().__init__(parent, title=title, size=size, style=wx.DEFAULT_DIALOG_STYLE | wx.RESIZE_BORDER)
        self.SetName(name)
        panel = wx.Panel(self)
        sizer = wx.BoxSizer(wx.VERTICAL)
        lbl = wx.StaticText(panel, label=f"{title}:")
        sizer.Add(lbl, 0, wx.ALL, 8)
        self.txt = wx.TextCtrl(panel, value=text, style=wx.TE_MULTILINE | wx.TE_READONLY | wx.TE_DONTWRAP | wx.HSCROLL)
        self.txt.SetName(name)
        self.txt.SetFont(wx.Font(10, wx.FONTFAMILY_TELETYPE, wx.FONTSTYLE_NORMAL, wx.FONTWEIGHT_NORMAL))
        sizer.Add(self.txt, 1, wx.EXPAND | wx.LEFT | wx.RIGHT, 8)
        btn = wx.Button(panel, wx.ID_CANCEL, label="Zavřít")
        sizer.Add(btn, 0, wx.ALIGN_RIGHT | wx.ALL, 8)
        panel.SetSizer(sizer)
        self.SetEscapeId(wx.ID_CANCEL)
        self.txt.SetFocus()


def shortcut_rows(registry: ActionRegistry) -> List[Tuple[str, str, str]]:
    """(action, shortcut, scope) of every enabled shortcut, single letters included only when on."""
    rows = []
    for a in registry.all_actions():
        if a.is_enabled and a.current_shortcut:
            rows.append((a.name_cs.rstrip("."), a.current_shortcut, SCOPE_LABELS.get(a.scope, str(a.scope))))
        if a.single_letter and a.single_letter_enabled and not getattr(registry, "safe_single_letter", True):
            rows.append((a.name_cs.rstrip("."), a.single_letter, SCOPE_LABELS.get(a.scope, str(a.scope))))
    return sorted(rows, key=lambda r: (r[2], r[0]))


def shortcut_help_text(registry: ActionRegistry) -> str:
    lines = ["Aktivní klávesové zkratky (upravíte je ve Správci zkratek, Ctrl+Alt+K).", ""]
    scope = None
    for name, key, where in shortcut_rows(registry):
        if where != scope:
            scope = where
            lines += ["", f"{where}:"]
        lines.append(f"  {key} — {name}")
    lines += ["", "Ctrl+1, Ctrl+2 a Ctrl+3 přesouvají fokus mezi stromem složek, seznamem zpráv a náhledem.",
              "Jednopísmenné zkratky jsou ve výchozím stavu vypnuté."]
    return "\n".join(lines)


def message_print_html(headers: Dict[str, str], body: str) -> str:
    """Printable HTML of a plain-text message; every value is escaped (no active content)."""
    rows = "".join(
        f"<tr><td><b>{html.escape(k)}:</b></td><td>{html.escape(v)}</td></tr>" for k, v in headers.items() if v
    )
    return f"<html><body><table>{rows}</table><hr><pre>{html.escape(body or '')}</pre></body></html>"


def print_message(parent: wx.Window, headers: Dict[str, str], body: str) -> bool:
    """System print dialog for the message (Ctrl+P)."""
    import wx.html

    printer = wx.html.HtmlEasyPrinting("Tisk zprávy", parent)
    return bool(printer.PrintText(message_print_html(headers, body), headers.get("Předmět", "Zpráva")))


AUDIO_TEST_TEXT = (
    "Test odečítače obrazovky a zvuku.\n\n"
    "Pokud čtete tento text odečítačem obrazovky nebo na braillském řádku, přístupnost funguje.\n"
    "Tlačítkem Přehrát zvuk uslyšíte systémový zvukový signál.\n\n"
    "EasyMail používá standardní rozhraní přístupnosti systému a nepotřebuje zvláštní ovladač odečítače."
)


class AudioTestDialog(ReadOnlyTextDialog):
    def __init__(self, parent: Optional[wx.Window]):
        super().__init__(parent, "Test odečítače a zvuku", AUDIO_TEST_TEXT, "Test odečítače a zvuku", size=(560, 360))
        panel = self.txt.GetParent()
        btn = wx.Button(panel, label="&Přehrát zvuk")
        btn.Bind(wx.EVT_BUTTON, lambda _e: self.play())
        panel.GetSizer().Insert(2, btn, 0, wx.LEFT | wx.TOP, 8)
        panel.Layout()
        self.played = 0

    def play(self) -> None:
        wx.Bell()
        self.played += 1
