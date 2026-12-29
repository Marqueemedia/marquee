<script setup lang="ts">
/**
 * Orchestrates Simple and Advanced quality profile editing, draft persistence, and debounced live release simulation.
 */
import { computed, onBeforeUnmount, ref, watch } from 'vue';
import ConfirmModal from '@/components/common/ConfirmModal.vue';
import {
  deleteQualityProfile,
  simulateQualityProfile,
  updateQualityProfile,
  type CustomFormatResponse,
  type QualityDefinitionResponse,
  type QualityProfileResponse,
  type SimulationResponse,
} from '@/api/quality';
import { ApiClientError } from '@/lib/api';
import { toFiniteInt, toFiniteNumber } from '@/lib/formUtils';
import type { VirtualMediaType } from '@/api/libraries';
import {
  catalogStages,
  defaultTiers,
  isCutoffAllowed,
  resolveEffectiveCutoff,
  stageGroupForTier,
  toDraft,
  useSimpleCatalog,
  type DraftState,
} from './editor/presets';
import ProfileSelectorBar from './editor/ProfileSelectorBar.vue';
import ProfileOutcomeBanner from './editor/ProfileOutcomeBanner.vue';
import SimpleModeEditor from './editor/SimpleModeEditor.vue';
import AdvancedModeEditor from './editor/AdvancedModeEditor.vue';
import LiveReleaseSimulator, { type SimulatorScenario } from './editor/LiveReleaseSimulator.vue';
import CreateProfileModal from './editor/CreateProfileModal.vue';

const props = defineProps<{
  mode: 'simple' | 'advanced';
  profiles: QualityProfileResponse[];
  formats: CustomFormatResponse[];
  definitions: QualityDefinitionResponse[];
  initialProfileId?: string | null;
  lockedMediaType?: VirtualMediaType | null;
}>();

const emit = defineEmits<{
  reload: [];
  openSync: [];
  openSizeLimits: [];
  definitionsUpdated: [definitions: QualityDefinitionResponse[]];
  notify: [message: string];
  error: [message: string];
}>();

const { catalog } = useSimpleCatalog();
const selectedId = ref<string>('');
const draft = ref<DraftState | null>(null);
const dirty = ref(false);
const saving = ref(false);
const deleting = ref(false);
const deleteError = ref<string | null>(null);
const showRawScores = ref(true);
const showAllProfiles = ref(false);
const showCreateModal = ref(false);
const pendingDelete = ref<DraftState | null>(null);
const pendingSwitchProfile = ref<QualityProfileResponse | null>(null);

const simulation = ref<SimulationResponse | null>(null);
const simulating = ref(false);
const simulationError = ref('');
const customReleaseTitle = ref('');
const customSizeGb = ref('8.5');
const scenario = ref<SimulatorScenario>('standard');
let simTimer: ReturnType<typeof setTimeout> | null = null;
let simRequestSeq = 0;

const modeProfiles = computed(() =>
  props.profiles.filter((p) => (props.mode === 'simple' ? p.mode === 'simple' : p.mode !== 'simple')),
);

function applyProfileSelection(profile: QualityProfileResponse): void {
  selectedId.value = String(profile.id);
  const stages = catalogStages(catalog.value, profile.media_type);
  const nextDraft = toDraft(profile, stages);
  let healedCutoff = false;
  if (
    nextDraft.mode === 'simple' &&
    nextDraft.qualities.some((q) => q.allowed) &&
    !isCutoffAllowed(nextDraft.qualities, nextDraft.cutoff_quality)
  ) {
    const resolved = resolveEffectiveCutoff(nextDraft.qualities, nextDraft.cutoff_quality, stages);
    if (resolved && resolved.toLowerCase() !== nextDraft.cutoff_quality.trim().toLowerCase()) {
      nextDraft.cutoff_quality = resolved;
      healedCutoff = true;
    }
  }
  draft.value = nextDraft;
  dirty.value = healedCutoff;
  simulationError.value = '';
  if (modeProfiles.value.length > 4) {
    showAllProfiles.value = false;
  }
  void runSimulation();
}

function selectProfile(profile: QualityProfileResponse): void {
  if (dirty.value && String(profile.id) !== selectedId.value) {
    pendingSwitchProfile.value = profile;
    return;
  }
  applyProfileSelection(profile);
}

function confirmDiscardAndSwitch(): void {
  if (!pendingSwitchProfile.value) return;
  const target = pendingSwitchProfile.value;
  pendingSwitchProfile.value = null;
  applyProfileSelection(target);
}

function selectProfileById(id: string): void {
  const match = modeProfiles.value.find((p) => String(p.id) === id);
  if (match) selectProfile(match);
}

watch(
  [modeProfiles, () => props.initialProfileId] as const,
  ([list, initial], oldVal) => {
    const prevInitial = oldVal?.[1];
    const initialChanged = Boolean(initial) && initial !== prevInitial;
    if (!list.length) {
      selectedId.value = '';
      draft.value = null;
      dirty.value = false;
      simulation.value = null;
      showAllProfiles.value = false;
      return;
    }
    if (!selectedId.value) {
      showAllProfiles.value = list.length <= 4;
    }
    const initialMatch = initial
      ? list.find((p) => String(p.id) === String(initial))
      : undefined;
    const currentMatch = selectedId.value
      ? list.find((p) => String(p.id) === selectedId.value)
      : undefined;
    const preferred =
      (initialChanged && initialMatch) ||
      currentMatch ||
      (!selectedId.value && initialMatch) ||
      list[0];
    if (!draft.value || String(preferred.id) !== selectedId.value) {
      if (dirty.value && currentMatch && String(preferred.id) !== selectedId.value) {
        pendingSwitchProfile.value = preferred;
      } else {
        applyProfileSelection(preferred);
      }
    } else if (!dirty.value) {
      applyProfileSelection(preferred);
    }
  },
  { immediate: true },
);

watch(catalog, (cat) => {
  if (!cat || !draft.value || draft.value.mode !== 'simple') return;
  const stages = catalogStages(cat, draft.value.media_type);
  if (!stages.length) return;
  for (const q of draft.value.qualities) {
    q.group = stageGroupForTier(stages, q.name);
  }
});

function markDirty(): void {
  dirty.value = true;
  scheduleSimulation();
}

function handleMediaTypeChange(): void {
  if (draft.value && draft.value.mode === 'simple') {
    const stages = catalogStages(catalog.value, draft.value.media_type);
    const validTierSet = new Set(stages.flatMap((s) => s.tiers.map((t) => t.toLowerCase())));
    let allowedNames = draft.value.qualities
      .filter((q) => q.allowed && (!validTierSet.size || validTierSet.has(q.name.toLowerCase())))
      .map((q) => q.name);
    if (!allowedNames.length) {
      const fallbackStage = stages.find((s) => s.id === '1080p_web') ?? stages[0];
      allowedNames = fallbackStage ? [...fallbackStage.tiers] : ['WEBDL-1080p'];
    }
    draft.value.qualities = defaultTiers(allowedNames, stages);
    const matchingStage =
      stages.find(
        (s) =>
          s.tiers.some((t) => t.toLowerCase() === draft.value!.cutoff_quality.toLowerCase()) &&
          s.tiers.some((t) => allowedNames.some((a) => a.toLowerCase() === t.toLowerCase())),
      ) ??
      stages.find((s) =>
        s.tiers.some((t) => allowedNames.some((a) => a.toLowerCase() === t.toLowerCase())),
      ) ??
      stages[0];
    if (matchingStage) {
      draft.value.cutoff_quality = matchingStage.canonical;
    }
    if (draft.value.media_type !== 'anime') {
      draft.value.simple_config.anime_preset = null;
      draft.value.simple_config.prefer_seadex = false;
    }
  }
  markDirty();
}

function discardDraft(): void {
  const original = modeProfiles.value.find((p) => String(p.id) === selectedId.value);
  if (original) applyProfileSelection(original);
}

function scheduleSimulation(): void {
  if (simTimer) clearTimeout(simTimer);
  simTimer = setTimeout(() => {
    void runSimulation();
  }, 180);
}

async function runSimulation(): Promise<void> {
  if (!draft.value) return;
  const seq = ++simRequestSeq;
  simulating.value = true;
  simulationError.value = '';
  try {
    const d = draft.value;
    const customTitle = customReleaseTitle.value.trim();
    const result = await simulateQualityProfile({
      draft_profile: {
        name: d.name.trim() || 'Quality Profile',
        media_type: d.media_type,
        language: d.language || 'any',
        mode: d.mode,
        upgrade_allowed: d.upgrade_allowed,
        cutoff_quality: d.cutoff_quality,
        min_format_score: toFiniteInt(d.min_format_score, 0),
        cutoff_format_score: d.mode === 'simple' ? 0 : toFiniteInt(d.cutoff_format_score, 0),
        min_upgrade_increment: toFiniteInt(d.min_upgrade_increment, 1, { min: 1 }),
        qualities: d.qualities,
        format_scores: d.format_scores,
        simple_config: d.mode === 'simple' ? d.simple_config : null,
      },
      custom_release_title: customTitle || null,
      custom_size_gb: customTitle ? toFiniteNumber(customSizeGb.value, 8.5, { min: 0.1 }) : null,
      runtime_mins: d.media_type === 'anime' ? 24 : d.media_type === 'series' ? 45 : 120,
      scenario: scenario.value,
    });
    if (seq === simRequestSeq) {
      simulation.value = result;
    }
  } catch (err) {
    if (seq === simRequestSeq) {
      simulationError.value =
        err instanceof ApiClientError ? err.message : 'Unable to evaluate profile simulation.';
    }
  } finally {
    if (seq === simRequestSeq) {
      simulating.value = false;
    }
  }
}

async function saveProfile(): Promise<void> {
  if (!draft.value) return;
  saving.value = true;
  try {
    const d = draft.value;
    await updateQualityProfile(d.id, {
      name: d.name.trim() || 'Quality Profile',
      media_type: d.media_type,
      language: d.language || 'any',
      mode: d.mode,
      upgrade_allowed: d.upgrade_allowed,
      cutoff_quality: d.cutoff_quality,
      min_format_score: toFiniteInt(d.min_format_score, 0),
      cutoff_format_score: d.mode === 'simple' ? 0 : toFiniteInt(d.cutoff_format_score, 0),
      min_upgrade_increment: toFiniteInt(d.min_upgrade_increment, 1, { min: 1 }),
      qualities: d.qualities,
      format_scores: d.format_scores,
      simple_config: d.mode === 'simple' ? d.simple_config : null,
    });
    dirty.value = false;
    emit('notify', `Saved "${d.name}".`);
    emit('reload');
  } catch (err) {
    emit('error', err instanceof ApiClientError ? err.message : 'Failed to save profile.');
  } finally {
    saving.value = false;
  }
}

async function confirmDelete(): Promise<void> {
  if (!pendingDelete.value) return;
  deleting.value = true;
  deleteError.value = null;
  try {
    await deleteQualityProfile(pendingDelete.value.id);
    emit('notify', `Deleted "${pendingDelete.value.name}".`);
    pendingDelete.value = null;
    deleteError.value = null;
    selectedId.value = '';
    draft.value = null;
    emit('reload');
  } catch (err) {
    deleteError.value = err instanceof ApiClientError ? err.message : 'Failed to delete profile.';
  } finally {
    deleting.value = false;
  }
}

function handleProfileCreated(id: string, name: string): void {
  showCreateModal.value = false;
  selectedId.value = id;
  emit('notify', `Created "${name}".`);
  emit('reload');
}

onBeforeUnmount(() => {
  if (simTimer) clearTimeout(simTimer);
});
</script>

<template>
  <div class="space-y-4">
    <ProfileSelectorBar
      :mode="mode"
      :profiles="modeProfiles"
      :selected-id="selectedId"
      :expanded="showAllProfiles"
      :show-raw-scores="showRawScores"
      @update:expanded="showAllProfiles = $event"
      @update:show-raw-scores="showRawScores = $event"
      @select="selectProfile"
      @select-by-id="selectProfileById"
      @open-sync="emit('openSync')"
      @open-create="showCreateModal = true"
    />

    <div v-if="draft" class="grid gap-4 lg:grid-cols-12 items-start">
      <div class="min-w-0 lg:col-span-7 space-y-4">
        <ProfileOutcomeBanner
          :draft="draft"
          :dirty="dirty"
          :saving="saving"
          :simulation="simulation"
          @dirty="markDirty"
          @media-type-change="handleMediaTypeChange"
          @discard="discardDraft"
          @save="saveProfile"
          @request-delete="deleteError = null; pendingDelete = draft"
        />

        <SimpleModeEditor
          v-if="draft.mode === 'simple'"
          :draft="draft"
          :definitions="definitions"
          @dirty="markDirty"
          @open-size-limits="emit('openSizeLimits')"
          @open-sync="emit('openSync')"
          @error="emit('error', $event)"
        />

        <AdvancedModeEditor
          v-else
          :draft="draft"
          :formats="formats"
          :definitions="definitions"
          :show-raw-scores="showRawScores"
          @dirty="markDirty"
          @reload="emit('reload')"
          @notify="emit('notify', $event)"
          @error="emit('error', $event)"
        />
      </div>

      <LiveReleaseSimulator
        :simulation="simulation"
        :simulating="simulating"
        :simulation-error="simulationError"
        :show-raw-scores="showRawScores"
        :custom-release-title="customReleaseTitle"
        :custom-size-gb="customSizeGb"
        :scenario="scenario"
        @update:custom-release-title="customReleaseTitle = $event"
        @update:custom-size-gb="customSizeGb = $event"
        @update:scenario="scenario = $event; runSimulation()"
        @run="runSimulation"
      />
    </div>

    <CreateProfileModal
      :open="showCreateModal"
      :mode="mode"
      :locked-media-type="lockedMediaType ?? null"
      @close="showCreateModal = false"
      @created="handleProfileCreated"
      @error="emit('error', $event)"
    />

    <ConfirmModal
      :open="pendingDelete !== null"
      title="Delete Quality Profile"
      :message="`Delete &quot;${pendingDelete?.name ?? ''}&quot;? Targets using it will fall back to the default profile.`"
      confirm-label="Delete"
      danger
      :busy="deleting"
      :error="deleteError"
      @confirm="confirmDelete"
      @close="pendingDelete = null; deleteError = null"
    />
    <ConfirmModal
      :open="pendingSwitchProfile !== null"
      title="Discard Unsaved Changes?"
      :message="`You have unsaved edits on &quot;${draft?.name ?? ''}&quot;. Switch to &quot;${pendingSwitchProfile?.name ?? ''}&quot; and discard them?`"
      confirm-label="Discard & Switch"
      danger
      :error="null"
      @confirm="confirmDiscardAndSwitch"
      @close="pendingSwitchProfile = null"
    />
  </div>
</template>
