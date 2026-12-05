/**
 * 会话通知订阅的标识前缀。
 *
 * 通知是会话级事实，不归属任何 Interaction，因此与正文订阅（`interaction:`）
 * 和轮次头订阅（`session-turns:`）必须分开。
 */
export const SESSION_NOTIFICATIONS_PREFIX = 'session-notifications:';
