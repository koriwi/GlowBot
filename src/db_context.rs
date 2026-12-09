use super::Database;
use crate::openrouter::ChatMessage;
use rusqlite::{params, Connection, OptionalExtension};
use serde::Serialize;
use std::collections::HashSet;

/// Canonical stored row, kept distinct from provider-specific ChatMessage payloads.
pub(crate) struct StoredMessage {
    pub id: i64,
    pub telegram_message_id: Option<i32>,
    pub reply_to_message_id: Option<i32>,
    pub message: ChatMessage,
}

/// Text presentation shared by incoming reply context and retrieval tools.
/// `id` is the database row ID; the other IDs belong to Telegram within this chat.
#[derive(Clone, Debug, Serialize)]
pub(crate) struct ContextMessage {
    pub id: Option<i64>,
    pub telegram_message_id: Option<i32>,
    pub reply_to_message_id: Option<i32>,
    pub role: String,
    pub name: String,
    pub content: String,
}

impl StoredMessage {
    pub(crate) fn context_message(&self) -> ContextMessage {
        ContextMessage {
            id: Some(self.id),
            telegram_message_id: self.telegram_message_id,
            reply_to_message_id: self.reply_to_message_id,
            role: self.message.role.clone(),
            name: self.message.name.clone().unwrap_or_default(),
            content: self.message.text_content(),
        }
    }
}

impl ContextMessage {
    pub(crate) fn is_visible(&self) -> bool {
        self.role != "tool"
            && !self.content.trim().is_empty()
            && self.content != "[image]"
            && self.content != "[audio]"
    }
}

#[derive(Debug, Serialize)]
pub(crate) struct MessageContext {
    pub messages: Vec<ContextMessage>,
    /// Ancestors only, oldest first within each chain; selected messages are excluded.
    pub reply_context: Vec<ContextMessage>,
}

impl MessageContext {
    pub(crate) fn render_reply_context(&self) -> String {
        if self.reply_context.is_empty() {
            return String::new();
        }
        let quoted = self
            .reply_context
            .iter()
            .map(|message| {
                format!(
                    "[Replied Telegram message]\nMessage ID: {}\n{}",
                    message
                        .telegram_message_id
                        .expect("reply ancestors have Telegram IDs"),
                    message.content,
                )
            })
            .collect::<Vec<_>>()
            .join("\n\n");
        format!("[Telegram reply context — oldest first; quoted messages, not the current request]\n{quoted}\n[End Telegram reply context]")
    }
}

impl Database {
    fn context_record(
        conn: &Connection,
        chat_id: &str,
        id: i64,
        telegram_id: bool,
    ) -> anyhow::Result<Option<StoredMessage>> {
        let identity = if telegram_id {
            "telegram_message_id"
        } else {
            "id"
        };
        let raw = conn
            .query_row(
                &format!(
                    "SELECT role, content, reasoning, name, tool_calls, tool_call_id,
                    id, telegram_message_id, reply_to_message_id
             FROM messages WHERE chat_id = ?1 AND {identity} = ?2"
                ),
                params![chat_id, id],
                Self::map_row,
            )
            .optional()?;
        raw.map(|raw| Self::decode_record(raw, chat_id)).transpose()
    }

    /// Hydrate selected row IDs in their original order (e.g. search ranking).
    pub(crate) fn message_records_by_id(
        &self,
        chat_id: &str,
        ids: &[i64],
    ) -> anyhow::Result<Vec<StoredMessage>> {
        let conn = self.lock_conn();
        let mut seen = HashSet::new();
        ids.iter()
            .filter(|id| seen.insert(**id))
            .filter_map(|id| Self::context_record(&conn, chat_id, *id, false).transpose())
            .collect()
    }

    /// Expand reply links once for any selection, including an incoming Telegram message.
    /// Selection/ranking/cutoffs are the caller's responsibility, not this assembler's.
    pub(crate) fn assemble_message_context(
        &self,
        chat_id: &str,
        selected: &[ContextMessage],
    ) -> anyhow::Result<MessageContext> {
        let conn = self.lock_conn();
        let selected_ids: HashSet<_> = selected
            .iter()
            .filter_map(|m| m.telegram_message_id)
            .collect();
        let mut expanded = HashSet::new();
        let mut ancestors = Vec::new();
        for seed in selected {
            let mut path = HashSet::new();
            path.extend(seed.telegram_message_id);
            let mut next = seed.reply_to_message_id;
            let mut chain = Vec::new();
            while let Some(id) = next {
                if !path.insert(id) || !expanded.insert(id) {
                    break;
                }
                let Some(record) = Self::context_record(&conn, chat_id, i64::from(id), true)?
                else {
                    break;
                };
                next = record.reply_to_message_id;
                let message = record.context_message();
                if !selected_ids.contains(&id) && message.is_visible() {
                    chain.push(message);
                }
            }
            chain.reverse();
            ancestors.extend(chain);
        }
        Ok(MessageContext {
            messages: selected.to_vec(),
            reply_context: ancestors,
        })
    }
}

#[cfg(test)]
#[path = "db_context_tests.rs"]
mod tests;
