use super::{bot_commands::handle_bot_command_impl, BotState};
use crate::commands::{can_interact, parse_command};
use crate::git::GitRepo;
use std::{collections::HashMap, sync::Arc};
use tokio::sync::Mutex;

/// Process an incoming message (free function, can be called without the GlowBot lock).
#[allow(clippy::too_many_arguments)]
pub async fn process_message_impl(
    state: &Arc<Mutex<BotState>>,
    _git_repo: &GitRepo,
    stop_signals: &Arc<std::sync::Mutex<HashMap<String, Arc<std::sync::atomic::AtomicBool>>>>,
    chat_id: &str,
    user_id: &str,
    username: &str,
    text: Option<&str>,
    caption: Option<&str>,
    media: Option<&crate::media::IngestedMedia>,
    sender_name: Option<&str>,
    sent_at: Option<chrono::DateTime<chrono::Utc>>,
    bot_username: &str,
    tg_bot: Option<&teloxide::Bot>,
    telegram_message: Option<&teloxide::types::Message>,
) -> anyhow::Result<Option<String>> {
    let reply_context = if let Some(message) = telegram_message {
        let s = state.lock().await;
        s.db.remember_telegram_message(message)?;
        s.db.telegram_reply_context(message)?
    } else {
        String::new()
    };
    if telegram_message.is_some() && text.is_none() && media.is_none() {
        return Ok(None);
    }
    let reply_to_bot = telegram_message
        .and_then(|m| m.reply_to_message())
        .and_then(|m| m.from.as_ref())
        .is_some_and(|u| u.is_bot && u.username.as_deref() == Some(bot_username));
    let text = text.unwrap_or("");
    let is_command = text.trim().starts_with('/');
    let is_mention = text.contains(&format!("@{}", bot_username)) || reply_to_bot;

    // Check if it's a bot command
    if let Some(command) = parse_command(text) {
        log::info!(
            "bot: parsed command {:?}, dispatching to command handler",
            command
        );
        return handle_bot_command_impl(
            state,
            stop_signals,
            chat_id,
            user_id,
            &command,
            tg_bot,
            _git_repo,
        )
        .await;
    }

    let is_dm = !chat_id.starts_with('-');

    // Check interaction permissions (groups only — DMs don't have interaction_whitelist)
    if !is_dm {
        let chat_config = {
            let s = state.lock().await;
            s.config.chat_config(chat_id)
        };
        if !can_interact(&chat_config, user_id) {
            log::info!(
                "bot: user {} not in interaction whitelist for chat {}, ignoring",
                user_id,
                chat_id
            );
            return Ok(None);
        }
    }

    if !is_dm
        && {
            let s = state.lock().await;
            let chat_config = s.config.chat_config(chat_id);
            matches!(
                chat_config.interaction_mode,
                crate::config::InteractionMode::MentionOnly
            )
        }
        && !is_command
        && !is_mention
    {
        log::info!(
            "bot: chat {} is mention-only and message was not a mention, ignoring",
            chat_id
        );
        return Ok(None);
    }

    if is_command && !is_mention {
        log::info!("bot: message looks like a command but no mention, ignoring");
        return Ok(None);
    }

    let (tools_enabled, dm_blocked) = if is_dm {
        let s = state.lock().await;
        if s.config.dm_config(chat_id).is_some() {
            (true, false)
        } else {
            (false, true) // blocked
        }
    } else {
        (true, false)
    };

    if dm_blocked {
        log::info!(
            "bot: DM from unknown user {} blocked (dms not enabled and no dm config entry)",
            user_id
        );
        return Ok(Some(format!(
            "I don't know you yet. Please ask the bot owner to add your user ID (`{}`) to the `dms` section in the config.",
            user_id
        )));
    }

    log::info!(
        "bot: routing to LLM pipeline (chat={}, user={}, tools_enabled={}, is_dm={}, has_media={})",
        chat_id,
        user_id,
        tools_enabled,
        is_dm,
        media.is_some()
    );

    super::bot_pipeline::process_with_llm_impl(
        state,
        _git_repo,
        stop_signals,
        chat_id,
        user_id,
        username,
        text,
        caption,
        media,
        sender_name,
        sent_at,
        &reply_context,
        telegram_message.map(|m| m.id.0),
        tools_enabled,
        tg_bot,
        Some((
            is_mention || caption.is_some_and(|c| c.contains(&format!("@{}", bot_username))),
            bot_username,
        )),
    )
    .await
}

/// Keep reply context inside the user turn, including for native multimodal requests.
pub(super) fn prepend_reply_context(message: &mut crate::openrouter::ChatMessage, context: &str) {
    use crate::openrouter::{ChatContent, ContentPart};
    if context.is_empty() {
        return;
    }
    match &mut message.content {
        ChatContent::Text(text) => *text = format!("{context}\n\n{text}"),
        ChatContent::Parts(parts) => parts.insert(
            0,
            ContentPart::Text {
                text: context.to_string(),
            },
        ),
    }
}

/// Save the prepared Telegram message in its original row, preserving embedding identity.
pub(super) fn save_current_message(
    db: &crate::db::Database,
    chat_id: &str,
    telegram_id: Option<i32>,
    current: &crate::openrouter::ChatMessage,
) -> anyhow::Result<Vec<i64>> {
    match telegram_id {
        Some(id) => Ok(vec![db.save_telegram_user_message(chat_id, id, current)?]),
        None => db.save_messages(chat_id, std::slice::from_ref(current)),
    }
}

pub(super) fn save_completed_turn(
    db: &crate::db::Database,
    chat_id: &str,
    telegram_id: Option<i32>,
    auto_detect: bool,
    turn: &[crate::openrouter::ChatMessage],
) -> anyhow::Result<Vec<i64>> {
    if auto_detect {
        db.save_messages(chat_id, &turn[1..])
    } else if telegram_id.is_some() {
        let mut ids = save_current_message(db, chat_id, telegram_id, &turn[0])?;
        ids.extend(db.save_messages(chat_id, &turn[1..])?);
        Ok(ids)
    } else {
        db.save_messages(chat_id, turn)
    }
}
