// 面试回合标记解析器的用例（node --test resources/pi-extensions/interview-turn.test.mjs）。
// 用例与 Rust 侧的契约测试（backend/src/interviews/capture.rs）共用 backend/tests/fixtures/interview-turn.json：
// 这里的期望是解析器的输出；Rust 侧断言同一份输出是 `parse_turn` 接受的形状（`rust_rejects` 的用例除外）。

import test from 'node:test';
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { dirname, join } from 'node:path';
import { fileURLToPath } from 'node:url';
import { parseInterviewTurn } from './interview-turn.mjs';

const here = dirname(fileURLToPath(import.meta.url));
const cases = JSON.parse(readFileSync(join(here, '../../backend/tests/fixtures/interview-turn.json'), 'utf8'));

test('共用用例覆盖四种段落类型与 Rust 拒收的情形', () => {
  const kinds = new Set(cases.flatMap((c) => (c.expected ? c.expected.segments : []).map((s) => s.kind)));
  assert.deepEqual([...kinds].sort(), ['followup', 'hint', 'question', 'summary']);
  assert.ok(cases.some((c) => c.expected === null), '应有返回 null 的用例');
  assert.ok(cases.some((c) => c.rust_rejects), '应有 Rust 拒收的用例');
});

for (const [i, c] of cases.entries()) {
  test(`#${i + 1} ${c.name}`, () => {
    const turn = parseInterviewTurn(c.raw);
    assert.deepEqual(turn, c.expected);
    if (turn) {
      // 条目类型与 Rust 常量一致；输出不再带解析器的中间状态
      assert.equal(turn.version, 1);
      assert.deepEqual(Object.keys(turn).sort(), ['segments', 'text', 'version']);
      // 幂等：对规范化后的全文再解析一次，结果不变
      assert.deepEqual(parseInterviewTurn(turn.text), turn);
      for (const s of turn.segments) {
        assert.ok(turn.text.includes(s.text), '段落在全文里');
        assert.equal(s.kind === 'question', 'question_no' in s, '只有题目段带题号');
      }
    }
  });
}
