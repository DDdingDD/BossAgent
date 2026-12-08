// 图标生成脚本的契约测试（M6 阶段 C）：node --test desktop/scripts/make-icon.test.mjs
// 覆盖：各尺寸的渲染结果（透明圆角、渐变底、公文包的箱体 / 提手 / 缝 / 锁扣）、PNG 结构可回读、ICO 头与条目布局、
// 两次生成字节一致，以及提交入库的 desktop/build/icon.{png,ico} 结构有效。

import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { join } from 'node:path';
import { test } from 'node:test';
import { inflateSync } from 'node:zlib';

import { OUTPUT_DIR, PNG_SIGNATURE, SIZES, buildIconFiles, encodePng, renderIcon, sample } from './make-icon.mjs';

const pixel = (rgba, size, x, y) => Array.from(rgba.subarray((y * size + x) * 4, (y * size + x) * 4 + 4));

function crc32(buffer) {
  let c = 0xffffffff;
  for (const byte of buffer) {
    c ^= byte;
    for (let k = 0; k < 8; k++) c = c & 1 ? ((c >>> 1) ^ 0xedb88320) >>> 0 : c >>> 1;
  }
  return (c ^ 0xffffffff) >>> 0;
}

/** 独立于编码器的解析：返回 [{ type, data }]，并校验每个块的长度与 CRC。 */
function readPngChunks(buffer) {
  assert.deepEqual(Array.from(buffer.subarray(0, 8)), Array.from(PNG_SIGNATURE), 'PNG 签名');
  const chunks = [];
  for (let offset = 8; offset < buffer.length;) {
    const length = buffer.readUInt32BE(offset);
    const body = buffer.subarray(offset + 4, offset + 8 + length);
    assert.equal(buffer.readUInt32BE(offset + 8 + length), crc32(body), `${body.toString('ascii', 0, 4)} 的 CRC`);
    chunks.push({ type: body.toString('ascii', 0, 4), data: body.subarray(4) });
    offset += 12 + length;
  }
  return chunks;
}

test('sample：画布圆角外透明，底色是左上到右下的渐变', () => {
  assert.deepEqual(sample(0.01, 0.01), [0, 0, 0, 0]);
  const top = sample(0.3, 0.04);
  const middle = sample(0.08, 0.5);
  const bottom = sample(0.9, 0.9);
  assert.ok(top[0] > middle[0] && middle[0] > bottom[0], '红通道沿对角线从 TOP 向 BOTTOM 递减');
  assert.ok(top[0] >= 70 && top[2] >= 235, '靠近左上角接近 TOP 色');
  assert.ok(bottom[0] <= 40 && bottom[2] <= 195, '靠近右下角接近 BOTTOM 色');
  assert.deepEqual([top[3], middle[3], bottom[3]], [1, 1, 1]);
});

test('sample：公文包由箱体、提手、缝与锁扣组成', () => {
  assert.deepEqual(sample(0.3, 0.45), [255, 255, 255, 1], '箱体');
  assert.deepEqual(sample(0.5, 0.25), [255, 255, 255, 1], '提手上沿');
  assert.notEqual(sample(0.5, 0.3)[0], 255, '提手内孔露出底色');
  assert.deepEqual(sample(0.5, 0.42), [255, 255, 255, 1], '内孔与箱体重叠处是箱体');
  const seam = sample(0.3, 0.55);
  assert.ok(seam[3] === 1 && seam[0] < 100 && seam[2] > seam[0], '缝是压暗的底色');
  assert.deepEqual(sample(0.5, 0.58), [255, 255, 255, 1], '锁扣盖住缝');
  assert.notEqual(sample(0.5, 0.9)[0], 255, '箱体下方仍是底色（不是白）');
});

test('sample（紧凑版）：无锁扣，缝贯穿箱体且比细节版更深', () => {
  assert.deepEqual(sample(0.25, 0.47, undefined, true), [255, 255, 255, 1], '箱体上沿');
  assert.deepEqual(sample(0.5, 0.25, undefined, true), [255, 255, 255, 1], '提手上沿');
  assert.notEqual(sample(0.5, 0.37, undefined, true)[0], 255, '提手内孔露出底色');
  const seam = sample(0.5, 0.65, undefined, true);
  assert.ok(seam[0] < 60 && seam[3] === 1, '缝在正中也是深色（没有锁扣）');
  const detailedSeam = sample(0.5, 0.55);
  assert.ok(detailedSeam[0] > seam[0], '细节版的缝更浅');
  assert.deepEqual(sample(0.5, 0.6, undefined, true), [255, 255, 255, 1], '缝上方是箱体');
  assert.deepEqual(sample(0.5, 0.75, undefined, true), [255, 255, 255, 1], '缝下方是箱体');
});

test('renderIcon：每个尺寸都是 size × size 的 RGBA，圆角透明、箱体不透明', () => {
  for (const size of SIZES) {
    const rgba = renderIcon(size);
    assert.equal(rgba.length, size * size * 4, `${size}：长度`);
    assert.deepEqual(pixel(rgba, size, 0, 0), [0, 0, 0, 0], `${size}：左上角圆角外透明`);
    assert.equal(pixel(rgba, size, size - 1, 0)[3], 0, `${size}：右上角圆角外透明`);
    const body = pixel(rgba, size, Math.floor(size * 0.3), Math.floor(size * 0.45));
    assert.deepEqual(body, [255, 255, 255, 255], `${size}：箱体是实白`);
    const background = pixel(rgba, size, Math.floor(size / 2), Math.floor(size * 0.08));
    assert.equal(background[3], 255, `${size}：底色不透明`);
    assert.ok(background[2] > 200 && background[0] < 120, `${size}：底色是蓝`);
    // 圆角边缘有抗锯齿：从透明到不透明之间至少有一档中间 alpha
    const alphas = new Set();
    for (let x = 0; x < Math.floor(size * 0.215); x++) alphas.add(pixel(rgba, size, x, 0)[3]);
    assert.ok(alphas.size >= 2, `${size}：顶边圆角有中间 alpha`);
    // 盖与箱体之间有一道深色的缝（横跨箱体左侧四分之一处，避开锁扣；紧凑版的缝位置更低）
    const seam = pixel(rgba, size, Math.floor(size / 4), Math.floor(size * (size <= 32 ? 0.65 : 0.55)));
    assert.ok(seam[3] === 255 && seam[0] < 120 && seam[2] > seam[0], `${size}：缝是压暗的底色`);
  }
  // 16 px 用紧凑版几何：箱体占第 7–12 行，缝恰好第 10 行一行；提手内孔恰好第 7、8 列
  const small = renderIcon(16);
  const shade = (x, y) => (pixel(small, 16, x, y)[0] < 120 ? 'dark' : 'white');
  assert.deepEqual([7, 8, 9, 10, 11, 12].map((y) => shade(4, y)), ['white', 'white', 'white', 'dark', 'white', 'white'], '16：第 4 列的箱体');
  assert.deepEqual(
    Array.from({ length: 16 }, (_, x) => shade(x, 6)),
    ['dark', 'dark', 'dark', 'dark', 'dark', 'white', 'white', 'dark', 'dark', 'white', 'white', 'dark', 'dark', 'dark', 'dark', 'dark'],
    '16：第 6 行穿过提手环壁与内孔',
  );
  assert.notDeepEqual(pixel(renderIcon(16), 16, 8, 10), pixel(renderIcon(64), 64, 32, 40), '两套几何的缝深浅不同');
  assert.throws(() => renderIcon(24), /不支持的尺寸/);
});

test('encodePng：IHDR 与像素可回读', () => {
  const size = 32;
  const png = encodePng(size, renderIcon(size));
  const chunks = readPngChunks(png);
  assert.deepEqual(chunks.map((chunk) => chunk.type), ['IHDR', 'IDAT', 'IEND']);
  const [width, height, depth, color, compression, filter, interlace] = [
    chunks[0].data.readUInt32BE(0), chunks[0].data.readUInt32BE(4), ...chunks[0].data.subarray(8),
  ];
  assert.deepEqual([width, height, depth, color, compression, filter, interlace], [size, size, 8, 6, 0, 0, 0]);
  const raw = inflateSync(chunks[1].data);
  assert.equal(raw.length, (size * 4 + 1) * size, '解压后的字节数');
  assert.deepEqual(pixel(raw.subarray(1), size, 0, 0), [0, 0, 0, 0], '首行以滤波字节 0 开头，随后是像素');
});

test('encodeIco：头、条目目录与每个条目的内容彼此一致', () => {
  const { ico, png } = buildIconFiles();
  assert.equal(ico.readUInt16LE(0), 0, 'reserved');
  assert.equal(ico.readUInt16LE(2), 1, '类型是图标');
  assert.equal(ico.readUInt16LE(4), SIZES.length, '条目数');
  let offset = 6 + SIZES.length * 16;
  SIZES.forEach((size, index) => {
    const at = 6 + index * 16;
    assert.equal(ico[at], size === 256 ? 0 : size, `${size}：宽`);
    assert.equal(ico[at + 1], size === 256 ? 0 : size, `${size}：高`);
    assert.equal(ico.readUInt16LE(at + 4), 1, `${size}：planes`);
    assert.equal(ico.readUInt16LE(at + 6), 32, `${size}：位深`);
    const length = ico.readUInt32LE(at + 8);
    assert.equal(ico.readUInt32LE(at + 12), offset, `${size}：偏移紧接上一条`);
    const data = ico.subarray(offset, offset + length);
    assert.equal(data.length, length, `${size}：不越界`);
    if (size === 256) {
      assert.deepEqual(data, png, '256 条目就是 icon.png 的内容');
    } else {
      const maskRowBytes = ((size + 31) >> 5) * 4;
      assert.equal(data.readUInt32LE(0), 40, `${size}：BITMAPINFOHEADER`);
      assert.equal(data.readInt32LE(4), size, `${size}：biWidth`);
      assert.equal(data.readInt32LE(8), size * 2, `${size}：biHeight 是两倍（像素 + 掩码）`);
      assert.equal(data.readUInt16LE(14), 32, `${size}：biBitCount`);
      assert.equal(data.readUInt32LE(20), size * size * 4 + maskRowBytes * size, `${size}：biSizeImage`);
      assert.equal(length, 40 + data.readUInt32LE(20), `${size}：条目长度`);
    }
    offset += length;
  });
  assert.equal(offset, ico.length, '目录覆盖整个文件');
});

test('buildIconFiles：两次生成的字节完全一致', () => {
  const first = buildIconFiles();
  const second = buildIconFiles();
  assert.deepEqual(first.png, second.png);
  assert.deepEqual(first.ico, second.ico);
  assert.deepEqual(renderIcon(16), renderIcon(16));
});

test('提交入库的 desktop/build/icon.{png,ico} 结构有效', () => {
  const png = readFileSync(join(OUTPUT_DIR, 'icon.png'));
  const chunks = readPngChunks(png);
  assert.equal(chunks[0].data.readUInt32BE(0), 256);
  assert.equal(chunks[0].data.readUInt32BE(4), 256);
  const ico = readFileSync(join(OUTPUT_DIR, 'icon.ico'));
  assert.equal(ico.readUInt16LE(2), 1);
  assert.equal(ico.readUInt16LE(4), SIZES.length);
  // 入库文件与当场生成的文件尺寸布局一致（不比字节：zlib 版本不同时压缩结果可能不同）
  const fresh = buildIconFiles().ico;
  SIZES.forEach((size, index) => {
    for (const field of [8, 12]) {
      assert.equal(ico.readUInt32LE(6 + index * 16 + field), fresh.readUInt32LE(6 + index * 16 + field), `${size}：目录字段 ${field}`);
    }
  });
});
