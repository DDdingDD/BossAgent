// 生成应用图标（M6 阶段 C，ARCH §5.3 / §17）：零依赖，手写 PNG 编码（node:zlib）与 ICO 封装，同样的输入总是产出同样的字节。
// 画法：在 1536 px 的画布上按归一化几何逐点采样（圆角渐变底 + 白色公文包），再盒式滤波降采样到 16 / 32 / 48 / 64 / 128 / 256；
// 1536 是这六个尺寸的公倍数，每个尺寸都是整数倍的盒。两套几何：48 及以上用细节版（锁扣 + 细缝），16 / 32 用紧凑版
// （坐标对齐 16 px 网格、无锁扣、缝一像素粗并取渐变的深色端），小尺寸下不会糊成一条灰带。
// 输出 desktop/build/icon.png（256）与 desktop/build/icon.ico（16–128 为 32 位 BMP 条目，256 为 PNG 条目），两个生成物提交入库；
// electron-builder 用 win.icon 把 ICO 写进 exe 与安装包，打包版的窗口图标从 extraResources 取（见 main.mjs 的 createWindow），
// 托盘继续用 exe 自带的图标。用法：npm --prefix desktop run icon

import { mkdirSync, writeFileSync } from 'node:fs';
import { dirname, join, resolve } from 'node:path';
import { fileURLToPath } from 'node:url';
import { deflateSync } from 'node:zlib';

const here = dirname(fileURLToPath(import.meta.url));
export const OUTPUT_DIR = resolve(here, '..', 'build');
export const SIZES = Object.freeze([16, 32, 48, 64, 128, 256]);
/** 采样画布边长：6 × 256，同时是其余五个尺寸的整数倍。 */
const MASTER = 1536;
/** 不超过这个尺寸的图标用紧凑版几何。 */
const COMPACT_MAX = 32;

// 配色取自 Web 主题的强调色（web/src/styles/index.css）：深色主题的 accent → blue-800，左上到右下。
const TOP = [0x4f, 0x8f, 0xf7];
const BOTTOM = [0x1e, 0x40, 0xaf];
const CANVAS = { x0: 0, y0: 0, x1: 1, y1: 1, r: 0.215 };

// 公文包（归一化坐标，y 向下）：箱体、提手（外框去掉内孔）、盖与箱体之间的一道缝、缝中间的锁扣（可无）。
// seamShade 是缝相对底色的压暗系数。
const DETAILED = {
  body: { x0: 0.195, y0: 0.375, x1: 0.805, y1: 0.79, r: 0.06 },
  handleOuter: { x0: 0.365, y0: 0.225, x1: 0.635, y1: 0.46, r: 0.075 },
  handleInner: { x0: 0.435, y0: 0.285, x1: 0.565, y1: 0.47, r: 0.03 },
  seam: { y0: 0.535, y1: 0.565 },
  latch: { x0: 0.45, y0: 0.5, x1: 0.55, y1: 0.615, r: 0.035 },
  seamShade: 0.8,
};
// 紧凑版：全部落在 1/16 网格上——16 px 时箱体 10 × 6 px、提手环壁 2 px、缝 1 px。
const COMPACT = {
  body: { x0: 0.1875, y0: 0.4375, x1: 0.8125, y1: 0.8125, r: 0.0625 },
  handleOuter: { x0: 0.3125, y0: 0.1875, x1: 0.6875, y1: 0.5, r: 0.0625 },
  handleInner: { x0: 0.4375, y0: 0.3125, x1: 0.5625, y1: 0.5, r: 0 },
  seam: { y0: 0.625, y1: 0.6875 },
  latch: null,
  seamShade: 0.55,
};

function insideRoundRect(x, y, { x0, y0, x1, y1, r }) {
  if (x < x0 || x > x1 || y < y0 || y > y1) return false;
  // 到四角圆心的水平 / 垂直超出量：落在直边范围内时为 0，落在圆角区域时按圆判断
  const dx = Math.max(x0 + r - x, x - (x1 - r), 0);
  const dy = Math.max(y0 + r - y, y - (y1 - r), 0);
  return dx * dx + dy * dy <= r * r;
}

/** 归一化坐标处的颜色（直通 alpha，覆盖只有 0 / 1 两档，抗锯齿靠降采样），写入 out 并返回 out。测试用。 */
export function sample(x, y, out = [0, 0, 0, 0], compact = false) {
  out[0] = 0;
  out[1] = 0;
  out[2] = 0;
  out[3] = 0;
  if (!insideRoundRect(x, y, CANVAS)) return out;
  const { body, handleOuter, handleInner, seam, latch, seamShade } = compact ? COMPACT : DETAILED;
  const t = Math.min(1, Math.max(0, x * 0.45 + y * 0.55));
  const red = Math.round(TOP[0] + (BOTTOM[0] - TOP[0]) * t);
  const green = Math.round(TOP[1] + (BOTTOM[1] - TOP[1]) * t);
  const blue = Math.round(TOP[2] + (BOTTOM[2] - TOP[2]) * t);
  // 以下每个分支都写入 out（调用方读的是 out，不是返回值）
  if (latch && insideRoundRect(x, y, latch)) {
    out[0] = out[1] = out[2] = 255;
  } else if (insideRoundRect(x, y, body)) {
    if (y >= seam.y0 && y <= seam.y1) {
      out[0] = Math.round(red * seamShade);
      out[1] = Math.round(green * seamShade);
      out[2] = Math.round(blue * seamShade);
    } else {
      out[0] = out[1] = out[2] = 255;
    }
  } else if (insideRoundRect(x, y, handleOuter) && !insideRoundRect(x, y, handleInner)) {
    out[0] = out[1] = out[2] = 255;
  } else {
    out[0] = red;
    out[1] = green;
    out[2] = blue;
  }
  out[3] = 1;
  return out;
}

const masters = new Map();

/** 采样画布：直通 RGBA，alpha 只有 0 / 255；两套几何各缓存一份。 */
function renderMaster(compact) {
  if (masters.has(compact)) return masters.get(compact);
  const data = new Uint8Array(MASTER * MASTER * 4);
  const color = [0, 0, 0, 0];
  for (let row = 0; row < MASTER; row++) {
    const y = (row + 0.5) / MASTER;
    for (let column = 0; column < MASTER; column++) {
      sample((column + 0.5) / MASTER, y, color, compact);
      const offset = (row * MASTER + column) * 4;
      data[offset] = color[0];
      data[offset + 1] = color[1];
      data[offset + 2] = color[2];
      data[offset + 3] = color[3] ? 255 : 0;
    }
  }
  masters.set(compact, data);
  return data;
}

/** 盒式滤波降采样到 size × size 的直通 RGBA（预乘平均后再还原，透明像素不把边缘拉暗）。 */
export function renderIcon(size) {
  if (!SIZES.includes(size)) throw new Error(`不支持的尺寸：${size}`);
  const master = renderMaster(size <= COMPACT_MAX);
  const factor = MASTER / size;
  const area = factor * factor;
  const out = new Uint8Array(size * size * 4);
  for (let oy = 0; oy < size; oy++) {
    for (let ox = 0; ox < size; ox++) {
      let alpha = 0;
      let red = 0;
      let green = 0;
      let blue = 0;
      for (let sy = 0; sy < factor; sy++) {
        let offset = ((oy * factor + sy) * MASTER + ox * factor) * 4;
        for (let sx = 0; sx < factor; sx++, offset += 4) {
          const a = master[offset + 3];
          if (a === 0) continue;
          alpha += a;
          red += master[offset] * a;
          green += master[offset + 1] * a;
          blue += master[offset + 2] * a;
        }
      }
      const target = (oy * size + ox) * 4;
      if (alpha === 0) continue;
      out[target] = Math.round(red / alpha);
      out[target + 1] = Math.round(green / alpha);
      out[target + 2] = Math.round(blue / alpha);
      out[target + 3] = Math.round(alpha / area);
    }
  }
  return out;
}

// ---------------------------------------------------------------- PNG

const CRC_TABLE = new Uint32Array(256);
for (let n = 0; n < 256; n++) {
  let c = n;
  for (let k = 0; k < 8; k++) c = c & 1 ? 0xedb88320 ^ (c >>> 1) : c >>> 1;
  CRC_TABLE[n] = c >>> 0;
}

export function crc32(buffer) {
  let c = 0xffffffff;
  for (let i = 0; i < buffer.length; i++) c = CRC_TABLE[(c ^ buffer[i]) & 0xff] ^ (c >>> 8);
  return (c ^ 0xffffffff) >>> 0;
}

function pngChunk(type, data) {
  const length = Buffer.alloc(4);
  length.writeUInt32BE(data.length, 0);
  const body = Buffer.concat([Buffer.from(type, 'ascii'), data]);
  const crc = Buffer.alloc(4);
  crc.writeUInt32BE(crc32(body), 0);
  return Buffer.concat([length, body, crc]);
}

export const PNG_SIGNATURE = Buffer.from([0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a]);

/** 方形 8 位 RGBA、不隔行、每行滤波字节 0 的 PNG。 */
export function encodePng(size, rgba) {
  const stride = size * 4 + 1;
  const raw = Buffer.alloc(stride * size);
  for (let row = 0; row < size; row++) {
    Buffer.from(rgba.buffer, rgba.byteOffset + row * size * 4, size * 4).copy(raw, row * stride + 1);
  }
  const ihdr = Buffer.alloc(13);
  ihdr.writeUInt32BE(size, 0);
  ihdr.writeUInt32BE(size, 4);
  ihdr[8] = 8; // 位深
  ihdr[9] = 6; // 颜色类型 RGBA
  return Buffer.concat([
    PNG_SIGNATURE,
    pngChunk('IHDR', ihdr),
    pngChunk('IDAT', deflateSync(raw, { level: 9 })),
    pngChunk('IEND', Buffer.alloc(0)),
  ]);
}

// ---------------------------------------------------------------- ICO

/** 32 位 BMP 条目：BITMAPINFOHEADER + 自下而上的 BGRA 像素 + AND 掩码（完全透明的位记 1）。 */
export function encodeBmpEntry(size, rgba) {
  const maskRowBytes = ((size + 31) >> 5) * 4;
  const header = Buffer.alloc(40);
  header.writeUInt32LE(40, 0);
  header.writeInt32LE(size, 4);
  header.writeInt32LE(size * 2, 8);
  header.writeUInt16LE(1, 12);
  header.writeUInt16LE(32, 14);
  header.writeUInt32LE(size * size * 4 + maskRowBytes * size, 20);
  const pixels = Buffer.alloc(size * size * 4);
  const mask = Buffer.alloc(maskRowBytes * size);
  for (let row = 0; row < size; row++) {
    const source = (size - 1 - row) * size * 4;
    for (let column = 0; column < size; column++) {
      const from = source + column * 4;
      const to = (row * size + column) * 4;
      pixels[to] = rgba[from + 2];
      pixels[to + 1] = rgba[from + 1];
      pixels[to + 2] = rgba[from];
      pixels[to + 3] = rgba[from + 3];
      if (rgba[from + 3] === 0) mask[row * maskRowBytes + (column >> 3)] |= 0x80 >>> (column & 7);
    }
  }
  return Buffer.concat([header, pixels, mask]);
}

/** entries：[{ size, data }]，data 为 BMP 条目或（256 时）PNG 文件内容；条目按给定顺序排列。 */
export function encodeIco(entries) {
  const header = Buffer.alloc(6 + entries.length * 16);
  header.writeUInt16LE(1, 2); // 类型：图标
  header.writeUInt16LE(entries.length, 4);
  const parts = [header];
  let offset = header.length;
  entries.forEach((entry, index) => {
    const at = 6 + index * 16;
    header[at] = entry.size === 256 ? 0 : entry.size;
    header[at + 1] = entry.size === 256 ? 0 : entry.size;
    header.writeUInt16LE(1, at + 4);
    header.writeUInt16LE(32, at + 6);
    header.writeUInt32LE(entry.data.length, at + 8);
    header.writeUInt32LE(offset, at + 12);
    parts.push(entry.data);
    offset += entry.data.length;
  });
  return Buffer.concat(parts);
}

/** 生成两份文件内容：`png`（256）与 `ico`（16 / 32 / 48 / 64 / 128 的 BMP 条目 + 256 的 PNG 条目）。 */
export function buildIconFiles() {
  const png = encodePng(256, renderIcon(256));
  const ico = encodeIco([
    ...SIZES.filter((size) => size < 256).map((size) => ({ size, data: encodeBmpEntry(size, renderIcon(size)) })),
    { size: 256, data: png },
  ]);
  return { png, ico };
}

function main() {
  const { png, ico } = buildIconFiles();
  mkdirSync(OUTPUT_DIR, { recursive: true });
  writeFileSync(join(OUTPUT_DIR, 'icon.png'), png);
  writeFileSync(join(OUTPUT_DIR, 'icon.ico'), ico);
  console.log(`[make-icon] ${join(OUTPUT_DIR, 'icon.png')}（${png.length} 字节）`);
  console.log(`[make-icon] ${join(OUTPUT_DIR, 'icon.ico')}（${ico.length} 字节，尺寸 ${SIZES.join(' / ')}）`);
}

if (process.argv[1] && resolve(process.argv[1]) === fileURLToPath(import.meta.url)) main();
