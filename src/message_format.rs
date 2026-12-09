pub(crate) fn message_metadata_prefix(
    user_id: &str,
    username: &str,
    sender_name: Option<&str>,
    sent_at: Option<chrono::DateTime<chrono::Utc>>,
) -> String {
    let sent_at = sent_at.unwrap_or_else(chrono::Utc::now).to_rfc3339();
    let sender_id = if user_id.trim().is_empty() {
        "unknown"
    } else {
        user_id
    };
    let sender_username = if username.trim().is_empty() {
        "unknown"
    } else {
        username
    };
    let sender_name = sender_name
        .filter(|name| !name.trim().is_empty())
        .unwrap_or("unknown");

    format!(
        "[Telegram message metadata]\nSent at: {sent_at}\nSender ID: {sender_id}\nSender name: {sender_name}\nSender username: {sender_username}"
    )
}

pub(crate) fn format_user_text(metadata_prefix: &str, text: &str) -> String {
    if text.trim().is_empty() {
        metadata_prefix.to_string()
    } else {
        format!("{metadata_prefix}\n\nMessage:\n{text}")
    }
}
