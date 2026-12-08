// 设置页「沟通与浏览器」的输入（M6，PRD F-09-08；ARCH 附录 F）：节流与 ChromeDriver 的设置键 M4 起可经
// `PUT /api/settings` 写入，但 `GET /api/settings` 只对 `ui.*` 补默认值，所以这些 int 键的默认值与范围在这里维护，
// 与后端 `api/rest/settings.rs` 的校验同口径（只用于即时反馈，服务端校验才是权威）。纯函数，不发请求。

/** 附录 F 的数值设置键：存储键、范围与默认值。 */
export const NUMBER_SETTINGS = {
  minIntervalS: { key: 'throttle.min_interval_s', min: 30, max: 3600, fallback: 60 },
  dailyGreetings: { key: 'throttle.daily_greetings', min: 1, max: 50, fallback: 10 },
  cdpPort: { key: 'cdp.port', min: 1024, max: 65535, fallback: 9333 },
  chromedriverPort: { key: 'chromedriver.port', min: 1024, max: 65535, fallback: 9515 },
} as const;

export type NumberSettingField = keyof typeof NUMBER_SETTINGS;
export const NUMBER_SETTING_FIELDS = Object.keys(NUMBER_SETTINGS) as NumberSettingField[];

export const CHROMEDRIVER_PATH_KEY = 'chromedriver.path';

/** 存储值 → 数字：未保存或类型不符时取该键的默认值。 */
export function numberSetting(raw: unknown, field: NumberSettingField): number {
  return typeof raw === 'number' && Number.isFinite(raw) ? raw : NUMBER_SETTINGS[field].fallback;
}

export type NumberProblem = 'empty' | 'notInteger' | 'outOfRange';

export type ParsedNumber = { ok: true; value: number } | { ok: false; problem: NumberProblem };

/** 输入框文本 → 范围内的整数（两端含）。 */
export function parseBoundedNumber(text: string, min: number, max: number): ParsedNumber {
  const trimmed = text.trim();
  if (trimmed === '') return { ok: false, problem: 'empty' };
  const value = Number(trimmed);
  if (!Number.isInteger(value)) return { ok: false, problem: 'notInteger' };
  if (value < min || value > max) return { ok: false, problem: 'outOfRange' };
  return { ok: true, value };
}

/** 「沟通与浏览器」分区的输入框草稿（都是字符串，便于用户输入中途状态）。 */
export interface MessagingDrafts {
  minIntervalS: string;
  dailyGreetings: string;
  cdpPort: string;
  chromedriverPort: string;
  chromedriverPath: string;
}

/** 已保存的设置 → 草稿初值（未保存的键显示默认值）。 */
export function messagingDrafts(stored: Record<string, unknown> | null | undefined): MessagingDrafts {
  const number = (field: NumberSettingField) => String(numberSetting(stored?.[NUMBER_SETTINGS[field].key], field));
  const path = stored?.[CHROMEDRIVER_PATH_KEY];
  return {
    minIntervalS: number('minIntervalS'),
    dailyGreetings: number('dailyGreetings'),
    cdpPort: number('cdpPort'),
    chromedriverPort: number('chromedriverPort'),
    chromedriverPath: typeof path === 'string' ? path : '',
  };
}

export type MessagingProblems = Partial<Record<NumberSettingField, NumberProblem>>;

export interface MessagingPatch {
  /** 只含发生变化的键；有输入不合法时恒为空对象。 */
  patch: Record<string, number | string>;
  /** 每个不合法输入的原因（全部合法为空对象）。 */
  problems: MessagingProblems;
  /** 是否有键发生了变化（不看合法性）。 */
  dirty: boolean;
}

/** 草稿 → `PUT /api/settings` 的键值补丁：数值键按范围解析并只保留变化的，路径键去首尾空白后比较。 */
export function buildMessagingPatch(drafts: MessagingDrafts, stored: Record<string, unknown> | null | undefined): MessagingPatch {
  const patch: Record<string, number | string> = {};
  const problems: MessagingProblems = {};
  let dirty = false;
  for (const field of NUMBER_SETTING_FIELDS) {
    const { key, min, max } = NUMBER_SETTINGS[field];
    const parsed = parseBoundedNumber(drafts[field], min, max);
    dirty = dirty || drafts[field].trim() !== String(numberSetting(stored?.[key], field));
    if (!parsed.ok) {
      problems[field] = parsed.problem;
      continue;
    }
    if (parsed.value !== numberSetting(stored?.[key], field)) patch[key] = parsed.value;
  }
  const path = drafts.chromedriverPath.trim();
  const storedPath = stored?.[CHROMEDRIVER_PATH_KEY];
  const savedPath = typeof storedPath === 'string' ? storedPath.trim() : '';
  dirty = dirty || path !== savedPath;
  if (path !== savedPath) patch[CHROMEDRIVER_PATH_KEY] = path;
  return Object.keys(problems).length === 0 ? { patch, problems, dirty } : { patch: {}, problems, dirty };
}
