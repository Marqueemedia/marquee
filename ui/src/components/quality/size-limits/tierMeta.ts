export interface TierSample {
  label: string;
  mbMin: number;
}

export interface TierMeta {
  id: string;
  group: '4K (2160p)' | 'Full HD (1080p)' | 'HD (720p)' | 'Legacy / SD';
  scaleMaxMbMin: number;
  samples: TierSample[];
}

export type RuntimeId = 'movie' | 'drama' | 'sitcom';

export interface RuntimeOption {
  id: RuntimeId;
  label: string;
  mins: number;
}

export const TIER_META: TierMeta[] = [
  {
    id: 'Remux-2160p',
    group: '4K (2160p)',
    scaleMaxMbMin: 600,
    samples: [
      { label: 'Suspicious / Re-encoded "Remux"', mbMin: 110 },
      { label: 'Typical 4K Remux (FraMeSToR)', mbMin: 390 },
      { label: 'Massive 3-hour IMAX Remux', mbMin: 560 },
    ],
  },
  {
    id: 'Bluray-2160p',
    group: '4K (2160p)',
    scaleMaxMbMin: 400,
    samples: [
      { label: 'Over-compressed 4K mini-encode', mbMin: 35 },
      { label: 'Clean 4K Blu-ray (DON / CtrlHD)', mbMin: 165 },
      { label: 'High-bitrate 4K Blu-ray encode', mbMin: 290 },
    ],
  },
  {
    id: 'WEBDL-2160p',
    group: '4K (2160p)',
    scaleMaxMbMin: 300,
    samples: [
      { label: 'Low-bitrate 4K stream rip', mbMin: 22 },
      { label: 'Apple TV+ / Movies Anywhere 4K', mbMin: 120 },
      { label: 'Sony Bravia Core 4K WEB-DL', mbMin: 240 },
    ],
  },
  {
    id: 'WEBRip-2160p',
    group: '4K (2160p)',
    scaleMaxMbMin: 300,
    samples: [
      { label: 'Tiny low-bitrate 4K WEBRip', mbMin: 20 },
      { label: 'Standard 4K WEBRip', mbMin: 110 },
      { label: 'Oversized 4K WEBRip', mbMin: 230 },
    ],
  },
  {
    id: 'Remux-1080p',
    group: 'Full HD (1080p)',
    scaleMaxMbMin: 350,
    samples: [
      { label: 'Too small for real 1080p Remux', mbMin: 60 },
      { label: 'Standard 1080p Remux', mbMin: 195 },
      { label: 'Dual-audio heavy 1080p Remux', mbMin: 290 },
    ],
  },
  {
    id: 'Bluray-1080p',
    group: 'Full HD (1080p)',
    scaleMaxMbMin: 300,
    samples: [
      { label: 'Micro-encode (YTS / PSA)', mbMin: 16 },
      { label: 'x265 10-bit encode (QxR)', mbMin: 42 },
      { label: 'Transparent x264 Blu-ray (SPARKS)', mbMin: 98 },
      { label: 'Huge uncompressed Blu-ray', mbMin: 270 },
    ],
  },
  {
    id: 'WEBDL-1080p',
    group: 'Full HD (1080p)',
    scaleMaxMbMin: 200,
    samples: [
      { label: 'Fake / broken sample file', mbMin: 5 },
      { label: 'Standard Netflix / Hulu 1080p', mbMin: 38 },
      { label: 'High-bitrate Amazon / ATVP 1080p', mbMin: 78 },
      { label: 'Bloated multi-track 1080p WEB', mbMin: 155 },
    ],
  },
  {
    id: 'WEBRip-1080p',
    group: 'Full HD (1080p)',
    scaleMaxMbMin: 200,
    samples: [
      { label: 'Tiny low-quality WEBRip', mbMin: 9 },
      { label: 'Standard 1080p WEBRip', mbMin: 45 },
      { label: 'Oversized re-encoded WEBRip', mbMin: 145 },
    ],
  },
  {
    id: 'Bluray-720p',
    group: 'HD (720p)',
    scaleMaxMbMin: 180,
    samples: [
      { label: 'Micro 720p rip', mbMin: 8 },
      { label: 'Clean 720p Blu-ray', mbMin: 42 },
      { label: 'Oversized 720p file', mbMin: 150 },
    ],
  },
  {
    id: 'WEBDL-720p',
    group: 'HD (720p)',
    scaleMaxMbMin: 180,
    samples: [
      { label: 'Suspiciously tiny 720p', mbMin: 4 },
      { label: 'Standard 720p WEB-DL', mbMin: 26 },
      { label: 'Oversized 720p WEB-DL', mbMin: 145 },
    ],
  },
  {
    id: 'WEBRip-720p',
    group: 'HD (720p)',
    scaleMaxMbMin: 180,
    samples: [
      { label: 'Suspiciously tiny 720p', mbMin: 4 },
      { label: 'Standard 720p WEBRip', mbMin: 24 },
      { label: 'Oversized 720p WEBRip', mbMin: 145 },
    ],
  },
  {
    id: 'HDTV-1080p',
    group: 'Legacy / SD',
    scaleMaxMbMin: 180,
    samples: [
      { label: 'Tiny 1080p broadcast', mbMin: 6 },
      { label: 'Standard 1080p HDTV', mbMin: 45 },
    ],
  },
  {
    id: 'HDTV-720p',
    group: 'Legacy / SD',
    scaleMaxMbMin: 120,
    samples: [
      { label: 'Tiny 720p broadcast', mbMin: 4 },
      { label: 'Standard 720p HDTV', mbMin: 25 },
    ],
  },
  {
    id: 'SD',
    group: 'Legacy / SD',
    scaleMaxMbMin: 80,
    samples: [
      { label: 'Broken tiny file', mbMin: 0.8 },
      { label: 'Standard DVD / 480p', mbMin: 12 },
    ],
  },
  {
    id: 'Telesync',
    group: 'Legacy / SD',
    scaleMaxMbMin: 60,
    samples: [
      { label: 'Tiny low-bitrate TS', mbMin: 0.4 },
      { label: 'Standard HDTS / Screener', mbMin: 14 },
    ],
  },
  {
    id: 'CAM',
    group: 'Legacy / SD',
    scaleMaxMbMin: 60,
    samples: [
      { label: 'Broken tiny CAM rip', mbMin: 0.3 },
      { label: 'Standard HDCAM / Workprint', mbMin: 10 },
    ],
  },
];

export const RUNTIME_OPTIONS: RuntimeOption[] = [
  { id: 'movie', label: 'Movie (2h)', mins: 120 },
  { id: 'drama', label: 'Drama (45m)', mins: 45 },
  { id: 'sitcom', label: 'Sitcom (22m)', mins: 22 },
];

export const PRESET_OPTIONS = [
  {
    key: 'trash',
    name: 'TRaSH Guides',
    badge: 'Recommended',
    tagline: 'Community-tested floors & ceilings that block micro-encodes without clipping high-bitrate discs.',
  },
  {
    key: 'balanced',
    name: 'Balanced',
    badge: 'Everyday',
    tagline: 'Moderate caps for mixed 1080p/4K libraries with predictable disk usage.',
  },
  {
    key: 'compact',
    name: 'Compact',
    badge: 'Space Saver',
    tagline: 'Tighter ceilings tuned for x265 / smaller NAS pools.',
  },
  {
    key: 'relaxed',
    name: 'Relaxed',
    badge: 'Permissive',
    tagline: 'Safety floors only — unlimited maximums so Remux & IMAX releases never get rejected.',
  },
  {
    key: 'custom',
    name: 'Custom',
    badge: 'Power User',
    tagline: 'Fine-tune exact MB/min ranges per quality tier with sliders or table inputs.',
  },
] as const;
