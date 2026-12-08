-- 会话已读水位（PRD F-06 未读语义；ARCH §10.2）：unread_count = 对方消息中 sent_at 晚于它的条数。
-- 只有 REST 读取详情与本人发送成功会前移它；MCP 读取不标记。会话行首次创建时写入创建时刻，此前的消息都算已读。
-- 存量行以最近一次同步时间（其次最近消息 / 招呼时间）为水位：升级后未读数从 0 起；仍为 NULL 的行按 0 处理。
ALTER TABLE conversations ADD COLUMN last_read_at TEXT;
UPDATE conversations SET last_read_at = COALESCE(last_synced_at, last_message_at, greeting_sent_at);
