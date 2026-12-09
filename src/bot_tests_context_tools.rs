fn seed_context_messages(db: &crate::db::Database) -> (teloxide::types::Message, Vec<i64>) {
    let root = reply_message(1, "Original question", None);
    db.remember_telegram_message(&root).unwrap();
    let middle = reply_message(2, "Middle clarification", Some(root));
    db.remember_telegram_message(&middle).unwrap();
    let leaf = reply_message(3, "First follow-up", Some(middle.clone()));
    let sibling = reply_message(4, "Second follow-up", Some(middle));
    db.remember_telegram_message(&leaf).unwrap();
    db.remember_telegram_message(&sibling).unwrap();
    let ids = [
        (2, "Middle clarification"),
        (3, "First follow-up"),
        (4, "Second follow-up"),
    ]
    .iter()
    .map(|(id, text)| {
        db.save_telegram_user_message("-123", *id, &ChatMessage::user_with_name(text, "Alice"))
            .unwrap()
    })
    .collect();
    (leaf, ids)
}

async fn context_tool_result(
    bot: &GlowBot,
    tool: &str,
    args: serde_json::Value,
) -> serde_json::Value {
    let result = dispatch_tool(&bot.state, "-123", tool, &args, None).await;
    serde_json::from_str(&result).unwrap_or_else(|e| panic!("Invalid tool JSON: {e}: {result}"))
}

fn telegram_ids(value: &serde_json::Value) -> Vec<i64> {
    value
        .as_array()
        .unwrap()
        .iter()
        .map(|m| m["telegram_message_id"].as_i64().unwrap())
        .collect()
}

#[tokio::test]
async fn recent_tool_shares_reply_chains_with_incoming_messages_and_excludes_selected_ancestors() {
    let (bot, _dir, _) = setup_test_bot_with_whitelisted_chat().await;
    let db = bot.state.lock().await.db.clone();
    let (leaf, _) = seed_context_messages(&db);
    let result =
        context_tool_result(&bot, "get_recent_messages", serde_json::json!({"count":2})).await;
    assert_eq!(telegram_ids(&result["messages"]), vec![3, 4]);
    assert_eq!(telegram_ids(&result["reply_context"]), vec![1, 2]);
    let incoming = db.telegram_reply_context(&leaf).unwrap();
    for ancestor in result["reply_context"].as_array().unwrap() {
        assert!(incoming.contains(ancestor["content"].as_str().unwrap()));
        assert!(ancestor["id"].is_i64());
    }
    assert_eq!(result["messages"][0]["reply_to_message_id"], 2);
    assert_eq!(result["messages"][0]["name"], "Alice");
    let result =
        context_tool_result(&bot, "get_recent_messages", serde_json::json!({"count":3})).await;
    assert_eq!(telegram_ids(&result["messages"]), vec![2, 3, 4]);
    assert_eq!(telegram_ids(&result["reply_context"]), vec![1]);
    // The raw root is not part of recent history until processed.
    db.save_telegram_user_message("-123", 1, &ChatMessage::user("Original question"))
        .unwrap();
    let result =
        context_tool_result(&bot, "get_recent_messages", serde_json::json!({"count":4})).await;
    assert_eq!(telegram_ids(&result["messages"]), vec![1, 2, 3, 4]);
    assert!(result["reply_context"].as_array().unwrap().is_empty());
    // Low-level history never gets expanded or mutated by presentation.
    assert_eq!(db.load_messages("-123", 10, None).unwrap().len(), 4);
    assert!(db
        .load_messages("-123", 10, None)
        .unwrap()
        .iter()
        .all(|m| !m.text_content().contains("[Telegram reply context")));
}

#[tokio::test]
async fn recent_tool_cutoff_limits_selected_messages_but_keeps_explicit_reply_context() {
    let (bot, _dir, _) = setup_test_bot_with_whitelisted_chat().await;
    let db = bot.state.lock().await.db.clone();
    seed_context_messages(&db);
    db.conn.lock().unwrap().execute(
        "UPDATE messages SET created_at = CASE WHEN telegram_message_id IN (3,4) THEN 30 ELSE 10 END", []
    ).unwrap();
    db.set_cutoff("-123", 20).unwrap();
    let result =
        context_tool_result(&bot, "get_recent_messages", serde_json::json!({"count":50})).await;
    assert_eq!(telegram_ids(&result["messages"]), vec![3, 4]);
    assert_eq!(telegram_ids(&result["reply_context"]), vec![1, 2]);
}

#[tokio::test]
async fn search_tool_keeps_ranking_scores_and_hit_count_while_deduplicating_context() {
    let (bot, _dir, mock) = setup_test_bot_with_whitelisted_chat().await;
    let db = {
        let mut state = bot.state.lock().await;
        state.config.openrouter.embedding_model = Some("test-embed".into());
        state.db.clone()
    };
    let (_, ids) = seed_context_messages(&db);
    db.save_embedding(ids[1], &[1.0, 0.0], "test-embed")
        .unwrap();
    db.save_embedding(ids[2], &[0.8, 0.6], "test-embed")
        .unwrap();
    mock.add_embedding(vec![1.0, 0.0]);
    let result = context_tool_result(
        &bot,
        "search_conversations",
        serde_json::json!({"query":"follow-up", "count":2}),
    )
    .await;
    assert_eq!(telegram_ids(&result["results"]), vec![3, 4]);
    assert_eq!(result["results"][0]["similarity"], "1.0000");
    assert_eq!(result["results"][1]["similarity"], "0.8000");
    assert_eq!(telegram_ids(&result["reply_context"]), vec![1, 2]);
    assert_eq!(result["results"][0]["id"], ids[1]);
    mock.add_embedding(vec![1.0, 0.0]);
    let result = context_tool_result(
        &bot,
        "search_conversations",
        serde_json::json!({"query":"follow-up", "count":1}),
    )
    .await;
    assert_eq!(result["results"].as_array().unwrap().len(), 1);
    assert_eq!(result["reply_context"].as_array().unwrap().len(), 2);
    // Selecting an ancestor as a hit removes it from the shared context section.
    db.save_embedding(ids[0], &[1.0, 0.0], "test-embed")
        .unwrap();
    mock.add_embedding(vec![1.0, 0.0]);
    let result = context_tool_result(
        &bot,
        "search_conversations",
        serde_json::json!({"query":"clarification", "count":3}),
    )
    .await;
    assert_eq!(result["results"].as_array().unwrap().len(), 3);
    assert_eq!(telegram_ids(&result["reply_context"]), vec![1]);
}

#[tokio::test]
async fn retrieval_tools_preserve_legacy_messages_without_telegram_links() {
    let (bot, _dir, mock) = setup_test_bot_with_whitelisted_chat().await;
    let db = {
        let mut state = bot.state.lock().await;
        state.config.openrouter.embedding_model = Some("test-embed".into());
        state.db.clone()
    };
    let ids = db
        .save_messages(
            "-123",
            &[ChatMessage::user_with_name("Legacy content", "Bob")],
        )
        .unwrap();
    db.save_embedding(ids[0], &[1.0, 0.0], "test-embed")
        .unwrap();
    for tool in ["get_recent_messages", "search_conversations"] {
        mock.add_embedding(vec![1.0, 0.0]);
        let result = context_tool_result(&bot, tool, serde_json::json!({"query":"legacy"})).await;
        let key = if tool == "get_recent_messages" {
            "messages"
        } else {
            "results"
        };
        assert_eq!(result[key][0]["id"], ids[0]);
        assert_eq!(result[key][0]["content"], "Legacy content");
        assert_eq!(result[key][0]["name"], "Bob");
        assert!(result[key][0]["telegram_message_id"].is_null());
        assert!(result["reply_context"].as_array().unwrap().is_empty());
    }
}

#[tokio::test]
async fn retrieval_tools_do_not_resolve_ancestors_from_other_chats() {
    let (bot, _dir, mock) = setup_test_bot_with_whitelisted_chat().await;
    let db = {
        let mut state = bot.state.lock().await;
        state.config.openrouter.embedding_model = Some("test-embed".into());
        state.db.clone()
    };
    let (_, ids) = seed_context_messages(&db);
    db.conn
        .lock()
        .unwrap()
        .execute("DELETE FROM messages WHERE telegram_message_id = 1", [])
        .unwrap();
    let mut other = reply_message(1, "Private text in other chat", None);
    other.chat.id = teloxide::types::ChatId(-999);
    db.remember_telegram_message(&other).unwrap();
    db.save_embedding(ids[1], &[1.0, 0.0], "test-embed")
        .unwrap();
    mock.add_embedding(vec![1.0, 0.0]);
    for tool in ["get_recent_messages", "search_conversations"] {
        let result = context_tool_result(
            &bot,
            tool,
            serde_json::json!({"query":"question", "count":1}),
        )
        .await;
        assert!(!result.to_string().contains("Private text"));
        assert_eq!(telegram_ids(&result["reply_context"]), vec![2]);
    }
}
