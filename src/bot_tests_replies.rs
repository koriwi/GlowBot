#[derive(Default)]
struct ReplyRecordingLlm(std::sync::Mutex<Vec<Vec<ChatMessage>>>);

#[async_trait::async_trait]
impl LlmBackend for ReplyRecordingLlm {
    async fn chat_completion(
        &self,
        request: &crate::openrouter::ChatCompletionRequest,
    ) -> anyhow::Result<ChatCompletionResponse> {
        self.0.lock().unwrap().push(request.messages.clone());
        MockLlmBackend::new().chat_completion(request).await
    }
    async fn embeddings(&self, _: &str, _: &str) -> anyhow::Result<Vec<f32>> {
        Ok(vec![])
    }
}

fn reply_message(
    id: i32,
    text: &str,
    parent: Option<teloxide::types::Message>,
) -> teloxide::types::Message {
    let mut value = serde_json::json!({
        "message_id":id,"date":1700000000,
        "chat":{"id":-123,"type":"supergroup","title":"Test"},
        "from":{"id":456,"is_bot":false,"first_name":"Alice","username":"alice"},
        "text":text
    });
    if let Some(parent) = parent {
        value["reply_to_message"] = serde_json::to_value(parent).unwrap();
    }
    serde_json::from_value(value).unwrap()
}

async fn process_reply(bot: &GlowBot, msg: &teloxide::types::Message) -> Option<String> {
    process_message_impl(
        &bot.state,
        &bot.git_repo,
        &bot.stop_signals,
        "-123",
        "456",
        "alice",
        msg.text(),
        msg.caption(),
        None,
        Some("Alice"),
        Some(msg.date),
        "mybot",
        None,
        Some(msg),
    )
    .await
    .unwrap()
}

#[tokio::test]
async fn reply_chain_reaches_request_when_ancestors_were_ignored_and_history_is_empty() {
    let (bot, _dir, _) = setup_test_bot().await;
    let recorder = Arc::new(ReplyRecordingLlm::default());
    {
        let mut s = bot.state.lock().await;
        s.llm = recorder.clone();
        s.config.conversation.recent_messages_window_size = 0;
    }
    let root = reply_message(1, "Original question", None);
    assert!(process_reply(&bot, &root).await.is_none());
    let middle = reply_message(2, "My clarification", Some(root));
    assert!(process_reply(&bot, &middle).await.is_none());
    let current = reply_message(
        3,
        "@mybot please explain",
        Some(reply_message(2, "My clarification", None)),
    );
    assert!(process_reply(&bot, &current).await.is_some());
    let requests = recorder.0.lock().unwrap();
    assert_eq!(requests.len(), 1);
    let user = requests[0].iter().find(|m| m.role == "user").unwrap();
    let content = user.text_content();
    assert!(content.find("Original question").unwrap() < content.find("My clarification").unwrap());
    assert!(
        content.find("My clarification").unwrap() < content.find("@mybot please explain").unwrap()
    );
    assert_eq!(content.matches("@mybot please explain").count(), 1);
    drop(requests);
    let state = bot.state.lock().await;
    let count: i64 = state
        .db
        .conn
        .lock()
        .unwrap()
        .query_row(
            "SELECT count(*) FROM messages WHERE chat_id = '-123'",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(
        count, 4,
        "Three Telegram messages plus one assistant response"
    );
    let stored = state.db.load_messages("-123", 10, None).unwrap();
    let current = stored
        .iter()
        .find(|m| m.role == "user")
        .unwrap()
        .text_content();
    assert!(current.contains("@mybot please explain"));
    assert!(!current.contains("Original question"));
    assert!(!current.contains("My clarification"));
    assert_eq!(state.db.find_unembedded_messages().unwrap().len(), 4);
}

#[tokio::test]
async fn replies_to_bot_trigger_mention_only_but_quoted_mentions_do_not() {
    let (bot, _dir, _) = setup_test_bot().await;
    let quoted = reply_message(1, "@mybot old mention", None);
    assert!(
        process_reply(&bot, &reply_message(2, "No mention", Some(quoted)))
            .await
            .is_none()
    );
    let mut bot_message = reply_message(3, "Bot answer", None);
    let sender = bot_message.from.as_mut().unwrap();
    sender.is_bot = true;
    sender.username = Some("mybot".into());
    assert!(
        process_reply(&bot, &reply_message(4, "Explain more", Some(bot_message)))
            .await
            .is_some()
    );
}

#[tokio::test]
async fn reply_context_reaches_auto_detect_decider() {
    let (bot, _dir, server) = setup_decider_bot(
        serde_json::json!({"answers":{"should_respond":{"type":"noul","noul":0.0}}}),
    )
    .await;
    let current = reply_message(
        2,
        "What about this?",
        Some(reply_message(1, "Important original", None)),
    );
    assert!(process_reply(&bot, &current).await.is_none());
    let requests = server.received_requests().await.unwrap();
    assert_eq!(requests.len(), 1);
    let request: serde_json::Value = serde_json::from_slice(&requests[0].body).unwrap();
    assert!(request["state"].to_string().contains("Important original"));
    let state = bot.state.lock().await;
    let history = state.db.load_messages("-123", 10, None).unwrap();
    assert_eq!(history.len(), 1);
    assert!(!history[0].text_content().contains("Important original"));
    let count: i64 = state
        .db
        .conn
        .lock()
        .unwrap()
        .query_row(
            "SELECT count(*) FROM messages WHERE chat_id = '-123' AND telegram_message_id = 2",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(count, 1);
}

#[test]
fn reply_context_preserves_native_media_and_empty_context_leaves_content_alone() {
    use crate::openrouter::{ChatContent, ContentPart, ImageUrlDetail};
    let mut msg = ChatMessage::user_multimodal_with_name(
        vec![
            ContentPart::ImageUrl {
                image_url: ImageUrlDetail {
                    url: "data:image/png;base64,abc".into(),
                    detail: None,
                },
            },
            ContentPart::Text {
                text: "Current caption".into(),
            },
        ],
        "alice",
    );
    super::bot_incoming::prepend_reply_context(&mut msg, "Ancestor");
    let ChatContent::Parts(parts) = &msg.content else {
        panic!("lost media")
    };
    assert_eq!(parts.len(), 3);
    assert!(matches!(&parts[0], ContentPart::Text { text } if text == "Ancestor"));
    assert!(matches!(&parts[1], ContentPart::ImageUrl { .. }));
    let before = serde_json::to_value(&msg).unwrap();
    super::bot_incoming::prepend_reply_context(&mut msg, "");
    assert_eq!(before, serde_json::to_value(&msg).unwrap());
}

#[tokio::test]
async fn unsupported_messages_are_cached_for_later_replies() {
    let (bot, _dir, _) = setup_test_bot().await;
    let mut value = serde_json::to_value(reply_message(1, "Remove", None)).unwrap();
    value.as_object_mut().unwrap().remove("text");
    value["document"] = serde_json::json!({"file_id":"abc", "file_unique_id":"xyz"});
    value["caption"] = serde_json::json!("Document context");
    let document: teloxide::types::Message = serde_json::from_value(value).unwrap();
    assert!(process_reply(&bot, &document).await.is_none());
    let reply = reply_message(2, "@mybot explain", Some(document));
    assert!(process_reply(&bot, &reply).await.is_some());
    let state = bot.state.lock().await;
    assert!(state
        .db
        .telegram_reply_context(&reply)
        .unwrap()
        .contains("Document context"));
    let candidates = state.db.find_unembedded_messages().unwrap();
    assert!(candidates
        .iter()
        .any(|(_, text)| text.contains("Document context")));
}

#[tokio::test]
async fn processed_ancestors_are_quoted_once_and_share_their_history_rows() {
    let (bot, _dir, _) = setup_test_bot_with_whitelisted_chat().await;
    let recorder = Arc::new(ReplyRecordingLlm::default());
    bot.state.lock().await.llm = recorder.clone();
    let root = reply_message(1, "Original question", None);
    assert!(process_reply(&bot, &root).await.is_some());
    let first_id: i64 = bot
        .state
        .lock()
        .await
        .db
        .conn
        .lock()
        .unwrap()
        .query_row(
            "SELECT id FROM messages WHERE telegram_message_id = 1",
            [],
            |row| row.get(0),
        )
        .unwrap();
    let middle = reply_message(2, "Clarification", Some(root));
    assert!(process_reply(&bot, &middle).await.is_some());
    let leaf = reply_message(
        3,
        "Final question",
        Some(reply_message(2, "Clarification", None)),
    );
    assert!(process_reply(&bot, &leaf).await.is_some());
    let requests = recorder.0.lock().unwrap();
    let current = requests.last().unwrap().last().unwrap().text_content();
    assert_eq!(current.matches("Original question").count(), 1);
    assert_eq!(current.matches("Clarification").count(), 1);
    drop(requests);
    let state = bot.state.lock().await;
    let count: i64 = state
        .db
        .conn
        .lock()
        .unwrap()
        .query_row(
            "SELECT count(*) FROM messages WHERE chat_id = '-123'",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(
        count, 6,
        "One row per Telegram message and assistant response"
    );
    state
        .db
        .save_embedding(first_id, &[1.0, 0.0], "model")
        .unwrap();
    let search = state
        .db
        .search_embeddings("-123", &[1.0, 0.0], "model", 10, 10)
        .unwrap();
    assert_eq!(search.len(), 1);
    assert_eq!(search[0].0, first_id);
    assert!(search[0].2.contains("Original question"));
    assert!(state
        .db
        .load_messages("-123", 10, None)
        .unwrap()
        .iter()
        .all(|m| !m.text_content().contains("[Telegram reply context")));
}
