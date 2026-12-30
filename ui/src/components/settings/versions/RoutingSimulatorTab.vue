<script setup lang="ts">
/**
 * Live Routing Simulator tab for testing how routing rules match sample media attributes.
 *
 * Scopes quality profile choices, content-rating placeholders, and movie-only edition fields
 * to the selected `media_type` before invoking `/api/v1/routing/evaluate`.
 */
import { computed, reactive, ref, watch } from 'vue';
import { CheckCircle2, Loader2, Play } from 'lucide-vue-next';
import type { GenreResponse, MediaType } from '@/api/media';
import type { QualityProfileResponse } from '@/api/quality';
import {
  evaluateRouting,
  type EvaluateRoutingResponse,
  type RoutingStage,
} from '@/api/routing';
import type { TagResponse } from '@/api/tags';
import { ApiClientError } from '@/lib/api';
import { qualityProfileOptionLabel } from '@/lib/quality';

const props = defineProps<{
  profiles: QualityProfileResponse[];
  tags: TagResponse[];
  genres: GenreResponse[];
}>();

const emit = defineEmits<{
  error: [message: string];
}>();

const simForm = reactive({
  stage: 'add' as RoutingStage,
  media_type: 'movie' as MediaType,
  quality_profile_id: '',
  tag_ids: [] as string[],
  genre_ids: [] as string[],
  has_file: false,
  file_resolution: '',
  file_hdr_format: '',
  content_rating: '',
  original_language: '',
  edition: '',
});
const simLoading = ref(false);
const simResult = ref<EvaluateRoutingResponse | null>(null);

const compatibleProfiles = computed(() =>
  props.profiles.filter((p) => {
    const scope = (p.media_type ?? 'any').toLowerCase();
    return scope === 'any' || scope === simForm.media_type;
  }),
);

const contentRatingPlaceholder = computed(() =>
  simForm.media_type === 'movie' ? 'PG-13, R...' : 'TV-14, TV-MA...',
);

watch(
  () => simForm.media_type,
  (nextType) => {
    if (
      simForm.quality_profile_id &&
      !compatibleProfiles.value.some((p) => String(p.id) === simForm.quality_profile_id)
    ) {
      simForm.quality_profile_id = '';
    }
    if (nextType !== 'movie') {
      simForm.edition = '';
    }
  },
  { flush: 'sync' },
);

function toggleSimChip(list: string[], value: string): void {
  const idx = list.indexOf(value);
  if (idx >= 0) list.splice(idx, 1);
  else list.push(value);
}

async function runSimulation(): Promise<void> {
  simLoading.value = true;
  emit('error', '');
  try {
    simResult.value = await evaluateRouting({
      stage: simForm.stage,
      media_type: simForm.media_type,
      quality_profile_id: simForm.quality_profile_id || null,
      tag_ids: [...simForm.tag_ids],
      genre_ids: [...simForm.genre_ids],
      has_file: simForm.has_file || Boolean(simForm.file_resolution || simForm.file_hdr_format),
      file_resolution: simForm.file_resolution || null,
      file_hdr_format: simForm.file_hdr_format || null,
      content_rating: simForm.content_rating.trim() || null,
      original_language: simForm.original_language.trim() || null,
      edition: simForm.edition.trim() || null,
    });
  } catch (err) {
    emit('error', err instanceof ApiClientError ? err.message : 'Simulation failed.');
  } finally {
    simLoading.value = false;
  }
}
</script>

<template>
  <section class="grid grid-cols-1 lg:grid-cols-2 gap-4">
    <form
      class="border border-border bg-card rounded-ui p-4 space-y-4"
      @submit.prevent="runSimulation"
    >
      <div class="micro-label">SIMULATION INPUTS</div>

      <div class="grid grid-cols-1 sm:grid-cols-2 gap-3">
        <label class="block space-y-1">
          <span class="text-xs text-muted">Stage</span>
          <select v-model="simForm.stage" class="field text-base sm:text-sm">
            <option value="add">Add Time</option>
            <option value="retag">Tag / Profile Edit</option>
            <option value="import">Import Time (File Specs)</option>
            <option value="reconcile">Reconcile</option>
          </select>
        </label>
        <label class="block space-y-1">
          <span class="text-xs text-muted">Media Type</span>
          <select v-model="simForm.media_type" class="field text-base sm:text-sm">
            <option value="movie">Movie</option>
            <option value="series">TV Series</option>
            <option value="anime">Anime</option>
          </select>
        </label>
      </div>

      <div class="grid grid-cols-1 sm:grid-cols-2 gap-3">
        <label class="block space-y-1">
          <span class="text-xs text-muted">Quality Profile</span>
          <select v-model="simForm.quality_profile_id" class="field text-base sm:text-sm">
            <option value="">None</option>
            <option v-for="p in compatibleProfiles" :key="String(p.id)" :value="String(p.id)">
              {{ qualityProfileOptionLabel(p) }}
            </option>
          </select>
        </label>
        <label class="block space-y-1">
          <span class="text-xs text-muted">File Resolution (optional)</span>
          <select v-model="simForm.file_resolution" class="field text-base sm:text-sm">
            <option value="">None / Unknown</option>
            <option value="2160p">2160p</option>
            <option value="1080p">1080p</option>
            <option value="720p">720p</option>
            <option value="480p">480p</option>
          </select>
        </label>
      </div>

      <div class="grid grid-cols-1 sm:grid-cols-3 gap-3">
        <label class="block space-y-1">
          <span class="text-xs text-muted">HDR Format</span>
          <select v-model="simForm.file_hdr_format" class="field text-base sm:text-sm">
            <option value="">SDR / None</option>
            <option value="DV">DV</option>
            <option value="HDR10+">HDR10+</option>
            <option value="HDR10">HDR10</option>
            <option value="HLG">HLG</option>
          </select>
        </label>
        <label class="block space-y-1">
          <span class="text-xs text-muted">Content Rating</span>
          <input
            v-model="simForm.content_rating"
            type="text"
            class="field text-base sm:text-sm"
            :placeholder="contentRatingPlaceholder"
          />
        </label>
        <label class="block space-y-1">
          <span class="text-xs text-muted">Language</span>
          <input v-model="simForm.original_language" type="text" class="field text-base sm:text-sm" placeholder="en, ja..." />
        </label>
      </div>

      <label v-if="simForm.media_type === 'movie'" class="block space-y-1">
        <span class="text-xs text-muted">Edition</span>
        <input v-model="simForm.edition" type="text" class="field text-base sm:text-sm" placeholder="Director's Cut, IMAX..." />
      </label>

      <div v-if="tags.length > 0" class="space-y-1.5">
        <span class="text-xs text-muted">Tags</span>
        <div class="flex flex-wrap gap-1.5">
          <button
            v-for="t in tags"
            :key="String(t.id)"
            type="button"
            class="px-2 py-0.5 text-xs font-mono border rounded-chip"
            :class="
              simForm.tag_ids.includes(String(t.id))
                ? 'border-accent bg-accent-soft text-accent font-semibold'
                : 'border-border bg-bg text-muted'
            "
            @click="toggleSimChip(simForm.tag_ids, String(t.id))"
          >
            #{{ t.name }}
          </button>
        </div>
      </div>

      <div v-if="genres.length > 0" class="space-y-1.5">
        <span class="text-xs text-muted">Genres</span>
        <div class="flex flex-wrap gap-1.5 max-h-24 overflow-y-auto">
          <button
            v-for="g in genres"
            :key="String(g.id)"
            type="button"
            class="px-2 py-0.5 text-xs border rounded-chip"
            :class="
              simForm.genre_ids.includes(String(g.id))
                ? 'border-accent bg-accent-soft text-accent font-semibold'
                : 'border-border bg-bg text-muted'
            "
            @click="toggleSimChip(simForm.genre_ids, String(g.id))"
          >
            {{ g.name }}
          </button>
        </div>
      </div>

      <button type="submit" class="btn btn-primary" :disabled="simLoading">
        <Loader2 v-if="simLoading" class="h-4 w-4 animate-spin" />
        <Play v-else class="h-4 w-4" />
        <span>Evaluate Rules</span>
      </button>
    </form>

    <div class="border border-border bg-card rounded-ui p-4 space-y-4">
      <div class="micro-label">EVALUATION RESULT &amp; TRACE</div>

      <div v-if="!simResult" class="py-10 text-center text-sm text-muted">
        Configure sample attributes and click <strong>Evaluate Rules</strong> to inspect rule priority and match trace.
      </div>

      <template v-else>
        <div
          v-if="simResult.evaluation.matched_rule_id"
          class="border border-ok/40 bg-ok-soft rounded-ui p-3.5 space-y-1"
        >
          <div class="flex items-center gap-2 text-sm font-semibold text-ok">
            <CheckCircle2 class="h-4 w-4" />
            <span>Matched: {{ simResult.evaluation.matched_rule_name }}</span>
          </div>
          <div class="text-xs text-fg">
            Destination: <strong>{{ simResult.target_library_name }}</strong>
            <span class="font-mono text-muted ml-1">({{ simResult.target_root_folder_path }})</span>
          </div>
          <div v-if="simResult.resolved_label" class="text-xs text-muted">
            Resolved Version Label: <span class="font-mono text-fg">{{ simResult.resolved_label }}</span>
          </div>
        </div>

        <div
          v-else
          class="border border-border bg-bg rounded-ui p-3.5 text-sm text-muted"
        >
          No routing rule matched — default library placement will be used.
        </div>

        <div class="space-y-1.5">
          <div class="text-xs font-medium text-muted">Rule-by-Rule Trace</div>
          <div
            v-for="entry in simResult.evaluation.trace"
            :key="String(entry.rule_id)"
            class="flex items-start justify-between gap-2 border border-border bg-bg rounded-ui px-3 py-2 text-xs"
          >
            <div class="min-w-0">
              <span class="font-medium text-fg">{{ entry.rule_name }}</span>
              <div
                v-if="entry.skipped_reason || (entry.failed_conditions && entry.failed_conditions.length > 0)"
                class="text-[11px] text-muted mt-0.5"
              >
                {{ entry.skipped_reason || entry.failed_conditions?.join(', ') }}
              </div>
            </div>
            <span
              class="px-1.5 py-0.5 font-mono text-[10px] uppercase rounded-chip border shrink-0"
              :class="
                entry.matched
                  ? 'border-ok/40 bg-ok-soft text-ok'
                  : 'border-border bg-card text-subtle'
              "
            >
              {{ entry.matched ? 'Matched' : 'Skipped' }}
            </span>
          </div>
        </div>
      </template>
    </div>
  </section>
</template>
