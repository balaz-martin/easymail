# Protokol testu na Linuxu (skutečný hardware)

Kontrolní seznam pro první a každý další test EasyMailu na skutečném počítači s
Linuxem. Instalace a spuštění: [linux.md](linux.md). Specifikace §11 a §18
požaduje u testu přístupnosti zapsat systém, verzi odečítače, verzi
wxPythonu/wxWidgets, očekávané a skutečné chování. Zkopírujte tento soubor
(např. `docs/test-runs/2026-11-fedora43.md`) a vyplňte ho.

U každého bodu zapište **OK**, **CHYBA** (s popisem a číslem issue), nebo
**NETESTOVÁNO** (s důvodem). Chyba, která znemožní dokončit hlavní úkon
(čtení, psaní, odeslání, správa účtu), blokuje vydání.

**Pro test používejte jen testovací poštovní účet** nebo místní GreenMail, nikdy
svou hlavní schránku. Spouštějte s oddělenými daty:
`scripts/linux-run.sh --data ~/.easymail-test`.

## Záznam o prostředí

| | |
|---|---|
| Datum, kdo testoval | |
| Počítač (model, CPU, RAM) | |
| Distribuce a verze (`cat /etc/os-release`) | |
| Jádro (`uname -r`) | |
| Prostředí a sezení (GNOME/KDE, Wayland/X11: `echo $XDG_SESSION_TYPE`) | |
| Commit EasyMailu (`git rev-parse --short HEAD`) | |
| Rust (`rustc --version`) | |
| Python (`.venv-linux/bin/python --version`) | |
| wxPython (`.venv-linux/bin/python -c "import wx; print(wx.version())"`) | |
| wxPython z distribuce, nebo `--wx-source` | |
| Secret Service (GNOME Keyring / KWallet, verze) | |
| Orca (`orca --version`) | |
| Braillský řádek (model, připojení, verze BRLTTY) | |
| Poštovní server pro test (poskytovatel, IMAP/POP3, TLS/STARTTLS) | |

## A. Instalace a sestavení

| # | Krok | Očekávané | Výsledek |
|---|---|---|---|
| A1 | `git clone`, `scripts/linux-setup.sh` | skončí „Setup done.“; žádný nainstalovaný balíček nehlásí chybu | |
| A2 | Doba prvního sestavení | zapsat minuty | |
| A3 | `scripts/linux-run.sh --check` | žádné `[FAIL]`; zapsat všechna `[WARN]` | |
| A4 | Druhé spuštění `scripts/linux-setup.sh` | projde znovu bez chyby (opakovatelné) | |

## B. Automatické testy

| # | Krok | Očekávané | Výsledek |
|---|---|---|---|
| B1 | `scripts/linux-test.sh` (z terminálu na ploše) | souhrn: vše `OK`; `Secret Service` nesmí být `SKIPPED` | |
| B2 | Počet testů pytest (řádek „passed“) | zapsat; selhání přiložit z `target/linux-test/pytest.log` | |
| B3 | `GreenMail integration` | `OK` | |

Při chybě přiložte souhrn a log kroku z `target/linux-test/`.

## C. První spuštění

| # | Krok | Očekávané | Výsledek |
|---|---|---|---|
| C1 | `scripts/linux-run.sh --data ~/.easymail-test` | okno se otevře do 5 s; otevře se průvodce účtem | |
| C2 | Klíčenka zamčená (Hesla a klíče → zamknout „Přihlášení“), spustit | systém požádá o odemčení; po odemčení EasyMail pokračuje | |
| C3 | Secret Service nedostupná (např. přes SSH bez sezení, `ssh -X`) | česká chybová zpráva o nedostupném úložišti; žádný soubor s heslem ani klíčem v `~/.easymail-test` | |
| C4 | `secret-tool search service EasyMail` po prvním spuštění | existuje `easymail:vault:master_key` | |
| C5 | `ls -la ~/.easymail-test` | `easymail.db`, `logs/`; žádný soubor s heslem v čitelné podobě | |
| C6 | `head -c 16 ~/.easymail-test/easymail.db | xxd` | nezačíná „SQLite format 3“ (databáze je šifrovaná) | |

## D. Účet a synchronizace

| # | Krok | Očekávané | Výsledek |
|---|---|---|---|
| D1 | Průvodce: IMAP účet s heslem nebo heslem aplikace, TLS | ověření projde, složky se načtou | |
| D2 | F5 Odeslat a přijmout vše | zprávy se stáhnou; průběh a výsledek ohlášeny ve stavovém řádku | |
| D3 | Složka s mnoha zprávami (tisíce) | seznam se otevře hned, další zprávy se dočítají; GUI nezamrzá | |
| D4 | Změna na jiném zařízení (přečteno, hvězdička, smazání), F5 | změna se projeví | |
| D5 | Server s neplatným certifikátem (např. jiný název hostitele) | spojení odmítnuto, srozumitelná chyba, heslo neodesláno | |
| D6 | POP3 účet (pokud je k dispozici) | zprávy se stáhnou a **zůstanou na serveru** | |
| D7 | Nešifrované spojení (GreenMail IMAP 3143 / SMTP 3025) | varovný dialog před uložením; bez potvrzení se účet neuloží | |
| D8 | Správa účtů: úprava a odebrání účtu | po odebrání zmizí i položka účtu v klíčence (`secret-tool search service EasyMail`) | |

## E. Práce se zprávami

| # | Krok | Očekávané | Výsledek |
|---|---|---|---|
| E1 | Ctrl+1 / Ctrl+2 / Ctrl+3 | fokus: strom složek / seznam zpráv / náhled | |
| E2 | Otevření zprávy (Enter), F8 náhled | text zprávy čitelný, prostý text; vzdálený obsah se nenačte | |
| E3 | Ctrl+Shift+M přečteno/nepřečteno, hvězdička | stav se změní i na serveru | |
| E4 | Ctrl+Shift+V přesun, Ctrl+Shift+Y kopie | zpráva je v cílové složce, i na serveru | |
| E5 | Delete (do koše), Shift+Delete (trvale, s potvrzením) | jen vybraná zpráva; ostatní nedotčené | |
| E6 | Alt+1 přílohy: uložit přílohu | soubor uložen; před otevřením spustitelného souboru varování | |
| E7 | Alt+2 odkazy: odkaz s jiným cílem než textem | zobrazí skutečný cíl a vysvětlení; prohlížeč se otevře přes `xdg-open` | |
| E8 | Ctrl+U zdroj zprávy | hlavičky a zdroj zobrazeny | |
| E9 | Ctrl+Shift+F hledání ve všech zprávách, Ctrl+K rychlý filtr | nalezne podle předmětu, odesílatele i textu (česká diakritika) | |
| E10 | Nová složka, přejmenování (F2), smazání | změny i na serveru | |
| E11 | Ctrl+P tisk | dialog tisku GTK; tisk nebo PDF proběhne | |
| E12 | Ctrl+O otevřít `.eml`, Ctrl+Shift+S uložit jako | funguje | |

## F. Psaní a odeslání

| # | Krok | Očekávané | Výsledek |
|---|---|---|---|
| F1 | Ctrl+N, vyplnit, Ctrl+Shift+A příloha, Ctrl+Enter | zpráva odeslána, je v Odeslaných | |
| F2 | Zrušit odeslání v okně pro zrušení | zpráva se neodešle, zůstane jako koncept | |
| F3 | Ctrl+S koncept, zavřít, znovu otevřít | koncept zachován | |
| F4 | Ctrl+R, Ctrl+Shift+R, Ctrl+L | správní příjemci a citace | |
| F5 | Odeslání bez sítě (vypnout Wi-Fi) | zpráva čeká v k odeslání; po připojení odejde (Ctrl+M) | |
| F6 | Přerušení spojení během odesílání | stav „doručení nejisté“; **nikdy se automaticky neodešle znovu** | |
| F7 | Ukončení aplikace s rozepsanou zprávou | dotaz na uložení; nic se neztratí | |
| F8 | Ctrl+Q s rozepsanou zprávou, v dotazu „Pokračovat v úpravách“ | EasyMail běží dál, editor je vpředu; bez rozepsané zprávy Ctrl+Q aplikaci ukončí | |

## G. Offline a odolnost

| # | Krok | Očekávané | Výsledek |
|---|---|---|---|
| G1 | Pracovat offline, číst uložené zprávy | čitelné; změny čekají | |
| G2 | Změny offline, pak online | změny se provedou, konflikty ohlášeny | |
| G3 | Uspání a probuzení notebooku | EasyMail se znovu připojí, bez pádu | |
| G4 | Ukončení `kill -9` za běhu synchronizace, nové spuštění | databáze se otevře, žádná ztráta uložených zpráv | |
| G5 | Restart počítače, nové přihlášení, spuštění | data i účty zůstaly; klíčenka se odemkla přihlášením | |

## H. Nástroje

| # | Krok | Očekávané | Výsledek |
|---|---|---|---|
| H1 | Pravidla zpráv: přesun podle odesílatele | nová pošta se přesune | |
| H2 | Nástroje → Údržba a optimalizace databáze | ověřená záloha v `~/.easymail-test/backups/` | |
| H3 | Obnova zálohy (s restartem) | aplikace se restartuje, data odpovídají záloze | |
| H4 | Import a export | funguje | |
| H5 | Kontakty a adresář (Ctrl+Shift+O) | přidání, doplňování adres při psaní | |
| H6 | Správce klávesových zkratek (Ctrl+Alt+K) | změna zkratky platí; jednopísmenné zkratky ve výchozím stavu vypnuté | |
| H7 | Nastavení (Ctrl+,): zvuky | zvuk nové pošty přes `canberra-gtk-play` nebo pípnutí | |
| H8 | Nápověda → Test odečítače a zvuku | Orca přečte testovací hlášení; zvuk zazní | |
| H9 | Nápověda → Diagnostické informace | text bez hesel, adres a obsahu zpráv | |
| H10 | `~/.easymail-test/logs/easymail.log` | žádná hesla, tokeny, předměty, těla ani adresy | |

## I. Přístupnost (Orca, klávesnice, braillský řádek)

Proveďte s běžící Orcou a pokud možno i s braillským řádkem. U každé chyby
zapište: kde (okno, prvek), co Orca řekla, co měla říct.

| # | Krok | Očekávané | Výsledek |
|---|---|---|---|
| I1 | Celá aplikace jen klávesnicí | každý prvek dosažitelný Tabem, logické pořadí, fokus nikde neuvízne | |
| I2 | Průvodce účtem: každé pole | Orca čte **popisek** pole (např. „E-mailová adresa“), ne jen „textové pole“ | |
| I3 | Hlavní okno: strom složek | název stromu, název složky, počet nepřečtených, rozbalení | |
| I4 | Seznam zpráv: pohyb šipkami | název seznamu podle složky; řádek čten ve zvoleném pořadí sloupců; stav slovy („Nepřečteno, s hvězdičkou, s přílohou“) | |
| I5 | Náhled a okno zprávy | text zprávy čitelný po řádcích a znacích (Orca: čtení textu, ne jen celek) | |
| I6 | Editor zprávy | popisky Komu, Kopie, Skrytá kopie, Předmět, Text; ohlášení přidání přílohy | |
| I7 | Menu (F10 / Alt) | všechny položky čteny s klávesovou zkratkou; zaškrtávací a přepínací stav ohlášen | |
| I7a | Levý Alt sám (stisk a puštění) | otevře se nabídka Soubor, Orca ji přečte s první položkou; pravý Alt (AltGr) ani Alt+písmeno nic navíc nedělá; nastavení je na konci nabídky Úpravy | |
| I8 | Dialogy (Nastavení, Pravidla, Správa účtů, Přesun do složky, Hledání) | název dialogu, popisky všech prvků, výchozí tlačítko, Escape zavře | |
| I9 | Chybové a potvrzovací dialogy | Orca přečte celý text dialogu automaticky | |
| I10 | Ohlášení na pozadí (nová pošta, odesláno, chyba synchronizace) | Orca je přečte bez přesunu fokusu | |
| I11 | Kompaktní zobrazení pro braillský řádek | řádek zprávy se vejde na řádek; čitelné zkratky | |
| I12 | Braillský řádek: seznam, text zprávy, editor | obsah a poloha kurzoru odpovídají; posun řádku funguje | |
| I13 | Velké písmo / vysoký kontrast systému | text se zvětší; nic se neořízne; stav není jen barvou | |
| I14 | Wayland vs. X11 (`GDK_BACKEND=x11`) | zapsat, zda se chování Orcy liší | |

## J. Úklid po testu

| # | Krok | Očekávané | Výsledek |
|---|---|---|---|
| J1 | `EASYMAIL_DATA_DIR=~/.easymail-test .venv-linux/bin/python -m easymail --remove-local-data; echo $?` | `0`; složka bez databáze, záloh a logů | |
| J2 | `secret-tool search --all service EasyMail` | nic nenalezeno | |

## Shrnutí

| | |
|---|---|
| Blokující chyby (čísla issues) | |
| Ostatní chyby | |
| Netestováno a proč | |
| Celkové hodnocení | |
