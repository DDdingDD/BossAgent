// Python sidecar 打包占位（M6）：ARCH §9.6 / §17 计划用 PyInstaller one-dir 产出 crawler/worker.exe，
// 由 electron-builder extraResources 带入；M1–M5 的 Rust 直接运行 crawler/worker.py（依赖本机 Python ≥ 3.10，ADR-023）。
// 用法：npm run build:sidecar

console.log('[build-sidecar] M1–M5：无需打包，Rust 直接运行 crawler/worker.py（本机 Python）。M6 交付 PyInstaller one-dir。');
