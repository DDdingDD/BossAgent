import { defineConfig } from 'vite';
import tailwindcss from '@tailwindcss/vite';
import react from '@vitejs/plugin-react';

// 开发服务器由 desktop/scripts/run-desktop-dev.mjs 程序化启动（/api、/ws 代理到 Rust，Origin 进白名单）；
// 本文件只配置插件与产物拆分。打包版产物 web/dist 由 Rust 同源托管（ARCH §9.1、ADR-009）。
export default defineConfig({
  plugins: [react(), tailwindcss()],
  build: {
    rollupOptions: {
      output: {
        manualChunks(id) {
          const normalizedId = id.replace(/\\/g, '/');
          if (!normalizedId.includes('/node_modules/')) return undefined;

          if (normalizedId.includes('/react/') || normalizedId.includes('/react-dom/') || normalizedId.includes('/scheduler/')) {
            return 'react-vendor';
          }
          if (normalizedId.includes('/lucide-react/')) {
            return 'icon-vendor';
          }
          if (
            normalizedId.includes('/react-markdown/') ||
            normalizedId.includes('/remark-') ||
            normalizedId.includes('/rehype-') ||
            normalizedId.includes('/micromark') ||
            normalizedId.includes('/mdast-util-') ||
            normalizedId.includes('/hast-util-') ||
            normalizedId.includes('/unist-util-') ||
            normalizedId.includes('/unified/') ||
            normalizedId.includes('/vfile')
          ) {
            return 'markdown-vendor';
          }
          return undefined;
        },
      },
    },
  },
});
