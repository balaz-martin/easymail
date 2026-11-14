# EASYMAIL 3.0
## Finální implementační specifikace — závazné zadání projektu

- **Produkt:** EasyMail
- **Verze specifikace:** 3.0 FINAL
- **Autor:** © Martin Baláž, 2026
- **Stav:** Závazná výchozí specifikace pro implementaci
- **Primární jazyk aplikace:** čeština (cs-CZ); architektura připravená na další jazyky
- **Platformy první verze:** Windows 11 x64 a Linux x86-64
- **Cílová přístupnost:** NVDA, JAWS, Narrator, Orca a braillské řádky
- **Technologie:** Rust 2024, Tokio, Python 3.12+, wxPython, PyO3, Maturin, SQLite/SQLCipher, FTS5

> Tento dokument je jediným normativním zadáním EasyMail 3.0. Nahrazuje nejednoznačnosti a rozpory dřívějších návrhů v1.0 a 2.0. Pokud starší text uvádí jiné chování, platí tento dokument. Požadavky **MUST** jsou povinné, **SHOULD** jsou silně doporučené a **MAY** volitelné.

---

# 1. Rozhodnutí uzavřená pro první vydání

Aby vývoj nezačínal s otevřenými architektonickými otázkami, platí následující rozhodnutí:

| Oblast | Závazné rozhodnutí pro 1.0 |
|---|---|
| CPU | x86-64; ARM64 až po stabilním vydání |
| Windows | Windows 11, podporované servisované verze; Windows 10 není cílová platforma |
| Linux | Ubuntu 24.04 LTS x86-64 jako referenční distribuce; dále aktuálně podporované vydání Fedory x86-64 v době vydání |
| UI | wxPython Phoenix, nativní ovládací prvky; konkrétní verze se uzamkne v lockfile po prototypu přístupnosti |
| Backend | Rust 2024, jedna dlouho žijící Tokio runtime instance |
| Python | Python 3.12; verze a ABI uzamknout v sestavovacím prostředí |
| Databáze | Šifrování povinné; SQLCipher build s ověřenou podporou FTS5 |
| Klíč databáze | Náhodný klíč uložený v OS credential store; žádné odvozování z e-mailového hesla |
| Synchronizace | Hlavičky automaticky; těla při otevření, s uživatelsky volitelným přednačítáním |
| Odesílání | Trvalá lokální fronta; nejednoznačný výsledek SMTP se nikdy automaticky znovu neposílá |
| Účty | IMAP + SMTP; OAuth2 pro Gmail a Microsoft 365/Outlook; bezpečné ruční nastavení pro ostatní poskytovatele |
| Hesla | Jen pro poskytovatele, kteří bezpečně podporují heslové/app-password přihlášení; nikdy nezkoušet heslo jako fallback po chybě OAuth |
| HTML | Ve výchozím stavu pouze text; bezpečné HTML až po bezpečnostním auditu a samostatném zapnutí |
| OpenPGP | Není podmínkou první stabilní verze; připravit rozhraní poskytovatele. Zařadit do 1.x |
| S/MIME | Pozdější vydání; není podmínkou 1.0 |
| Přenositelnost | Standardní instalace; portable režim není součástí 1.0 |
| Aktualizace | Podepsané instalační balíčky; automatická aktualizace až po implementaci ověřování podpisu a rollbacku |
| Záloha | Šifrovaná záloha databáze a metadat; povinný test obnovy |

Konkrétní patch verze závislostí se nesmí vymýšlet v této specifikaci. Při zahájení implementace se vyberou kompatibilní stabilní verze, ověří prototypem a uzamknou v `Cargo.lock`, Python lockfile a CI image. Aktualizace závislostí probíhají řízeně přes pull request a testovací matici.

# 2. Produkt a rozsah

## 2.1 Cíl

EasyMail je desktopový e-mailový klient, jehož hlavními vlastnostmi jsou skutečně použitelné ovládání klávesnicí, kvalitní podpora odečítačů a braillských řádků, ochrana soukromí, bezpečná práce s nedůvěryhodným obsahem a spolehlivá synchronizace.

## 2.2 Funkce první stabilní verze

1. Více IMAP/SMTP účtů.
2. Automatické a ruční nastavení účtu.
3. OAuth2 pro Gmail a Microsoft 365/Outlook podle aktuálních registračních a schvalovacích podmínek poskytovatele.
4. Strom složek, seznam zpráv, čtení zpráv, hlavičky a přílohy.
5. Nová zpráva, odpověď, odpověď všem, přeposlání, koncepty a podpisy.
6. Trvalá fronta odchozích zpráv, opakování bezpečných chyb a ochrana před duplicitním odesláním.
7. Offline čtení již stažených dat a bezpečné zařazení zpráv k odeslání.
8. Vyhledávání v lokálně dostupných a zaindexovaných datech.
9. Filtry zobrazení, hvězdičky, stav přečtení, přesouvání a kopírování zpráv.
10. Import/export EML, MBOX a VCF v rozsahu definovaném v části 19.
11. Šifrovaná lokální databáze a OS úložiště tajemství.
12. Přístupnost všech hlavních workflow.
13. Diagnostika s redakcí citlivých dat.

## 2.3 Mimo rozsah 1.0

Kalendář, chat, vlastní cloudová služba, Exchange MAPI, synchronizace adresářů organizace, plnohodnotný HTML editor, automatické načítání vzdálených obrázků, S/MIME, integrovaný vlastní kryptografický algoritmus a portable režim.

# 3. Architektura a hranice odpovědnosti

## 3.1 Vrstvy

**Python/wxPython — prezentace**
- Vlastní všechna okna, widgety, focus, menu, klávesové zkratky a lokalizované texty.
- Všechny operace s wx widgety probíhají výhradně na GUI vlákně.
- Nesmí přímo přistupovat k SQL, IMAP, SMTP, MIME parseru ani kryptografii.

**Rust application/core — aplikační a doménová logika**
- Vlastní účty, složky, zprávy, synchronizaci, frontu, vyhledávání, pravidla a aplikační stav.
- Vlastní síťovou komunikaci, parsování MIME, úložiště a kryptografické adaptéry.
- Vynucuje validační a bezpečnostní pravidla bez ohledu na UI.

**PyO3/Maturin — hranice FFI**
- Poskytuje malou verzovanou fasádu pro příkazy, dotazy, rušení a události.
- Přenáší DTO (data transfer objects), nikoliv interní Rust objekty, databázové handly nebo wx reference.
- Žádná dlouhá operace nesmí blokovat GUI vlákno.

**Storage**
- Rust repository vrstva nad SQLCipher/SQLite.
- Síťové operace nikdy neběží uvnitř dlouhé databázové transakce.

## 3.2 Model vláken

- Aplikace vytvoří jednu Tokio runtime instanci při startu a vlastní ji backend manager.
- Python odešle příkaz s unikátním `request_id`; Rust jej zařadí do runtime a ihned vrátí identifikátor.
- Výsledek a průběh se doručují jako události do thread-safe fronty.
- Python frontu čte časovačem/event bridge a změny UI provádí na GUI vlákně.
- Rust nikdy nevolá wx callback přímo.
- Každá operace má definované zrušení, timeout a chování při zavření okna.
- Události pro již zrušené nebo zaniklé UI objekty se bezpečně zahodí.
- Při ukončení se přestanou přijímat nové příkazy, uloží stav, ukončí protokolová spojení, flushne databáze a v omezeném čase se ukončí worker tasky.

## 3.3 Minimální veřejná fasáda

```python
core = EasyMailCore(config)
core.start()
request_id = core.execute(command_dto)
core.cancel(request_id)
events = core.poll_events(max_items=100, timeout_ms=0)
result = core.query(query_dto)
core.shutdown(timeout_ms=10_000)
```

Jde o smlouvu rozhraní, ne o hotový kód. Konkrétní DTO se definují ve sdíleném schématu a generují/validují na obou stranách. `execute` nesmí čekat na síťovou operaci. `query` smí být použito pouze pro krátké, omezené dotazy; dlouhé vyhledávání je příkaz s událostmi.

## 3.4 Obálka události

Každá událost obsahuje:

```json
{
  "schema_version": 1,
  "event_id": "uuid",
  "request_id": "uuid-or-null",
  "account_id": "uuid-or-null",
  "occurred_at": "RFC3339 timestamp",
  "type": "message.sync.progress",
  "payload": {}
}
```

Verze schématu se mění při nekompatibilní změně. Události nesmí obsahovat hesla, OAuth tokeny, kompletní těla zpráv ani citlivé serverové odpovědi.

## 3.5 Chybový model

Chyby mají stabilní `code`, lokalizační klíč `message_key`, `retryable`, případné `retry_after`, `correlation_id` a bezpečné doplňující parametry. UI nikdy nerozhoduje porovnáváním volného textu.

Povinné kódy minimálně: `AUTH_REQUIRED`, `AUTH_REJECTED`, `TOKEN_EXPIRED`, `NETWORK_UNAVAILABLE`, `TLS_VALIDATION_FAILED`, `RATE_LIMITED`, `IMAP_CONFLICT`, `MESSAGE_NOT_FOUND`, `SMTP_REJECTED`, `SMTP_DELIVERY_UNKNOWN`, `STORAGE_LOCKED`, `STORAGE_CORRUPT`, `MIGRATION_FAILED`, `ATTACHMENT_BLOCKED`, `CANCELLED`, `INTERNAL_ERROR`.

# 4. Datový model

Všechny primární klíče jsou UUID nebo interní integer ID s jednoznačnou mapou. Časové údaje se ukládají v UTC a zobrazují podle lokálního nastavení. E-mailové adresy se normalizují pouze v rozsahu bezpečných pravidel; původní zobrazená podoba se zachovává.

## 4.1 Povinné entity

- `accounts`: provider, zobrazované jméno, adresa, stav, auth metoda, IMAP/SMTP konfigurace, synchronizační preference.
- `folders`: account, parent, remote mailbox name, special-use role, UIDVALIDITY, sync state.
- `messages`: account, folder, UIDVALIDITY, UID, Message-ID, envelope, datum, velikost, flags, body cache state.
- `message_bodies`: textová reprezentace, stav parsování, hash a metadata zdroje.
- `attachments`: message, MIME part ID, původní název, deklarovaný a zjištěný typ, velikost, hash, interní storage key, safety state.
- `drafts`: lokální ID, revize, obsah, účet odesílatele, čas autosave, stav vzdálené synchronizace.
- `outbox`: neměnná serializovaná zpráva, stav, počet pokusů, další retry, idempotency key, poslední chyba.
- `contacts`: adresy, jména, zdroj, oblíbenost a uživatelské poznámky.
- `keybindings`: action ID, scope, kombinace, enabled, override.
- `rules`: podmínky, akce, pořadí, enabled.
- `sync_state`: checkpointy, UIDVALIDITY, mod-sequence, poslední úspěšná synchronizace.
- `schema_migrations`: ID migrace, verze a čas.

## 4.2 IMAP identita zprávy

Trvalý identifikátor vzdálené zprávy je minimálně `(account_id, folder_id, uidvalidity, uid)`. Číslo pořadí zprávy v mailboxu se nikdy nepoužívá jako trvalý identifikátor. Změna UIDVALIDITY znamená bezpečnou rekonsiliaci složky; nesmí vést k náhodnému smazání lokálních dat.

## 4.3 Smazání a přesun

Lokální odstranění cache záznamu není totéž co smazání na serveru. Každá operace má explicitní vzdálený/local scope. Přesun se provádí podle schopností serveru (MOVE, nebo COPY + označení původní zprávy ke smazání) a po nejednoznačném výsledku se stav znovu ověří.

# 5. Šifrování, tajemství a zálohy

1. Šifrování lokální databáze je povinné. Při startu se ověří, že databáze skutečně používá očekávaný SQLCipher build a šifrování; jinak aplikace selže bezpečně.
2. Klíč databáze je kryptograficky náhodný a uložený ve Windows Credential Manager/DPAPI nebo Linux Secret Service/keyring.
3. E-mailové heslo nikdy není klíčem databáze.
4. Při nedostupném OS úložišti se uživatel dozví, co se stalo; tajemství se nesmí potichu přesunout do plaintext konfiguračního souboru.
5. Záloha je šifrovaná, obsahuje potřebná metadata a má ověřovací/restore test.
6. Migrace databáze se provádí transakčně, po předchozí záloze a s možností obnovy.
7. Aplikace neslibuje bezpečné fyzické přepsání dat na SSD. Dočasné plaintext soubory minimalizuje a ukládá do privátních adresářů s restriktivními oprávněními.
8. Ztráta databázového klíče může znamenat neobnovitelnou ztrátu lokální cache; tato skutečnost musí být srozumitelně vysvětlena při prvním spuštění a v dokumentaci.

# 6. IMAP, synchronizace a offline režim

## 6.1 Synchronizační pořadí

1. Připojení a ověření TLS.
2. Zjištění capabilities a seznamu složek.
3. Aktualizace metadat složek a special-use rolí.
4. Synchronizace obálek/hlaviček a flags.
5. Stažení těla při otevření zprávy; volitelně přednačtení podle nastavení.
6. Stažení přílohy pouze na vyžádání nebo podle explicitního pravidla.
7. Rekonsiliace lokálních změn se serverem.

## 6.2 Protokolová pravidla

- TLS a ověření certifikátu i hostname jsou povinné; žádný tichý downgrade.
- Respektovat server capabilities, IDLE, CONDSTORE/QRESYNC a jejich fallbacky.
- Podporovat správné kódování názvů složek včetně legacy modified UTF-7 a UTF-8, pokud je vyjednáno.
- Znovupřipojení používá exponenciální backoff s jitterem a respektuje throttling.
- Změny flags se vedou jako lokální čekající změny, dokud je server nepotvrdí.
- Každá fáze synchronizace je zrušitelná a obnovitelná.

## 6.3 Stav synchronizace

Povinné stavy: `offline`, `queued`, `connecting`, `authenticating`, `discovering_folders`, `syncing_headers`, `syncing_flags`, `fetching_body`, `idle`, `retry_wait`, `failed`, `cancelled`.

UI zobrazuje stav účtu i složky. Průběh se oznamuje jen při smysluplných změnách, nikoliv při každém bajtu.

## 6.4 Offline režim

- Uživatel může číst již uložené zprávy a připravovat nové.
- Změny, které vyžadují server, se uloží do lokální fronty s jasným stavem „čeká na připojení“.
- UI rozlišuje „uloženo lokálně“ a „potvrzeno serverem“.
- Po připojení se změny aplikují s kontrolou konfliktů; konflikty se nesmí tiše přepsat.

# 7. SMTP a odchozí fronta

## 7.1 Stavový automat

`DRAFT → QUEUED → SENDING → SENT`

Další stavy: `FAILED_RETRYABLE`, `FAILED_PERMANENT`, `CANCELLED`, `DELIVERY_UNKNOWN`.

- Zpráva se trvale uloží do outboxu před síťovým odesláním.
- Uloží se přesné RFC 5322 bajty, které se budou odesílat; retry nesmí nepozorovaně změnit obsah.
- Po timeoutu po odeslání DATA může server zprávu přijmout, i když klient nedostal potvrzení. Stav je `DELIVERY_UNKNOWN`; automatický retry je zakázán, dokud se stav nevyřeší.
- Retry je povolen jen pro klasifikované bezpečně opakovatelné chyby, s backoffem, jitterem a limitem pokusů.
- UI nabízí uživateli ověření ve složce Odeslané nebo vědomé rozhodnutí o opakování u nejednoznačného výsledku.
- Zpráva se označí jako odeslaná až po potvrzení serveru nebo po následné rekonsiliaci.

## 7.2 Odložené odeslání

Výchozí prodleva je 5 sekund, nastavitelná 0–30 sekund. Během této doby lze odeslání zrušit. Po zahájení SMTP přenosu se již neslibuje možnost odvolání. Hlášení musí rozlišovat „zrušeno před odesláním“ a „server již mohl zprávu přijmout“.

# 8. OAuth2 a nastavení účtů

- OAuth používá Authorization Code + PKCE, `state`, přesné ověření redirect URI a `nonce`, pokud se používá OIDC.
- Přihlášení probíhá v systémovém prohlížeči.
- Vyžadují se jen minimální potřebné scopes.
- Refresh tokeny jsou v OS credential store; nikdy v logu ani běžné konfiguraci.
- Autodiscovery je konzervativní. Pokud není výsledek dostatečně důvěryhodný, zobrazí návrh serverů a vyžádá potvrzení.
- Selhání OAuth nikdy automaticky nespustí heslové přihlášení.
- Ruční konfigurace umožní IMAP a SMTP hostname, port, TLS režim a metodu autentizace. Nešifrované připojení se nepovolí.
- Dialog účtu musí podporovat cancel, timeout, test příchozího i odchozího spojení, editaci, odpojení a odebrání účtu.
- Worker nesmí po zavření dialogu volat jeho metody. Výsledek je doručen přes request/event a kontroluje se životnost cíle.

# 9. MIME, HTML, odkazy a přílohy

## 9.1 MIME

Použít udržovanou knihovnu. Podporovat multipart/alternative, multipart/related, vnořené multipart, RFC 2047, RFC 2231, quoted-printable a base64. Omezit hloubku, počet částí, velikost hlaviček a dekódovanou velikost. Chybné zprávy nesmí shodit aplikaci.

## 9.2 Tělo zprávy

- Výchozí zobrazení je prostý text.
- HTML je v 1.0 vypnuté nebo dostupné jen jako experimentální funkce po bezpečnostním auditu.
- Pokud se HTML povolí, použije se allowlist sanitizer a izolované vykreslovací prostředí bez skriptů, pluginů, formulářů, přístupu k souborům a automatických stahování.
- Vzdálené obrázky a další vzdálený obsah se nikdy nenačítají automaticky.
- Původní zdroj zprávy lze zobrazit jako inertní text.

## 9.3 Odkazy a phishing

- Zobrazit text odkazu i skutečný cíl.
- U IDN zobrazit bezpečně normalizovanou doménu; při podezření také ASCII/Punycode podobu.
- Upozornit na nesoulad textu a cíle, podezřelé schéma, IP adresu, smíšené skripty a podobné domény.
- SPF/DKIM/DMARC jsou signály autentizace domény, nikoliv důkaz bezpečnosti či identity člověka. Výsledek se prezentuje s vysvětlením.
- Odkaz se otevře pouze na explicitní akci uživatele; podezřelý odkaz může vyžadovat potvrzení.
- Kopírování kopíruje skutečný cíl a tuto skutečnost oznámí.

## 9.4 Přílohy

- Název, přípona, MIME typ i obsah jsou nedůvěryhodné.
- Porovnávat deklarovaný typ, příponu a signaturu souboru, pokud je to možné.
- Žádná příloha se automaticky nespouští ani neotevírá v náhledu aktivního obsahu.
- Otevírání rizikových typů vyžaduje varování a explicitní potvrzení; bezpečnější výchozí akce je uložit soubor.
- Ochrana proti path traversal, absolutním cestám, nechtěnému přepsání a archive bomb.
- Interní název souboru je náhodný; původní jméno je metadata.
- Hromadné ukládání oznámí přeskočené soubory a dílčí chyby.

# 10. Uživatelské rozhraní

## 10.1 Hlavní okno

Výchozí rozložení má tři oblasti:
1. Strom účtů a složek.
2. Seznam zpráv.
3. Náhled zprávy.

Menu a stavový řádek jsou vždy dostupné, pokud je uživatel nevypne. Každý panel má jednoznačný focus vstup. `Ctrl+1`, `Ctrl+2`, `Ctrl+3` přesouvají fokus do panelu a oznámí jeho název. Pokud je náhled vypnut, Enter otevře samostatné okno čtení.

## 10.2 Strom složek

Zobrazí účty, standardní složky podle IMAP special-use rolí a vlastní vnořené složky. Český název je prezentační; interní identita vychází z role a serverového názvu. Počet nepřečtených se oznamuje bez nadbytečných opakování.

Klávesy: šipky navigují; vlevo/vpravo sbalí/rozbalí; Enter otevře složku; Shift+F10 nebo kontextová klávesa otevře menu.

## 10.3 Seznam zpráv

- Virtuální/paginovaný seznam, který načítá jen viditelné řádky a omezené okolí.
- Žádné tělo zprávy se nenačítá do paměti jen kvůli vykreslení seznamu.
- Sloupce: Stav, Odesílatel, Předmět, Datum, Velikost.
- Čtečka musí získat srozumitelný stav, pozici, celkový počet výsledků, odesílatele, předmět a datum.
- Kompaktní Braille režim je volitelná prezentační preference; nesmí měnit skutečné názvy ani význam stavů.
- Pokud `wx.ListCtrl` virtual mode nedodá na cílové platformě správnou sémantiku odečítači, použije se jiná ověřená implementace. Nesmí se předpokládat, že vlastní řetězec automaticky vyřeší přístupnost.

## 10.4 Náhled zprávy

Obsahuje hlavičky, bezpečnostní souhrn, tělo, přílohy a dostupné odkazy. Bezpečnostní varování se oznamuje při vstupu do zprávy a je dostupné i jako samostatný prvek pro opakované přečtení. Focus se při příchodu nové pošty nepřesouvá.

## 10.5 Měřitelné cíle výkonu

Na definovaném referenčním PC:
- p95 odezva klávesnice u načteného řádku < 100 ms.
- p95 přepnutí do cacheované složky a zobrazení první stránky < 250 ms.
- UI thread nesmí při běžné práci blokovat déle než 50 ms.
- lokální indexované hledání zobrazí první užitečný výsledek cílově do 500 ms; delší hledání ihned oznámí průběh.
- 100 000 zpráv musí být procházetelných bez načtení všech těl do paměti.

Jde o cíle pro benchmark, ne o nepodloženou garanci „0 ms“.

# 11. Přístupnost — závazné požadavky

## 11.1 Obecné zásady

- Každý ovládací prvek má správný název, roli, hodnotu, stav a popis, kde je potřebný.
- Popisky jsou programově propojené s poli.
- Pořadí Tab odpovídá logickému pořadí; žádné focus trap.
- Dialog má předvídatelné potvrzení, zrušení a zavření.
- Pozadí nikdy nekrade fokus.
- Hlášení jsou krátká, deduplikovaná a prioritizovaná; uživatel je může přerušit.
- Jednopísmenné zkratky jsou ve výchozím stavu vypnuté.
- Stav nesmí být vyjádřen pouze barvou nebo ikonou.
- Respektovat vysoký kontrast, systémové měřítko textu a nastavení zobrazení.
- Braillský řádek musí dostávat smysluplné popisky a stavy; nesmí být závislý na vlastní hlasové integraci.

## 11.2 Screen readery

Použít primárně standardní OS accessibility API a wxWidgets podporu. Windows se testuje s NVDA, JAWS a Narrator; Linux s Orca přes AT-SPI2. Vendor-specific speech bridge je volitelný doplněk až po prokázání konkrétní mezery. Aplikace musí být plně ovladatelná i bez něj.

## 11.3 Oznámení

Kategorie: `critical`, `important`, `normal`, `progress`. Kritické bezpečnostní a ztrátové stavy mohou přerušit řeč; běžný průběh nikoliv. Opakované stejné hlášení se slučuje. Oznámení obsahuje dost kontextu, aby dávalo smysl bez změny fokusu.

## 11.4 Akceptační matice

Každý hlavní workflow se ověří klávesnicí, NVDA, JAWS, Narrator, Orca a braillským řádkem tam, kde je platforma dostupná. Testy se evidují podle OS, verze čtečky, wxPython/wxWidgets a očekávaného/výsledného chování. Nevyřešená chyba, která brání dokončení hlavního workflow, blokuje vydání.

Povinné workflow: první spuštění a přidání účtu; navigace složek; čtení zprávy a hlaviček; přílohy; psaní/odeslání/zrušení; hledání; práce offline; obnova po chybě připojení; nastavení zkratek.

# 12. Composer, koncepty a podpisy

Pořadí polí: účet Od, Komu, Kopie, Skrytá kopie, Předmět, Přílohy, volby zabezpečení (až budou implementovány), Tělo, Odeslat.

- Autocomplete kontaktů oznamuje jméno i adresu a umožní jednoznačný výběr.
- Bcc je dostupné explicitním tlačítkem/akcí; nesmí sdílet zkratku s adresářem.
- Chybějící předmět vyvolá potvrzení, nikoliv tvrdé zablokování.
- Detektor zapomenuté přílohy je pouze nápověda; nesmí tvrdit, že příloha chybí s jistotou.
- Velikostní varování je konfigurovatelné a upozorní, že limit serveru/příjemce se liší.
- Autosave používá debounce a revize; výchozí interval je 30 sekund nečinnosti a uložení při bezpečných lifecycle událostech.
- Zavření s neuloženými změnami nabízí uložit, zahodit, pokračovat.
- Podpis je navázán na účet a vkládá se na definované místo. Přepnutí účtu nesmí podpis duplikovat. Odpověď/přeposlání respektuje uživatelské nastavení citované části.
- Automatické zaškrtnutí PGP/S/MIME není povoleno. Až bude šifrování dostupné, UI ukáže konkrétní klíč/certifikát, důvěru, platnost a příjemce a vyžádá informované potvrzení.

# 13. Menu a výchozí klávesové zkratky

Všechny příkazy jsou definované v centrálním Action Registry. Menu, kontextová menu, zkratky a nápověda se generují z něj. Zkratka je aktivní jen ve svém scope. Pokud je fokus v textovém poli, běžné editační příkazy mají přednost.

Výchozí mapování:

| Akce | Zkratka | Scope |
|---|---|---|
| Nová zpráva | Ctrl+N | GLOBAL |
| Nová složka | Ctrl+Shift+N | FOLDER |
| Odeslat a přijmout | F5 | GLOBAL |
| Odeslat frontu | Ctrl+M | GLOBAL |
| Otevřít EML | Ctrl+O | GLOBAL |
| Uložit zprávu jako | Ctrl+Shift+S | READER |
| Tisk | Ctrl+P | READER |
| Hledat ve zprávách | Ctrl+Shift+F | GLOBAL |
| Najít v otevřeném textu | Ctrl+F | TEXT/READER |
| Další výsledek hledání | F3 | SEARCH |
| Rychlý filtr | Ctrl+K | MESSAGE_LIST |
| Strom složek | Ctrl+1 | GLOBAL |
| Seznam zpráv | Ctrl+2 | GLOBAL |
| Náhled zprávy | Ctrl+3 | GLOBAL |
| Přepnout náhled | F8 | GLOBAL |
| Seřadit podle data | F12 | MESSAGE_LIST |
| Přepnout vlákna | G | MESSAGE_LIST, default disabled |
| Označit přečteno/nepřečteno | Ctrl+Q | MESSAGE_LIST |
| Hvězdička | žádná jednopísmenná defaultní | MESSAGE_LIST |
| Smazat do koše | Delete | MESSAGE_LIST |
| Trvale smazat | Shift+Delete | MESSAGE_LIST, potvrzení |
| Přesunout do složky | Ctrl+Shift+V | MESSAGE_LIST |
| Kopírovat do složky | Ctrl+Shift+Y | MESSAGE_LIST |
| Odpovědět | Ctrl+R | READER |
| Odpovědět všem | Ctrl+Shift+R | READER |
| Přeposlat | Ctrl+L | READER |
| Odeslat v editoru | Ctrl+Enter | COMPOSER |
| Připojit soubor | Ctrl+Shift+A | COMPOSER |
| Zobrazit/skrýt Bcc | Ctrl+Shift+B | COMPOSER |
| Adresář | Ctrl+Shift+O | GLOBAL |
| Správce zkratek | Ctrl+Alt+K | GLOBAL |
| Nastavení | Ctrl+, | GLOBAL |
| Nápověda | F1 | GLOBAL |
| Odkazy ve zprávě | Alt+2 | READER |
| Přílohy ve zprávě | Alt+1 | READER |

`Ctrl+S` je v editoru konceptu vyhrazeno pro uložení konceptu; v readeru se nepoužívá. Uložení přílohy se provádí z kontextového menu přílohy a nemá globální Ctrl+S. Jednopísmenné `M`, `S`, `J`, `G` jsou vypnuté z výroby a lze je jednotlivě zapnout. `Ctrl+Z` v composeru ruší běžnou editaci; zrušení odeslání má vlastní jednoznačnou akci a hlášení, aby se nemíchalo s undo textu.

Action Registry obsahuje `action_id`, lokalizovaný název, popis, scope, default shortcut, enabled, availability predicate, handler, undo policy, destructive/security classification a šablonu oznámení. CI kontroluje duplicitní ID, konfliktní zkratky, chybějící handlery a překlady.

# 14. Vyhledávání, vlákna a pravidla

- Hledání pokrývá dostupné indexované údaje: odesílatel, příjemce, předmět, tělo a název přílohy.
- Filtry: účet, složka, datum, nepřečtené, hvězdička, příloha.
- Zobrazit rozsah hledání, aktivní filtry a počet výsledků.
- Hledání lze zrušit; chybějící těla se nesmí vydávat za prohledaná.
- FTS index je uvnitř šifrované databáze; žádný plaintext index mimo ni.
- Vlákna používají Message-ID, In-Reply-To a References; při chybějících/duplicitních hlavičkách nabídnou bezpečný fallback. Uživatel může přepnout na plochý seznam.
- Složitější pravidla se spouští pouze nad jasně definovaným lokálním nebo serverovým rozsahem. Automatické mazání a přeposílání vyžaduje explicitní potvrzení při vytvoření pravidla.

# 15. Import a export

- EML: import/export jedné zprávy včetně hlaviček a MIME struktury, pokud možno beze změny původních bajtů při exportu raw.
- MBOX: import/export s jasným výběrem formátu varianty, kontrolou velikosti a průběhem; chybná položka nesmí zastavit celý import.
- VCF: import/export kontaktů; kontrola duplicit a náhled změn před importem.
- Import vždy nejprve analyzuje soubory a zobrazí souhrn. Nepřepisuje existující data bez potvrzení.
- Export citlivých dat upozorní, zda výstup není šifrovaný. Výchozí exportní složka nesmí být skrytá ani nejasná.

# 16. Nastavení, lokalizace a logování

- Nastavení je verzované a oddělené od tajemství a protokolového stavu.
- Čeština používá gettext, správné české plurály a lokální formát data/času/čísel.
- Akcelerátory menu se po překladu automaticky kontrolují na kolize.
- Logy jsou strukturované: timestamp, severity, component, event code, correlation ID.
- Hesla a tokeny se nikdy nelogují. Těla zpráv a předměty se nelogují ve výchozím nastavení.
- Diagnostický balíček má před exportem náhled a redakci; uživatel vidí, co odešle.
- Logy mají rotaci a limit velikosti.

# 17. Hrozby a bezpečnostní požadavky

Chráněná aktiva: přihlašovací údaje, tokeny, databáze, zálohy, těla zpráv, přílohy, kontakty, soukromé klíče a aktualizační kanál.

Předpokládané hrozby: phishing, škodlivé MIME/přílohy, síťový útočník, kompromitovaný server, malware pod stejným uživatelem, odcizené zařízení, únik logů/diagnostiky, kompromitovaná závislost nebo aktualizace.

Povinné kontroly:
- TLS validace bez downgrade.
- OS-backed secret store a šifrovaná databáze.
- Limity parsování a sanitizace nedůvěryhodného obsahu.
- Žádné automatické vzdálené zdroje ani spouštění příloh.
- Kontrola závislostí a bezpečnostní aktualizace.
- Podepsané release artefakty a ověřování podpisů.
- Revize unsafe Rust a FFI hranic.
- Žádné tvrzení, že SPF/DKIM/DMARC nebo antivirová kontrola zaručují bezpečnost.

Kryptografie se implementuje pouze přes zavedené knihovny. Matematicky platný podpis není automaticky důvěryhodná identita. Klíč přiložený v příchozí zprávě se automaticky nedůvěřuje.

# 18. Testování a definice dokončení

## 18.1 Testovací vrstvy

1. Rust unit testy doménových pravidel a stavových automatů.
2. Repository testy nad dočasnou šifrovanou DB.
3. IMAP/SMTP integrační testy nad kontrolovanými test servery.
4. Python UI testy navigace, fokusu, dialogů a action dispatch.
5. End-to-end testy reálných workflow.
6. Manuální testy odečítačů a braillských řádků.
7. Security testy MIME, URL, TLS, názvů souborů, limitů a úniků tokenů.
8. Výkonnostní testy s velkými mailboxy.

## 18.2 Povinné hraniční scénáře

Výpadek sítě v každé fázi IMAP/SMTP; pád procesu během migrace, autosave a změny outboxu; změna UIDVALIDITY; odvolaný OAuth token; SMTP timeout po DATA; souběžná změna flags; duplicitní/chybějící Message-ID; chybné MIME; path traversal; archive bomb; plný disk; zamčená/poškozená DB; neúspěšná záloha; připojení/odpojení odečítače za běhu; zavření dialogu během operace.

## 18.3 Definition of Done

Funkce je hotová pouze tehdy, když má akceptační kritéria, testy, klávesnicové ovládání, ověřenou odečítačovou/braillskou odezvu, správné zrušení a chyby, bezpečné logování, lokalizaci a dokumentaci. Závažná chyba přístupnosti v hlavním workflow blokuje vydání.

# 19. Instalace, sestavení a distribuce

- Repo obsahuje uzamčené závislosti, CI, lint, formatter a reprodukovatelný build postup.
- Windows: podepsaný instalátor, správná registrace odinstalace a jasné zacházení s uživatelskými daty.
- Linux: balíček pro referenční distribuci a dokumentace runtime závislostí; další formáty až po ověření přístupnosti a secret store integrace.
- Aktualizátor nesmí instalovat artefakt bez ověřeného podpisu. Pokud ověřování/rollback není připraven, aktualizace se provádí ručně přes podepsaný instalátor.
- Instalátor, první spuštění, odinstalace i obnova musí být ovladatelné klávesnicí a odečítačem.
- Odinstalace se výslovně zeptá, zda ponechat lokální databázi a zálohy.

# 20. Doporučená struktura repozitáře

```text
easymail/
├── Cargo.toml
├── Cargo.lock
├── pyproject.toml
├── README.md
├── SECURITY.md
├── CONTRIBUTING.md
├── docs/
│   ├── product-requirements.md
│   ├── architecture.md
│   ├── threat-model.md
│   ├── accessibility-test-plan.md
│   ├── protocol-behavior.md
│   ├── database-schema.md
│   ├── release-checklist.md
│   └── decisions/
├── crates/
│   ├── easymail-core/
│   ├── easymail-storage/
│   ├── easymail-imap/
│   ├── easymail-smtp/
│   ├── easymail-auth/
│   ├── easymail-mime/
│   ├── easymail-crypto/
│   └── easymail-python/
├── python/easymail/
│   ├── app.py
│   ├── ui/
│   ├── accessibility/
│   ├── actions/
│   ├── localization/
│   └── resources/
├── migrations/
├── tests/
│   ├── fixtures/
│   ├── integration/
│   ├── security/
│   ├── performance/
│   └── accessibility/
└── packaging/
    ├── windows/
    └── linux/
```

# 21. Implementační plán a výstupy

## Etapa 0 — ověření proveditelnosti

Výstupy:
- wxPython prototyp hlavního okna otestovaný s NVDA, JAWS/Narrator a Orca na cílových OS.
- PyO3/Tokio prototyp s bezpečným předáním událostí a ukončením.
- SQLCipher prototyp ověřující FTS5, OS key store, backup a restore.
- IMAP UIDVALIDITY a SMTP ambiguity prototyp.
- Rozhodovací záznamy s výsledky a verzemi.

**Brána:** žádný nevyřešený blokující problém v přístupnosti, šifrování nebo FFI.

## Etapa 1 — základ aplikace

Repo, CI, typed DTO, Rust fasáda, šifrovaná DB, migrace, key store, logování, hlavní okno a Action Registry.

**Brána:** aplikace se spustí, bezpečně odemkne DB, ukončí se a projde přístupnostní smoke test.

## Etapa 2 — čtení pošty

Jeden IMAP účet, složky, hlavičky, flags, těla, seznam, přílohy, offline cache a reconnect.

**Brána:** lze spolehlivě číst velkou schránku klávesnicí a odečítačem.

## Etapa 3 — odesílání

Composer, kontakty, přílohy, koncepty, SMTP outbox, retry, nejistý výsledek a undo-send.

**Brána:** koncept se neztratí a nejisté odeslání nevytvoří automatickou duplicitu.

## Etapa 4 — každodenní produktivita

Více účtů, OAuth2, hledání, filtry, vlákna, import/export, nastavení a zkratky.

**Brána:** hlavní workflow fungují u podporovaných poskytovatelů.

## Etapa 5 — bezpečnostní rozšíření

Bezpečné HTML po auditu, OpenPGP integrace, pokročilá kontrola odkazů, externí bezpečnostní revize.

**Brána:** každé bezpečnostní tvrzení má test a popsané limity.

## Etapa 6 — stabilizace vydání

Testovací matice, benchmarky, crash recovery, instalátory, podpisy, aktualizace, zálohy/obnova a dokumentace.

**Brána:** splněna Definition of Done a release checklist.

# 22. Povinné projektové artefakty

Před zahájením plného vývoje musí repozitář obsahovat:

1. `README.md` — účel, podporované platformy, rychlý start a build.
2. `docs/product-requirements.md` — tato specifikace nebo její strojově/strukturálně rozdělená podoba.
3. `docs/architecture.md` — komponentový diagram, datové toky a lifecycle.
4. `docs/threat-model.md` — aktiva, hrozby, kontroly a zbytková rizika.
5. `docs/accessibility-test-plan.md` — konkrétní testy a výsledky pro každou čtečku.
6. `docs/protocol-behavior.md` — IMAP/SMTP chování, retry a konflikty.
7. `docs/database-schema.md` — ER diagram, migrace a retention.
8. `docs/release-checklist.md` — sestavení, podpis, testy, záloha a rollback.
9. `SECURITY.md` — bezpečné hlášení zranitelností a podporované verze.
10. Rozhodovací záznamy ADR pro všechny významné změny architektury.

# 23. Pravidla pro vývojáře a AI coding agenty

Tato pravidla jsou závazná pro člověka i automatizovaný nástroj, který bude na projektu pracovat:

- Neimplementovat funkci pouze jako menu položku nebo maketu; dokončit backend, persistence, UI, přístupnost, chyby a testy.
- Neprovádět rozsáhlé přepisy bez testů a malých kontrolovatelných změn.
- Před změnou veřejného DTO aktualizovat schéma, Rust typy, Python bindingy a kompatibilitní testy.
- Nevkládat tajemství, skutečné e-mailové účty ani osobní zprávy do repozitáře, fixture nebo logu.
- Nikdy nevypínat TLS validaci kvůli „rychlému zprovoznění“.
- Nikdy nepoužívat nebezpečný HTML renderer nebo spouštět přílohu kvůli pohodlí.
- Nepřidávat novou závislost bez zdůvodnění, kontroly licence, údržby a bezpečnostního stavu.
- Každá oprava chyby má regresní test.
- Každá změna UI se ověří klávesnicí a alespoň jedním relevantním odečítačem; změny hlavních workflow celou příslušnou maticí.
- Všechny veřejné funkce, chybové kódy, tabulky a migrace musí mít dokumentovaný účel.
- Pokud zadání odporuje této specifikaci nebo je bezpečnostně nejednoznačné, agent nesmí hádat: uvede konflikt, navrhne varianty a vyžádá rozhodnutí.
- Neoznačovat prototyp, mock nebo neotestovanou funkci jako hotovou.

# 24. Release checklist

Vydání lze označit jako stabilní pouze pokud jsou všechny položky splněny:

- [ ] Čistý build z dokumentovaného prostředí.
- [ ] Závislosti uzamčené a auditované.
- [ ] Databáze skutečně šifrovaná; ověřen backup/restore.
- [ ] Žádná tajemství v logu, konfiguraci ani crash reportu.
- [ ] IMAP UIDVALIDITY, reconnect a offline konflikty otestovány.
- [ ] SMTP timeout po DATA a `DELIVERY_UNKNOWN` otestovány.
- [ ] Koncepty přežijí pád aplikace.
- [ ] MIME limity a škodlivé přílohy otestovány.
- [ ] TLS selhání se neobchází.
- [ ] Klávesnicí lze dokončit všechna hlavní workflow.
- [ ] Přístupnost ověřena podle podporované matice.
- [ ] Braillské výstupy obsahují stavy a popisky.
- [ ] Výkonové cíle změřeny na referenčním stroji.
- [ ] Migrace z předchozí verze a rollback/obnova otestovány.
- [ ] Instalátor a odinstalace přístupné.
- [ ] Release artefakty podepsány a podpis ověřen.
- [ ] Dokumentace, changelog a známé limity zveřejněny.

# 25. Závěrečné pravidlo

Prioritou EasyMail není množství funkcí, ale spolehlivé dokončení skutečných e-mailových úloh. Aplikace musí být bezpečná, předvídatelná a plně ovladatelná bez myši. Nejprve se dokončí malý end-to-end řez — přidání účtu, načtení složky, přečtení zprávy, vytvoření konceptu a odeslání — a teprve po jeho ověření se rozšiřuje zbytek produktu.

# 26. Úplná struktura menu

Menu se vytváří z Action Registry. Následující položky jsou závazný rozsah 1.0; položka může být dočasně disabled, pokud její funkce není v daném kontextu dostupná. Nesmí se zobrazovat jako funkční, pokud nemá handler.

## 26.1 Soubor

- Nová zpráva — `msg.new`, Ctrl+N.
- Nová složka — `folder.new`, Ctrl+Shift+N.
- Odeslat a přijmout vše — `sync.all`, F5.
- Odeslat zprávy ve frontě — `sync.outbox`, Ctrl+M.
- Pracovat offline — `app.offline_toggle`, zaškrtávací položka.
- Otevřít uloženou zprávu (.eml) — `file.open_eml`, Ctrl+O.
- Uložit zprávu jako — `file.save_as`, Ctrl+Shift+S v readeru.
- Import a export — `file.import_export`.
- Správa účtů — `tools.accounts`.
- Tisk — `file.print`, Ctrl+P v readeru.
- Konec — `app.exit`, Alt+F4.

## 26.2 Úpravy

- Zpět — `edit.undo`, Ctrl+Z; pouze pro editaci textu/konceptu.
- Znovu — `edit.redo`, Ctrl+Y.
- Vyjmout, Kopírovat, Vložit, Vybrat vše — standardní systémové příkazy podle fokusu.
- Najít v textu — `edit.find_in_msg`, Ctrl+F.
- Najít další — `edit.find_next`, F3.
- Hledat ve všech zprávách — `edit.search_messages`, Ctrl+Shift+F.
- Rychlý filtr seznamu — `edit.quick_filter`, Ctrl+K.
- Smazat do koše — `msg.delete`, Delete.
- Trvale smazat — `msg.delete_permanent`, Shift+Delete, vždy potvrdit.
- Vlastnosti složky — `folder.properties`, Alt+Enter.

## 26.3 Zobrazit

- Rozložení: zobrazit/skrýt náhled (F8), stavový řádek, kompaktní braillské zobrazení.
- Seřadit podle: datum, odesílatel, předmět, velikost, stav přečtení; vzestupně/sestupně.
- Seskupit do konverzací — `view.toggle_threads`, G (výchozí vypnuto).
- Filtr: všechny, nepřečtené, s hvězdičkou, s přílohou.
- Tělo zprávy: prostý text; bezpečné HTML pouze pokud je v daném buildu schváleno bezpečnostním auditem.
- Seznam odkazů — `view.extract_links`, Alt+2.
- Zdroj a hlavičky zprávy — `view.raw_source`, Ctrl+U; zobrazit jako inertní text.

## 26.4 Zpráva

- Nová zpráva, Odpovědět, Odpovědět všem, Přeposlat.
- Přesunout do složky, Kopírovat do složky.
- Označit jako přečtené/nepřečtené, vše ve složce jako přečtené, přidat/odebrat hvězdičku, označit jako spam, není spam.
- Přidat odesílatele do adresáře.
- Vytvořit pravidlo podle odesílatele.

## 26.5 Nástroje

- Adresář kontaktů — Ctrl+Shift+O.
- Správce klávesových zkratek — Ctrl+Alt+K.
- Pravidla a filtry zpráv.
- Vyprázdnit koš — potvrzení s počtem zpráv a názvem účtu.
- Údržba databáze — dostupná pouze po bezpečném checkpointu a s ověřenou zálohou.
- Možnosti a nastavení — Ctrl+,.

## 26.6 Nápověda

- Přehled aktivních klávesových zkratek — F1.
- Test čtečky obrazovky a zvuku.
- Protokol událostí.
- O aplikaci EasyMail — název, verze, licence, copyright © Martin Baláž 2026 a informace o komponentách třetích stran.

# 27. Povinné dialogy a jejich chování

## 27.1 Průvodce přidáním účtu

Pořadí prvního kroku:
1. Zobrazované jméno (nepovinné).
2. E-mailová adresa (povinná; validace parserem, nikoliv pouhým hledáním znaku `@`).
3. Způsob přihlášení: automaticky doporučit / ruční nastavení.
4. Heslo pouze tehdy, pokud zvolený server a metoda bezpečně podporují heslové přihlášení.
5. Tlačítko Otestovat a připojit.

Po autodetekci se zobrazí nalezený poskytovatel, IMAP/SMTP host, port, TLS a metoda autentizace. Nejednoznačný výsledek vyžaduje potvrzení nebo ruční nastavení. Heslo se po předání backendu vymaže z ovládacího prvku. Dialog během operace oznamuje stav, blokuje opakované odeslání a nabízí skutečné zrušení.

## 27.2 OAuth dialog

Zobrazí účet, poskytovatele, požadovaná oprávnění a tlačítko „Otevřít prohlížeč a přihlásit se“. Po spuštění oznámí čekání na návrat z prohlížeče. Má timeout, zrušení a samostatné stavy: čeká na prohlížeč, autorizace zamítnuta, vypršel čas, callback neplatný, token uložen, chyba uložení tokenu. Dialog se zavře pouze po dokončení korelovaného requestu.

## 27.3 Správce zkratek

Ovládací prvky v pořadí:
1. Hledat akci nebo zkratku.
2. Bezpečný režim jednopísmenných zkratek (výchozí zapnuto, tedy jednopísmenné zkratky vypnuté).
3. Tabulka: Akce, Kategorie/scope, Aktuální zkratka, Stav, Výchozí.
4. Změnit zkratku.
5. Zapnout/vypnout.
6. Obnovit výchozí u vybrané.
7. Obnovit vše.
8. Uložit a zavřít / Zrušit.

Dialog zachytává kombinaci kláves, oznamuje ji a kontroluje konflikty v překrývajících se scope. Rezervované klávesy Tab, Shift+Tab, Escape, Alt+F4 a klávesy nezbytné pro odečítač nelze přiřadit. Konflikt lze vyřešit přepsáním původní akce pouze po potvrzení. Uložení znovu sestaví akcelerátory a menu; změna se projeví bez restartu.

## 27.4 Nastavení

Kategorie:
- Obecné: jazyk, potvrzování, start aplikace, zavírání do systémové oblasti (pokud bude implementováno).
- Zobrazení: panely, šířky sloupců, řazení, hustota, Braille režim.
- Přístupnost: četnost oznámení, bezpečný režim zkratek, délka/forma stavových hlášení.
- Synchronizace: interval, přednačítání těl, limity cache, offline režim.
- Soukromí a bezpečnost: vzdálený obsah (default blokován), potvrzení podezřelých odkazů, diagnostika.
- Skládání zpráv: výchozí účet, podpis, prodleva odeslání, upozornění na přílohy.
- Úložiště: umístění dat, záloha, obnova, retention.

Každé nastavení má popis, výchozí hodnotu a informaci, zda vyžaduje restart. Citlivé volby vyžadují potvrzení a nesmí být aktivovány pouhým posunem fokusu.

## 27.5 Správce účtů

Tabulka účtů zobrazuje zobrazované jméno, adresu, poskytovatele, stav připojení a poslední úspěšnou synchronizaci. Akce: Přidat, Upravit, Otestovat, Synchronizovat, Pozastavit, Odebrat. Odebrání nabízí volbu ponechat nebo smazat lokální data; vzdálená data se nikdy nemažou bez samostatné výslovné akce.


## 27.6 Rozpoznání typu účtu a poskytovatele

Průvodce přidáním účtu MUST rozlišovat poskytovatele i typ identity. Nesmí rozhodovat pouze podle textu domény e-mailové adresy. Doména může používat vlastní MX/IMAP infrastrukturu, Google Workspace nebo Microsoft 365 a samotná podobnost adresy není důkazem.

### Podporované profily v první verzi

| Profil | Způsob ověření | Poznámka |
|---|---|---|
| Seznam.cz | IMAP/SMTP s heslem nebo aplikačním heslem, pokud jej poskytovatel pro daný účet vyžaduje | Automatická konfigurace známých serverů; heslo se nesmí zkoušet jako náhrada za OAuth u jiného poskytovatele. |
| Gmail – osobní účet | OAuth2 | Přihlášení v systémovém prohlížeči na oficiální stránce Google. |
| Google Workspace – pracovní/školní účet | OAuth2 | Stejný uživatelský postup jako Gmail; přístup může omezit nebo vyžadovat schválení správce organizace. |
| Outlook.com – osobní účet | OAuth2 | Přihlášení přes oficiální Microsoft identity platform. |
| Microsoft 365 – pracovní/školní účet | OAuth2 | Respektovat tenant organizace, podmíněný přístup, MFA a případný souhlas správce. |
| Ostatní IMAP/SMTP poskytovatelé | Automatická detekce a bezpečné ruční nastavení | Použít jen autentizační metodu, kterou daný server skutečně podporuje. |

### Rozhodovací postup

1. Uživatel zadá e-mailovou adresu.
2. EasyMail provede lokální předběžné rozpoznání známých domén. Výsledek označí jako návrh, nikoliv jako potvrzený typ účtu.
3. Pro neznámé nebo vlastní domény provede bezpečnou autodetekci podporovaných nastavení, případně nabídne ruční konfiguraci. Detekce nesmí odesílat heslo na neověřený server.
4. U Google a Microsoftu se použije příslušný oficiální OAuth autorizační endpoint a standardní mechanismus výběru účtu. Uživatel se může přihlásit jiným účtem, než napovídá zadaná adresa; po návratu se proto ověří identita z tokenu a zobrazí se skutečně autorizovaná adresa.
5. Pokud poskytovatel nebo typ účtu nelze spolehlivě určit, EasyMail se zeptá na poskytovatele nebo nabídne ruční nastavení. Nesmí tiše zvolit nesprávný endpoint.
6. Po úspěšné autorizaci EasyMail ověří, že autorizovaná identita odpovídá účtu, který uživatel přidává. Při neshodě zobrazí obě adresy a vyžádá si výslovné potvrzení nebo umožní návrat.

### OAuth2 – technické požadavky

- Použít Authorization Code Flow s PKCE (S256), `state` a korelací callbacku s konkrétním požadavkem.
- Autorizaci provádět v systémovém prohlížeči; nikdy nevkládat přihlašovací stránku Google/Microsoft do interního webového pohledu aplikace.
- Požadovat pouze nejmenší oprávnění nutná pro funkce EasyMailu. Oprávnění pro IMAP a SMTP musí být výslovně zdokumentována a nesmí být zaměňována za plný přístup k celému účtu.
- Použít oficiální OAuth konfiguraci a klientskou registraci EasyMailu pro příslušného poskytovatele. Konkrétní client ID, redirect URI, schválení a publikační požadavky se spravují v procesu sestavení a vydání; uživatel je nemá ručně vytvářet.
- U Microsoftu podporovat osobní účty i organizační tenanty v rozsahu povoleném registrací aplikace. Respektovat tenant-specific nebo multi-tenant politiku a chyby `consent_required`, `admin_consent_required`, MFA a Conditional Access převést na srozumitelné pokyny.
- U Google Workspace respektovat omezení správce, stav důvěry aplikace a případné schválení OAuth klienta. Chybu blokace správcem nevydávat za chybné heslo.
- Access token používat pouze do jeho expirace; obnovování provádět refresh tokenem, pokud jej poskytovatel vydá. Odvolání souhlasu, neplatný refresh token nebo změnu hesla/bezpečnostní politiky oznámit a nabídnout opětovné přihlášení.
- Tokeny ukládat výhradně do systémového úložiště přihlašovacích údajů. Do logů nikdy nezapisovat tokeny, autorizační kódy, hesla ani celé callback URL obsahující citlivé parametry.
- Při odebrání účtu odstranit jeho lokálně uložené tokeny. Odvolání vzdáleného souhlasu je samostatná volitelná akce a musí být uživateli jasně vysvětlena.

### Chybové stavy a přístupnost

OAuth dialog musí oznamovat jednotlivé stavy odečítači: otevírání prohlížeče, čekání na dokončení, uživatel zrušil přihlášení, vypršel čas, přístup zamítl poskytovatel, vyžaduje se správce organizace, autorizována jiná adresa, token uložen a chyba uložení tokenu. Každý stav musí mít dostupné tlačítko Zrušit, Opakovat nebo Přihlásit znovu podle situace. Opakování nesmí vytvářet souběžné autorizační pokusy.

### Zásadní bezpečnostní pravidlo

Pokud OAuth přihlášení selže, EasyMail nesmí automaticky nabídnout zadání běžného hesla jako náhradní cestu. Nejprve zobrazí konkrétní příčinu a doporučený další krok. Přepnutí na jinou metodu autentizace je možné pouze tehdy, pokud ji poskytovatel pro daný účet výslovně podporuje a uživatel ji sám zvolí.

# 28. Výchozí konfigurační hodnoty

| Nastavení | Výchozí hodnota |
|---|---|
| Jazyk | cs-CZ |
| Zobrazení těla | Prostý text |
| Vzdálené obrázky | Blokovat |
| HTML | Vypnuto, dokud není schváleno auditem |
| Stahování hlaviček | Automaticky |
| Stahování těla | Při otevření |
| Přednačítání těla | Vypnuto |
| Stahování příloh | Na vyžádání |
| Autosave konceptu | Po 30 s nečinnosti |
| Undo-send | 5 s; rozsah 0–30 s |
| Jednopísmenné zkratky | Vypnuto |
| Potvrzení trvalého smazání | Zapnuto, nelze vypnout |
| Automatické načítání vzdáleného obsahu | Nikdy |
| Opakování SMTP při nejistém výsledku | Nikdy automaticky |
| Synchronizace | Při startu, ručně a následně podle uživatelsky nastavitelného intervalu; IDLE pokud dostupné |
| Logování obsahu zpráv | Vypnuto |
| Šifrování databáze | Povinné |

# 29. Kritéria převzetí první funkční verze

První interní alfa verze musí umět celý tento scénář bez ručních zásahů do databáze:

1. Uživatel spustí aplikaci a odemkne lokální šifrované úložiště.
2. Přidá jeden IMAP/SMTP účet přes OAuth nebo bezpečné ruční nastavení.
3. Aplikace zobrazí strom složek a stáhne hlavičky Inboxu.
4. Uživatel se přesune pouze klávesnicí do seznamu a otevře zprávu.
5. Odečítač oznámí odesílatele, předmět, datum, bezpečnostní souhrn a tělo.
6. Uživatel uloží přílohu do zvolené složky a aplikace bezpečně oznámí výsledek.
7. Uživatel vytvoří koncept, zavře editor, znovu jej otevře a obsah zůstane zachován.
8. Uživatel odešle zprávu; aplikace ji uloží do outboxu, odešle a po potvrzení označí jako odeslanou.
9. Při odpojení sítě zůstane koncept zachován a odchozí zpráva bezpečně čeká.
10. Po restartu aplikace se obnoví stav, databáze zůstane čitelná a nedojde k duplicitnímu odeslání.

Tento scénář se automatizuje všude, kde je to technicky možné, a ručně ověří s odečítači. Teprve po jeho splnění se přidávají další funkce.

---

**Konec závazné specifikace EasyMail 3.0.**
