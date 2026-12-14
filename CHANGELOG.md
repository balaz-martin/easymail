# Changelog

Všechny významné změny EasyMail. Formát vychází z
[Keep a Changelog](https://keepachangelog.com/cs/1.1.0/), verze podle
[PEP 440](https://peps.python.org/pep-0440/) (`1.0.0b1` = `1.0.0-beta.1`).

## [1.0.0-beta.2] – 2026-12-14

Druhé předběžné vydání, **jen pro Windows 11 x64**, instalátor stále
**není podepsaný** (ADR 0007).

### Přidáno

* Automatické nastavení účtů u dalších českých poskytovatelů: **Centrum.cz**,
  **Atlas.cz** a **Volný.cz** (IMAP a SMTP přes SSL/TLS, přihlášení heslem).
  Poskytovatel se navrhne podle e-mailové adresy. Účet se uloží až po
  úspěšném testu přihlášení k příchozímu i odchozímu serveru. Atlas.cz
  odesílá přes `smtp.centrum.cz` (vlastní server SMTP nemá).
* Volba Seznam.cz v průvodci účtem výslovně uvádí i Email.cz a Post.cz
  (rozpoznávaly se už dříve).
* Gmail pro testery: registrace EasyMail u Googlu zatím není ověřená
  (testovací režim, nejvýše 100 účtů Google zařazených mezi testery).
  Okno přihlášení předem vysvětlí stránku „Google tuto aplikaci neověřil“,
  co na ní zvolit a že je nutné zaškrtnout přístup ke Gmailu, a zeptá se,
  zda pokračovat. Upozorní také, že Google v testovacím režimu ukončí
  přihlášení po 7 dnech.
* Když na stránce Googlu s oprávněními přístup ke Gmailu nezaškrtnete,
  EasyMail přihlášení odmítne s vysvětlením a nabídne Zkusit znovu, místo
  aby přidal účet, který by nefungoval.
* Gmail s heslem pro aplikace (ADR 0017): nová volba v průvodci účtem pro
  ty, kdo nejsou mezi testery nebo se nechtějí každý týden znovu přihlašovat.
  Průvodce vysvětlí, jak heslo pro aplikace v účtu Google vytvořit, mezery
  v hesle vynechá a účet uloží až po úspěšném testu přihlášení. Správa účtů
  takové účty označí „Gmail (heslo pro aplikace)“.

### Změněno

* U existujícího účtu nejde v průvodci změnit způsob přihlášení (přes
  prohlížeč ↔ heslo); účet je potřeba odebrat a přidat znovu.

### Poznámky

* Tiscali.cz nemá automatické nastavení: nemá IMAP a POP3 funguje jen
  bez šifrování. Lze ho nastavit ručně (Jiný poskytovatel) po varování
  o nešifrovaném spojení.

## [1.0.0-beta.1] – 2026-12-01

První veřejné předběžné vydání, **jen pro Windows 11 x64**. Instalátor
**není podepsaný** (zatím nemáme certifikát pro podepisování kódu, ADR 0007),
proto ho Windows SmartScreen označí jako aplikaci od neznámého vydavatele.
Není to stabilní verze: release checklist (specifikace §24) ještě není splněný
(viz [Známá omezení](docs/releases/v1.0.0-beta.1.md#známá-omezení)).

### Přidáno

* Účty IMAP, POP3 a SMTP přes TLS (implicitní TLS i STARTTLS, certifikát se
  vždy ověřuje, bez downgradu). POP3 nechává zprávy na serveru. Nešifrované
  spojení jen pro testování a jen po výslovném varování (ADR 0011).
* Hesla a hesla aplikací ve Správci přihlašovacích údajů Windows; OAuth 2
  (PKCE, systémový prohlížeč) pro Gmail a Microsoft 365. Vydaný instalátor
  obsahuje registraci jen pro Google; přihlášení u Microsoftu oznámí, že
  sestavení registraci nemá.
* Šifrovaná místní databáze SQLCipher s fulltextovým vyhledáváním (FTS5),
  náhodný klíč ve Správci přihlašovacích údajů; ověřované šifrované zálohy
  (ruční i automatické) a obnova při dalším startu.
* Synchronizace IMAP: strom složek, přírůstkové stahování podle UID,
  UIDVALIDITY, IMAP IDLE na doručené poště všech účtů, velké složky po
  stránkách.
* Práce se zprávami: přečteno, hvězdička, přesun, kopie, smazání do Koše,
  trvalé smazání, vysypání Koše, správa složek; pravidla pro novou poštu.
* Čtení v prostém textu, hlavičky, souhrn zabezpečení (SPF / DKIM / DMARC
  vysvětlené česky), seznam odkazů s upozorněním na podezřelé, přílohy,
  zdroj zprávy, uložení jako .eml. Vzdálený obsah se nikdy nenačítá
  automaticky; HTML jen jako experimentální volitelné zobrazení (ADR 0010).
* Psaní, odpověď, odpověď všem, přeposlání, podpisy, trvalé koncepty,
  doplňování adres z adresáře kontaktů.
* Trvalá fronta K odeslání s možností zrušit odeslání; zpráva s nejistým
  doručením (`DELIVERY_UNKNOWN`) se nikdy neodesílá znovu automaticky.
* Offline režim: uložená pošta zůstává čitelná, změny čekají na připojení.
* Vyhledávání, rychlý filtr, filtry nepřečtené / s hvězdičkou / s přílohou.
* Import a export EML, MBOX a vCard; export a import nastavení účtů bez hesel
  (ADR 0012).
* Přístupnost: každý ovládací prvek má název, roli a stav; stavy zpráv jsou
  vyslovené slovy; volitelné pořadí sloupců; kompaktní řádky pro braillský
  řádek; jednopísmenné zkratky vypnuté a všechny zkratky lze změnit; schémata
  s vysokým kontrastem, velikost písma, velká tlačítka.
* Protokoly bez citlivých údajů, diagnostická zpráva s náhledem před uložením.
* Instalátor Inno Setup v češtině: instalace pro uživatele bez práv
  správce, licence před instalací, při odinstalaci volba smazat místní data
  i hesla (ve výchozím stavu se zachovají).

[1.0.0-beta.2]: https://github.com/balaz-martin/easymail/releases/tag/v1.0.0-beta.2
[1.0.0-beta.1]: https://github.com/balaz-martin/easymail/releases/tag/v1.0.0-beta.1
