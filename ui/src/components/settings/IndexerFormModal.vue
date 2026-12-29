<script setup lang="ts">
import { computed, onUnmounted, reactive, ref, watch } from 'vue';
import {
  CheckCircle2,
  ChevronDown,
  ChevronRight,
  FlaskConical,
  Loader2,
  RefreshCw,
} from 'lucide-vue-next';
import ArchitecturalModal from '@/components/primitives/ArchitecturalModal.vue';
import {
  createIndexer,
  testIndexerConfig,
  updateIndexer,
  type DownloadClientResponse,
  type FreeleechMode,
  type IndexerCategory,
  type IndexerProtocol,
  type IndexerResponse,
} from '@/api/acquisition';
import type { TagResponse } from '@/api/tags';
import { ApiClientError } from '@/lib/api';
import { toFiniteInt } from '@/lib/formUtils';

interface IndexerPreset {
  id: string;
  label: string;
  protocol: IndexerProtocol;
  group: 'usenet' | 'torrent';
  baseUrl: string;
  categories: string;
  apiPath?: string;
  defaultApiKey?: string;
}

const INDEXER_PRESETS: IndexerPreset[] = [
  { id: 'newznab', label: 'Newznab (Custom)', protocol: 'newznab', group: 'usenet', baseUrl: '', categories: '2000,5000' },
  { id: 'nzbgeek', label: 'NZBgeek', protocol: 'newznab', group: 'usenet', baseUrl: 'https://api.nzbgeek.info', categories: '2000,5000' },
  { id: 'drunkenslug', label: 'DrunkenSlug', protocol: 'newznab', group: 'usenet', baseUrl: 'https://api.drunkenslug.com', categories: '2000,5000' },
  { id: 'nzbfinder', label: 'NZBfinder', protocol: 'newznab', group: 'usenet', baseUrl: 'https://nzbfinder.ws', categories: '2000,5000' },
  { id: 'nzbplanet', label: 'NZBPlanet', protocol: 'newznab', group: 'usenet', baseUrl: 'https://api.nzbplanet.net', categories: '2000,5000' },
  { id: 'althub', label: 'AltHUB', protocol: 'newznab', group: 'usenet', baseUrl: 'https://api.althub.co.za', categories: '2000,5000' },
  { id: 'animetosho_newznab', label: 'AnimeTosho (NZB)', protocol: 'newznab', group: 'usenet', baseUrl: 'https://feed.animetosho.org', categories: '5070', apiPath: '/api', defaultApiKey: '0' },
  { id: 'torznab', label: 'Torznab (Prowlarr / Jackett)', protocol: 'torznab', group: 'torrent', baseUrl: 'http://prowlarr:9696/1/', categories: '2000,5000' },
  { id: 'animetosho_torznab', label: 'AnimeTosho (Torrent)', protocol: 'torznab', group: 'torrent', baseUrl: 'https://feed.animetosho.org', categories: '5070', apiPath: '/api', defaultApiKey: '0' },
  { id: 'nyaa_prowlarr', label: 'Nyaa.si (via Prowlarr)', protocol: 'torznab', group: 'torrent', baseUrl: 'http://prowlarr:9696/1/', categories: '5070' },
  { id: 'torrent_rss', label: 'Torrent RSS Feed', protocol: 'torrent_rss', group: 'torrent', baseUrl: '', categories: '' },
];

const USENET_PRESETS = INDEXER_PRESETS.filter((p) => p.group === 'usenet');
const TORRENT_PRESETS = INDEXER_PRESETS.filter((p) => p.group === 'torrent');

const props = withDefaults(
  defineProps<{
    open: boolean;
    editing?: IndexerResponse | null;
    downloadClients?: DownloadClientResponse[];
    tags?: TagResponse[];
  }>(),
  { editing: null, downloadClients: () => [], tags: () => [] },
);

const emit = defineEmits<{
  close: [];
  saved: [indexer: IndexerResponse];
}>();

const selectedPresetId = ref('torznab');
const saving = ref(false);
const testing = ref(false);
const error = ref('');
const testNotice = ref('');
const discoveredCategories = ref<IndexerCategory[]>([]);
const catsOpen = ref(false);
const rulesOpen = ref(false);
const advancedOpen = ref(false);
let testController: AbortController | null = null;
let testSeq = 0;

function abortPendingTest(): void {
  testSeq += 1;
  testController?.abort();
  testController = null;
  testing.value = false;
}

onUnmounted(() => abortPendingTest());

const form = reactive({
  name: '',
  protocol: 'torznab' as IndexerProtocol,
  base_url: '',
  api_path: '/api',
  api_key: '',
  categoriesText: '2000,5000',
  enabled: true,
  enable_rss: true,
  enable_automatic_search: true,
  enable_interactive_search: true,
  priority: 25,
  rate_limit_per_min: 30,
  minimum_seeders: 1,
  download_client_id: '',
  additional_params: '',
  retention_days: '',
  seed_ratio_limit: '',
  seed_time_limit_mins: '',
  season_pack_seed_time_mins: '',
  freeleech_mode: 'none' as FreeleechMode,
  skip_stalled_strikes: false,
  allow_insecure_tls: false,
  use_proxy: false,
  tag_ids: [] as string[],
});

function toggleTag(tagId: string): void {
  const idx = form.tag_ids.indexOf(tagId);
  if (idx >= 0) form.tag_ids.splice(idx, 1);
  else form.tag_ids.push(tagId);
}

const isTorrent = computed(() => form.protocol === 'torznab' || form.protocol === 'torrent_rss');
const isRssOnly = computed(() => form.protocol === 'torrent_rss');
const compatibleClients = computed(() => {
  const targetProto = isTorrent.value ? 'torrent' : 'usenet';
  return props.downloadClients.filter((c) => c.protocol === targetProto);
});

watch(isTorrent, () => {
  if (
    form.download_client_id &&
    props.downloadClients.length > 0 &&
    !compatibleClients.value.some((c) => String(c.id) === form.download_client_id)
  ) {
    form.download_client_id = '';
  }
});

function parseCategories(raw: string): number[] {
  return raw
    .split(',')
    .map((s) => Number.parseInt(s.trim(), 10))
    .filter((n) => Number.isFinite(n) && n > 0);
}

const selectedCategoryIds = computed(() => parseCategories(form.categoriesText));

function toggleDiscoveredCategory(catId: number): void {
  const set = new Set(selectedCategoryIds.value);
  if (set.has(catId)) set.delete(catId);
  else set.add(catId);
  form.categoriesText = Array.from(set).sort((a, b) => a - b).join(',');
}

function selectPreset(preset: IndexerPreset): void {
  if (props.editing) return;
  const prevTorrent = form.protocol !== 'newznab';
  const nextTorrent = preset.protocol !== 'newznab';
  selectedPresetId.value = preset.id;
  form.protocol = preset.protocol;
  if (prevTorrent !== nextTorrent) form.download_client_id = '';
  form.name = preset.id === 'newznab' || preset.id === 'torznab' ? '' : preset.label;
  form.base_url = preset.baseUrl;
  form.categoriesText = preset.categories;
  form.api_path = preset.apiPath ?? '/api';
  form.api_key = preset.defaultApiKey ?? '';
  discoveredCategories.value = [];
  testNotice.value = '';
  error.value = '';
}

watch(
  () => [props.open, props.editing] as const,
  ([isOpen, i]) => {
    abortPendingTest();
    if (!isOpen) return;
    error.value = '';
    testNotice.value = '';
    discoveredCategories.value = [];
    catsOpen.value = false;
    rulesOpen.value = false;
    advancedOpen.value = false;
    if (i) {
      form.name = i.name;
      form.protocol = i.protocol;
      form.base_url = i.base_url;
      form.api_path = i.api_path;
      form.api_key = '';
      form.categoriesText = (i.categories ?? []).join(',');
      form.enabled = i.enabled;
      form.enable_rss = i.enable_rss;
      form.enable_automatic_search = i.enable_automatic_search;
      form.enable_interactive_search = i.enable_interactive_search;
      form.priority = i.priority;
      form.rate_limit_per_min = i.rate_limit_per_min;
      form.minimum_seeders = i.minimum_seeders;
      form.download_client_id = i.download_client_id ? String(i.download_client_id) : '';
      form.additional_params = i.additional_params ?? '';
      form.retention_days = i.retention_days != null ? String(i.retention_days) : '';
      form.seed_ratio_limit = i.seed_ratio_limit != null ? String(i.seed_ratio_limit) : '';
      form.seed_time_limit_mins = i.seed_time_limit_mins != null ? String(i.seed_time_limit_mins) : '';
      form.season_pack_seed_time_mins =
        i.season_pack_seed_time_mins != null ? String(i.season_pack_seed_time_mins) : '';
      form.freeleech_mode = i.freeleech_mode;
      form.skip_stalled_strikes = i.skip_stalled_strikes;
      form.allow_insecure_tls = i.allow_insecure_tls;
      form.use_proxy = i.use_proxy;
      form.tag_ids = (i.tag_ids ?? []).map((id) => String(id));
    } else {
      selectedPresetId.value = 'torznab';
      form.name = '';
      form.protocol = 'torznab';
      form.base_url = '';
      form.api_path = '/api';
      form.api_key = '';
      form.categoriesText = '2000,5000';
      form.enabled = true;
      form.enable_rss = true;
      form.enable_automatic_search = true;
      form.enable_interactive_search = true;
      form.priority = 25;
      form.rate_limit_per_min = 30;
      form.minimum_seeders = 1;
      form.download_client_id = '';
      form.additional_params = '';
      form.retention_days = '';
      form.seed_ratio_limit = '';
      form.seed_time_limit_mins = '';
      form.season_pack_seed_time_mins = '';
      form.freeleech_mode = 'none';
      form.skip_stalled_strikes = false;
      form.allow_insecure_tls = false;
      form.use_proxy = false;
      form.tag_ids = [];
    }
  },
  { immediate: true },
);

async function runTestAndDiscover(): Promise<void> {
  if (!form.base_url.trim()) {
    error.value = 'Base URL is required to test.';
    return;
  }
  abortPendingTest();
  const seq = testSeq;
  const controller = new AbortController();
  testController = controller;
  testing.value = true;
  error.value = '';
  testNotice.value = '';
  try {
    const caps = await testIndexerConfig(
      {
        id: props.editing ? props.editing.id : null,
        protocol: form.protocol,
        base_url: form.base_url.trim(),
        api_path: form.api_path.trim() || '/api',
        api_key: form.api_key.trim() || null,
        allow_insecure_tls: form.allow_insecure_tls,
        additional_params: form.additional_params.trim() || null,
        use_proxy: form.use_proxy,
      },
      controller.signal,
    );
    if (seq !== testSeq || !props.open) return;
    discoveredCategories.value = caps.categories ?? [];
    if (discoveredCategories.value.length > 0) catsOpen.value = true;
    testNotice.value = `Connected — discovered ${discoveredCategories.value.length} categories.`;
  } catch (err) {
    if (seq !== testSeq || controller.signal.aborted || !props.open) return;
    error.value = err instanceof ApiClientError ? err.message : 'Indexer connection test failed.';
  } finally {
    if (seq === testSeq) {
      testController = null;
      testing.value = false;
    }
  }
}

function parseOptInt(val: string | number | null | undefined): number | null {
  const trimmed = String(val ?? '').trim();
  if (!trimmed) return null;
  const n = Number.parseInt(trimmed, 10);
  return Number.isFinite(n) ? n : null;
}

function parseOptFloat(val: string | number | null | undefined): number | null {
  const trimmed = String(val ?? '').trim();
  if (!trimmed) return null;
  const n = Number.parseFloat(trimmed);
  return Number.isFinite(n) ? n : null;
}

async function submit(): Promise<void> {
  if (saving.value) return;
  if (!form.name.trim() || !form.base_url.trim()) {
    error.value = 'Name and Base URL are required.';
    return;
  }
  saving.value = true;
  error.value = '';
  try {
    const body = {
      name: form.name.trim(),
      protocol: form.protocol,
      base_url: form.base_url.trim(),
      api_path: form.api_path.trim() || '/api',
      api_key: form.api_key.trim() || null,
      categories: parseCategories(form.categoriesText),
      enabled: form.enabled,
      enable_rss: form.enable_rss,
      enable_automatic_search: isRssOnly.value ? false : form.enable_automatic_search,
      enable_interactive_search: isRssOnly.value ? false : form.enable_interactive_search,
      priority: toFiniteInt(form.priority, 25, { min: 1, max: 100 }),
      rate_limit_per_min: toFiniteInt(form.rate_limit_per_min, 30, { min: 1, max: 1000 }),
      minimum_seeders: toFiniteInt(form.minimum_seeders, 1, { min: 0, max: 10000 }),
      download_client_id: form.download_client_id || null,
      additional_params: form.additional_params.trim() || null,
      retention_days: !isTorrent.value ? parseOptInt(form.retention_days) : null,
      seed_ratio_limit: isTorrent.value ? parseOptFloat(form.seed_ratio_limit) : null,
      seed_time_limit_mins: isTorrent.value ? parseOptInt(form.seed_time_limit_mins) : null,
      season_pack_seed_time_mins: isTorrent.value ? parseOptInt(form.season_pack_seed_time_mins) : null,
      freeleech_mode: isTorrent.value ? form.freeleech_mode : ('none' as FreeleechMode),
      skip_stalled_strikes: isTorrent.value ? form.skip_stalled_strikes : false,
      allow_insecure_tls: form.allow_insecure_tls,
      use_proxy: form.use_proxy,
      tag_ids: form.tag_ids,
    };
    const saved = props.editing
      ? await updateIndexer(String(props.editing.id), body)
      : await createIndexer(body);
    emit('saved', saved);
    emit('close');
  } catch (err) {
    error.value = err instanceof ApiClientError ? err.message : 'Failed to save indexer.';
  } finally {
    saving.value = false;
  }
}
</script>

<template>
  <ArchitecturalModal
    :open="open"
    :title="editing ? `Edit ${editing.name}` : 'Add Indexer'"
    size="lg"
    :busy="saving"
    @close="emit('close')"
  >
    <form class="space-y-4" @submit.prevent="submit">
      <!-- One-Click Presets (Create Mode) -->
      <div v-if="!editing" class="space-y-2 rounded-ui border border-border bg-obi/50 p-3">
        <div class="space-y-1.5">
          <span class="micro-label block">Torrent / Prowlarr Presets</span>
          <div class="flex flex-wrap gap-1.5">
            <button
              v-for="p in TORRENT_PRESETS"
              :key="p.id"
              type="button"
              class="px-2.5 py-1 rounded-ui border text-xs font-medium cursor-pointer"
              :class="selectedPresetId === p.id ? 'border-accent bg-accent text-accent-fg font-semibold' : 'border-border bg-bg text-muted hover:text-fg'"
              @click="selectPreset(p)"
            >
              {{ p.label }}
            </button>
          </div>
        </div>
        <div class="space-y-1.5">
          <span class="micro-label block">Usenet (Newznab) Presets</span>
          <div class="flex flex-wrap gap-1.5">
            <button
              v-for="p in USENET_PRESETS"
              :key="p.id"
              type="button"
              class="px-2.5 py-1 rounded-ui border text-xs font-medium cursor-pointer"
              :class="selectedPresetId === p.id ? 'border-accent bg-accent text-accent-fg font-semibold' : 'border-border bg-bg text-muted hover:text-fg'"
              @click="selectPreset(p)"
            >
              {{ p.label }}
            </button>
          </div>
        </div>
      </div>

      <!-- Core Fields -->
      <div class="grid grid-cols-1 sm:grid-cols-2 gap-3">
        <label class="block space-y-1">
          <span class="micro-label">Name</span>
          <input v-model="form.name" type="text" placeholder="e.g. NZBgeek or 1337x" class="field text-base sm:text-sm" required />
        </label>
        <label class="block space-y-1">
          <span class="micro-label">Protocol</span>
          <select v-model="form.protocol" class="field text-base sm:text-sm">
            <option value="torznab">Torznab</option>
            <option value="newznab">Newznab</option>
            <option value="torrent_rss">Torrent RSS</option>
          </select>
        </label>
      </div>

      <label class="block space-y-1">
        <span class="micro-label">Base URL</span>
        <input
          v-model="form.base_url"
          type="url"
          class="field font-mono text-base sm:text-sm"
          placeholder="http://prowlarr:9696/1/"
          required
        />
      </label>

      <div class="grid grid-cols-1 sm:grid-cols-3 gap-3">
        <label class="block space-y-1">
          <span class="micro-label">API Path</span>
          <input v-model="form.api_path" type="text" class="field font-mono text-base sm:text-sm" />
        </label>
        <label class="block space-y-1">
          <span class="micro-label">API Key {{ editing?.has_api_key ? '(leave blank to keep)' : '' }}</span>
          <input v-model="form.api_key" type="password" class="field font-mono text-base sm:text-sm" autocomplete="new-password" />
        </label>
        <label class="block space-y-1">
          <span class="micro-label">Priority (1 = highest)</span>
          <input v-model.number="form.priority" type="number" min="1" max="100" class="field font-mono text-base sm:text-sm" />
        </label>
      </div>

      <!-- Primary Enabled Toggle + Search Modes -->
      <div class="space-y-2.5">
        <label
          class="flex items-center justify-between gap-3 rounded-ui border px-3 py-2.5 cursor-pointer transition-colors"
          :class="
            form.enabled
              ? 'border-ok/40 bg-ok-soft/40'
              : 'border-warn/40 bg-warn-soft/40'
          "
        >
          <div class="min-w-0">
            <div class="text-xs font-semibold text-fg">
              {{ form.enabled ? 'Indexer Enabled' : 'Indexer Disabled' }}
            </div>
            <div class="text-[11px] text-muted">
              {{
                form.enabled
                  ? 'Active for the search and RSS modes selected below.'
                  : 'Paused — Marquee will not query or poll RSS on this indexer.'
              }}
            </div>
          </div>
          <input
            v-model="form.enabled"
            type="checkbox"
            class="h-4 w-4 shrink-0 accent-[var(--accent)]"
            aria-label="Enabled"
          />
        </label>

        <div class="flex flex-wrap gap-4 px-1" :class="{ 'opacity-60': !form.enabled }">
          <label class="inline-flex items-center gap-2 text-xs text-fg cursor-pointer">
            <input v-model="form.enable_rss" type="checkbox" class="accent-[var(--accent)]" />
            <span>RSS</span>
          </label>
          <label v-if="!isRssOnly" class="inline-flex items-center gap-2 text-xs text-fg cursor-pointer">
            <input v-model="form.enable_automatic_search" type="checkbox" class="accent-[var(--accent)]" />
            <span>Auto Search</span>
          </label>
          <label v-if="!isRssOnly" class="inline-flex items-center gap-2 text-xs text-fg cursor-pointer">
            <input v-model="form.enable_interactive_search" type="checkbox" class="accent-[var(--accent)]" />
            <span>Interactive Search</span>
          </label>
        </div>
      </div>

      <!-- Collapsible Categories -->
      <div class="rounded-ui border border-border overflow-hidden">
        <button
          type="button"
          class="flex w-full items-center justify-between bg-obi/60 px-3 py-2 text-left text-xs cursor-pointer"
          @click="catsOpen = !catsOpen"
        >
          <div>
            <span class="font-semibold text-fg">Categories</span>
            <span class="ml-2 font-mono text-[11px] text-muted">
              {{ selectedCategoryIds.length ? selectedCategoryIds.join(', ') : 'All' }}
            </span>
          </div>
          <ChevronDown v-if="catsOpen" class="h-4 w-4 text-muted" />
          <ChevronRight v-else class="h-4 w-4 text-muted" />
        </button>
        <div v-if="catsOpen" class="space-y-2.5 border-t border-border p-3 bg-bg">
          <div class="flex gap-2">
            <input
              v-model="form.categoriesText" aria-label="Indexer categories"
              type="text"
              placeholder="2000,5000,5070"
              class="field flex-1 font-mono text-base sm:text-xs"
            />
            <button type="button" class="btn btn-sm shrink-0" :disabled="testing" @click="runTestAndDiscover">
              <RefreshCw class="h-3.5 w-3.5" :class="{ 'animate-spin': testing }" />
              <span>Fetch Caps</span>
            </button>
          </div>
          <div v-if="discoveredCategories.length" class="flex flex-wrap gap-1.5 max-h-36 overflow-y-auto pt-1">
            <button
              v-for="cat in discoveredCategories"
              :key="cat.id"
              type="button"
              class="px-2 py-0.5 rounded-chip border font-mono text-[10px] cursor-pointer"
              :class="selectedCategoryIds.includes(cat.id) ? 'border-accent bg-accent text-accent-fg' : 'border-border bg-card text-muted hover:text-fg'"
              @click="toggleDiscoveredCategory(cat.id)"
            >
              {{ cat.id }} {{ cat.name }}
            </button>
          </div>
        </div>
      </div>

      <!-- Collapsible Tracker / Seeding / Retention Rules -->
      <div class="rounded-ui border border-border overflow-hidden">
        <button
          type="button"
          class="flex w-full items-center justify-between bg-obi/60 px-3 py-2 text-left text-xs cursor-pointer"
          @click="rulesOpen = !rulesOpen"
        >
          <div>
            <span class="font-semibold text-fg">{{ isTorrent ? 'Torrent & Seeding Rules' : 'Usenet Retention Rules' }}</span>
            <span class="ml-2 font-mono text-[11px] text-muted">
              <template v-if="isTorrent">
                Min {{ form.minimum_seeders }} seeders · Freeleech: {{ form.freeleech_mode }}
              </template>
              <template v-else>
                {{ form.retention_days ? `${form.retention_days}d max retention` : 'Unlimited retention' }}
              </template>
            </span>
          </div>
          <ChevronDown v-if="rulesOpen" class="h-4 w-4 text-muted" />
          <ChevronRight v-else class="h-4 w-4 text-muted" />
        </button>
        <div v-if="rulesOpen" class="space-y-3 border-t border-border p-3 bg-bg">
          <template v-if="isTorrent">
            <div class="grid grid-cols-1 sm:grid-cols-3 gap-2.5">
              <label class="block space-y-1">
                <span class="micro-label">Min Seeders</span>
                <input v-model.number="form.minimum_seeders" type="number" min="0" class="field font-mono text-base sm:text-xs" />
              </label>
              <label class="block space-y-1">
                <span class="micro-label">Freeleech Mode</span>
                <select v-model="form.freeleech_mode" class="field text-base sm:text-xs">
                  <option value="none">Normal (ignore)</option>
                  <option value="prefer">Prefer Freeleech</option>
                  <option value="only">Freeleech Only</option>
                </select>
              </label>
              <label class="block space-y-1">
                <span class="micro-label">Seed Ratio Limit</span>
                <input v-model="form.seed_ratio_limit" type="number" step="0.1" min="0" placeholder="e.g. 2.0" class="field font-mono text-base sm:text-xs" />
              </label>
            </div>
            <div class="grid grid-cols-1 sm:grid-cols-2 gap-2.5">
              <label class="block space-y-1">
                <span class="micro-label">Seed Time Limit (mins)</span>
                <input v-model="form.seed_time_limit_mins" type="number" min="0" placeholder="e.g. 2880" class="field font-mono text-base sm:text-xs" />
              </label>
              <label class="block space-y-1">
                <span class="micro-label">Season Pack Seed Time (mins)</span>
                <input v-model="form.season_pack_seed_time_mins" type="number" min="0" placeholder="e.g. 10080" class="field font-mono text-base sm:text-xs" />
              </label>
            </div>
            <label class="inline-flex items-center gap-2 text-xs text-fg cursor-pointer">
              <input v-model="form.skip_stalled_strikes" type="checkbox" class="accent-[var(--accent)]" />
              <span>Skip Stalled Strikes (private tracker safe)</span>
            </label>
          </template>
          <template v-else>
            <label class="block space-y-1 max-w-xs">
              <span class="micro-label">Max Retention (days)</span>
              <input v-model="form.retention_days" type="number" min="0" placeholder="Unlimited" class="field font-mono text-base sm:text-xs" />
            </label>
          </template>
        </div>
      </div>

      <!-- Tag Routing -->
      <div class="space-y-1.5 border-t border-border pt-3">
        <span class="micro-label">Apply to Tags (optional)</span>
        <div v-if="tags.length > 0" class="flex flex-wrap gap-1.5">
          <button
            v-for="tag in tags"
            :key="String(tag.id)"
            type="button"
            class="px-2 py-1 text-xs font-mono border rounded-chip transition-colors cursor-pointer"
            :class="
              form.tag_ids.includes(String(tag.id))
                ? 'border-accent bg-accent text-accent-fg'
                : 'border-border bg-bg text-muted hover:text-fg'
            "
            @click="toggleTag(String(tag.id))"
          >
            #{{ tag.name }}
          </button>
        </div>
        <p class="text-[11px] text-muted">
          {{ tags.length > 0 ? 'Leave empty to use this indexer for all titles, or select tags to restrict it to matching titles.' : 'No tags configured yet. Create tags in Settings → Libraries → Tags to route indexers by tag.' }}
        </p>
      </div>

      <!-- Collapsible Advanced -->
      <div class="rounded-ui border border-border overflow-hidden">
        <button
          type="button"
          class="flex w-full items-center justify-between bg-obi/60 px-3 py-2 text-left text-xs cursor-pointer"
          @click="advancedOpen = !advancedOpen"
        >
          <div>
            <span class="font-semibold text-fg">Advanced &amp; Client Routing</span>
            <span class="ml-2 font-mono text-[11px] text-muted">
              {{ form.rate_limit_per_min }}/min{{ form.allow_insecure_tls ? ' · Self-Signed TLS' : '' }}
            </span>
          </div>
          <ChevronDown v-if="advancedOpen" class="h-4 w-4 text-muted" />
          <ChevronRight v-else class="h-4 w-4 text-muted" />
        </button>
        <div v-if="advancedOpen" class="space-y-3 border-t border-border p-3 bg-bg">
          <div class="grid grid-cols-1 sm:grid-cols-2 gap-2.5">
            <label class="block space-y-1">
              <span class="micro-label">Download Client Override</span>
              <select v-model="form.download_client_id" class="field text-base sm:text-xs">
                <option value="">Default (highest priority)</option>
                <option v-for="c in compatibleClients" :key="String(c.id)" :value="String(c.id)">
                  {{ c.name }} ({{ c.client_type }})
                </option>
              </select>
            </label>
            <label class="block space-y-1">
              <span class="micro-label">Rate Limit (req / min)</span>
              <input v-model.number="form.rate_limit_per_min" type="number" min="1" max="600" class="field font-mono text-base sm:text-xs" />
            </label>
          </div>
          <label class="block space-y-1">
            <span class="micro-label">Additional Query Params</span>
            <input v-model="form.additional_params" type="text" placeholder="&extended=1" class="field font-mono text-base sm:text-xs" />
          </label>
          <div class="flex flex-wrap gap-4">
            <label class="inline-flex items-center gap-2 text-xs text-fg cursor-pointer">
              <input v-model="form.allow_insecure_tls" type="checkbox" class="accent-[var(--accent)]" />
              <span>Allow Insecure / Self-Signed TLS</span>
            </label>
            <label class="inline-flex items-center gap-2 text-xs text-fg cursor-pointer">
              <input v-model="form.use_proxy" type="checkbox" class="accent-[var(--accent)]" />
              <span>Route Through Outbound Proxy</span>
            </label>
          </div>
        </div>
      </div>

      <div
        v-if="testNotice"
        class="flex items-center gap-2 border border-ok/40 bg-ok-soft text-ok px-3 py-2 rounded-ui text-xs font-mono"
        role="status"
      >
        <CheckCircle2 class="h-4 w-4 shrink-0" />
        <span>{{ testNotice }}</span>
      </div>
      <p v-if="error" class="alert alert-err" role="alert">{{ error }}</p>
    </form>

    <template #footer>
      <button type="button" class="btn" :disabled="saving || testing" @click="runTestAndDiscover">
        <Loader2 v-if="testing" class="h-3.5 w-3.5 animate-spin" />
        <FlaskConical v-else class="h-3.5 w-3.5" />
        <span>Test &amp; Fetch Caps</span>
      </button>
      <div class="flex items-center gap-2">
        <button type="button" class="btn" :disabled="saving" @click="emit('close')">Cancel</button>
        <button type="button" class="btn btn-primary" :disabled="saving" @click="submit">
          <Loader2 v-if="saving" class="h-3.5 w-3.5 animate-spin" />
          <span>Save</span>
        </button>
      </div>
    </template>
  </ArchitecturalModal>
</template>
