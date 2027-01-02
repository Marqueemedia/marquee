<script setup lang="ts">
/**
 * Modal form for creating or editing a media version target (library, root folder, quality profile, monitoring, language, and edition).
 */
import { computed, onUnmounted, reactive, ref, watch } from 'vue';
import { AlertTriangle, Loader2, Sparkles } from 'lucide-vue-next';
import ArchitecturalModal from '@/components/primitives/ArchitecturalModal.vue';
import type { LibraryResponse } from '@/api/libraries';
import type { MediaType, SeriesType } from '@/api/media';
import type { QualityProfileResponse } from '@/api/quality';
import {
  evaluateRouting,
  type EvaluateRoutingResponse,
  type RoutingSuggestionResponse,
} from '@/api/routing';
import type { TagResponse } from '@/api/tags';
import {
  createTarget,
  updateTarget,
  type MinimumAvailability,
  type MonitorPreset,
  type RoutingMode,
  type VersionTargetDetailResponse,
} from '@/api/targets';
import { ApiClientError } from '@/lib/api';
import { sanitizeFolderName } from '@/lib/format';
import { qualityProfileOptionLabel } from '@/lib/quality';
import {
  EDITION_PRESETS,
  MONITOR_NEW_ITEMS_OPTIONS,
  TARGET_LANGUAGE_OPTIONS,
  suggestLabelFromTargetingFields,
} from '@/lib/targets';

const props = defineProps<{
  open: boolean;
  mode: 'create' | 'edit';
  editingTarget: VersionTargetDetailResponse | null;
  mediaItemId: string;
  mediaType: MediaType;
  seriesType?: SeriesType | null;
  mediaTitle: string;
  targets: VersionTargetDetailResponse[];
  libraries: LibraryResponse[];
  compatibleLibraries: LibraryResponse[];
  profiles: QualityProfileResponse[];
  tags: TagResponse[];
  canManage: boolean;
  canGrab: boolean;
}>();

const emit = defineEmits<{
  close: [];
  saved: [targetId: string];
  routingSuggestion: [payload: { targetId: string; suggestion: RoutingSuggestionResponse }];
}>();

const saving = ref(false);
const formError = ref('');

const form = reactive({
  id: '',
  library_id: '',
  root_folder_id: '',
  label: 'Standard',
  edition: '',
  preferred_language: '',
  folder_path: '',
  quality_profile_id: '',
  minimum_availability: 'released' as MinimumAvailability,
  monitor_preset: 'all' as MonitorPreset,
  monitor_new_items: 'all' as 'all' | 'none',
  use_season_folders: true,
  monitored: true,
  search_on_add: false,
  tag_ids: [] as string[],
  routing_mode: 'auto' as RoutingMode,
});

const selectedLibrary = computed(
  () => props.libraries.find((l) => String(l.id) === form.library_id) ?? null,
);
const availableRootFolders = computed(() => selectedLibrary.value?.root_folders ?? []);
const compatibleProfiles = computed(() =>
  props.profiles.filter(
    (p) =>
      p.media_type === 'any' ||
      p.media_type === props.mediaType ||
      (form.quality_profile_id !== '' && String(p.id) === form.quality_profile_id),
  ),
);
const editionPlaceholder = computed(() =>
  props.mediaType === 'movie'
    ? "Director's Cut, Extended, IMAX..."
    : 'Uncensored, Remastered, Blu-ray Cut...',
);
const labelPlaceholder = computed(() => {
  if (props.mediaType === 'anime') return 'e.g. 1080p Subbed, Dual Audio';
  if (props.mediaType === 'series') return 'e.g. 4K, 1080p, Daily';
  return 'e.g. 4K Remux, 1080p';
});

const labelTouched = ref(false);
const tagsTouched = ref(false);
const profileTouched = ref(false);
const dailyDefaultApplied = ref(false);
const destinationOverridden = ref(false);
const evalResult = ref<EvaluateRoutingResponse | null>(null);
const evaluatingRouting = ref(false);
let evalSeq = 0;
let applyingRoutingEval = false;
let editionEvalTimer: ReturnType<typeof setTimeout> | null = null;

onUnmounted(() => {
  if (editionEvalTimer !== null) clearTimeout(editionEvalTimer);
});

const destLibrarySiblings = computed(() => {
  if (props.mode !== 'create' || !form.library_id) return [];
  return props.targets.filter((t) => String(t.summary.library_id) === form.library_id);
});

async function runLiveRoutingEval(): Promise<void> {
  if (!props.open || props.mode !== 'create') return;
  const seq = ++evalSeq;
  evaluatingRouting.value = true;
  try {
    const res = await evaluateRouting({
      stage: 'add',
      media_item_id: props.mediaItemId,
      media_type: props.mediaType,
      quality_profile_id: form.quality_profile_id || null,
      tag_ids: form.tag_ids,
      edition: form.edition.trim() || null,
    });
    if (seq !== evalSeq || !props.open) return;
    evalResult.value = res;
    if (res.evaluation.matched_rule_id && res.evaluation.target_library_id && !destinationOverridden.value) {
      applyingRoutingEval = true;
      try {
        form.library_id = String(res.evaluation.target_library_id);
        if (res.evaluation.target_root_folder_id) {
          form.root_folder_id = String(res.evaluation.target_root_folder_id);
        }
        if (!labelTouched.value) {
          form.label = defaultLabelForCreate();
        }
        form.routing_mode = 'auto';
      } finally {
        applyingRoutingEval = false;
      }
    } else if (!labelTouched.value) {
      form.label = defaultLabelForCreate();
    }
  } catch {
    if (seq === evalSeq) evalResult.value = null;
  } finally {
    if (seq === evalSeq) evaluatingRouting.value = false;
  }
}

function onManualDestinationChange(): void {
  if (props.mode !== 'create') return;
  destinationOverridden.value = true;
  form.routing_mode = 'pinned';
}

function profileDefaultLabelFor(profileId: string): string {
  if (!profileId) return '';
  return (props.profiles.find((p) => String(p.id) === profileId)?.default_label ?? '').trim();
}

function disambiguateLabel(candidate: string): string {
  const base = candidate.trim().slice(0, 64) || 'Standard';
  if (!form.library_id) return base;
  const taken = new Set(
    props.targets
      .filter((t) => String(t.summary.library_id) === form.library_id)
      .map((t) => t.summary.label.trim().toLowerCase()),
  );
  if (!taken.has(base.toLowerCase())) return base;
  for (let i = 2; i <= 999; i += 1) {
    const suffix = ` #${i}`;
    const trimmedBase = base.slice(0, Math.max(0, 64 - suffix.length)).trimEnd();
    const next = `${trimmedBase}${suffix}`;
    if (!taken.has(next.toLowerCase())) return next;
  }
  return base;
}

function defaultLabelForCreate(): string {
  const fromTargeting = suggestLabelFromTargetingFields(form.edition, form.preferred_language);
  if (fromTargeting) return disambiguateLabel(fromTargeting);
  const fromRule = evalResult.value?.evaluation.default_label?.trim();
  if (fromRule && !destinationOverridden.value) return disambiguateLabel(fromRule);
  const fromProfile = profileDefaultLabelFor(form.quality_profile_id);
  if (fromProfile) return disambiguateLabel(fromProfile);
  const existingLibIds = new Set(props.targets.map((t) => String(t.summary.library_id)));
  const isDifferentLibrary =
    selectedLibrary.value !== null &&
    props.targets.length > 0 &&
    !existingLibIds.has(String(selectedLibrary.value.id));
  if (isDifferentLibrary && selectedLibrary.value) {
    return disambiguateLabel(selectedLibrary.value.name);
  }
  return disambiguateLabel(props.targets.length === 0 ? 'Standard' : '4K');
}

function hydrateCreateForm(): void {
  formError.value = '';
  labelTouched.value = false;
  tagsTouched.value = false;
  profileTouched.value = false;
  dailyDefaultApplied.value = false;
  destinationOverridden.value = false;
  evalResult.value = null;
  const existingLibIds = new Set(props.targets.map((t) => String(t.summary.library_id)));
  const defaultLib =
    props.compatibleLibraries.find((l) => !existingLibIds.has(String(l.id))) ??
    props.compatibleLibraries[0] ??
    null;
  form.id = '';
  form.library_id = defaultLib ? String(defaultLib.id) : '';
  form.root_folder_id = defaultLib?.root_folders[0] ? String(defaultLib.root_folders[0].id) : '';
  form.edition = '';
  form.preferred_language = '';
  form.folder_path = sanitizeFolderName(props.mediaTitle);
  const isDaily = props.mediaType !== 'movie' && props.seriesType === 'daily';
  const libDailyId =
    isDaily && defaultLib?.default_daily_quality_profile_id
      ? String(defaultLib.default_daily_quality_profile_id)
      : '';
  dailyDefaultApplied.value = Boolean(libDailyId);
  form.quality_profile_id =
    libDailyId ||
    (defaultLib?.default_quality_profile_id
      ? String(defaultLib.default_quality_profile_id)
      : compatibleProfiles.value[0]
        ? String(compatibleProfiles.value[0].id)
        : '');
  form.label = defaultLabelForCreate();
  form.minimum_availability = (defaultLib?.default_minimum_availability ?? 'released') as MinimumAvailability;
  form.monitor_preset = (defaultLib?.default_monitor_preset ?? 'all') as MonitorPreset;
  form.monitor_new_items = 'all';
  form.use_season_folders = defaultLib?.default_use_season_folders ?? true;
  form.monitored = true;
  form.search_on_add = false;
  form.tag_ids = (defaultLib?.default_tags ?? []).map((t) => String(t.id));
  form.routing_mode = 'auto';
  void runLiveRoutingEval();
}

function hydrateEditForm(target: VersionTargetDetailResponse): void {
  formError.value = '';
  evalResult.value = null;
  const s = target.summary;
  form.id = String(s.id);
  form.library_id = String(s.library_id);
  form.root_folder_id = String(s.root_folder_id);
  form.label = s.label;
  form.edition = s.edition ?? '';
  form.preferred_language = s.preferred_language ?? '';
  form.folder_path = s.folder_path;
  form.quality_profile_id = s.quality_profile_id ? String(s.quality_profile_id) : '';
  form.minimum_availability = s.minimum_availability;
  form.monitor_preset = s.monitor_preset;
  form.monitor_new_items = (s.monitor_new_items ?? 'all') as 'all' | 'none';
  form.use_season_folders = s.use_season_folders;
  form.monitored = s.monitored;
  form.tag_ids = s.tag_ids.map((id) => String(id));
  form.routing_mode = s.routing_mode ?? 'auto';
}

watch(
  () => [props.open, props.mode, props.editingTarget?.summary.id] as const,
  ([isOpen, mode]) => {
    if (!isOpen) {
      evalSeq += 1;
      if (editionEvalTimer !== null) {
        clearTimeout(editionEvalTimer);
        editionEvalTimer = null;
      }
      return;
    }
    if (mode === 'create') {
      hydrateCreateForm();
    } else if (props.editingTarget) {
      hydrateEditForm(props.editingTarget);
    }
  },
  { immediate: true },
);

watch(
  () => form.quality_profile_id,
  () => {
    if (props.open && props.mode === 'create' && !labelTouched.value) {
      form.label = defaultLabelForCreate();
    }
  },
);

watch(
  () => [form.quality_profile_id, form.tag_ids.join(',')],
  () => {
    if (props.open && props.mode === 'create') {
      void runLiveRoutingEval();
    }
  },
);

function suggestLabelFromTargeting(): void {
  if (props.mode !== 'create' || labelTouched.value) return;
  form.label = defaultLabelForCreate();
}

function selectEditionPreset(preset: string): void {
  form.edition = form.edition.trim().toLowerCase() === preset.toLowerCase() ? '' : preset;
  suggestLabelFromTargeting();
}

watch(
  () => form.edition,
  () => {
    if (!props.open || props.mode !== 'create') return;
    suggestLabelFromTargeting();
    if (editionEvalTimer !== null) clearTimeout(editionEvalTimer);
    editionEvalTimer = setTimeout(() => {
      editionEvalTimer = null;
      void runLiveRoutingEval();
    }, 250);
  },
);

watch(
  () => form.preferred_language,
  () => {
    if (!props.open || props.mode !== 'create') return;
    suggestLabelFromTargeting();
  },
);

watch(
  () => form.library_id,
  () => {
    const roots = availableRootFolders.value;
    if (roots.length && !roots.some((r) => String(r.id) === form.root_folder_id)) {
      form.root_folder_id = String(roots[0]!.id);
    }
    if (props.mode === 'create' && !tagsTouched.value && selectedLibrary.value) {
      form.tag_ids = (selectedLibrary.value.default_tags ?? []).map((t) => String(t.id));
    }
    if (props.mode === 'create' && !profileTouched.value && selectedLibrary.value) {
      const isDaily = props.mediaType !== 'movie' && props.seriesType === 'daily';
      if (isDaily && selectedLibrary.value.default_daily_quality_profile_id) {
        form.quality_profile_id = String(selectedLibrary.value.default_daily_quality_profile_id);
        dailyDefaultApplied.value = true;
      } else if (selectedLibrary.value.default_quality_profile_id) {
        form.quality_profile_id = String(selectedLibrary.value.default_quality_profile_id);
        dailyDefaultApplied.value = false;
      } else {
        dailyDefaultApplied.value = false;
      }
    }
    if (!applyingRoutingEval && props.mode === 'create' && !labelTouched.value && selectedLibrary.value) {
      form.label = defaultLabelForCreate();
    }
  },
);

function toggleTag(tagId: string): void {
  tagsTouched.value = true;
  const idx = form.tag_ids.indexOf(tagId);
  if (idx >= 0) form.tag_ids.splice(idx, 1);
  else form.tag_ids.push(tagId);
}

async function submitTarget(): Promise<void> {
  if (!props.canManage || saving.value) return;
  if (!form.folder_path.trim()) {
    formError.value = 'Folder path is required.';
    return;
  }
  saving.value = true;
  formError.value = '';
  try {
    if (props.mode === 'create') {
      if (!form.library_id || !form.root_folder_id) {
        formError.value = 'Select a library and root folder.';
        saving.value = false;
        return;
      }
      const created = await createTarget(props.mediaItemId, {
        library_id: form.library_id,
        root_folder_id: form.root_folder_id,
        folder_path: form.folder_path.trim(),
        label: form.label.trim() || null,
        edition: form.edition.trim() || null,
        preferred_language: form.preferred_language.trim() || null,
        quality_profile_id: form.quality_profile_id || null,
        minimum_availability: form.minimum_availability,
        monitor_preset: form.monitor_preset,
        monitor_new_items: form.monitor_new_items,
        use_season_folders: form.use_season_folders,
        monitored: form.monitored,
        search_on_add: props.canGrab ? form.search_on_add : false,
        tag_ids: form.tag_ids,
        inherit_library_defaults: !form.quality_profile_id,
        inherit_library_default_tags: !tagsTouched.value,
        routing_mode: form.routing_mode,
        routed_by_rule_id:
          form.routing_mode === 'auto' && evalResult.value?.evaluation.matched_rule_id
            ? String(evalResult.value.evaluation.matched_rule_id)
            : null,
      });
      emit('close');
      emit('saved', String(created.summary.id));
    } else {
      const updated = await updateTarget(form.id, {
        label: form.label.trim() || 'Standard',
        edition: form.edition.trim() || null,
        preferred_language: form.preferred_language.trim() || null,
        folder_path: form.folder_path.trim(),
        quality_profile_id: form.quality_profile_id || null,
        root_folder_id: form.root_folder_id || null,
        minimum_availability: form.minimum_availability,
        monitor_preset: form.monitor_preset,
        monitor_new_items: form.monitor_new_items,
        use_season_folders: form.use_season_folders,
        monitored: form.monitored,
        tag_ids: form.tag_ids,
        routing_mode: form.routing_mode,
      });
      emit('close');
      if (updated.routing_suggestion) {
        emit('routingSuggestion', {
          targetId: form.id,
          suggestion: updated.routing_suggestion,
        });
      }
      emit('saved', form.id);
    }
  } catch (err) {
    formError.value = err instanceof ApiClientError ? err.message : 'Failed to save version target.';
  } finally {
    saving.value = false;
  }
}
</script>

<template>
  <ArchitecturalModal
    :open="open"
    :title="mode === 'create' ? 'Add Version Target' : 'Edit Version Target'"
    :subtitle="mediaTitle"
    size="md"
    :busy="saving"
    @close="emit('close')"
  >
    <form id="version-target-form" class="space-y-4" @submit.prevent="submitTarget">
      <div class="grid grid-cols-1 sm:grid-cols-2 gap-3">
        <label class="block space-y-1">
          <span class="micro-label">Quality Profile</span>
          <select
            v-model="form.quality_profile_id"
            class="field text-base sm:text-sm"
            @change="profileTouched = true; dailyDefaultApplied = false"
          >
            <option value="">None</option>
            <option v-for="p in compatibleProfiles" :key="String(p.id)" :value="String(p.id)">
              {{ qualityProfileOptionLabel(p) }}
            </option>
          </select>
          <span v-if="dailyDefaultApplied" class="block text-[11px] text-accent">
            Auto-selected library's Daily Show default profile.
          </span>
        </label>
        <label class="block space-y-1">
          <span class="micro-label">Target Audio Language</span>
          <select v-model="form.preferred_language" class="field text-base sm:text-sm">
            <option value="">Inherit Quality Profile</option>
            <option v-for="lang in TARGET_LANGUAGE_OPTIONS" :key="lang" :value="lang">
              {{ lang }}
            </option>
          </select>
        </label>
      </div>

      <div class="space-y-1.5">
        <label class="block space-y-1">
          <span class="micro-label">Edition (optional)</span>
          <input
            v-model="form.edition"
            type="text"
            class="field text-base sm:text-sm"
            :placeholder="editionPlaceholder"
          />
        </label>
        <div v-if="mediaType === 'movie'" class="flex flex-wrap gap-1.5">
          <button
            v-for="preset in EDITION_PRESETS"
            :key="preset"
            type="button"
            class="px-2 py-0.5 text-[11px] font-mono border rounded-chip transition-colors cursor-pointer"
            :class="
              form.edition.trim().toLowerCase() === preset.toLowerCase()
                ? 'border-accent bg-accent text-accent-fg'
                : 'border-border bg-bg text-muted hover:border-border-strong hover:text-fg'
            "
            @click="selectEditionPreset(preset)"
          >
            {{ preset }}
          </button>
        </div>
        <p
          v-if="form.preferred_language || form.edition.trim()"
          class="text-[11px] text-muted"
        >
          Strict targeting: Auto Search and RSS will search for and require
          <strong v-if="form.preferred_language">{{ form.preferred_language }} audio</strong>
          <span v-if="form.preferred_language && form.edition.trim()"> and </span>
          <strong v-if="form.edition.trim()">{{ form.edition.trim() }}</strong>
          (bare MULTI or mismatched cuts are rejected).
        </p>
      </div>

      <div v-if="tags.length > 0" class="space-y-1.5">
        <span class="micro-label">Tags</span>
        <div class="flex flex-wrap gap-1.5">
          <button
            v-for="tag in tags"
            :key="String(tag.id)"
            type="button"
            class="px-2 py-1 text-xs font-mono border rounded-chip transition-colors cursor-pointer"
            :class="
              form.tag_ids.includes(String(tag.id))
                ? 'border-accent bg-accent text-accent-fg'
                : 'border-border bg-bg text-fg hover:border-border-strong'
            "
            @click="toggleTag(String(tag.id))"
          >
            #{{ tag.name }}
          </button>
        </div>
      </div>

      <div
        v-if="mode === 'create' && (evaluatingRouting || evalResult?.evaluation.matched_rule_name || destinationOverridden)"
        class="flex flex-wrap items-center justify-between gap-2 px-3 py-2 border rounded-ui text-xs"
        :class="
          destinationOverridden
            ? 'border-border bg-obi text-muted'
            : 'border-accent/40 bg-accent-soft text-accent'
        "
      >
        <div class="flex items-center gap-1.5 min-w-0">
          <Loader2 v-if="evaluatingRouting" class="h-3.5 w-3.5 animate-spin shrink-0" />
          <Sparkles v-else class="h-3.5 w-3.5 shrink-0" />
          <span v-if="destinationOverridden">
            Manual override · Target will be <strong>Pinned</strong> to selected library
          </span>
          <span v-else-if="evalResult?.evaluation.matched_rule_name" class="truncate">
            Matched rule: <strong>{{ evalResult.evaluation.matched_rule_name }}</strong>
          </span>
          <span v-else>Evaluating routing rules…</span>
        </div>
        <button
          v-if="destinationOverridden && evalResult?.evaluation.matched_rule_id"
          type="button"
          class="underline text-xs text-accent cursor-pointer shrink-0"
          @click="destinationOverridden = false; void runLiveRoutingEval()"
        >
          Use rule
        </button>
      </div>

      <div v-if="mode === 'create'" class="grid grid-cols-1 sm:grid-cols-2 gap-3">
        <label class="block space-y-1">
          <span class="micro-label">Library</span>
          <select
            v-model="form.library_id"
            class="field text-base sm:text-sm"
            required
            @change="onManualDestinationChange"
          >
            <option v-for="lib in compatibleLibraries" :key="String(lib.id)" :value="String(lib.id)">
              {{ lib.name }}
            </option>
          </select>
        </label>
        <label class="block space-y-1">
          <span class="micro-label">Root Folder</span>
          <select
            v-model="form.root_folder_id"
            class="field text-base sm:text-sm"
            required
            @change="onManualDestinationChange"
          >
            <option v-for="rf in availableRootFolders" :key="String(rf.id)" :value="String(rf.id)">
              {{ rf.path }}
            </option>
          </select>
        </label>
      </div>

      <label v-else-if="availableRootFolders.length > 0" class="block space-y-1">
        <span class="micro-label">Root Folder</span>
        <select
          v-model="form.root_folder_id"
          class="field text-base sm:text-sm"
          required
        >
          <option v-for="rf in availableRootFolders" :key="String(rf.id)" :value="String(rf.id)">
            {{ rf.path }}
          </option>
        </select>
      </label>

      <div
        v-if="destLibrarySiblings.length > 0"
        class="flex items-start gap-2 border border-warn/40 bg-warn-soft px-3 py-2 rounded-ui text-xs text-warn"
      >
        <AlertTriangle class="h-3.5 w-3.5 shrink-0 mt-0.5" />
        <span>
          This library already has {{ destLibrarySiblings.length }} version target(s)
          ({{ destLibrarySiblings.map((s) => s.summary.label).join(', ') }}).
          Adding another will create a coexisting version.
        </span>
      </div>

      <div class="grid grid-cols-1 sm:grid-cols-2 gap-3">
        <label class="block space-y-1">
          <span class="micro-label">Version Label</span>
          <input
            v-model="form.label"
            type="text"
            class="field text-base sm:text-sm"
            :placeholder="labelPlaceholder"
            required
            @input="labelTouched = true"
          />
        </label>
        <label class="block space-y-1">
          <span class="micro-label">Routing Mode</span>
          <select v-model="form.routing_mode" class="field text-base sm:text-sm">
            <option value="auto">Auto (follow rules)</option>
            <option value="pinned">Pinned (stay in library)</option>
          </select>
        </label>
      </div>

      <label class="block space-y-1">
        <span class="micro-label">Folder Path</span>
        <input
          v-model="form.folder_path"
          type="text"
          class="field font-mono text-base sm:text-sm"
          required
        />
      </label>

      <div class="grid grid-cols-1 sm:grid-cols-2 gap-3">
        <label v-if="mediaType === 'movie'" class="block space-y-1">
          <span class="micro-label">Minimum Availability</span>
          <select v-model="form.minimum_availability" class="field text-base sm:text-sm">
            <option value="announced">Announced</option>
            <option value="in_cinemas">In Cinemas</option>
            <option value="released">Released</option>
          </select>
        </label>

        <label v-else class="block space-y-1">
          <span class="micro-label">Monitor Preset</span>
          <select v-model="form.monitor_preset" class="field text-base sm:text-sm">
            <option value="all">All Episodes</option>
            <option value="future">Future Episodes</option>
            <option value="missing">Missing Episodes</option>
            <option value="existing">Existing Episodes</option>
            <option value="first_season">First Season</option>
            <option value="latest_season">Latest Season</option>
            <option value="pilot">Pilot Episode</option>
            <option value="none">None</option>
          </select>
        </label>
        <label v-if="mediaType !== 'movie'" class="block space-y-1">
          <span class="micro-label">Monitor New Seasons/Episodes</span>
          <select v-model="form.monitor_new_items" class="field text-base sm:text-sm">
            <option v-for="opt in MONITOR_NEW_ITEMS_OPTIONS" :key="opt.value" :value="opt.value">
              {{ opt.label }}
            </option>
          </select>
        </label>
      </div>

      <div class="flex flex-wrap items-center gap-4 pt-1">
        <label class="inline-flex items-center gap-2 text-sm text-fg cursor-pointer">
          <input v-model="form.monitored" type="checkbox" class="accent-[var(--accent)]" />
          <span>Monitored</span>
        </label>
        <label v-if="mediaType !== 'movie'" class="inline-flex items-center gap-2 text-sm text-fg cursor-pointer">
          <input v-model="form.use_season_folders" type="checkbox" class="accent-[var(--accent)]" />
          <span>Use Season Folders</span>
        </label>
        <label
          v-if="mode === 'create' && canGrab"
          class="inline-flex items-center gap-2 text-sm text-fg cursor-pointer"
        >
          <input v-model="form.search_on_add" type="checkbox" class="accent-[var(--accent)]" />
          <span>Search on Add</span>
        </label>
      </div>

      <p v-if="formError" class="alert alert-err" role="alert">{{ formError }}</p>
    </form>

    <template #footer>
      <button type="button" class="btn" :disabled="saving" @click="emit('close')">
        Cancel
      </button>
      <button type="submit" form="version-target-form" class="btn btn-primary" :disabled="saving">
        <Loader2 v-if="saving" class="h-3.5 w-3.5 animate-spin" />
        <span>{{ mode === 'create' ? 'Create Target' : 'Save Changes' }}</span>
      </button>
    </template>
  </ArchitecturalModal>
</template>
