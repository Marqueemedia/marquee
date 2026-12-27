<script setup lang="ts">
/**
 * Modal form for creating, editing, and connection-testing torrent and Usenet download clients.
 * Delegates provider-specific qBittorrent/Usenet option controls to
 * `DownloadClientAdvancedOptions.vue`.
 */
import { computed, reactive, ref, watch } from 'vue';
import {
  CheckCircle2,
  ChevronDown,
  ChevronRight,
  FlaskConical,
  FolderSearch,
  Loader2,
} from 'lucide-vue-next';
import FolderBrowser from '@/components/common/FolderBrowser.vue';
import ArchitecturalModal from '@/components/primitives/ArchitecturalModal.vue';
import DownloadClientAdvancedOptions from './DownloadClientAdvancedOptions.vue';
import {
  createDownloadClient,
  testDownloadClientConfig,
  updateDownloadClient,
  type DownloadClientResponse,
  type DownloadClientType,
} from '@/api/acquisition';
import type { TagResponse } from '@/api/tags';
import { ApiClientError } from '@/lib/api';
import { toFiniteInt } from '@/lib/formUtils';

interface ClientPresetInfo {
  label: string;
  protocol: 'torrent' | 'usenet';
  defaultUrl: string;
  needsUser: boolean;
  needsSecret: boolean;
  defaultUser: string;
  secretLabel: string;
  isBlackhole?: boolean;
  supportsRelocate?: boolean;
}

const PRESETS: Record<DownloadClientType, ClientPresetInfo> = {
  qbittorrent: {
    label: 'qBittorrent',
    protocol: 'torrent',
    defaultUrl: 'http://qbittorrent:8080',
    needsUser: true,
    needsSecret: true,
    defaultUser: 'admin',
    secretLabel: 'Password',
    supportsRelocate: true,
  },
  transmission: {
    label: 'Transmission',
    protocol: 'torrent',
    defaultUrl: 'http://transmission:9091',
    needsUser: true,
    needsSecret: true,
    defaultUser: 'admin',
    secretLabel: 'Password',
    supportsRelocate: true,
  },
  deluge: {
    label: 'Deluge Web',
    protocol: 'torrent',
    defaultUrl: 'http://deluge:8112',
    needsUser: false,
    needsSecret: true,
    defaultUser: '',
    secretLabel: 'Web UI Password',
    supportsRelocate: true,
  },
  rtorrent: {
    label: 'rTorrent / ruTorrent',
    protocol: 'torrent',
    defaultUrl: 'http://rtorrent:8080/RPC2',
    needsUser: true,
    needsSecret: true,
    defaultUser: '',
    secretLabel: 'HTTP Password (optional)',
  },
  torrent_blackhole: {
    label: 'Torrent Blackhole',
    protocol: 'torrent',
    defaultUrl: '/downloads/blackhole/torrents',
    needsUser: false,
    needsSecret: false,
    defaultUser: '',
    secretLabel: '',
    isBlackhole: true,
  },
  sabnzbd: {
    label: 'SABnzbd',
    protocol: 'usenet',
    defaultUrl: 'http://sabnzbd:8080',
    needsUser: false,
    needsSecret: true,
    defaultUser: '',
    secretLabel: 'API Key',
  },
  nzbget: {
    label: 'NZBGet',
    protocol: 'usenet',
    defaultUrl: 'http://nzbget:6789',
    needsUser: true,
    needsSecret: true,
    defaultUser: 'nzbget',
    secretLabel: 'Control Password',
  },
  usenet_blackhole: {
    label: 'Usenet Blackhole',
    protocol: 'usenet',
    defaultUrl: '/downloads/blackhole/nzb',
    needsUser: false,
    needsSecret: false,
    defaultUser: '',
    secretLabel: '',
    isBlackhole: true,
  },
};

const TORRENT_KINDS: DownloadClientType[] = [
  'qbittorrent',
  'transmission',
  'deluge',
  'rtorrent',
  'torrent_blackhole',
];
const USENET_KINDS: DownloadClientType[] = ['sabnzbd', 'nzbget', 'usenet_blackhole'];

const props = withDefaults(
  defineProps<{
    open: boolean;
    editing?: DownloadClientResponse | null;
    initialType?: DownloadClientType | null;
    tags?: TagResponse[];
  }>(),
  { editing: null, initialType: null, tags: () => [] },
);

const emit = defineEmits<{
  close: [];
  saved: [client: DownloadClientResponse];
}>();

const saving = ref(false);
const testing = ref(false);
const error = ref('');
const testNotice = ref('');
const qbitAuthMode = ref<'api_key' | 'login'>('login');
const categoriesOpen = ref(false);
const advancedOpen = ref(false);
const showBlackholeBrowser = ref(false);
const showRelocateBrowser = ref(false);

const form = reactive({
  name: '',
  client_type: 'qbittorrent' as DownloadClientType,
  base_url: '',
  username: '',
  secret: '',
  category_movies: 'movies',
  category_tv: 'tv',
  category_anime: 'anime',
  priority: 1,
  enabled: true,
  remove_completed: true,
  remove_failed: true,
  add_paused: false,
  ignore_tls_errors: false,
  seed_relocate_path: '',
  post_import_category: '',
  qbit_sequential_download: false,
  qbit_first_last_piece_prio: false,
  qbit_force_start: false,
  qbit_content_layout: '' as '' | 'original' | 'subfolder' | 'no_subfolder',
  qbit_tags_text: '',
  usenet_recent_priority: 'default' as 'default' | 'paused' | 'low' | 'normal' | 'high' | 'force',
  usenet_older_priority: 'default' as 'default' | 'paused' | 'low' | 'normal' | 'high' | 'force',
  usenet_recent_age_days: 14,
  tag_ids: [] as string[],
});

function toggleTag(tagId: string): void {
  const idx = form.tag_ids.indexOf(tagId);
  if (idx >= 0) form.tag_ids.splice(idx, 1);
  else form.tag_ids.push(tagId);
}

const activePreset = computed(() => PRESETS[form.client_type]);
const isBlackhole = computed(() => Boolean(activePreset.value.isBlackhole));
const showUsername = computed(() => {
  if (isBlackhole.value) return false;
  if (form.client_type === 'qbittorrent') return qbitAuthMode.value === 'login';
  return activePreset.value.needsUser;
});
const activeSecretLabel = computed(() => {
  if (form.client_type === 'qbittorrent' && qbitAuthMode.value === 'api_key') {
    return 'API Key';
  }
  return activePreset.value.secretLabel || 'Password / API Key';
});

function selectClientType(kind: DownloadClientType): void {
  if (props.editing) return;
  const prevPreset = PRESETS[form.client_type];
  const nextPreset = PRESETS[kind];
  form.client_type = kind;
  if (!form.name.trim() || form.name === prevPreset.label) {
    form.name = nextPreset.label;
  }
  if (!form.base_url.trim() || form.base_url === prevPreset.defaultUrl) {
    form.base_url = nextPreset.defaultUrl;
  }
  if (!form.username.trim() || form.username === prevPreset.defaultUser) {
    form.username = nextPreset.defaultUser;
  }
  if (!nextPreset.supportsRelocate && !nextPreset.isBlackhole) {
    form.seed_relocate_path = '';
  }
  showBlackholeBrowser.value = false;
  showRelocateBrowser.value = false;
  testNotice.value = '';
  error.value = '';
}

watch(
  () => [props.open, props.editing, props.initialType] as const,
  ([isOpen, c, initType]) => {
    if (!isOpen) return;
    error.value = '';
    testNotice.value = '';
    showBlackholeBrowser.value = false;
    showRelocateBrowser.value = false;
    if (c) {
      form.name = c.name;
      form.client_type = c.client_type;
      form.base_url = c.base_url;
      form.username = c.username ?? '';
      form.secret = '';
      form.category_movies = c.category_movies;
      form.category_tv = c.category_tv;
      form.category_anime = c.category_anime;
      form.priority = c.priority;
      form.enabled = c.enabled;
      form.remove_completed = c.remove_completed;
      form.remove_failed = c.remove_failed;
      form.add_paused = c.add_paused;
      form.ignore_tls_errors = c.ignore_tls_errors;
      form.seed_relocate_path = c.seed_relocate_path ?? '';
      const opts = c.options;
      form.post_import_category = opts?.post_import_category ?? '';
      form.qbit_sequential_download = Boolean(opts?.qbit_sequential_download);
      form.qbit_first_last_piece_prio = Boolean(opts?.qbit_first_last_piece_prio);
      form.qbit_force_start = Boolean(opts?.qbit_force_start);
      form.qbit_content_layout = opts?.qbit_content_layout ?? '';
      form.qbit_tags_text = (opts?.qbit_tags ?? []).join(', ');
      form.usenet_recent_priority = opts?.usenet_recent_priority ?? 'default';
      form.usenet_older_priority = opts?.usenet_older_priority ?? 'default';
      form.usenet_recent_age_days = opts?.usenet_recent_age_days ?? 14;
      form.tag_ids = (c.tag_ids ?? []).map((id) => String(id));
      qbitAuthMode.value = c.client_type === 'qbittorrent' && !c.username ? 'api_key' : 'login';
      categoriesOpen.value = false;
      advancedOpen.value = Boolean(
        c.seed_relocate_path ||
          c.add_paused ||
          c.ignore_tls_errors ||
          opts?.post_import_category ||
          opts?.qbit_sequential_download ||
          opts?.qbit_first_last_piece_prio ||
          opts?.qbit_force_start ||
          opts?.qbit_content_layout ||
          (opts?.qbit_tags?.length ?? 0) > 0 ||
          (opts?.usenet_recent_priority && opts.usenet_recent_priority !== 'default') ||
          (opts?.usenet_older_priority && opts.usenet_older_priority !== 'default'),
      );
    } else {
      const kind = initType ?? 'qbittorrent';
      const preset = PRESETS[kind];
      form.name = preset.label;
      form.client_type = kind;
      form.base_url = preset.defaultUrl;
      form.username = preset.defaultUser;
      form.secret = '';
      form.category_movies = 'movies';
      form.category_tv = 'tv';
      form.category_anime = 'anime';
      form.priority = 1;
      form.enabled = true;
      form.remove_completed = true;
      form.remove_failed = true;
      form.add_paused = false;
      form.ignore_tls_errors = false;
      form.seed_relocate_path = '';
      form.post_import_category = '';
      form.qbit_sequential_download = false;
      form.qbit_first_last_piece_prio = false;
      form.qbit_force_start = false;
      form.qbit_content_layout = '';
      form.qbit_tags_text = '';
      form.usenet_recent_priority = 'default';
      form.usenet_older_priority = 'default';
      form.usenet_recent_age_days = 14;
      form.tag_ids = [];
      qbitAuthMode.value = 'login';
      categoriesOpen.value = false;
      advancedOpen.value = false;
    }
  },
  { immediate: true },
);

async function runTest(): Promise<void> {
  if (!form.base_url.trim()) {
    error.value = isBlackhole.value ? 'Watch folder path is required.' : 'Base URL is required.';
    return;
  }
  testing.value = true;
  error.value = '';
  testNotice.value = '';
  try {
    const res = await testDownloadClientConfig({
      id: props.editing ? props.editing.id : null,
      client_type: form.client_type,
      base_url: form.base_url.trim(),
      username: showUsername.value ? form.username.trim() || null : null,
      secret: activePreset.value.needsSecret ? form.secret.trim() || null : null,
      ignore_tls_errors: form.ignore_tls_errors,
    });
    if (res.ok) {
      testNotice.value = `Connected (${res.version || 'OK'})${res.message ? ` — ${res.message}` : ''}`;
    } else {
      error.value = res.message || 'Connection test failed.';
    }
  } catch (err) {
    error.value = err instanceof ApiClientError ? err.message : 'Connection test failed.';
  } finally {
    testing.value = false;
  }
}

async function submit(): Promise<void> {
  if (!form.name.trim() || !form.base_url.trim()) {
    error.value = 'Name and Base URL / Path are required.';
    return;
  }
  saving.value = true;
  error.value = '';
  try {
    const body = {
      name: form.name.trim(),
      client_type: form.client_type,
      base_url: form.base_url.trim(),
      username: showUsername.value ? form.username.trim() || null : null,
      secret: activePreset.value.needsSecret ? form.secret.trim() || null : null,
      category_movies: form.category_movies.trim() || 'movies',
      category_tv: form.category_tv.trim() || 'tv',
      category_anime: form.category_anime.trim() || 'anime',
      priority: toFiniteInt(form.priority, 1, { min: 1, max: 100 }),
      enabled: form.enabled,
      remove_completed: form.remove_completed,
      remove_failed: form.remove_failed,
      add_paused: form.add_paused,
      ignore_tls_errors: form.ignore_tls_errors,
      seed_relocate_path:
        activePreset.value.supportsRelocate || isBlackhole.value
          ? form.seed_relocate_path.trim() || null
          : null,
      options: {
        post_import_category:
          form.client_type === 'qbittorrent' ? form.post_import_category.trim() || null : null,
        qbit_sequential_download:
          form.client_type === 'qbittorrent' ? form.qbit_sequential_download : false,
        qbit_first_last_piece_prio:
          form.client_type === 'qbittorrent' ? form.qbit_first_last_piece_prio : false,
        qbit_force_start:
          form.client_type === 'qbittorrent' ? form.qbit_force_start : false,
        qbit_content_layout:
          form.client_type === 'qbittorrent' && form.qbit_content_layout
            ? form.qbit_content_layout
            : null,
        qbit_tags:
          form.client_type === 'qbittorrent'
            ? form.qbit_tags_text
                .split(',')
                .map((s) => s.trim())
                .filter(Boolean)
            : [],
        usenet_recent_priority:
          form.client_type === 'sabnzbd' || form.client_type === 'nzbget'
            ? form.usenet_recent_priority
            : 'default',
        usenet_older_priority:
          form.client_type === 'sabnzbd' || form.client_type === 'nzbget'
            ? form.usenet_older_priority
            : 'default',
        usenet_recent_age_days:
          form.client_type === 'sabnzbd' || form.client_type === 'nzbget'
            ? toFiniteInt(form.usenet_recent_age_days, 14, { min: 1, max: 3650 })
            : null,
      },
      tag_ids: form.tag_ids,
    };
    const saved = props.editing
      ? await updateDownloadClient(String(props.editing.id), body)
      : await createDownloadClient(body);
    emit('saved', saved);
    emit('close');
  } catch (err) {
    error.value = err instanceof ApiClientError ? err.message : 'Failed to save download client.';
  } finally {
    saving.value = false;
  }
}
</script>

<template>
  <ArchitecturalModal
    :open="open"
    :title="editing ? `Edit ${editing.name}` : 'Add Download Client'"
    size="lg"
    :busy="saving"
    @close="emit('close')"
  >
    <form class="space-y-4" @submit.prevent="submit">
      <!-- Client Type Preset Picker (Create Mode) -->
      <div v-if="!editing" class="space-y-2 rounded-ui border border-border bg-obi/50 p-3">
        <div class="space-y-1.5">
          <span class="micro-label block">Torrent Clients</span>
          <div class="flex flex-wrap gap-1.5">
            <button
              v-for="k in TORRENT_KINDS"
              :key="k"
              type="button"
              class="px-2.5 py-1.5 rounded-ui border text-xs font-medium cursor-pointer transition-colors"
              :class="
                form.client_type === k
                  ? 'border-accent bg-accent text-accent-fg font-semibold'
                  : 'border-border bg-bg text-muted hover:text-fg'
              "
              @click="selectClientType(k)"
            >
              {{ PRESETS[k].label }}
            </button>
          </div>
        </div>
        <div class="space-y-1.5">
          <span class="micro-label block">Usenet Clients</span>
          <div class="flex flex-wrap gap-1.5">
            <button
              v-for="k in USENET_KINDS"
              :key="k"
              type="button"
              class="px-2.5 py-1.5 rounded-ui border text-xs font-medium cursor-pointer transition-colors"
              :class="
                form.client_type === k
                  ? 'border-accent bg-accent text-accent-fg font-semibold'
                  : 'border-border bg-bg text-muted hover:text-fg'
              "
              @click="selectClientType(k)"
            >
              {{ PRESETS[k].label }}
            </button>
          </div>
        </div>
      </div>

      <!-- Core Name & URL / Path -->
      <div class="grid grid-cols-1 sm:grid-cols-2 gap-3">
        <label class="block space-y-1">
          <span class="micro-label">Name</span>
          <input v-model="form.name" type="text" class="field text-base sm:text-sm" required />
        </label>
        <label class="block space-y-1">
          <span class="micro-label">Priority (1 = highest)</span>
          <input v-model.number="form.priority" type="number" min="1" max="100" class="field font-mono text-base sm:text-sm" />
        </label>
      </div>

      <!-- Primary Enabled Toggle -->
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
            {{ form.enabled ? 'Client Enabled' : 'Client Disabled' }}
          </div>
          <div class="text-[11px] text-muted">
            {{
              form.enabled
                ? 'Marquee can route grabs and poll active downloads on this client.'
                : 'Paused — Marquee will skip polling this client and skip indexers for this protocol if no other client is enabled.'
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

      <div class="space-y-1.5">
        <span class="micro-label block">{{ isBlackhole ? 'Watch Folder Path' : 'Base URL' }}</span>
        <div class="flex gap-2">
          <input
            v-model="form.base_url" aria-label="Download client base URL"
            :type="isBlackhole ? 'text' : 'url'"
            class="field flex-1 font-mono text-base sm:text-sm"
            :placeholder="activePreset.defaultUrl"
            required
          />
          <button
            v-if="isBlackhole"
            type="button"
            class="btn btn-sm shrink-0"
            @click="showBlackholeBrowser = !showBlackholeBrowser"
          >
            <FolderSearch class="h-3.5 w-3.5" />
            <span>Browse</span>
          </button>
        </div>
        <FolderBrowser
          v-if="isBlackhole && showBlackholeBrowser"
          :initial-path="form.base_url || '/'"
          @select="(p) => { form.base_url = p; showBlackholeBrowser = false; }"
          @cancel="showBlackholeBrowser = false"
        />
      </div>

      <!-- qBittorrent Auth Mode -->
      <div v-if="form.client_type === 'qbittorrent'" class="flex items-center gap-2 text-xs">
        <span class="micro-label">Auth Mode:</span>
        <button
          type="button"
          class="px-2.5 py-1 rounded-ui border font-mono text-[11px] cursor-pointer"
          :class="qbitAuthMode === 'login' ? 'border-accent bg-accent text-accent-fg' : 'border-border bg-bg text-muted'"
          @click="qbitAuthMode = 'login'"
        >
          Username &amp; Password
        </button>
        <button
          type="button"
          class="px-2.5 py-1 rounded-ui border font-mono text-[11px] cursor-pointer"
          :class="qbitAuthMode === 'api_key' ? 'border-accent bg-accent text-accent-fg' : 'border-border bg-bg text-muted'"
          @click="qbitAuthMode = 'api_key'"
        >
          API Key / Token
        </button>
      </div>

      <!-- Credentials -->
      <div v-if="!isBlackhole" class="grid grid-cols-1 sm:grid-cols-2 gap-3">
        <label v-if="showUsername" class="block space-y-1">
          <span class="micro-label">Username</span>
          <input v-model="form.username" type="text" autocomplete="off" class="field text-base sm:text-sm" />
        </label>
        <label v-if="activePreset.needsSecret" class="block space-y-1" :class="showUsername ? '' : 'sm:col-span-2'">
          <span class="micro-label">
            {{ activeSecretLabel }} {{ editing?.has_secret ? '(leave blank to keep)' : '' }}
          </span>
          <input v-model="form.secret" type="password" class="field font-mono text-base sm:text-sm" autocomplete="new-password" />
        </label>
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
          {{ tags.length > 0 ? 'Leave empty for a general-purpose client, or select tags to route matching titles here.' : 'No tags configured yet. Create tags in Settings → Libraries → Tags to route downloads by tag.' }}
        </p>
      </div>

      <!-- Collapsible Categories -->
      <div class="rounded-ui border border-border overflow-hidden">
        <button
          type="button"
          class="flex w-full items-center justify-between bg-obi/60 px-3 py-2 text-left text-xs cursor-pointer"
          @click="categoriesOpen = !categoriesOpen"
        >
          <div>
            <span class="font-semibold text-fg">Categories</span>
            <span class="ml-2 font-mono text-[11px] text-muted">
              {{ form.category_movies }} · {{ form.category_tv }} · {{ form.category_anime }}
            </span>
          </div>
          <ChevronDown v-if="categoriesOpen" class="h-4 w-4 text-muted" />
          <ChevronRight v-else class="h-4 w-4 text-muted" />
        </button>
        <div v-if="categoriesOpen" class="grid grid-cols-1 sm:grid-cols-3 gap-2.5 border-t border-border p-3 bg-bg">
          <label class="block space-y-1">
            <span class="micro-label">Movies Category</span>
            <input v-model="form.category_movies" type="text" class="field font-mono text-base sm:text-xs" />
          </label>
          <label class="block space-y-1">
            <span class="micro-label">TV Category</span>
            <input v-model="form.category_tv" type="text" class="field font-mono text-base sm:text-xs" />
          </label>
          <label class="block space-y-1">
            <span class="micro-label">Anime Category</span>
            <input v-model="form.category_anime" type="text" class="field font-mono text-base sm:text-xs" />
          </label>
        </div>
      </div>

      <!-- Collapsible Advanced Behavior -->
      <div class="rounded-ui border border-border overflow-hidden">
        <button
          type="button"
          class="flex w-full items-center justify-between bg-obi/60 px-3 py-2 text-left text-xs cursor-pointer"
          @click="advancedOpen = !advancedOpen"
        >
          <div>
            <span class="font-semibold text-fg">Advanced Behavior &amp; Seeding</span>
            <span class="ml-2 font-mono text-[11px] text-muted">
              {{ form.add_paused ? 'Add Paused' : 'Auto-Start' }}{{ form.ignore_tls_errors ? ' · Self-Signed TLS' : '' }}
            </span>
          </div>
          <ChevronDown v-if="advancedOpen" class="h-4 w-4 text-muted" />
          <ChevronRight v-else class="h-4 w-4 text-muted" />
        </button>
        <div v-if="advancedOpen" class="space-y-3 border-t border-border p-3 bg-bg">
          <div class="flex flex-wrap gap-4">
            <label class="inline-flex items-center gap-2 text-xs text-fg cursor-pointer">
              <input v-model="form.remove_completed" type="checkbox" class="accent-[var(--accent)]" />
              <span>Remove Completed</span>
            </label>
            <label class="inline-flex items-center gap-2 text-xs text-fg cursor-pointer">
              <input v-model="form.remove_failed" type="checkbox" class="accent-[var(--accent)]" />
              <span>Remove Failed</span>
            </label>
            <label class="inline-flex items-center gap-2 text-xs text-fg cursor-pointer">
              <input v-model="form.add_paused" type="checkbox" class="accent-[var(--accent)]" />
              <span>Add Paused</span>
            </label>
            <label v-if="!isBlackhole" class="inline-flex items-center gap-2 text-xs text-fg cursor-pointer">
              <input v-model="form.ignore_tls_errors" type="checkbox" class="accent-[var(--accent)]" />
              <span>Ignore Self-Signed TLS</span>
            </label>
          </div>

          <div v-if="isBlackhole" class="space-y-1.5">
            <span class="micro-label block">Completed Downloads Folder (optional)</span>
            <div class="flex gap-2">
              <input
                v-model="form.seed_relocate_path"
                type="text"
                placeholder="/downloads/blackhole/completed"
                aria-label="Blackhole completed downloads folder"
                class="field flex-1 font-mono text-base sm:text-xs"
              />
              <button
                type="button"
                class="btn btn-sm shrink-0"
                @click="showRelocateBrowser = !showRelocateBrowser"
              >
                <FolderSearch class="h-3.5 w-3.5" />
                <span>Browse</span>
              </button>
            </div>
            <p class="text-[11px] text-muted">
              Local folder on the Marquee host where completed Blackhole downloads appear for import.
            </p>
            <FolderBrowser
              v-if="showRelocateBrowser"
              :initial-path="form.seed_relocate_path || '/'"
              @select="(p) => { form.seed_relocate_path = p; showRelocateBrowser = false; }"
              @cancel="showRelocateBrowser = false"
            />
          </div>

          <div v-else-if="activePreset.supportsRelocate" class="space-y-1.5">
            <span class="micro-label block">Seed Relocate Path — Remote Client Path (optional)</span>
            <input
              v-model="form.seed_relocate_path"
              type="text"
              aria-label="Seed relocate path template" placeholder="/data/torrents/seeding/{category}"
              class="field w-full font-mono text-base sm:text-xs"
            />
            <p class="text-[11px] text-muted leading-relaxed">
              Path as seen by the download client (supports <code class="font-mono">{category}</code>).
              Only use this when moving completed torrents from a separate cache pool onto your media
              array before hardlinking. Leave blank on Unraid unified <code class="font-mono">/mnt/user/data</code>
              shares (use Unraid Mover instead) or when using your client's native incomplete→complete folder.
              <template v-if="form.client_type === 'qbittorrent'">
                Marquee automatically disables Auto-TMM on relocated torrents before moving.
              </template>
            </p>
          </div>

          <DownloadClientAdvancedOptions
            v-model:qbit-sequential-download="form.qbit_sequential_download"
            v-model:qbit-first-last-piece-prio="form.qbit_first_last_piece_prio"
            v-model:qbit-force-start="form.qbit_force_start"
            v-model:qbit-content-layout="form.qbit_content_layout"
            v-model:qbit-tags-text="form.qbit_tags_text"
            v-model:post-import-category="form.post_import_category"
            v-model:usenet-recent-priority="form.usenet_recent_priority"
            v-model:usenet-older-priority="form.usenet_older_priority"
            v-model:usenet-recent-age-days="form.usenet_recent_age_days"
            :client-type="form.client_type"
          />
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
      <button type="button" class="btn" :disabled="saving || testing" @click="runTest">
        <Loader2 v-if="testing" class="h-3.5 w-3.5 animate-spin" />
        <FlaskConical v-else class="h-3.5 w-3.5" />
        <span>Test Connection</span>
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
