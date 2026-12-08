import assert from 'node:assert/strict';
import { test } from 'node:test';
import { isOwnDownload, safeDownloadName } from './download-policy.mjs';

const origins = ['http://localhost:5173', 'http://127.0.0.1:51234'];

test('isOwnDownload: blob URLs from the renderer or backend origin are allowed', () => {
  assert.equal(isOwnDownload('blob:http://localhost:5173/8f1c2d3e-0000-1111-2222-333344445555', origins), true);
  assert.equal(isOwnDownload('blob:http://127.0.0.1:51234/8f1c2d3e-0000-1111-2222-333344445555', origins), true);
});

test('isOwnDownload: the diagnostics endpoint itself is allowed on both origins (dev proxy / packaged same-origin)', () => {
  assert.equal(isOwnDownload('http://localhost:5173/api/diagnostics', origins), true);
  assert.equal(isOwnDownload('http://127.0.0.1:51234/api/diagnostics', origins), true);
});

test('isOwnDownload: everything else is cancelled', () => {
  const blocked = [
    'blob:https://www.zhipin.com/8f1c2d3e-0000-1111-2222-333344445555',
    'blob:null/8f1c2d3e-0000-1111-2222-333344445555',
    'https://www.zhipin.com/api/diagnostics',
    'http://localhost:5173/api/jobs/export',
    'http://localhost:5173/api/diagnostics/other',
    'http://127.0.0.1:51234/resume/x.pdf',
    'file:///C:/Windows/win.ini',
    'data:text/plain,hello',
    'not a url',
    '',
    null,
    undefined,
    42,
  ];
  for (const url of blocked) assert.equal(isOwnDownload(url, origins), false, String(url));
});

test('isOwnDownload: a blob URL whose embedded origin is a look-alike is not trusted', () => {
  assert.equal(isOwnDownload('blob:http://localhost:5173.evil.example/abc', origins), false);
  assert.equal(isOwnDownload('blob:http://localhost:5173@evil.example/abc', origins), false);
});

test('safeDownloadName: strips path separators and falls back on an empty name', () => {
  assert.equal(safeDownloadName('bossagent-diagnostics-20261207-093000.zip'), 'bossagent-diagnostics-20261207-093000.zip');
  assert.equal(safeDownloadName('..\\..\\evil.zip'), '.._.._evil.zip');
  assert.equal(safeDownloadName('  '), 'bossagent-diagnostics.zip');
  assert.equal(safeDownloadName(undefined), 'bossagent-diagnostics.zip');
});
