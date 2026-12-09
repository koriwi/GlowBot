CREATE TABLE IF NOT EXISTS telegram_messages (
    chat_id TEXT NOT NULL,
    message_id INTEGER NOT NULL,
    reply_to_message_id INTEGER,
    context TEXT NOT NULL,
    PRIMARY KEY (chat_id, message_id)
);
