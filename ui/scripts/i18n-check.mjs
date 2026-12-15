import fs from 'node:fs';
import path from 'node:path';
import { fileURLToPath } from 'node:url';

const __filename = fileURLToPath(import.meta.url);
const __dirname = path.dirname(__filename);
const uiRoot = path.resolve(__dirname, '..');
const srcRoot = path.join(uiRoot, 'src');
const localesDir = path.join(srcRoot, 'i18n', 'locales');
const enPath = path.join(localesDir, 'en.json');

function flattenKeys(obj, prefix = '', out = new Set()) {
  if (obj === null || typeof obj !== 'object' || Array.isArray(obj)) {
    if (prefix) out.add(prefix);
    return out;
  }
  for (const [key, val] of Object.entries(obj)) {
    const next = prefix ? `${prefix}.${key}` : key;
    if (val !== null && typeof val === 'object' && !Array.isArray(val)) {
      flattenKeys(val, next, out);
    } else {
      out.add(next);
    }
  }
  return out;
}

function walkFiles(dir, exts, out = []) {
  for (const entry of fs.readdirSync(dir, { withFileTypes: true })) {
    const full = path.join(dir, entry.name);
    if (entry.isDirectory()) {
      if (entry.name === '__tests__' || entry.name === 'node_modules') continue;
      walkFiles(full, exts, out);
    } else if (exts.some((ext) => entry.name.endsWith(ext))) {
      out.push(full);
    }
  }
  return out;
}

function isPlainObject(value) {
  return value !== null && typeof value === 'object' && !Array.isArray(value);
}

function deepMerge(target, source, origin, errors) {
  for (const [key, value] of Object.entries(source)) {
    const existing = target[key];
    if (isPlainObject(existing) && isPlainObject(value)) {
      deepMerge(existing, value, origin, errors);
    } else {
      if (existing !== undefined) {
        errors.push(`[${origin}] Duplicate i18n key overrides an existing message: ${key}`);
      }
      target[key] = value;
    }
  }
  return target;
}

const errors = [];
const enJson = JSON.parse(fs.readFileSync(enPath, 'utf8'));
// Namespaced English modules: locales/en/<namespace>.json (merged into the root tree)
const enModulesDir = path.join(localesDir, 'en');
if (fs.existsSync(enModulesDir)) {
  for (const file of fs.readdirSync(enModulesDir).filter((f) => f.endsWith('.json')).sort()) {
    const parsed = JSON.parse(fs.readFileSync(path.join(enModulesDir, file), 'utf8'));
    deepMerge(enJson, parsed, `en/${file}`, errors);
  }
}
const enKeys = flattenKeys(enJson);

// 1. Validate other locale files if any exist
const localeFiles = fs.readdirSync(localesDir).filter((f) => f.endsWith('.json'));

for (const file of localeFiles) {
  if (file === 'en.json') continue;
  const parsed = JSON.parse(fs.readFileSync(path.join(localesDir, file), 'utf8'));
  const keys = flattenKeys(parsed);
  for (const k of enKeys) {
    if (!keys.has(k)) {
      errors.push(`[${file}] Missing translation key: ${k}`);
    }
  }
}

// 2. Scan static t('...') and $t('...') usages in src/
const sourceFiles = walkFiles(srcRoot, ['.ts', '.vue']);
const callPattern = /(?:^|[^\w$])(?:\$t|t)\(\s*['"]([a-zA-Z0-9_.-]+)['"]/g;

for (const file of sourceFiles) {
  const content = fs.readFileSync(file, 'utf8');
  let match;
  while ((match = callPattern.exec(content)) !== null) {
    const key = match[1];
    // Skip dynamic prefixes ending with a dot if any, only check concrete keys
    if (!key.includes('.')) continue;
    if (!enKeys.has(key)) {
      const rel = path.relative(uiRoot, file);
      errors.push(`[${rel}] Unknown i18n key: ${key}`);
    }
  }
}

if (errors.length > 0) {
  console.error('i18n check failed:\n' + errors.map((e) => `  - ${e}`).join('\n'));
  process.exit(1);
}

console.log(`i18n:check passed (${enKeys.size} keys verified across ${sourceFiles.length} source files).`);
