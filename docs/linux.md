# EasyMail na Linuxu: instalace, spuštění a testování

Tento návod popisuje, jak EasyMail sestavit, spustit a otestovat na skutečném
počítači s Linuxem. Je určený pro **Fedora 43** a **Ubuntu 26.04 LTS**; postup
platí i pro Ubuntu 24.04 LTS (referenční distribuce specifikace) a WSL2.

> **Stav (2026-11-29):** EasyMail **běží na Linuxu**. Na Fedoře 43 (MATE, X11)
> byl sestaven a vyzkoušen na skutečném počítači: Python 3.14, wxPython 4.2.4 /
> wxWidgets 3.2.8 z distribuce, Orca 49.7. Automatické testy (Rust i Python)
> procházejí. Ovládání z klávesnice a práci s Orcou ověřil vlastník projektu;
> testování pokračuje ([záznam](test-runs/2026-11-fedora43.md)). Ubuntu
> 26.04 / 24.04 zatím na skutečném počítači vyzkoušeno nebylo. Další výsledky
> zapisujte do protokolu [linux-test-protocol.md](linux-test-protocol.md).

Pro Fedoru lze sestavit **balíček RPM** ([kapitola 12](#12-balíček-rpm-pro-fedoru));
zatím je nepodepsaný a jen na zkoušku. Balíček DEB ani Flatpak zatím není.
Jinak se EasyMail spouští z vývojového prostředí ve složce projektu
(virtuální prostředí Pythonu `.venv-linux`).

## Obsah

1. [Požadavky](#1-požadavky)
2. [Rychlý start](#2-rychlý-start)
3. [Co dělá instalační skript](#3-co-dělá-instalační-skript)
4. [Ruční instalace (když skript selže)](#4-ruční-instalace-když-skript-selže)
5. [Spuštění](#5-spuštění)
6. [Automatické testy](#6-automatické-testy)
7. [Orca a braillský řádek](#7-orca-a-braillský-řádek)
8. [Kde jsou data a jak je smazat](#8-kde-jsou-data-a-jak-je-smazat)
9. [Aktualizace na novou verzi](#9-aktualizace-na-novou-verzi)
10. [Řešení problémů](#10-řešení-problémů)
11. [Hlášení chyb](#11-hlášení-chyb)
12. [Balíček RPM pro Fedoru](#12-balíček-rpm-pro-fedoru)

## 1. Požadavky

| | |
|---|---|
| Procesor | x86-64 |
| Systém | Fedora 43 (Workstation / GNOME, nebo KDE Plasma), Ubuntu 26.04 LTS nebo 24.04 LTS |
| Sezení | grafické sezení (Wayland nebo X11) s **Secret Service**: GNOME Keyring (GNOME, výchozí) nebo KWallet (KDE Plasma 6) |
| Místo na disku | asi 6 GB (Rust, překlad, `target/`); s `--wx-source` asi 10 GB |
| Paměť | 8 GB doporučeno (překlad SQLCipheru a OpenSSL) |
| Síť | potřeba pro instalaci (balíčky, rustup, PyPI, crates.io); testy GreenMail stahují server a Javu |
| Oprávnění | `sudo` pro instalaci systémových balíčků; nic jiného se mimo složku projektu, `~/.cargo` a `~/.rustup` neinstaluje |
| Čas | první sestavení 10–20 minut podle počítače; `--wx-source` dalších 30–60 minut |

**Secret Service je povinná.** EasyMail ukládá klíč šifrované databáze a hesla
účtů jen do úložiště přihlašovacích údajů systému. Bez něj se nespustí a nikdy
neuloží hesla do souboru (specifikace §5.2, §5.4). V GNOME a KDE Plasma běží a
odemyká se při přihlášení automaticky; v minimálních prostředích (samotný
správce oken, vzdálené sezení přes SSH) chybí.

## 2. Rychlý start

V terminálu **uvnitř grafického sezení** (ne přes SSH):

```bash
# Fedora: sudo dnf install -y git     Ubuntu: sudo apt-get install -y git
git clone https://github.com/balaz-martin/easymail.git
cd easymail
scripts/linux-setup.sh                         # balíčky, Rust, Python, sestavení (10–20 min)
scripts/linux-run.sh --check                   # kontrola prostředí
scripts/linux-test.sh                          # všechny automatické testy (asi 10–15 min)
scripts/linux-run.sh --data ~/.easymail-test   # spuštění s oddělenými testovacími daty
```

Skripty jsou v repozitáři spustitelné. Pokud by je systém odmítl spustit
(„Permission denied“, třeba po stažení ZIPu místo `git clone`), použijte
`bash scripts/linux-setup.sh` atd.

## 3. Co dělá instalační skript

`scripts/linux-setup.sh` pozná distribuci z `/etc/os-release` a postupně:

1. **Nainstaluje systémové balíčky** (zeptá se na heslo pro `sudo`):

   | Účel | Fedora 43 (`dnf`) | Ubuntu (`apt`) |
   |---|---|---|
   | Překladače | `gcc gcc-c++ make` | `build-essential` |
   | Překlad OpenSSL a SQLCipheru | `perl` | `perl` |
   | Klient Secret Service | `pkgconf-pkg-config dbus-devel` | `pkg-config libdbus-1-dev` |
   | Python | `python3 python3-devel python3-pip` | `python3 python3-dev python3-venv python3-pip` |
   | wxPython (GTK 3) | `python3-wxpython4` | `python3-wxgtk4.0` |
   | WebView pro pokusné HTML (volitelné) | `python3-wxpython4-webview` | `python3-wxgtk-webview4.0` |
   | Prohlížeč pro OAuth a odkazy | `xdg-utils` | `xdg-utils` |
   | Zvuky (volitelné) | `libcanberra-gtk3` | `gnome-session-canberra` |
   | Diagnostika klíčenky (volitelné) | `libsecret` (`secret-tool`) | `libsecret-tools` |
   | Testy | `xorg-x11-server-Xvfb openssl curl git procps-ng` | `xvfb xauth openssl curl git procps` |

   Volitelné balíčky smějí chybět; skript pak jen vypíše poznámku.

2. **Nainstaluje Rust** přes rustup do `~/.cargo` (jen když chybí nebo je starší
   než 1.85) a doplní `rustfmt` a `clippy`. Projekt se vyvíjí s Rustem 1.99.

3. **Vytvoří virtuální prostředí `.venv-linux`** s volbou
   `--system-site-packages`, aby vidělo wxPython z distribuce. PyPI pro Linux
   žádné hotové balíčky wxPythonu nemá.

4. **Nainstaluje maturin, pytest a ruff** v přesných verzích a s kontrolou
   otisků (hash) z `requirements-dev.lock`, tedy stejné verze jako na Windows.

5. **Sestaví jádro v Rustu** (`maturin develop --release`) do
   `python/easymail/easymail_python.*.so`. SQLCipher i OpenSSL se překládají ze
   zdrojů, systémovou knihovnu SQLite ani OpenSSL EasyMail nepoužívá.

6. **Zkontroluje prostředí** (`scripts/linux-run.sh --check`).

Volby:

* `--wx-source`: místo balíčku z distribuce přeloží ze zdrojů přesně tu verzi
  wxPythonu, se kterou se testuje na Windows (4.3.2 z `requirements-dev.lock`).
  Trvá 30–60 minut. Použijte, když balíček distribuce chybí nebo nefunguje
  (viz [Řešení problémů](#10-řešení-problémů)).
* `--no-build`: vše kromě sestavení jádra.

Skript lze pouštět opakovaně; už nainstalované části přeskočí nebo aktualizuje.

**Rozdíly proti Windows, které je dobré vědět:**

* Na Windows se testuje s **Pythonem 3.12 a wxPythonem 4.3.2**. Fedora 43 i
  Ubuntu 26.04 mají novější systémový Python a v distribuci zpravidla starší
  wxPython (4.2.x). Kód vyžaduje Python ≥ 3.12 a wxPython ≥ 4.2.1 a nepoužívá nic
  specifického pro 4.3. Vyzkoušeno na Fedoře 43 s Pythonem 3.14 a wxPythonem
  4.2.4 z distribuce. Skript vypíše skutečné verze; zapište je do protokolu.
* Na Linuxu se jako úložiště tajemství používá Secret Service přes D-Bus.

## 4. Ruční instalace (když skript selže)

Stejné kroky jako skript, aby šlo zjistit, který z nich selhal.

**Fedora 43:**

```bash
sudo dnf install -y gcc gcc-c++ make perl pkgconf-pkg-config dbus-devel openssl curl git \
    ca-certificates python3 python3-devel python3-pip xdg-utils xorg-x11-server-Xvfb \
    procps-ng python3-wxpython4
sudo dnf install -y --skip-unavailable python3-wxpython4-webview libcanberra-gtk3 libsecret xorg-x11-xauth
```

**Ubuntu 26.04 / 24.04:**

```bash
sudo apt-get update
sudo apt-get install -y --no-install-recommends build-essential pkg-config perl libdbus-1-dev \
    openssl curl git ca-certificates python3 python3-dev python3-venv python3-pip xdg-utils \
    xvfb xauth procps python3-wxgtk4.0
sudo apt-get install -y python3-wxgtk-webview4.0 gnome-session-canberra libsecret-tools   # volitelné
```

**Dál stejně na obou:**

```bash
curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs | sh -s -- -y --profile minimal
source ~/.cargo/env
rustup component add rustfmt clippy

python3 -m venv --system-site-packages .venv-linux
.venv-linux/bin/python -m pip install --upgrade pip
.venv-linux/bin/python -m pip install maturin==1.16.0 pytest==9.2.0 ruff==0.17.4
.venv-linux/bin/python -c "import wx; print(wx.version())"

export PYO3_PYTHON=$PWD/.venv-linux/bin/python VIRTUAL_ENV=$PWD/.venv-linux
export PATH=$VIRTUAL_ENV/bin:$PATH
maturin develop --release
```

(Ruční `pip install` bez `--require-hashes` nekontroluje otisky balíčků; skript
je kontroluje.)

## 5. Spuštění

```bash
scripts/linux-run.sh --data ~/.easymail-test   # oddělená testovací data (doporučeno pro první test)
scripts/linux-run.sh                           # běžná data v ~/.easymail
scripts/linux-run.sh --check                   # jen kontrola prostředí
scripts/linux-run.sh --debug                   # po ukončení vypíše konec logu
```

Před spuštěním skript ověří: virtuální prostředí, wxPython, WebView, sestavené
jádro, grafické sezení, D-Bus a Secret Service, `xdg-open`, zvuky, zapnutou
přístupnost a běžící Orcu. Problémy označí `[FAIL]` (aplikace se nespustí)
nebo `[WARN]` (spustí se, ale něco nebude fungovat).

Bez skriptu:

```bash
EASYMAIL_DATA_DIR=~/.easymail-test .venv-linux/bin/python -m easymail
```

**Při prvním spuštění** se otevře průvodce účtem. GNOME Keyring nebo KWallet se
může zeptat na heslo klíčenky, pokud není odemčená. EasyMail si v ní vytvoří
položky služby `EasyMail`: klíč databáze `easymail:vault:master_key` a pro každý
účet `easymail:account:<id>:credential`.

**OAuth (Gmail, Microsoft 365)** v této verzi nefunguje, dokud nejsou
zaregistrovaná ID klientů (`.env.example`, ADR 0003). Pro Gmail použijte heslo
aplikace přes IMAP/SMTP; Microsoft 365 heslo nepovoluje.

**Pro test bez skutečného účtu** lze spustit místní testovací server GreenMail
(`scripts/integration-server.sh`, uživatel `jan@example.test` / `heslo-jan`).
Jeho certifikát je ale podepsaný testovací CA, které běžné sestavení
(správně) nedůvěřuje, takže v aplikaci lze použít jen nešifrované porty
(IMAP 3143, POP3 3110, SMTP 3025) s potvrzením varování (ADR 0011). Server
zastavíte `scripts/integration-server.sh --stop`.

## 6. Automatické testy

```bash
scripts/linux-test.sh             # vše
scripts/linux-test.sh --no-it     # bez integračních testů s GreenMail
scripts/linux-test.sh --no-lint   # bez rustfmt / clippy / ruff
```

| Krok | Co ověřuje |
|---|---|
| `cargo fmt`, `cargo clippy` | formátování a lint Rustu (`-D warnings`) |
| `cargo test` | všechny testy jádra, úložiště (SQLCipher, migrace, FTS5), kryptografie, PyO3 |
| `Secret Service` | skutečná klíčenka sezení: zápis, čtení, přepsání a smazání binárního tajemství pod náhodným testovacím názvem služby (ne `EasyMail`), po testu smazané. Přeskočí se, když sezení Secret Service nemá |
| `maturin develop` | sestavení rozšíření pro Python (release) |
| `ruff` | lint Pythonu |
| `pytest` | testy UI ve wxPythonu, pod Xvfb (žádná okna na obrazovce). Testy MSAA se na Linuxu přeskočí (jen Windows) |
| `GreenMail integration` | IMAP/SMTP/POP3 přes TLS a STARTTLS proti místnímu serveru: ověření certifikátů, příznaky, přesun, mazání, odesílání, `DELIVERY_UNKNOWN` bez opakování, nešifrované spojení. Stáhne GreenMail a JRE do `target/it-tools` (kontrola otisků) |

Na konci je souhrn všech kroků (`OK` / `FAILED` / `SKIPPED`); výstup každého
kroku je v `target/linux-test/<krok>.log`. Testy nikdy nesahají na skutečná data:
pytest používá dočasnou složku a úložiště tajemství v paměti.

Integrační testy používají porty 3993, 3465, 3995, 3143, 3110, 3025 a 8080 na
`127.0.0.1`; když je některý obsazený, GreenMail se nespustí (viz log
`target/it-tools/greenmail.log`).

## 7. Orca a braillský řádek

Na Linuxu komunikuje EasyMail s Orcou přes AT-SPI2 (GTK 3, ATK). Specifikace
vyžaduje plnou použitelnost s Orcou bez zvláštního můstku (§11).

* **Zapnutí Orcy:** GNOME `Super+Alt+S`, nebo Nastavení → Přístupnost → Čtečka
  obrazovky; KDE: Systémová nastavení → Přístupnost → Čtečka obrazovky; z
  terminálu `orca &`. Nastavení Orcy: `orca -s`.
* **Přístupnost GTK:** Orca ji zapne sama. Ruční kontrola:
  `gsettings get org.gnome.desktop.interface toolkit-accessibility`.
* **Braillský řádek:** Orca používá BRLTTY. Fedora: `sudo dnf install -y brltty`,
  Ubuntu: `sudo apt-get install -y brltty`; pak
  `sudo systemctl enable --now brltty` a v nastavení Orcy (`orca -s`, karta
  Braille) zapnout podporu Braillu. USB řádky BRLTTY většinou pozná sám.
* **Wayland:** Orca s aplikacemi v GTK 3 funguje i pod Waylandem. Pokud by Orca
  neohlašovala fokus, zkuste pro porovnání `GDK_BACKEND=x11 scripts/linux-run.sh`
  a výsledek zapište do protokolu.

**Jak je přístupnost na Linuxu řešená** ([ADR 0013](decisions/0013-native-gtk-lists-for-orca.md)):

* Strom složek, seznam zpráv a tabulky (účty, kontakty, pravidla, klávesové
  zkratky) jsou na Linuxu nativní GtkTreeView (`wx.dataview`). Orca je čte
  jako strom a tabulku: název složky, úroveň, rozbalení, buňky řádku
  a záhlaví sloupců. (Běžné `wx.ListCtrl` / `wx.TreeCtrl` jsou na GTK
  kreslené prvky bez AT-SPI, Orca na nich mlčela.)
* Jména polí (popisek před polem, stejně jako na Windows) nastavuje EasyMail
  přes ATK při zobrazení okna a při přesunu fokusu.
* Tab v hlavním okně: strom složek, hledání, seznam zpráv, text zprávy.
  Ctrl+1 / Ctrl+2 / Ctrl+3 skočí přímo na strom, seznam a náhled. Záhlaví
  sloupců tabulek nejsou zastávkou Tab (Orca je čte u buněk).

**Rozdíly oproti Windows** (zvyklosti linuxových prostředí,
[ADR 0015](decisions/0015-linux-desktop-conventions.md)):

* **Ctrl+Q** ukončí EasyMail (Alt+F4 zavře okno přes správce oken). Rozepsaná
  zpráva se neztratí: zvolíte-li v dotazu „Pokračovat v úpravách“, EasyMail
  běží dál a editor je vpředu.
* **Ctrl+Shift+M** přepne zprávu přečtená / nepřečtená (na Windows Ctrl+Q).
* **Levý Alt** stisknutý a puštěný samostatně otevře nabídku Soubor, jako na
  Windows (F10 funguje také). Pravý Alt (AltGr) píše znaky a menu neotevírá;
  Alt v kombinaci s jinou klávesou (Alt+Tab, Alt+Shift, Alt+písmeno) také ne.
* **Nastavení** je na konci nabídky Úpravy (na Windows v Nástrojích); Ctrl+,
  funguje všude.
* Všechny zkratky lze změnit v Nástroje, Klávesové zkratky (Ctrl+Alt+K).
* Pro srovnání lze vynutit staré prvky: `EASYMAIL_DATAVIEW=0 scripts/linux-run.sh`
  (Orca na nich mlčí; jen pro hlášení chyb).

**Na co se zaměřit:** čte Orca názvy všech polí a tlačítek, řádky seznamu
zpráv (stav, odesílatel, předmět, datum) a složky ve stromu včetně
rozbalení? Zvláště velké složky: je pohyb šipkami plynulý? Nejdůležitější část
ručního testu ([protokol](linux-test-protocol.md), část I).

## 8. Kde jsou data a jak je smazat

| Co | Kde |
|---|---|
| Databáze (SQLCipher) | `~/.easymail/easymail.db` (nebo složka z `--data` / `EASYMAIL_DATA_DIR`) |
| Šifrované zálohy | `~/.easymail/backups/` |
| Log | `~/.easymail/logs/easymail.log` (rotace po 1 MiB, nejvýš 5 starých). Neobsahuje hesla, tokeny, předměty, těla ani adresy |
| Klíč databáze a hesla | Secret Service, služba `EasyMail` (aplikace Hesla a klíče / Seahorse, nebo KWalletManager) |
| Sestavení | `target/`, `.venv-linux/`, `python/easymail/easymail_python.*.so` ve složce projektu |

Oddělená testovací složka (`--data`) má vlastní databázi, ale **stejný klíč
databáze** v klíčence. Testovací a běžná data se tím nepomíchají.

**Úplné odstranění po testu** (smaže místní poštu; zprávy na serveru zůstanou).
Stejný příkaz používá odinstalátor na Windows: smaže databázi, zálohy, logy,
hesla účtů a klíč databáze z klíčenky.

```bash
EASYMAIL_DATA_DIR=~/.easymail-test .venv-linux/bin/python -m easymail --remove-local-data; echo $?   # 0 = vše smazáno
```

Ručně:

```bash
rm -rf ~/.easymail-test ~/.easymail       # data, zálohy, logy
secret-tool search --all service EasyMail # zobrazí položky v klíčence (vypisuje i tajemství!)
secret-tool clear service EasyMail        # smaže všechny položky EasyMailu
```

Pozor: klíč databáze je společný pro všechny datové složky. Odstraněním dat
jedné složky (`--remove-local-data` i `secret-tool clear`) se smaže i klíč, a
**všechny ostatní databáze a zálohy EasyMailu na tomto účtu počítače se stanou
nečitelnými** a nedají se obnovit. Na počítači, kde EasyMail používáte i
naostro, mažte jen složku `~/.easymail-test`.

Sestavení odstraníte smazáním složky projektu; Rust `rustup self uninstall`.

## 9. Aktualizace na novou verzi

```bash
cd easymail
git pull
scripts/linux-setup.sh        # doinstaluje případné nové balíčky a znovu sestaví jádro
scripts/linux-test.sh
```

Stačí i jen `maturin develop --release` v aktivovaném prostředí (viz konec
oddílu 4). Databáze se při spuštění nové verze převede na nové schéma
automaticky. Máte-li v ní data, která chcete zachovat, udělejte předtím zálohu:
Nástroje → Údržba a optimalizace databáze vytvoří a ověří šifrovanou zálohu.

## 10. Řešení problémů

**`linux-setup.sh` selže u `python3-wxpython4` / `python3-wxgtk4.0`.** Balíček v
distribuci chybí. Použijte `scripts/linux-setup.sh --wx-source`.

**`import wx` selže (chybí knihovna, `undefined symbol`).** Virtuální prostředí
bylo vytvořeno s jiným Pythonem, než pro který je balíček wxPythonu. Smažte
`.venv-linux` a spusťte `scripts/linux-setup.sh` znovu; nepomůže-li to,
`--wx-source`.

**Překlad selže u `openssl-src` (`Can't locate FindBin.pm`, `IPC/Cmd.pm`).**
Chybí moduly Perlu. Fedora: `sudo dnf install -y perl` (úplný Perl, ne jen
`perl-interpreter`).

**Překlad selže u `libdbus-sys` (`The system library dbus-1 required by crate
libdbus-sys was not found`).** Fedora: `sudo dnf install -y dbus-devel
pkgconf-pkg-config`, Ubuntu: `sudo apt-get install -y libdbus-1-dev pkg-config`.

**Překlad selže u `pyo3-build-config` (nenalezen Python).** Nastavte
`export PYO3_PYTHON=$PWD/.venv-linux/bin/python` (skripty to dělají samy).

**`cargo test` u `easymail-python` hlásí `cannot find -lpython3.x`.** Chybí
vývojový balíček Pythonu: Fedora `python3-devel`, Ubuntu `python3-dev`.

**Aplikace hlásí „Úložiště přihlašovacích údajů systému není dostupné“.**
Secret Service neběží nebo je klíčenka zamčená.
* GNOME: `sudo dnf install -y gnome-keyring` / `sudo apt-get install -y
  gnome-keyring`, odhlásit a přihlásit; zkontrolovat v aplikaci *Hesla a
  klíče*, že klíčenka „Přihlášení“ existuje a je odemčená.
* KDE Plasma 6: v Systémových nastaveních → KDE Wallet zapnout peněženku
  (KWallet poskytuje rozhraní Secret Service).
* Spouštějte z terminálu uvnitř grafického sezení, ne přes SSH ani `sudo`.
* Kontrola: `scripts/linux-run.sh --check` a `secret-tool search --all service EasyMail`.

**Okno se nezobrazí, `Unable to access the X Display`.** Spouštíte mimo
grafické sezení (SSH, `sudo`). Spusťte z terminálu na ploše.

**Odkazy a přihlášení OAuth neotevřou prohlížeč.** Chybí `xdg-utils` nebo není
nastavený výchozí prohlížeč (`xdg-settings get default-web-browser`).

**Nehraje zvuk nové pošty.** Chybí `canberra-gtk-play` (Fedora
`libcanberra-gtk3`, Ubuntu `gnome-session-canberra`); jinak se použije jen
systémové pípnutí.

**Pokusné HTML zobrazení nejde zapnout.** Chybí WebView (Fedora
`python3-wxpython4-webview`, Ubuntu `python3-wxgtk-webview4.0`). Prostý text
funguje vždy.

**GreenMail se nespustí.** Podívejte se do `target/it-tools/greenmail.log`;
nejčastěji je obsazený port (`ss -ltnp | grep -E ':(3993|3465|3995|3143|3110|3025|8080)\b'`).

**Spojení s poštovním serverem hlásí chybu certifikátu.** EasyMail ověřuje
certifikáty vůči systémovým kořenovým certifikátům (Fedora
`/etc/pki/tls/certs/ca-bundle.crt`, Ubuntu `/etc/ssl/certs`), ověření nelze
vypnout. Zkontrolujte `ca-certificates`, systémový čas a že server opravdu má
platný certifikát pro zadaný název.

**Orca hlásí aplikaci jako „__main__.py“.** Tak se jmenuje aplikace spuštěná
ze složky projektu (`python -m easymail`, `scripts/linux-run.sh`). Po instalaci
z balíčku RPM ([kapitola 12](#12-balíček-rpm-pro-fedoru)) se hlásí jako
„easymail“. Na funkci to nemá vliv.

**V terminálu se objeví `Atk-CRITICAL: atk_table_ref_at: assertion 'row >= 0'`.**
Přístupnost se ptá na buňku tabulky ve chvíli, kdy v ní není vybraný řádek.
EasyMail i Orca dál fungují normálně; hlášení se prověřuje ([záznam testu](test-runs/2026-11-fedora43.md)).
Pokud se po něm Orca odmlčí, napište, v kterém seznamu a po jakém kroku.

**Tab se zastaví na záhlaví tabulky.** Od 2026-11-29 se to stát nemá: EasyMail
záhlaví sloupců vyřadí z pořadí Tab (Orca je čte u buněk, ADR 0013 bod 4).
Pokud se Tab na záhlaví přesto zastaví, napište, v kterém okně a tabulce.

**Orca u stromu nebo seznamu mlčí.** Zkontrolujte, že běží nová verze
(`git pull`) a nejsou vynucené staré prvky: proměnná `EASYMAIL_DATAVIEW` nesmí
být `0` (`echo $EASYMAIL_DATAVIEW`). Strom a seznamy jsou na Linuxu nativní
GtkTreeView ([ADR 0013](decisions/0013-native-gtk-lists-for-orca.md)).

## 11. Hlášení chyb

Chyby hlaste jako [GitHub issue](https://github.com/balaz-martin/easymail/issues)
(bezpečnostní problémy neveřejně podle [SECURITY.md](../SECURITY.md)). Přiložte:

* výstup `scripts/linux-run.sh --check`,
* při chybě testů souhrn z `scripts/linux-test.sh` a příslušný log z `target/linux-test/`,
* z aplikace Nápověda → Diagnostické informace (zkopírovat text),
* případně `~/.easymail/logs/easymail.log`,
* u přístupnosti: verzi Orcy (`orca --version`), co Orca řekla a co jste čekali.

Log ani diagnostika neobsahují hesla, tokeny, předměty, těla ani adresy. Přesto
je před přiložením projděte. Nikdy nepřikládejte databázi, zálohy ani výstup
`secret-tool`.

## 12. Balíček RPM pro Fedoru

Nativní balíček nad Pythonem a wxPythonem z Fedory (rozhodnutí
[ADR 0014](decisions/0014-fedora-rpm.md)). Vyzkoušeno na Fedoře 43
(2026-11-29): instalace přes `dnf`, spuštění, Orca aplikaci hlásí jako
„easymail“. Balíček je **nepodepsaný předběžný build**: jen na zkoušku, ne k
rozdávání.

**Sestavení** (ve složce projektu):

```bash
scripts/build-rpm.sh --deps        # vypíše chybějící balíčky (sudo dnf install ...)
scripts/build-rpm.sh               # balíček z posledního commitu
scripts/build-rpm.sh --worktree    # zkušební balíček i s necommitnutými změnami (".dirty")
```

Skript zabalí commit a knihovny Rustu (`cargo vendor`), takže `rpmbuild` sám
nepotřebuje síť. Zkontroluje soubor `.desktop`, metadata AppStream, načtení
jádra do systémového Pythonu a spustí `rpmlint`. Výsledek je ve složce
`target/rpm/RPMS/x86_64/`. Překlad jádra v Rustu trvá několik minut.

**Instalace a spuštění:**

```bash
sudo dnf install target/rpm/RPMS/x86_64/easymail-*.rpm
easymail                                     # nebo nabídka Aplikace → Internet → EasyMail
EASYMAIL_DATA_DIR=~/.easymail-test easymail  # s oddělenými testovacími daty
```

Novější sestavení se instaluje stejným příkazem a nahradí starší. Nespouštějte
zároveň nainstalovanou verzi a verzi ze složky projektu se stejnými daty.

**Co balíček obsahuje:** `/usr/bin/easymail`, Python a jádro v Rustu v
`/usr/lib64/python3.*/site-packages/easymail`, položku nabídky, ikonu a
metadata AppStream (`io.github.balaz_martin.EasyMail`). Závislosti doinstaluje
`dnf`: wxPython (`python3-wxpython4`), xdg-utils; doporučeny jsou GNOME Keyring
nebo KWallet a libcanberra-gtk3.

**Odinstalace:** balíček data v domovské složce nemaže. Hesla, klíč databáze a
místní data smažete předem příkazem `easymail --remove-local-data`
(viz [kapitola 8](#8-kde-jsou-data-a-jak-je-smazat)), potom:

```bash
sudo dnf remove easymail
```

**Omezení:** po přechodu Fedory na novější Python je třeba balíček sestavit
znovu. OpenSSL je zkompilované v EasyMailu, aktualizace OpenSSL přes `dnf` se
ho netýkají (při bezpečnostní opravě OpenSSL je potřeba nové sestavení).
