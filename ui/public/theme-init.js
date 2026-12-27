/*
 * Pre-paint appearance bootstrap (external file so the strict CSP `script-src 'self'`
 * allows it). Applies the saved preset / color mode / radius before Vue mounts.
 * Keep in sync with ui/src/lib/themes.ts (STORAGE_KEY + allowed values).
 */
(function () {
  var STORAGE_KEY = 'marquee.appearance.v2';
  var PRESETS = ['neutral', 'amber', 'cobalt', 'emerald', 'violet', 'crimson', 'oled'];
  var LEGACY_PRESETS = { ink: 'neutral', indigo: 'crimson', gallery: 'crimson', brass: 'amber', teal: 'emerald' };
  var MODES = ['dark', 'light', 'system'];
  var RADII = ['sharp', 'compact', 'standard', 'rounded'];
  var LEGACY_RADII = { subtle: 'standard', soft: 'rounded' };
  var preset = 'neutral';
  var colorMode = 'dark';
  var radius = 'compact';

  try {
    var raw = window.localStorage.getItem(STORAGE_KEY);
    if (raw) {
      var parsed = JSON.parse(raw);
      if (parsed && typeof parsed === 'object') {
        if (PRESETS.indexOf(parsed.preset) !== -1) preset = parsed.preset;
        else if (Object.prototype.hasOwnProperty.call(LEGACY_PRESETS, parsed.preset)) preset = LEGACY_PRESETS[parsed.preset];
        if (MODES.indexOf(parsed.colorMode) !== -1) colorMode = parsed.colorMode;
        if (RADII.indexOf(parsed.radius) !== -1) radius = parsed.radius;
        else if (Object.prototype.hasOwnProperty.call(LEGACY_RADII, parsed.radius)) radius = LEGACY_RADII[parsed.radius];
      }
    }
  } catch (_err) {
    // Ignore malformed storage and keep defaults
  }

  var resolved = colorMode;
  if (colorMode === 'system') {
    var prefersDark =
      typeof window.matchMedia === 'function' && window.matchMedia('(prefers-color-scheme: dark)').matches;
    resolved = prefersDark ? 'dark' : 'light';
  }

  var root = document.documentElement;
  root.setAttribute('data-preset', preset);
  root.setAttribute('data-mode', resolved);
  root.setAttribute('data-radius', radius);
  if (resolved === 'dark') root.classList.add('dark');
  else root.classList.remove('dark');
  root.style.colorScheme = resolved;

  var THEME_COLORS = {
    neutral: { dark: '#09090B', light: '#FFFFFF' },
    amber: { dark: '#0D0B09', light: '#FFFDF9' },
    cobalt: { dark: '#0B0F17', light: '#F8FAFC' },
    emerald: { dark: '#090E0C', light: '#F8FCFA' },
    violet: { dark: '#0D0B14', light: '#FAF9FF' },
    crimson: { dark: '#0E0A0B', light: '#FFFAFA' },
    oled: { dark: '#000000', light: '#F8FAFC' },
  };
  var meta = document.querySelector('meta[name="theme-color"]');
  if (meta && THEME_COLORS[preset] && THEME_COLORS[preset][resolved]) {
    meta.setAttribute('content', THEME_COLORS[preset][resolved]);
  }
})();
