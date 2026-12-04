/** 输入框最多向上伸展 6 行；单行 22px、上下内边距合计 20px。 */
export const MAX_ROWS = 6;
export const LINE_HEIGHT = 22;
export const VERTICAL_PADDING = 20;
/** 输入框高度上限，与 `tokens.css` 的 `.composer-input` 同一取值。 */
export const MAX_HEIGHT = LINE_HEIGHT * MAX_ROWS + VERTICAL_PADDING;

/* 占位文案：窄列下也要一行放得下；键盘提示只在列宽足够时出现。 */
export const PLACEHOLDER_READY = '给 Axon 发送消息，@ 引用文件';
export const PLACEHOLDER_OCCUPIED = '请在上方向模型回复，或收起卡片自由输入...';
export const PLACEHOLDER_DISABLED = '会话未就绪...';
export const KEYBOARD_HINT = 'Shift + Enter 换行';

/** 两组候选菜单的列表 id：输入框用它声明 aria-controls 与 aria-activedescendant。 */
export const SLASH_LIST_ID = 'composer-slash-candidates';
export const REFERENCE_LIST_ID = 'composer-reference-candidates';

/** 按住说话的收音上限：与微信一致，60 秒自动结束并转写。 */
export const DICTATION_LIMIT_MS = 60_000;
