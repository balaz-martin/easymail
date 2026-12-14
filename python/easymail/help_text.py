"""Uživatelská příručka EasyMail (Nápověda, Uživatelská příručka).

Kapitoly jsou prostý text, aby se daly pohodlně číst odečítačem obrazovky i na
braillském řádku. Zápis ``[id.akce]`` se při zobrazení nahradí názvem akce
a její aktuální klávesovou zkratkou z registru akcí, takže příručka vždy
odpovídá zkratkám, které má uživatel skutečně nastavené (§11, §26.6).
Řádky jednoho odstavce se při zobrazení spojí do jednoho (braillský řádek).
"""

import re
from typing import Any, List, Optional, Tuple

CHAPTERS: List[Tuple[str, str]] = [
    ("Úvod a rozvržení okna", """\
EasyMail je poštovní program navržený pro ovládání z klávesnice, s odečítači
obrazovky (NVDA, JAWS, Předčítání, Orca) a s braillskými řádky.

Hlavní okno má tři části:
- strom složek vlevo (účty a jejich složky): [view.focus_folders];
- seznam zpráv otevřené složky: [view.focus_messages];
- náhled s textem vybrané zprávy: [view.focus_preview].

Mezi částmi se přesouváte uvedenými zkratkami nebo klávesou Tab. Ve stromu
složek Enter otevře složku a přesune vás rovnou do seznamu zpráv. Šipky vlevo
a vpravo sbalí a rozbalí účet nebo složku s podsložkami.

Všechny příkazy najdete v nabídkách (levý Alt nebo F10). Zkratky, které právě
platí, ukáže příkaz [help.shortcuts]. Stavový řádek dole oznamuje průběh
a výsledek každé akce; odečítač ho čte automaticky. EasyMail ukončíte příkazem
[app.exit] v nabídce Soubor; rozepsanou zprávu vám předtím nabídne uložit.
"""),
    ("Účty", """\
Účty spravujete v nabídce Soubor, [tools.accounts].

Seznam.cz a jiné servery: zadáte adresu a heslo; servery se doplní samy.
Pokud máte u účtu zapnuté dvoufázové ověření, použijte heslo pro aplikace.

Gmail a Microsoft 365 / Outlook.com: přihlášení proběhne ve výchozím
prohlížeči (OAuth). EasyMail vaše heslo nikdy nevidí. Když přihlášení vyprší,
aplikace oznámí, že je potřeba se přihlásit znovu (Správa účtů, Přihlásit znovu).

Gmail zatím jen pro testery: Google aplikaci EasyMail ještě neověřil. Přihlásit
se mohou jen účty Google, které vydavatel EasyMail zařadil mezi testery
(nejvýše 100). Sami se mezi testery zařadit nemůžete: adresu přidává jen
vydavatel EasyMail (Martin Baláž). Pokud Google napíše „Přístup zablokován“
nebo „Chyba 403: access_denied“, požádejte o přidání své adresy Gmail na stránce
github.com/balaz-martin/easymail/issues. Požadavek i adresa v něm jsou
veřejně viditelné. Po přidání se stačí přihlásit znovu, EasyMail není třeba
přeinstalovat.

V prohlížeči se zobrazí stránka „Google tuto aplikaci neověřil“; zvolte
Pokračovat a na stránce s oprávněními zaškrtněte přístup ke Gmailu.
Google v tomto režimu ukončí přihlášení po 7 dnech, pak se přihlaste znovu.

Gmail s heslem pro aplikace: když mezi testery nejste nebo se nechcete
přihlašovat každý týden, zvolte v průvodci „Gmail nebo Google Workspace
s heslem pro aplikace“. Potřebujete zapnuté dvoufázové ověření v účtu Google;
heslo pro aplikace vytvoříte na stránce myaccount.google.com/apppasswords.
Běžné heslo k účtu Google Gmail nepřijme. Heslo pro aplikace platí, dokud ho
na stejné stránce neodvoláte. Ve firemním účtu Google Workspace ho může
správce zakázat. Způsob přihlášení u přidaného účtu změnit nejde: účet
odeberte a přidejte znovu.

Jiný poskytovatel (vlastní nastavení): vyberete typ příchozího serveru IMAP
(doporučeno) nebo POP3, adresy a porty serverů a zabezpečení. U POP3 se stahuje
jen Doručená pošta a zprávy zůstávají na serveru; mazání a příznaky se týkají
jen kopie v EasyMail a složky na serveru nejsou.

Zabezpečení „Bez šifrování“ je jen pro testování starého serveru ve vlastní
místní síti a nedoporučujeme ho: heslo i zprávy jdou sítí jako čitelný text.
EasyMail se před jeho použitím zeptá a bez vašeho potvrzení se nešifrovaně
nepřipojí nikdy, ani když šifrované spojení selže.

Jméno odesílatele, které zadáte u účtu, vidí jen příjemci vašich zpráv; ve
stromu složek je účet uveden svou e-mailovou adresou.

Hesla a přihlašovací klíče jsou uložené v úložišti pověření systému
(ve Windows Správce pověření), nikdy v souborech aplikace.
"""),
    ("Čtení pošty", """\
Vyberte zprávu v seznamu; její text se zobrazí v náhledu. Enter otevře zprávu
v samostatném okně. Náhled skryjete nebo zobrazíte příkazem [view.toggle_preview].

Stav zprávy je v seznamu vždy vypsaný slovy: Přečteno nebo Nepřečteno,
případně „s hvězdičkou“ a „s přílohou“.

Zpráva se označí jako přečtená, když na ní chvíli zůstanete (výchozí prodleva
3 sekundy, nastavitelná v Nastavení, Zobrazení) nebo když ji otevřete Enterem.

Příkazy pro otevřenou nebo vybranou zprávu:
- [msg.mark_read];
- [msg.toggle_star];
- [view.extract_attachments];
- [view.extract_links] (text odkazu i skutečný cíl);
- [view.raw_source];
- [edit.find_in_msg], dále [edit.find_next].
"""),
    ("Psaní a odesílání", """\
Nová zpráva a odpovědi:
- [msg.new];
- [msg.reply];
- [msg.reply_all];
- [msg.forward].

V okně zprávy:
- [composer.send];
- [composer.save_draft];
- [composer.attach];
- [composer.toggle_bcc].

Při psaní adresy se nabízejí kontakty z adresáře.

Odeslaná zpráva nejdřív několik sekund čeká ve frontě K odeslání; během té
doby ji zrušíte příkazem [msg.undo_send]. Zprávy napsané bez připojení počkají
ve frontě a odešlou se, jakmile budete online; hned je odešle příkaz
[sync.outbox].

Pokud spojení spadne přesně při odesílání, zpráva dostane stav „Doručení
neznámé“ a nikdy se neodešle znovu sama: EasyMail nabídne kontrolu ve složce
Odeslaná pošta, nebo opakované odeslání až po vašem potvrzení.
"""),
    ("Složky", """\
Každý účet má Doručenou poštu, Odeslanou poštu, Koncepty, K odeslání, Koš
a Nevyžádanou poštu; pod nimi jsou vaše vlastní složky ze serveru.

Práce se složkami (také v místní nabídce stromu, klávesa kontextové nabídky
nebo Shift+F10):
- [folder.new];
- [folder.rename];
- [folder.delete];
- [folder.properties].

Speciální složky a složky s podsložkami přejmenovat ani smazat nelze. Před
smazáním se aplikace zeptá a uvede, kolik zpráv složka na serveru obsahuje.

Práce se zprávami:
- [msg.move];
- [msg.copy];
- [msg.delete];
- [msg.delete_permanent], vždy po potvrzení;
- [msg.mark_spam];
- [msg.not_spam] vrátí omylem označenou zprávu do Doručené pošty.

Koš vysypete v nabídce Nástroje, [tools.empty_trash].
"""),
    ("Seznam zpráv: řazení, sloupce, konverzace", """\
Řazení je v nabídce Zobrazit, Seřadit podle, například [view.sort_date].
Směr řazení přepne příkaz [view.sort_descending], zprávy jedné konverzace
seskupí příkaz [view.toggle_threads].

Které sloupce seznam ukazuje a v jakém pořadí je čte odečítač, nastavíte
v místní nabídce seznamu zpráv (Shift+F10), podnabídka Sloupce, nebo
v nabídce Zobrazit, [view.list_columns]. Na výběr jsou Stav, Příloha, Od,
Komu, Předmět, Datum a Velikost. Sloupec Příloha říká „s přílohou“ a u zpráv
bez přílohy je prázdný; dáte-li ho na první místo, odečítač ohlásí přílohu
jako první.

Pro braillský řádek zkrátí řádky na jméno odesílatele a krátké datum
příkaz [view.compact_braille].

Řazení, konverzace, sloupce, náhled, pole hledání, stavový řádek a kompaktní
zobrazení si aplikace pamatuje i po restartu. Filtr (Jen nepřečtené a podobně)
se záměrně nepamatuje, aby po spuštění nebyla část pošty skrytá.
"""),
    ("Hledání a filtry", """\
Pole Hledat ve zprávách je nad seznamem zpráv; přejdete do něj příkazem
[edit.search_messages]. Hledá se při psaní: po krátké pauze se seznam omezí
na odpovídající zprávy a kurzor zůstává v poli. Enter přejde na výsledky.
Smazání textu nebo Escape ukáže znovu celou složku. Hledá se v předmětu,
odesílateli a v uložených textech zpráv; stavový řádek uvede, u kolika zpráv
text ještě uložený není.

Pole skryjete v nabídce Zobrazit, [view.toggle_search]; zkratka hledání ho
znovu zobrazí.

Filtry jsou v nabídce Zobrazit, Filtr: všechny zprávy, jen nepřečtené, jen
s hvězdičkou, jen s přílohami. Rychlé filtrování podle předmětu a odesílatele:
[edit.quick_filter].
"""),
    ("Synchronizace a práce offline", """\
Příkaz [sync.all] stáhne novou poštu všech účtů a odešle frontu. Na pozadí se
pošta synchronizuje automaticky podle intervalu v Nastavení, Synchronizace.

Okamžité oznámení nové pošty: Gmail a další servery s IMAP IDLE samy oznámí
novou zprávu do několika sekund. Servery bez IDLE (například Seznam.cz) se
aplikace ptá jednou za minutu. Funkci lze vypnout v Nastavení, Synchronizace.
Po stažení nové pošty se ozve zvuk (Nastavení, Obecné).

Hlídá se Doručená pošta. Zpráva, kterou server rovnou uloží do Nevyžádané
pošty, se v Doručené neobjeví a zvuk nezazní; rozhoduje o tom filtr nevyžádané
pošty na serveru, ne EasyMail.

Stahují se Doručená a Odeslaná pošta a složka, kterou otevřete. Volba
„Synchronizovat všechny složky“ stáhne i ostatní (první synchronizace pak trvá
déle).

Práce offline (nabídka Soubor, [app.offline_toggle]): stažené zprávy můžete
číst a psát nové; změny stavu (přečteno, hvězdička) počkají na připojení. Po
připojení se použijí, jen pokud je mezitím nezměnilo jiné zařízení; zprávy,
které jinde smazali, aplikace vyjmenuje.
"""),
    ("Bezpečnost", """\
Zprávy se zobrazují jako prostý text. Vzdálené obrázky a jiný obsah
z internetu se nikdy nenačítají automaticky.

Odkazy: příkaz [view.extract_links] ukazuje text odkazu i skutečný cíl.
U podezřelých odkazů (jiný cíl, než říká text, adresa IP, podobně vypadající
doména) se před otevřením zobrazí varování s důvody.

Ověření odesílatele: u stažené zprávy aplikace uvede, zda doména odesílatele
zprávu potvrdila (SPF, DKIM, DMARC), podle výsledku, který zapsal server vašeho
poskytovatele. „Odesílatel ověřen“ znamená jen to, že zpráva opravdu pochází
z dané domény; neznamená, že je zpráva bezpečná, ani kdo ji napsal. Při
selhání ověření aplikace varuje: adresa odesílatele může být podvržená.

Pokusné HTML zobrazení (vypnuté ve výchozím stavu): zapnete ho v nabídce
Zobrazit, [view.html_mode], nebo v Nastavení, Soukromí a zabezpečení. Zpráva
s HTML se pak v okně čtení (Enter) ukáže jako stránka, po které se pohybujete
režimem prohlížení odečítače: šipkami, Tabem a klávesami pro odkazy. HTML se
před zobrazením čistí, skripty a obsah z internetu se nikdy nenačítají a každý
odkaz projde stejnou kontrolou jako seznam odkazů. Mezi HTML a prostým textem
přepíná [view.toggle_html]. Funkce neprošla nezávislým bezpečnostním auditem.

Přílohy se ukládají jen na místo, které zvolíte; spustitelné soubory aplikace
sama neotevírá.

Místní data (zprávy, kontakty, nastavení) jsou v šifrované databázi; klíč je
v úložišti pověření systému.
"""),
    ("Pravidla zpráv", """\
Pravidla automaticky zpracují novou poštu v Doručené poště: přesunou zprávu
do složky, označí ji jako přečtenou nebo jí dají hvězdičku. Spravujete je
v nabídce Nástroje, [tools.rules]. Pravidlo podle odesílatele vybrané zprávy
vytvoří příkaz [msg.rule_from_sender].

Pravidla se nespouštějí při prvním stažení schránky, jen na nově příchozí
poštu. Pokud cílová složka pravidla zmizí, aplikace na to upozorní a pravidlo
nepoužije.
"""),
    ("Kontakty, import a export", """\
Adresář otevřete v nabídce Nástroje, [tools.contacts]. Odesílatele vybrané
zprávy do něj přidá příkaz [msg.add_sender_contact].

V nabídce Soubor, [file.import_export]: export zpráv do EML nebo MBOX, import
z MBOX do zvolené složky na serveru, import a export kontaktů vCard. Uloženou
zprávu otevřete příkazem [file.open_eml], vybranou zprávu uložíte příkazem
[file.save_as].

Účty přenesete na jiný počítač exportem a importem nastavení účtů (také ve
Správě účtů, tlačítka Exportovat účty a Importovat účty). Soubor obsahuje
servery, porty, zabezpečení a přihlašovací jména, nikdy hesla ani přihlašovací
tokeny. Před importem se zobrazí náhled: nové účty jsou vybrané, existující účet
s jiným nastavením se změní, jen když ho zaškrtnete a potvrdíte. Heslo můžete
zadat hned, nebo později ve Správě účtů tlačítkem Upravit; účty Gmail
a Microsoft 365 s přihlášením v prohlížeči se znovu přihlásí tlačítkem
Přihlásit znovu.
"""),
    ("Nastavení a klávesové zkratky", """\
Nastavení otevřete v nabídce {settings_menu}, [tools.settings]. Kategorie: Obecné,
Zobrazení, Vzhled a čitelnost, Přístupnost, Synchronizace, Soukromí
a zabezpečení, Vytváření zpráv, Úložiště.

Vzhled a čitelnost (pro slabozraké): velikost písma (0 znamená jako
v systému), tučné písmo, barevné schéma s vysokým kontrastem (žlutá na černé,
bílá na černé, černá na bílé, tmavě modrá na světle žluté), velká tlačítka
a výrazné zvýraznění prvku, ve kterém je kurzor. Změna platí hned ve všech
oknech i v HTML zobrazení zpráv. Schéma „Jako v systému“ ponechá barvy
Windows, včetně jeho motivů s vysokým kontrastem.

Klávesové zkratky změníte v nabídce Nástroje, [tools.shortcuts].
Jednopísmenné zkratky jsou ve výchozím stavu vypnuté (bezpečný režim
v Nastavení, Přístupnost), aby nedošlo k nechtěné akci při psaní.

Zkratky platné v aktuálním místě ukáže příkaz [help.shortcuts].

Úložiště a zálohy (Nastavení, Úložiště): umístění dat a velikost databáze,
šifrované zálohy s tlačítky Zálohovat nyní, Obnovit vybranou zálohu a Smazat
vybranou zálohu. Automatická záloha se vytvoří při spuštění, je-li poslední
starší než nastavený počet dní; ponechá se nastavený počet nejnovějších záloh.
Obnova proběhne při spuštění aplikace a současná databáze se přitom uloží jako
záloha. Po ověření zálohy EasyMail nabídne restart, takže obnova proběhne hned;
jinak při příštím spuštění. Dokud k ní nedošlo, zrušíte ji tlačítkem Zrušit
naplánovanou obnovu. Zálohy obsahují jen místní data; pošta na serveru se nemění.

Zálohy v seznamu jsou šifrované klíčem tohoto počítače. Pro jiný disk, flash
disk nebo jiný počítač použijte Uložit zálohu do souboru: zadáte heslo zálohy
(nejméně 8 znaků, ne heslo k poště) a soubor se jím zašifruje. Obnovit ze
souboru ho pak obnoví i po přeinstalaci nebo na novém počítači; bez hesla
zálohy to nejde. Hesla k účtům záloha neobsahuje, k účtům se přihlásíte znovu.
"""),
    ("Řešení problémů", """\
Zpráva chybí v Doručené poště: podívejte se do Nevyžádané pošty; o tom, kam
zpráva dorazí, rozhoduje filtr serveru. Omylem zařazenou zprávu vrátíte
příkazem [msg.not_spam] (nabídka Zpráva). Ve webové poště poskytovatele si
můžete odesílatele přidat mezi důvěryhodné.

Pošta se nestahuje: zkontrolujte, že nepracujete offline (stavový řádek,
pole vpravo), a spusťte [sync.all]. Chyby přihlášení oznámí stavový řádek
a Správa účtů.

V nabídce Nápověda:
- [help.event_log] ukazuje, co aplikace dělala, bez obsahu zpráv a hesel;
- [help.diagnostics] připraví zprávu pro podporu, před uložením ji uvidíte
celou;
- [help.audio_test] vyzkouší odečítač a zvuk.
"""),
]

_MARK = re.compile(r"\[([a-z_]+\.[a-z_]+)\]")


def resolve(text: str, registry: Optional[Any]) -> str:
    """Replace ``[id.akce]`` with the action's name and its current shortcut."""

    def one(m: "re.Match[str]") -> str:
        action = registry.get(m.group(1)) if registry is not None else None
        if action is None:
            return m.group(0)
        name = action.name_cs.rstrip(".").rstrip()
        key = action.current_shortcut if action.is_enabled else None
        return f"{name} ({key})" if key else name

    return _MARK.sub(one, text)


def reflow(text: str) -> str:
    """One line per paragraph or list item (no breaks inside a sentence on a
    Braille display); paragraphs stay separated by an empty line."""
    out: List[str] = []
    for line in text.strip().split("\n"):
        line = line.strip()
        if not line:
            out.append("")
        elif line.startswith("- ") or not out or out[-1] == "":
            out.append(line)
        else:
            out[-1] += " " + line
    return "\n".join(out)


def chapters(registry: Optional[Any], platform: Optional[str] = None) -> List[Tuple[str, str]]:
    # The menu with Settings differs per platform (ADR 0015); imported here:
    # easymail.ui.menu needs wx, this module is plain text otherwise.
    from easymail.ui.menu import settings_menu_name

    menu = settings_menu_name(platform)
    return [(title, reflow(resolve(text.replace("{settings_menu}", menu), registry))) for title, text in CHAPTERS]
