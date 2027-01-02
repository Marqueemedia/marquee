<script setup lang="ts">
/**
 * Modal dialog for creating a new Simple Lifecycle or Advanced quality profile.
 *
 * When `lockedMediaType` is provided (from the `Movies`, `TV & Daily`, or `Anime` tab),
 * Simple profiles lock to that media type and filter starter templates to match.
 */
import { Loader2 } from 'lucide-vue-next';
import { computed, reactive, ref, watch } from 'vue';
import ArchitecturalModal from '@/components/primitives/ArchitecturalModal.vue';
import { createQualityProfile } from '@/api/quality';
import type { VirtualMediaType } from '@/api/libraries';
import { ApiClientError } from '@/lib/api';
import {
  catalogAnimePresets,
  catalogPresets,
  catalogQuickFillTemplates,
  catalogStages,
  defaultSimpleConfigForMedia,
  defaultTiers,
  stageDefaultAllowedTiers,
  useSimpleCatalog,
  type QuickFillTemplate,
} from './presets';

const props = withDefaults(
  defineProps<{
    open: boolean;
    mode: 'simple' | 'advanced';
    lockedMediaType?: VirtualMediaType | null;
  }>(),
  { lockedMediaType: null },
);

const emit = defineEmits<{
  close: [];
  created: [id: string, name: string];
  error: [message: string];
}>();

const { catalog } = useSimpleCatalog();
const creating = ref(false);
const modalError = ref('');
const animePresets = computed(() => catalogAnimePresets(catalog.value));
const quickFillTemplates = computed(() => {
  const all = catalogQuickFillTemplates(catalog.value);
  if (!props.lockedMediaType || props.lockedMediaType === 'any') return all;
  return all.filter((t) => t.media === props.lockedMediaType);
});

const form = reactive({
  name: '',
  default_label: '',
  media_type: 'movie' as VirtualMediaType,
  preset: 'movie_1080p',
});
const defaultLabelTouched = ref(false);
let applyingTemplate = false;

function presetDefaultLabel(mt: VirtualMediaType, presetId: string): string {
  if (mt === 'anime') {
    return animePresets.value.find((ap) => ap.id === presetId)?.default_label ?? '';
  }
  return catalogPresets(catalog.value, mt).find((p) => p.id === presetId)?.defaultLabel ?? '';
}

const presetOptions = computed(() => {
  if (form.media_type === 'anime') {
    return animePresets.value.map((ap) => ({
      id: ap.id,
      label: ap.name,
      desc: ap.recommended_cutoff === 'Bluray-1080p' ? '1080p WEB → 1080p Disc' : '1080p WEB',
    }));
  }
  return catalogPresets(catalog.value, form.media_type);
});

function defaultPresetForMedia(mt: VirtualMediaType): string {
  if (mt === 'anime') return animePresets.value[0]?.id ?? 'subbed_fast';
  if (mt === 'series') {
    const tvPresets = catalogPresets(catalog.value, 'series');
    return tvPresets.find((p) => p.id === 'tv_1080p_stream')?.id ?? tvPresets[0]?.id ?? 'tv_1080p_stream';
  }
  const moviePresets = catalogPresets(catalog.value, 'movie');
  return moviePresets.find((p) => p.id === 'movie_1080p')?.id ?? moviePresets[0]?.id ?? 'movie_1080p';
}

function applyQuickFill(tpl: QuickFillTemplate): void {
  applyingTemplate = true;
  form.name = tpl.name;
  form.media_type = props.lockedMediaType ?? tpl.media;
  form.preset = tpl.preset;
  if (!defaultLabelTouched.value) {
    form.default_label = tpl.defaultLabel ?? presetDefaultLabel(form.media_type, tpl.preset);
  }
  applyingTemplate = false;
}

watch(
  () => [props.open, props.lockedMediaType] as const,
  ([isOpen, locked]) => {
    if (!isOpen) return;
    modalError.value = '';
    applyingTemplate = true;
    form.name = '';
    defaultLabelTouched.value = false;
    const nextMedia = locked ?? 'movie';
    form.media_type = nextMedia;
    form.preset = defaultPresetForMedia(nextMedia);
    form.default_label = presetDefaultLabel(nextMedia, form.preset);
    applyingTemplate = false;
  },
);

watch(
  () => form.media_type,
  (mt) => {
    if (applyingTemplate) return;
    form.preset = defaultPresetForMedia(mt);
    if (!defaultLabelTouched.value) {
      form.default_label = presetDefaultLabel(mt, form.preset);
    }
  },
  { flush: 'sync' },
);

watch(
  () => form.preset,
  (presetId) => {
    if (applyingTemplate || defaultLabelTouched.value) return;
    form.default_label = presetDefaultLabel(form.media_type, presetId);
  },
);

async function submit(): Promise<void> {
  if (!form.name.trim()) {
    modalError.value = 'Profile name is required.';
    return;
  }
  creating.value = true;
  modalError.value = '';
  try {
    const isSimple = props.mode === 'simple';
    const isAnime = form.media_type === 'anime';
    const baseCfg = defaultSimpleConfigForMedia(form.media_type, true, form.preset);
    const stages = catalogStages(catalog.value, form.media_type, baseCfg.archetype);

    let startStageId: string;
    let targetStageId: string;
    let upgradeAllowed: boolean;
    let cutoffQuality: string;
    let simpleCfg = isSimple ? baseCfg : null;

    if (isAnime) {
      const selectedAnime =
        animePresets.value.find((ap) => ap.id === form.preset) ?? animePresets.value[0];
      startStageId = selectedAnime?.start_stage ?? '1080p_web';
      targetStageId = selectedAnime?.target_stage ?? '1080p_web';
      upgradeAllowed = true;
      cutoffQuality = selectedAnime?.recommended_cutoff ?? 'WEBDL-1080p';
      if (isSimple && selectedAnime) {
        simpleCfg = {
          ...baseCfg,
          ...selectedAnime.config,
          avoid_groups: [...(selectedAnime.config.avoid_groups ?? [])],
          prefer_groups: [...(selectedAnime.config.prefer_groups ?? [])],
        };
      }
    } else {
      const presets = catalogPresets(catalog.value, form.media_type);
      const preset = presets.find((p) => p.id === form.preset) ?? presets[0];
      startStageId = preset?.startStage ?? '1080p_web';
      targetStageId = preset?.targetStage ?? '1080p_web';
      upgradeAllowed = startStageId !== targetStageId || form.preset !== 'tv_daily';
      const tStage = stages.find((s) => s.id === targetStageId) ?? stages[0];
      cutoffQuality = tStage?.canonical ?? 'WEBDL-1080p';
    }

    const sIdx = Math.max(0, stages.findIndex((s) => s.id === startStageId));
    const tIdx = Math.max(sIdx, stages.findIndex((s) => s.id === targetStageId));
    const includeRemux = Boolean(simpleCfg?.include_remux);
    const allowed: string[] = [];
    for (let i = sIdx; i <= tIdx; i++) {
      const stage = stages[i];
      if (stage) allowed.push(...stageDefaultAllowedTiers(stage, includeRemux));
    }

    const created = await createQualityProfile({
      name: form.name.trim(),
      default_label: form.default_label.trim() || null,
      media_type: form.media_type,
      language: 'any',
      mode: props.mode,
      upgrade_allowed: upgradeAllowed,
      cutoff_quality: cutoffQuality,
      min_format_score: 0,
      cutoff_format_score: 0,
      min_upgrade_increment: 1,
      qualities: defaultTiers(allowed, isSimple ? stages : undefined),
      format_scores: {},
      simple_config: simpleCfg,
    });
    form.name = '';
    form.default_label = '';
    defaultLabelTouched.value = false;
    emit('created', String(created.id), created.name);
  } catch (err) {
    modalError.value = err instanceof ApiClientError ? err.message : 'Failed to create profile.';
  } finally {
    creating.value = false;
  }
}
</script>

<template>
  <ArchitecturalModal
    :open="open"
    :title="`New ${mode === 'simple' ? 'Simple' : 'Advanced'} Profile`"
    size="md"
    :busy="creating"
    @close="emit('close')"
  >
    <form id="create-profile-form" class="space-y-3" @submit.prevent="submit">
      <p v-if="modalError" class="alert alert-err text-xs" role="alert">{{ modalError }}</p>
      <div v-if="mode === 'simple' && quickFillTemplates.length" class="space-y-1.5">
        <span class="micro-label block">Quick-Fill Starter Templates</span>
        <div class="flex flex-wrap gap-1.5">
          <button
            v-for="tpl in quickFillTemplates"
            :key="tpl.name"
            type="button"
            class="px-2.5 py-1 rounded-ui border border-border bg-bg hover:border-accent text-xs text-fg cursor-pointer"
            @click="applyQuickFill(tpl)"
          >
            {{ tpl.name }}
          </button>
        </div>
      </div>
      <label class="block space-y-1">
        <span class="micro-label">Profile Name</span>
        <input
          v-model="form.name"
          type="text"
          placeholder="e.g. 4K Living Room"
          class="field text-base sm:text-sm"
          required
        />
      </label>
      <label v-if="!lockedMediaType" class="block space-y-1">
        <span class="micro-label">Media Type</span>
        <select v-model="form.media_type" class="field text-base sm:text-sm">
          <option value="movie">Movies</option>
          <option value="series">TV Series</option>
          <option value="anime">Anime</option>
          <option value="any">Any (Movies &amp; TV)</option>
        </select>
      </label>
      <label class="block space-y-1">
        <span class="micro-label">Default Version Label (optional)</span>
        <input
          v-model="form.default_label"
          type="text"
          maxlength="64"
          placeholder="e.g. 4K HDR, 1080p, Anime"
          class="field text-base sm:text-sm"
          @input="defaultLabelTouched = true"
        />
      </label>
      <label class="block space-y-1">
        <span class="micro-label">Starting Preset</span>
        <select v-model="form.preset" class="field text-base sm:text-sm">
          <option v-for="opt in presetOptions" :key="opt.id" :value="opt.id">
            {{ opt.label }} — {{ opt.desc }}
          </option>
        </select>
      </label>
    </form>
    <template #footer>
      <button type="button" class="btn btn-sm" :disabled="creating" @click="emit('close')">
        Cancel
      </button>
      <button type="submit" form="create-profile-form" class="btn btn-sm btn-primary" :disabled="creating">
        <Loader2 v-if="creating" class="h-3.5 w-3.5 animate-spin" />
        <span>Create Profile</span>
      </button>
    </template>
  </ArchitecturalModal>
</template>
