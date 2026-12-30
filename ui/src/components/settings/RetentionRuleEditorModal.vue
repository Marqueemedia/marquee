<script setup lang="ts">
/**
 * Context-aware Retention Rule create/edit modal for `/settings/retention`.
 *
 * Owns full `RetentionRuleSpec` form state including Scope (media types, libraries, quality
 * profiles, include/exclude tags), Conditions (import/release/watch age, size, IMDb rating,
 * request provenance, watchlist exclusion, and episodic-only series conditions), Trigger mode,
 * and Action-specific controls (`prune_target`, `downgrade_to_sibling`, `rolling_series_window`).
 * RBAC: caller gates opening/saving on `system.settings` + `library.delete` + `canWrite`.
 */
import { computed, ref, watch } from 'vue';
import { useI18n } from 'vue-i18n';
import ArchitecturalModal from '@/components/primitives/ArchitecturalModal.vue';
import type { LibraryResponse } from '@/api/libraries';
import type { QualityProfileResponse } from '@/api/quality';
import type {
  RetentionActionKind,
  RetentionRuleSpec,
  RetentionTriggerMode,
  SaveRetentionRuleBody,
} from '@/api/retention';
import type { TagResponse } from '@/api/tags';
import { qualityProfileOptionLabel } from '@/lib/quality';

const MEDIA_TYPE_OPTIONS = [
  { value: 'movie', label: 'Movies' },
  { value: 'series', label: 'TV Series' },
  { value: 'anime', label: 'Anime' },
] as const;

type WatchedByRequesterValue = '' | 'all_requesters' | 'any_requester' | 'unrequested_only';
type WasRequestedChoice = 'any' | 'true' | 'false';

const props = withDefaults(
  defineProps<{
    open: boolean;
    editingId: number | null;
    initialName: string;
    initialEnabled: boolean;
    initialDryRun: boolean;
    initialPriority: number;
    initialRule: RetentionRuleSpec | null;
    libraries: LibraryResponse[];
    profiles: QualityProfileResponse[];
    tags: TagResponse[];
    saving?: boolean;
  }>(),
  { saving: false },
);

const emit = defineEmits<{
  close: [];
  save: [body: SaveRetentionRuleBody];
}>();

const { t } = useI18n();

const formName = ref('');
const formEnabled = ref(true);
const formDryRun = ref(true);
const formPriority = ref(10);
const formTriggerMode = ref<RetentionTriggerMode>('scheduled');
const formTriggerFreeGb = ref<string | number>('');
const formTargetFreeGb = ref<string | number>('');
const formGraceDays = ref(14);
const formActionKind = ref<RetentionActionKind>('prune_target');
const formKeepUnmonitored = ref(false);
const formKeepNewestEpisodes = ref<string | number>('');
const formEnsureSiblingLibraryId = ref('');
const formEnsureSiblingProfileId = ref('');
const formRespectSeeding = ref(true);
const formAddExclusion = ref(true);

// Scope
const scopeMediaTypes = ref<string[]>([]);
const scopeLibraryIds = ref<string[]>([]);
const scopeProfileIds = ref<string[]>([]);
const scopeIncludeTagIds = ref<string[]>([]);
const scopeExcludeTagIds = ref<string[]>([]);

// Conditions
const condMinImportedDays = ref<string | number>('');
const condMinReleasedDays = ref<string | number>('');
const condMinDaysSinceLastWatch = ref<string | number>('');
const condSizeGbAbove = ref<string | number>('');
const condImdbRatingBelow = ref<string | number>('');
const condWasRequested = ref<WasRequestedChoice>('any');
const condWatchedByRequester = ref<WatchedByRequesterValue>('');
const condUnwatchedOnly = ref(false);
const condExcludeWatchlist = ref(true);
const condSeriesEndedOnly = ref(false);
const condSeriesAbandonedDays = ref<string | number>('');

let hydrating = false;

const includesEpisodic = computed(
  () =>
    scopeMediaTypes.value.length === 0 ||
    scopeMediaTypes.value.includes('series') ||
    scopeMediaTypes.value.includes('anime'),
);

const compatibleLibraries = computed(() => {
  if (scopeMediaTypes.value.length === 0) return props.libraries;
  const set = new Set(scopeMediaTypes.value);
  return props.libraries.filter(
    (l) => set.has(l.media_type) || scopeLibraryIds.value.includes(String(l.id)),
  );
});

const compatibleProfiles = computed(() => {
  if (scopeMediaTypes.value.length === 0) return props.profiles;
  const set = new Set(scopeMediaTypes.value);
  return props.profiles.filter(
    (p) =>
      p.media_type === 'any' ||
      set.has(p.media_type) ||
      scopeProfileIds.value.includes(String(p.id)),
  );
});

const siblingLibraries = computed(() => {
  if (scopeMediaTypes.value.length === 0) return props.libraries;
  const set = new Set(scopeMediaTypes.value);
  return props.libraries.filter(
    (l) => set.has(l.media_type) || String(l.id) === formEnsureSiblingLibraryId.value,
  );
});

const siblingProfiles = computed(() => {
  const sibLib = props.libraries.find((l) => String(l.id) === formEnsureSiblingLibraryId.value);
  if (sibLib) {
    return props.profiles.filter(
      (p) =>
        p.media_type === 'any' ||
        p.media_type === sibLib.media_type ||
        String(p.id) === formEnsureSiblingProfileId.value,
    );
  }
  if (scopeMediaTypes.value.length === 0) return props.profiles;
  const set = new Set(scopeMediaTypes.value);
  return props.profiles.filter(
    (p) =>
      p.media_type === 'any' ||
      set.has(p.media_type) ||
      String(p.id) === formEnsureSiblingProfileId.value,
  );
});

function toggleList(list: string[], value: string): string[] {
  return list.includes(value) ? list.filter((v) => v !== value) : [...list, value];
}

function toggleIncludeTag(id: string): void {
  if (scopeIncludeTagIds.value.includes(id)) {
    scopeIncludeTagIds.value = scopeIncludeTagIds.value.filter((v) => v !== id);
  } else {
    scopeIncludeTagIds.value = [...scopeIncludeTagIds.value, id];
    scopeExcludeTagIds.value = scopeExcludeTagIds.value.filter((v) => v !== id);
  }
}

function toggleExcludeTag(id: string): void {
  if (scopeExcludeTagIds.value.includes(id)) {
    scopeExcludeTagIds.value = scopeExcludeTagIds.value.filter((v) => v !== id);
  } else {
    scopeExcludeTagIds.value = [...scopeExcludeTagIds.value, id];
    scopeIncludeTagIds.value = scopeIncludeTagIds.value.filter((v) => v !== id);
  }
}

function toOptInt(raw: string | number | null | undefined): number | null {
  const s = String(raw ?? '').trim();
  if (!s) return null;
  const n = Number.parseInt(s, 10);
  return Number.isFinite(n) ? n : null;
}

function toOptFloat(raw: string | number | null | undefined): number | null {
  const s = String(raw ?? '').trim();
  if (!s) return null;
  const n = Number.parseFloat(s);
  return Number.isFinite(n) ? n : null;
}

function hydrate(): void {
  const rule = props.initialRule;
  if (!rule) return;
  hydrating = true;
  try {
    formName.value = props.initialName;
    formEnabled.value = props.initialEnabled;
    formDryRun.value = props.initialDryRun;
    formPriority.value = props.initialPriority;
    formTriggerMode.value = rule.trigger_mode;
    formTriggerFreeGb.value = rule.trigger_free_gb ?? '';
    formTargetFreeGb.value = rule.target_free_gb ?? '';
    formGraceDays.value = rule.grace_days;
    formActionKind.value = rule.action_kind;
    formKeepUnmonitored.value = rule.keep_unmonitored_target;
    formKeepNewestEpisodes.value = rule.action_config?.keep_newest_episodes ?? '';
    formEnsureSiblingLibraryId.value = rule.action_config?.ensure_sibling_library_id
      ? String(rule.action_config.ensure_sibling_library_id)
      : '';
    formEnsureSiblingProfileId.value = rule.action_config?.ensure_sibling_profile_id
      ? String(rule.action_config.ensure_sibling_profile_id)
      : '';
    formRespectSeeding.value = rule.respect_active_seeding;
    formAddExclusion.value = rule.add_import_exclusion;

    scopeMediaTypes.value = [...(rule.scope?.media_types ?? [])];
    scopeLibraryIds.value = (rule.scope?.library_ids ?? []).map(String);
    scopeProfileIds.value = (rule.scope?.quality_profile_ids ?? []).map(String);
    scopeIncludeTagIds.value = (rule.scope?.include_tag_ids ?? []).map(String);
    scopeExcludeTagIds.value = (rule.scope?.exclude_tag_ids ?? []).map(String);

    const c = rule.conditions ?? {};
    condMinImportedDays.value = c.min_imported_days ?? '';
    condMinReleasedDays.value = c.min_released_days ?? '';
    condMinDaysSinceLastWatch.value = c.min_days_since_last_watch ?? '';
    condSizeGbAbove.value = c.size_gb_above ?? '';
    condImdbRatingBelow.value = c.imdb_rating_below ?? '';
    condWasRequested.value =
      c.was_requested === true ? 'true' : c.was_requested === false ? 'false' : 'any';
    condWatchedByRequester.value = (c.watched_by_requester ?? '') as WatchedByRequesterValue;
    condUnwatchedOnly.value = Boolean(c.unwatched_only);
    condExcludeWatchlist.value = c.exclude_on_watchlist ?? true;
    condSeriesEndedOnly.value = Boolean(c.series_ended_only);
    condSeriesAbandonedDays.value = c.series_abandoned_days ?? '';
  } finally {
    hydrating = false;
  }
}

watch(
  () => [props.open, props.editingId, props.initialRule] as const,
  ([isOpen]) => {
    if (isOpen) hydrate();
  },
  { immediate: true },
);

watch(
  scopeMediaTypes,
  (types) => {
    if (hydrating || types.length === 0) return;
    const set = new Set(types);
    const validLibIds = new Set(
      props.libraries.filter((l) => set.has(l.media_type)).map((l) => String(l.id)),
    );
    scopeLibraryIds.value = scopeLibraryIds.value.filter((id) => validLibIds.has(id));
    if (formEnsureSiblingLibraryId.value && !validLibIds.has(formEnsureSiblingLibraryId.value)) {
      formEnsureSiblingLibraryId.value = '';
    }
    const validProfileIds = new Set(
      props.profiles
        .filter((p) => p.media_type === 'any' || set.has(p.media_type))
        .map((p) => String(p.id)),
    );
    scopeProfileIds.value = scopeProfileIds.value.filter((id) => validProfileIds.has(id));
    if (formEnsureSiblingProfileId.value && !validProfileIds.has(formEnsureSiblingProfileId.value)) {
      formEnsureSiblingProfileId.value = '';
    }
    if (!includesEpisodic.value) {
      condSeriesEndedOnly.value = false;
      condSeriesAbandonedDays.value = '';
    }
  },
  { deep: true, flush: 'sync' },
);

watch(
  formEnsureSiblingLibraryId,
  (libId) => {
    if (hydrating || !libId || !formEnsureSiblingProfileId.value) return;
    const sibLib = props.libraries.find((l) => String(l.id) === libId);
    if (!sibLib) return;
    const prof = props.profiles.find((p) => String(p.id) === formEnsureSiblingProfileId.value);
    if (prof && prof.media_type !== 'any' && prof.media_type !== sibLib.media_type) {
      formEnsureSiblingProfileId.value = '';
    }
  },
  { flush: 'sync' },
);

function handleSubmit(): void {
  if (!props.initialRule) return;
  const isPrune = formActionKind.value === 'prune_target';
  const isDowngrade = formActionKind.value === 'downgrade_to_sibling';
  const isRolling = formActionKind.value === 'rolling_series_window';

  const body: SaveRetentionRuleBody = {
    name: formName.value.trim(),
    enabled: formEnabled.value,
    dry_run: formDryRun.value,
    priority: Number(formPriority.value) || 0,
    rule: {
      trigger_mode: formTriggerMode.value,
      trigger_free_gb:
        formTriggerMode.value === 'disk_watermark' ? toOptInt(formTriggerFreeGb.value) : null,
      target_free_gb:
        formTriggerMode.value === 'disk_watermark' ? toOptInt(formTargetFreeGb.value) : null,
      grace_days: Math.max(0, Number(formGraceDays.value) || 0),
      scope: {
        media_types: [...scopeMediaTypes.value],
        library_ids: [...scopeLibraryIds.value],
        quality_profile_ids: [...scopeProfileIds.value],
        include_tag_ids: [...scopeIncludeTagIds.value],
        exclude_tag_ids: [...scopeExcludeTagIds.value],
      },
      conditions: {
        min_imported_days: toOptInt(condMinImportedDays.value),
        min_released_days: toOptInt(condMinReleasedDays.value),
        min_days_since_last_watch: toOptInt(condMinDaysSinceLastWatch.value),
        size_gb_above: toOptFloat(condSizeGbAbove.value),
        imdb_rating_below: toOptFloat(condImdbRatingBelow.value),
        was_requested:
          condWasRequested.value === 'true'
            ? true
            : condWasRequested.value === 'false'
              ? false
              : null,
        watched_by_requester: condWatchedByRequester.value || null,
        unwatched_only: condUnwatchedOnly.value,
        exclude_on_watchlist: condExcludeWatchlist.value,
        series_ended_only: includesEpisodic.value ? condSeriesEndedOnly.value : false,
        series_abandoned_days: includesEpisodic.value
          ? toOptInt(condSeriesAbandonedDays.value)
          : null,
      },
      action_kind: formActionKind.value,
      keep_unmonitored_target: isPrune ? formKeepUnmonitored.value : false,
      action_config: {
        keep_newest_episodes: isRolling ? toOptInt(formKeepNewestEpisodes.value) : null,
        ensure_sibling_library_id:
          isDowngrade && formEnsureSiblingLibraryId.value ? formEnsureSiblingLibraryId.value : null,
        ensure_sibling_profile_id:
          isDowngrade && formEnsureSiblingProfileId.value ? formEnsureSiblingProfileId.value : null,
      },
      add_import_exclusion: isPrune ? formAddExclusion.value : false,
      respect_active_seeding: formRespectSeeding.value,
    },
  };
  emit('save', body);
}
</script>

<template>
  <ArchitecturalModal
    :open="open"
    :title="editingId !== null ? t('retention.editor.editTitle') : t('retention.editor.createTitle')"
    size="lg"
    :busy="saving"
    @close="emit('close')"
  >
    <form id="retention-rule-form" class="space-y-4" @submit.prevent="handleSubmit">
      <!-- Basics & Action -->
      <div class="grid grid-cols-1 sm:grid-cols-2 gap-3">
        <label class="space-y-1 text-xs">
          <span class="micro-label">{{ t('retention.editor.name') }}</span>
          <input
            v-model="formName"
            required
            type="text"
            placeholder="e.g. Prune Watched 4K Movies"
            class="field text-base sm:text-sm"
          />
        </label>
        <div class="grid grid-cols-2 gap-3">
          <label class="space-y-1 text-xs">
            <span class="micro-label">{{ t('retention.editor.graceDays') }}</span>
            <input
              v-model.number="formGraceDays"
              min="0"
              max="90"
              type="number"
              class="field font-mono text-base sm:text-sm"
            />
          </label>
          <label class="space-y-1 text-xs">
            <span class="micro-label">{{ t('retention.editor.priority') }}</span>
            <input
              v-model.number="formPriority"
              min="0"
              max="1000"
              type="number"
              class="field font-mono text-base sm:text-sm"
            />
          </label>
        </div>

        <label class="space-y-1 text-xs">
          <span class="micro-label">{{ t('retention.editor.triggerMode') }}</span>
          <select v-model="formTriggerMode" class="field text-base sm:text-sm">
            <option value="scheduled">{{ t('retention.badges.scheduled') }}</option>
            <option value="disk_watermark">{{ t('retention.badges.diskWatermark') }}</option>
          </select>
        </label>

        <label class="space-y-1 text-xs">
          <span class="micro-label">{{ t('retention.editor.actionKind') }}</span>
          <select v-model="formActionKind" class="field text-base sm:text-sm">
            <option value="prune_target">{{ t('retention.actions.prune_target') }}</option>
            <option value="downgrade_to_sibling">{{ t('retention.actions.downgrade_to_sibling') }}</option>
            <option value="rolling_series_window">{{ t('retention.actions.rolling_series_window') }}</option>
          </select>
        </label>
      </div>

      <div v-if="formTriggerMode === 'disk_watermark'" class="grid grid-cols-1 sm:grid-cols-2 gap-3">
        <label class="space-y-1 text-xs">
          <span class="micro-label">{{ t('retention.editor.triggerFreeGb') }}</span>
          <input
            v-model="formTriggerFreeGb"
            min="1"
            type="number"
            class="field font-mono text-base sm:text-sm"
          />
        </label>
        <label class="space-y-1 text-xs">
          <span class="micro-label">{{ t('retention.editor.targetFreeGb') }}</span>
          <input
            v-model="formTargetFreeGb"
            min="2"
            type="number"
            class="field font-mono text-base sm:text-sm"
          />
        </label>
      </div>

      <label v-if="formActionKind === 'rolling_series_window'" class="block space-y-1 text-xs">
        <span class="micro-label">{{ t('retention.editor.keepNewestEpisodes') }}</span>
        <input
          v-model="formKeepNewestEpisodes"
          min="1"
          type="number"
          placeholder="e.g. 5"
          class="field font-mono text-base sm:text-sm"
        />
      </label>

      <div
        v-if="formActionKind === 'downgrade_to_sibling'"
        class="grid grid-cols-1 sm:grid-cols-2 gap-3 rounded-ui border border-border bg-obi/50 p-3"
      >
        <label class="space-y-1 text-xs">
          <span class="micro-label">{{ t('retention.editor.siblingLibrary') }}</span>
          <select v-model="formEnsureSiblingLibraryId" class="field text-base sm:text-sm">
            <option value="">Any existing sibling library</option>
            <option v-for="lib in siblingLibraries" :key="String(lib.id)" :value="String(lib.id)">
              {{ lib.name }}
            </option>
          </select>
        </label>
        <label class="space-y-1 text-xs">
          <span class="micro-label">{{ t('retention.editor.siblingProfile') }}</span>
          <select v-model="formEnsureSiblingProfileId" class="field text-base sm:text-sm">
            <option value="">Library default</option>
            <option v-for="p in siblingProfiles" :key="String(p.id)" :value="String(p.id)">
              {{ qualityProfileOptionLabel(p) }}
            </option>
          </select>
        </label>
      </div>

      <!-- Scope -->
      <div class="rounded-ui border border-border bg-bg p-3.5 space-y-3">
        <div class="micro-label">{{ t('retention.editor.scopeSection') }}</div>

        <div class="space-y-1.5">
          <span class="text-xs font-medium text-muted">{{ t('retention.editor.mediaTypes') }}</span>
          <div class="flex flex-wrap gap-1.5">
            <button
              v-for="opt in MEDIA_TYPE_OPTIONS"
              :key="opt.value"
              type="button"
              :data-retention-scope-media="opt.value"
              class="px-2.5 py-1 rounded-chip border text-xs cursor-pointer transition-colors"
              :class="
                scopeMediaTypes.includes(opt.value)
                  ? 'border-accent bg-accent text-accent-fg font-semibold'
                  : 'border-border bg-card text-muted hover:text-fg'
              "
              @click="scopeMediaTypes = toggleList(scopeMediaTypes, opt.value)"
            >
              {{ opt.label }}
            </button>
          </div>
        </div>

        <div v-if="compatibleLibraries.length > 0" class="space-y-1.5">
          <span class="text-xs font-medium text-muted">{{ t('retention.editor.libraries') }}</span>
          <div class="flex flex-wrap gap-1.5">
            <button
              v-for="lib in compatibleLibraries"
              :key="String(lib.id)"
              type="button"
              class="px-2.5 py-1 rounded-chip border text-xs cursor-pointer transition-colors"
              :class="
                scopeLibraryIds.includes(String(lib.id))
                  ? 'border-accent bg-accent text-accent-fg font-semibold'
                  : 'border-border bg-card text-muted hover:text-fg'
              "
              @click="scopeLibraryIds = toggleList(scopeLibraryIds, String(lib.id))"
            >
              {{ lib.name }}
            </button>
          </div>
        </div>

        <div v-if="compatibleProfiles.length > 0" class="space-y-1.5">
          <span class="text-xs font-medium text-muted">{{ t('retention.editor.profiles') }}</span>
          <div class="flex flex-wrap gap-1.5">
            <button
              v-for="p in compatibleProfiles"
              :key="String(p.id)"
              type="button"
              class="px-2.5 py-1 rounded-chip border text-xs cursor-pointer transition-colors"
              :class="
                scopeProfileIds.includes(String(p.id))
                  ? 'border-accent bg-accent text-accent-fg font-semibold'
                  : 'border-border bg-card text-muted hover:text-fg'
              "
              @click="scopeProfileIds = toggleList(scopeProfileIds, String(p.id))"
            >
              {{ qualityProfileOptionLabel(p) }}
            </button>
          </div>
        </div>

        <div v-if="tags.length > 0" class="grid grid-cols-1 sm:grid-cols-2 gap-3">
          <div class="space-y-1.5">
            <span class="text-xs font-medium text-muted">{{ t('retention.editor.includeTags') }}</span>
            <div class="flex flex-wrap gap-1.5">
              <button
                v-for="tag in tags"
                :key="`inc-${tag.id}`"
                type="button"
                class="px-2 py-0.5 rounded-chip border font-mono text-[11px] cursor-pointer transition-colors"
                :class="
                  scopeIncludeTagIds.includes(String(tag.id))
                    ? 'border-accent bg-accent text-accent-fg font-semibold'
                    : 'border-border bg-card text-muted hover:text-fg'
                "
                @click="toggleIncludeTag(String(tag.id))"
              >
                #{{ tag.name }}
              </button>
            </div>
          </div>

          <div class="space-y-1.5">
            <span class="text-xs font-medium text-muted">{{ t('retention.editor.excludeTags') }}</span>
            <div class="flex flex-wrap gap-1.5">
              <button
                v-for="tag in tags"
                :key="`exc-${tag.id}`"
                type="button"
                class="px-2 py-0.5 rounded-chip border font-mono text-[11px] cursor-pointer transition-colors"
                :class="
                  scopeExcludeTagIds.includes(String(tag.id))
                    ? 'border-warn bg-warn-soft text-warn font-semibold'
                    : 'border-border bg-card text-muted hover:text-fg'
                "
                @click="toggleExcludeTag(String(tag.id))"
              >
                #{{ tag.name }}
              </button>
            </div>
          </div>
        </div>
      </div>

      <!-- Conditions -->
      <div class="rounded-ui border border-border bg-bg p-3.5 space-y-3">
        <div class="micro-label">{{ t('retention.editor.conditionsSection') }}</div>

        <div class="grid grid-cols-1 sm:grid-cols-3 gap-3">
          <label class="space-y-1 text-xs">
            <span class="text-muted">{{ t('retention.editor.minImportedDays') }}</span>
            <input
              v-model="condMinImportedDays"
              min="0"
              type="number"
              placeholder="Any"
              class="field font-mono text-base sm:text-sm"
            />
          </label>
          <label class="space-y-1 text-xs">
            <span class="text-muted">{{ t('retention.editor.minReleasedDays') }}</span>
            <input
              v-model="condMinReleasedDays"
              min="0"
              type="number"
              placeholder="Any"
              class="field font-mono text-base sm:text-sm"
            />
          </label>
          <label class="space-y-1 text-xs">
            <span class="text-muted">{{ t('retention.editor.minDaysSinceLastWatch') }}</span>
            <input
              v-model="condMinDaysSinceLastWatch"
              min="0"
              type="number"
              placeholder="Any"
              class="field font-mono text-base sm:text-sm"
            />
          </label>
          <label class="space-y-1 text-xs">
            <span class="text-muted">{{ t('retention.editor.sizeGbAbove') }}</span>
            <input
              v-model="condSizeGbAbove"
              min="0"
              step="0.5"
              type="number"
              placeholder="Any"
              class="field font-mono text-base sm:text-sm"
            />
          </label>
          <label class="space-y-1 text-xs">
            <span class="text-muted">{{ t('retention.editor.imdbRatingBelow') }}</span>
            <input
              v-model="condImdbRatingBelow"
              min="0"
              max="10"
              step="0.1"
              type="number"
              placeholder="Any"
              class="field font-mono text-base sm:text-sm"
            />
          </label>
          <label v-if="includesEpisodic" class="space-y-1 text-xs">
            <span class="text-muted">{{ t('retention.editor.seriesAbandonedDays') }}</span>
            <input
              v-model="condSeriesAbandonedDays"
              min="0"
              type="number"
              placeholder="Any"
              class="field font-mono text-base sm:text-sm"
            />
          </label>
        </div>

        <div class="grid grid-cols-1 sm:grid-cols-2 gap-3">
          <label class="space-y-1 text-xs">
            <span class="text-muted">{{ t('retention.editor.wasRequested') }}</span>
            <select v-model="condWasRequested" class="field text-base sm:text-sm">
              <option value="any">Any</option>
              <option value="true">Requested Titles Only</option>
              <option value="false">Non-Requested Titles Only</option>
            </select>
          </label>
          <label class="space-y-1 text-xs">
            <span class="text-muted">{{ t('retention.editor.watchedByRequester') }}</span>
            <select v-model="condWatchedByRequester" class="field text-base sm:text-sm">
              <option value="">Any</option>
              <option value="all_requesters">Watched by All Requesters</option>
              <option value="any_requester">Watched by Any Requester</option>
              <option value="unrequested_only">Unrequested Items Only</option>
            </select>
          </label>
        </div>

        <div class="grid grid-cols-1 sm:grid-cols-2 gap-2 text-xs pt-1">
          <label class="flex items-center gap-2 cursor-pointer">
            <input v-model="condUnwatchedOnly" type="checkbox" class="accent-[var(--accent)]" />
            <span>{{ t('retention.editor.unwatchedOnly') }}</span>
          </label>
          <label class="flex items-center gap-2 cursor-pointer">
            <input v-model="condExcludeWatchlist" type="checkbox" class="accent-[var(--accent)]" />
            <span>{{ t('retention.editor.excludeWatchlist') }}</span>
          </label>
          <label v-if="includesEpisodic" class="flex items-center gap-2 cursor-pointer">
            <input v-model="condSeriesEndedOnly" type="checkbox" class="accent-[var(--accent)]" />
            <span>{{ t('retention.editor.seriesEndedOnly') }}</span>
          </label>
        </div>
      </div>

      <!-- Execution & Safety Flags -->
      <div class="grid grid-cols-1 sm:grid-cols-2 gap-2 text-xs">
        <label class="flex items-center gap-2 cursor-pointer">
          <input v-model="formEnabled" type="checkbox" class="accent-[var(--accent)]" />
          <span>{{ t('retention.editor.enabled') }}</span>
        </label>
        <label class="flex items-center gap-2 cursor-pointer">
          <input v-model="formDryRun" type="checkbox" class="accent-[var(--accent)]" />
          <span>{{ t('retention.editor.dryRun') }}</span>
        </label>
        <label class="flex items-center gap-2 cursor-pointer">
          <input v-model="formRespectSeeding" type="checkbox" class="accent-[var(--accent)]" />
          <span>{{ t('retention.editor.respectSeeding') }}</span>
        </label>
        <label v-if="formActionKind === 'prune_target'" class="flex items-center gap-2 cursor-pointer">
          <input v-model="formAddExclusion" type="checkbox" class="accent-[var(--accent)]" />
          <span>{{ t('retention.editor.addExclusion') }}</span>
        </label>
        <label v-if="formActionKind === 'prune_target'" class="flex items-center gap-2 cursor-pointer">
          <input v-model="formKeepUnmonitored" type="checkbox" class="accent-[var(--accent)]" />
          <span>{{ t('retention.editor.keepUnmonitored') }}</span>
        </label>
      </div>
    </form>

    <template #footer>
      <div class="flex items-center justify-end gap-2">
        <button
          type="button"
          class="btn"
          :disabled="saving"
          @click="emit('close')"
        >
          {{ t('retention.editor.cancel') }}
        </button>
        <button
          type="submit"
          form="retention-rule-form"
          :disabled="saving"
          class="btn btn-primary"
        >
          {{ t('retention.editor.save') }}
        </button>
      </div>
    </template>
  </ArchitecturalModal>
</template>
