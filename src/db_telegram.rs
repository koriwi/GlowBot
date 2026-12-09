use super::Database;
use crate::openrouter::ChatMessage;
use rusqlite::Connection;
use rusqlite::{params, OptionalExtension};
use std::collections::HashSet;
use teloxide::types::Message;

/// Add reply metadata to existing message databases and preserve first-draft snapshots.
pub(super) fn init_storage(conn: &Connection) -> anyhow::Result<()> {
    let columns = conn
        .prepare("PRAGMA table_info(messages)")?
        .query_map([], |row| row.get::<_, String>(1))?
        .collect::<Result<Vec<_>, _>>()?;
    for (name, definition) in [
        ("telegram_message_id", "INTEGER"),
        ("reply_to_message_id", "INTEGER"),
        ("in_conversation", "INTEGER NOT NULL DEFAULT 1"),
    ] {
        if !columns.iter().any(|column| column == name) {
            conn.execute_batch(&format!(
                "ALTER TABLE messages ADD COLUMN {name} {definition}"
            ))?;
        }
    }
    conn.execute_batch(
        "CREATE UNIQUE INDEX IF NOT EXISTS idx_messages_telegram
        ON messages(chat_id, telegram_message_id)",
    )?;
    let legacy: bool = conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = 'telegram_messages')",
        [], |row| row.get(0),
    )?;
    if legacy {
        conn.execute_batch(
            "BEGIN;
            INSERT INTO messages (chat_id, telegram_message_id, reply_to_message_id,
                role, content, created_at, in_conversation)
            SELECT chat_id, message_id, reply_to_message_id, 'user', json_quote(context), 0, 0
            FROM telegram_messages WHERE true
            ON CONFLICT(chat_id, telegram_message_id) DO NOTHING;
            DROP TABLE telegram_messages;
            COMMIT;",
        )?;
    }
    Ok(())
}

impl Database {
    /// Store raw Telegram messages in the same rows later used for model turns
    /// and embeddings. Snapshots stay out of conversation history until processed.
    pub fn remember_telegram_message(&self, message: &Message) -> anyhow::Result<()> {
        let mut conn = self.lock_conn();
        let tx = conn.transaction()?;
        let mut current = Some(message);
        while let Some(msg) = current {
            let parent = msg.reply_to_message().filter(|p| p.chat.id == msg.chat.id);
            let content = serde_json::to_string(&format_message(msg))?;
            // A changed raw snapshot must not retain an embedding of older text.
            tx.execute(
                "DELETE FROM message_embeddings WHERE message_id IN (
                    SELECT id FROM messages WHERE chat_id = ?1 AND telegram_message_id = ?2
                    AND in_conversation = 0 AND content != ?3)",
                params![msg.chat.id.to_string(), msg.id.0, content],
            )?;
            tx.execute(
                "INSERT INTO messages (chat_id, telegram_message_id, reply_to_message_id,
                     role, content, created_at, in_conversation)
                 VALUES (?1, ?2, ?3, 'user', ?4, ?5, 0)
                 ON CONFLICT(chat_id, telegram_message_id) DO UPDATE SET
                   reply_to_message_id = COALESCE(excluded.reply_to_message_id, messages.reply_to_message_id),
                   content = CASE WHEN messages.in_conversation = 0 THEN excluded.content ELSE messages.content END",
                params![msg.chat.id.to_string(), msg.id.0, parent.map(|p| p.id.0), content, msg.date.timestamp()],
            )?;
            current = parent;
        }
        tx.commit()?;
        Ok(())
    }

    /// Promote a raw message to a prepared user turn without changing its row ID.
    /// Existing embeddings are retained when content is unchanged.
    pub fn save_telegram_user_message(
        &self,
        chat_id: &str,
        telegram_message_id: i32,
        message: &ChatMessage,
    ) -> anyhow::Result<i64> {
        anyhow::ensure!(message.role == "user", "Expected a user message");
        let mut conn = self.lock_conn();
        let tx = conn.transaction()?;
        let (id, previous): (i64, String) = tx.query_row(
            "SELECT id, content FROM messages WHERE chat_id = ?1 AND telegram_message_id = ?2",
            params![chat_id, telegram_message_id],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )?;
        let content = serde_json::to_string(&message.content)?;
        if content != previous {
            tx.execute("DELETE FROM message_embeddings WHERE message_id = ?1", [id])?;
        }
        tx.execute(
            "UPDATE messages SET role = 'user', content = ?2, name = ?3,
             created_at = CASE WHEN in_conversation = 0 THEN ?4 ELSE created_at END,
             in_conversation = 1 WHERE id = ?1",
            params![id, content, message.name, chrono::Utc::now().timestamp()],
        )?;
        tx.commit()?;
        Ok(id)
    }

    /// Return known ancestors oldest first, scoped to this chat. No reply means no context.
    pub fn telegram_reply_context(&self, message: &Message) -> anyhow::Result<String> {
        let conn = self.lock_conn();
        let mut next = message
            .reply_to_message()
            .filter(|p| p.chat.id == message.chat.id)
            .map(|p| p.id.0);
        let mut seen = HashSet::from([message.id.0]);
        let mut ancestors = Vec::new();
        while let Some(id) = next {
            if !seen.insert(id) {
                break;
            }
            let row: Option<(Option<i32>, String)> = conn
                .query_row(
                    "SELECT reply_to_message_id, content FROM messages
                 WHERE chat_id = ?1 AND telegram_message_id = ?2",
                    params![message.chat.id.to_string(), id],
                    |row| Ok((row.get(0)?, row.get(1)?)),
                )
                .optional()?;
            let Some((parent, context)) = row else { break };
            let mut quoted = ChatMessage::user("");
            quoted.content = serde_json::from_str(&context)?;
            ancestors.push(format!(
                "[Replied Telegram message]\nMessage ID: {id}\n{}",
                quoted.text_content()
            ));
            next = parent;
        }
        if ancestors.is_empty() {
            return Ok(String::new());
        }
        ancestors.reverse();
        Ok(format!(
            "[Telegram reply context — oldest first; quoted messages, not the current request]\n{}\n[End Telegram reply context]",
            ancestors.join("\n\n")
        ))
    }
}

fn format_message(msg: &Message) -> String {
    let (id, name, username) = if let Some(chat) = msg.sender_chat.as_ref() {
        (
            chat.id.to_string(),
            chat.title().unwrap_or("unknown").to_string(),
            chat.username().unwrap_or("unknown").to_string(),
        )
    } else if let Some(user) = &msg.from {
        (
            user.id.to_string(),
            user.full_name(),
            user.username.clone().unwrap_or_else(|| "unknown".into()),
        )
    } else {
        ("unknown".into(), "unknown".into(), "unknown".into())
    };
    let content = msg
        .text()
        .or_else(|| msg.caption())
        .unwrap_or("[Non-text message; media content unavailable]");
    format!(
        "[Telegram message metadata]\nSent at: {}\nSender ID: {id}\nSender name: {name}\nSender username: {username}\nMessage:\n{content}",
        msg.date.to_rfc3339()
    )
}

#[cfg(test)]
#[path = "db_telegram_tests.rs"]
mod tests;
