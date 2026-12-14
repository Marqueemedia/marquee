<script setup lang="ts">
import { Loader2 } from 'lucide-vue-next';
import { computed, onMounted, reactive, ref, watch } from 'vue';
import ArchitecturalModal from '@/components/primitives/ArchitecturalModal.vue';
import {
  createQualityProfile,
  listAnimePresets,
  type AnimeSimplePreset,
} from '@/api/quality';
import type { VirtualMediaType } from '@/api/libraries';
import { ApiClientError } from '@/lib/api';
import {
  ANIME_PRESETS_FALLBACK,
  MOVIE_PRESETS,
  MOVIE_STAGES,
  QUICK_FILL_TEMPLATES,
  TV_PRESETS,
  TV_STAGES,
  defaultSimpleConfig,
  defaultTiers,
} from './presets';

const props = defineProps<{
  open: boolean;
  mode: 'simple' | 'advanced';
}>();

const emit = defineEmits<{
  close: [];
  created: [id: string, name: string];
  error: [message: string];
}>();

const creating = ref(false);
const modalError = ref('');
const animePresets = ref<AnimeSimplePreset[]>(ANIME_PRESETS_FALLBACK);
const form = reactive({
  name: '',
  media_type: 'movie' as VirtualMediaType,
  preset: 'movie_1080p',
});
let applyingTemplate = false;

const presetOptions = computed(() => {
  if (form.media_type === 'anime') {
    return animePresets.value.map((ap) => ({
      id: ap.id,
      label: ap.name,
      desc: ap.recommended_cutoff === 'Bluray-1080p' ? '1080p WEB → 1080p Disc' : '1080p WEB',
    }));
  }
  return form.media_type === 'series' ? TV_PRESETS : MOVIE_PRESETS;
});

function applyQuickFill(tpl: (typeof QUICK_FILL_TEMPLATES)[number]): void {
  applyingTemplate = true;
  form.name = tpl.name;
  form.media_type = tpl.media;
  form.preset = tpl.preset;
  applyingTemplate = false;
}

watch(
  () => props.open,
  (isOpen) => {
    if (!isOpen) return;
    modalError.value = '';
    applyingTemplate = true;
    form.name = '';
    form.media_type = 'movie';
    form.preset = 'movie_1080p';
    applyingTemplate = false;
  },
);

watch(
  () => form.media_type,
  (mt) => {
    if (applyingTemplate) return;
    if (mt === 'anime') {
      form.preset = animePresets.value[0]?.id ?? 'subbed_fast';
    } else if (mt === 'series') {
      form.preset = 'tv_airnight';
    } else {
      form.preset = 'movie_1080p';
    }
  },
  { flush: 'sync' },
);

onMounted(() => {
  void listAnimePresets()
    .then((list) => {
      if (list.length) animePresets.value = list;
    })
    .catch(() => {});
});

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
    const isTv = form.media_type === 'series' || isAnime;
    const stages = isTv ? TV_STAGES : MOVIE_STAGES;

    let startStageId: string;
    let targetStageId: string;
    let upgradeAllowed: boolean;
    let cutoffQuality: string;
    let simpleCfg = isSimple ? defaultSimpleConfig(true) : null;

    if (isAnime) {
      const selectedAnime =
        animePresets.value.find((ap) => ap.id === form.preset) ?? animePresets.value[0];
      startStageId = '1080p_web';
      targetStageId =
        selectedAnime?.recommended_cutoff === 'Bluray-1080p' ? '1080p_bluray' : '1080p_web';
      upgradeAllowed = true;
      cutoffQuality = selectedAnime?.recommended_cutoff ?? 'WEBDL-1080p';
      if (isSimple && selectedAnime) {
        simpleCfg = {
          ...defaultSimpleConfig(true),
          ...selectedAnime.config,
          avoid_groups: [...(selectedAnime.config.avoid_groups ?? [])],
          prefer_groups: [...(selectedAnime.config.prefer_groups ?? [])],
        };
      }
    } else {
      const presets = isTv ? TV_PRESETS : MOVIE_PRESETS;
      const preset = presets.find((p) => p.id === form.preset) ?? presets[0];
      startStageId = preset.startStage;
      targetStageId = preset.targetStage;
      upgradeAllowed = preset.startStage !== preset.targetStage;
      const tStage = stages.find((s) => s.id === targetStageId) ?? stages[0];
      cutoffQuality = tStage.canonical;
    }

    const sIdx = Math.max(
      0,
      stages.findIndex((s) => s.id === startStageId),
    );
    const tIdx = Math.max(
      sIdx,
      stages.findIndex((s) => s.id === targetStageId),
    );
    const allowed: string[] = [];
    for (let i = sIdx; i <= tIdx; i++) allowed.push(...stages[i].tiers);

    const created = await createQualityProfile({
      name: form.name.trim(),
      media_type: form.media_type,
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
    :title="`New ${mode === 'simple' ? 'Simple Lifecycle' : 'Advanced'} Profile`"
    size="md"
    :busy="creating"
    @close="emit('close')"
  >
    <form id="create-profile-form" class="space-y-3" @submit.prevent="submit">
      <p v-if="modalError" class="alert alert-err text-xs" role="alert">{{ modalError }}</p>
      <div v-if="mode === 'simple'" class="space-y-1.5">
        <span class="micro-label block">Quick-Fill Starter Templates</span>
        <div class="flex flex-wrap gap-1.5">
          <button
            v-for="tpl in QUICK_FILL_TEMPLATES"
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
      <label class="block space-y-1">
        <span class="micro-label">Media Type</span>
        <select v-model="form.media_type" class="field text-base sm:text-sm">
          <option value="movie">Movies</option>
          <option value="series">TV Series</option>
          <option value="anime">Anime</option>
          <option value="any">Any (Movies &amp; TV)</option>
        </select>
      </label>
      <label class="block space-y-1">
        <span class="micro-label">Starting Preset</span>
        <select v-model="form.preset" class="field text-base sm:text-sm">
          <option
            v-for="p in presetOptions"
            :key="p.id"
            :value="p.id"
          >
            {{ p.label }} — {{ p.desc }}
          </option>
        </select>
      </label>
    </form>
    <template #footer>
      <button type="button" class="btn" :disabled="creating" @click="emit('close')">Cancel</button>
      <button type="submit" form="create-profile-form" class="btn btn-primary" :disabled="creating">
        <Loader2 v-if="creating" class="h-3.5 w-3.5 animate-spin" />
        <span>Create</span>
      </button>
    </template>
  </ArchitecturalModal>
</template>
