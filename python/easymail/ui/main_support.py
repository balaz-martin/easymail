"""Pure helpers of the main window: Czech counts, error and status texts,
message keys, dates and the non-secret GUI session file (§10, §11, §27).

No wx windows are created here, so the helpers are usable from every
main-window module without import cycles.
"""

import datetime
import email.header
import email.utils
import json
import re
from typing import Any, Dict, Optional


from easymail.ui.account_wizard import get_gui_session_path, strip_secrets


def czech_count(n: int, one: str, few: str, many: str) -> str:
    """`n` with the correct Czech plural form (1 / 2–4 / 0, 5+)."""
    if n == 1:
        return f"{n} {one}"
    if 2 <= n <= 4:
        return f"{n} {few}"
    return f"{n} {many}"


REMOTE_ERROR_TEXTS = {
    "folder.trash_not_found": "Na serveru nebyl nalezen koš. Nic nebylo smazáno; zprávu lze smazat trvale klávesami Shift+Delete.",
    "message.already_in_trash": "Zpráva už je v koši. Trvale ji smažete klávesami Shift+Delete.",
    "imap.expunge_unsafe": "Server neumí bezpečně trvale smazat jen tuto jednu zprávu a ve složce jsou další zprávy "
    "označené ke smazání. Aby nebyly smazány i ony, nic se nesmazalo.",
    "imap.result_unknown": "Spojení se serverem se přerušilo a není jisté, zda server operaci provedl. "
    "Stav ověří příští synchronizace (F5).",
    "message.same_folder": "Zpráva už je v této složce.",
    "folder.invalid_name": "Název složky je prázdný nebo obsahuje nepovolené znaky.",
    "folder.no_hierarchy": "Server nepodporuje podsložky; složku lze vytvořit jen na nejvyšší úrovni.",
    "folder.no_subfolders": "Do této složky nelze na serveru vkládat podsložky.",
    "folder.name_contains_delimiter": "Název obsahuje znak, kterým server odděluje složky. Zvolte jiný název.",
    "imap.create_failed": "Server složku nevytvořil (složka se stejným názvem možná už existuje).",
    "imap.delete_folder_failed": "Server složku nesmazal. Zkuste to znovu, nebo zkontrolujte, zda složka ještě existuje.",
    "imap.rename_folder_failed": "Server složku nepřejmenoval (složka s tímto názvem možná už existuje).",
    "folder.special": "Speciální složky (Doručená, Odeslaná, Koš, Nevyžádaná pošta, Koncepty) nelze přejmenovat ani smazat.",
    "folder.has_subfolders": "Složka obsahuje podsložky. Nejdříve je přesuňte nebo smažte.",
    "folder.cannot_delete": "Tuto složku nelze smazat.",
    "folder.cannot_rename": "Tuto složku nelze přejmenovat.",
    "account.not_found": "Účet zprávy není nastaven.",
    "message.invalid_uid": "Zpráva nemá na serveru platný identifikátor; nejdříve spusťte synchronizaci (F5).",
    "folder.unknown_mailbox": "Složka zprávy na serveru není známá; nejdříve spusťte synchronizaci (F5).",
    "pop3.no_server_folders": "Účet POP3 nemá na serveru složky; přesouvat zprávy ani spravovat složky na serveru "
    "nelze. Zpráva zůstala, kde byla.",
    "pop3.message_gone": "Zpráva už na serveru POP3 není (smazal ji jiný program). Místní kopie hlavičky zůstala.",
    "pop3.unknown_message": "Zprávu z účtu POP3 nelze najít; spusťte synchronizaci (F5) a zkuste to znovu.",
}


def pending_flags_text(report: Dict[str, Any]) -> str:
    """What happened to read/star changes made offline, once online again (§6.4)."""
    applied, already = int(report.get("applied") or 0), int(report.get("already") or 0)
    failed, remaining = int(report.get("failed") or 0), int(report.get("remaining") or 0)
    conflicts = [c for c in report.get("conflicts") or [] if isinstance(c, dict)]
    text = f"Na server bylo odesláno {applied} změn stavu zpráv provedených offline."
    if already:
        text += f" {already} změn už na serveru bylo (provedl je jiný program nebo zařízení)."
    if conflicts:
        subjects = ", ".join(f"„{c.get('subject') or 'bez předmětu'}“" for c in conflicts[:5])
        more = f" a další ({len(conflicts) - 5})" if len(conflicts) > 5 else ""
        text += (f" {len(conflicts)} zpráv mezitím jiný program nebo zařízení smazal či přesunul, "
                 f"jejich změnu nelze provést: {subjects}{more}.")
    if failed:
        text += f" {failed} změn server nepřijal."
    if remaining:
        text += f" Čeká ještě {remaining} změn (bez připojení nebo přihlášení)."
    return text


def remote_error_text(error: Exception) -> str:
    """Readable text for a failed server operation, from the stable error key (§3.5)."""
    key = str(getattr(error, "message_key", "") or "")
    code = str(getattr(error, "code", "") or "")
    if key in REMOTE_ERROR_TEXTS:
        return REMOTE_ERROR_TEXTS[key]
    if code in ("AUTH_REQUIRED", "AUTH_REJECTED", "TOKEN_EXPIRED"):
        return "Přihlášení k serveru se nezdařilo. Přihlaste se k účtu znovu ve Správě účtů."
    if code == "NETWORK_UNAVAILABLE":
        return "Server není dostupný. Zkontrolujte připojení k internetu."
    if code == "TLS_VALIDATION_FAILED":
        return "Zabezpečené spojení se serverem se nepodařilo ověřit; operace nebyla provedena."
    return f"Server operaci odmítl ({code or 'chyba'}: {key or error})."


def folder_message_key(remote_name: str) -> str:
    """Id key of a message in an on-demand folder (same as the core's)."""
    return "M" + remote_name.encode("utf-8").hex()


def id_folder_key(message_id: str) -> str:
    parts = message_id.rsplit(":", 2)
    return parts[-2] if len(parts) == 3 else ""


def message_source_folder(msg: Dict[str, Any]) -> str:
    """Remote mailbox the message lives in (INBOX for the inbox view)."""
    role = str(msg.get("folder_role") or "")
    key = id_folder_key(str(msg.get("id") or ""))
    if role in ("sent", "folder") or key == "SENT" or (key.startswith("M") and key != "M"):
        return str(msg.get("folder") or "")
    return "INBOX"


def compact_date(value: str) -> str:
    """Short local date for compact Braille rows, e.g. `19.11. 10:05`."""
    try:
        parsed = email.utils.parsedate_to_datetime(value)
    except (TypeError, ValueError, IndexError):
        return value
    return parsed.astimezone().strftime("%d.%m. %H:%M")


def format_local_timestamp(value: str) -> str:
    """RFC 3339 UTC timestamp from the backend shown in local time (§4), e.g. `19.11.2026 14:05`."""
    # The backend may emit nanoseconds; Python parses at most microseconds.
    text = re.sub(r"(\.\d{6})\d+", r"\1", str(value or "").strip())
    try:
        parsed = datetime.datetime.fromisoformat(text.replace("Z", "+00:00"))
    except ValueError:
        return str(value or "")
    if parsed.tzinfo is None:
        parsed = parsed.replace(tzinfo=datetime.timezone.utc)
    return parsed.astimezone().strftime("%d.%m.%Y %H:%M")


def load_gui_session() -> Optional[Dict[str, Any]]:
    """Load active account credentials dictionary from gui_session.json if available."""
    try:
        path = get_gui_session_path()
        if path.exists():
            with open(path, "r", encoding="utf-8") as f:
                data = json.load(f)
                if isinstance(data, dict) and (data.get("email") or data.get("email_address")):
                    return data
    except Exception:
        pass
    return None


def save_gui_session(credentials: Dict[str, Any]) -> None:
    """Save non-secret account session data to gui_session.json.

    Secrets are never written here; they live only in the OS credential store.
    """
    try:
        path = get_gui_session_path()
        path.parent.mkdir(parents=True, exist_ok=True)

        existing: Dict[str, Any] = {}
        if path.exists():
            try:
                with open(path, "r", encoding="utf-8") as f:
                    content = json.load(f)
                    if isinstance(content, dict):
                        existing = content
            except Exception:
                existing = {}

        existing = strip_secrets(existing)
        data_to_save = strip_secrets(dict(credentials))

        # Normalize email address fields
        email_val = (
            data_to_save.get("email_address")
            or data_to_save.get("email")
            or existing.get("email_address")
            or existing.get("email")
            or ""
        ).strip()
        if email_val:
            data_to_save.setdefault("email_address", email_val)
            data_to_save.setdefault("email", email_val)

        # Ensure exact wizard structure keys
        data_to_save.setdefault("id", existing.get("id") or f"acc:{email_val.lower()}")
        data_to_save.setdefault("display_name", existing.get("display_name") or email_val)
        data_to_save.setdefault("provider", existing.get("provider", "seznam"))
        data_to_save.setdefault("imap_host", existing.get("imap_host", "imap.seznam.cz"))
        data_to_save.setdefault("imap_port", existing.get("imap_port", 993))
        data_to_save.setdefault("imap_tls", existing.get("imap_tls", "ssl_tls"))
        data_to_save.setdefault("smtp_host", existing.get("smtp_host", "smtp.seznam.cz"))
        data_to_save.setdefault("smtp_port", existing.get("smtp_port", 465))
        data_to_save.setdefault("smtp_tls", existing.get("smtp_tls", "ssl_tls"))
        data_to_save.setdefault("use_tls", existing.get("use_tls", True))
        data_to_save.setdefault("auth_method", existing.get("auth_method", "password"))

        with open(path, "w", encoding="utf-8") as f:
            json.dump(data_to_save, f, indent=2, ensure_ascii=False)
    except Exception:
        pass
