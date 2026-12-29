<script setup lang="ts">
/**
 * Household modal for reporting playback issues against available movies or episodes.
 * Owns category/scope/description form state and handles duplicate-coalesced watcher feedback.
 * RBAC: caller must hold `library.view` and item must have at least one available file.
 */
import { computed, ref, watch } from 'vue';
import { AlertCircle, CheckCircle2, Flag, Loader2 } from 'lucide-vue-next';
import ArchitecturalModal from '@/components/primitives/ArchitecturalModal.vue';
import UiSelect from '@/components/primitives/UiSelect.vue';
import {
  reportIssue,
  type MediaIssueCategory,
  type MediaIssueCreateResponse,
} from '@/api/issues';
import type { SeasonWithEpisodesResponse } from '@/api/media';
import type { VersionTargetDetailResponse } from '@/api/targets';
import { errorMessage } from '@/lib/api';

const props = withDefaults(
  defineProps<{
    open: boolean;
    mediaItemId: string;
    mediaTitle: string;
    mediaType: 'movie' | 'series' | 'anime';
    targets: VersionTargetDetailResponse[];
    seasons?: SeasonWithEpisodesResponse[];
    defaultTargetId?: string | null;
  }>(),
  {
    seasons: () => [],
    defaultTargetId: null,
  },
);

const emit = defineEmits<{
  close: [];
  reported: [result: MediaIssueCreateResponse];
}>();

const CATEGORY_OPTIONS: Array<{ value: MediaIssueCategory; label: string; hint: string }> = [
  { value: 'video', label: 'Video', hint: 'Corrupted, buffering, glitching, or bad encode' },
  { value: 'audio', label: 'Audio', hint: 'Out of sync, missing track, or distorted' },
  { value: 'subtitle', label: 'Subtitles', hint: 'Missing, out of sync, or wrong language' },
  { value: 'wrong_content', label: 'Wrong Content', hint: 'Wrong movie, episode, or mismatched file' },
  { value: 'other', label: 'Other', hint: 'Anything else affecting playback' },
];

const category = ref<MediaIssueCategory>('audio');
const selectedTargetId = ref<string>('');
const selectedSeason = ref<string>('');
const selectedEpisodeId = ref<string>('');
const description = ref('');
const submitting = ref(false);
const submitError = ref('');
const result = ref<MediaIssueCreateResponse | null>(null);

const isTv = computed(() => props.mediaType === 'series' || props.mediaType === 'anime');

const availableTargets = computed(() =>
  props.targets.filter(
    (t) => t.summary.file_count > 0 || t.summary.available_episode_count > 0,
  ),
);

const targetOptions = computed(() => [
  { value: '', label: 'Not sure / applies to any version' },
  ...availableTargets.value.map((t) => ({
    value: String(t.summary.id),
    label: t.summary.best_resolution
      ? `${t.summary.label} (${t.summary.best_resolution})`
      : t.summary.label,
  })),
]);

const seasonOptions = computed(() => [
  { value: '', label: 'Entire series / not sure' },
  ...props.seasons.map((s) => ({
    value: String(s.season_number),
    label: s.season_number === 0 ? 'Specials' : `Season ${s.season_number}`,
  })),
]);

const matchingSeason = computed(() => {
  if (!selectedSeason.value) return null;
  const sn = Number(selectedSeason.value);
  return props.seasons.find((s) => s.season_number === sn) ?? null;
});

const episodeOptions = computed(() => {
  const season = matchingSeason.value;
  if (!season) return [];
  return [
    { value: '', label: 'Whole season / multiple episodes' },
    ...season.episodes.map((ep) => ({
      value: String(ep.id),
      label: `E${String(ep.episode_number).padStart(2, '0')}${ep.title ? ` — ${ep.title}` : ''}`,
    })),
  ];
});

watch(
  () => props.open,
  (isOpen) => {
    if (!isOpen) return;
    category.value = 'audio';
    description.value = '';
    submitError.value = '';
    result.value = null;
    selectedSeason.value = '';
    selectedEpisodeId.value = '';
    if (availableTargets.value.length === 1) {
      selectedTargetId.value = String(availableTargets.value[0]!.summary.id);
    } else if (
      props.defaultTargetId &&
      availableTargets.value.some((t) => String(t.summary.id) === props.defaultTargetId)
    ) {
      selectedTargetId.value = props.defaultTargetId;
    } else {
      selectedTargetId.value = '';
    }
  },
  { immediate: true },
);

watch(selectedSeason, () => {
  selectedEpisodeId.value = '';
});

async function handleSubmit(): Promise<void> {
  if (submitting.value) return;
  submitting.value = true;
  submitError.value = '';
  try {
    const res = await reportIssue({
      media_item_id: props.mediaItemId,
      version_target_id: selectedTargetId.value || null,
      season_number: isTv.value && selectedSeason.value ? Number(selectedSeason.value) : null,
      episode_id: isTv.value && selectedEpisodeId.value ? selectedEpisodeId.value : null,
      category: category.value,
      description: description.value.trim(),
    });
    result.value = res;
    emit('reported', res);
  } catch (err) {
    submitError.value = errorMessage(err, 'Failed to submit issue report.');
  } finally {
    submitting.value = false;
  }
}
</script>

<template>
  <ArchitecturalModal
    :open="open"
    title="Report a Playback Issue"
    :subtitle="mediaTitle"
    size="md"
    :busy="submitting"
    @close="emit('close')"
  >
    <div v-if="result" class="space-y-3 py-2">
      <div
        class="flex items-start gap-2.5 rounded-lg border border-ok/40 bg-ok-soft px-3.5 py-3 text-sm text-ok"
        role="status"
      >
        <CheckCircle2 class="h-5 w-5 shrink-0 mt-0.5" />
        <div class="space-y-1">
          <p class="font-medium">
            {{
              result.coalesced
                ? 'Added you to the existing issue report'
                : 'Issue report submitted'
            }}
          </p>
          <p class="text-xs opacity-90">
            {{
              result.coalesced
                ? 'Another household member already reported this issue. You will be notified when it is fixed.'
                : 'Admins have been notified and you will receive an update when it is resolved.'
            }}
          </p>
        </div>
      </div>
    </div>

    <form v-else id="report-issue-form" class="space-y-4" @submit.prevent="handleSubmit">
      <div class="space-y-1.5">
        <span class="block text-xs font-medium text-fg">What went wrong?</span>
        <div class="grid grid-cols-1 sm:grid-cols-2 gap-2">
          <button
            v-for="opt in CATEGORY_OPTIONS"
            :key="opt.value"
            type="button"
            class="flex flex-col items-start rounded-lg border px-3 py-2 text-left transition-colors cursor-pointer"
            :class="
              category === opt.value
                ? 'border-accent bg-accent-soft text-fg'
                : 'border-border bg-obi/60 text-muted hover:border-border-strong hover:text-fg'
            "
            :aria-pressed="category === opt.value"
            @click="category = opt.value"
          >
            <span class="text-xs font-semibold text-fg">{{ opt.label }}</span>
            <span class="text-[11px] text-muted leading-snug">{{ opt.hint }}</span>
          </button>
        </div>
      </div>

      <div v-if="availableTargets.length > 1" class="space-y-1.5">
        <label class="block text-xs font-medium text-fg">Version</label>
        <UiSelect
          v-model="selectedTargetId"
          :options="targetOptions"
          aria-label="Select version"
        />
      </div>

      <div v-if="isTv && seasons.length > 0" class="grid grid-cols-1 sm:grid-cols-2 gap-3">
        <div class="space-y-1.5">
          <label class="block text-xs font-medium text-fg">Season</label>
          <UiSelect
            v-model="selectedSeason"
            :options="seasonOptions"
            aria-label="Select season"
          />
        </div>
        <div v-if="matchingSeason && episodeOptions.length > 1" class="space-y-1.5">
          <label class="block text-xs font-medium text-fg">Episode</label>
          <UiSelect
            v-model="selectedEpisodeId"
            :options="episodeOptions"
            aria-label="Select episode"
          />
        </div>
      </div>

      <div class="space-y-1.5">
        <div class="flex items-center justify-between gap-2">
          <label for="issue-description" class="text-xs font-medium text-fg">
            Details <span class="font-normal text-muted">(optional)</span>
          </label>
          <span class="font-mono text-[11px] text-muted tabular-nums">
            {{ description.length }} / 1000
          </span>
        </div>
        <textarea
          id="issue-description"
          v-model="description"
          rows="3"
          maxlength="1000"
          placeholder="e.g., Audio drops out around 42 minutes, or subtitles lag by 3 seconds…"
          class="w-full rounded-md border border-border bg-obi px-3 py-2 text-base sm:text-sm text-fg placeholder:text-muted focus:border-accent focus:outline-none focus-visible:outline-2 focus-visible:outline-accent"
        />
      </div>

      <div
        v-if="submitError"
        role="alert"
        class="flex items-start gap-2 rounded-lg border border-err/40 bg-err-soft px-3 py-2 text-xs text-err"
      >
        <AlertCircle class="h-4 w-4 shrink-0 mt-0.5" />
        <span>{{ submitError }}</span>
      </div>
    </form>

    <template #footer>
      <div class="flex items-center justify-end gap-2">
        <button
          type="button"
          class="rounded-md border border-border bg-card px-3 py-1.5 text-sm text-fg hover:bg-obi cursor-pointer"
          :disabled="submitting"
          @click="emit('close')"
        >
          {{ result ? 'Done' : 'Cancel' }}
        </button>
        <button
          v-if="!result"
          type="submit"
          form="report-issue-form"
          class="inline-flex items-center gap-1.5 rounded-md bg-accent px-3.5 py-1.5 text-sm font-medium text-accent-fg hover:opacity-90 disabled:opacity-50 cursor-pointer"
          :disabled="submitting"
        >
          <Loader2 v-if="submitting" class="h-4 w-4 animate-spin" />
          <Flag v-else class="h-4 w-4" />
          <span>Submit Report</span>
        </button>
      </div>
    </template>
  </ArchitecturalModal>
</template>
