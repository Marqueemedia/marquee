<script setup lang="ts">
/**
 * Known bad release groups feed configuration and sync card.
 */
import { Loader2, RefreshCw, ShieldAlert } from 'lucide-vue-next';
import { onMounted, ref } from 'vue';
import {
  getBadGroupsFeed,
  refreshBadGroupsFeed,
  updateBadGroupsFeed,
  type BadGroupsFeed,
} from '@/api/quality';
import { ApiClientError } from '@/lib/api';
import { formatRelative } from '@/lib/format';

const props = withDefaults(
  defineProps<{
    variant?: 'card' | 'inline';
  }>(),
  { variant: 'card' },
);

const enabled = defineModel<boolean>('enabled', { default: true });

const emit = defineEmits<{
  dirty: [];
  synced: [];
  notify: [message: string];
  error: [message: string];
}>();

const feed = ref<BadGroupsFeed | null>(
  props.variant === 'inline'
    ? {
        source: 'trash',
        custom_url: null,
        groups: [],
        last_synced_at: null,
        last_error: null,
      }
    : null,
);
const source = ref<'trash' | 'dictionarry' | 'both' | 'custom'>('trash');
const customUrl = ref('');
const saving = ref(false);
const refreshing = ref(false);
const showList = ref(false);

async function load(): Promise<void> {
  try {
    const data = await getBadGroupsFeed();
    feed.value = data;
    source.value =
      data.source === 'dictionarry' || data.source === 'both' || data.source === 'custom'
        ? data.source
        : 'trash';
    customUrl.value = data.custom_url ?? '';
  } catch {
    // Non-fatal
  }
}

async function saveAndSync(): Promise<void> {
  saving.value = true;
  if (props.variant === 'inline') refreshing.value = true;
  try {
    const updated = await updateBadGroupsFeed({
      source: source.value,
      custom_url: source.value === 'custom' ? customUrl.value.trim() || null : null,
      refresh: true,
    });
    feed.value = updated;
    if (updated.last_error) emit('error', `Blocklist sync warning: ${updated.last_error}`);
    else emit('notify', `Synced ${updated.groups?.length ?? 0} community bad release groups.`);
    emit('synced');
  } catch (err) {
    emit('error', err instanceof ApiClientError ? err.message : 'Failed to update bad-groups feed.');
  } finally {
    saving.value = false;
    refreshing.value = false;
  }
}

async function onInlineSourceChange(): Promise<void> {
  if (source.value === 'custom' && !customUrl.value.trim()) return;
  await saveAndSync();
}

async function refreshNow(): Promise<void> {
  refreshing.value = true;
  try {
    const updated = await refreshBadGroupsFeed();
    feed.value = updated;
    if (updated.last_error) emit('error', `Blocklist sync warning: ${updated.last_error}`);
    else emit('notify', `Refreshed ${updated.groups?.length ?? 0} community bad release groups.`);
    emit('synced');
  } catch (err) {
    emit('error', err instanceof ApiClientError ? err.message : 'Failed to refresh bad-groups feed.');
  } finally {
    refreshing.value = false;
  }
}

onMounted(() => void load());
</script>

<template>
  <!-- Inline variant for SimpleModeEditor Step 4 -->
  <div v-if="variant === 'inline' && feed" class="rounded-ui border border-border bg-obi/40 p-3 space-y-2.5">
    <label class="flex items-start gap-2.5 cursor-pointer">
      <input
        v-model="enabled"
        type="checkbox"
        class="mt-0.5 accent-[var(--accent)]"
        @change="emit('dirty')"
      />
      <div class="min-w-0 flex-1">
        <div class="flex flex-wrap items-center gap-2">
          <span class="text-xs font-semibold text-fg">Auto-block known low-quality groups</span>
          <span class="chip text-[10px]">
            <ShieldAlert class="h-3 w-3" />
            {{ feed.groups?.length ?? 0 }} active
          </span>
          <span class="chip text-info text-[10px]">GLOBAL · SAVES IMMEDIATELY</span>
        </div>
        <p class="text-[11px] text-muted mt-0.5">
          Automatically blocks re-encoders &amp; known bad groups (YTS, MeGusta, EVO…) using a synced community list.
        </p>
      </div>
    </label>

    <div class="flex flex-col sm:flex-row gap-2">
      <select
        v-model="source"
        aria-label="Community bad release groups source"
        class="field flex-1 text-base sm:text-xs"
        :disabled="refreshing"
        @change="onInlineSourceChange"
      >
        <option value="trash">TRaSH Guides (LQ + Bad Dual Groups)</option>
        <option value="dictionarry">Dictionarry / Profilarr Banned Groups</option>
        <option value="both">Both (TRaSH + Dictionarry Combined)</option>
        <option value="custom">Custom Raw URL</option>
      </select>
      <button
        type="button"
        class="btn btn-sm shrink-0"
        :disabled="refreshing"
        @click="refreshNow"
      >
        <RefreshCw class="h-3.5 w-3.5" :class="{ 'animate-spin': refreshing }" />
        <span>Refresh Now</span>
      </button>
    </div>

    <div v-if="source === 'custom'" class="flex flex-col sm:flex-row gap-2">
      <input
        v-model="customUrl"
        type="url"
        aria-label="Custom bad groups feed URL"
        placeholder="https://raw.githubusercontent.com/.../groups.txt"
        class="field flex-1 font-mono text-base sm:text-xs"
      />
      <button
        type="button"
        class="btn btn-sm btn-primary shrink-0"
        :disabled="refreshing || !customUrl.trim()"
        @click="saveAndSync"
      >
        Save &amp; Sync
      </button>
    </div>

    <div class="flex flex-wrap items-center justify-between gap-2 text-[11px] text-muted">
      <span>
        {{
          feed.last_synced_at
            ? `Last synced ${formatRelative(feed.last_synced_at)}`
            : 'Using built-in seed until first sync'
        }}
      </span>
      <span v-if="feed.last_error" class="text-err">
        {{ feed.last_error }}
      </span>
    </div>
  </div>

  <!-- Standalone Card variant for CommunitySyncTab -->
  <div v-else-if="variant === 'card' && feed" class="plate">
    <div class="plate-header flex-wrap gap-2">
      <div class="flex items-center gap-2">
        <ShieldAlert class="h-3.5 w-3.5 text-accent" />
        <span class="micro-label">COMMUNITY BAD RELEASE GROUPS FEED</span>
        <span class="chip font-mono text-[10px]">{{ feed.groups?.length ?? 0 }} groups</span>
      </div>
      <div class="flex items-center gap-1.5">
        <button type="button" class="btn btn-sm" @click="showList = !showList">
          {{ showList ? 'Hide List' : 'View Active Groups' }}
        </button>
        <button type="button" class="btn btn-sm" :disabled="refreshing" @click="refreshNow">
          <RefreshCw class="h-3.5 w-3.5" :class="{ 'animate-spin': refreshing }" />
          <span>Refresh Now</span>
        </button>
      </div>
    </div>
    <div class="plate-body space-y-3 text-xs">
      <p class="text-muted">
        Feeds the "Auto-block known low-quality groups" toggle in Simple Lifecycle Mode across both live acquisition and the simulator.
      </p>
      <div class="flex flex-col sm:flex-row gap-2">
        <select v-model="source" aria-label="Bad groups feed source" class="field flex-1 text-base sm:text-xs">
          <option value="trash">TRaSH Guides (LQ + Bad Dual Groups)</option>
          <option value="dictionarry">Dictionarry / Profilarr Banned Groups</option>
          <option value="both">Both (TRaSH + Dictionarry Combined)</option>
          <option value="custom">Custom Raw URL</option>
        </select>
        <input
          v-if="source === 'custom'"
          v-model="customUrl"
          type="url"
          aria-label="Custom bad groups feed URL"
          placeholder="https://raw.githubusercontent.com/.../groups.txt"
          class="field flex-1 font-mono text-base sm:text-xs"
        />
        <button
          type="button"
          class="btn btn-sm btn-primary shrink-0"
          :disabled="saving || (source === 'custom' && !customUrl.trim())"
          @click="saveAndSync"
        >
          <Loader2 v-if="saving" class="h-3.5 w-3.5 animate-spin" />
          <span>Save &amp; Sync</span>
        </button>
      </div>

      <div class="flex flex-wrap items-center justify-between gap-2 text-[11px] text-muted">
        <span>
          {{
            feed.last_synced_at
              ? `Last synced ${formatRelative(feed.last_synced_at)}`
              : 'Using built-in seed until first sync'
          }}
        </span>
        <span v-if="feed.last_error" class="text-err">{{ feed.last_error }}</span>
      </div>

      <div v-if="showList" class="flex flex-wrap gap-1.5 rounded-ui border border-border bg-bg p-3 max-h-48 overflow-y-auto">
        <span v-for="g in feed.groups ?? []" :key="g" class="chip font-mono text-[10px]">
          {{ g }}
        </span>
      </div>
    </div>
  </div>
</template>
