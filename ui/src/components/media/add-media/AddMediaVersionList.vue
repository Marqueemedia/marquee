<script setup lang="ts">
/**
 * Version target draft cards editor inside AddMediaModal.
 */
import { ref } from 'vue';
import {
  AlertTriangle,
  Check,
  ChevronDown,
  ChevronUp,
  Layers,
  Loader2,
  Plus,
  Sparkles,
  Trash2,
} from 'lucide-vue-next';
import type { LibraryResponse, RootFolderResponse } from '@/api/libraries';
import type { MediaType } from '@/api/media';
import type { QualityProfileResponse } from '@/api/quality';
import type { VersionFolderLayout } from '@/api/routing';
import type { TagResponse } from '@/api/tags';
import type { MonitorNewItems, MonitorPreset, RoutingMode } from '@/api/targets';
import { qualityProfileOptionLabel } from '@/lib/quality';
import {
  EDITION_PRESETS,
  MONITOR_NEW_ITEMS_OPTIONS,
  MONITOR_PRESET_OPTIONS,
  TARGET_LANGUAGE_OPTIONS,
} from '@/lib/targets';
import type { DraftVersionTarget } from './useAddMediaRouting';

const props = defineProps<{
  activeType: MediaType;
  drafts: DraftVersionTarget[];
  matchingLibraries: LibraryResponse[];
  compatibleProfiles: QualityProfileResponse[];
  tags: TagResponse[];
  existingLibraryIds: string[];
  validationErrors: Record<string, string>;
  sameFolderCollisionWarning: boolean;
  folderLayout: VersionFolderLayout;
  baseFolderName: string;
  submitting: boolean;
}>();

const emit = defineEmits<{
  addVersion: [];
  removeVersion: [key: string];
  updateLibrary: [key: string, libraryId: string];
  updateRootFolder: [key: string, rootFolderId: string];
  updateProfile: [key: string, profileId: string];
  updateLabel: [key: string, label: string];
  updateEdition: [key: string, edition: string];
  updatePreferredLanguage: [key: string, language: string];
  updateMonitored: [key: string, monitored: boolean];
  updateMonitorPreset: [key: string, preset: MonitorPreset];
  updateMonitorNewItems: [key: string, mode: MonitorNewItems];
  toggleTag: [key: string, tagId: string];
  createTag: [key: string, name: string];
  updateFolderPath: [key: string, folderPath: string];
  updateRoutingMode: [key: string, mode: RoutingMode];
  applyRule: [key: string];
  toggleAdvanced: [key: string];
}>();

function rootFoldersFor(libId: string): RootFolderResponse[] {
  return props.matchingLibraries.find((l) => String(l.id) === libId)?.root_folders ?? [];
}

function profileNameFor(profileId: string): string {
  if (!profileId) return 'Library Default';
  return props.compatibleProfiles.find((p) => String(p.id) === profileId)?.name ?? 'Library Default';
}

function selectEditionPreset(draft: DraftVersionTarget, preset: string): void {
  const next = draft.edition.trim().toLowerCase() === preset.toLowerCase() ? '' : preset;
  emit('updateEdition', draft.key, next);
}

const newTagInputs = ref<Record<string, string>>({});

function submitNewTag(draftKey: string): void {
  const raw = (newTagInputs.value[draftKey] ?? '').trim();
  if (!raw) return;
  emit('createTag', draftKey, raw);
  newTagInputs.value = { ...newTagInputs.value, [draftKey]: '' };
}

function advancedSummary(draft: DraftVersionTarget): string {
  const parts: string[] = [];
  if (draft.folderPathTouched || (draft.folderPath.trim() && draft.folderPath.trim() !== props.baseFolderName.trim())) {
    parts.push('Custom folder');
  }
  if (draft.routingMode === 'pinned') {
    parts.push('Pinned');
  }
  if (props.activeType !== 'movie' && draft.edition.trim()) {
    parts.push(draft.edition.trim());
  }
  return parts.length > 0 ? `More options · ${parts.join(' · ')}` : 'More options';
}
</script>

<template>
  <div class="space-y-2.5">
    <!-- Section Header + Add Version Button -->
    <div class="flex flex-wrap items-center justify-between gap-2">
      <div class="flex items-center gap-1.5 font-mono text-[10px] uppercase tracking-wider text-muted tabular-nums">
        <Layers class="h-3.5 w-3.5 shrink-0" />
        <span>Versions ({{ drafts.length }})</span>
      </div>
      <button
        type="button"
        data-testid="add-version-btn"
        :disabled="submitting || matchingLibraries.length === 0"
        class="inline-flex h-10 sm:h-8 items-center gap-1.5 border border-border-strong bg-bg px-3 text-xs font-medium text-fg hover:border-accent hover:text-accent rounded-ui cursor-pointer disabled:opacity-50 disabled:cursor-not-allowed transition-colors"
        @click="emit('addVersion')"
      >
        <Plus class="h-3.5 w-3.5" />
        Add Version
      </button>
    </div>

    <!-- Per-Version Draft Cards -->
    <div class="space-y-3">
      <div
        v-for="(draft, idx) in drafts"
        :key="draft.key"
        data-testid="version-draft-card"
        class="border rounded-ui p-3 space-y-3 transition-colors"
        :class="
          validationErrors[draft.key]
            ? 'border-err/60 bg-err-soft/20'
            : draft.created
              ? 'border-ok/40 bg-ok-soft/15'
              : 'border-border bg-bg'
        "
      >
        <!-- Card Header -->
        <div class="flex flex-wrap items-center justify-between gap-2">
          <div class="flex flex-wrap items-center gap-1.5 min-w-0">
            <span
              class="inline-flex items-center gap-1 border border-border-strong bg-obi px-2 py-0.5 font-mono text-[11px] font-medium text-fg rounded-chip tabular-nums max-w-full truncate"
            >
              #{{ idx + 1 }} · {{ draft.label.trim() || 'Untitled' }}
            </span>
            <span
              v-if="profileNameFor(draft.profileId) !== draft.label.trim()"
              class="font-mono text-[10px] text-muted truncate max-w-[180px]"
            >
              {{ profileNameFor(draft.profileId) }}
            </span>
            <span
              v-if="draft.created"
              class="inline-flex items-center gap-1 border border-ok/40 bg-ok-soft px-1.5 py-0.5 font-mono text-[10px] text-ok rounded-chip"
            >
              <Check class="h-2.5 w-2.5" />
              Added
            </span>
          </div>

          <div class="flex shrink-0 items-center gap-2">
            <label
              class="inline-flex min-h-10 sm:min-h-0 items-center gap-1.5 text-xs text-fg"
              :class="draft.created ? 'opacity-60 cursor-not-allowed' : 'cursor-pointer'"
            >
              <input
                type="checkbox"
                :checked="draft.monitored"
                :disabled="draft.created || submitting"
                class="h-4 w-4 accent-accent"
                @change="emit('updateMonitored', draft.key, ($event.target as HTMLInputElement).checked)"
              />
              <span>Monitored</span>
            </label>
            <button
              v-if="drafts.length > 1 && !draft.created"
              type="button"
              data-testid="remove-version-btn"
              aria-label="Remove version"
              :disabled="submitting"
              class="inline-flex h-10 w-10 sm:h-7 sm:w-7 items-center justify-center border border-transparent text-muted hover:border-err/40 hover:bg-err-soft hover:text-err rounded-ui cursor-pointer disabled:opacity-50 transition-colors"
              @click="emit('removeVersion', draft.key)"
            >
              <Trash2 class="h-3.5 w-3.5" />
            </button>
          </div>
        </div>

        <!-- Matched Routing Rule Indicator -->
        <div
          v-if="draft.evaluatingRouting || draft.routingEval?.evaluation.matched_rule_name || draft.routingOverridden"
          class="flex flex-wrap items-center justify-between gap-2 px-2.5 py-1.5 border rounded-ui text-[11px]"
          :class="
            draft.routingOverridden
              ? 'border-border bg-obi text-muted'
              : 'border-accent/40 bg-accent-soft text-accent'
          "
        >
          <div class="flex items-center gap-1.5 min-w-0">
            <Loader2 v-if="draft.evaluatingRouting" class="h-3 w-3 animate-spin shrink-0" />
            <Sparkles v-else class="h-3 w-3 shrink-0" />
            <span v-if="draft.routingOverridden" class="truncate">
              <template v-if="draft.routingEval?.evaluation.matched_rule_name">
                Manual library (rule "{{ draft.routingEval.evaluation.matched_rule_name }}" overridden · Pinned)
              </template>
              <template v-else>
                Pinned to selected library
              </template>
            </span>
            <span v-else-if="draft.routingEval?.evaluation.matched_rule_name" class="truncate">
              Matched routing rule: <strong>{{ draft.routingEval.evaluation.matched_rule_name }}</strong>
            </span>
            <span v-else>Evaluating routing rules…</span>
          </div>
          <button
            v-if="draft.routingOverridden && draft.routingEval?.evaluation.matched_rule_id && !draft.created"
            type="button"
            class="underline text-[11px] text-accent cursor-pointer shrink-0"
            @click="emit('applyRule', draft.key)"
          >
            Apply rule
          </button>
        </div>

        <!-- Primary Version Fields -->
        <div class="grid grid-cols-1 sm:grid-cols-2 gap-2.5">
          <div class="min-w-0 space-y-1">
            <label :for="`add-lib-${draft.key}`" class="block font-mono text-[10px] uppercase tracking-wider text-muted">
              Library
            </label>
            <select
              :id="`add-lib-${draft.key}`"
              :value="draft.libraryId"
              :disabled="draft.created || submitting"
              class="h-10 sm:h-8 w-full border border-border bg-card px-2 text-base sm:text-xs text-fg rounded-ui focus:border-border-strong focus:outline-none focus-visible:outline-2 focus-visible:outline-accent disabled:opacity-60"
              @change="emit('updateLibrary', draft.key, ($event.target as HTMLSelectElement).value)"
            >
              <option v-for="lib in matchingLibraries" :key="String(lib.id)" :value="String(lib.id)">
                {{ lib.name }}{{ existingLibraryIds.includes(String(lib.id)) ? ' (has title)' : '' }}
              </option>
            </select>
          </div>

          <div class="min-w-0 space-y-1">
            <label :for="`add-prof-${draft.key}`" class="block font-mono text-[10px] uppercase tracking-wider text-muted">
              Quality Profile
            </label>
            <select
              :id="`add-prof-${draft.key}`"
              :value="draft.profileId"
              :disabled="draft.created || submitting"
              class="h-10 sm:h-8 w-full border border-border bg-card px-2 text-base sm:text-xs text-fg rounded-ui focus:border-border-strong focus:outline-none focus-visible:outline-2 focus-visible:outline-accent disabled:opacity-60"
              @change="emit('updateProfile', draft.key, ($event.target as HTMLSelectElement).value)"
            >
              <option value="">Library Default</option>
              <option v-for="p in compatibleProfiles" :key="String(p.id)" :value="String(p.id)">
                {{ qualityProfileOptionLabel(p) }}
              </option>
            </select>
            <p v-if="draft.dailyDefaultApplied" class="text-[11px] text-accent">
              Auto-selected library's Daily Show default profile.
            </p>
          </div>

          <div v-if="rootFoldersFor(draft.libraryId).length !== 1" class="min-w-0 space-y-1 sm:col-span-2">
            <label :for="`add-rf-${draft.key}`" class="block font-mono text-[10px] uppercase tracking-wider text-muted">
              Root Folder
            </label>
            <select
              :id="`add-rf-${draft.key}`"
              :value="draft.rootFolderId"
              :disabled="draft.created || submitting"
              class="h-10 sm:h-8 w-full border border-border bg-card px-2 font-mono text-base sm:text-xs text-fg rounded-ui focus:border-border-strong focus:outline-none focus-visible:outline-2 focus-visible:outline-accent disabled:opacity-60"
              @change="emit('updateRootFolder', draft.key, ($event.target as HTMLSelectElement).value)"
            >
              <option v-if="rootFoldersFor(draft.libraryId).length === 0" value="">
                No root folder configured
              </option>
              <option v-for="rf in rootFoldersFor(draft.libraryId)" :key="String(rf.id)" :value="String(rf.id)">
                {{ rf.path }}
              </option>
            </select>
          </div>

          <div class="min-w-0 space-y-1">
            <label :for="`add-label-${draft.key}`" class="block font-mono text-[10px] uppercase tracking-wider text-muted">
              Version Label
            </label>
            <input
              :id="`add-label-${draft.key}`"
              data-testid="version-label-input"
              type="text"
              :value="draft.label"
              :disabled="draft.created || submitting"
              placeholder="e.g. 4K Remux, Director's Cut"
              class="h-10 sm:h-8 w-full border bg-card px-2 text-base sm:text-xs text-fg rounded-ui focus:border-border-strong focus:outline-none focus-visible:outline-2 focus-visible:outline-accent disabled:opacity-60"
              :class="validationErrors[draft.key] ? 'border-err/60' : 'border-border'"
              @input="emit('updateLabel', draft.key, ($event.target as HTMLInputElement).value)"
            />
          </div>

          <div class="min-w-0 space-y-1">
            <label :for="`add-lang-${draft.key}`" class="block font-mono text-[10px] uppercase tracking-wider text-muted">
              Target Audio Language
            </label>
            <select
              :id="`add-lang-${draft.key}`"
              data-testid="version-language-select"
              :value="draft.preferredLanguage"
              :disabled="draft.created || submitting"
              class="h-10 sm:h-8 w-full border border-border bg-card px-2 text-base sm:text-xs text-fg rounded-ui focus:border-border-strong focus:outline-none focus-visible:outline-2 focus-visible:outline-accent disabled:opacity-60"
              @change="emit('updatePreferredLanguage', draft.key, ($event.target as HTMLSelectElement).value)"
            >
              <option value="">Inherit Quality Profile</option>
              <option v-for="lang in TARGET_LANGUAGE_OPTIONS" :key="lang" :value="lang">
                {{ lang }}
              </option>
            </select>
          </div>

          <!-- Movie Edition Input + Presets -->
          <div v-if="activeType === 'movie'" class="min-w-0 space-y-1.5 sm:col-span-2">
            <label :for="`add-ed-${draft.key}`" class="block font-mono text-[10px] uppercase tracking-wider text-muted">
              Edition (optional)
            </label>
            <input
              :id="`add-ed-${draft.key}`"
              data-testid="version-edition-input"
              type="text"
              :value="draft.edition"
              :disabled="draft.created || submitting"
              placeholder="Director's Cut, Extended, IMAX..."
              class="h-10 sm:h-8 w-full border border-border bg-card px-2 text-base sm:text-xs text-fg rounded-ui focus:border-border-strong focus:outline-none focus-visible:outline-2 focus-visible:outline-accent disabled:opacity-60"
              @input="emit('updateEdition', draft.key, ($event.target as HTMLInputElement).value)"
            />
            <div class="flex flex-wrap gap-1.5">
              <button
                v-for="preset in EDITION_PRESETS"
                :key="preset"
                type="button"
                :disabled="draft.created || submitting"
                class="min-h-9 sm:min-h-0 px-2.5 py-1 sm:px-2 sm:py-0.5 text-xs sm:text-[11px] font-mono border rounded-chip transition-colors cursor-pointer disabled:opacity-50"
                :class="
                  draft.edition.trim().toLowerCase() === preset.toLowerCase()
                    ? 'border-accent bg-accent text-accent-fg'
                    : 'border-border bg-card text-muted hover:border-border-strong hover:text-fg'
                "
                @click="selectEditionPreset(draft, preset)"
              >
                {{ preset }}
              </button>
            </div>
          </div>

          <!-- TV / Anime Per-Version Monitor Preset & Future Items -->
          <div v-else class="grid grid-cols-1 sm:grid-cols-2 gap-2.5 sm:col-span-2">
            <div class="min-w-0 space-y-1">
              <label :for="`add-mon-${draft.key}`" class="block font-mono text-[10px] uppercase tracking-wider text-muted">
                Monitor Preset
              </label>
              <select
                :id="`add-mon-${draft.key}`"
                data-testid="version-monitor-preset-select"
                :value="draft.monitorPreset"
                :disabled="draft.created || submitting"
                class="h-10 sm:h-8 w-full border border-border bg-card px-2 text-base sm:text-xs text-fg rounded-ui focus:border-border-strong focus:outline-none focus-visible:outline-2 focus-visible:outline-accent disabled:opacity-60"
                @change="emit('updateMonitorPreset', draft.key, ($event.target as HTMLSelectElement).value as MonitorPreset)"
              >
                <option v-for="opt in MONITOR_PRESET_OPTIONS" :key="opt.value" :value="opt.value">
                  {{ opt.label }}
                </option>
              </select>
            </div>
            <div class="min-w-0 space-y-1">
              <label :for="`add-mon-new-${draft.key}`" class="block font-mono text-[10px] uppercase tracking-wider text-muted">
                Monitor New Items
              </label>
              <select
                :id="`add-mon-new-${draft.key}`"
                data-testid="version-monitor-new-items-select"
                :value="draft.monitorNewItems"
                :disabled="draft.created || submitting"
                class="h-10 sm:h-8 w-full border border-border bg-card px-2 text-base sm:text-xs text-fg rounded-ui focus:border-border-strong focus:outline-none focus-visible:outline-2 focus-visible:outline-accent disabled:opacity-60"
                @change="emit('updateMonitorNewItems', draft.key, ($event.target as HTMLSelectElement).value as MonitorNewItems)"
              >
                <option v-for="opt in MONITOR_NEW_ITEMS_OPTIONS" :key="opt.value" :value="opt.value">
                  {{ opt.label }}
                </option>
              </select>
            </div>
          </div>

          <!-- Tags (always visible, with inline tag creation) -->
          <div class="min-w-0 space-y-1.5 sm:col-span-2">
            <label :for="`add-tag-input-${draft.key}`" class="block font-mono text-[10px] uppercase tracking-wider text-muted">
              Tags (optional)
            </label>
            <div v-if="tags.length > 0" class="flex flex-wrap gap-1.5">
              <button
                v-for="tag in tags"
                :key="String(tag.id)"
                type="button"
                :disabled="draft.created || submitting"
                class="min-h-9 sm:min-h-0 px-2.5 py-1 sm:px-2 sm:py-0.5 text-xs font-mono border rounded-chip transition-colors cursor-pointer disabled:opacity-50"
                :class="
                  draft.tagIds.includes(String(tag.id))
                    ? 'border-accent bg-accent text-accent-fg'
                    : 'border-border bg-card text-fg hover:border-border-strong'
                "
                @click="emit('toggleTag', draft.key, String(tag.id))"
              >
                #{{ tag.name }}
              </button>
            </div>
            <div v-if="!draft.created" class="flex items-center gap-1.5">
              <input
                :id="`add-tag-input-${draft.key}`"
                v-model="newTagInputs[draft.key]"
                data-testid="version-new-tag-input"
                type="text"
                :disabled="submitting"
                placeholder="Add new tag (e.g. kids, 4k, anime)..."
                class="h-9 sm:h-7 flex-1 min-w-0 border border-border bg-card px-2 font-mono text-base sm:text-xs text-fg rounded-ui focus:border-border-strong focus:outline-none focus-visible:outline-2 focus-visible:outline-accent disabled:opacity-60"
                @keydown.enter.prevent="submitNewTag(draft.key)"
              />
              <button
                type="button"
                data-testid="version-add-tag-btn"
                :disabled="submitting || !(newTagInputs[draft.key] ?? '').trim()"
                class="inline-flex h-9 sm:h-7 shrink-0 items-center gap-1 border border-border bg-card px-2.5 text-xs font-medium text-fg hover:border-border-strong rounded-ui cursor-pointer disabled:opacity-50"
                @click="submitNewTag(draft.key)"
              >
                <Plus class="h-3 w-3" />
                Add
              </button>
            </div>
          </div>
        </div>

        <!-- Strict targeting hint -->
        <p
          v-if="draft.preferredLanguage || draft.edition.trim()"
          class="text-[11px] text-muted"
        >
          Strict targeting: Auto Search and RSS will search for and require
          <strong v-if="draft.preferredLanguage">{{ draft.preferredLanguage }} audio</strong>
          <span v-if="draft.preferredLanguage && draft.edition.trim()"> and </span>
          <strong v-if="draft.edition.trim()">{{ draft.edition.trim() }}</strong>
          (bare MULTI or mismatched cuts are rejected).
        </p>

        <!-- Expandable Per-Version Advanced Options -->
        <div class="border-t border-border pt-2">
          <button
            type="button"
            data-testid="version-more-options-btn"
            class="inline-flex min-h-9 sm:min-h-0 items-center gap-1 text-[11px] font-mono text-muted hover:text-fg cursor-pointer"
            @click="emit('toggleAdvanced', draft.key)"
          >
            <ChevronUp v-if="draft.showAdvanced" class="h-3.5 w-3.5" />
            <ChevronDown v-else class="h-3.5 w-3.5" />
            <span>{{ advancedSummary(draft) }}</span>
          </button>

          <div v-if="draft.showAdvanced" class="mt-2.5 space-y-3">
            <!-- Edition for TV / Anime inside More Options -->
            <div v-if="activeType !== 'movie'" class="space-y-1.5">
              <label :for="`add-tv-ed-${draft.key}`" class="block font-mono text-[10px] uppercase tracking-wider text-muted">
                Edition (optional)
              </label>
              <input
                :id="`add-tv-ed-${draft.key}`"
                data-testid="version-edition-input"
                type="text"
                :value="draft.edition"
                :disabled="draft.created || submitting"
                placeholder="Extended, Remastered, Uncut..."
                class="h-10 sm:h-8 w-full border border-border bg-card px-2 text-base sm:text-xs text-fg rounded-ui focus:border-border-strong focus:outline-none focus-visible:outline-2 focus-visible:outline-accent disabled:opacity-60"
                @input="emit('updateEdition', draft.key, ($event.target as HTMLInputElement).value)"
              />
            </div>

            <!-- Per-Version Folder Override (only shown for multi-version adds) + Routing Mode -->
            <div class="grid grid-cols-1 sm:grid-cols-2 gap-2.5">
              <div
                v-if="drafts.length > 1 || existingLibraryIds.includes(draft.libraryId) || draft.folderPathTouched"
                class="min-w-0 space-y-1"
              >
                <label :for="`add-folder-${draft.key}`" class="block font-mono text-[10px] uppercase tracking-wider text-muted">
                  Custom Folder Override
                </label>
                <input
                  :id="`add-folder-${draft.key}`"
                  data-testid="version-folder-path-input"
                  type="text"
                  :value="draft.folderPath"
                  :placeholder="baseFolderName"
                  :disabled="draft.created || submitting"
                  class="h-10 sm:h-8 w-full border border-border bg-card px-2 font-mono text-base sm:text-xs text-fg rounded-ui focus:border-border-strong focus:outline-none focus-visible:outline-2 focus-visible:outline-accent disabled:opacity-60"
                  @input="emit('updateFolderPath', draft.key, ($event.target as HTMLInputElement).value)"
                />
              </div>

              <div
                class="min-w-0 space-y-1"
                :class="
                  drafts.length > 1 || existingLibraryIds.includes(draft.libraryId) || draft.folderPathTouched
                    ? ''
                    : 'sm:col-span-2'
                "
              >
                <label :for="`add-rmode-${draft.key}`" class="block font-mono text-[10px] uppercase tracking-wider text-muted">
                  Routing Mode
                </label>
                <select
                  :id="`add-rmode-${draft.key}`"
                  :value="draft.routingMode"
                  :disabled="draft.created || submitting"
                  class="h-10 sm:h-8 w-full border border-border bg-card px-2 text-base sm:text-xs text-fg rounded-ui focus:border-border-strong focus:outline-none focus-visible:outline-2 focus-visible:outline-accent disabled:opacity-60"
                  @change="emit('updateRoutingMode', draft.key, ($event.target as HTMLSelectElement).value as RoutingMode)"
                >
                  <option value="auto">Auto (follow rules)</option>
                  <option value="pinned">Pinned (stay in library)</option>
                </select>
              </div>
            </div>
          </div>
        </div>

        <!-- Inline Card Validation Error -->
        <p
          v-if="validationErrors[draft.key]"
          role="alert"
          class="border border-err/50 bg-err-soft px-2.5 py-1.5 text-xs text-err rounded-ui"
        >
          {{ validationErrors[draft.key] }}
        </p>
      </div>
    </div>

    <!-- Same-Folder Coexisting Versions Warning -->
    <div
      v-if="sameFolderCollisionWarning"
      data-testid="same-folder-warning"
      class="flex items-start gap-2 border border-warn/40 bg-warn-soft px-3 py-2 text-xs text-warn rounded-ui"
    >
      <AlertTriangle class="h-3.5 w-3.5 shrink-0 mt-0.5" />
      <span>
        Multiple versions target the same folder.
        <template v-if="folderLayout === 'shared_folder'">
          Ensure your naming template includes <code class="font-mono">{Quality Full}</code> or
          <code class="font-mono">{Edition}</code> so files do not overwrite each other (or set a custom
          folder path under <strong>More options</strong>).
        </template>
        <template v-else>
          Set distinct folder paths under <strong>More options</strong> if you want each version in its own folder.
        </template>
      </span>
    </div>
  </div>
</template>
