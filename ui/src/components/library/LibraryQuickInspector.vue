<script setup lang="ts">
import { computed, ref, watch } from 'vue';
import { RouterLink } from 'vue-router';
import {
  ArrowUpRight,
  Eye,
  EyeOff,
  HardDrive,
  Loader2,
  RefreshCw,
  Search,
} from 'lucide-vue-next';
import SignalChainCard from '@/components/primitives/SignalChainCard.vue';
import SlideOverInspector from '@/components/primitives/SlideOverInspector.vue';
import type { LifecycleTone } from '@/components/primitives/types';
import { automaticSearch } from '@/api/acquisition';
import type { BrowseTargetCardResponse } from '@/api/libraries';
import { getMedia, rescanMedia, type MediaItemDetailResponse } from '@/api/media';
import { getTarget, updateTarget, type VersionTargetDetailResponse } from '@/api/targets';
import { ApiClientError } from '@/lib/api';
import { formatBytes } from '@/lib/format';
import { useAuthStore } from '@/stores/auth';
import { useShellStore } from '@/stores/shell';

const props = withDefaults(
  defineProps<{
    open: boolean;
    card: BrowseTargetCardResponse | null;
    mode?: 'docked' | 'overlay';
    profileNames?: Record<string, string>;
  }>(),
  { mode: 'docked', profileNames: () => ({}) },
);

const emit = defineEmits<{
  close: [];
  updated: [];
}>();

const auth = useAuthStore();
const shell = useShellStore();
const loading = ref(false);
const media = ref<MediaItemDetailResponse | null>(null);
const target = ref<VersionTargetDetailResponse | null>(null);
const actionFeedback = ref('');
const actionError = ref('');
const busy = ref(false);

const canManage = computed(() => auth.hasPermission('library.manage'));
const canGrab = computed(() => auth.hasPermission('queue.manage'));

const searchDisabledReason = computed(() => {
  if (!canGrab.value) return 'Requires queue.manage permission';
  const profileId = target.value?.summary.quality_profile_id ?? props.card?.quality_profile_id;
  if (!profileId) return 'Assign a quality profile to use Auto Search';
  return undefined;
});

function targetTone(c: BrowseTargetCardResponse): LifecycleTone {
  if (!c.monitored) return 'muted';
  if (c.cutoff_met) return 'ok';
  if (c.file_count > 0) return 'warn';
  return 'err';
}

function targetStatusLabel(c: BrowseTargetCardResponse): string {
  if (!c.monitored) return 'Unmonitored';
  if (c.cutoff_met) return 'Cutoff Met';
  if (c.file_count > 0) return 'Upgrade Wanted';
  return 'Missing';
}

const cardLibraryName = computed(() => {
  if (!props.card) return null;
  return shell.libraries.find((l) => String(l.id) === String(props.card?.library_id))?.name ?? null;
});

const primaryFile = computed(() => target.value?.files?.[0] ?? null);

const specsLine = computed(() => {
  const f = primaryFile.value;
  if (!f) return null;
  const parts = [f.resolution, f.hdr_format, f.video_codec, f.audio_codec, f.audio_channels].filter(
    (p): p is string => Boolean(p),
  );
  return parts.length ? parts.join(' · ') : null;
});

async function loadDetails(): Promise<void> {
  if (!props.card || !props.open) return;
  loading.value = true;
  actionFeedback.value = '';
  actionError.value = '';
  try {
    const [m, t] = await Promise.all([
      getMedia(String(props.card.media_item_id)),
      getTarget(String(props.card.version_target_id)),
    ]);
    media.value = m;
    target.value = t;
  } catch (err) {
    actionError.value =
      err instanceof ApiClientError ? err.message : 'Unable to load title details.';
  } finally {
    loading.value = false;
  }
}

async function toggleMonitor(): Promise<void> {
  if (!props.card || !canManage.value) return;
  busy.value = true;
  actionError.value = '';
  actionFeedback.value = '';
  try {
    const next = !(target.value?.summary.monitored ?? props.card.monitored);
    target.value = await updateTarget(String(props.card.version_target_id), { monitored: next });
    actionFeedback.value = next ? 'Monitoring enabled.' : 'Monitoring disabled.';
    emit('updated');
  } catch (err) {
    actionError.value = err instanceof ApiClientError ? err.message : 'Failed to update monitoring.';
  } finally {
    busy.value = false;
  }
}

async function triggerRescan(): Promise<void> {
  if (!props.card || !canManage.value) return;
  busy.value = true;
  actionError.value = '';
  actionFeedback.value = '';
  try {
    await rescanMedia(String(props.card.media_item_id));
    actionFeedback.value = 'Disk rescan job queued.';
  } catch (err) {
    actionError.value = err instanceof ApiClientError ? err.message : 'Failed to queue rescan.';
  } finally {
    busy.value = false;
  }
}

async function triggerSearch(): Promise<void> {
  if (!props.card || !canManage.value || searchDisabledReason.value) return;
  busy.value = true;
  actionError.value = '';
  actionFeedback.value = '';
  try {
    const res = await automaticSearch({
      version_target_id: String(props.card.version_target_id),
    });
    const accepted = res.releases.filter((r) => r.accepted).length;
    const grabbed = res.grabbed ?? 0;
    const delayed = res.delayed ?? 0;
    const grabErrors = res.grab_errors ?? [];

    if (res.indexers_queried === 0) {
      actionError.value = 'No eligible indexers were queried.';
    } else if (grabErrors.length > 0 && grabbed === 0 && delayed === 0) {
      actionError.value = `Grab failed: ${grabErrors.join('; ')}`;
    } else {
      const parts = [
        `Searched ${res.indexers_queried} indexer(s): ${accepted} acceptable of ${res.releases.length}.`,
      ];
      if (grabbed > 0) parts.push(`Grabbed ${grabbed}.`);
      if (delayed > 0) parts.push(`Queued ${delayed} (delayed).`);
      if (grabErrors.length > 0) parts.push(`Warnings: ${grabErrors.join('; ')}.`);
      actionFeedback.value = parts.join(' ');
    }
  } catch (err) {
    actionError.value = err instanceof ApiClientError ? err.message : 'Automatic search failed.';
  } finally {
    busy.value = false;
  }
}

watch(
  () => [props.open, props.card?.version_target_id],
  () => {
    if (props.open && props.card) {
      void loadDetails();
    } else {
      media.value = null;
      target.value = null;
    }
  },
  { immediate: true },
);
</script>

<template>
  <SlideOverInspector
    :open="open && card !== null"
    :title="card?.title ?? 'Inspector'"
    :subtitle="card ? `${card.media_type.toUpperCase()}${card.year ? ` · ${card.year}` : ''}` : null"
    :mode="mode"
    @close="emit('close')"
  >
    <div v-if="card" class="space-y-4">
      <!-- Header Summary -->
      <div class="flex items-start gap-3">
        <img
          v-if="card.poster_url"
          :src="card.poster_url"
          :alt="card.title"
          loading="lazy"
          decoding="async"
          class="h-24 w-16 shrink-0 border border-border object-cover rounded-ui"
        />
        <div class="min-w-0 flex-1 space-y-1">
          <h4 class="text-sm font-semibold text-fg leading-snug break-words">
            {{ card.title }}
          </h4>
          <div class="font-mono text-[11px] text-muted tabular-nums">
            <span v-if="card.year">{{ card.year }} · </span>
            <span class="uppercase">{{ card.media_type }}</span>
            <span v-if="card.status"> · {{ card.status }}</span>
          </div>
          <p v-if="media?.overview" class="line-clamp-4 text-xs text-muted leading-relaxed">
            {{ media.overview }}
          </p>
        </div>
      </div>

      <div v-if="actionError" role="alert" class="alert alert-err text-xs text-err">
        {{ actionError }}
      </div>
      <div v-if="actionFeedback" class="border border-ok/40 bg-ok-soft px-3 py-2 text-xs text-ok rounded-ui">
        {{ actionFeedback }}
      </div>

      <!-- Signal-Chain Version Target -->
      <div class="space-y-1.5">
        <div class="micro-label">Version Target</div>
        <SignalChainCard
          :label="card.label || 'Default'"
          :library-name="cardLibraryName"
          :profile-name="card.quality_profile_id ? profileNames[String(card.quality_profile_id)] : null"
          :status="targetTone(card)"
          :status-label="targetStatusLabel(card)"
          :size-label="card.total_size_bytes > 0 ? formatBytes(card.total_size_bytes) : null"
          :specs="specsLine ?? (card.best_resolution ? [card.best_resolution, card.best_hdr].filter(Boolean).join(' · ') : null)"
          :release-group="primaryFile?.release_group ?? null"
          :cf-score="primaryFile?.custom_format_score ?? null"
          :monitored="target?.summary.monitored ?? card.monitored"
          size="sm"
        />
      </div>

      <!-- Episodic Progress -->
      <div
        v-if="card.media_type !== 'movie'"
        class="flex items-center justify-between border border-border bg-bg px-3 py-2 text-xs rounded-ui"
      >
        <span class="text-muted">Episodes</span>
        <span class="font-mono font-medium text-fg tabular-nums">
          {{ card.available_episode_count }} / {{ card.monitored_episode_count }} available
          <span v-if="card.missing_monitored_count > 0" class="text-err">
            ({{ card.missing_monitored_count }} missing)
          </span>
        </span>
      </div>

      <!-- Files on Disk -->
      <div class="space-y-1.5">
        <div class="flex items-center justify-between">
          <span class="micro-label">Files ({{ target?.files.length ?? card.file_count }})</span>
          <Loader2 v-if="loading" class="h-3.5 w-3.5 animate-spin text-muted" />
        </div>
        <div
          v-if="target && target.files.length > 0"
          class="divide-y divide-border border border-border bg-bg rounded-ui"
        >
          <div v-for="f in target.files.slice(0, 5)" :key="String(f.id)" class="p-2.5 space-y-1">
            <div class="break-all font-mono text-[11px] text-fg">
              {{ f.relative_path }}
            </div>
            <div class="flex flex-wrap items-center gap-2 font-mono text-[10px] text-muted tabular-nums">
              <span class="inline-flex items-center gap-1">
                <HardDrive class="h-3 w-3" />
                {{ formatBytes(f.size_bytes) }}
              </span>
              <span v-if="f.quality_tier">{{ f.quality_tier }}</span>
              <span v-if="f.custom_format_score !== 0">
                CF {{ f.custom_format_score > 0 ? `+${f.custom_format_score}` : f.custom_format_score }}
              </span>
            </div>
          </div>
          <div v-if="target.files.length > 5" class="px-2.5 py-1.5 font-mono text-[10px] text-muted">
            +{{ target.files.length - 5 }} more files — open full details to view all
          </div>
        </div>
        <div v-else-if="!loading" class="border border-border bg-bg p-3 text-xs text-muted rounded-ui">
          No media files tracked yet for this target.
        </div>
      </div>

      <!-- Quick Actions (RBAC-gated) -->
      <div v-if="canManage" class="grid grid-cols-3 gap-2">
        <button
          type="button"
          :disabled="busy"
          class="inline-flex h-9 items-center justify-center gap-1.5 border border-border bg-bg px-2 text-xs font-medium text-fg hover:border-border-strong rounded-ui cursor-pointer disabled:opacity-50"
          @click="toggleMonitor"
        >
          <EyeOff v-if="target?.summary.monitored ?? card.monitored" class="h-3.5 w-3.5 text-muted" />
          <Eye v-else class="h-3.5 w-3.5 text-muted" />
          {{ (target?.summary.monitored ?? card.monitored) ? 'Pause' : 'Monitor' }}
        </button>
        <button
          type="button"
          :disabled="busy || Boolean(searchDisabledReason)"
          :title="searchDisabledReason"
          class="inline-flex h-9 items-center justify-center gap-1.5 border border-border bg-bg px-2 text-xs font-medium text-fg hover:border-border-strong rounded-ui cursor-pointer disabled:opacity-50 disabled:cursor-not-allowed"
          @click="triggerSearch"
        >
          <Search class="h-3.5 w-3.5 text-muted" />
          Search
        </button>
        <button
          type="button"
          :disabled="busy"
          class="inline-flex h-9 items-center justify-center gap-1.5 border border-border bg-bg px-2 text-xs font-medium text-fg hover:border-border-strong rounded-ui cursor-pointer disabled:opacity-50"
          @click="triggerRescan"
        >
          <RefreshCw class="h-3.5 w-3.5 text-muted" />
          Rescan
        </button>
      </div>
    </div>

    <template #footer>
      <RouterLink
        v-if="card"
        :to="`/media/${card.media_item_id}?target=${card.version_target_id}`"
        class="inline-flex h-9 w-full items-center justify-center gap-1.5 bg-accent px-4 text-xs font-semibold text-accent-fg rounded-ui"
      >
        Open Full Details
        <ArrowUpRight class="h-3.5 w-3.5" />
      </RouterLink>
    </template>
  </SlideOverInspector>
</template>
