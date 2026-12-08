import { describe, expect, it } from 'vitest';
import { ApiError } from '../api';
import en from '../i18n/locales/en.json';
import zhCN from '../i18n/locales/zh-CN.json';
import {
  MAX_MESSAGE_CHARS,
  WRITE_ACTION_BY_PATH,
  actionLabelKey,
  attemptResultTone,
  breakerEffectKey,
  breakerReasonKey,
  breakerReasonParam,
  breakerReasonText,
  attemptStatusLabelKey,
  attemptStatusTone,
  attemptTarget,
  breakerLabelKey,
  canEditTicket,
  channelLabelKey,
  charCount,
  defaultChannel,
  deliveryLabelKey,
  deliveryTone,
  exchangeLabelKey,
  exchangeTone,
  isAttemptInFlight,
  needsSettings,
  isPlatformWriteAction,
  openBreakerScopes,
  outcomeLabelKey,
  outcomeTone,
  parseWriteTarget,
  runsInBrowser,
  ticketChannel,
  ticketOrigin,
  ticketText,
  uiWriteArgsFromPreview,
  uiWriteArgsFromTicket,
  validateOutgoing,
  writeErrorKey,
  writeErrorText,
  writeExecuteBody,
  writePathAction,
} from './write';
import type { Ticket } from '../types';

type LocaleTree = string | { [key: string]: LocaleTree };

function localeText(locale: LocaleTree, key: string, options: Record<string, unknown> = {}): string {
  let node: LocaleTree = locale;
  for (const segment of key.split('.')) {
    if (typeof node === 'string') return key;
    node = node[segment];
    if (node === undefined) return key;
  }
  if (typeof node !== 'string') return key;
  return Object.entries(options).reduce((text, [name, value]) => text.replaceAll(`{{${name}}}`, String(value)), node);
}

function ticket(action: string, params: Record<string, unknown>, channel?: string): Ticket {
  return {
    id: '00000000-0000-4000-8000-000000000001',
    action,
    project_id: 1,
    job_id: 10,
    origin: 'agent',
    status: 'pending',
    fingerprint: 'x',
    reject_reason: null,
    expires_at: '2026-12-06T00:00:00Z',
    preview: { action, title: 't', target: {}, params, impact: 'i', warnings: [], ...(channel ? { channel } : {}) },
  };
}

describe('platform write actions', () => {
  it('recognizes the three write actions and their REST path segments', () => {
    expect(isPlatformWriteAction('send_greeting')).toBe(true);
    expect(isPlatformWriteAction('send_message')).toBe(true);
    expect(isPlatformWriteAction('exchange_wechat')).toBe(true);
    expect(isPlatformWriteAction('start_collection')).toBe(false);
    expect(isPlatformWriteAction(null)).toBe(false);
    expect(writePathAction('send_greeting')).toBe('greeting');
    expect(writePathAction('send_message')).toBe('message');
    expect(writePathAction('exchange_wechat')).toBe('wechat');
    expect(writePathAction('other')).toBeNull();
    expect(actionLabelKey('send_message')).toBe('write.action.send_message');
    expect(actionLabelKey('other')).toBe('write.action.unknown');
  });

  it('defaults the channel per action like the server does', () => {
    expect(defaultChannel('send_greeting')).toBe('page');
    expect(defaultChannel('exchange_wechat')).toBe('page');
    expect(defaultChannel('send_message')).toBe('mqtt');
    expect(channelLabelKey('mqtt')).toBe('write.channel.mqtt');
    expect(channelLabelKey('carrier-pigeon')).toBe('write.channel.unknown');
  });

  it('only message tickets are editable and carry text / channel from the preview params', () => {
    const message = ticket('send_message', { job_id: 10, channel: 'mqtt', text: '您好' }, 'mqtt');
    const greeting = ticket('send_greeting', { job_id: 10, channel: 'page', text: '你好' }, 'page');
    expect(canEditTicket(message)).toBe(true);
    expect(canEditTicket(greeting)).toBe(false);
    expect(ticketText(message)).toBe('您好');
    expect(ticketText(greeting)).toBeNull();
    expect(ticketChannel(message)).toBe('mqtt');
    // 旧预览没有 channel 字段 → 按动作缺省
    expect(ticketChannel({ action: 'send_greeting', preview: { params: {} } } as unknown as Ticket)).toBe('page');
  });
  it('uses the server origin and conservatively treats missing or unknown origins as agent', () => {
    expect(ticketOrigin(ticket('send_message', {}))).toBe('agent');
    expect(ticketOrigin({ ...ticket('send_message', {}), origin: 'ui' })).toBe('ui');
    expect(ticketOrigin({ ...ticket('send_message', {}), origin: 'future-origin' })).toBe('agent');
    const legacy = ticket('send_message', {});
    delete legacy.origin;
    expect(ticketOrigin(legacy)).toBe('agent');
  });
});

describe('attempt presentation helpers', () => {
  it('maps status / result to tones and in-flight state', () => {
    expect(isAttemptInFlight('reserved')).toBe(true);
    expect(isAttemptInFlight('attempted')).toBe(true);
    for (const status of ['released', 'completed', 'needs_manual_review', null]) expect(isAttemptInFlight(status)).toBe(false);
    expect(attemptStatusTone('attempted')).toBe('accent');
    expect(attemptStatusTone('completed')).toBe('ok');
    expect(attemptStatusTone('needs_manual_review')).toBe('warn');
    expect(attemptStatusTone('released')).toBe('muted');
    expect(attemptResultTone('verified')).toBe('ok');
    expect(attemptResultTone('already_sent')).toBe('accent');
    expect(attemptResultTone('unverified')).toBe('warn');
    expect(attemptResultTone('not_sent')).toBe('warn');
    expect(attemptResultTone('rejected')).toBe('bad');
    expect(attemptResultTone(null)).toBe('muted');
  });

  it('formats the target and label keys', () => {
    expect(attemptTarget({ company: '字节跳动', job_title: '后端开发' })).toBe('字节跳动 · 后端开发');
    expect(attemptTarget({ company: '', job_title: '（岗位已删除）' })).toBe('（岗位已删除）');
    expect(deliveryLabelKey('message_verified')).toBe('write.delivery.message_verified');
    expect(deliveryLabelKey('something-new')).toBe('write.delivery.unknown');
    expect(deliveryLabelKey(null)).toBe('write.delivery.unknown');
    expect(exchangeLabelKey('exchange_verified')).toBe('write.exchange.exchange_verified');
    expect(exchangeLabelKey('weird')).toBe('write.exchange.none');
    expect(breakerLabelKey('send')).toBe('breaker.scope.send');
    expect(breakerLabelKey('page_write')).toBe('breaker.scope.page_write');
  });

  it('lists open breaker scopes in a stable order and tolerates a missing snapshot', () => {
    const closed = { open: false, reason: null, tripped_at: null };
    expect(openBreakerScopes(null)).toEqual([]);
    expect(openBreakerScopes({ send: closed, page_write: closed })).toEqual([]);
    expect(openBreakerScopes({ send: { open: true, reason: 'x', tripped_at: null }, page_write: closed })).toEqual(['send']);
    expect(openBreakerScopes({ send: closed, page_write: { open: true, reason: 'y', tripped_at: null } })).toEqual(['page_write']);
  });

  // 原因词汇来自 backend/src/messaging（execute.rs / mod.rs 的 trip_breaker 调用点）；词汇外回退显示原文
  it('maps breaker reasons from the backend vocabulary to label keys and falls back for anything else', () => {
    for (const reason of ['verify_page', 'page_identity_mismatch', 'account_mismatch']) {
      expect(breakerReasonKey(reason)).toBe(`breaker.reasonKind.${reason}`);
      expect(breakerReasonParam(reason)).toEqual({});
    }
    expect(breakerReasonKey('publish_rejected:7')).toBe('breaker.reasonKind.publish_rejected');
    expect(breakerReasonParam('publish_rejected:7')).toEqual({ code: '7' });
    expect(breakerReasonParam('publish_rejected:')).toEqual({});
    for (const unknown of [null, undefined, '', '上次会话触发（原因未记录）', 'publish_rejected:', 'verify_page ', 'Verify_Page']) {
      expect(breakerReasonKey(unknown)).toBeNull();
      expect(breakerReasonParam(unknown)).toEqual({});
    }
    expect(breakerEffectKey('send')).toBe('breaker.effect.send');
    expect(breakerEffectKey('page_write')).toBe('breaker.effect.page_write');
  });

  it('localizes known breaker reasons through real bilingual resources and shows raw text for anything else', () => {
    for (const locale of [zhCN, en] as LocaleTree[]) {
      for (const reason of ['verify_page', 'page_identity_mismatch', 'account_mismatch', 'publish_rejected:7']) {
        const key = breakerReasonKey(reason)!;
        expect(localeText(locale, key), key).not.toBe(key);
      }
    }
    const translate = (key: string, options?: Record<string, unknown>) => localeText(zhCN as LocaleTree, key, options);
    expect(breakerReasonText(translate, { reason: 'verify_page' })).toBe(zhCN.breaker.reasonKind.verify_page);
    expect(breakerReasonText(translate, { reason: 'publish_rejected:7' })).toBe(zhCN.breaker.reasonKind.publish_rejected.replace('{{code}}', '7'));
    expect(breakerReasonText(translate, { reason: '上次会话触发（原因未记录）' })).toBe('上次会话触发（原因未记录）');
    expect(breakerReasonText(translate, { reason: null })).toBeNull();
    expect(breakerReasonText(translate, null)).toBeNull();
  });

  it('offers the browser view only for writes that run in the visible browser', () => {
    expect(runsInBrowser('page')).toBe(true);
    // MQTT 通道不经过浏览器，没有窗口可看
    expect(runsInBrowser('mqtt')).toBe(false);
    expect(runsInBrowser(null)).toBe(false);
    expect(runsInBrowser(undefined)).toBe(false);
  });
});

describe('outcome presentation and UI execute helpers', () => {
  const translate = (key: string, options?: Record<string, unknown>) => (options ? `${key} ${JSON.stringify(options)}` : key);

  it('maps outcome / attempt status to label keys and tones', () => {
    expect(outcomeLabelKey('message_verified')).toBe('write.status.message_verified');
    expect(outcomeLabelKey('needs_manual_review')).toBe('write.status.unknown');
    expect(outcomeLabelKey(null)).toBe('write.status.unknown');
    expect(outcomeTone('exchange_verified')).toBe('ok');
    expect(outcomeTone('already_sent')).toBe('accent');
    expect(outcomeTone('unverified')).toBe('warn');
    expect(outcomeTone('rejected')).toBe('bad');
    expect(outcomeTone('whatever')).toBe('muted');
    expect(attemptStatusLabelKey('needs_manual_review')).toBe('write.attemptStatus.needs_manual_review');
    expect(attemptStatusLabelKey('done')).toBe('write.attemptStatus.unknown');
    expect(deliveryTone('message_verified')).toBe('ok');
    expect(deliveryTone('pending')).toBe('accent');
    expect(deliveryTone('unverified')).toBe('warn');
    expect(deliveryTone('rejected')).toBe('bad');
    expect(deliveryTone(null)).toBe('muted');
    expect(exchangeTone('exchange_verified')).toBe('ok');
    expect(exchangeTone('already_exchanged')).toBe('accent');
    expect(exchangeTone('failed')).toBe('bad');
    expect(exchangeTone('none')).toBe('muted');
  });

  it('parses the preview target and rejects malformed shapes', () => {
    expect(parseWriteTarget({ job_id: 10, company: '字节跳动', title: '后端开发', boss_job_id: 'abc', aligned: true })).toEqual({ company: '字节跳动', title: '后端开发', aligned: true });
    expect(parseWriteTarget({ company: 'x', title: 1, aligned: 'yes' })).toEqual({ company: 'x', title: '', aligned: false });
    expect(parseWriteTarget(null)).toBeNull();
    expect(parseWriteTarget('job')).toBeNull();
    expect(WRITE_ACTION_BY_PATH).toEqual({ greeting: 'send_greeting', message: 'send_message', wechat: 'exchange_wechat' });
  });

  it('shares preview extraction between first registration and ticket hydration', () => {
    const message = { ...ticket('send_message', { job_id: 10, channel: 'mqtt', text: '您好' }, 'mqtt'), origin: 'ui' };
    expect(uiWriteArgsFromPreview('send_message', 10, message.preview)).toEqual({ action: 'send_message', jobId: 10, channel: 'mqtt', text: '您好' });
    // 刷新后没有内存参数缓存：由服务端水合的票据 preview 重建同一份参数。
    expect(uiWriteArgsFromTicket(message)).toEqual(uiWriteArgsFromPreview('send_message', 10, message.preview));
    expect(writeExecuteBody(message.id, uiWriteArgsFromTicket(message)!)).toEqual({ confirmation_id: message.id, channel: 'mqtt', text: '您好' });

    const greeting = { ...ticket('send_greeting', { job_id: 10, channel: 'page', text: '服务端固定话术' }, 'page'), origin: 'ui' };
    const greetingArgs = uiWriteArgsFromPreview('send_greeting', 10, greeting.preview);
    expect(greetingArgs).toEqual({ action: 'send_greeting', jobId: 10, channel: 'page' });
    expect(uiWriteArgsFromTicket(greeting)).toEqual(greetingArgs);
    expect(writeExecuteBody(greeting.id, greetingArgs!)).toEqual({ confirmation_id: greeting.id, channel: 'page' });

    const exchange = { ...ticket('exchange_wechat', { job_id: 10, channel: 'page', text: '不应外发' }, 'page'), origin: 'ui' };
    expect(uiWriteArgsFromTicket(exchange)).toEqual({ action: 'exchange_wechat', jobId: 10, channel: 'page' });
    expect(writeExecuteBody(exchange.id, uiWriteArgsFromTicket(exchange)!)).toEqual({ confirmation_id: exchange.id, channel: 'page' });
    expect(uiWriteArgsFromPreview('other', 10, exchange.preview)).toBeNull();
    expect(uiWriteArgsFromTicket({ ...ticket('start_collection', {}), job_id: 10 })).toBeNull();
    expect(uiWriteArgsFromTicket({ ...ticket('send_greeting', {}), job_id: null })).toBeNull();
  });

  it('defensively strips text from greeting and exchange execute bodies', () => {
    for (const action of ['send_greeting', 'exchange_wechat']) {
      const args = { action, jobId: 10, channel: 'page', text: '异常正文' };
      expect(writeExecuteBody('ticket-id', args)).toEqual({ confirmation_id: 'ticket-id', channel: 'page' });
    }
    expect(writeExecuteBody('ticket-id', { action: 'send_message', jobId: 10, channel: 'mqtt', text: '保留正文' })).toEqual({
      confirmation_id: 'ticket-id',
      channel: 'mqtt',
      text: '保留正文',
    });
  });

  it('explains platform write errors with a hint and flags the ones that need the settings page', () => {
    expect(writeErrorKey('BREAKER_OPEN')).toBe('write.error.BREAKER_OPEN');
    expect(writeErrorKey('INTERNAL')).toBeNull();
    expect(writeErrorText(new ApiError(503, 'BREAKER_OPEN', '平台写已熔断'), translate)).toBe('平台写已熔断（write.error.BREAKER_OPEN）');
    expect(writeErrorText(new ApiError(500, 'INTERNAL', 'boom'), translate)).toBe('boom');
    expect(writeErrorText(new Error('plain'), translate)).toBe('plain');
    for (const code of ['BREAKER_OPEN', 'CHROMEDRIVER_UNAVAILABLE', 'LOGIN_REQUIRED', 'COOKIE_NOT_READY']) expect(needsSettings(code), code).toBe(true);
    for (const code of ['THROTTLED', 'JOB_CLOSED', 'INTERNAL', '']) expect(needsSettings(code), code).toBe(false);
  });
});

describe('validateOutgoing mirrors the server rules', () => {
  it('trims and accepts a plain single-line question', () => {
    expect(validateOutgoing('  您好，这个岗位支持远程吗？  ')).toEqual({ ok: true, text: '您好，这个岗位支持远程吗？' });
    expect(validateOutgoing('Node.js / Vue3 / React 18.2.0，3 年经验')).toEqual({ ok: true, text: 'Node.js / Vue3 / React 18.2.0，3 年经验' });
    expect(validateOutgoing('期望 25k，坐标上海')).toEqual({ ok: true, text: '期望 25k，坐标上海' });
    expect(validateOutgoing('可以加我微信哦')).toEqual({ ok: true, text: '可以加我微信哦' });
  });

  it('rejects links, contacts and wechat-style ids', () => {
    const cases: [string, string][] = [
      ['看 https://example.com', 'url'],
      ['见 www.example.com', 'url'],
      ['[点这里](https://x.io)', 'link'],
      ['github.com/someone', 'domain'],
      ['zhangsan@example.com', 'email'],
      ['我电话 13800138000', 'phone'],
      ['微信 abc_123', 'wechat'],
      ['VX: abc12345', 'wechat'],
    ];
    for (const [text, issue] of cases) expect(validateOutgoing(text), text).toEqual({ ok: false, issue });
  });

  it('rejects empty, too long, multiline and control characters', () => {
    expect(validateOutgoing('   ')).toEqual({ ok: false, issue: 'empty' });
    expect(validateOutgoing('第一行\n第二行')).toEqual({ ok: false, issue: 'multiline' });
    expect(validateOutgoing('带\t制表')).toEqual({ ok: false, issue: 'control' });
    // U+2028 行分隔符与 U+3000 全角空格：不是普通空格的空白一律拒绝
    expect(validateOutgoing('带\u2028分隔')).toEqual({ ok: false, issue: 'control' });
    expect(validateOutgoing('带\u3000全角空格')).toEqual({ ok: false, issue: 'control' });
    expect(validateOutgoing('字'.repeat(MAX_MESSAGE_CHARS + 1))).toEqual({ ok: false, issue: 'too_long' });
    expect(validateOutgoing('字'.repeat(MAX_MESSAGE_CHARS))).toEqual({ ok: true, text: '字'.repeat(MAX_MESSAGE_CHARS) });
    expect(charCount('😀字')).toBe(2);
  });
});
