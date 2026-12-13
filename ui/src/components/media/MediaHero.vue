<script setup lang="ts">
import { computed } from 'vue';
import { RouterLink } from 'vue-router';
import {
  ArrowLeft,
  DownloadCloud,
  Film,
  FolderSync,
  Layers,
  Link2,
  Loader2,
  Pencil,
  RefreshCw,
  Search,
  ShieldAlert,
  Trash2,
  Tv,
  Zap,
} from 'lucide-vue-next';
import { type LifecycleTone, toneColorVar, toneSoftVar } from '@/components/primitives/types';
import type { MediaItemDetailResponse } from '@/api/media';
import { formatRuntime } from '@/lib/format';

const props = withDefaults(
  defineProps<{
    media: MediaItemDetailResponse;
    libraryId?: string | null;
    libraryName?: string | null;
    lifecycleTone: LifecycleTone;
    lifecycleLabel: string;
    canManage: boolean;
    canDelete?: boolean;
    canGrab?: boolean;
    readOnlyMode?: boolean;
    busyAction?: string | null;
    hasActiveTarget?: boolean;
    hasQualityProfile?: boolean;
  }>(),
  {
    libraryId: null,
    libraryName: null,
    canDelete: undefined,
    canGrab: undefined,
    readOnlyMode: false,
    busyAction: null,
    hasActiveTarget: false,
    hasQualityProfile: true,
  },
);

const effectiveCanDelete = computed(() => props.canDelete ?? props.canManage);
const effectiveCanGrab = computed(() => props.canGrab ?? props.canManage);
const autoSearchDisabledReason = computed(() => {
  if (!props.hasActiveTarget) return 'Select a version target to search';
  if (!effectiveCanGrab.value) return 'Requires queue.manage permission';
  if (!props.hasQualityProfile) return 'Assign a quality profile to use Auto Search';
  return undefined;
});
const hasTmdbId = computed(() => {
  const provider = props.media.media_type === 'movie' ? 'tmdb_movie' : 'tmdb_tv';
  return props.media.external_ids.some(
    (e) => e.provider === provider && Number(e.external_id) > 0,
  );
});
const refreshMetadataDisabledReason = computed(() =>
  hasTmdbId.value ? undefined : 'No TMDB ID linked — use Fix Match first',
);

const emit = defineEmits<{
  autoSearch: [];
  interactiveSearch: [];
  rescan: [];
  refreshMetadata: [];
  fixMatch: [];
  organize: [];
  edit: [];
  delete: [];
}>();

const mediaTypeBadge = computed(() => {
  if (props.media.media_type === 'movie') return 'MOVIE';
  if (props.media.media_type === 'anime') return 'ANIME · SERIES';
  return 'SERIES';
});

const metaTokens = computed(() => {
  const parts: string[] = [];
  if (props.media.year) parts.push(String(props.media.year));
  if (props.media.runtime_mins) parts.push(formatRuntime(props.media.runtime_mins));
  if (props.media.content_rating) parts.push(props.media.content_rating);
  if (props.media.genres?.length) {
    parts.push(
      props.media.genres
        .slice(0, 3)
        .map((g) => g.name)
        .join(', '),
    );
  }
  if (props.media.series_details?.network_name) {
    parts.push(props.media.series_details.network_name);
  }
  return parts;
});

const hairlineColor = computed(() => toneColorVar(props.lifecycleTone));
const badgeSoft = computed(() => toneSoftVar(props.lifecycleTone));
const isBusy = computed(() => Boolean(props.busyAction));
</script>

<template>
  <section class="relative overflow-hidden border border-border bg-card rounded-ui">
    <!-- Subtle atmospheric radial backdrop wash fading into --card -->
    <div
      v-if="media.backdrop_url"
      class="pointer-events-none absolute inset-0 opacity-20"
      aria-hidden="true"
    >
      <img
        :src="media.backdrop_url"
        alt=""
        decoding="async"
        fetchpriority="low"
        class="h-full w-full object-cover object-top"
      />
      <div
        class="absolute inset-0"
        style="background: radial-gradient(ellipse at top right, transparent 10%, var(--card) 75%), linear-gradient(to bottom, transparent 0%, var(--card) 92%)"
      />
    </div>

    <div class="relative z-10 p-4 sm:p-5 space-y-4">
      <!-- Back link & Read-Only Safe Mode indicator -->
      <div class="flex flex-wrap items-center justify-between gap-2">
        <RouterLink
          v-if="libraryId"
          :to="`/library/${libraryId}`"
          class="inline-flex items-center gap-1.5 text-xs font-mono text-muted hover:text-fg transition-colors"
        >
          <ArrowLeft class="h-3.5 w-3.5" aria-hidden="true" />
          <span>{{ libraryName || 'Library' }}</span>
        </RouterLink>
        <RouterLink
          v-else
          to="/"
          class="inline-flex items-center gap-1.5 text-xs font-mono text-muted hover:text-fg transition-colors"
        >
          <ArrowLeft class="h-3.5 w-3.5" aria-hidden="true" />
          <span>Dashboard</span>
        </RouterLink>

        <span
          v-if="readOnlyMode"
          class="inline-flex items-center gap-1.5 px-2 py-0.5 border border-warn/40 bg-warn-soft text-warn font-mono text-[11px] rounded-chip"
        >
          <ShieldAlert class="h-3.5 w-3.5 shrink-0" aria-hidden="true" />
          <span>Read-Only Safe Mode</span>
        </span>
      </div>

      <!-- Main Hero Content: Unobstructed 2:3 Poster Plate + Architectural Metadata -->
      <div class="flex flex-col sm:flex-row gap-4 sm:gap-5 items-start min-w-0">
        <!-- Unobstructed 2:3 Poster Plate with 3px bottom lifecycle hairline -->
        <div
          class="w-[120px] sm:w-[144px] shrink-0 overflow-hidden border border-border bg-obi rounded-ui"
        >
          <div class="relative aspect-[2/3] w-full bg-obi flex items-center justify-center">
            <img
              v-if="media.poster_url"
              :src="media.poster_url"
              :alt="media.title"
              decoding="async"
              fetchpriority="high"
              class="h-full w-full object-cover"
            />
            <component
              :is="media.media_type === 'movie' ? Film : Tv"
              v-else
              class="h-8 w-8 text-subtle"
              aria-hidden="true"
            />
          </div>
          <div
            class="h-[3px] w-full"
            :style="{ backgroundColor: hairlineColor }"
            aria-hidden="true"
          />
        </div>

        <!-- Text column -->
        <div class="min-w-0 flex-1 space-y-2.5">
          <div class="flex flex-wrap items-center gap-2">
            <span
              class="px-1.5 py-0.5 font-mono text-[10px] font-semibold uppercase tracking-wider border border-border bg-obi text-muted rounded-chip"
            >
              {{ mediaTypeBadge }}
            </span>
            <span
              class="px-1.5 py-0.5 font-mono text-[10px] font-semibold uppercase tracking-wider border rounded-chip"
              :style="{
                color: hairlineColor,
                backgroundColor: badgeSoft,
                borderColor: 'var(--border)',
              }"
            >
              {{ lifecycleLabel }}
            </span>
            <span
              v-if="media.status"
              class="px-1.5 py-0.5 font-mono text-[10px] uppercase tracking-wider border border-border bg-bg text-muted rounded-chip"
            >
              {{ media.status }}
            </span>
            <RouterLink
              v-if="media.collection_id"
              :to="{ path: '/collections', query: { id: String(media.collection_id) } }"
              class="inline-flex items-center gap-1 px-1.5 py-0.5 font-mono text-[10px] uppercase tracking-wider border border-border bg-bg text-accent hover:border-border-strong rounded-chip transition-colors"
            >
              <Layers class="h-3 w-3" aria-hidden="true" />
              <span>{{ media.collection_name || 'Collection' }}</span>
            </RouterLink>
          </div>

          <h1 class="text-xl sm:text-2xl font-semibold tracking-tight text-fg break-words">
            {{ media.title }}
          </h1>

          <div
            v-if="metaTokens.length"
            class="font-mono text-xs text-muted tabular-nums flex flex-wrap items-center gap-x-2 gap-y-1"
          >
            <template v-for="(token, idx) in metaTokens" :key="`${token}-${idx}`">
              <span v-if="idx > 0" class="text-subtle" aria-hidden="true">·</span>
              <span>{{ token }}</span>
            </template>
          </div>

          <p
            v-if="media.overview"
            class="text-sm text-muted leading-relaxed max-w-[68ch] break-words"
          >
            {{ media.overview }}
          </p>
        </div>
      </div>

      <!-- Primary Action Bar (library.manage gated) -->
      <div
        v-if="canManage"
        class="flex flex-wrap items-center justify-between gap-2 pt-3 border-t border-border"
      >
        <div class="flex flex-wrap items-center gap-2">
          <button
            type="button"
            class="btn btn-primary"
            :disabled="isBusy || Boolean(autoSearchDisabledReason)"
            :title="autoSearchDisabledReason"
            @click="emit('autoSearch')"
          >
            <Loader2 v-if="busyAction === 'autoSearch'" class="h-3.5 w-3.5 animate-spin" />
            <Zap v-else class="h-3.5 w-3.5" />
            <span>Auto Search</span>
          </button>

          <button
            type="button"
            class="btn"
            :disabled="isBusy || !hasActiveTarget"
            @click="emit('interactiveSearch')"
          >
            <Search class="h-3.5 w-3.5" />
            <span>Interactive Search</span>
          </button>

          <button
            type="button"
            class="btn"
            :disabled="isBusy"
            @click="emit('rescan')"
          >
            <Loader2 v-if="busyAction === 'rescan'" class="h-3.5 w-3.5 animate-spin" />
            <RefreshCw v-else class="h-3.5 w-3.5" />
            <span>Rescan</span>
          </button>

          <button
            type="button"
            class="btn"
            :disabled="isBusy || Boolean(refreshMetadataDisabledReason)"
            :title="refreshMetadataDisabledReason"
            @click="emit('refreshMetadata')"
          >
            <Loader2 v-if="busyAction === 'refreshMetadata'" class="h-3.5 w-3.5 animate-spin" />
            <DownloadCloud v-else class="h-3.5 w-3.5" />
            <span>Refresh Metadata</span>
          </button>

          <button
            type="button"
            class="btn"
            :disabled="isBusy"
            @click="emit('fixMatch')"
          >
            <Link2 class="h-3.5 w-3.5" />
            <span>Fix Match</span>
          </button>

          <button
            type="button"
            class="btn"
            :disabled="isBusy || !hasActiveTarget"
            :aria-describedby="readOnlyMode ? 'media-hero-readonly-note' : undefined"
            :title="readOnlyMode ? 'Preview available; apply disabled in Read-Only Safe Mode' : undefined"
            @click="emit('organize')"
          >
            <FolderSync class="h-3.5 w-3.5" />
            <span>Organize / Rename</span>
          </button>

          <button
            type="button"
            class="btn"
            :disabled="isBusy"
            @click="emit('edit')"
          >
            <Pencil class="h-3.5 w-3.5" />
            <span>Edit</span>
          </button>
        </div>

        <button
          v-if="effectiveCanDelete"
          type="button"
          class="btn text-err hover:bg-err-soft hover:border-err/40"
          :disabled="isBusy"
          :aria-describedby="readOnlyMode ? 'media-hero-readonly-note' : undefined"
          :title="
            readOnlyMode
              ? 'Remove from library (deleting files from disk is disabled in Read-Only Safe Mode)'
              : 'Delete title from library'
          "
          @click="emit('delete')"
        >
          <Trash2 class="h-3.5 w-3.5" />
          <span>Delete</span>
        </button>
      </div>

      <p
        v-if="readOnlyMode"
        id="media-hero-readonly-note"
        class="text-xs text-warn font-mono"
      >
        Read-Only Safe Mode: disk writes are disabled; DB-only actions and rename previews remain available.
      </p>
    </div>
  </section>
</template>
