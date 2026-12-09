use super::BotState;
use crate::openrouter::ChatMessage;
use std::sync::Arc;
use tokio::sync::Mutex;

/// Advisor requests retain their existing provider conversation-history behavior.
pub(crate) async fn tool_ask_advisor(
    state: &Arc<Mutex<BotState>>,
    chat_id: &str,
    args: &serde_json::Value,
) -> String {
    let query = args["query"].as_str().unwrap_or("");
    if query.is_empty() {
        return "Error: query required".into();
    }

    let (advice_model, window_size, db, provider) = {
        let s = state.lock().await;
        let advice_model = match s.config.advice_model_for_chat(chat_id) {
            Some(m) => m.to_string(),
            None => {
                return "Error: advice model not configured — the ask_advisor tool is disabled."
                    .into()
            }
        };
        let window_size = s.config.conversation.advice_recent_messages_window_size;
        let db = s.db.clone();
        let provider = s.config.provider_for_chat(chat_id);
        (advice_model, window_size, db, provider)
    };

    let recent_messages = if window_size > 0 {
        match db.load_messages(chat_id, window_size, None) {
            Ok(msgs) => msgs,
            Err(e) => {
                log::error!("ask_advisor: failed to load messages: {}", e);
                vec![]
            }
        }
    } else {
        vec![]
    };

    let mut advice_messages: Vec<ChatMessage> = vec![
        ChatMessage::system(
            "You are an advisor model. A smaller/cheaper AI model is asking for your private help \
             with a question in an ongoing conversation. Below is the recent conversation \
             history, followed by the specific question. Respond helpfully with your best \
             analysis, opinion, or recommendation. Be concise and direct.\n\n\
             Important: Your response goes back to the calling model — NOT directly to the end user. \
             The calling model will decide whether to relay parts of your response verbatim or \
             use it as internal guidance to continue the conversation on its own."
        ),
    ];

    for msg in &recent_messages {
        // Relabel all messages as "user" so the advisor never sees
        // "assistant" messages it didn't produce. Use the `name` field
        // to distinguish human users from the calling model so the
        // advisor can track who said what.
        let speaker = if msg.role == "user" {
            msg.name.clone().unwrap_or_else(|| "human".into())
        } else {
            "calling_model".into()
        };
        advice_messages.push(ChatMessage {
            role: "user".into(),
            content: msg.content.clone(),
            name: Some(speaker),
            tool_calls: None,
            tool_call_id: None,
            reasoning: msg.reasoning.clone(),
            provider_data: None,
        });
    }

    advice_messages.push(ChatMessage::user_with_name(
        &format!(
            "Here is my question. Please give me your best analysis and advice:\n\n{}",
            query
        ),
        "calling_model",
    ));

    let request = crate::openrouter::ChatCompletionRequest {
        model: advice_model,
        messages: advice_messages,
        tools: None,
        tool_choice: None,
        modalities: None,
        image_config: None,
    };

    let llm = { state.lock().await.llm.clone() };
    match llm.chat_completion_for_provider(provider, &request).await {
        Ok(resp) => {
            let text = resp
                .choices
                .into_iter()
                .next()
                .and_then(|c| c.message.content)
                .unwrap_or_default();
            let usage_info = match &resp.usage {
                Some(u) if u.total_tokens > 0 => {
                    format!(
                        "\n\n[Advisor model usage: {} prompt + {} completion = {} total tokens]",
                        u.prompt_tokens, u.completion_tokens, u.total_tokens
                    )
                }
                _ => String::new(),
            };
            format!("Advisor response:\n{}{}", text, usage_info)
        }
        Err(e) => format!("Error calling advisor model: {}", e),
    }
}

pub(crate) async fn tool_recent_messages(
    state: &Arc<Mutex<BotState>>,
    chat_id: &str,
    args: &serde_json::Value,
) -> String {
    let count = args["count"].as_i64().unwrap_or(10).clamp(1, 50) as usize;
    let s = state.lock().await;
    let result = (|| -> anyhow::Result<_> {
        let cutoff = s.db.get_cutoff(chat_id)?;
        let selected =
            s.db.recent_message_records(chat_id, count, cutoff)?
                .iter()
                .map(|m| m.context_message())
                .filter(|m| m.is_visible())
                .collect::<Vec<_>>();
        s.db.assemble_message_context(chat_id, &selected)
    })();
    match result {
        Ok(context) => serde_json::to_string(&context).expect("message context is serializable"),
        Err(e) => format!("Error retrieving recent messages: {e}"),
    }
}

pub(crate) async fn tool_search_conversations(
    state: &Arc<Mutex<BotState>>,
    chat_id: &str,
    args: &serde_json::Value,
) -> String {
    let query = args["query"].as_str().unwrap_or("");
    if query.is_empty() {
        return "Error: query required".into();
    }
    let count = args["count"].as_i64().unwrap_or(5).clamp(1, 10) as usize;
    let (embedding_model, search_limit, db, llm) = {
        let s = state.lock().await;
        let Some(model) = s.config.openrouter.embedding_model.clone() else {
            return "Error: embedding model not configured".into();
        };
        (
            model,
            s.config.embedding.search_limit,
            s.db.clone(),
            s.llm.clone(),
        )
    };
    let query_embedding = match llm.embeddings(&embedding_model, query).await {
        Ok(e) => e,
        Err(e) => return format!("Error embedding query: {e}"),
    };
    let result = (|| -> anyhow::Result<_> {
        let hits = db.search_embeddings(
            chat_id,
            &query_embedding,
            &embedding_model,
            count,
            search_limit,
        )?;
        let ids = hits.iter().map(|(id, _, _)| *id).collect::<Vec<_>>();
        let selected = db
            .message_records_by_id(chat_id, &ids)?
            .iter()
            .map(|m| m.context_message())
            .filter(|m| m.is_visible())
            .collect::<Vec<_>>();
        let context = db.assemble_message_context(chat_id, &selected)?;
        let results = context
            .messages
            .iter()
            .map(|message| {
                let mut item = serde_json::to_value(message).expect("message is serializable");
                let score = hits
                    .iter()
                    .find(|(id, _, _)| Some(*id) == message.id)
                    .expect("hydrated message was selected by search")
                    .1;
                item["similarity"] = serde_json::json!(format!("{score:.4}"));
                item
            })
            .collect::<Vec<_>>();
        Ok((results, context.reply_context))
    })();
    match result {
        Ok((results, _)) if results.is_empty() => "No similar messages found.".into(),
        Ok((results, reply_context)) => {
            serde_json::json!({"results": results, "reply_context": reply_context}).to_string()
        }
        Err(e) => format!("Error searching conversations: {e}"),
    }
}
