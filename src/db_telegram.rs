use super::Database;
use rusqlite::{params, OptionalExtension};
use std::collections::HashSet;
use teloxide::types::Message;

impl Database {
    /// Keep Telegram reply links separately from model conversation history.
    /// Embedded reply snapshots omit their own parent, so never erase a known link.
    pub fn remember_telegram_message(&self, message: &Message) -> anyhow::Result<()> {
        let mut conn = self.lock_conn();
        let tx = conn.transaction()?;
        let mut current = Some(message);
        while let Some(msg) = current {
            let parent = msg.reply_to_message().filter(|p| p.chat.id == msg.chat.id);
            tx.execute(
                "INSERT INTO telegram_messages (chat_id, message_id, reply_to_message_id, context)
                 VALUES (?1, ?2, ?3, ?4)
                 ON CONFLICT(chat_id, message_id) DO UPDATE SET
                   reply_to_message_id = COALESCE(excluded.reply_to_message_id, telegram_messages.reply_to_message_id),
                   context = excluded.context",
                params![msg.chat.id.to_string(), msg.id.0, parent.map(|p| p.id.0), format_message(msg)],
            )?;
            current = parent;
        }
        tx.commit()?;
        Ok(())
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
                    "SELECT reply_to_message_id, context FROM telegram_messages
                 WHERE chat_id = ?1 AND message_id = ?2",
                    params![message.chat.id.to_string(), id],
                    |row| Ok((row.get(0)?, row.get(1)?)),
                )
                .optional()?;
            let Some((parent, context)) = row else { break };
            ancestors.push(context);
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
        "[Replied Telegram message]\nMessage ID: {}\nSent at: {}\nSender ID: {id}\nSender name: {name}\nSender username: {username}\nMessage:\n{content}",
        msg.id.0, msg.date.to_rfc3339()
    )
}

#[cfg(test)]
#[path = "db_telegram_tests.rs"]
mod tests;
