use super::*;
use teloxide::types::Message;

fn remember(db: &Database, id: i32, parent: Option<i32>, chat_id: i64) {
    let mut value = serde_json::json!({"message_id": id, "date": 1700000000,
        "chat": {"id": chat_id, "type": "supergroup", "title": "Test"},
        "from": {"id": 456, "is_bot": false, "first_name": "Alice"},
        "text": format!("Message {id}")});
    if let Some(parent) = parent {
        value["reply_to_message"] = serde_json::json!({"message_id": parent, "date":1700000000,
            "chat":{"id":chat_id,"type":"supergroup","title":"Test"},
            "text":format!("Message {parent}")});
    }
    let msg: Message = serde_json::from_value(value).unwrap();
    db.remember_telegram_message(&msg).unwrap();
}

fn selected(db: &Database, telegram_ids: &[i32]) -> Vec<ContextMessage> {
    let conn = db.lock_conn();
    telegram_ids
        .iter()
        .map(|id| {
            Database::context_record(&conn, "-123", i64::from(*id), true)
                .unwrap()
                .unwrap()
                .context_message()
        })
        .collect()
}

#[test]
fn shares_ancestors_and_excludes_selected_messages_without_changing_selection_order() {
    let db = Database::open_in_memory().unwrap();
    remember(&db, 2, Some(1), -123);
    remember(&db, 3, Some(2), -123);
    remember(&db, 4, Some(2), -123);
    let seeds = selected(&db, &[4, 3]);
    let context = db.assemble_message_context("-123", &seeds).unwrap();
    assert_eq!(
        context
            .messages
            .iter()
            .map(|m| m.telegram_message_id.unwrap())
            .collect::<Vec<_>>(),
        vec![4, 3]
    );
    assert_eq!(
        context
            .reply_context
            .iter()
            .map(|m| m.telegram_message_id.unwrap())
            .collect::<Vec<_>>(),
        vec![1, 2]
    );
    let all_selected = selected(&db, &[3, 2, 1]);
    let context = db.assemble_message_context("-123", &all_selected).unwrap();
    assert!(context.reply_context.is_empty());
    assert_eq!(context.render_reply_context(), "");
    let partial = selected(&db, &[2, 3]);
    let context = db.assemble_message_context("-123", &partial).unwrap();
    assert_eq!(context.reply_context.len(), 1);
    assert_eq!(context.reply_context[0].telegram_message_id, Some(1));
    let ids = seeds.iter().map(|m| m.id.unwrap()).collect::<Vec<_>>();
    let hydrated = db.message_records_by_id("-123", &ids).unwrap();
    assert_eq!(hydrated.iter().map(|m| m.id).collect::<Vec<_>>(), ids);
    assert!(db.message_records_by_id("-999", &ids).unwrap().is_empty());
}

#[test]
fn stops_at_unknown_parents_and_cycles_and_never_uses_another_chat() {
    let db = Database::open_in_memory().unwrap();
    remember(&db, 1, Some(2), -123);
    remember(&db, 2, Some(1), -123);
    let context = db
        .assemble_message_context("-123", &selected(&db, &[1]))
        .unwrap();
    assert_eq!(context.reply_context.len(), 1);
    assert_eq!(context.reply_context[0].telegram_message_id, Some(2));
    // This parent exists only in another chat.
    remember(&db, 8, None, -999);
    db.lock_conn().execute("UPDATE messages SET reply_to_message_id = 8 WHERE chat_id = '-123' AND telegram_message_id = 1", []).unwrap();
    assert!(db
        .assemble_message_context("-123", &selected(&db, &[1]))
        .unwrap()
        .reply_context
        .is_empty());
}

#[test]
fn preserves_legacy_records_and_skips_nonvisible_ancestors() {
    let db = Database::open_in_memory().unwrap();
    let ids = db
        .save_messages(
            "-123",
            &[ChatMessage::user_with_name("Legacy text", "Alice")],
        )
        .unwrap();
    let legacy = db.message_records_by_id("-123", &ids).unwrap();
    let context = db
        .assemble_message_context("-123", &[legacy[0].context_message()])
        .unwrap();
    assert_eq!(context.messages[0].content, "Legacy text");
    assert_eq!(context.messages[0].name, "Alice");
    assert!(context.reply_context.is_empty());
    remember(&db, 2, Some(1), -123);
    remember(&db, 3, Some(2), -123);
    db.lock_conn()
        .execute(
            "UPDATE messages SET content = '\"[image]\"' WHERE telegram_message_id = 2",
            [],
        )
        .unwrap();
    let context = db
        .assemble_message_context("-123", &selected(&db, &[3]))
        .unwrap();
    assert_eq!(context.reply_context.len(), 1);
    assert_eq!(context.reply_context[0].telegram_message_id, Some(1));
    for (role, content) in [("tool", "tool text"), ("user", "[audio]"), ("user", " ")] {
        let msg = ContextMessage {
            id: None,
            telegram_message_id: None,
            reply_to_message_id: None,
            role: role.into(),
            content: content.into(),
            name: String::new(),
        };
        assert!(!msg.is_visible());
    }
}

#[test]
fn hydration_deduplicates_repeated_search_hits_without_changing_rank() {
    let db = Database::open_in_memory().unwrap();
    let ids = db
        .save_messages(
            "-123",
            &[ChatMessage::user("First"), ChatMessage::user("Second")],
        )
        .unwrap();
    let records = db
        .message_records_by_id("-123", &[ids[1], ids[0], ids[1]])
        .unwrap();
    assert_eq!(
        records.iter().map(|m| m.id).collect::<Vec<_>>(),
        vec![ids[1], ids[0]]
    );
}
