/**
 * Zero-dependency ISO/IEC 18004 QR Code SVG encoder (Byte mode, Error Correction Level M,
 * Versions 1–14, up to 362 UTF-8 bytes).
 *
 * Used by `PairDeviceModal.vue` to render `marquee-pair://v1?...` pairing codes locally
 * without leaking secrets to external QR image APIs or adding runtime dependencies.
 */

export interface QrSvgData {
  /** ViewBox width/height in module units including the 4-module quiet zone on each side. */
  size: number;
  /** Compact SVG `<path d="...">` string covering all dark modules. */
  path: string;
  /** Selected ISO/IEC 18004 QR version (1..=10). */
  version: number;
}

interface VersionSpec {
  version: number;
  modules: number;
  ecPerBlock: number;
  g1Blocks: number;
  g1Data: number;
  g2Blocks: number;
  g2Data: number;
  alignCenters: readonly number[];
}

const VERSION_SPECS: readonly VersionSpec[] = [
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
];

const QUIET_ZONE = 4;

// GF(256) exp/log tables with primitive polynomial 0x11d.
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
  for (let i = 255; i < 512; i++) {
    GF_EXP[i] = GF_EXP[i - 255];
  }
})();

function gfMul(a: number, b: number): number {
  if (a === 0 || b === 0) return 0;
  return GF_EXP[GF_LOG[a] + GF_LOG[b]];
}

function rsGeneratorPoly(degree: number): Uint8Array {
  let poly = new Uint8Array([1]);
  for (let i = 0; i < degree; i++) {
    const next = new Uint8Array(poly.length + 1);
    const root = GF_EXP[i];
    for (let j = 0; j < poly.length; j++) {
      next[j] ^= poly[j];
      next[j + 1] ^= gfMul(poly[j], root);
    }
    poly = next;
  }
  return poly;
}

function rsRemainder(data: Uint8Array, ecCount: number): Uint8Array {
  const gen = rsGeneratorPoly(ecCount);
  const rem = new Uint8Array(ecCount);
  for (let i = 0; i < data.length; i++) {
    const factor = data[i] ^ rem[0];
    rem.copyWithin(0, 1);
    rem[ecCount - 1] = 0;
    if (factor !== 0) {
      for (let j = 0; j < ecCount; j++) {
        rem[j] ^= gfMul(gen[j + 1], factor);
      }
    }
  }
  return rem;
}

function selectSpec(byteLen: number): VersionSpec {
  for (const spec of VERSION_SPECS) {
    const totalData = spec.g1Blocks * spec.g1Data + spec.g2Blocks * spec.g2Data;
    const countBits = spec.version <= 9 ? 8 : 16;
    const requiredBits = 4 + countBits + byteLen * 8;
    if (requiredBits <= totalData * 8) {
      return spec;
    }
  }
  throw new Error(`QR payload exceeds maximum capacity of 362 bytes (got ${byteLen})`);
}

function encodeDataCodewords(bytes: Uint8Array, spec: VersionSpec): Uint8Array {
  const totalData = spec.g1Blocks * spec.g1Data + spec.g2Blocks * spec.g2Data;
  const bits: number[] = [];
  const pushBits = (val: number, len: number) => {
    for (let i = len - 1; i >= 0; i--) {
      bits.push((val >>> i) & 1);
    }
  };

  // Mode 0100 = Byte mode
  pushBits(0b0100, 4);
  pushBits(bytes.length, spec.version <= 9 ? 8 : 16);
  for (let i = 0; i < bytes.length; i++) {
    pushBits(bytes[i], 8);
  }
  // Terminator (up to 4 zero bits)
  const capBits = totalData * 8;
  const terminator = Math.min(4, capBits - bits.length);
  pushBits(0, terminator);
  // Byte alignment
  while (bits.length % 8 !== 0) bits.push(0);

  const out = new Uint8Array(totalData);
  const byteCount = bits.length / 8;
  for (let i = 0; i < byteCount; i++) {
    let b = 0;
    for (let j = 0; j < 8; j++) {
      b = (b << 1) | bits[i * 8 + j];
    }
    out[i] = b;
  }
  let padIdx = 0;
  for (let i = byteCount; i < totalData; i++) {
    out[i] = padIdx % 2 === 0 ? 0xec : 0x11;
    padIdx++;
  }
  return out;
}

function interleaveCodewords(data: Uint8Array, spec: VersionSpec): Uint8Array {
  const dataBlocks: Uint8Array[] = [];
  const ecBlocks: Uint8Array[] = [];
  let offset = 0;
  for (let i = 0; i < spec.g1Blocks; i++) {
    const block = data.slice(offset, offset + spec.g1Data);
    offset += spec.g1Data;
    dataBlocks.push(block);
    ecBlocks.push(rsRemainder(block, spec.ecPerBlock));
  }
  for (let i = 0; i < spec.g2Blocks; i++) {
    const block = data.slice(offset, offset + spec.g2Data);
    offset += spec.g2Data;
    dataBlocks.push(block);
    ecBlocks.push(rsRemainder(block, spec.ecPerBlock));
  }

  const maxDataLen = Math.max(spec.g1Data, spec.g2Data);
  const totalLen = data.length + (spec.g1Blocks + spec.g2Blocks) * spec.ecPerBlock;
  const out = new Uint8Array(totalLen);
  let pos = 0;
  for (let col = 0; col < maxDataLen; col++) {
    for (const blk of dataBlocks) {
      if (col < blk.length) out[pos++] = blk[col];
    }
  }
  for (let col = 0; col < spec.ecPerBlock; col++) {
    for (const blk of ecBlocks) {
      out[pos++] = blk[col];
    }
  }
  return out;
}

function placeFinder(grid: Int8Array, isFunc: Uint8Array, n: number, top: number, left: number) {
  for (let dy = -1; dy <= 7; dy++) {
    for (let dx = -1; dx <= 7; dx++) {
      const r = top + dy;
      const c = left + dx;
      if (r < 0 || r >= n || c < 0 || c >= n) continue;
      const inBox = dy >= 0 && dy <= 6 && dx >= 0 && dx <= 6;
      const isBorder = dy === 0 || dy === 6 || dx === 0 || dx === 6;
      const isCenter = dy >= 2 && dy <= 4 && dx >= 2 && dx <= 4;
      const dark = inBox && (isBorder || isCenter);
      grid[r * n + c] = dark ? 1 : 0;
      isFunc[r * n + c] = 1;
    }
  }
}

function placeAlignment(grid: Int8Array, isFunc: Uint8Array, n: number, centerR: number, centerC: number) {
  for (let dy = -2; dy <= 2; dy++) {
    for (let dx = -2; dx <= 2; dx++) {
      const r = centerR + dy;
      const c = centerC + dx;
      const dist = Math.max(Math.abs(dy), Math.abs(dx));
      grid[r * n + c] = dist === 2 || dist === 0 ? 1 : 0;
      isFunc[r * n + c] = 1;
    }
  }
}

function buildBaseMatrix(spec: VersionSpec): { grid: Int8Array; isFunc: Uint8Array } {
  const n = spec.modules;
  const grid = new Int8Array(n * n);
  const isFunc = new Uint8Array(n * n);

  placeFinder(grid, isFunc, n, 0, 0);
  placeFinder(grid, isFunc, n, 0, n - 7);
  placeFinder(grid, isFunc, n, n - 7, 0);

  // Timing patterns
  for (let i = 8; i < n - 8; i++) {
    const val = i % 2 === 0 ? 1 : 0;
    grid[6 * n + i] = val;
    isFunc[6 * n + i] = 1;
    grid[i * n + 6] = val;
    isFunc[i * n + 6] = 1;
  }

  // Alignment patterns (skipping corners overlapping finders)
  const centers = spec.alignCenters;
  for (let i = 0; i < centers.length; i++) {
    for (let j = 0; j < centers.length; j++) {
      const r = centers[i];
      const c = centers[j];
      if (isFunc[r * n + c]) continue;
      placeAlignment(grid, isFunc, n, r, c);
    }
  }

  // Reserve format info strips
  for (let i = 0; i <= 8; i++) {
    if (i < n) {
      isFunc[8 * n + i] = 1;
      isFunc[i * n + 8] = 1;
    }
  }
  for (let i = 0; i < 8; i++) {
    isFunc[8 * n + (n - 1 - i)] = 1;
    isFunc[(n - 1 - i) * n + 8] = 1;
  }
  // Dark module
  grid[(n - 8) * n + 8] = 1;
  isFunc[(n - 8) * n + 8] = 1;

  // Version info blocks (Versions >= 7)
  if (spec.version >= 7) {
    let rem = spec.version << 12;
    for (let i = 17; i >= 12; i--) {
      if ((rem >>> i) & 1) rem ^= 0x1f25 << (i - 12);
    }
    const verBits = (spec.version << 12) | rem;
    for (let i = 0; i < 18; i++) {
      const bit = (verBits >>> i) & 1;
      const a = n - 11 + (i % 3);
      const b = Math.floor(i / 3);
      grid[b * n + a] = bit;
      isFunc[b * n + a] = 1;
      grid[a * n + b] = bit;
      isFunc[a * n + b] = 1;
    }
  }

  return { grid, isFunc };
}

function placeDataBits(grid: Int8Array, isFunc: Uint8Array, n: number, codewords: Uint8Array) {
  let bitIdx = 0;
  const totalBits = codewords.length * 8;
  let upward = true;
  for (let right = n - 1; right >= 1; right -= 2) {
    if (right === 6) right = 5;
    for (let step = 0; step < n; step++) {
      const r = upward ? n - 1 - step : step;
      for (let j = 0; j < 2; j++) {
        const c = right - j;
        if (isFunc[r * n + c]) continue;
        let bit = 0;
        if (bitIdx < totalBits) {
          bit = (codewords[bitIdx >>> 3] >>> (7 - (bitIdx & 7))) & 1;
          bitIdx++;
        }
        grid[r * n + c] = bit;
      }
    }
    upward = !upward;
  }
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

function formatBitsForMask(mask: number): number {
  // EC Level M = 0b00
  const data = (0b00 << 3) | mask;
  let rem = data << 10;
  for (let i = 14; i >= 10; i--) {
    if ((rem >>> i) & 1) rem ^= 0x537 << (i - 10);
  }
  return ((data << 10) | rem) ^ 0x5412;
}

function writeFormatInfo(grid: Int8Array, n: number, mask: number) {
  const bits = formatBitsForMask(mask);
  // Copy 1 (top-left): bits 14..9 at (8,0..5), 8 at (8,7), 7 at (8,8), 6 at (7,8), 5..0 at (5..0,8)
  for (let i = 0; i <= 5; i++) grid[8 * n + i] = (bits >>> (14 - i)) & 1;
  grid[8 * n + 7] = (bits >>> 8) & 1;
  grid[8 * n + 8] = (bits >>> 7) & 1;
  grid[7 * n + 8] = (bits >>> 6) & 1;
  for (let i = 0; i <= 5; i++) grid[i * n + 8] = (bits >>> i) & 1;

  // Copy 2 (bottom-left 7 bits: 14..8; dark module at (n-8,8); top-right 8 bits: 7..0)
  for (let i = 0; i < 7; i++) grid[(n - 1 - i) * n + 8] = (bits >>> (14 - i)) & 1;
  grid[(n - 8) * n + 8] = 1;
  for (let i = 0; i < 8; i++) grid[8 * n + (n - 8 + i)] = (bits >>> (7 - i)) & 1;
}

function penaltyScore(grid: Int8Array, n: number): number {
  let score = 0;
  // Rule 1: runs of 5+ identical modules
  for (let r = 0; r < n; r++) {
    let run = 1;
    for (let c = 1; c < n; c++) {
      if (grid[r * n + c] === grid[r * n + c - 1]) {
        run++;
      } else {
        if (run >= 5) score += 3 + (run - 5);
        run = 1;
      }
    }
    if (run >= 5) score += 3 + (run - 5);
  }
  for (let c = 0; c < n; c++) {
    let run = 1;
    for (let r = 1; r < n; r++) {
      if (grid[r * n + c] === grid[(r - 1) * n + c]) {
        run++;
      } else {
        if (run >= 5) score += 3 + (run - 5);
        run = 1;
      }
    }
    if (run >= 5) score += 3 + (run - 5);
  }
  // Rule 2: 2x2 blocks
  for (let r = 0; r < n - 1; r++) {
    for (let c = 0; c < n - 1; c++) {
      const v = grid[r * n + c];
      if (
        v === grid[r * n + c + 1] &&
        v === grid[(r + 1) * n + c] &&
        v === grid[(r + 1) * n + c + 1]
      ) {
        score += 3;
      }
    }
  }
  // Rule 3: finder-like 1:1:3:1:1 patterns (with 4 light modules on either side)
  const matchesFinder = (get: (idx: number) => number, start: number): boolean => {
    const a =
      get(start) === 1 &&
      get(start + 1) === 0 &&
      get(start + 2) === 1 &&
      get(start + 3) === 1 &&
      get(start + 4) === 1 &&
      get(start + 5) === 0 &&
      get(start + 6) === 1 &&
      get(start + 7) === 0 &&
      get(start + 8) === 0 &&
      get(start + 9) === 0 &&
      get(start + 10) === 0;
    const b =
      get(start) === 0 &&
      get(start + 1) === 0 &&
      get(start + 2) === 0 &&
      get(start + 3) === 0 &&
      get(start + 4) === 1 &&
      get(start + 5) === 0 &&
      get(start + 6) === 1 &&
      get(start + 7) === 1 &&
      get(start + 8) === 1 &&
      get(start + 9) === 0 &&
      get(start + 10) === 1;
    return a || b;
  };
  for (let r = 0; r < n; r++) {
    for (let c = 0; c <= n - 11; c++) {
      if (matchesFinder((idx) => grid[r * n + idx], c)) score += 40;
    }
  }
  for (let c = 0; c < n; c++) {
    for (let r = 0; r <= n - 11; r++) {
      if (matchesFinder((idx) => grid[idx * n + c], r)) score += 40;
    }
  }
  // Rule 4: dark ratio balance
  let dark = 0;
  for (let i = 0; i < grid.length; i++) dark += grid[i];
  const pct = (dark * 100) / grid.length;
  score += Math.floor(Math.abs(pct - 50) / 5) * 10;
  return score;
}

/**
 * Encodes a UTF-8 string into a compact SVG QR code path (with 4-module quiet zone).
 */
export function encodeQrSvg(text: string): QrSvgData {
  const bytes = new TextEncoder().encode(text);
  const spec = selectSpec(bytes.length);
  const data = encodeDataCodewords(bytes, spec);
  const codewords = interleaveCodewords(data, spec);
  const { grid: baseGrid, isFunc } = buildBaseMatrix(spec);
  const n = spec.modules;
  placeDataBits(baseGrid, isFunc, n, codewords);

  let bestMask = 0;
  let bestScore = Number.POSITIVE_INFINITY;
  let bestGrid = baseGrid;
  for (let mask = 0; mask < 8; mask++) {
    const candidate = new Int8Array(baseGrid);
    for (let r = 0; r < n; r++) {
      for (let c = 0; c < n; c++) {
        if (!isFunc[r * n + c] && maskBit(mask, r, c)) {
          candidate[r * n + c] ^= 1;
        }
      }
    }
    writeFormatInfo(candidate, n, mask);
    const s = penaltyScore(candidate, n);
    if (s < bestScore) {
      bestScore = s;
      bestMask = mask;
      bestGrid = candidate;
    }
  }
  void bestMask;

  const segments: string[] = [];
  for (let r = 0; r < n; r++) {
    let c = 0;
    while (c < n) {
      if (bestGrid[r * n + c] === 1) {
        const start = c;
        while (c < n && bestGrid[r * n + c] === 1) c++;
        const len = c - start;
        segments.push(`M${start + QUIET_ZONE},${r + QUIET_ZONE}h${len}v1h-${len}z`);
      } else {
        c++;
      }
    }
  }

  return {
    size: n + QUIET_ZONE * 2,
    path: segments.join(''),
    version: spec.version,
  };
}
