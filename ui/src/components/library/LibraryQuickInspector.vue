<script setup lang="ts">
/**
 * Slide-over quick-inspector drawer for a selected library title.
 *
 * Displays metadata summary, version targets, and quick monitoring/search actions without
 * leaving the Library view; mutations require caller-gated write permissions.
 */
import { computed, onUnmounted, ref, watch } from 'vue';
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
import type { QualityProfileResponse } from '@/api/quality';
import { getTarget, updateTarget, type VersionTargetDetailResponse } from '@/api/targets';
import { ApiClientError } from '@/lib/api';
import { formatBytes } from '@/lib/format';
import { targetHasUpgradeableEpisode } from '@/lib/targetPresentation';
import { useAuthStore } from '@/stores/auth';
import { useJobsStore } from '@/stores/jobs';
import { mediaPosterUrl } from '@/lib/artwork';
import { useShellStore } from '@/stores/shell';

const props = withDefaults(
  defineProps<{
    open: boolean;
    card: BrowseTargetCardResponse | null;
    mode?: 'docked' | 'overlay';
    profileNames?: Record<string, string>;
    profiles?: QualityProfileResponse[];
  }>(),
  { mode: 'docked', profileNames: () => ({}), profiles: () => [] },
);

const emit = defineEmits<{
  close: [];
  updated: [];
}>();

const auth = useAuthStore();
const jobsStore = useJobsStore();
const shell = useShellStore();
const loading = ref(false);
const media = ref<MediaItemDetailResponse | null>(null);
const target = ref<VersionTargetDetailResponse | null>(null);
const actionFeedback = ref('');
const actionError = ref('');
const busyAction = ref<'monitor' | 'search' | 'rescan' | null>(null);
const busy = computed(() => busyAction.value !== null);

let loadSeq = 0;
let activeAbort: AbortController | null = null;

function cancelInFlight(): void {
  if (activeAbort) {
    activeAbort.abort();
    activeAbort = null;
  }
}

const canManage = computed(() => auth.hasPermission('library.manage'));
const canGrab = computed(() => auth.hasPermission('queue.manage'));

const matchedTargetSummary = computed(() => {
  if (!props.card || !target.value) return null;
  return String(target.value.summary.id) === String(props.card.version_target_id)
    ? target.value.summary
    : null;
});

const liveStats = computed(() => {
  const c = props.card;
  if (!c) return null;
  const s = matchedTargetSummary.value;
  return {
    label: s?.label ?? c.label,
    quality_profile_id:
      s && 'quality_profile_id' in s ? s.quality_profile_id : c.quality_profile_id,
    monitored: s?.monitored ?? c.monitored,
    cutoff_met: s?.cutoff_met ?? c.cutoff_met,
    file_count: s?.file_count ?? c.file_count,
    total_size_bytes: s?.total_size_bytes ?? c.total_size_bytes,
    best_resolution: s && 'best_resolution' in s ? s.best_resolution : c.best_resolution,
    best_hdr: s && 'best_hdr' in s ? s.best_hdr : c.best_hdr,
    monitored_episode_count: s?.monitored_episode_count ?? c.monitored_episode_count,
    available_episode_count: s?.available_episode_count ?? c.available_episode_count,
    missing_monitored_count: s?.missing_monitored_count ?? c.missing_monitored_count,
  };
});

const isMovie = computed(() => props.card?.media_type === 'movie');

const searchDisabledReason = computed(() => {
  if (!canGrab.value) return 'Requires queue.manage permission';
  const profileId = liveStats.value?.quality_profile_id;
  if (!profileId) return 'Assign a quality profile to use Auto Search';
  return undefined;
});

const cardTone = computed<LifecycleTone>(() => {
  const s = liveStats.value;
  if (!s || !s.monitored) return 'muted';
  if (s.missing_monitored_count > 0 || (s.file_count === 0 && s.monitored_episode_count === 0)) {
    return 'err';
  }
  if (s.cutoff_met) return 'ok';
  if (s.file_count > 0) {
    if (
      !isMovie.value &&
      matchedTargetSummary.value &&
      target.value &&
      target.value.episodes.length > 0 &&
      !targetHasUpgradeableEpisode(target.value)
    ) {
      return 'ok';
    }
    return 'warn';
  }
  return 'muted';
});

const cardStatusLabel = computed(() => {
  const s = liveStats.value;
  if (!s || !s.monitored) return 'Unmonitored';
  if (s.missing_monitored_count > 0) {
    return isMovie.value ? 'Missing' : `Missing (${s.missing_monitored_count})`;
  }
  if (s.file_count === 0 && s.monitored_episode_count === 0) return 'Missing';
  if (s.cutoff_met) return 'Cutoff Met';
  if (s.file_count > 0) {
    if (
      !isMovie.value &&
      matchedTargetSummary.value &&
      target.value &&
      target.value.episodes.length > 0 &&
      !targetHasUpgradeableEpisode(target.value)
    ) {
      return 'Cutoff Met';
    }
    return 'Upgrade Wanted';
  }
  return 'Unaired';
});

const cfCutoff = computed<number | null>(() => {
  const pid = liveStats.value?.quality_profile_id;
  if (!pid) return null;
  const profile = props.profiles.find((p) => String(p.id) === String(pid));
  return profile && profile.cutoff_format_score > 0 ? profile.cutoff_format_score : null;
});

const cardLibraryName = computed(() => {
  if (!props.card) return null;
  return shell.libraries.find((l) => String(l.id) === String(props.card?.library_id))?.name ?? null;
});

const primaryFile = computed(() => {
  if (!matchedTargetSummary.value) return null;
  return target.value?.files?.[0] ?? null;
});

const specsLine = computed(() => {
  const s = liveStats.value;
  if (isMovie.value) {
    const f = primaryFile.value;
    if (f) {
      const parts = [f.resolution, f.hdr_format, f.video_codec, f.audio_codec, f.audio_channels].filter(
        (p): p is string => Boolean(p),
      );
      if (parts.length) return parts.join(' · ');
    }
  }
  if (!s?.best_resolution && !s?.best_hdr) return null;
  return [s.best_resolution, s.best_hdr].filter(Boolean).join(' · ') || null;
});

const cardReleaseGroup = computed(() =>
  isMovie.value ? (primaryFile.value?.release_group ?? null) : null,
);

const cardCfScore = computed<number | null>(() => {
  if (!matchedTargetSummary.value || !target.value) return null;
  if (isMovie.value) return primaryFile.value?.custom_format_score ?? null;
  const scores = target.value.files
    .map((f) => f.custom_format_score)
    .filter((v): v is number => typeof v === 'number' && Number.isFinite(v));
  if (scores.length === 0) return null;
  return Math.max(...scores);
});

async function loadDetails(): Promise<void> {
  if (!props.card || !props.open) return;
  const seq = ++loadSeq;
  cancelInFlight();
  const controller = new AbortController();
  activeAbort = controller;

  const targetId = String(props.card.version_target_id);
  if (target.value && String(target.value.summary.id) !== targetId) {
    media.value = null;
    target.value = null;
  }

  loading.value = true;
  actionFeedback.value = '';
  actionError.value = '';
  try {
    const [m, t] = await Promise.all([
      getMedia(String(props.card.media_item_id), controller.signal),
      getTarget(targetId, controller.signal),
    ]);
    if (seq !== loadSeq || controller.signal.aborted) return;
    media.value = m;
    target.value = t;
  } catch (err) {
    if (seq !== loadSeq || controller.signal.aborted) return;
    if (err instanceof DOMException && err.name === 'AbortError') return;
    actionError.value =
      err instanceof ApiClientError ? err.message : 'Unable to load title details.';
  } finally {
    if (seq === loadSeq) {
      loading.value = false;
      if (activeAbort === controller) activeAbort = null;
    }
  }
}

async function toggleMonitor(): Promise<void> {
  if (!props.card || !canManage.value || busy.value) return;
  const targetId = String(props.card.version_target_id);
  busyAction.value = 'monitor';
  actionError.value = '';
  actionFeedback.value = '';
  try {
    const next = !(liveStats.value?.monitored ?? props.card.monitored);
    const updated = await updateTarget(targetId, { monitored: next });
    if (String(props.card?.version_target_id ?? '') !== targetId) return;
    target.value = updated;
    actionFeedback.value = next ? 'Monitoring enabled.' : 'Monitoring disabled.';
    emit('updated');
  } catch (err) {
    if (String(props.card?.version_target_id ?? '') !== targetId) return;
    actionError.value = err instanceof ApiClientError ? err.message : 'Failed to update monitoring.';
  } finally {
    busyAction.value = null;
  }
}

async function triggerRescan(): Promise<void> {
  if (!props.card || !canManage.value || busy.value) return;
  const targetId = String(props.card.version_target_id);
  const mediaItemId = String(props.card.media_item_id);
  const libraryId = String(props.card.library_id);
  busyAction.value = 'rescan';
  actionError.value = '';
  actionFeedback.value = '';
  try {
    const res = await rescanMedia(mediaItemId);
    jobsStore.track(res.job_id, 'media.rescan', libraryId);
    if (String(props.card?.version_target_id ?? '') !== targetId) return;
    actionFeedback.value = 'Disk rescan job queued.';
  } catch (err) {
    if (String(props.card?.version_target_id ?? '') !== targetId) return;
    actionError.value = err instanceof ApiClientError ? err.message : 'Failed to queue rescan.';
  } finally {
    busyAction.value = null;
  }
}

async function triggerSearch(): Promise<void> {
  if (!props.card || !canManage.value || searchDisabledReason.value || busy.value) return;
  const targetId = String(props.card.version_target_id);
  busyAction.value = 'search';
  actionError.value = '';
  actionFeedback.value = '';
  try {
    const res = await automaticSearch({
      version_target_id: targetId,
    });
    if (String(props.card?.version_target_id ?? '') !== targetId) return;
    const accepted = res.releases.filter((r) => r.accepted).length;
    const grabbed = res.grabbed ?? 0;
    const delayed = res.delayed ?? 0;
    const grabErrors = res.grab_errors ?? [];
    const indexerErrors = res.indexer_errors ?? [];

    if (res.indexers_queried === 0) {
      actionError.value =
        indexerErrors.length > 0
          ? `Indexer errors: ${indexerErrors.join('; ')}`
          : 'No eligible indexers were queried.';
    } else if (grabErrors.length > 0 && grabbed === 0 && delayed === 0) {
      actionError.value = `Grab failed: ${grabErrors.join('; ')}`;
    } else {
      const parts = [
        `Searched ${res.indexers_queried} indexer(s): ${accepted} acceptable of ${res.releases.length}.`,
      ];
      if (grabbed > 0) parts.push(`Grabbed ${grabbed}.`);
      if (delayed > 0) parts.push(`Queued ${delayed} (delayed).`);
      if (grabErrors.length > 0) parts.push(`Warnings: ${grabErrors.join('; ')}.`);
      if (indexerErrors.length > 0) parts.push(`Indexer warnings: ${indexerErrors.join('; ')}.`);
      actionFeedback.value = parts.join(' ');
    }
  } catch (err) {
    if (String(props.card?.version_target_id ?? '') !== targetId) return;
    actionError.value = err instanceof ApiClientError ? err.message : 'Automatic search failed.';
  } finally {
    busyAction.value = null;
  }
}

watch(
  () => [
    props.open,
    props.card?.version_target_id,
    props.card?.quality_profile_id,
    props.card?.monitored,
    props.card?.label,
    props.card?.cutoff_met,
    props.card?.file_count,
  ],
  () => {
    if (props.open && props.card) {
      void loadDetails();
    } else {
      loadSeq += 1;
      cancelInFlight();
      loading.value = false;
      media.value = null;
      target.value = null;
    }
  },
  { immediate: true },
);

onUnmounted(() => {
  loadSeq += 1;
  cancelInFlight();
});
</script>

<template>
  <SlideOverInspector
    :open="open && card !== null"
    :title="card?.title ?? 'Inspector'"
    :subtitle="card ? `${card.media_type.toUpperCase()}${card.year ? ` · ${card.year}` : ''}${card.content_rating ? ` · ${card.content_rating}` : ''}` : null"
    :mode="mode"
    :busy="busy"
    dock-min-width="(min-width: 1024px)"
    @close="emit('close')"
  >
    <div v-if="card && liveStats" class="space-y-4">
      <!-- Header Summary -->
      <div class="flex items-start gap-3">
        <img
          v-if="mediaPosterUrl(card, 250)"
          :src="mediaPosterUrl(card, 250)!"
          :alt="card.title"
          loading="lazy"
          decoding="async"
          referrerpolicy="no-referrer"
          class="h-24 w-16 shrink-0 border border-border object-cover rounded-ui"
        />
        <div class="min-w-0 flex-1 space-y-1">
          <h4 class="text-sm font-semibold text-fg leading-snug break-words">
            {{ card.title }}
          </h4>
          <div class="font-mono text-[11px] text-muted tabular-nums">
            <span v-if="card.year">{{ card.year }} · </span>
            <span v-if="card.content_rating">{{ card.content_rating }} · </span>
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
          :label="liveStats.label || 'Default'"
          :library-name="cardLibraryName"
          :profile-name="liveStats.quality_profile_id ? profileNames[String(liveStats.quality_profile_id)] : null"
          :status="cardTone"
          :status-label="cardStatusLabel"
          :size-label="liveStats.total_size_bytes > 0 ? formatBytes(liveStats.total_size_bytes) : null"
          :specs="specsLine"
          :release-group="cardReleaseGroup"
          :cf-score="cardCfScore"
          :cf-cutoff="cfCutoff"
          :monitored="liveStats.monitored"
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
          {{ liveStats.available_episode_count }} / {{ liveStats.monitored_episode_count }} available
          <span v-if="liveStats.missing_monitored_count > 0" class="text-err">
            ({{ liveStats.missing_monitored_count }} missing)
          </span>
        </span>
      </div>

      <!-- Files on Disk -->
      <div class="space-y-1.5">
        <div class="flex items-center justify-between">
          <span class="micro-label">Files ({{ matchedTargetSummary && target ? target.files.length : liveStats.file_count }})</span>
          <Loader2 v-if="loading" class="h-3.5 w-3.5 animate-spin text-muted" />
        </div>
        <div
          v-if="matchedTargetSummary && target && target.files.length > 0"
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
              <span v-if="typeof f.custom_format_score === 'number' && f.custom_format_score !== 0">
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
          <Loader2 v-if="busyAction === 'monitor'" class="h-3.5 w-3.5 animate-spin text-muted" />
          <EyeOff v-else-if="liveStats.monitored" class="h-3.5 w-3.5 text-muted" />
          <Eye v-else class="h-3.5 w-3.5 text-muted" />
          {{ liveStats.monitored ? 'Pause' : 'Monitor' }}
        </button>
        <button
          type="button"
          :disabled="busy || Boolean(searchDisabledReason)"
          :title="searchDisabledReason"
          class="inline-flex h-9 items-center justify-center gap-1.5 border border-border bg-bg px-2 text-xs font-medium text-fg hover:border-border-strong rounded-ui cursor-pointer disabled:opacity-50 disabled:cursor-not-allowed"
          @click="triggerSearch"
        >
          <Loader2 v-if="busyAction === 'search'" class="h-3.5 w-3.5 animate-spin text-muted" />
          <Search v-else class="h-3.5 w-3.5 text-muted" />
          Search
        </button>
        <button
          type="button"
          :disabled="busy"
          class="inline-flex h-9 items-center justify-center gap-1.5 border border-border bg-bg px-2 text-xs font-medium text-fg hover:border-border-strong rounded-ui cursor-pointer disabled:opacity-50"
          @click="triggerRescan"
        >
          <Loader2 v-if="busyAction === 'rescan'" class="h-3.5 w-3.5 animate-spin text-muted" />
          <RefreshCw v-else class="h-3.5 w-3.5 text-muted" />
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
