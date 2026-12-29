<script setup lang="ts">
/**
 * Library Codec, HDR, Resolution, Audio, Bitrate, and Health Analytics view (`/analytics`).
 *
 * Read-only dashboard aggregating existing `ffprobe` telemetry across `media_files`.
 * Supports per-library filtering, clickable storage bars, and outlier tabs with direct
 * links to each title's detail page to inspect or trigger upgrade searches.
 * Requires `library.view`.
 */
import { computed, onMounted, ref } from 'vue';
import { RouterLink } from 'vue-router';
import {
  AlertTriangle,
  ArrowUpRight,
  BarChart3,
  Film,
  HardDrive,
  Loader2,
  RefreshCw,
  Subtitles,
} from 'lucide-vue-next';
import {
  getLibraryAnalytics,
  type AnalyticsBucketResponse,
  type LibraryAnalyticsResponse,
} from '@/api/analytics';
import { listLibraries, type LibraryResponse } from '@/api/libraries';
import { errorMessage } from '@/lib/api';
import { formatBytes } from '@/lib/format';

type OutlierTab = 'largest' | 'bitrate' | 'unprobed';

const loading = ref(true);
const error = ref('');
const libraries = ref<LibraryResponse[]>([]);
const selectedLibraryId = ref('');
const activeTab = ref<OutlierTab>('largest');
const analytics = ref<LibraryAnalyticsResponse | null>(null);

const outlierRows = computed(() => {
  if (!analytics.value) return [];
  if (activeTab.value === 'bitrate') return analytics.value.highest_bitrate_files;
  if (activeTab.value === 'unprobed') return analytics.value.unprobed_sample;
  return analytics.value.largest_files;
});

function bucketPct(bucket: AnalyticsBucketResponse, list: AnalyticsBucketResponse[]): number {
  const maxBytes = Math.max(1, ...list.map((b) => b.size_bytes));
  return Math.max(2, Math.round((bucket.size_bytes / maxBytes) * 100));
}

function libPct(sizeBytes: number): number {
  const list = analytics.value?.libraries ?? [];
  const maxBytes = Math.max(1, ...list.map((l) => l.size_bytes));
  return sizeBytes > 0 ? Math.max(2, Math.round((sizeBytes / maxBytes) * 100)) : 0;
}

const distributionCards = computed(() => {
  if (!analytics.value) return [];
  return [
    { key: 'video', title: 'VIDEO CODECS', buckets: analytics.value.video_codecs, tone: 'bg-accent' },
    { key: 'hdr', title: 'DYNAMIC RANGE (HDR)', buckets: analytics.value.hdr_formats, tone: 'bg-info' },
    { key: 'res', title: 'RESOLUTIONS', buckets: analytics.value.resolutions, tone: 'bg-ok' },
    { key: 'audio', title: 'AUDIO CODECS', buckets: analytics.value.audio_codecs, tone: 'bg-warn' },
  ];
});

async function loadAnalytics(): Promise<void> {
  loading.value = true;
  error.value = '';
  try {
    analytics.value = await getLibraryAnalytics({
      library_id: selectedLibraryId.value || null,
      limit: 25,
    });
  } catch (err) {
    error.value = errorMessage(err, 'Failed to load library analytics.');
  } finally {
    loading.value = false;
  }
}

function selectLibraryFilter(libraryId: string): void {
  selectedLibraryId.value = selectedLibraryId.value === libraryId ? '' : libraryId;
  void loadAnalytics();
}

onMounted(async () => {
  try {
    libraries.value = await listLibraries();
  } catch {
    // non-fatal filter dropdown load
  }
  await loadAnalytics();
});
</script>

<template>
  <div class="space-y-4">
    <!-- Header -->
    <div class="flex flex-wrap items-center justify-between gap-3">
      <div class="min-w-0">
        <div class="flex items-center gap-2">
          <BarChart3 class="h-5 w-5 text-accent shrink-0" />
          <h1 class="text-lg font-semibold text-fg tracking-tight">Library Analytics</h1>
        </div>
        <p class="text-xs text-muted mt-0.5">
          Codec distribution, HDR formats, bitrate outliers, and probe health across your media files.
        </p>
      </div>

      <div class="flex flex-wrap items-center gap-2">
        <select
          v-model="selectedLibraryId"
          aria-label="Filter analytics by library"
          class="field text-base sm:text-sm w-auto min-w-[10rem]"
          @change="loadAnalytics"
        >
          <option value="">All Libraries</option>
          <option v-for="lib in libraries" :key="String(lib.id)" :value="String(lib.id)">
            {{ lib.name }}
          </option>
        </select>
        <button
          type="button"
          class="btn btn-sm"
          :disabled="loading"
          @click="loadAnalytics"
        >
          <Loader2 v-if="loading" class="h-3.5 w-3.5 animate-spin" />
          <RefreshCw v-else class="h-3.5 w-3.5" />
          <span>Refresh</span>
        </button>
      </div>
    </div>

    <div
      v-if="error"
      role="alert"
      class="flex items-center gap-2 rounded-ui border border-err/40 bg-err-soft px-3.5 py-2.5 text-xs text-err"
    >
      <AlertTriangle class="h-4 w-4 shrink-0" />
      <span>{{ error }}</span>
    </div>

    <div
      v-if="loading && !analytics"
      class="rounded-ui border border-border bg-card py-14 text-center text-xs font-mono text-muted"
    >
      Aggregating library telemetry…
    </div>

    <template v-else-if="analytics">
      <!-- KPI Summary Strip -->
      <div class="grid grid-cols-2 lg:grid-cols-5 gap-3">
        <div class="rounded-ui border border-border bg-card p-3.5 space-y-1">
          <div class="micro-label flex items-center gap-1.5">
            <HardDrive class="h-3 w-3 text-accent" />
            <span>TOTAL STORAGE</span>
          </div>
          <div class="font-mono text-lg font-semibold text-fg tabular-nums">
            {{ formatBytes(analytics.total_size_bytes) }}
          </div>
          <div class="text-[11px] font-mono text-muted">
            {{ analytics.total_targets_with_files }} title target(s)
          </div>
        </div>

        <div class="rounded-ui border border-border bg-card p-3.5 space-y-1">
          <div class="micro-label flex items-center gap-1.5">
            <Film class="h-3 w-3 text-info" />
            <span>MEDIA FILES</span>
          </div>
          <div class="font-mono text-lg font-semibold text-fg tabular-nums">
            {{ analytics.total_files.toLocaleString() }}
          </div>
          <div class="text-[11px] font-mono text-muted">
            {{ analytics.libraries.length }} librar{{ analytics.libraries.length === 1 ? 'y' : 'ies' }}
          </div>
        </div>

        <div class="rounded-ui border border-border bg-card p-3.5 space-y-1">
          <div class="micro-label">LEGACY CODECS</div>
          <div class="font-mono text-lg font-semibold text-fg tabular-nums">
            {{ analytics.legacy_codec_files.toLocaleString() }}
          </div>
          <div class="text-[11px] font-mono text-muted">
            {{ formatBytes(analytics.legacy_codec_bytes) }} (non-HEVC/AV1)
          </div>
        </div>

        <div class="rounded-ui border border-border bg-card p-3.5 space-y-1">
          <div class="micro-label flex items-center gap-1.5">
            <Subtitles class="h-3 w-3 text-warn" />
            <span>NO SUBTITLES</span>
          </div>
          <div class="font-mono text-lg font-semibold text-fg tabular-nums">
            {{ analytics.missing_subtitle_files.toLocaleString() }}
          </div>
          <div class="text-[11px] font-mono text-muted">
            {{ analytics.missing_audio_lang_files.toLocaleString() }} missing audio lang
          </div>
        </div>

        <div class="rounded-ui border border-border bg-card p-3.5 space-y-1 col-span-2 lg:col-span-1">
          <div class="micro-label flex items-center gap-1.5">
            <AlertTriangle class="h-3 w-3 text-err" />
            <span>UNPROBED</span>
          </div>
          <div class="font-mono text-lg font-semibold text-fg tabular-nums">
            {{ analytics.unprobed_files.toLocaleString() }}
          </div>
          <div class="text-[11px] font-mono text-muted">
            Missing ffprobe metadata
          </div>
        </div>
      </div>

      <!-- Storage by Library -->
      <section
        v-if="!selectedLibraryId && analytics.libraries.length > 0"
        class="rounded-ui border border-border bg-card overflow-hidden"
      >
        <header class="border-b border-border bg-obi px-4 py-2.5 flex items-center justify-between gap-2">
          <span class="micro-label">STORAGE BY LIBRARY</span>
          <span class="text-[11px] font-mono text-muted">Click a library to filter</span>
        </header>
        <div class="divide-y divide-border">
          <button
            v-for="lib in analytics.libraries"
            :key="String(lib.library_id)"
            type="button"
            class="w-full px-4 py-2.5 text-left hover:bg-bg/60 transition-colors cursor-pointer space-y-1.5"
            @click="selectLibraryFilter(String(lib.library_id))"
          >
            <div class="flex flex-wrap items-center justify-between gap-2 text-xs">
              <div class="flex items-center gap-2 min-w-0">
                <span class="font-semibold text-fg truncate">{{ lib.library_name }}</span>
                <span class="chip text-[10px] uppercase">{{ lib.media_type }}</span>
              </div>
              <div class="font-mono text-[11px] text-muted tabular-nums shrink-0">
                {{ formatBytes(lib.size_bytes) }} · {{ lib.file_count.toLocaleString() }} file(s)
              </div>
            </div>
            <div class="h-1.5 w-full rounded-full bg-bg overflow-hidden">
              <div
                class="h-full rounded-full bg-accent transition-all"
                :style="{ width: `${libPct(lib.size_bytes)}%` }"
              />
            </div>
          </button>
        </div>
      </section>

      <!-- Distribution Cards -->
      <div class="grid grid-cols-1 md:grid-cols-2 gap-4">
        <section
          v-for="card in distributionCards"
          :key="card.key"
          class="rounded-ui border border-border bg-card overflow-hidden"
        >
          <header class="border-b border-border bg-obi px-4 py-2.5">
            <span class="micro-label">{{ card.title }}</span>
          </header>
          <div v-if="card.buckets.length === 0" class="p-6 text-center text-xs font-mono text-muted">
            No files found.
          </div>
          <div v-else class="p-4 space-y-3">
            <div v-for="b in card.buckets" :key="b.label" class="space-y-1">
              <div class="flex items-center justify-between gap-2 text-xs">
                <span class="font-medium text-fg truncate">{{ b.label }}</span>
                <span class="font-mono text-[11px] text-muted tabular-nums shrink-0">
                  {{ formatBytes(b.size_bytes) }} · {{ b.file_count.toLocaleString() }}
                </span>
              </div>
              <div class="h-1.5 w-full rounded-full bg-bg overflow-hidden">
                <div
                  class="h-full rounded-full transition-all"
                  :class="card.tone"
                  :style="{ width: `${bucketPct(b, card.buckets)}%` }"
                />
              </div>
            </div>
          </div>
        </section>
      </div>

      <!-- Outlier & Health Table -->
      <section class="rounded-ui border border-border bg-card overflow-hidden">
        <header class="border-b border-border bg-obi px-4 py-2 flex flex-wrap items-center justify-between gap-2">
          <div class="flex flex-wrap items-center gap-1.5">
            <button
              type="button"
              class="btn btn-sm"
              :class="activeTab === 'largest' ? 'btn-primary' : ''"
              @click="activeTab = 'largest'"
            >
              Largest Files
            </button>
            <button
              type="button"
              class="btn btn-sm"
              :class="activeTab === 'bitrate' ? 'btn-primary' : ''"
              @click="activeTab = 'bitrate'"
            >
              Highest MB/min
            </button>
            <button
              type="button"
              class="btn btn-sm"
              :class="activeTab === 'unprobed' ? 'btn-primary' : ''"
              @click="activeTab = 'unprobed'"
            >
              Unprobed ({{ analytics.unprobed_files }})
            </button>
          </div>
          <span class="text-[11px] font-mono text-muted">Top {{ outlierRows.length }} file(s)</span>
        </header>

        <div v-if="outlierRows.length === 0" class="py-10 px-4 text-center text-xs font-mono text-muted">
          <template v-if="activeTab === 'unprobed'">
            All media files have ffprobe metadata.
          </template>
          <template v-else-if="activeTab === 'bitrate'">
            No files have duration metadata available for MB/min ranking.
          </template>
          <template v-else>
            No media files found for this filter.
          </template>
        </div>

        <div v-else class="divide-y divide-border">
          <div
            v-for="row in outlierRows"
            :key="String(row.media_file_id)"
            class="px-4 py-3 flex flex-col sm:flex-row sm:items-center justify-between gap-2 text-xs min-w-0"
          >
            <div class="min-w-0 space-y-0.5 flex-1">
              <div class="flex flex-wrap items-center gap-1.5 min-w-0">
                <RouterLink
                  :to="`/media/${row.media_item_id}`"
                  class="font-semibold text-fg hover:text-accent inline-flex items-center gap-1 truncate"
                >
                  <span class="truncate">{{ row.title }}</span>
                  <span v-if="row.year" class="text-muted font-normal">({{ row.year }})</span>
                  <ArrowUpRight class="h-3 w-3 shrink-0" />
                </RouterLink>
                <span class="chip text-[10px]">{{ row.library_name }}</span>
                <span v-if="row.is_legacy_codec" class="chip text-[10px] border-warn/40 bg-warn-soft text-warn">
                  Legacy Codec
                </span>
              </div>
              <div class="font-mono text-[11px] text-muted break-all">
                {{ row.relative_path }}
              </div>
            </div>

            <div class="flex flex-wrap items-center gap-1.5 font-mono text-[11px] shrink-0">
              <span v-if="row.resolution" class="chip">{{ row.resolution }}</span>
              <span v-if="row.video_codec" class="chip">{{ row.video_codec }}</span>
              <span v-if="row.hdr_format && row.hdr_format !== 'SDR'" class="chip border-info/40 bg-info-soft text-info">
                {{ row.hdr_format }}
              </span>
              <span v-if="row.mb_per_minute != null" class="chip border-accent/40 bg-accent-soft text-accent tabular-nums">
                {{ row.mb_per_minute.toFixed(1) }} MB/min
              </span>
              <span class="font-semibold text-fg tabular-nums">{{ formatBytes(row.size_bytes) }}</span>
            </div>
          </div>
        </div>
      </section>
    </template>
  </div>
</template>
