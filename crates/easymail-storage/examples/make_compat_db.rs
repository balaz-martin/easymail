//! Creates an encrypted test database with this version of the storage code,
//! for the compatibility test of a later version (`tests/compat.rs`).
//! Run it from the release you upgrade FROM; test key: 32 bytes of 0x07.
//!
//!   cargo run --release -p easymail-storage --example make_compat_db -- target\compat-old.db
use easymail_storage::{AccountRecord, Database, FolderRecord, MessageBodyRecord, MessageRecord, migrations};

fn main() {
    let path = std::env::args().nth(1).expect("path of the database to create");
    let key = [7u8; 32];
    let _ = std::fs::remove_file(&path);
    let mut db = Database::open(std::path::Path::new(&path), &key).unwrap();
    db.apply_migrations(migrations::MIGRATIONS).unwrap();
    let now = "2026-11-21T10:00:00Z".to_string();
    db.accounts()
        .create(&AccountRecord {
            id: "acc:jan@seznam.cz".into(),
            provider: "seznam".into(),
            display_name: "Jan".into(),
            email_address: "jan@seznam.cz".into(),
            status: "active".into(),
            auth_method: "password".into(),
            imap_config: "{}".into(),
            smtp_config: "{}".into(),
            sync_preferences: "{}".into(),
            created_at: now.clone(),
            updated_at: now.clone(),
        })
        .unwrap();
    db.folders()
        .upsert(&FolderRecord {
            id: "acc:jan@seznam.cz:INBOX".into(),
            account_id: "acc:jan@seznam.cz".into(),
            parent_id: None,
            remote_name: "INBOX".into(),
            special_use: Some("\\Inbox".into()),
            uidvalidity: Some(1),
            sync_state: "synced".into(),
            created_at: now.clone(),
            updated_at: now.clone(),
        })
        .unwrap();
    for uid in 1..=3u32 {
        let id = format!("acc:jan@seznam.cz:INBOX:{uid}");
        db.messages()
            .upsert(&MessageRecord {
                id: id.clone(),
                account_id: "acc:jan@seznam.cz".into(),
                folder_id: "acc:jan@seznam.cz:INBOX".into(),
                uidvalidity: 1,
                uid,
                message_id: Some(format!("<m{uid}@x>")),
                envelope: format!("{{\"from\":\"Eva <eva@firma.cz>\",\"subject\":\"Faktura číslo {uid}\"}}"),
                date: "Tue, 17 Nov 2026 10:00:00 +0100".into(),
                size: 100,
                flags: if uid == 2 { "[\"\\\\Seen\"]".into() } else { "[]".into() },
                body_cache_state: "cached".into(),
                created_at: now.clone(),
                updated_at: now.clone(),
            })
            .unwrap();
        db.messages()
            .save_body(&MessageBodyRecord {
                message_id: id,
                text_content: Some(format!("Dobrý den, posílám podklady {uid}.")),
                parsing_state: "parsed".into(),
                content_hash: String::new(),
                source_metadata: "{}".into(),
                created_at: now.clone(),
            })
            .unwrap();
    }
    let cipher: String = db.connection().query_row("PRAGMA cipher_version;", [], |r| r.get(0)).unwrap();
    println!("created {path} with SQLCipher {cipher}, migrations {:?}", db.get_applied_versions().unwrap());
}
