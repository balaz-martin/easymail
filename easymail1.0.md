# EASYMAIL v1.0 — COMPLETE MASTER PROJECT SPECIFICATION & ARCHITECTURAL BLUEPRINT

- **Project Name:** EasyMail
- **Version:** 1.0-MASTER SPECIFICATION (AI Agent Ready)
- **Author & Copyright:** © Martin Baláž 2026
- **Core Stack:** Rust 2024 (Backend, Tokio Async, Security, OAuth2, IMAP/SMTP, SQLCipher), Python 3.12+ (wxPython UI), PyO3 / Maturin (FFI Bridge).
- **Target OS:** Windows 10/11 (NVDA, JAWS, Narrator), Linux (Orca / Speech Dispatcher).
- **Primary UI Language:** Czech (CS-CZ) with gettext/i18n support.

---

## 1. CORE VISION & ARCHITECTURE
EasyMail is a hybrid desktop email client built on two equally prioritized pillars: **100% Screen Reader & Braille Accessibility** and **Uncompromising Security/Privacy**.

1. **UI Layer (Python + wxPython):** Uses strictly native OS controls (`wx.TreeCtrl`, `wx.ListCtrl`, `wx.TextCtrl`, `wx.MenuBar`, `wx.StatusBar`) for out-of-the-box MSAA/UIA (Windows) and AT-SPI2 (Linux) accessibility.
2. **Direct Screen Reader Bridge:** Custom C-API/COM/CLI bindings bypass UI event queues to announce background statuses, sync progress, and security warnings directly to NVDA, JAWS, and Orca without stealing keyboard focus.
3. **Core Engine (Rust):** Asynchronous Tokio runtime handling all heavy lifting, cryptography, IMAP IDLE, SMTP queue, SQLCipher (AES-256 + FTS5 full-text search), OpenPGP/S-MIME, OAuth2 PKCE + token rotation, and anti-phishing validation.
4. **Zero-Latency Design:** Classic 3-Pane Layout (Outlook Express / Thunderbird style). All network and database operations run asynchronously in Rust worker threads. UI updates are dispatched exclusively via `wx.CallAfter`.

---

## 2. MAIN WINDOW & 3-PANE LAYOUT SPECIFICATION
The main window (`MainFrame`) uses a 3-pane layout with a native Menu Bar and a 3-field Status Bar (`Stav připojení`, `Počet zpráv / Nepřečtených`, `Průběh synchronizace`).

### 2.1 Pane 1: Folder Tree (`wx.TreeCtrl`) — Default Shortcut: `Ctrl+1`
- **Structure:** Multi-account hierarchy.
  - Root nodes: Account display name & email (e.g., `Osobní (jan.novak@gmail.com)`).
  - Child nodes (Standard mapped folders in Czech):
    - `Doručená pošta` (Inbox)
    - `Rozepsané` (Drafts)
    - `K odeslání` (Outbox - local queue)
    - `Odeslaná pošta` (Sent)
    - `Nevyžádaná pošta` (Spam / Junk)
    - `Archiv` (Archive)
    - `Koš` (Trash)
    - Custom user IMAP folders (nested hierarchy supported).
- **Screen Reader Formatting:** Node labels dynamically include unread counts so screen readers announce them immediately upon focus:
  - Format: `"{Folder Name} ({unread_count} nepřečtených)"` if `unread_count > 0`, else `"{Folder Name}"`.
- **Keyboard Behavior:**
  - `Up` / `Down`: Navigate folders.
  - `Left` / `Right`: Collapse / Expand account or parent folder.
  - `Enter` or `Space`: Load selected folder into the Message List (Pane 2) and announce total/unread message count.
  - `Apps Key` / `Shift+F10`: Open Folder Context Menu (`Nová podsložka...`, `Přejmenovat...`, `Smazat složku...`, `Označit vše jako přečtené`, `Vyprázdnit koš`, `Vlastnosti a kvóta složky...`).

### 2.2 Pane 2: Message List (`wx.ListCtrl`) — Default Shortcut: `Ctrl+2`
- **Implementation Requirement:** MUST use `wx.LC_REPORT | wx.LC_VIRTUAL` style backed by an in-memory Rust/Python index cache to guarantee 0 ms lag even in folders with 100,000+ messages.
- **Columns:**
  1. `Stav` (Status flags: Nepřečteno, Odpovězeno, Přeposláno, Hvězdička, Příloha, Šifrováno/Podepsáno)
  2. `Odesílatel` (Sender Name or Email)
  3. `Předmět` (Subject + Thread depth indicator if threading is active)
  4. `Datum` (Formatted concisely: `Dnes 14:20`, `Včera 09:15`, or `24. 10. 2026 11:00`)
  5. `Velikost` (`14 kB`, `2,4 MB`)
- **Screen Reader & Braille Display Formatting:**
  - **Speech Mode (Default):** Accessible row label (`wx.Accessible`) formats verbose speech in priority order: *"Nepřečtené, S přílohou, Šifrováno PGP, Jan Novák, Smlouva k podpisu, Dnes 14:20, 45 kB"*.
  - **Compact Braille Mode (Toggleable in View menu):** Uses compact 4-char status tokens (`N*@P Jan Novák | Smlouva k podpisu`) so 40-cell Braille displays show sender and subject immediately without panning.
- **Default Keyboard Behavior (All customizable & toggleable via Shortcut Manager):**
  - `Enter`: Open message in a dedicated Reading Window (or focus Preview Pane based on user setting).
  - `Del`: Move to `Koš` (announces: *"Zpráva přesunuta do koše"*).
  - `Shift+Del`: Permanent deletion with confirmation dialog.
  - `M` or `Ctrl+Q`: Toggle Read / Unread status (announces: *"Označeno jako přečtené"* / *"Označeno jako nepřečtené"*).
  - `S`: Toggle Star / Flag (announces: *"Hvězdička přidána"* / *"Hvězdička odebrána"*).
  - `J` / `Shift+J`: Mark as Spam / Not Spam.
  - `Spacebar`: Scroll preview pane down one page; at the bottom of the message, jump to next unread message.

### 2.3 Pane 3: Message Preview, Quote Navigation & Link/Attachment Bars — Default Shortcuts: `Ctrl+3`, `Alt+1`, `Alt+2`
- **Security Alert Banner:** Appears above the message body if SPF/DKIM/DMARC fails, homograph attack is detected, or PGP signature is invalid. Immediately vocalized when focusing the message.
- **Header Summary:** Accessible read-only header area (`Od`, `Komu`, `Kopie`, `Předmět`, `Datum`, `Stav šifrování`).
- **Message Body (`wx.TextCtrl` with `wx.TE_MULTILINE | wx.TE_READONLY | wx.TE_RICH2 | wx.TE_AUTO_URL`):**
  - Renders sanitized plain text (`html2text`) by default.
  - Supports native caret browsing (`Up`/`Down`/`Left`/`Right` arrows, `Ctrl+Left`/`Right` by words, `Ctrl+C` selection copy).
  - **Smart Quote Navigation (`Alt+Down` / `Alt+Up`):** Jumps the text caret past quoted reply blocks (lines starting with `>`) to the next non-quoted paragraph, announcing: *"Přeskočeno X řádků citace"*.
- **Attachment Bar (`wx.ListBox` or `wx.ListCtrl`) — Default Shortcut: `Alt+1`:**
  - Hidden when a message has 0 attachments; shown and announced (*"Zpráva obsahuje X příloh. Stiskněte Alt+1 pro přechod na přílohy."*) when attachments exist.
  - Keyboard actions on focused attachment: `Enter` (Open safely), `Ctrl+S` (Save As), `Ctrl+Shift+S` (Save All Attachments).
  - Dangerous extensions (`.exe`, `.bat`, `.cmd`, `.scr`, `.vbs`, `.js`, `.ps1`, `.msi`, `.hta`, `.com`) are blocked from direct execution (`Enter` triggers a strict security warning).
- **Link Extractor Dialog (`links_dlg.py`) — Default Shortcut: `Alt+2`:**
  - Extracts all URLs from the message into an accessible `wx.ListCtrl` with columns: `Text odkazu`, `Skutečná doména`, `Plná adresa URL`.
  - Protects blind users from phishing links by announcing the real domain first. `Enter` opens URL in browser, `Ctrl+C` copies URL to clipboard.

---

## 3. STANDARD MENU BAR SPECIFICATION (`wx.MenuBar`)
Every menu item has a stable `action_id`, an access key (`&`), and a dynamically bound shortcut loaded from `ShortcutManager`. If a shortcut is disabled by the user (`is_enabled = 0`), the menu item remains active via menu navigation, but its `\tShortcut` accelerator suffix is omitted.

### 3.1 `&Soubor` (File)
- `&Nová zpráva` (`action_id: "msg.new"`, default: `Ctrl+N`) — Opens Message Composer.
- `Nová &složka...` (`action_id: "folder.new"`, default: `Ctrl+Shift+N`) — Creates a new IMAP/local folder.
- `---`
- `&Odeslat a přijmout vše` (`action_id: "sync.all"`, default: `F5`) — Triggers full sync across all accounts.
- `Odeslat zprávy ve &frontě` (`action_id: "sync.outbox"`, default: `Ctrl+M`) — Sends pending messages from `K odeslání` (Outbox).
- `Pracovat &offline` (`action_id: "app.offline_toggle"`, Checkable item) — Toggles offline mode.
- `---`
- `&Otevřít uloženou zprávu (.eml)...` (`action_id: "file.open_eml"`, default: `Ctrl+O`)
- `&Uložit zprávu jako...` (`action_id: "file.save_as"`, default: `Ctrl+S`) — Saves as `.eml` or `.txt`.
- `Uložit &všechny přílohy...` (`action_id: "file.save_attachments"`, default: `Ctrl+Shift+A`)
- `&Import a export...` (`action_id: "file.import_export"`) — Import/Export `.eml`, `.mbox`, and `.vcf` (vCard contacts).
- `---`
- `Správa &účtů a podpisů...` (`action_id: "tools.accounts"`) — Opens Account Manager dialog.
- `&Tisk...` (`action_id: "file.print"`, default: `Ctrl+P`)
- `---`
- `&Konec` (`action_id: "app.exit"`, default: `Alt+F4`)

### 3.2 `&Úpravy` (Edit)
- `&Zpět / Zrušit odeslání` (`action_id: "edit.undo"`, default: `Ctrl+Z`) — Also cancels queued Undo-Send message within grace period.
- `&Znovu` (`Ctrl+Y`)
- `---`
- `&Vyjmout` (`Ctrl+X`)
- `&Kopírovat` (`Ctrl+C`)
- `V&ložit` (`Ctrl+V`)
- `Vybrat &vše` (`Ctrl+A`)
- `---`
- `&Najít v textu zprávy...` (`action_id: "edit.find_in_msg"`, default: `Ctrl+F`)
- `Najít &další v textu` (`action_id: "edit.find_next"`, default: `F3`)
- `&Hledat ve všech zprávách (Fulltext)...` (`action_id: "edit.search_messages"`, default: `Ctrl+Shift+F`) — Opens FTS5 search dialog.
- `Rychlý &filtr v seznamu` (`action_id: "edit.quick_filter"`, default: `Ctrl+K`) — Focuses quick filter bar above Message List.
- `---`
- `&Smazat zprávu` (`action_id: "msg.delete"`, default: `Del`)
- `&Trvale smazat zprávu` (`action_id: "msg.delete_permanent"`, default: `Shift+Del`)
- `Vlastnosti &složky...` (`action_id: "folder.properties"`, default: `Alt+Enter`)

### 3.3 `&Zobrazit` (View)
- `&Rozložení` (Submenu):
  - `Podokno &náhledu zprávy` (`action_id: "view.toggle_preview"`, Checkable, default: `F8`)
  - `&Stavový řádek` (`action_id: "view.toggle_statusbar"`, Checkable)
  - `Kompaktní režim pro &braillský řádek` (`action_id: "view.toggle_braille_mode"`, Checkable)
- `Se&řadit podle` (Submenu):
  - `Datum` (`action_id: "view.sort_date"`, default: `F12`), `Odesílatel`, `Předmět`, `Velikost`, `Stav přečtení`
  - `---`
  - `&Vzestupně` / `&Sestupně`
- `&Seskupit do konverzací (Vlákna)` (`action_id: "view.toggle_threads"`, Checkable, default: `G`)
- `&Filtr zobrazení` (Submenu):
  - `Všechny zprávy`, `Pouze nepřečtené`, `S hvězdičkou`, `S přílohou`
- `Tělo &zprávy jako` (Submenu):
  - `&Čistý text (Doporučeno - maximální bezpečnost)`
  - `&Bezpečné zjednodušené HTML`
- `Seznam &odkazů ve zprávě...` (`action_id: "view.extract_links"`, default: `Alt+2`)
- `&Zdrojový kód a hlavičky zprávy` (`action_id: "view.raw_source"`, default: `Ctrl+U`)

### 3.4 `Z&práva` (Message)
- `&Nová zpráva` (`action_id: "msg.new"`, default: `Ctrl+N`)
- `&Odpovědět` (`action_id: "msg.reply"`, default: `Ctrl+R`)
- `Odpovědět &všem` (`action_id: "msg.reply_all"`, default: `Ctrl+Shift+R`)
- `Pře&poslat` (`action_id: "msg.forward"`, default: `Ctrl+L`)
- `Upravit jako &novou zprávu` (`action_id: "msg.edit_as_new"`, default: `Ctrl+E`)
- `---`
- `Pře&sunout do složky...` (`action_id: "msg.move_to"`, default: `Ctrl+Shift+V`) — Opens accessible folder picker with type-ahead search.
- `&Kopírovat do složky...` (`action_id: "msg.copy_to"`, default: `Ctrl+Shift+Y`)
- `&Označit` (Submenu):
  - `Jako &přečtené / nepřečtené` (`action_id: "msg.toggle_read"`, default: `M` and `Ctrl+Q`)
  - `Vše ve složce jako přečtené` (`action_id: "msg.mark_all_read"`, default: `Ctrl+Shift+C`)
  - `Přidat / odebrat &hvězdičku` (`action_id: "msg.toggle_star"`, default: `S`)
  - `Jako &nevyžádanou poštu (Spam)` (`action_id: "msg.mark_spam"`, default: `J`)
  - `Není nevyžádaná pošta` (`action_id: "msg.unmark_spam"`, default: `Shift+J`)
- `---`
- `Přidat odesílatele do &adresáře` (`action_id: "msg.add_sender_contact"`, default: `Ctrl+Shift+D`)
- `Vytvořit &pravidlo podle odesílatele...` (`action_id: "msg.create_filter_from_sender"`)

### 3.5 `&Nástroje` (Tools)
- `&Adresář kontaktů...` (`action_id: "tools.contacts"`, default: `Ctrl+Shift+B`)
- `Správce šifrovacích klíčů (&OpenPGP / S/MIME)...` (`action_id: "tools.key_manager"`, default: `Ctrl+Shift+K`)
- `&Pravidla a filtry zpráv...` (`action_id: "tools.filters"`)
- `---`
- `Vyprázdnit &koš` (`action_id: "tools.empty_trash"`)
- `&Údržba a komprese databáze` (`action_id: "tools.db_vacuum"`)
- `---`
- `Nastavení &klávesových zkratek...` (`action_id: "tools.shortcuts"`, default: `Ctrl+Alt+K`) — Opens Shortcut Customization Dialog.
- `Možnosti a &nastavení...` (`action_id: "tools.settings"`, default: `Ctrl+,`)

### 3.6 `Ná&pověda` (Help)
- `Přehled &klávesových zkratek` (`action_id: "help.shortcuts_reference"`, default: `F1`) — Shows read-only summary of currently active shortcuts.
- `&Test čtečky obrazovky a zvuku` (`action_id: "help.test_tts"`)
- `Zobrazit &protokol událostí (Log)...` (`action_id: "help.view_log"`)
- `---`
- `&O aplikaci EasyMail...` (`action_id: "help.about"`) — Opens About Dialog featuring **"© Martin Baláž 2026"**.

---

## 4. CORE DIALOGS: COMPOSER, SHORTCUT MANAGER, ACCOUNT SETUP & ABOUT DIALOG

### 4.1 Accessible Composer Window (`composer.py`)
- **Strict Tab Order:**
  1. `Účet (Od):` (`wx.Choice` — automatically appends account signature to body)
  2. `Komu:` (`wx.TextCtrl` with accessible autocomplete announcements from `contacts` table)
  3. `Kopie (Cc):` (`wx.TextCtrl`)
  4. `Skrytá kopie (Bcc):` (`wx.TextCtrl` — toggleable via `Ctrl+Shift+B` or shown if populated)
  5. `Předmět:` (`wx.TextCtrl`)
  6. `Přílohy:` (`wx.ListBox` — `Insert` or `Ctrl+Shift+A` to attach file, `Del` to remove attachment; announces file count and total size in MB)
  7. `Šifrovat PGP / Podepsat:` (Checkboxes — auto-checked if recipient has known PGP key in `contacts`)
  8. `Tělo zprávy:` (`wx.TextCtrl` multiline)
  9. `Odeslat` button (`Ctrl+Enter` — customizable via `composer.send`)
- **Smart Safety Checks before Sending:**
  - **Missing Subject Check:** If Subject is empty, prompts: *"Zpráva nemá vyplněný předmět. Chcete ji přesto odeslat?"*
  - **Forgotten Attachment Detector:** If body contains keywords (`"příloze"`, `"přikládám"`, `"přiložený"`, `"posílám soubor"`, `"attached"`) and attachment list is empty, prompts: *"V textu zmiňujete přílohu, ale žádný soubor není přiložen. Chcete zprávu přesto odeslat?"*
  - **Attachment Size Warning:** If total attachments exceed 20 MB, warns: *"Celková velikost příloh přesahuje 20 MB a server příjemce může zprávu odmítnout."*
- **Undo Send (Odložené odeslání):**
  - Configurable delay (default 5 seconds). After pressing `Ctrl+Enter`, announces: *"Zpráva zařazena k odeslání. Stiskněte Ctrl+Z do 5 sekund pro zrušení."*
- **Auto-Save Drafts:** Saves to local `Rozepsané` every 30 seconds. Pressing `Esc` prompts: *"Uložit změny do rozepsaných, Zahodit zprávu, nebo Pokračovat v psaní?"*

### 4.2 Customizable Keyboard Shortcuts & Toggle Engine (`shortcut_mgr.py` & `shortcuts_dlg.py`)
Users can modify any keyboard shortcut or completely disable specific shortcuts.

- **Architecture (`ShortcutManager`):**
  - Loads all keybindings from SQLCipher table `keybindings` on startup (seeding default mappings if empty).
  - Supports 3 scopes:
    - `GLOBAL`: Active anywhere in `MainFrame` (e.g., `Ctrl+1`, `Ctrl+N`, `F5`).
    - `MESSAGE_LIST`: Active only when `Pane 2 (Message List)` has focus (including single-key shortcuts like `M`, `S`, `J`, `G`, `Del`).
    - `COMPOSER`: Active inside the Message Composer window (e.g., `Ctrl+Enter`, `Ctrl+Shift+A`).
  - **Enable / Disable Feature (`is_enabled` flag):**
    - Any individual shortcut can be toggled **Zapnuto (`is_enabled = 1`)** or **Vypnuto (`is_enabled = 0`)**.
    - Master checkbox `"Povolit jednopísmenné zkratky v seznamu zpráv (M, S, J, G)"` disables all single-letter shortcuts at once if they interfere with screen reader browse modes.
  - **Live Hot-Reload:** Saving changes in `ShortcutsDialog` immediately rebuilds `wx.AcceleratorTable` on active windows and updates `wx.MenuItem` labels without restarting the application.

- **Shortcut Configuration Dialog (`shortcuts_dlg.py`) — Default Shortcut: `Ctrl+Alt+K`:**
  - **Controls & Tab Order:**
    1. `Hledat akci nebo zkratku:` (`wx.TextCtrl`) — Instant filter by action name or key combination.
    2. `Povolit jednopísmenné zkratky (M, S, J, G):` (`wx.CheckBox`).
    3. `Seznam zkratek:` (`wx.ListCtrl` with `wx.LC_REPORT | wx.LC_SINGLE_SEL`) containing columns:
       - `Akce` (e.g., *"Označit jako přečtené / nepřečtené"*)
       - `Kategorie` (*"Globální"*, *"Seznam zpráv"*, *"Editor zpráv"*)
       - `Klávesová zkratka` (e.g., `Ctrl+Q` or `M`)
       - `Stav` (`Zapnuto` / `Vypnuto`)
       - `Výchozí` (e.g., `Ctrl+Q`)
    4. Action Buttons:
       - `&Změnit zkratku...` (`Enter` on selected row or `Alt+Z`) — Opens `KeyCaptureDialog`.
       - `&Zapnout / Vypnout zkratku` (`Spacebar` on selected row or `Alt+V`) — Toggles `is_enabled` and immediately announces: *"Zkratka {shortcut} pro akci {label} byla vypnuta / zapnuta."*
       - `&Obnovit výchozí u vybrané` (`Alt+O`) — Resets selected action to factory default.
       - `Obnovit &vše na výchozí...` (`Alt+R`) — Confirmation dialog to reset all shortcuts.
       - `&Uložit a zavřít` (`Ctrl+Enter` / `Alt+U`) & `Zrušit` (`Esc`).

- **Interactive Key Capture Dialog (`KeyCaptureDialog`):**
  - Captures raw key combinations via `wx.EVT_CHAR_HOOK`.
  - Announces pressed combination via `announcer.speak(combo_str, interrupt=True)`.
  - **Reserved Keys Guard:** Prevents overriding essential accessibility/navigation keys (`Tab`, `Shift+Tab`, `F6`, `Shift+F6`, `Escape`, `Insert` / `NVDA key`, `CapsLock`, `Alt+F4`). Announces: *"Tato klávesa je vyhrazena pro systémové ovládání a přístupnost."*
  - **Conflict Detection:** If the entered shortcut is already assigned to another enabled action in the same or global scope, announces and displays: *"Pozor: Zkratka {combo} je již přiřazena akci '{conflict_action}'. Chcete ji přepsat a u původní akce vypnout?"*

### 4.3 Python UI Account & OAuth2 Dialogs (`account_dlg.py`)
```python
# python/easymail/ui/account_dlg.py — Production Blueprint
import wx
import json
import threading
from easymail.accessibility.announcer import announcer
import easymail_core

class AccountSetupDialog(wx.Dialog):
    def __init__(self, parent):
        super().__init__(parent, title="Připojení k e-mailovému účtu", size=(500, 360))
        sizer = wx.BoxSizer(wx.VERTICAL)

        lbl_name = wx.StaticText(self, label="&Zobrazované jméno:")
        self.txt_name = wx.TextCtrl(self)
        lbl_email = wx.StaticText(self, label="&E-mailová adresa:")
        self.txt_email = wx.TextCtrl(self)
        lbl_pwd = wx.StaticText(self, label="&Heslo (nepovinné u Google / Microsoft OAuth2):")
        self.txt_password = wx.TextCtrl(self, style=wx.TE_PASSWORD)

        self.btn_connect = wx.Button(self, wx.ID_OK, label="&Automaticky nastavit a připojit")
        self.btn_manual = wx.Button(self, label="&Ruční nastavení serverů...")
        self.btn_cancel = wx.Button(self, wx.ID_CANCEL, label="Zrušit")
        self.btn_connect.SetDefault()

        for w in (lbl_name, self.txt_name, lbl_email, self.txt_email, lbl_pwd, self.txt_password):
            sizer.Add(w, 0, wx.EXPAND | wx.LEFT | wx.RIGHT | wx.TOP, 8)

        btn_sizer = wx.BoxSizer(wx.HORIZONTAL)
        btn_sizer.Add(self.btn_manual, 0, wx.RIGHT, 8)
        btn_sizer.Add(self.btn_connect, 0, wx.RIGHT, 8)
        btn_sizer.Add(self.btn_cancel, 0)
        sizer.Add(btn_sizer, 0, wx.ALIGN_RIGHT | wx.ALL, 12)

        self.SetSizer(sizer)
        self.CentreOnParent()
        self.btn_connect.Bind(wx.EVT_BUTTON, self.OnConnect)

    def OnConnect(self, event):
        email = self.txt_email.GetValue().strip()
        pwd = self.txt_password.GetValue()
        if not email or "@" not in email:
            announcer.speak("Zadejte platnou e-mailovou adresu.", interrupt=True)
            self.txt_email.SetFocus()
            return
        announcer.speak("Probíhá autodetekce nastavení serveru...", interrupt=True)
        threading.Thread(target=self._worker, args=(email, pwd), daemon=True).start()

    def _worker(self, email, pwd):
        info_json = easymail_core.autodiscover_account(email)
        info = json.loads(info_json)
        if info.get("auth_method") == "OAUTH2_PKCE":
            wx.CallAfter(self.trigger_oauth, email, info.get("provider"))
        else:
            res = easymail_core.setup_password_account(email, pwd, info_json)
            if res == "OK":
                wx.CallAfter(self.on_success)
            else:
                wx.CallAfter(self.on_error, res)

    def trigger_oauth(self, email, provider):
        dlg = OAuthSetupDialog(self, email, provider)
        if dlg.ShowModal() == wx.ID_OK:
            self.on_success()
        dlg.Destroy()

    def on_success(self):
        announcer.speak("Účet byl úspěšně připojen a uložen.", interrupt=True)
        self.EndModal(wx.ID_OK)

    def on_error(self, err_msg):
        announcer.speak(err_msg, interrupt=True)
        wx.MessageBox(err_msg, "Chyba připojení k účtu", wx.OK | wx.ICON_ERROR, self)


class OAuthSetupDialog(wx.Dialog):
    def __init__(self, parent, email, provider):
        super().__init__(parent, title=f"OAuth2 Přihlášení ({provider})", size=(460, 240))
        self.email = email
        self.provider = provider
        sizer = wx.BoxSizer(wx.VERTICAL)

        info = wx.StaticText(
            self,
            label=f"Účet {email} vyžaduje bezpečné přihlášení přes webový prohlížeč ({provider})."
        )
        self.btn_start = wx.Button(self, label="&Otevřít prohlížeč a přihlásit se")
        self.btn_copy_url = wx.Button(self, label="&Zkopírovat přihlašovací odkaz do schránky (Ctrl+L)")
        self.btn_cancel = wx.Button(self, wx.ID_CANCEL, label="Zrušit")
        self.btn_start.SetDefault()

        sizer.Add(info, 0, wx.ALL | wx.EXPAND, 12)
        sizer.Add(self.btn_start, 0, wx.ALL | wx.EXPAND, 8)
        sizer.Add(self.btn_copy_url, 0, wx.ALL | wx.EXPAND, 8)
        sizer.Add(self.btn_cancel, 0, wx.ALIGN_RIGHT | wx.ALL, 8)
        self.SetSizer(sizer)
        self.CentreOnParent()

        self.btn_start.Bind(wx.EVT_BUTTON, self.OnStartOAuth)

    def OnStartOAuth(self, event):
        announcer.speak("Otevírám prohlížeč. Po dokončení přihlášení se okno automaticky zavře.", interrupt=True)
        self.btn_start.Disable()
        threading.Thread(target=self._worker, daemon=True).start()

    def _worker(self):
        res = easymail_core.start_oauth_flow(self.email, self.provider)
        if res == "OK":
            wx.CallAfter(self.EndModal, wx.ID_OK)
        else:
            wx.CallAfter(self._on_fail, res)

    def _on_fail(self, err_msg):
        self.btn_start.Enable()
        announcer.speak(err_msg, interrupt=True)