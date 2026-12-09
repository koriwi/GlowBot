CREATE TABLE messages (
    id          INTEGER PRIMARY KEY AUTOINCREMENT,
    chat_id     TEXT    NOT NULL,
    role        TEXT    NOT NULL,
    content     TEXT    NOT NULL,
    name        TEXT,
    tool_calls  TEXT,
    tool_call_id TEXT,
    created_at  INTEGER NOT NULL,
    reasoning   TEXT,
    telegram_message_id INTEGER,
    reply_to_message_id INTEGER,
    in_conversation INTEGER NOT NULL DEFAULT 1
);

CREATE INDEX idx_messages_chat_created ON messages(chat_id, created_at);

CREATE UNIQUE INDEX idx_messages_telegram ON messages(chat_id, telegram_message_id);
