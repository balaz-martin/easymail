//! Performance targets of specification §10.5 for the storage layer, on an
//! encrypted database file with 100,000 cached messages.
//!
//! A benchmark, not a unit test: run it explicitly in release mode on the
//! reference PC and record the printed numbers in docs/performance.md:
//!
//!   cargo test --release -p easymail-storage --test perf -- --ignored --nocapture
//!
//! Checked targets (storage share only; the UI adds its own time on top):
//! * first page of a cached folder (200 rows), p95 < 250 ms, also right after
//!   the database was opened again;
//! * first useful full-text result, p95 < 500 ms;
//! * a page never loads message bodies (100,000 messages stay navigable).

use std::time::{Duration, Instant};

use easymail_crypto::generate_database_key;
use easymail_storage::{
    AccountRecord, Database, FolderRecord, MessageBodyRecord, MessageRecord, SearchFolderScope, SearchQuery, migrations,
};

const MESSAGES: u32 = 100_000;
const WITH_BODY: u32 = 20_000;
const PAGE: usize = 200;
const RUNS: usize = 40;

fn p95(mut samples: Vec<Duration>) -> Duration {
    samples.sort();
    samples[(samples.len() * 95).div_ceil(100) - 1]
}

fn measure(mut f: impl FnMut()) -> Duration {
    f(); // warm-up
    p95((0..RUNS)
        .map(|_| {
            let t = Instant::now();
            f();
            t.elapsed()
        })
        .collect())
}

fn populate(db: &Database) {
    let now = chrono::Utc::now().to_rfc3339();
    db.accounts()
        .create(&AccountRecord {
            id: "acc".into(),
            provider: "custom".into(),
            display_name: "Test".into(),
            email_address: "test@example.test".into(),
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
            id: "inbox".into(),
            account_id: "acc".into(),
            parent_id: None,
            remote_name: "INBOX".into(),
            special_use: Some("\\Inbox".into()),
            uidvalidity: Some(1),
            sync_state: "synced".into(),
            created_at: now.clone(),
            updated_at: now.clone(),
        })
        .unwrap();
    let words = ["faktura", "schůzka", "nabídka", "objednávka", "zpráva", "projekt", "smlouva", "cena"];
    let conn = db.connection();
    conn.execute_batch("BEGIN;").unwrap();
    for uid in 1..=MESSAGES {
        let w = words[uid as usize % words.len()];
        let id = format!("acc:INBOX:{uid}");
        let envelope = serde_json::json!({
            "sender": format!("Odesílatel {} <odesilatel{}@example.test>", uid % 500, uid % 500),
            "recipients": "Test <test@example.test>",
            "subject": format!("{w} číslo {uid}"),
            "mailbox": "INBOX",
            "content_type": "text/plain",
        });
        db.messages()
            .upsert(&MessageRecord {
                id: id.clone(),
                account_id: "acc".into(),
                folder_id: "inbox".into(),
                uidvalidity: 1,
                uid,
                message_id: Some(format!("<m{uid}@example.test>")),
                envelope: envelope.to_string(),
                date: format!("2026-{:02}-{:02}T10:00:00Z", 1 + uid % 12, 1 + uid % 28),
                size: 2000,
                flags: if uid % 3 == 0 { "[\"\\\\Seen\"]".into() } else { "[]".into() },
                body_cache_state: if uid <= WITH_BODY { "cached".into() } else { "none".into() },
                created_at: now.clone(),
                updated_at: now.clone(),
            })
            .unwrap();
        if uid <= WITH_BODY {
            db.messages()
                .save_body(&MessageBodyRecord {
                    message_id: id,
                    text_content: Some(format!("Dobrý den, posílám {w} a podklady k projektu {}.", uid % 97)),
                    parsing_state: "parsed".into(),
                    content_hash: String::new(),
                    source_metadata: "{}".into(),
                    created_at: now.clone(),
                })
                .unwrap();
        }
        if uid % 5_000 == 0 {
            conn.execute_batch("COMMIT; BEGIN;").unwrap();
        }
    }
    conn.execute_batch("COMMIT;").unwrap();
}

#[test]
#[ignore = "benchmark: run with --release -- --ignored --nocapture"]
fn storage_meets_the_performance_targets_with_100k_messages() {
    let dir = std::env::temp_dir().join(format!("easymail-perf-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("perf.db");
    let key = generate_database_key();

    let started = Instant::now();
    {
        let mut db = Database::open(&path, &key).unwrap();
        db.apply_migrations(migrations::MIGRATIONS).unwrap();
        populate(&db);
    }
    let fill = started.elapsed();
    let size_mb = std::fs::metadata(&path).unwrap().len() as f64 / 1_048_576.0;

    // Cold: the first page right after opening the encrypted database again.
    let t = Instant::now();
    let db = Database::open(&path, &key).unwrap();
    let first = db.messages().list_by_folder("inbox", PAGE).unwrap();
    let cold_page = t.elapsed();
    assert_eq!(first.len(), PAGE);
    assert_eq!(first[0].uid, MESSAGES, "newest first");

    let warm_page = measure(|| {
        assert_eq!(db.messages().list_by_folder("inbox", PAGE).unwrap().len(), PAGE);
    });
    let search = |text: &str| SearchQuery {
        text: text.into(),
        folder: SearchFolderScope::All,
        account_id: None,
        only_unread: false,
        only_starred: false,
        limit: PAGE,
    };
    let common = measure(|| {
        assert!(!db.search_messages(&search("faktura")).unwrap().messages.is_empty());
    });
    let common_page = measure(|| {
        assert_eq!(db.search_page(&search("faktura")).unwrap().len(), PAGE);
    });
    let common_counts = measure(|| {
        assert_eq!(db.search_counts(&search("faktura")).unwrap().total_matches, (MESSAGES / 8) as usize);
    });
    let rare = measure(|| {
        assert_eq!(db.search_messages(&search("99999")).unwrap().messages.len(), 1);
    });
    let body = measure(|| {
        assert!(!db.search_messages(&search("podklady projektu")).unwrap().messages.is_empty());
    });
    let unread = measure(|| {
        let q = SearchQuery { only_unread: true, ..search("") };
        let _ = db.search_messages(&q).unwrap();
    });

    println!("\n§10.5 storage benchmark ({MESSAGES} messages, {WITH_BODY} bodies, page {PAGE}, p95 of {RUNS})");
    println!("  fill:                         {:>8.1} s  (database {size_mb:.0} MiB)", fill.as_secs_f64());
    println!("  first page after reopening:   {:>8.1} ms", cold_page.as_secs_f64() * 1000.0);
    println!("  first page, cached:           {:>8.1} ms", warm_page.as_secs_f64() * 1000.0);
    println!("  search, common word:          {:>8.1} ms", common.as_secs_f64() * 1000.0);
    println!("    first page only:            {:>8.1} ms", common_page.as_secs_f64() * 1000.0);
    println!("    counts only:                {:>8.1} ms", common_counts.as_secs_f64() * 1000.0);
    println!("  search, rare term:            {:>8.1} ms", rare.as_secs_f64() * 1000.0);
    println!("  search, body words:           {:>8.1} ms", body.as_secs_f64() * 1000.0);
    println!("  unread filter, no text:       {:>8.1} ms", unread.as_secs_f64() * 1000.0);

    drop(db);
    let _ = std::fs::remove_dir_all(&dir);
    assert!(cold_page < Duration::from_millis(250), "first page after reopening: {cold_page:?}");
    assert!(warm_page < Duration::from_millis(250), "first page: {warm_page:?}");
    assert!(common_page < Duration::from_millis(250), "first page of a common word: {common_page:?}");
    for (name, d) in [("common", common), ("rare", rare), ("body", body), ("unread", unread)] {
        assert!(d < Duration::from_millis(500), "search {name}: {d:?}");
    }
}
