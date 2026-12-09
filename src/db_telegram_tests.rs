use super::*;
use serde_json::json;

fn message(id: i32, text: &str, parent: Option<Message>) -> Message {
    let mut value = json!({
        "message_id": id, "date": 1700000000,
        "chat": {"id": -123, "type": "supergroup", "title": "Test"},
        "from": {"id": 456, "is_bot": false, "first_name": "Alice", "username": "alice"},
        "text": text
    });
    if let Some(parent) = parent {
        value["reply_to_message"] = serde_json::to_value(parent).unwrap();
    }
    serde_json::from_value(value).unwrap()
}

#[test]
fn reconstructs_chain_from_shallow_snapshots_and_survives_restart() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("db.sqlite");
    let db = Database::new(&path, std::path::Path::new("schema")).unwrap();
    let root = message(1, "Root question", None);
    let middle = message(2, "First reply", Some(root));
    db.remember_telegram_message(&middle).unwrap();
    drop(db);
    let db = Database::new(&path, std::path::Path::new("schema")).unwrap();
    let leaf = message(3, "Current request", Some(message(2, "First reply", None)));
    db.remember_telegram_message(&leaf).unwrap();
    let context = db.telegram_reply_context(&leaf).unwrap();
    assert!(context.find("Root question").unwrap() < context.find("First reply").unwrap());
    assert!(!context.contains("Current request"));
    assert!(context.contains("Sender name: Alice"));
    assert!(context.contains("Sender ID: 456"));
    assert!(context.contains("Sent at:"));
    assert!(db
        .telegram_reply_context(&message(4, "Unrelated", None))
        .unwrap()
        .is_empty());
}

#[test]
fn handles_nested_payload_and_unknown_ancestors() {
    let db = Database::open_in_memory().unwrap();
    let msg = message(
        4,
        "Now",
        Some(message(3, "Third", Some(message(2, "Second", None)))),
    );
    db.remember_telegram_message(&msg).unwrap();
    let context = db.telegram_reply_context(&msg).unwrap();
    assert!(context.find("Second").unwrap() < context.find("Third").unwrap());
    let unknown = message(6, "Now", Some(message(5, "Unknown", None)));
    assert!(db.telegram_reply_context(&unknown).unwrap().is_empty());
    db.remember_telegram_message(&unknown).unwrap();
    assert!(db
        .telegram_reply_context(&unknown)
        .unwrap()
        .contains("Unknown"));
}

#[test]
fn isolates_chats_and_stops_cycles() {
    let db = Database::open_in_memory().unwrap();
    let a = message(1, "One", Some(message(2, "Two", None)));
    let b = message(2, "Two", Some(message(1, "One", None)));
    db.remember_telegram_message(&a).unwrap();
    db.remember_telegram_message(&b).unwrap();
    let context = db.telegram_reply_context(&b).unwrap();
    assert_eq!(context.matches("Message ID:").count(), 1);
    let mut other = message(3, "Other chat", Some(message(1, "Private", None)));
    other.chat.id = teloxide::types::ChatId(-999);
    db.remember_telegram_message(&other).unwrap();
    assert!(db.telegram_reply_context(&other).unwrap().is_empty());
}

#[test]
fn formats_captions_missing_senders_and_non_text() {
    let mut value = serde_json::to_value(message(1, "Remove", None)).unwrap();
    value.as_object_mut().unwrap().remove("text");
    value.as_object_mut().unwrap().remove("from");
    // A real unsupported media message still needs a recognized MessageKind.
    value["document"] = json!({"file_id":"abc", "file_unique_id":"xyz"});
    let msg: Message = serde_json::from_value(value.clone()).unwrap();
    assert!(format_message(&msg).contains("media content unavailable"));
    assert!(format_message(&msg).contains("Sender ID: unknown"));
    value["caption"] = json!("A caption");
    value["sender_chat"] = json!({"id":-42,"type":"channel","title":"News","username":"news"});
    let msg: Message = serde_json::from_value(value).unwrap();
    let context = format_message(&msg);
    assert!(context.contains("A caption"));
    assert!(context.contains("Sender name: News"));
    assert!(context.contains("Sender ID: -42"));
}

#[test]
fn prepared_messages_reuse_snapshot_rows_and_embeddings() {
    let db = Database::open_in_memory().unwrap();
    let original = message(1, "Original", None);
    let reply = message(2, "Current", Some(original));
    db.remember_telegram_message(&reply).unwrap();
    assert!(db.load_messages("-123", 10, None).unwrap().is_empty());
    assert_eq!(db.find_unembedded_messages().unwrap().len(), 2);
    let prepared = ChatMessage::user_with_name("Prepared text", "alice");
    let id = db.save_telegram_user_message("-123", 2, &prepared).unwrap();
    db.save_embedding(id, &[1.0, 0.0], "model").unwrap();
    assert_eq!(
        db.save_telegram_user_message("-123", 2, &prepared).unwrap(),
        id
    );
    // A later shallow snapshot cannot overwrite prepared content or a known parent.
    db.remember_telegram_message(&message(2, "Current", None))
        .unwrap();
    let leaf = message(3, "Next", Some(message(2, "Current", None)));
    db.remember_telegram_message(&leaf).unwrap();
    let context = db.telegram_reply_context(&leaf).unwrap();
    assert!(context.contains("Original"));
    assert!(context.contains("Prepared text"));
    assert_eq!(db.load_messages("-123", 10, None).unwrap().len(), 1);
    assert_eq!(
        db.search_embeddings("-123", &[1.0, 0.0], "model", 10, 10)
            .unwrap()
            .len(),
        1
    );
    db.save_telegram_user_message("-123", 2, &ChatMessage::user("Updated text"))
        .unwrap();
    assert!(db
        .search_embeddings("-123", &[1.0, 0.0], "model", 10, 10)
        .unwrap()
        .is_empty());
    let snapshot_id: i64 = db
        .lock_conn()
        .query_row(
            "SELECT id FROM messages WHERE telegram_message_id = 1",
            [],
            |row| row.get(0),
        )
        .unwrap();
    db.save_embedding(snapshot_id, &[1.0, 0.0], "model")
        .unwrap();
    db.remember_telegram_message(&message(1, "Edited raw text", None))
        .unwrap();
    assert!(db
        .search_embeddings("-123", &[1.0, 0.0], "model", 10, 10)
        .unwrap()
        .is_empty());
    db.clear_messages("-123").unwrap();
    assert!(db.telegram_reply_context(&leaf).unwrap().is_empty());
}

#[test]
fn migrates_existing_messages_and_draft_reply_table_without_losing_embeddings() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("db.sqlite");
    let conn = Connection::open(&path).unwrap();
    conn.execute_batch(
        "CREATE TABLE messages (
        id INTEGER PRIMARY KEY AUTOINCREMENT, chat_id TEXT NOT NULL, role TEXT NOT NULL,
        content TEXT NOT NULL, name TEXT, tool_calls TEXT, tool_call_id TEXT,
        created_at INTEGER NOT NULL, reasoning TEXT);
        INSERT INTO messages (id, chat_id, role, content, created_at)
        VALUES (7, '-123', 'assistant', '\"Existing answer\"', 42);
        CREATE TABLE telegram_messages (chat_id TEXT NOT NULL, message_id INTEGER NOT NULL,
            reply_to_message_id INTEGER, context TEXT NOT NULL, PRIMARY KEY(chat_id, message_id));
        INSERT INTO telegram_messages VALUES ('-123', 1, NULL, 'Original question');
        INSERT INTO telegram_messages VALUES ('-123', 2, 1, 'First reply');",
    )
    .unwrap();
    // Match the existing embedding schema so the foreign key and row ID are exercised.
    conn.execute_batch(include_str!("../schema/message_embeddings.sql"))
        .unwrap();
    conn.execute(
        "INSERT INTO message_embeddings (message_id, embedding, model, created_at)
        VALUES (7, ?1, 'model', 42)",
        [Database::pack_embedding(&[1.0, 0.0])],
    )
    .unwrap();
    drop(conn);
    for iteration in 0..2 {
        let db = Database::new(&path, std::path::Path::new("schema")).unwrap();
        let history = db.load_messages("-123", 10, None).unwrap();
        assert_eq!(history.len(), 1 + iteration);
        assert_eq!(history[0].text_content(), "Existing answer");
        let search = db
            .search_embeddings("-123", &[1.0, 0.0], "model", 10, 10)
            .unwrap();
        assert_eq!(search[0].0, 7);
        let context = db
            .telegram_reply_context(&message(3, "Next", Some(message(2, "First reply", None))))
            .unwrap();
        assert!(
            context.find("Original question").unwrap()
                < context
                    .find(if iteration == 0 {
                        "First reply"
                    } else {
                        "Prepared reply"
                    })
                    .unwrap()
        );
        let legacy: i64 = db
            .lock_conn()
            .query_row(
                "SELECT count(*) FROM sqlite_master WHERE name = 'telegram_messages'",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(legacy, 0);
        // A migrated snapshot has no receive timestamp; promotion must make it
        // visible after an existing conversation cutoff.
        db.save_telegram_user_message("-123", 2, &ChatMessage::user("Prepared reply"))
            .unwrap();
        assert_eq!(db.load_messages("-123", 10, Some(1)).unwrap().len(), 2);
    }
}
