import { describe, expect, it } from 'vitest';
import type { PiMessage } from '../types';
import { classifyModelError, deriveFailure, FAILURE_HINT, FAILURE_TITLE, resendablePrompt } from './connectionBanner';
import { foldRetries } from './retryFolding';

const user = (text: string): PiMessage => ({ role: 'user', content: text });
const failed = (errorMessage: string): PiMessage => ({ role: 'assistant', content: '', stopReason: 'error', errorMessage });
const ok = (text: string): PiMessage => ({ role: 'assistant', content: text, stopReason: 'stop' });

describe('classifyModelError', () => {
  it('recognises provider wording for each class', () => {
    const cases: [string, string][] = [
      ['401 Incorrect API key provided: sk-abc', 'auth'],
      ['{"type":"error","error":{"type":"authentication_error","message":"invalid x-api-key"}}', 'auth'],
      ['403 您的账号没有权限访问该模型', 'auth'],
      ['429 You exceeded your current quota, please check your plan and billing details. For more information, read the docs: https://platform.openai.com/docs/guides/error-codes/api-keys.', 'quota'],
      ['402 Insufficient Balance', 'quota'],
      ['{"error":{"code":"1308","message":"您的账户已欠费，请充值后重试"}}', 'quota'],
      ['429 Rate limit reached for gpt-4o in organization org-x on requests per min (RPM): Limit 500, Used 500, Requested 1', 'rate_limit'],
      ['529 {"type":"error","error":{"type":"overloaded_error","message":"Overloaded"}}', 'rate_limit'],
      ['{"error":{"code":"1302","message":"您当前使用该 API 的并发数过高，请降低并发"}}', 'rate_limit'],
      ['404 The model \'gpt-5-mini\' does not exist or you do not have access to it.', 'model'],
      ['404 {"error":{"message":"Model Not Exist","type":"invalid_request_error"}}', 'model'],
      ['x/y is not a valid model ID', 'model'],
      ['504 The request timed out.', 'timeout'],
      ['upstream request timeout', 'timeout'],
      ['fetch failed', 'network'],
      ['connect ECONNREFUSED 127.0.0.1:1234', 'network'],
      ['read ECONNRESET', 'network'],
      ['503 Service Unavailable', 'network'],
      ['The server had an error while processing your request', 'network'],
      ['{"type":"api_error","message":"Internal server error"}', 'network'],
      ['请求失败：连接模型服务失败，请检查网络', 'network'],
    ];
    for (const [text, cls] of cases) expect(classifyModelError(text), text).toBe(cls);
  });

  it('prefers the specific class when several words match', () => {
    // 额度报错里的文档链接带 api-keys；并发提示里带「过高」不含别的类
    expect(classifyModelError('429 … read the docs: https://platform.openai.com/docs/guides/error-codes/api-keys. You exceeded your current quota')).toBe('quota');
    expect(classifyModelError('Error code: 429 - {"error":{"message":"Rate limit reached … too many requests","type":"rate_limit_error"}}')).toBe('rate_limit');
    expect(classifyModelError('401 {"error":{"message":"Invalid API key","type":"invalid_request_error"}}')).toBe('auth');
  });

  it('does not read numbers inside identifiers and falls back to other', () => {
    expect(classifyModelError('request req_4290abc failed')).toBe('other');
    expect(classifyModelError('max_tokens 4040 is too large')).toBe('other');
    expect(classifyModelError('prompt is too long: 215123 tokens > 200000 maximum')).toBe('other');
    expect(classifyModelError('')).toBe('other');
    expect(classifyModelError(undefined as unknown as string)).toBe('other');
  });

  it('has a title and a hint for every class', () => {
    for (const cls of ['auth', 'quota', 'rate_limit', 'model', 'timeout', 'network', 'other'] as const) {
      expect(FAILURE_TITLE[cls]).toMatch(/^chat\.failure\w+Title$/);
      expect(FAILURE_HINT[cls]).toMatch(/^chat\.failure\w+Hint$/);
    }
  });
});

describe('deriveFailure', () => {
  it('returns the settled failure with the number of folded retries', () => {
    const items = foldRetries([user('你好'), failed('fetch failed'), failed('fetch failed'), failed('503 Service Unavailable')]);
    expect(deriveFailure(items, null, 'ready')).toEqual({ class: 'network', message: '503 Service Unavailable', retries: 2 });
  });

  it('stays silent while a retry is running, the agent is busy, or the turn ended well', () => {
    const items = foldRetries([user('你好'), failed('fetch failed')]);
    const retry = { attempt: 1, maxAttempts: 3, errorMessage: 'fetch failed' };
    expect(deriveFailure(items, retry, 'ready')).toBeNull();
    expect(deriveFailure(items, retry, 'streaming')).toBeNull();
    expect(deriveFailure(items, null, 'streaming')).toBeNull();
    expect(deriveFailure(items, null, 'no_model')).toBeNull();
    expect(deriveFailure(foldRetries([user('你好'), failed('x'), ok('好了')]), null, 'ready')).toBeNull();
    expect(deriveFailure(foldRetries([user('你好'), failed('x'), user('再来')]), null, 'ready')).toBeNull();
    expect(deriveFailure([], null, 'ready')).toBeNull();
  });

  it('reports a failure that Pi never retried', () => {
    const items = foldRetries([user('你好'), failed('401 Incorrect API key provided')]);
    expect(deriveFailure(items, null, 'ready')).toEqual({ class: 'auth', message: '401 Incorrect API key provided', retries: 0 });
  });
});

describe('resendablePrompt', () => {
  it('returns the original full message and its original pinned job id', () => {
    const text = '帮我改简历\n\n[岗位 #12] 某公司 · 后端 · 上海 · 20K';
    const items = foldRetries([user('第一句'), ok('好'), user(text), failed('503')]);
    expect(resendablePrompt(items)).toEqual({ text, pinnedJobId: 12 });
  });

  it('keeps an unpinned request unpinned and preserves the original text', () => {
    const items = foldRetries([user('  第一句  '), failed('503')]);
    expect(resendablePrompt(items)).toEqual({ text: '  第一句  ', pinnedJobId: null });
  });

  it('refuses UI-sent system prompts and returns null without a user message', () => {
    expect(resendablePrompt(foldRetries([user('[BossAgent 面试 · 提示] 请给出第 3 题的提示'), failed('503')]))).toBeNull();
    expect(resendablePrompt(foldRetries([ok('你好'), failed('503')]))).toBeNull();
    expect(resendablePrompt([])).toBeNull();
  });
});
