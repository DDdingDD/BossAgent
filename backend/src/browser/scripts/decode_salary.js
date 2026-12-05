// bossagent:decode_salary —— 只读：把薪资文本里的私有区数字（U+E030–U+E039）解码为 0–9（参数：[text]）。
(function (args) {
  const text = String(args[0] || '');
  return { text: text.replace(/[\uE030-\uE039]/g, (ch) => String(ch.charCodeAt(0) - 0xE030)) };
})(arguments);
