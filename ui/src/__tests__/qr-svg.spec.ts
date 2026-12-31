import { describe, expect, it } from 'vitest';
import { encodeQrSvg, type QrSvgData } from '@/lib/qrSvg';

const VERSION_SPECS = [
  { version: 1, modules: 21, ecPerBlock: 10, g1Blocks: 1, g1Data: 16, g2Blocks: 0, g2Data: 0, alignCenters: [] },
  { version: 2, modules: 25, ecPerBlock: 16, g1Blocks: 1, g1Data: 28, g2Blocks: 0, g2Data: 0, alignCenters: [6, 18] },
  { version: 3, modules: 29, ecPerBlock: 26, g1Blocks: 1, g1Data: 44, g2Blocks: 0, g2Data: 0, alignCenters: [6, 22] },
  { version: 4, modules: 33, ecPerBlock: 18, g1Blocks: 2, g1Data: 32, g2Blocks: 0, g2Data: 0, alignCenters: [6, 26] },
  { version: 5, modules: 37, ecPerBlock: 24, g1Blocks: 2, g1Data: 43, g2Blocks: 0, g2Data: 0, alignCenters: [6, 30] },
  { version: 6, modules: 41, ecPerBlock: 16, g1Blocks: 4, g1Data: 27, g2Blocks: 0, g2Data: 0, alignCenters: [6, 34] },
  { version: 7, modules: 45, ecPerBlock: 18, g1Blocks: 4, g1Data: 31, g2Blocks: 0, g2Data: 0, alignCenters: [6, 22, 38] },
  { version: 8, modules: 49, ecPerBlock: 22, g1Blocks: 2, g1Data: 38, g2Blocks: 2, g2Data: 39, alignCenters: [6, 24, 42] },
  { version: 9, modules: 53, ecPerBlock: 22, g1Blocks: 3, g1Data: 36, g2Blocks: 2, g2Data: 37, alignCenters: [6, 26, 46] },
  { version: 10, modules: 57, ecPerBlock: 26, g1Blocks: 4, g1Data: 43, g2Blocks: 1, g2Data: 44, alignCenters: [6, 28, 50] },
  { version: 11, modules: 61, ecPerBlock: 30, g1Blocks: 1, g1Data: 50, g2Blocks: 4, g2Data: 51, alignCenters: [6, 30, 54] },
  { version: 12, modules: 65, ecPerBlock: 22, g1Blocks: 6, g1Data: 36, g2Blocks: 2, g2Data: 37, alignCenters: [6, 32, 58] },
  { version: 13, modules: 69, ecPerBlock: 22, g1Blocks: 8, g1Data: 37, g2Blocks: 1, g2Data: 38, alignCenters: [6, 34, 62] },
  { version: 14, modules: 73, ecPerBlock: 24, g1Blocks: 4, g1Data: 40, g2Blocks: 5, g2Data: 41, alignCenters: [6, 26, 46, 66] },
] as const;

const GF_EXP = new Uint8Array(512);
const GF_LOG = new Uint8Array(256);
(() => {
  let x = 1;
  for (let i = 0; i < 255; i++) {
    GF_EXP[i] = x;
    GF_LOG[x] = i;
    x <<= 1;
    if (x & 0x100) x ^= 0x11d;
  }
  for (let i = 255; i < 512; i++) GF_EXP[i] = GF_EXP[i - 255];
})();

function gfMul(a: number, b: number): number {
  if (a === 0 || b === 0) return 0;
  return GF_EXP[GF_LOG[a] + GF_LOG[b]];
}

function bchSyndrome(bits: number, poly: number, topBit: number, deg: number): number {
  let rem = bits;
  for (let i = topBit; i >= deg; i--) {
    if ((rem >>> i) & 1) rem ^= poly << (i - deg);
  }
  return rem;
}

function maskBit(mask: number, r: number, c: number): boolean {
  switch (mask) {
    case 0: return (r + c) % 2 === 0;
    case 1: return r % 2 === 0;
    case 2: return c % 3 === 0;
    case 3: return (r + c) % 3 === 0;
    case 4: return (Math.floor(r / 2) + Math.floor(c / 3)) % 2 === 0;
    case 5: return ((r * c) % 2) + ((r * c) % 3) === 0;
    case 6: return (((r * c) % 2) + ((r * c) % 3)) % 2 === 0;
    case 7: return (((r + c) % 2) + ((r * c) % 3)) % 2 === 0;
    default: return false;
  }
}

/** Independent ISO/IEC 18004 verifier/decoder reconstructing the module grid from SVG `<path>`. */
function decodeAndVerifyQrSvg(qr: QrSvgData): string {
  const n = qr.size - 8;
  const spec = VERSION_SPECS.find((s) => s.modules === n);
  expect(spec).toBeDefined();
  expect(qr.version).toBe(spec!.version);

  const grid = new Uint8Array(n * n);
  const re = /M(\d+),(\d+)h(\d+)v1h-\d+z/g;
  let match: RegExpExecArray | null;
  while ((match = re.exec(qr.path)) !== null) {
    const cStart = Number(match[1]) - 4;
    const r = Number(match[2]) - 4;
    const len = Number(match[3]);
    expect(r).toBeGreaterThanOrEqual(0);
    expect(r).toBeLessThan(n);
    for (let dc = 0; dc < len; dc++) {
      const c = cStart + dc;
      expect(c).toBeGreaterThanOrEqual(0);
      expect(c).toBeLessThan(n);
      grid[r * n + c] = 1;
    }
  }

  // Dark module at (n-8, 8)
  expect(grid[(n - 8) * n + 8]).toBe(1);

  // Copy 1 format info (MSB bit 14 -> LSB bit 0)
  let copy1 = 0;
  for (let i = 0; i <= 5; i++) copy1 = (copy1 << 1) | grid[8 * n + i];
  copy1 = (copy1 << 1) | grid[8 * n + 7];
  copy1 = (copy1 << 1) | grid[8 * n + 8];
  copy1 = (copy1 << 1) | grid[7 * n + 8];
  for (let i = 5; i >= 0; i--) copy1 = (copy1 << 1) | grid[i * n + 8];

  // Copy 2 format info (bottom-left 7 bits: 14..8, top-right 8 bits: 7..0)
  let copy2 = 0;
  for (let i = 0; i < 7; i++) copy2 = (copy2 << 1) | grid[(n - 1 - i) * n + 8];
  for (let i = 0; i < 8; i++) copy2 = (copy2 << 1) | grid[8 * n + (n - 8 + i)];

  expect(copy1).toBe(copy2);
  const unmaskedFmt = copy1 ^ 0x5412;
  expect(bchSyndrome(unmaskedFmt, 0x537, 14, 10)).toBe(0);
  const dataFmt = unmaskedFmt >>> 10;
  const ecLevel = dataFmt >>> 3;
  const mask = dataFmt & 0b111;
  expect(ecLevel).toBe(0b00); // EC Level M

  // Build function module mask independently
  const isFunc = new Uint8Array(n * n);
  const markFinder = (top: number, left: number) => {
    for (let dy = -1; dy <= 7; dy++) {
      for (let dx = -1; dx <= 7; dx++) {
        const r = top + dy;
        const c = left + dx;
        if (r >= 0 && r < n && c >= 0 && c < n) isFunc[r * n + c] = 1;
      }
    }
  };
  markFinder(0, 0);
  markFinder(0, n - 7);
  markFinder(n - 7, 0);
  for (let i = 8; i < n - 8; i++) {
    isFunc[6 * n + i] = 1;
    isFunc[i * n + 6] = 1;
  }
  for (const r of spec!.alignCenters) {
    for (const c of spec!.alignCenters) {
      if (isFunc[r * n + c]) continue;
      for (let dy = -2; dy <= 2; dy++) {
        for (let dx = -2; dx <= 2; dx++) isFunc[(r + dy) * n + (c + dx)] = 1;
      }
    }
  }
  for (let i = 0; i <= 8; i++) {
    isFunc[8 * n + i] = 1;
    isFunc[i * n + 8] = 1;
  }
  for (let i = 0; i < 8; i++) {
    isFunc[8 * n + (n - 1 - i)] = 1;
    isFunc[(n - 1 - i) * n + 8] = 1;
  }
  isFunc[(n - 8) * n + 8] = 1;

  if (spec!.version >= 7) {
    let ver1 = 0;
    let ver2 = 0;
    for (let i = 17; i >= 0; i--) {
      const a = n - 11 + (i % 3);
      const b = Math.floor(i / 3);
      ver1 = (ver1 << 1) | grid[b * n + a];
      ver2 = (ver2 << 1) | grid[a * n + b];
      isFunc[b * n + a] = 1;
      isFunc[a * n + b] = 1;
    }
    expect(ver1).toBe(ver2);
    expect(bchSyndrome(ver1, 0x1f25, 17, 12)).toBe(0);
    expect(ver1 >>> 12).toBe(spec!.version);
  }

  // Extract raw zigzag codeword bits
  const bits: number[] = [];
  let upward = true;
  for (let right = n - 1; right >= 1; right -= 2) {
    if (right === 6) right = 5;
    for (let step = 0; step < n; step++) {
      const r = upward ? n - 1 - step : step;
      for (let j = 0; j < 2; j++) {
        const c = right - j;
        if (isFunc[r * n + c]) continue;
        let bit = grid[r * n + c];
        if (maskBit(mask, r, c)) bit ^= 1;
        bits.push(bit);
      }
    }
    upward = !upward;
  }

  const totalData = spec!.g1Blocks * spec!.g1Data + spec!.g2Blocks * spec!.g2Data;
  const totalEc = (spec!.g1Blocks + spec!.g2Blocks) * spec!.ecPerBlock;
  const totalCw = totalData + totalEc;
  const raw = new Uint8Array(totalCw);
  for (let i = 0; i < totalCw; i++) {
    let b = 0;
    for (let j = 0; j < 8; j++) b = (b << 1) | bits[i * 8 + j];
    raw[i] = b;
  }

  // De-interleave blocks & check Reed-Solomon syndrome === 0 for every block
  const blockLengths: number[] = [];
  for (let i = 0; i < spec!.g1Blocks; i++) blockLengths.push(spec!.g1Data);
  for (let i = 0; i < spec!.g2Blocks; i++) blockLengths.push(spec!.g2Data);
  const dataBlocks = blockLengths.map((len) => new Uint8Array(len));
  const ecBlocks = blockLengths.map(() => new Uint8Array(spec!.ecPerBlock));

  let pos = 0;
  const maxLen = Math.max(...blockLengths);
  for (let col = 0; col < maxLen; col++) {
    for (let b = 0; b < blockLengths.length; b++) {
      if (col < blockLengths[b]) dataBlocks[b][col] = raw[pos++];
    }
  }
  for (let col = 0; col < spec!.ecPerBlock; col++) {
    for (let b = 0; b < blockLengths.length; b++) {
      ecBlocks[b][col] = raw[pos++];
    }
  }

  for (let b = 0; b < blockLengths.length; b++) {
    const cw = new Uint8Array(blockLengths[b] + spec!.ecPerBlock);
    cw.set(dataBlocks[b], 0);
    cw.set(ecBlocks[b], blockLengths[b]);
    for (let i = 0; i < spec!.ecPerBlock; i++) {
      const root = GF_EXP[i];
      let sum = 0;
      for (let j = 0; j < cw.length; j++) sum = gfMul(sum, root) ^ cw[j];
      expect(sum).toBe(0);
    }
  }

  // Flatten data stream and decode Byte mode
  const flat = new Uint8Array(totalData);
  let off = 0;
  for (const blk of dataBlocks) {
    flat.set(blk, off);
    off += blk.length;
  }
  const readBits = (startBit: number, count: number): number => {
    let v = 0;
    for (let i = 0; i < count; i++) {
      const idx = startBit + i;
      v = (v << 1) | ((flat[idx >>> 3] >>> (7 - (idx & 7))) & 1);
    }
    return v;
  };
  expect(readBits(0, 4)).toBe(0b0100);
  const countBits = spec!.version <= 9 ? 8 : 16;
  const byteLen = readBits(4, countBits);
  const out = new Uint8Array(byteLen);
  for (let i = 0; i < byteLen; i++) out[i] = readBits(4 + countBits + i * 8, 8);
  return new TextDecoder().decode(out);
}

describe('encodeQrSvg (ISO/IEC 18004)', () => {
  it('round-trips V1, V2, V7, V10, V14, pairing URL, and UTF-8 payloads through an independent decoder', () => {
    const cases: Array<{ text: string; expectedVersion?: number }> = [
      { text: 'HI', expectedVersion: 1 },
      { text: 'A'.repeat(20), expectedVersion: 2 },
      { text: 'https://marquee.example.com/v7/' + 'a'.repeat(80), expectedVersion: 7 },
      {
        text: 'marquee-pair://v1?url=https%3A%2F%2Fmarquee.example.com&code=AB12-CD34&instance_id=0195f3c8-7a2e-7b31-9d4f-8e2c1a0b3c4d',
      },
      { text: 'B'.repeat(190), expectedVersion: 10 }, // 16-bit byte count header
      { text: 'marquee-pair://v1?url=' + 'x'.repeat(270) + '&code=AB12-CD34&instance_id=0195f3c8-7a2e-7b31-9d4f-8e2c1a0b3c4d', expectedVersion: 14 },
      { text: 'Marquée 🎬 café' },
    ];

    for (const c of cases) {
      const qr = encodeQrSvg(c.text);
      if (c.expectedVersion) expect(qr.version).toBe(c.expectedVersion);
      expect(decodeAndVerifyQrSvg(qr)).toBe(c.text);
    }
  });

  it('rejects payloads exceeding Version 14 EC-M byte capacity', () => {
    expect(() => encodeQrSvg('x'.repeat(363))).toThrow(/362 bytes/);
  });
});
