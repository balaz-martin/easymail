//! A database created by the previous release opens with the current storage
//! code (release checklist: migration from the previous version, §24).
//!
//! The database is made by the storage code of the previous release (see
//! docs/release-checklist.md); test key: 32 bytes of 0x07.
//!
//!   $env:EASYMAIL_COMPAT_DB = "target\compat-old.db"
//!   cargo test -p easymail-storage --test compat -- --ignored --nocapture

use easymail_storage::{Database, SearchFolderScope, SearchQuery, migrations};

#[test]
#[ignore = "needs a database made by the previous release (EASYMAIL_COMPAT_DB)"]
fn database_of_the_previous_release_opens_and_keeps_its_data() {
    let path = std::env::var("EASYMAIL_COMPAT_DB").expect("EASYMAIL_COMPAT_DB");
    // Work on a copy: the original stays usable for the next run.
    let copy = std::env::temp_dir().join(format!("easymail-compat-{}.db", std::process::id()));
    std::fs::copy(&path, &copy).unwrap();
    let mut db = Database::open(&copy, &[7u8; 32]).expect("opens with the current SQLCipher");
    let cipher: String = db.connection().query_row("PRAGMA cipher_version;", [], |r| r.get(0)).unwrap();
    let integrity: String = db.connection().query_row("PRAGMA integrity_check;", [], |r| r.get(0)).unwrap();
    assert_eq!(integrity, "ok");
    db.apply_migrations(migrations::MIGRATIONS).unwrap();

    let msgs = db.messages().list_by_folder("acc:jan@seznam.cz:INBOX", 0).unwrap();
    assert_eq!(msgs.iter().map(|m| m.uid).collect::<Vec<_>>(), vec![3, 2, 1]);
    let body = db.messages().get_body("acc:jan@seznam.cz:INBOX:2").unwrap().unwrap();
    assert_eq!(body.text_content.as_deref(), Some("Dobrý den, posílám podklady 2."));
    let found = db
        .search_messages(&SearchQuery {
            text: "podklady".into(),
            folder: SearchFolderScope::All,
            account_id: None,
            only_unread: true,
            only_starred: false,
            limit: 10,
        })
        .unwrap();
    assert_eq!(found.total_matches, 2, "full-text index and read state survive");
    // A wrong key is still refused.
    drop(db);
    assert!(Database::open(&copy, &[8u8; 32]).is_err());
    println!("previous-release database opened with SQLCipher {cipher}: messages, bodies, index ok");
    let _ = std::fs::remove_file(&copy);
}
