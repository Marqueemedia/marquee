<script setup lang="ts">
import { Sparkles } from 'lucide-vue-next';
import type { LibraryResponse, RootFolderResponse } from '@/api/libraries';
import type { QualityProfileResponse } from '@/api/quality';
import type { EvaluateRoutingResponse } from '@/api/routing';
import { qualityProfileOptionLabel } from '@/lib/quality';
import type { LibraryAddSelection } from './useAddMediaRouting';

defineProps<{
  matchingLibraries: LibraryResponse[];
  isMultiLibrary: boolean;
  profiles: QualityProfileResponse[];
  rootFolders: RootFolderResponse[];
  existingLibraryIds: string[];
  selectedCount: number;
  routingEval: EvaluateRoutingResponse | null;
  routingOverridden: boolean;
  librarySelections: Record<string, LibraryAddSelection>;
  chosenLibraryId: string;
  chosenRootFolderId: string;
  chosenProfileId: string;
}>();

const emit = defineEmits<{
  applyRule: [];
  toggleLibrary: [libraryId: string];
  'update:chosenLibraryId': [value: string];
  'update:chosenRootFolderId': [value: string];
  'update:chosenProfileId': [value: string];
}>();
</script>

<template>
  <!-- Matched Routing Rule Badge -->
  <div
    v-if="routingEval?.evaluation.matched_rule_name"
    class="sm:col-span-2 flex flex-wrap items-center justify-between gap-2 px-3 py-2 border rounded-ui text-xs"
    :class="
      routingOverridden
        ? 'border-border bg-bg text-muted'
        : 'border-accent/40 bg-accent-soft text-accent'
    "
  >
    <div class="flex items-center gap-1.5 min-w-0">
      <Sparkles class="h-3.5 w-3.5 shrink-0" />
      <span v-if="routingOverridden">
        Manual library selection (rule "{{ routingEval.evaluation.matched_rule_name }}" overridden · Pinned)
      </span>
      <span v-else class="truncate">
        Matched routing rule: <strong>{{ routingEval.evaluation.matched_rule_name }}</strong>
      </span>
    </div>
    <button
      v-if="routingOverridden"
      type="button"
      class="underline text-xs text-accent cursor-pointer shrink-0"
      @click="emit('applyRule')"
    >
      Apply rule
    </button>
  </div>

  <!-- Multi-Library Checklist (when 2+ compatible libraries exist) -->
  <div v-if="isMultiLibrary" class="space-y-2 sm:col-span-2">
    <div class="flex items-center justify-between gap-2">
      <span class="block font-mono text-[10px] uppercase tracking-wider text-muted">
        Destination Libraries ({{ selectedCount }} selected)
      </span>
      <span class="font-mono text-[10px] text-subtle">
        Select one or more to add coexisting versions
      </span>
    </div>
    <div class="space-y-2">
      <div
        v-for="lib in matchingLibraries"
        :key="String(lib.id)"
        class="border rounded-ui p-2.5 space-y-2 transition-colors"
        :class="
          librarySelections[String(lib.id)]?.selected
            ? 'border-accent bg-bg'
            : 'border-border bg-card/60'
        "
      >
        <div class="flex flex-wrap items-center justify-between gap-2">
          <label class="inline-flex items-center gap-2 text-xs font-semibold text-fg cursor-pointer">
            <input
              type="checkbox"
              :checked="Boolean(librarySelections[String(lib.id)]?.selected)"
              class="h-4 w-4 accent-accent"
              @change="emit('toggleLibrary', String(lib.id))"
            />
            <span>{{ lib.name }}</span>
          </label>
          <div class="flex items-center gap-1.5 font-mono text-[10px] text-muted">
            <span
              v-if="existingLibraryIds.includes(String(lib.id))"
              class="px-1.5 py-0.5 border border-ok/40 bg-ok-soft text-ok rounded-chip"
            >
              Already in library
            </span>
            <span v-if="lib.root_folders.length === 1" class="truncate max-w-[180px]">
              {{ lib.root_folders[0]?.path }}
            </span>
          </div>
        </div>

        <div
          v-if="librarySelections[String(lib.id)]?.selected && librarySelections[String(lib.id)]"
          class="grid gap-2 sm:grid-cols-2 pt-1"
        >
          <div v-if="lib.root_folders.length > 1" class="space-y-1">
            <label class="block font-mono text-[10px] uppercase tracking-wider text-muted">
              Root Folder
            </label>
            <select
              v-model="librarySelections[String(lib.id)]!.rootFolderId"
              class="h-10 sm:h-8 w-full border border-border bg-card px-2 text-base sm:text-xs text-fg rounded-ui"
            >
              <option v-for="rf in lib.root_folders" :key="String(rf.id)" :value="String(rf.id)">
                {{ rf.path }}
              </option>
            </select>
          </div>
          <div class="space-y-1" :class="lib.root_folders.length <= 1 ? 'sm:col-span-2' : ''">
            <label class="block font-mono text-[10px] uppercase tracking-wider text-muted">
              Quality Profile
            </label>
            <select
              v-model="librarySelections[String(lib.id)]!.profileId"
              class="h-10 sm:h-8 w-full border border-border bg-card px-2 text-base sm:text-xs text-fg rounded-ui"
            >
              <option value="">Library Default</option>
              <option v-for="p in profiles" :key="String(p.id)" :value="String(p.id)">
                {{ qualityProfileOptionLabel(p) }}
              </option>
            </select>
          </div>
        </div>
      </div>
    </div>
  </div>

  <!-- Single-Library Selectors -->
  <template v-else>
    <div class="space-y-1">
      <label class="block font-mono text-[10px] uppercase tracking-wider text-muted">
        Library
      </label>
      <select
        :value="chosenLibraryId"
        class="h-10 sm:h-9 w-full border border-border bg-bg px-2.5 text-base sm:text-sm text-fg rounded-ui"
        @change="emit('update:chosenLibraryId', ($event.target as HTMLSelectElement).value)"
      >
        <option v-for="lib in matchingLibraries" :key="String(lib.id)" :value="String(lib.id)">
          {{ lib.name }}
        </option>
      </select>
    </div>

    <div class="space-y-1">
      <label class="block font-mono text-[10px] uppercase tracking-wider text-muted">
        Root Folder
      </label>
      <select
        :value="chosenRootFolderId"
        class="h-10 sm:h-9 w-full border border-border bg-bg px-2.5 text-base sm:text-sm text-fg rounded-ui"
        @change="emit('update:chosenRootFolderId', ($event.target as HTMLSelectElement).value)"
      >
        <option v-for="rf in rootFolders" :key="String(rf.id)" :value="String(rf.id)">
          {{ rf.path }}
        </option>
      </select>
    </div>

    <div class="space-y-1">
      <label class="block font-mono text-[10px] uppercase tracking-wider text-muted">
        Quality Profile
      </label>
      <select
        :value="chosenProfileId"
        class="h-10 sm:h-9 w-full border border-border bg-bg px-2.5 text-base sm:text-sm text-fg rounded-ui"
        @change="emit('update:chosenProfileId', ($event.target as HTMLSelectElement).value)"
      >
        <option value="">Library Default</option>
        <option v-for="p in profiles" :key="String(p.id)" :value="String(p.id)">
          {{ qualityProfileOptionLabel(p) }}
        </option>
      </select>
    </div>
  </template>
</template>
