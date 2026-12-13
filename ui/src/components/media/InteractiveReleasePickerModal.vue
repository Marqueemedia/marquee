<script setup lang="ts">
import { computed, ref, watch } from 'vue';
import {
  AlertTriangle,
  Check,
  Clock,
  Download,
  ExternalLink,
  Loader2,
  RefreshCw,
  Search,
  ShieldAlert,
} from 'lucide-vue-next';
import ArchitecturalModal from '@/components/primitives/ArchitecturalModal.vue';
import {
  grabRelease,
  interactiveSearch,
  type EvaluatedReleaseResponse,
  type TargetSearchResponse,
} from '@/api/acquisition';
import type { EpisodeResponse, MediaType } from '@/api/media';
import { ApiClientError } from '@/lib/api';
import { formatBytes } from '@/lib/format';

const props = withDefaults(
  defineProps<{
    open: boolean;
    targetId: string | null;
    title: string;
    mediaType?: MediaType;
    scopeLabel?: string | null;
    season?: number | null;
    episode?: number | null;
    scopeEpisodeIds?: string[];
    availableEpisodes?: EpisodeResponse[];
    canGrab?: boolean;
  }>(),
  {
    mediaType: 'movie',
    scopeLabel: null,
    season: null,
    episode: null,
    scopeEpisodeIds: () => [],
    availableEpisodes: () => [],
    canGrab: true,
  },
);

const emit = defineEmits<{
  close: [];
  grabbed: [];
}>();

const loading = ref(false);
const error = ref('');
const response = ref<TargetSearchResponse | null>(null);

const filterTab = ref<'all' | 'accepted' | 'rejected'>('all');
const protocolFilter = ref<'all' | 'torrent' | 'usenet'>('all');
const searchQuery = ref('');
const customQuery = ref('');
const sortBy = ref<'recommended' | 'score' | 'quality' | 'size' | 'seeders' | 'age'>('recommended');

const grabbingKey = ref<string | null>(null);
const grabStatus = ref<Record<string, { outcome: 'grabbed' | 'delayed' | 'error'; message: string }>>({});
const overridePrompt = ref<{ rel: EvaluatedReleaseResponse; bypassDelay: boolean; selectedIds: string[] } | null>(null);

function releaseKey(rel: EvaluatedReleaseResponse): string {
  return `${rel.indexer_id}:${rel.guid || rel.title}`;
}

let abortController: AbortController | null = null;

async function runSearch(): Promise<void> {
  if (!props.targetId || !props.open) return;
  if (abortController) abortController.abort();
  abortController = new AbortController();

  loading.value = true;
  error.value = '';
  grabStatus.value = {};
  overridePrompt.value = null;
  try {
    const qOverride = customQuery.value.trim();
    response.value = await interactiveSearch(
      {
        version_target_id: props.targetId,
        season: props.season ?? undefined,
        episode: props.episode ?? undefined,
        query_override: qOverride || undefined,
      },
      abortController.signal,
    );
  } catch (err) {
    if ((err as { name?: string })?.name === 'AbortError') return;
    error.value = err instanceof ApiClientError ? err.message : 'Indexer search failed.';
  } finally {
    loading.value = false;
  }
}

watch(
  () => [props.open, props.targetId, props.season, props.episode],
  ([isOpen]) => {
    if (isOpen) {
      filterTab.value = 'all';
      protocolFilter.value = 'all';
      searchQuery.value = '';
      customQuery.value = '';
      sortBy.value = 'recommended';
      overridePrompt.value = null;
      void runSearch();
    } else if (abortController) {
      abortController.abort();
      abortController = null;
    }
  },
  { immediate: true },
);

const allReleases = computed(() => response.value?.releases ?? []);
const hasQualityProfile = computed(() => response.value?.has_quality_profile !== false);
const acceptedCount = computed(() => allReleases.value.filter((r) => r.accepted).length);
const rejectedCount = computed(() => allReleases.value.length - acceptedCount.value);

function getLeechers(rel: EvaluatedReleaseResponse): number | null {
  if (rel.leechers !== null && rel.leechers !== undefined) return rel.leechers;
  if (rel.peers !== null && rel.peers !== undefined) {
    if (rel.seeders !== null && rel.seeders !== undefined) {
      return Math.max(0, rel.peers - rel.seeders);
    }
    return rel.peers;
  }
  return null;
}

const filteredReleases = computed(() => {
  const q = searchQuery.value.trim().toLowerCase();
  const list = allReleases.value.filter((r) => {
    if (filterTab.value === 'accepted' && !r.accepted) return false;
    if (filterTab.value === 'rejected' && r.accepted) return false;
    if (protocolFilter.value !== 'all' && r.protocol !== protocolFilter.value) return false;
    if (q) {
      const hay = `${r.title} ${r.indexer_name} ${r.quality}`.toLowerCase();
      if (!hay.includes(q)) return false;
    }
    return true;
  });

  if (sortBy.value === 'recommended') {
    return list;
  }

  return [...list].sort((a, b) => {
    switch (sortBy.value) {
      case 'quality':
        return (
          (a.quality_rank ?? 999) - (b.quality_rank ?? 999) ||
          b.custom_format_score - a.custom_format_score
        );
      case 'size':
        return (b.size_bytes ?? 0) - (a.size_bytes ?? 0);
      case 'seeders':
        return (b.seeders ?? -1) - (a.seeders ?? -1);
      case 'age':
        return (a.age_hours ?? Number.MAX_SAFE_INTEGER) - (b.age_hours ?? Number.MAX_SAFE_INTEGER);
      case 'score':
      default:
        if (a.accepted !== b.accepted) return a.accepted ? -1 : 1;
        if (!hasQualityProfile.value) {
          return (b.seeders ?? -1) - (a.seeders ?? -1) || (b.size_bytes ?? 0) - (a.size_bytes ?? 0);
        }
        return (
          b.custom_format_score - a.custom_format_score ||
          (a.quality_rank ?? 999) - (b.quality_rank ?? 999) ||
          (b.seeders ?? -1) - (a.seeders ?? -1)
        );
    }
  });
});

const emptyStateMessage = computed(() => {
  if (response.value && response.value.indexers_queried === 0) {
    return 'No eligible indexers were queried (check enabled indexers, tags, or backoff).';
  }
  if (allReleases.value.length === 0) {
    return 'No releases returned by the queried indexers.';
  }
  return 'No releases matched the current filters.';
});

function formatAge(hours: number | null | undefined): string {
  if (hours === null || hours === undefined || !Number.isFinite(hours)) return '—';
  if (hours < 24) return `${Math.max(1, Math.round(hours))}h`;
  const days = Math.round(hours / 24);
  if (days < 365) return `${days}d`;
  return `${(days / 365).toFixed(1)}y`;
}

function formatCf(score: number): string {
  return score > 0 ? `+${score}` : String(score);
}

function pad2(n: number): string {
  return String(n).padStart(2, '0');
}

function toggleOverrideEpisode(epId: string): void {
  if (!overridePrompt.value) return;
  const list = overridePrompt.value.selectedIds;
  overridePrompt.value = {
    ...overridePrompt.value,
    selectedIds: list.includes(epId) ? list.filter((id) => id !== epId) : [...list, epId],
  };
}

async function submitGrab(
  rel: EvaluatedReleaseResponse,
  bypassDelay: boolean,
  episodeIds: string[],
): Promise<void> {
  if (!props.targetId || !props.canGrab || grabbingKey.value) return;
  const key = releaseKey(rel);
  grabbingKey.value = key;
  try {
    const res = await grabRelease({
      version_target_id: props.targetId,
      release_title: rel.title,
      download_url: rel.download_url_redacted,
      protocol: rel.protocol,
      indexer_id: rel.indexer_id,
      indexer_name: rel.indexer_name,
      info_hash: rel.info_hash ?? null,
      size_bytes: rel.size_bytes ?? null,
      quality: rel.quality,
      custom_format_score: rel.custom_format_score,
      episode_ids: episodeIds,
      is_season_pack: rel.is_season_pack,
      published_at: rel.published_at ?? null,
      bypass_delay: bypassDelay,
    });
    grabStatus.value[key] = {
      outcome: res.outcome,
      message: res.outcome === 'delayed' ? 'Queued (Delayed)' : 'Grabbed',
    };
    overridePrompt.value = null;
    emit('grabbed');
  } catch (err) {
    grabStatus.value[key] = {
      outcome: 'error',
      message: err instanceof ApiClientError ? err.message : 'Grab failed',
    };
  } finally {
    grabbingKey.value = null;
  }
}

async function handleGrab(rel: EvaluatedReleaseResponse, bypassDelay = false): Promise<void> {
  if (!props.targetId || !props.canGrab || grabbingKey.value) return;
  const matched = (rel.matched_episode_ids ?? []).map(String);
  if (matched.length > 0 || props.mediaType === 'movie') {
    await submitGrab(rel, bypassDelay, matched);
    return;
  }
  if (props.scopeEpisodeIds.length > 0) {
    await submitGrab(rel, bypassDelay, props.scopeEpisodeIds);
    return;
  }
  if (props.availableEpisodes.length > 0) {
    overridePrompt.value = {
      rel,
      bypassDelay,
      selectedIds: [String(props.availableEpisodes[0]!.id)],
    };
    return;
  }
  await submitGrab(rel, bypassDelay, []);
}
function safeExternalUrl(raw: string | null | undefined): string | null {
  if (!raw) return null;
  try {
    const parsed = new URL(raw);
    if (parsed.protocol === 'http:' || parsed.protocol === 'https:') {
      return parsed.toString();
    }
  } catch {
    // Reject malformed or non-HTTP(S) URLs
  }
  return null;
}
</script>

<template>
  <ArchitecturalModal
    :open="open"
    title="Interactive Release Search"
    :subtitle="scopeLabel ? `${title} · ${scopeLabel}` : title"
    size="full"
    @close="emit('close')"
  >
    <div class="space-y-4">
      <!-- Indexer Telemetry & Custom Query Strip -->
      <div
        v-if="response"
        class="border border-border bg-obi px-3 py-2.5 rounded-ui font-mono text-xs space-y-2"
      >
        <div class="flex flex-wrap items-center justify-between gap-2">
          <div class="flex flex-wrap items-center gap-x-3 gap-y-1 text-muted">
            <span>
              Query: <strong class="text-fg">{{ response.query_used || '—' }}</strong>
            </span>
            <span class="tabular-nums">
              Indexers: <strong class="text-fg">{{ response.indexers_queried }}</strong>
            </span>
            <span class="tabular-nums">
              Matches: <strong class="text-ok">{{ acceptedCount }}</strong> accepted /
              <strong class="text-fg">{{ allReleases.length }}</strong> total
            </span>
            <span
              v-if="!hasQualityProfile"
              class="px-1.5 py-0.5 border border-warn/40 bg-warn-soft text-warn rounded-chip text-[10px]"
            >
              No quality profile · unscored
            </span>
          </div>

          <form class="flex items-center gap-1.5 w-full sm:w-auto" @submit.prevent="runSearch">
            <input
              v-model="customQuery"
              type="text"
              class="field h-8 text-base sm:text-xs flex-1 sm:w-56"
              placeholder="Custom query override…"
              aria-label="Custom indexer search query"
            />
            <button
              type="submit"
              class="btn btn-sm shrink-0"
              :disabled="loading"
            >
              <Loader2 v-if="loading" class="h-3.5 w-3.5 animate-spin" />
              <RefreshCw v-else class="h-3.5 w-3.5" />
              <span>{{ customQuery.trim() ? 'Search' : 'Re-search' }}</span>
            </button>
          </form>
        </div>

        <div
          v-if="response.indexer_telemetry && response.indexer_telemetry.length > 0"
          class="flex flex-wrap items-center gap-1.5 pt-1 border-t border-border/60"
        >
          <span
            v-for="t in response.indexer_telemetry"
            :key="String(t.indexer_id)"
            class="inline-flex items-center gap-1.5 px-2 py-0.5 text-[10px] border rounded-chip tabular-nums"
            :class="
              t.status === 'ok'
                ? 'border-border bg-bg text-muted'
                : 'border-err/40 bg-err-soft text-err'
            "
            :title="t.error || `${t.indexer_name}: ${t.result_count} releases in ${t.latency_ms}ms`"
          >
            <span class="font-semibold text-fg" :class="t.status !== 'ok' ? '!text-err' : ''">
              {{ t.indexer_name }}
            </span>
            <span v-if="t.status === 'ok'">{{ t.result_count }} · {{ t.latency_ms }}ms</span>
            <span v-else>error · {{ t.latency_ms }}ms</span>
          </span>
        </div>
      </div>

      <!-- Inline Episode Target Picker for Unmatched TV/Anime Overrides -->
      <div
        v-if="overridePrompt"
        class="border border-accent/40 bg-accent-soft/40 rounded-ui p-3 space-y-2.5"
      >
        <div class="flex flex-wrap items-center justify-between gap-2">
          <div>
            <div class="micro-label text-accent">SELECT TARGET EPISODE(S) FOR OVERRIDE</div>
            <div class="font-mono text-xs text-fg break-all mt-0.5">{{ overridePrompt.rel.title }}</div>
          </div>
          <button type="button" class="btn btn-sm" @click="overridePrompt = null">Cancel</button>
        </div>
        <div class="max-h-40 overflow-y-auto border border-border rounded-ui bg-bg divide-y divide-border/50">
          <label
            v-for="ep in availableEpisodes"
            :key="String(ep.id)"
            class="flex items-center gap-2 px-2.5 py-1.5 text-xs cursor-pointer hover:bg-obi/50"
          >
            <input
              type="checkbox"
              class="h-4 w-4 accent-[var(--accent)]"
              :checked="overridePrompt.selectedIds.includes(String(ep.id))"
              @change="toggleOverrideEpisode(String(ep.id))"
            />
            <span class="font-mono text-muted">S{{ pad2(ep.season_number) }}E{{ pad2(ep.episode_number) }}</span>
            <span class="text-fg truncate">{{ ep.title || `Episode ${ep.episode_number}` }}</span>
          </label>
        </div>
        <div class="flex items-center justify-end gap-2">
          <button
            type="button"
            class="btn btn-sm btn-primary"
            :disabled="overridePrompt.selectedIds.length === 0 || Boolean(grabbingKey)"
            @click="submitGrab(overridePrompt.rel, overridePrompt.bypassDelay, overridePrompt.selectedIds)"
          >
            <Download class="h-3.5 w-3.5" />
            <span>Grab for {{ overridePrompt.selectedIds.length }} Episode(s)</span>
          </button>
        </div>
      </div>

      <!-- Indexer Errors -->
      <div
        v-if="response && response.indexer_errors.length > 0"
        class="border border-warn/40 bg-warn-soft text-warn px-3 py-2 rounded-ui text-xs space-y-1"
      >
        <div class="flex items-center gap-1.5 font-semibold">
          <AlertTriangle class="h-3.5 w-3.5 shrink-0" />
          <span>{{ response.indexer_errors.length }} indexer warning(s)</span>
        </div>
        <ul class="list-disc pl-5 font-mono text-[11px] space-y-0.5">
          <li v-for="(msg, i) in response.indexer_errors" :key="i" class="break-words">{{ msg }}</li>
        </ul>
      </div>

      <!-- Filter & Sort Bar -->
      <div class="flex flex-col md:flex-row md:items-center justify-between gap-2.5">
        <div class="flex flex-wrap items-center gap-1.5">
          <button
            type="button"
            class="px-2.5 py-1.5 text-xs font-mono border rounded-ui cursor-pointer transition-colors"
            :class="
              filterTab === 'all'
                ? 'border-border-strong bg-obi text-fg font-semibold'
                : 'border-border bg-bg text-muted hover:text-fg'
            "
            @click="filterTab = 'all'"
          >
            ALL ({{ allReleases.length }})
          </button>
          <button
            type="button"
            class="px-2.5 py-1.5 text-xs font-mono border rounded-ui cursor-pointer transition-colors"
            :class="
              filterTab === 'accepted'
                ? 'border-ok/40 bg-ok-soft text-ok font-semibold'
                : 'border-border bg-bg text-muted hover:text-fg'
            "
            @click="filterTab = 'accepted'"
          >
            ACCEPTED ({{ acceptedCount }})
          </button>
          <button
            type="button"
            class="px-2.5 py-1.5 text-xs font-mono border rounded-ui cursor-pointer transition-colors"
            :class="
              filterTab === 'rejected'
                ? 'border-err/40 bg-err-soft text-err font-semibold'
                : 'border-border bg-bg text-muted hover:text-fg'
            "
            @click="filterTab = 'rejected'"
          >
            REJECTED ({{ rejectedCount }})
          </button>
        </div>

        <div class="flex flex-wrap items-center gap-2">
          <div class="relative flex-1 sm:flex-initial sm:w-52">
            <Search class="pointer-events-none absolute left-2.5 top-1/2 -translate-y-1/2 h-3.5 w-3.5 text-subtle" />
            <input
              v-model="searchQuery"
              type="search"
              class="field pl-8 text-base sm:text-sm"
              placeholder="Filter releases..."
            />
          </div>

          <select v-model="protocolFilter" class="field w-auto text-base sm:text-sm" aria-label="Protocol filter">
            <option value="all">All Protocols</option>
            <option value="torrent">Torrent</option>
            <option value="usenet">Usenet</option>
          </select>

          <select v-model="sortBy" class="field w-auto text-base sm:text-sm" aria-label="Sort releases">
            <option value="recommended">Sort: Recommended</option>
            <option value="score">Sort: CF Score</option>
            <option value="quality">Sort: Quality</option>
            <option value="size">Sort: Size</option>
            <option value="seeders">Sort: Seeders</option>
            <option value="age">Sort: Age</option>
          </select>
        </div>
      </div>

      <!-- Loading / Error / Empty -->
      <div v-if="loading" class="py-12 flex flex-col items-center justify-center gap-2 text-muted">
        <Loader2 class="h-6 w-6 animate-spin text-accent" />
        <p class="text-xs font-mono">Querying enabled indexers and scoring releases…</p>
      </div>

      <p v-else-if="error" class="alert alert-err" role="alert">{{ error }}</p>

      <div
        v-else-if="filteredReleases.length === 0"
        class="border border-dashed border-border rounded-ui py-10 text-center text-sm text-muted"
      >
        {{ emptyStateMessage }}
      </div>

      <!-- Release Ledger (Desktop Table + Mobile Cards) -->
      <div v-else>
        <!-- Desktop Table (md+) -->
        <div class="hidden md:block border border-border rounded-ui overflow-hidden">
          <table class="w-full text-left border-collapse">
            <thead>
              <tr class="border-b border-border bg-obi font-mono text-[10px] uppercase tracking-wider text-muted">
                <th class="px-3 py-2">Source</th>
                <th class="px-3 py-2">Age</th>
                <th class="px-3 py-2">Release</th>
                <th class="px-3 py-2 text-right">Size</th>
                <th class="px-3 py-2 text-right" title="Seeders / Leechers">Seed / Leech</th>
                <th class="px-3 py-2">Quality</th>
                <th class="px-3 py-2 text-right">CF</th>
                <th class="px-3 py-2 text-right">Action</th>
              </tr>
            </thead>
            <tbody class="divide-y divide-border text-xs">
              <tr
                v-for="rel in filteredReleases"
                :key="releaseKey(rel)"
                class="align-top hover:bg-obi/50 transition-colors"
                :class="!rel.accepted ? 'opacity-80' : ''"
              >
                <td class="px-3 py-2.5 whitespace-nowrap">
                  <div class="font-mono text-[11px] font-medium text-fg">{{ rel.indexer_name }}</div>
                  <div class="font-mono text-[10px] uppercase text-subtle">{{ rel.protocol }}</div>
                </td>
                <td class="px-3 py-2.5 font-mono tabular-nums text-muted whitespace-nowrap">
                  {{ formatAge(rel.age_hours) }}
                </td>
                <td class="px-3 py-2.5 min-w-0 max-w-md space-y-1.5">
                  <div class="flex items-start gap-1.5 min-w-0">
                    <span class="font-mono text-xs text-fg break-all leading-snug">
                      {{ rel.title }}
                    </span>
                    <a
                      v-if="safeExternalUrl(rel.info_url)"
                      :href="safeExternalUrl(rel.info_url)!"
                      target="_blank"
                      rel="noopener noreferrer"
                      class="shrink-0 text-subtle hover:text-fg mt-0.5"
                      title="Open release page"
                    >
                      <ExternalLink class="h-3 w-3" />
                    </a>
                  </div>

                  <!-- Badges & Matched Custom Formats -->
                  <div class="flex flex-wrap items-center gap-1">
                    <span
                      v-if="rel.is_freeleech"
                      class="px-1.5 py-0.5 font-mono text-[10px] bg-ok-soft text-ok border border-ok/30 rounded-chip"
                    >
                      FL
                    </span>
                    <span
                      v-if="rel.is_season_pack"
                      class="px-1.5 py-0.5 font-mono text-[10px] bg-obi text-fg border border-border rounded-chip"
                    >
                      SEASON PACK
                    </span>
                    <span
                      v-if="rel.is_upgrade"
                      class="px-1.5 py-0.5 font-mono text-[10px] bg-warn-soft text-warn border border-warn/30 rounded-chip"
                    >
                      UPGRADE
                    </span>
                    <span
                      v-for="mf in rel.matched_formats"
                      :key="`${releaseKey(rel)}-${mf.name}`"
                      class="px-1.5 py-0.5 font-mono text-[10px] border border-border bg-chip text-fg rounded-chip tabular-nums"
                    >
                      {{ mf.name }} ({{ formatCf(mf.score) }})
                    </span>
                  </div>

                  <!-- Rejection Reasons -->
                  <div
                    v-if="rel.rejection_reasons.length > 0"
                    class="flex flex-wrap items-center gap-1 text-[11px] text-err"
                  >
                    <ShieldAlert class="h-3 w-3 shrink-0" />
                    <span>{{ rel.rejection_reasons.join(' · ') }}</span>
                  </div>
                </td>
                <td class="px-3 py-2.5 text-right font-mono tabular-nums text-muted whitespace-nowrap">
                  {{ formatBytes(rel.size_bytes) }}
                </td>
                <td class="px-3 py-2.5 text-right font-mono tabular-nums whitespace-nowrap">
                  <template v-if="rel.protocol === 'torrent'">
                    <span :class="(rel.seeders ?? 0) > 0 ? 'text-ok font-semibold' : 'text-err'">
                      {{ rel.seeders ?? '—' }}
                    </span>
                    <span class="text-subtle"> / </span>
                    <span class="text-muted">{{ getLeechers(rel) ?? '—' }}</span>
                  </template>
                  <template v-else>
                    <span class="text-muted">—</span>
                  </template>
                </td>
                <td class="px-3 py-2.5 font-mono text-[11px] text-fg whitespace-nowrap">
                  {{ rel.quality }}
                </td>
                <td
                  class="px-3 py-2.5 text-right font-mono font-semibold tabular-nums whitespace-nowrap"
                  :class="
                    !hasQualityProfile
                      ? 'text-muted'
                      : rel.custom_format_score > 0
                        ? 'text-ok'
                        : rel.custom_format_score < 0
                          ? 'text-err'
                          : 'text-muted'
                  "
                >
                  {{ hasQualityProfile ? formatCf(rel.custom_format_score) : '—' }}
                </td>
                <td class="px-3 py-2.5 text-right whitespace-nowrap">
                  <div
                    v-if="grabStatus[releaseKey(rel)] && grabStatus[releaseKey(rel)].outcome !== 'error'"
                    class="inline-flex items-center gap-1 font-mono text-[11px]"
                  >
                    <Check v-if="grabStatus[releaseKey(rel)].outcome === 'grabbed'" class="h-3.5 w-3.5 text-ok" />
                    <Clock v-else class="h-3.5 w-3.5 text-warn" />
                    <span
                      :class="grabStatus[releaseKey(rel)].outcome === 'grabbed' ? 'text-ok' : 'text-warn'"
                    >
                      {{ grabStatus[releaseKey(rel)].message }}
                    </span>
                  </div>
                  <div v-else class="inline-flex flex-col items-end gap-1">
                    <div
                      v-if="grabStatus[releaseKey(rel)]?.outcome === 'error'"
                      class="inline-flex items-center gap-1 font-mono text-[11px] text-err max-w-[16rem] whitespace-normal text-right"
                    >
                      <AlertTriangle class="h-3.5 w-3.5 shrink-0" />
                      <span>{{ grabStatus[releaseKey(rel)].message }}</span>
                    </div>
                    <button
                      type="button"
                      class="btn btn-sm"
                      :class="rel.accepted ? 'btn-primary' : ''"
                      :disabled="Boolean(grabbingKey) || !canGrab"
                      :title="!canGrab ? 'Requires queue.manage permission' : undefined"
                      @click="handleGrab(rel, !rel.accepted)"
                    >
                      <Loader2 v-if="grabbingKey === releaseKey(rel)" class="h-3.5 w-3.5 animate-spin" />
                      <Download v-else class="h-3.5 w-3.5" />
                      <span>
                        {{
                          grabStatus[releaseKey(rel)]?.outcome === 'error'
                            ? 'Retry'
                            : rel.accepted
                              ? 'Grab'
                              : 'Override'
                        }}
                      </span>
                    </button>
                  </div>
                </td>
              </tr>
            </tbody>
          </table>
        </div>

        <!-- Mobile Cards (< md) -->
        <div class="md:hidden space-y-2.5">
          <div
            v-for="rel in filteredReleases"
            :key="releaseKey(rel)"
            class="border border-border bg-bg rounded-ui p-3 space-y-2 min-w-0"
          >
            <div class="flex items-start gap-1.5">
              <div class="font-mono text-xs text-fg break-all leading-snug flex-1 min-w-0">
                {{ rel.title }}
              </div>
              <a
                v-if="safeExternalUrl(rel.info_url)"
                :href="safeExternalUrl(rel.info_url)!"
                target="_blank"
                rel="noopener noreferrer"
                class="text-muted hover:text-accent shrink-0 mt-0.5"
                title="Open release details"
              >
                <ExternalLink class="h-3.5 w-3.5" />
              </a>
            </div>

            <div
              v-if="rel.is_freeleech || rel.is_season_pack || rel.is_upgrade || (rel.matched_formats?.length ?? 0) > 0"
              class="flex flex-wrap items-center gap-1"
            >
              <span
                v-if="rel.is_freeleech"
                class="px-1.5 py-0.5 font-mono text-[10px] border border-ok/40 bg-ok-soft text-ok rounded-chip"
              >
                FL
              </span>
              <span
                v-if="rel.is_season_pack"
                class="px-1.5 py-0.5 font-mono text-[10px] border border-border bg-obi text-muted rounded-chip"
              >
                SEASON PACK
              </span>
              <span
                v-if="rel.is_upgrade"
                class="px-1.5 py-0.5 font-mono text-[10px] border border-accent/40 bg-accent-soft text-accent rounded-chip"
              >
                UPGRADE
              </span>
              <span
                v-for="mf in rel.matched_formats"
                :key="mf.format_id"
                class="px-1.5 py-0.5 font-mono text-[10px] border border-border bg-obi text-muted rounded-chip"
              >
                {{ mf.name }} {{ formatCf(mf.score) }}
              </span>
            </div>

            <div class="flex flex-wrap items-center gap-x-3 gap-y-1 font-mono text-[11px] text-muted tabular-nums">
              <span>{{ rel.indexer_name }} ({{ rel.protocol }})</span>
              <span>{{ rel.quality }}</span>
              <span>{{ formatBytes(rel.size_bytes) }}</span>
              <span v-if="rel.protocol === 'torrent'">
                <span :class="(rel.seeders ?? 0) > 0 ? 'text-ok font-semibold' : 'text-err'">
                  {{ rel.seeders ?? '—' }}
                </span>
                <span class="text-subtle">/</span>
                <span>{{ getLeechers(rel) ?? '—' }}</span>
                <span class="text-subtle"> S/L</span>
              </span>
              <span v-if="hasQualityProfile">CF {{ formatCf(rel.custom_format_score) }}</span>
              <span>{{ formatAge(rel.age_hours) }}</span>
            </div>

            <div v-if="rel.rejection_reasons.length" class="text-[11px] text-err">
              {{ rel.rejection_reasons.join(' · ') }}
            </div>

            <div class="flex items-center justify-end gap-2 pt-1">
              <span
                v-if="grabStatus[releaseKey(rel)]"
                class="font-mono text-xs"
                :class="
                  grabStatus[releaseKey(rel)].outcome === 'error'
                    ? 'text-err'
                    : grabStatus[releaseKey(rel)].outcome === 'delayed'
                      ? 'text-warn'
                      : 'text-ok'
                "
              >
                {{ grabStatus[releaseKey(rel)].message }}
              </span>
              <button
                v-if="!grabStatus[releaseKey(rel)] || grabStatus[releaseKey(rel)].outcome === 'error'"
                type="button"
                class="btn btn-sm"
                :class="rel.accepted ? 'btn-primary' : ''"
                :disabled="Boolean(grabbingKey) || !canGrab"
                :title="!canGrab ? 'Requires queue.manage permission' : undefined"
                @click="handleGrab(rel, !rel.accepted)"
              >
                <Loader2 v-if="grabbingKey === releaseKey(rel)" class="h-3.5 w-3.5 animate-spin" />
                <Download v-else class="h-3.5 w-3.5" />
                <span>
                  {{
                    grabStatus[releaseKey(rel)]?.outcome === 'error'
                      ? 'Retry'
                      : rel.accepted
                        ? 'Grab'
                        : 'Override'
                  }}
                </span>
              </button>
            </div>
          </div>
        </div>
      </div>
    </div>
  </ArchitecturalModal>
</template>
