"""Versioned application settings (§16, §27.4, §28).

Every setting has a category, label, description, default and whether a
restart is needed. Values are stored in the encrypted database through the
core (`get_settings` / `save_settings`); secrets never go here. Locked
settings (§28: remote content blocked, permanent-delete confirmation, no
message-content logging) are shown but cannot be changed.
"""

from dataclasses import dataclass
import json
from typing import Any, Dict, List, Optional, Tuple

SCHEMA_VERSION = 1


@dataclass(frozen=True)
class Setting:
    key: str
    category: str
    label: str
    description: str
    default: Any
    kind: str = "bool"  # bool | int | choice | text
    minimum: int = 0
    maximum: int = 0
    choices: Tuple[Tuple[str, str], ...] = ()
    restart: bool = False
    locked: bool = False
    # Changing it weakens protection: needs an explicit confirmation (§27.4).
    sensitive: bool = False


CATEGORIES = [
    ("general", "Obecné"),
    ("display", "Zobrazení"),
    ("appearance", "Vzhled a čitelnost"),
    ("accessibility", "Přístupnost"),
    ("sync", "Synchronizace"),
    ("security", "Soukromí a zabezpečení"),
    ("composer", "Vytváření zpráv"),
    ("storage", "Úložiště"),
]

SETTINGS: List[Setting] = [
    Setting("general.language", "general", "Jazyk aplikace",
            "Jazyk uživatelského rozhraní. Další jazyky zatím nejsou k dispozici.",
            "cs-CZ", kind="choice", choices=(("cs-CZ", "Čeština (cs-CZ)"),), restart=True),
    Setting("general.confirm_permanent_delete", "general", "Potvrzovat trvalé smazání",
            "Před trvalým smazáním zprávy se vždy zobrazí potvrzení. Nelze vypnout.", True, locked=True),
    Setting("general.new_mail_sound", "general", "Přehrát zvuk po stažení nové pošty",
            "Když synchronizace stáhne do Doručené pošty nové nepřečtené zprávy, ozve se zvuk (jednou za "
            "synchronizaci). První stažení schránky ani zprávy přečtené jinde zvuk nevydají.", True),
    Setting("general.new_mail_sound_kind", "general", "Zvuk nové pošty",
            "Systémový zvuk „Nová pošta“ se nastavuje ve Windows (Nastavení, Systém, Zvuk, Další nastavení "
            "zvuku, Zvuky, Upozornění na novou poštu).", "mail", kind="choice",
            choices=(("mail", "Systémový zvuk Nová pošta"), ("notify", "Systémové upozornění"), ("beep", "Krátké pípnutí"))),
    Setting("display.show_preview", "display", "Zobrazit panel náhledu zprávy",
            "Panel náhledu vpravo od seznamu zpráv (F8). Bez náhledu otevře Enter zprávu v samostatném okně.", True),
    Setting("display.show_search", "display", "Zobrazit pole pro vyhledávání",
            "Pole Hledat ve zprávách nad seznamem zpráv. Skryté pole znovu zobrazí Úpravy, Hledat ve všech zprávách (Ctrl+Shift+F).", True),
    Setting("display.show_status_bar", "display", "Zobrazit stavový řádek",
            "Stavový řádek dole v okně s hlášeními o průběhu.", True),
    Setting("display.compact_braille", "display", "Kompaktní zobrazení pro braillský řádek",
            "Kratší texty v seznamu zpráv (jen jméno odesílatele, krátké datum). Stavy zpráv se nemění.", False),
    Setting("display.sort_key", "display", "Řadit seznam zpráv podle",
            "Řazení seznamu zpráv (Zobrazit, Seřadit podle); pamatuje se i po restartu.", "date", kind="choice",
            choices=(("date", "Data"), ("sender", "Odesílatele"), ("subject", "Předmětu"), ("size", "Velikosti"),
                     ("read", "Stavu přečtení"))),
    Setting("display.sort_descending", "display", "Řadit sestupně",
            "Zapnuto: nejnovější (největší, Z–A) nahoře. Vypnuto: vzestupně.", True),
    Setting("display.threads", "display", "Seskupovat do konverzací",
            "Zprávy jedné konverzace jsou v seznamu u sebe (Zobrazit, Seskupovat do konverzací).", False),
    Setting("display.list_columns", "display", "Sloupce seznamu zpráv",
            "Které sloupce seznam zpráv ukazuje a v jakém pořadí; v tomto pořadí čte řádek i čtečka "
            "obrazovky. Nastavuje se v místní nabídce seznamu, Sloupce, nebo v Zobrazit, Sloupce seznamu zpráv.",
            ["status", "sender", "subject", "date", "size"], kind="columns"),
    Setting("display.mark_read_on_view", "display", "Označit zprávu jako přečtenou po zobrazení",
            "Zpráva vybraná v seznamu nebo otevřená v okně se označí jako přečtená (i na serveru). "
            "Vypnuto: jen ručně (Zpráva, Označit jako přečtené nebo nepřečtené).", True),
    Setting("display.mark_read_delay", "display", "Prodleva před označením jako přečtené (sekundy)",
            "Jak dlouho musí zpráva zůstat vybraná, než se označí jako přečtená. Při procházení "
            "seznamu šipkami se tak neoznačí zprávy, přes které jen přejdete. 0 znamená ihned.",
            3, kind="int", minimum=0, maximum=60),
    Setting("appearance.font_size", "appearance", "Velikost písma (body)",
            "Velikost písma ve všech oknech, seznamech, textu zpráv i v HTML zobrazení. 0 znamená jako "
            "v systému (Nastavení Windows, Usnadnění, Velikost textu).", 0, kind="int", minimum=0, maximum=36),
    Setting("appearance.bold_text", "appearance", "Tučné písmo",
            "Všechen text tučně, pro lepší čitelnost.", False),
    Setting("appearance.color_scheme", "appearance", "Barevné schéma",
            "Barvy textu a pozadí ve všech oknech. „Jako v systému“ ponechá barvy Windows, včetně jeho "
            "motivů s vysokým kontrastem. Ostatní schémata mají vysoký kontrast i bez nich.", "system",
            kind="choice", choices=(("system", "Jako v systému (i vysoký kontrast Windows)"),
                                    ("yellow_on_black", "Žlutá na černé"), ("white_on_black", "Bílá na černé"),
                                    ("black_on_white", "Černá na bílé"),
                                    ("blue_on_cream", "Tmavě modrá na světle žluté"))),
    Setting("appearance.large_buttons", "appearance", "Velká tlačítka",
            "Tlačítka ve všech oknech vyšší a širší, aby se snadno našla a trefila.", False),
    Setting("appearance.focus_highlight", "appearance", "Zvýraznit prvek s fokusem",
            "Ovládací prvek, ve kterém je kurzor (fokus), se výrazně obarví, takže je vždy vidět, kde jste.",
            False),
    Setting("accessibility.safe_single_letter", "accessibility", "Bezpečný režim jednopísmenných zkratek",
            "Je-li zapnuto, žádná jednopísmenná zkratka nefunguje, i když je ve správci zkratek povolená.", True),
    Setting("accessibility.announce_progress", "accessibility", "Hlásit průběh synchronizace",
            "Průběžné zprávy o stahování hlaviček ve stavovém řádku. Výsledek a chyby se hlásí vždy.", True),
    Setting("sync.interval_minutes", "sync", "Automatická synchronizace (minuty)",
            "Jak často se pošta synchronizuje na pozadí. 0 znamená jen při spuštění a ručně (F5).",
            15, kind="int", minimum=0, maximum=240),
    Setting("sync.idle", "sync", "Okamžitě zjišťovat novou poštu (IMAP IDLE)",
            "Server sám oznámí novou zprávu, smazání nebo změnu stavu v Doručené poště a aplikace hned "
            "synchronizuje, bez čekání na automatickou synchronizaci. Pro každý účet zůstane otevřené jedno "
            "spojení. Servery bez IDLE se synchronizují podle intervalu.", True),
    Setting("sync.prefetch_bodies", "sync", "Přednačítat obsah nových zpráv",
            "Stáhne obsah nově přijatých zpráv hned po synchronizaci, aby byl dostupný offline. "
            "Vypnuto: obsah se stahuje až při otevření zprávy.", False),
    Setting("sync.all_folders", "sync", "Synchronizovat všechny složky",
            "Kromě Doručené a Odeslané pošty stahuje na pozadí i ostatní složky (koš, nevyžádanou poštu, "
            "vlastní složky), vždy až po nich, aby byly dostupné hned i offline. U velkých schránek trvá první "
            "synchronizace výrazně déle a zabere víc místa na disku. Vypnuto: ostatní složky se stahují, až je otevřete.",
            False),
    Setting("sync.start_offline", "sync", "Spouštět v režimu offline",
            "Po spuštění aplikace se nepřipojuje k serverům, dokud režim offline nevypnete.", False),
    Setting("security.block_remote_content", "security", "Blokovat vzdálený obsah",
            "Vzdálené obrázky a jiný vzdálený obsah se nikdy nenačítají automaticky. Nelze vypnout.", True, locked=True),
    Setting("security.confirm_suspicious_links", "security", "Potvrzovat otevření podezřelých odkazů",
            "Před otevřením podezřelého odkazu se zobrazí varování s důvody a skutečným cílem.", True, sensitive=True),
    Setting("security.html_view", "security", "Zobrazovat zprávy v HTML (pokusná funkce)",
            "V okně čtení se zpráva s HTML ukáže jako stránka, po které se lze pohybovat režimem prohlížení "
            "odečítače (šipky, Tab, odkazy). HTML se před zobrazením čistí, skripty a obsah z internetu "
            "se nikdy nenačítají a každý odkaz projde kontrolou. Funkce neprošla nezávislým bezpečnostním "
            "auditem. Mezi prostým textem a HTML přepíná Ctrl+Shift+H.", False, sensitive=True),
    Setting("security.log_message_content", "security", "Zaznamenávat obsah zpráv do protokolu",
            "Předměty a těla zpráv se do protokolu nikdy nezapisují. Nelze zapnout.", False, locked=True),
    Setting("composer.default_account", "composer", "Výchozí účet odesílatele",
            "Účet předvybraný v nové zprávě. Prázdné: první účet.", "", kind="account"),
    Setting("composer.send_delay", "composer", "Prodleva odeslání pro zrušení (sekundy)",
            "Po tuto dobu lze odeslání zrušit příkazem Zpráva, Zrušit odeslání.", 5, kind="int", minimum=0, maximum=30),
    Setting("composer.autosave_seconds", "composer", "Automatické uložení konceptu (sekundy nečinnosti)",
            "Koncept se uloží po této době bez psaní.", 30, kind="int", minimum=10, maximum=300),
    Setting("composer.attachment_reminder", "composer", "Upozornit na zapomenutou přílohu",
            "Když text zmiňuje přílohu a žádná není připojena, zeptá se před odesláním. Jen doporučení.", True),
    Setting("composer.signatures", "composer", "Podpisy účtů",
            "Podpis se vloží pod text nové zprávy podle zvoleného účtu odesílatele.", {}, kind="signatures"),
    Setting("storage.backup_interval_days", "storage", "Automatická záloha (dny)",
            "Při spuštění aplikace se vytvoří šifrovaná záloha, je-li poslední starší než tento počet dní. "
            "0 znamená jen ručně (tlačítko Zálohovat nyní).", 7, kind="int", minimum=0, maximum=60),
    Setting("storage.backup_keep", "storage", "Uchovávat záloh",
            "Kolik nejnovějších automatických záloh se ponechá; starší se po nové záloze smažou. "
            "Kopie uložené před obnovou se nemažou.", 5, kind="int", minimum=1, maximum=30),
]

BY_KEY: Dict[str, Setting] = {s.key: s for s in SETTINGS}


def defaults() -> Dict[str, Any]:
    return {s.key: (dict(s.default) if isinstance(s.default, dict) else
                    list(s.default) if isinstance(s.default, list) else s.default) for s in SETTINGS}


def validate(key: str, value: Any) -> Any:
    """Coerce a stored or entered value; invalid values fall back to the default."""
    spec = BY_KEY[key]
    if spec.locked:
        return spec.default
    try:
        if spec.kind == "bool":
            return bool(value)
        if spec.kind == "int":
            return max(spec.minimum, min(spec.maximum, int(value)))
        if spec.kind == "choice":
            return value if value in {c for c, _ in spec.choices} else spec.default
        if spec.kind == "signatures":
            return {str(k): str(v) for k, v in dict(value).items()}
        if spec.kind == "columns":
            from easymail.ui.columns_dialog import normalize_columns  # pure helper, no wx state

            return normalize_columns([str(v) for v in value] if isinstance(value, list) else [])
        return str(value)
    except (TypeError, ValueError):
        return spec.default


class Settings:
    """Current settings with defaults; persisted through the core."""

    def __init__(self, values: Optional[Dict[str, Any]] = None):
        self.values = defaults()
        self.extra: Dict[str, Any] = {}
        for k, v in (values or {}).items():
            if k == "schema_version":
                continue
            if k in BY_KEY:
                self.values[k] = validate(k, v)
            else:
                self.extra[k] = v  # unknown keys of newer versions are kept

    def get(self, key: str) -> Any:
        return self.values[key]

    def to_json(self) -> str:
        return json.dumps({"schema_version": SCHEMA_VERSION, **self.extra, **self.values}, ensure_ascii=False)

    @classmethod
    def load(cls, core: Any) -> "Settings":
        if core is None or not hasattr(core, "get_settings"):
            return cls()
        try:
            data = json.loads(core.get_settings())
        except Exception:
            return cls()
        return cls(data if isinstance(data, dict) else {})

    def save(self, core: Any) -> None:
        """Raises when the core cannot store the settings."""
        core.save_settings(self.to_json())

    def changed_keys(self, other: "Settings") -> List[str]:
        return [k for k in self.values if self.values[k] != other.values[k]]


# --- shortcuts ------------------------------------------------------------

def keybinding_rows(registry: Any) -> List[Dict[str, Any]]:
    """Overrides that differ from the defaults (stored in `keybindings`)."""
    rows = []
    for a in registry.all_actions():
        if a.current_shortcut != a.default_shortcut or not a.is_enabled:
            rows.append({"action_id": a.action_id, "scope": a.scope.value, "key_combination": a.current_shortcut or "",
                         "is_enabled": a.is_enabled, "is_override": True})
        if a.single_letter and a.single_letter_enabled:
            rows.append({"action_id": f"{a.action_id}#letter", "scope": a.scope.value,
                         "key_combination": a.single_letter, "is_enabled": True, "is_override": True})
    return rows


def apply_keybindings(registry: Any, rows: List[Dict[str, Any]]) -> None:
    """Apply stored overrides to the registry; unknown actions are ignored."""
    for row in rows:
        action_id = str(row.get("action_id") or "")
        if action_id.endswith("#letter"):
            action = registry.get(action_id[: -len("#letter")])
            if action and action.single_letter:
                action.single_letter_enabled = bool(row.get("is_enabled"))
            continue
        action = registry.get(action_id)
        if action:
            action.current_shortcut = row.get("key_combination") or None
            action.is_enabled = bool(row.get("is_enabled", True))


def load_keybindings(core: Any, registry: Any) -> None:
    if core is None or not hasattr(core, "get_keybindings"):
        return
    try:
        rows = json.loads(core.get_keybindings())
    except Exception:
        return
    if isinstance(rows, list):
        apply_keybindings(registry, rows)
