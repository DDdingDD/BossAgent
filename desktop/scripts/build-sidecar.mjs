// Python sidecar 打包占位（M1）：ARCH §9.6 / §17 计划用 PyInstaller one-dir 产出 crawler/worker.exe，
// 由 electron-builder extraResources 带入；M0 的 Rust 直接运行 crawler/worker.py（依赖本机 Python ≥ 3.10）。
// 用法：npm run build:sidecar

console.log('[build-sidecar] M0：无需打包，Rust 直接运行 crawler/worker.py（本机 Python）。M1 交付 PyInstaller one-dir。');
