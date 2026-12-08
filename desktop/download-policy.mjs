// 下载策略（M6，ARCH §12.2）：应用里唯一的下载是渲染进程把诊断包 Blob 交给自己源下的 blob: URL。
// 纯函数，方便单测；主进程在 session 的 will-download 里用它决定放行还是取消。

/**
 * `url` 是否由应用自身发起、允许落到用户的磁盘上：
 * - `blob:<origin>/<uuid>`：`<origin>` 必须是渲染进程或后端的源；
 * - 直接的 `/api/diagnostics`：源相同且路径相同才算（令牌由主进程网络层注入）。
 * 其余（外站链接、其它路径）一律不算。
 */
export function isOwnDownload(url, origins) {
  if (typeof url !== 'string') return false;
  const isBlob = url.startsWith('blob:');
  const target = isBlob ? url.slice('blob:'.length) : url;
  let parsed;
  try {
    parsed = new URL(target);
  } catch {
    return false;
  }
  if (!origins.includes(parsed.origin)) return false;
  return isBlob || parsed.pathname === '/api/diagnostics';
}

/** 另存对话框的默认文件名：去掉路径分隔符与空白，空值回退（不设 setSavePath，所以每次都会问）。 */
export function safeDownloadName(fileName) {
  const name = String(fileName ?? '').replace(/[\\/]/g, '_').trim();
  return name || 'bossagent-diagnostics.zip';
}
