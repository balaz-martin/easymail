"""Action Registry implementation per specification sections 13 and 26.

All menu items, keyboard shortcuts and assistive announcements originate here.
Single-letter shortcuts are disabled by default per sections 11.1 and 13.
"""

from dataclasses import dataclass
from enum import Enum
from typing import Callable, Dict, List, Optional, Set


class ActionScope(str, Enum):
    GLOBAL = "GLOBAL"
    FOLDER = "FOLDER"
    MESSAGE_LIST = "MESSAGE_LIST"
    READER = "READER"
    TEXT = "TEXT"
    SEARCH = "SEARCH"
    COMPOSER = "COMPOSER"


@dataclass
class Action:
    action_id: str
    name_cs: str
    description_cs: str
    scope: ActionScope
    default_shortcut: Optional[str] = None
    current_shortcut: Optional[str] = None
    is_enabled: bool = True
    is_single_letter: bool = False
    announcement_template: str = ""
    handler: Optional[Callable[[], None]] = None


def create_default_actions() -> List[Action]:
    """Return all defined actions for EasyMail 3.0 (sections 13 and 26)."""
    return [
        # File / Soubor
        Action(
            action_id="msg.new",
            name_cs="Nová zpráva",
            description_cs="Vytvořit novou e-mailovou zprávu",
            scope=ActionScope.GLOBAL,
            default_shortcut="Ctrl+N",
            announcement_template="Otevřen editor nové zprávy",
        ),
        Action(
            action_id="folder.new",
            name_cs="Nová složka",
            description_cs="Vytvořit novou poštovní složku",
            scope=ActionScope.FOLDER,
            default_shortcut="Ctrl+Shift+N",
            announcement_template="Vytvořit novou složku",
        ),
        Action(
            action_id="sync.all",
            name_cs="Odeslat a přijmout vše",
            description_cs="Synchronizovat všechny účty",
            scope=ActionScope.GLOBAL,
            default_shortcut="F5",
            announcement_template="Zahájena synchronizace všech účtů",
        ),
        Action(
            action_id="sync.outbox",
            name_cs="Odeslat zprávy k odeslání",
            description_cs="Odeslat zprávy čekající ve frontě k odeslání",
            scope=ActionScope.GLOBAL,
            default_shortcut="Ctrl+M",
            announcement_template="Odesílání zpráv z fronty",
        ),
        Action(
            action_id="app.offline_toggle",
            name_cs="Pracovat offline",
            description_cs="Přepnout režim offline",
            scope=ActionScope.GLOBAL,
            default_shortcut=None,
            announcement_template="Režim offline přepnut",
        ),
        Action(
            action_id="file.open_eml",
            name_cs="Otevřít uloženou zprávu (.eml)...",
            description_cs="Otevřít soubor zprávy ve formátu EML",
            scope=ActionScope.GLOBAL,
            default_shortcut="Ctrl+O",
            announcement_template="Otevřít soubor EML",
        ),
        Action(
            action_id="file.save_as",
            name_cs="Uložit zprávu jako...",
            description_cs="Uložit zprávu na disk",
            scope=ActionScope.READER,
            default_shortcut="Ctrl+Shift+S",
            announcement_template="Uložit zprávu",
        ),
        Action(
            action_id="file.import_export",
            name_cs="Import a export...",
            description_cs="Průvodce importem a exportem zpráv a kontaktů",
            scope=ActionScope.GLOBAL,
            default_shortcut=None,
            announcement_template="Otevřen průvodce importem a exportem",
        ),
        Action(
            action_id="tools.accounts",
            name_cs="Správa účtů...",
            description_cs="Nastavení poštovních účtů",
            scope=ActionScope.GLOBAL,
            default_shortcut=None,
            announcement_template="Správce účtů",
        ),
        Action(
            action_id="file.print",
            name_cs="Tisk...",
            description_cs="Vytisknout aktuální zprávu",
            scope=ActionScope.READER,
            default_shortcut="Ctrl+P",
            announcement_template="Tisk zprávy",
        ),
        Action(
            action_id="app.exit",
            name_cs="Ukončit",
            description_cs="Ukončit aplikaci EasyMail",
            scope=ActionScope.GLOBAL,
            default_shortcut="Alt+F4",
            announcement_template="Ukončení aplikace",
        ),
        # Edit / Úpravy
        Action(
            action_id="edit.undo",
            name_cs="Zpět",
            description_cs="Vrátit poslední úpravu textu",
            scope=ActionScope.COMPOSER,
            default_shortcut="Ctrl+Z",
            announcement_template="Úprava vrácena",
        ),
        Action(
            action_id="edit.redo",
            name_cs="Znovu",
            description_cs="Zopakovat vrácenou úpravu textu",
            scope=ActionScope.COMPOSER,
            default_shortcut="Ctrl+Y",
            announcement_template="Úprava zopakována",
        ),
        Action(
            action_id="edit.find_in_msg",
            name_cs="Hledat v textu zprávy...",
            description_cs="Najít text v otevřené zprávě",
            scope=ActionScope.READER,
            default_shortcut="Ctrl+F",
            announcement_template="Hledání v textu zprávy",
        ),
        Action(
            action_id="edit.find_next",
            name_cs="Najít další",
            description_cs="Přejít na další výskyt hledaného textu",
            scope=ActionScope.SEARCH,
            default_shortcut="F3",
            announcement_template="Další výskyt",
        ),
        Action(
            action_id="edit.search_messages",
            name_cs="Hledat ve všech zprávách...",
            description_cs="Vyhledat zprávy podle parametrů",
            scope=ActionScope.GLOBAL,
            default_shortcut="Ctrl+Shift+F",
            announcement_template="Vyhledávání zpráv",
        ),
        Action(
            action_id="edit.quick_filter",
            name_cs="Rychlý filtr seznamu",
            description_cs="Filtrovat zprávy v aktuálním seznamu",
            scope=ActionScope.MESSAGE_LIST,
            default_shortcut="Ctrl+K",
            announcement_template="Rychlý filtr",
        ),
        Action(
            action_id="msg.delete",
            name_cs="Přesunout do koše",
            description_cs="Smazat zprávu přesunem do koše",
            scope=ActionScope.MESSAGE_LIST,
            default_shortcut="Delete",
            announcement_template="Zpráva přesunuta do koše",
        ),
        Action(
            action_id="msg.delete_permanent",
            name_cs="Trvale smazat...",
            description_cs="Trvale odstranit zprávu bez přesunu do koše",
            scope=ActionScope.MESSAGE_LIST,
            default_shortcut="Shift+Delete",
            announcement_template="Zpráva trvale smazána",
        ),
        Action(
            action_id="folder.properties",
            name_cs="Vlastnosti složky...",
            description_cs="Zobrazit vlastnosti složky",
            scope=ActionScope.FOLDER,
            default_shortcut="Alt+Enter",
            announcement_template="Vlastnosti složky",
        ),
        # View / Zobrazit
        Action(
            action_id="view.focus_folders",
            name_cs="Přejít na strom složek",
            description_cs="Přesunout fokus na strom složek a účtů",
            scope=ActionScope.GLOBAL,
            default_shortcut="Ctrl+1",
            announcement_template="Strom složek",
        ),
        Action(
            action_id="view.focus_messages",
            name_cs="Přejít na seznam zpráv",
            description_cs="Přesunout fokus na seznam zpráv",
            scope=ActionScope.GLOBAL,
            default_shortcut="Ctrl+2",
            announcement_template="Seznam zpráv",
        ),
        Action(
            action_id="view.focus_preview",
            name_cs="Přejít na náhled zprávy",
            description_cs="Přesunout fokus na oblast náhledu zprávy",
            scope=ActionScope.GLOBAL,
            default_shortcut="Ctrl+3",
            announcement_template="Náhled zprávy",
        ),
        Action(
            action_id="view.toggle_preview",
            name_cs="Zobrazit/skrýt náhled zprávy",
            description_cs="Přepnout viditelnost panelu náhledu zprávy",
            scope=ActionScope.GLOBAL,
            default_shortcut="F8",
            announcement_template="Panel náhledu přepnut",
        ),
        Action(
            action_id="view.sort_date",
            name_cs="Seřadit podle data",
            description_cs="Seřadit seznam zpráv podle data",
            scope=ActionScope.MESSAGE_LIST,
            default_shortcut="F12",
            announcement_template="Seřazeno podle data",
        ),
        Action(
            action_id="view.toggle_threads",
            name_cs="Seskupovat do konverzací",
            description_cs="Zapnout nebo vypnout vlákna zpráv",
            scope=ActionScope.MESSAGE_LIST,
            default_shortcut="G",
            is_enabled=False,
            is_single_letter=True,
            announcement_template="Seskupování do konverzací přepnuto",
        ),
        Action(
            action_id="view.extract_links",
            name_cs="Seznam odkazů ve zprávě...",
            description_cs="Zobrazit seznam odkazů z aktuální zprávy",
            scope=ActionScope.READER,
            default_shortcut="Alt+2",
            announcement_template="Seznam odkazů",
        ),
        Action(
            action_id="view.extract_attachments",
            name_cs="Přílohy ve zprávě...",
            description_cs="Zobrazit a spravovat přílohy aktuální zprávy",
            scope=ActionScope.READER,
            default_shortcut="Alt+1",
            announcement_template="Přílohy zprávy",
        ),
        Action(
            action_id="view.raw_source",
            name_cs="Zdrojový kód zprávy a hlavičky",
            description_cs="Zobrazit surový zdroj zprávy jako inertní text",
            scope=ActionScope.READER,
            default_shortcut="Ctrl+U",
            announcement_template="Zdrojový kód zprávy",
        ),
        # Message / Zpráva
        Action(
            action_id="msg.reply",
            name_cs="Odpovědět",
            description_cs="Odpovědět odesílateli",
            scope=ActionScope.READER,
            default_shortcut="Ctrl+R",
            announcement_template="Odpovědět odesílateli",
        ),
        Action(
            action_id="msg.reply_all",
            name_cs="Odpovědět všem",
            description_cs="Odpovědět všem příjemcům zprávy",
            scope=ActionScope.READER,
            default_shortcut="Ctrl+Shift+R",
            announcement_template="Odpovědět všem",
        ),
        Action(
            action_id="msg.forward",
            name_cs="Přeposlat",
            description_cs="Přeposlat zprávu dalšímu příjemci",
            scope=ActionScope.READER,
            default_shortcut="Ctrl+L",
            announcement_template="Přeposlat zprávu",
        ),
        Action(
            action_id="msg.move",
            name_cs="Přesunout do složky...",
            description_cs="Přesunout zprávu do vybrané složky",
            scope=ActionScope.MESSAGE_LIST,
            default_shortcut="Ctrl+Shift+V",
            announcement_template="Přesunout do složky",
        ),
        Action(
            action_id="msg.copy",
            name_cs="Kopírovat do složky...",
            description_cs="Zkopírovat zprávu do vybrané složky",
            scope=ActionScope.MESSAGE_LIST,
            default_shortcut="Ctrl+Shift+Y",
            announcement_template="Kopírovat do složky",
        ),
        Action(
            action_id="msg.mark_read",
            name_cs="Označit jako přečtené / nepřečtené",
            description_cs="Přepnout stav přečtení zprávy",
            scope=ActionScope.MESSAGE_LIST,
            default_shortcut="Ctrl+Q",
            announcement_template="Stav přečtení změněn",
        ),
        # Composer / Editor zpráv
        Action(
            action_id="composer.send",
            name_cs="Odeslat zprávu",
            description_cs="Zařadit zprávu do fronty k odeslání",
            scope=ActionScope.COMPOSER,
            default_shortcut="Ctrl+Enter",
            announcement_template="Zpráva zařazena k odeslání",
        ),
        Action(
            action_id="composer.save_draft",
            name_cs="Uložit koncept",
            description_cs="Uložit rozpracovaný koncept",
            scope=ActionScope.COMPOSER,
            default_shortcut="Ctrl+S",
            announcement_template="Koncept uložen",
        ),
        Action(
            action_id="composer.attach",
            name_cs="Připojit soubor...",
            description_cs="Vybrat a připojit přílohu ke zprávě",
            scope=ActionScope.COMPOSER,
            default_shortcut="Ctrl+Shift+A",
            announcement_template="Připojit soubor",
        ),
        Action(
            action_id="composer.toggle_bcc",
            name_cs="Zobrazit/skrýt Skrytá (Bcc)",
            description_cs="Přepnout zobrazení pole skryté kopie",
            scope=ActionScope.COMPOSER,
            default_shortcut="Ctrl+Shift+B",
            announcement_template="Pole skryté kopie přepnuto",
        ),
        # Tools / Nástroje
        Action(
            action_id="tools.contacts",
            name_cs="Kontakty a adresář...",
            description_cs="Otevřít správce kontaktů",
            scope=ActionScope.GLOBAL,
            default_shortcut="Ctrl+Shift+O",
            announcement_template="Adresář kontaktů",
        ),
        Action(
            action_id="tools.shortcuts",
            name_cs="Správce klávesových zkratek...",
            description_cs="Konfigurace klávesových zkratek aplikace",
            scope=ActionScope.GLOBAL,
            default_shortcut="Ctrl+Alt+K",
            announcement_template="Správce klávesových zkratek",
        ),
        Action(
            action_id="tools.rules",
            name_cs="Pravidla a filtry zpráv...",
            description_cs="Nastavení automatických pravidel pro poštu",
            scope=ActionScope.GLOBAL,
            default_shortcut=None,
            announcement_template="Pravidla pro zprávy",
        ),
        Action(
            action_id="tools.empty_trash",
            name_cs="Vysypat koš...",
            description_cs="Trvale odstranit zprávy ze složky Koš",
            scope=ActionScope.GLOBAL,
            default_shortcut=None,
            announcement_template="Vysypání koše",
        ),
        Action(
            action_id="tools.db_maintenance",
            name_cs="Údržba a optimalizace databáze...",
            description_cs="Provést údržbu šifrované databáze po záloze",
            scope=ActionScope.GLOBAL,
            default_shortcut=None,
            announcement_template="Údržba databáze",
        ),
        Action(
            action_id="tools.settings",
            name_cs="Předvolby a nastavení...",
            description_cs="Zobrazit globální nastavení programu",
            scope=ActionScope.GLOBAL,
            default_shortcut="Ctrl+,",
            announcement_template="Nastavení aplikace",
        ),
        # Help / Nápověda
        Action(
            action_id="help.shortcuts",
            name_cs="Přehled aktivních klávesových zkratek",
            description_cs="Zobrazit nápovědu ke klávesovým zkratkám",
            scope=ActionScope.GLOBAL,
            default_shortcut="F1",
            announcement_template="Přehled klávesových zkratek",
        ),
        Action(
            action_id="help.audio_test",
            name_cs="Test odečítače a zvuku...",
            description_cs="Otestovat podporu odečítače a zvukový výstup",
            scope=ActionScope.GLOBAL,
            default_shortcut=None,
            announcement_template="Test odečítače",
        ),
        Action(
            action_id="help.event_log",
            name_cs="Záznam diagnostických událostí...",
            description_cs="Zobrazit bezpečný protokol událostí",
            scope=ActionScope.GLOBAL,
            default_shortcut=None,
            announcement_template="Protokol událostí",
        ),
        Action(
            action_id="help.about",
            name_cs="O aplikaci EasyMail...",
            description_cs="Informace o verzi, autorovi a licenci programu",
            scope=ActionScope.GLOBAL,
            default_shortcut=None,
            announcement_template="O aplikaci EasyMail",
        ),
    ]


class ActionRegistry:
    """Central registry of actions, shortcuts and availability."""

    def __init__(self, actions: Optional[List[Action]] = None):
        self._actions: Dict[str, Action] = {}
        for action in (actions or create_default_actions()):
            self.register(action)
        self.validate()

    def register(self, action: Action) -> None:
        if action.current_shortcut is None:
            action.current_shortcut = action.default_shortcut
        self._actions[action.action_id] = action

    def get(self, action_id: str) -> Optional[Action]:
        return self._actions.get(action_id)

    def all_actions(self) -> List[Action]:
        return list(self._actions.values())

    def validate(self) -> None:
        """Validate registry consistency: no duplicate IDs, no conflicting shortcuts."""
        seen_ids: Set[str] = set()
        for action_id, action in self._actions.items():
            if action_id in seen_ids:
                raise ValueError(f"Duplicate action_id in registry: {action_id}")
            seen_ids.add(action_id)

        # Check for shortcut collisions within the same or overlapping scopes
        # GLOBAL overlaps with all other scopes.
        active_shortcuts: Dict[str, List[Action]] = {}
        for action in self._actions.values():
            if not action.is_enabled or not action.current_shortcut:
                continue
            sc = action.current_shortcut.upper()
            active_shortcuts.setdefault(sc, []).append(action)

        for sc, acts in active_shortcuts.items():
            if len(acts) <= 1:
                continue
            # Multiple actions with same shortcut: check if scopes collide
            for i, a1 in enumerate(acts):
                for a2 in acts[i + 1:]:
                    if (
                        a1.scope == a2.scope
                        or a1.scope == ActionScope.GLOBAL
                        or a2.scope == ActionScope.GLOBAL
                    ):
                        raise ValueError(
                            f"Shortcut collision on '{sc}' between action '{a1.action_id}' "
                            f"({a1.scope}) and '{a2.action_id}' ({a2.scope})"
                        )


_DEFAULT_REGISTRY: Optional[ActionRegistry] = None


def get_default_registry() -> ActionRegistry:
    global _DEFAULT_REGISTRY
    if _DEFAULT_REGISTRY is None:
        _DEFAULT_REGISTRY = ActionRegistry()
    return _DEFAULT_REGISTRY
