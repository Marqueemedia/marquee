<script setup lang="ts">
import { computed, reactive, ref, watch } from 'vue';
import { Loader2 } from 'lucide-vue-next';
import ArchitecturalModal from '@/components/primitives/ArchitecturalModal.vue';
import type { LibraryResponse } from '@/api/libraries';
import type { GenreResponse, MediaType } from '@/api/media';
import type { QualityProfileResponse } from '@/api/quality';
import {
  createRoutingRule,
  updateRoutingRule,
  type HdrMatchMode,
  type ImportConflictPolicy,
  type RoutingRuleResponse,
} from '@/api/routing';
import type { TagResponse } from '@/api/tags';
import { ApiClientError } from '@/lib/api';
import { qualityProfileOptionLabel } from '@/lib/quality';

const RESOLUTION_OPTIONS = ['2160p', '1080p', '720p', '480p'] as const;
const HDR_FORMAT_OPTIONS = ['DV', 'HDR10+', 'HDR10', 'HLG'] as const;
const MOVIE_RATING_OPTIONS = ['G', 'PG', 'PG-13', 'R', 'NC-17'] as const;
const TV_RATING_OPTIONS = ['TV-Y', 'TV-G', 'TV-PG', 'TV-14', 'TV-MA'] as const;
const LANG_OPTIONS = ['en', 'ja', 'ko', 'fr', 'es', 'de', 'it', 'zh'] as const;

const props = defineProps<{
  open: boolean;
  editing: RoutingRuleResponse | null;
  libraries: LibraryResponse[];
  profiles: QualityProfileResponse[];
  tags: TagResponse[];
  genres: GenreResponse[];
}>();

const emit = defineEmits<{
  close: [];
  saved: [rule: RoutingRuleResponse];
}>();

const saving = ref(false);
const errorMsg = ref('');

const form = reactive({
  name: '',
  enabled: true,
  media_type: 'movie' as MediaType,
  target_library_id: '',
  target_root_folder_id: '',
  default_label: '',
  tag_ids: [] as string[],
  genre_ids: [] as string[],
  quality_profile_ids: [] as string[],
  resolutions: [] as string[],
  hdr_mode: 'any' as HdrMatchMode,
  hdr_formats: [] as string[],
  content_ratings: [] as string[],
  custom_ratings: '',
  original_languages: [] as string[],
  custom_languages: '',
  edition_regex: '',
  relocate_on_import: false,
  auto_move_on_retag: false,
  import_conflict_policy: 'warn_keep_current' as ImportConflictPolicy,
  apply_to_unified_arr: false,
});

const matchingLibraries = computed(() =>
  props.libraries.filter((l) => l.media_type === form.media_type),
);

const selectedLibrary = computed(
  () => matchingLibraries.value.find((l) => String(l.id) === form.target_library_id) ?? null,
);

const availableRootFolders = computed(() => selectedLibrary.value?.root_folders ?? []);

const matchingProfiles = computed(() =>
  props.profiles.filter(
    (p) =>
      p.media_type === 'any' ||
      p.media_type === form.media_type ||
      form.quality_profile_ids.includes(String(p.id)),
  ),
);

const ratingOptions = computed<readonly string[]>(() =>
  form.media_type === 'movie' ? MOVIE_RATING_OPTIONS : TV_RATING_OPTIONS,
);

const ruleNamePlaceholder = computed(() => {
  if (form.media_type === 'anime') return 'e.g. Dual Audio Anime → Anime Library';
  if (form.media_type === 'series') return 'e.g. Kids TV → Kids Series Library';
  return 'e.g. 4K HDR Movies → 4K Library';
});

const defaultLabelPlaceholder = computed(() => {
  if (form.media_type === 'anime') return 'e.g. Subbed, Dual Audio';
  if (form.media_type === 'series') return 'e.g. 1080p, Kids';
  return 'e.g. 4K, Kids';
});

const editionRegexPlaceholder = computed(() =>
  form.media_type === 'movie'
    ? "e.g. (director'?s?\\s*cut|imax)"
    : 'e.g. (uncensored|remastered)',
);

function toggleListItem(list: string[], value: string): void {
  const idx = list.indexOf(value);
  if (idx >= 0) list.splice(idx, 1);
  else list.push(value);
}

let hydrating = false;

function hydrateForm(): void {
  hydrating = true;
  try {
    errorMsg.value = '';
    const r = props.editing;
    if (r) {
      form.name = r.name;
      form.enabled = r.enabled;
      form.media_type = r.media_type;
      form.target_library_id = String(r.target_library_id);
      form.target_root_folder_id = String(r.target_root_folder_id);
      form.default_label = r.default_label ?? '';
      form.tag_ids = (r.conditions.tag_ids ?? []).map(String);
      form.genre_ids = (r.conditions.genre_ids ?? []).map(String);
      form.quality_profile_ids = (r.conditions.quality_profile_ids ?? []).map(String);
      form.resolutions = [...(r.conditions.resolutions ?? [])];
      form.hdr_mode = r.conditions.hdr_mode ?? 'any';
      form.hdr_formats = form.hdr_mode === 'sdr_only' ? [] : [...(r.conditions.hdr_formats ?? [])];

      const knownRatings = new Set<string>(ratingOptions.value);
      const rawRatings = r.conditions.content_ratings ?? [];
      form.content_ratings = rawRatings.filter((x) => knownRatings.has(x));
      form.custom_ratings = rawRatings.filter((x) => !knownRatings.has(x)).join(', ');

      const knownLangs = new Set<string>(LANG_OPTIONS);
      const rawLangs = r.conditions.original_languages ?? [];
      form.original_languages = rawLangs.filter((x) => knownLangs.has(x));
      form.custom_languages = rawLangs.filter((x) => !knownLangs.has(x)).join(', ');

      form.edition_regex = r.conditions.edition_regex ?? '';
      form.relocate_on_import = r.relocate_on_import;
      form.auto_move_on_retag = r.auto_move_on_retag;
      form.import_conflict_policy = r.import_conflict_policy;
      form.apply_to_unified_arr = r.apply_to_unified_arr;
      return;
    }

    form.name = '';
    form.enabled = true;
    form.media_type = 'movie';
    const firstLib = props.libraries.find((l) => l.media_type === 'movie') ?? props.libraries[0] ?? null;
    if (firstLib) {
      form.media_type = firstLib.media_type;
      form.target_library_id = String(firstLib.id);
      const rf = firstLib.root_folders.find((f) => f.is_default) ?? firstLib.root_folders[0];
      form.target_root_folder_id = rf ? String(rf.id) : '';
    } else {
      form.target_library_id = '';
      form.target_root_folder_id = '';
    }
    form.default_label = '';
    form.tag_ids = [];
    form.genre_ids = [];
    form.quality_profile_ids = [];
    form.resolutions = [];
    form.hdr_mode = 'any';
    form.hdr_formats = [];
    form.content_ratings = [];
    form.custom_ratings = '';
    form.original_languages = [];
    form.custom_languages = '';
    form.edition_regex = '';
    form.relocate_on_import = false;
    form.auto_move_on_retag = false;
    form.import_conflict_policy = 'warn_keep_current';
    form.apply_to_unified_arr = false;
  } finally {
    hydrating = false;
  }
}

watch(
  () => [props.open, props.editing?.id ? String(props.editing.id) : '__new__'] as const,
  ([isOpen]) => {
    if (isOpen) hydrateForm();
  },
  { immediate: true },
);

watch(
  () => form.media_type,
  () => {
    if (hydrating) return;
    if (!matchingLibraries.value.some((l) => String(l.id) === form.target_library_id)) {
      const first =
        matchingLibraries.value.find((l) => l.is_default) ?? matchingLibraries.value[0] ?? null;
      form.target_library_id = first ? String(first.id) : '';
      const rf = first?.root_folders.find((f) => f.is_default) ?? first?.root_folders[0];
      form.target_root_folder_id = rf ? String(rf.id) : '';
    }
    const validProfileIds = new Set(
      props.profiles
        .filter((p) => p.media_type === 'any' || p.media_type === form.media_type)
        .map((p) => String(p.id)),
    );
    form.quality_profile_ids = form.quality_profile_ids.filter((id) => validProfileIds.has(id));
    const validRatings = new Set(ratingOptions.value);
    form.content_ratings = form.content_ratings.filter((r) => validRatings.has(r));
    if (form.media_type !== 'movie') {
      form.relocate_on_import = false;
    }
  },
  { flush: 'sync' },
);

watch(
  () => form.hdr_mode,
  (mode) => {
    if (mode === 'sdr_only' && form.hdr_formats.length > 0) {
      form.hdr_formats = [];
    }
  },
);

watch(
  () => form.target_library_id,
  () => {
    const lib = selectedLibrary.value;
    if (!lib) {
      form.target_root_folder_id = '';
      return;
    }
    if (!lib.root_folders.some((rf) => String(rf.id) === form.target_root_folder_id)) {
      const rf = lib.root_folders.find((f) => f.is_default) ?? lib.root_folders[0];
      form.target_root_folder_id = rf ? String(rf.id) : '';
    }
  },
);

function splitCsv(raw: string): string[] {
  return raw
    .split(',')
    .map((s) => s.trim())
    .filter(Boolean);
}

const hasAnyCondition = computed(() => {
  return (
    form.tag_ids.length > 0 ||
    form.genre_ids.length > 0 ||
    form.quality_profile_ids.length > 0 ||
    form.resolutions.length > 0 ||
    form.hdr_mode !== 'any' ||
    form.hdr_formats.length > 0 ||
    form.content_ratings.length > 0 ||
    splitCsv(form.custom_ratings).length > 0 ||
    form.original_languages.length > 0 ||
    splitCsv(form.custom_languages).length > 0 ||
    form.edition_regex.trim().length > 0
  );
});

async function submit(): Promise<void> {
  if (!form.name.trim()) {
    errorMsg.value = 'Rule name is required.';
    return;
  }
  if (!form.target_library_id || !form.target_root_folder_id) {
    errorMsg.value = 'Select a destination library and root folder.';
    return;
  }
  if (!hasAnyCondition.value) {
    errorMsg.value = 'Configure at least one routing condition so the rule is not an unintended catch-all.';
    return;
  }

  const conditions = {
    tag_ids: [...form.tag_ids],
    genre_ids: [...form.genre_ids],
    quality_profile_ids: [...form.quality_profile_ids],
    resolutions: [...form.resolutions],
    hdr_mode: form.hdr_mode,
    hdr_formats: form.hdr_mode === 'sdr_only' ? [] : [...form.hdr_formats],
    content_ratings: Array.from(new Set([...form.content_ratings, ...splitCsv(form.custom_ratings)])),
    original_languages: Array.from(
      new Set([...form.original_languages, ...splitCsv(form.custom_languages).map((s) => s.toLowerCase())]),
    ),
    edition_regex: form.edition_regex.trim() || null,
  };

  saving.value = true;
  errorMsg.value = '';
  try {
    const saved = props.editing
      ? await updateRoutingRule(String(props.editing.id), {
          name: form.name.trim(),
          enabled: form.enabled,
          media_type: form.media_type,
          target_library_id: form.target_library_id,
          target_root_folder_id: form.target_root_folder_id,
          default_label: form.default_label.trim() || null,
          conditions,
          relocate_on_import: form.media_type === 'movie' ? form.relocate_on_import : false,
          auto_move_on_retag: form.auto_move_on_retag,
          import_conflict_policy: form.import_conflict_policy,
          apply_to_unified_arr: form.apply_to_unified_arr,
        })
      : await createRoutingRule({
          name: form.name.trim(),
          enabled: form.enabled,
          media_type: form.media_type,
          target_library_id: form.target_library_id,
          target_root_folder_id: form.target_root_folder_id,
          default_label: form.default_label.trim() || null,
          conditions,
          relocate_on_import: form.media_type === 'movie' ? form.relocate_on_import : false,
          auto_move_on_retag: form.auto_move_on_retag,
          import_conflict_policy: form.import_conflict_policy,
          apply_to_unified_arr: form.apply_to_unified_arr,
        });
    emit('saved', saved);
    emit('close');
  } catch (err) {
    errorMsg.value = err instanceof ApiClientError ? err.message : 'Failed to save routing rule.';
  } finally {
    saving.value = false;
  }
}
</script>

<template>
  <ArchitecturalModal
    :open="open"
    :title="editing ? 'Edit Routing Rule' : 'New Routing Rule'"
    subtitle="All configured condition groups are combined with AND; values within a group match with OR."
    size="lg"
    :busy="saving"
    @close="emit('close')"
  >
    <form id="routing-rule-form" class="space-y-5" @submit.prevent="submit">
      <div
        v-if="errorMsg"
        role="alert"
        class="border border-err/40 bg-err-soft px-3 py-2 text-xs text-err rounded-ui"
      >
        {{ errorMsg }}
      </div>

      <!-- Basics & Destination -->
      <div class="grid grid-cols-1 sm:grid-cols-2 gap-3">
        <label class="block space-y-1">
          <span class="micro-label">Rule Name</span>
          <input
            v-model="form.name"
            type="text"
            class="field text-base sm:text-sm"
            :placeholder="ruleNamePlaceholder"
            required
          />
        </label>

        <label class="block space-y-1">
          <span class="micro-label">Media Type</span>
          <select v-model="form.media_type" class="field text-base sm:text-sm">
            <option value="movie">Movies</option>
            <option value="series">TV Series</option>
            <option value="anime">Anime</option>
          </select>
        </label>
      </div>

      <div class="grid grid-cols-1 sm:grid-cols-3 gap-3">
        <label class="block space-y-1">
          <span class="micro-label">Destination Library</span>
          <select v-model="form.target_library_id" class="field text-base sm:text-sm" required>
            <option v-if="matchingLibraries.length === 0" value="">No libraries for this media type</option>
            <option v-for="lib in matchingLibraries" :key="String(lib.id)" :value="String(lib.id)">
              {{ lib.name }}
            </option>
          </select>
        </label>

        <label class="block space-y-1">
          <span class="micro-label">Destination Root Folder</span>
          <select v-model="form.target_root_folder_id" class="field text-base sm:text-sm" required>
            <option v-for="rf in availableRootFolders" :key="String(rf.id)" :value="String(rf.id)">
              {{ rf.path }}
            </option>
          </select>
        </label>

        <label class="block space-y-1">
          <span class="micro-label">Default Version Label (optional)</span>
          <input
            v-model="form.default_label"
            type="text"
            class="field text-base sm:text-sm"
            :placeholder="defaultLabelPlaceholder"
          />
        </label>
      </div>

      <!-- Conditions -->
      <div class="border border-border bg-bg rounded-ui p-3.5 space-y-4">
        <div class="micro-label">CONDITIONS (AT LEAST ONE REQUIRED)</div>

        <!-- Resolutions & HDR -->
        <div class="grid grid-cols-1 sm:grid-cols-2 gap-4">
          <div class="space-y-1.5">
            <span class="text-xs font-medium text-muted">Resolutions</span>
            <div class="flex flex-wrap gap-1.5">
              <button
                v-for="res in RESOLUTION_OPTIONS"
                :key="res"
                type="button"
                class="px-2 py-1 text-xs font-mono border rounded-chip transition-colors"
                :class="
                  form.resolutions.includes(res)
                    ? 'border-accent bg-accent-soft text-accent font-semibold'
                    : 'border-border bg-card text-muted hover:text-fg'
                "
                @click="toggleListItem(form.resolutions, res)"
              >
                {{ res }}
              </button>
            </div>
          </div>

          <div class="space-y-1.5">
            <span class="text-xs font-medium text-muted">HDR Mode &amp; Formats</span>
            <div class="flex flex-wrap items-center gap-1.5">
              <select
                v-model="form.hdr_mode"
                aria-label="HDR match mode"
                class="field !w-auto max-w-full text-base sm:text-xs py-1"
              >
                <option value="any">Any HDR/SDR</option>
                <option value="hdr_only">HDR Only</option>
                <option value="sdr_only">SDR Only</option>
              </select>
              <button
                v-for="fmt in HDR_FORMAT_OPTIONS"
                :key="fmt"
                type="button"
                :disabled="form.hdr_mode === 'sdr_only'"
                class="px-2 py-1 text-xs font-mono border rounded-chip transition-colors disabled:opacity-40 disabled:cursor-not-allowed"
                :class="
                  form.hdr_formats.includes(fmt)
                    ? 'border-accent bg-accent-soft text-accent font-semibold'
                    : 'border-border bg-card text-muted hover:text-fg'
                "
                @click="form.hdr_mode !== 'sdr_only' && toggleListItem(form.hdr_formats, fmt)"
              >
                {{ fmt }}
              </button>
            </div>
          </div>
        </div>

        <!-- Quality Profiles & Tags -->
        <div class="grid grid-cols-1 sm:grid-cols-2 gap-4">
          <div class="space-y-1.5">
            <span class="text-xs font-medium text-muted">Quality Profiles</span>
            <div v-if="matchingProfiles.length === 0" class="text-xs text-subtle">No matching profiles</div>
            <div v-else class="flex flex-wrap gap-1.5">
              <button
                v-for="prof in matchingProfiles"
                :key="String(prof.id)"
                type="button"
                class="px-2 py-1 text-xs border rounded-chip transition-colors"
                :class="
                  form.quality_profile_ids.includes(String(prof.id))
                    ? 'border-accent bg-accent-soft text-accent font-semibold'
                    : 'border-border bg-card text-muted hover:text-fg'
                "
                @click="toggleListItem(form.quality_profile_ids, String(prof.id))"
              >
                {{ qualityProfileOptionLabel(prof) }}
              </button>
            </div>
          </div>

          <div class="space-y-1.5">
            <span class="text-xs font-medium text-muted">Tags</span>
            <div v-if="tags.length === 0" class="text-xs text-subtle">No tags created yet</div>
            <div v-else class="flex flex-wrap gap-1.5">
              <button
                v-for="tag in tags"
                :key="String(tag.id)"
                type="button"
                class="px-2 py-1 text-xs font-mono border rounded-chip transition-colors"
                :class="
                  form.tag_ids.includes(String(tag.id))
                    ? 'border-accent bg-accent-soft text-accent font-semibold'
                    : 'border-border bg-card text-muted hover:text-fg'
                "
                @click="toggleListItem(form.tag_ids, String(tag.id))"
              >
                #{{ tag.name }}
              </button>
            </div>
          </div>
        </div>

        <!-- Genres -->
        <div v-if="genres.length > 0" class="space-y-1.5">
          <span class="text-xs font-medium text-muted">Genres</span>
          <div class="flex flex-wrap gap-1.5 max-h-28 overflow-y-auto">
            <button
              v-for="g in genres"
              :key="String(g.id)"
              type="button"
              class="px-2 py-0.5 text-xs border rounded-chip transition-colors"
              :class="
                form.genre_ids.includes(String(g.id))
                  ? 'border-accent bg-accent-soft text-accent font-semibold'
                  : 'border-border bg-card text-muted hover:text-fg'
              "
              @click="toggleListItem(form.genre_ids, String(g.id))"
            >
              {{ g.name }}
            </button>
          </div>
        </div>

        <!-- Content Ratings & Original Languages -->
        <div class="grid grid-cols-1 sm:grid-cols-2 gap-4">
          <div class="space-y-1.5">
            <span class="text-xs font-medium text-muted">Content Ratings</span>
            <div class="flex flex-wrap gap-1">
              <button
                v-for="rating in ratingOptions"
                :key="rating"
                type="button"
                class="px-2 py-0.5 text-[11px] font-mono border rounded-chip transition-colors"
                :class="
                  form.content_ratings.includes(rating)
                    ? 'border-accent bg-accent-soft text-accent font-semibold'
                    : 'border-border bg-card text-muted hover:text-fg'
                "
                @click="toggleListItem(form.content_ratings, rating)"
              >
                {{ rating }}
              </button>
            </div>
            <input
              v-model="form.custom_ratings" aria-label="Custom content ratings"
              type="text"
              class="field text-base sm:text-xs"
              placeholder="Other ratings (comma-separated, e.g. U, 12A)"
            />
          </div>

          <div class="space-y-1.5">
            <span class="text-xs font-medium text-muted">Original Languages (ISO 639-1)</span>
            <div class="flex flex-wrap gap-1">
              <button
                v-for="lang in LANG_OPTIONS"
                :key="lang"
                type="button"
                class="px-2 py-0.5 text-[11px] font-mono border rounded-chip transition-colors"
                :class="
                  form.original_languages.includes(lang)
                    ? 'border-accent bg-accent-soft text-accent font-semibold'
                    : 'border-border bg-card text-muted hover:text-fg'
                "
                @click="toggleListItem(form.original_languages, lang)"
              >
                {{ lang }}
              </button>
            </div>
            <input
              v-model="form.custom_languages" aria-label="Custom languages"
              type="text"
              class="field text-base sm:text-xs"
              placeholder="Other language codes (comma-separated)"
            />
          </div>
        </div>

        <!-- Edition Regex -->
        <label class="block space-y-1">
          <span class="text-xs font-medium text-muted">Edition Regex (case-insensitive, optional)</span>
          <input
            v-model="form.edition_regex"
            type="text"
            class="field font-mono text-base sm:text-sm"
            :placeholder="editionRegexPlaceholder"
          />
        </label>
      </div>

      <!-- Behavior Toggles -->
      <div class="border border-border bg-bg rounded-ui p-3.5 space-y-3">
        <div class="micro-label">BEHAVIOR &amp; CONFLICT POLICY</div>

        <div class="grid grid-cols-1 sm:grid-cols-2 gap-3">
          <label class="flex items-start gap-2.5 text-xs text-fg cursor-pointer">
            <input v-model="form.enabled" type="checkbox" class="mt-0.5 accent-[var(--accent)]" />
            <span>
              <span class="font-medium block">Rule Enabled</span>
              <span class="text-muted">Disabled rules are skipped during evaluation.</span>
            </span>
          </label>

          <label class="flex items-start gap-2.5 text-xs text-fg cursor-pointer">
            <input v-model="form.auto_move_on_retag" type="checkbox" class="mt-0.5 accent-[var(--accent)]" />
            <span>
              <span class="font-medium block">Auto-Move on Retag</span>
              <span class="text-muted">Queue move automatically when tags/profile change (otherwise prompts in UI).</span>
            </span>
          </label>

          <label
            class="flex items-start gap-2.5 text-xs cursor-pointer"
            :class="form.media_type === 'movie' ? 'text-fg' : 'text-subtle opacity-60'"
          >
            <input
              v-model="form.relocate_on_import"
              type="checkbox"
              :disabled="form.media_type !== 'movie'"
              class="mt-0.5 accent-[var(--accent)]"
            />
            <span>
              <span class="font-medium block">Relocate on Import (Movies only)</span>
              <span class="text-muted">Import directly into this library when actual file resolution/HDR matches.</span>
            </span>
          </label>

          <label class="flex items-start gap-2.5 text-xs text-fg cursor-pointer">
            <input v-model="form.apply_to_unified_arr" type="checkbox" class="mt-0.5 accent-[var(--accent)]" />
            <span>
              <span class="font-medium block">Override Unified *arr Root Folder</span>
              <span class="text-muted">Apply rule even when Seerr/Radarr/Sonarr sends an explicit rootFolderPath.</span>
            </span>
          </label>
        </div>

        <label v-if="form.media_type === 'movie' && form.relocate_on_import" class="block space-y-1 max-w-sm">
          <span class="micro-label">Import Conflict Policy (if sibling exists)</span>
          <select v-model="form.import_conflict_policy" class="field text-base sm:text-sm">
            <option value="warn_keep_current">Warn &amp; Keep in Current Library (Safest)</option>
            <option value="keep_both_disambiguate">Keep Both (Disambiguate Filename/Label)</option>
            <option value="replace_existing">Replace Existing Sibling (Recycle Old File)</option>
          </select>
        </label>
      </div>

    </form>

    <template #footer>
      <button type="button" class="btn" :disabled="saving" @click="emit('close')">
        Cancel
      </button>
      <button type="submit" form="routing-rule-form" class="btn btn-primary" :disabled="saving">
        <Loader2 v-if="saving" class="h-3.5 w-3.5 animate-spin" />
        <span>{{ editing ? 'Save Rule' : 'Create Rule' }}</span>
      </button>
    </template>
  </ArchitecturalModal>
</template>
