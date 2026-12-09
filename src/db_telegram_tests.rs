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
