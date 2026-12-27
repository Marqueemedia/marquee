<script setup lang="ts">
/**
 * Profile selector, clone, create, and mode header bar inside QualityProfileEditor.
 */
import { ChevronDown, ChevronRight, Plus, Sparkles } from 'lucide-vue-next';
import { computed, ref } from 'vue';
import type { QualityProfileResponse } from '@/api/quality';
import { profileTargetLabel } from './presets';

const props = defineProps<{
  mode: 'simple' | 'advanced';
  profiles: QualityProfileResponse[];
  selectedId: string;
  expanded: boolean;
  showRawScores: boolean;
}>();

const emit = defineEmits<{
  'update:expanded': [value: boolean];
  'update:showRawScores': [value: boolean];
  select: [profile: QualityProfileResponse];
  selectById: [id: string];
  openSync: [];
  openCreate: [];
}>();

const profileSearch = ref('');

const filteredProfiles = computed(() => {
  const q = profileSearch.value.trim().toLowerCase();
  if (!q) return props.profiles;
  return props.profiles.filter(
    (p) => p.name.toLowerCase().includes(q) || p.source.toLowerCase().includes(q),
  );
});

function onSelectChange(ev: Event): void {
  const el = ev.target as HTMLSelectElement;
  const nextId = el.value;
  el.value = props.selectedId;
  emit('selectById', nextId);
}
</script>

<template>
  <div class="space-y-3">
    <div class="flex flex-wrap items-center justify-between gap-2">
      <div class="flex flex-wrap items-center gap-2 min-w-0">
        <span class="micro-label">
          {{ mode === 'simple' ? 'SIMPLE PROFILES' : 'ADVANCED PROFILES' }} ({{ profiles.length }})
        </span>
        <select
          v-if="profiles.length > 1 && !expanded"
          :value="selectedId"
          aria-label="Select quality profile"
          class="field w-auto min-w-[190px] max-w-[280px] text-base sm:text-xs"
          @change="onSelectChange"
        >
          <option v-for="p in profiles" :key="String(p.id)" :value="String(p.id)">
            {{ p.name }} ({{ p.media_type }})
          </option>
        </select>
        <button
          v-if="profiles.length > 1"
          type="button"
          class="btn btn-sm"
          @click="emit('update:expanded', !expanded)"
        >
          <ChevronDown v-if="expanded" class="h-3.5 w-3.5" />
          <ChevronRight v-else class="h-3.5 w-3.5" />
          <span>{{ expanded ? 'Collapse' : `Browse All (${profiles.length})` }}</span>
        </button>
        <input
          v-if="expanded && profiles.length > 4"
          v-model="profileSearch"
          type="text"
          aria-label="Filter quality profiles"
          placeholder="Filter profiles…"
          class="field w-full sm:w-44 text-base sm:text-xs"
        />
      </div>

      <div class="flex flex-wrap items-center gap-2 shrink-0">
        <label
          v-if="mode === 'advanced'"
          class="inline-flex items-center gap-2 rounded-ui border border-border bg-card px-2.5 py-1.5 text-xs text-fg cursor-pointer select-none"
        >
          <input
            :checked="showRawScores"
            type="checkbox"
            class="accent-[var(--accent)]"
            @change="emit('update:showRawScores', ($event.target as HTMLInputElement).checked)"
          />
          <span>Show Raw Scores</span>
        </label>
        <button v-if="mode === 'advanced'" type="button" class="btn btn-sm" @click="emit('openSync')">
          <Sparkles class="h-3.5 w-3.5" />
          <span>Sync from Community</span>
        </button>
        <button type="button" class="btn btn-sm btn-primary" @click="emit('openCreate')">
          <Plus class="h-3.5 w-3.5" />
          <span>New {{ mode === 'simple' ? 'Simple' : 'Advanced' }} Profile</span>
        </button>
      </div>
    </div>

    <!-- Collapsible Profile Cards Grid -->
    <div v-if="expanded && profiles.length" class="grid gap-2 sm:grid-cols-2 lg:grid-cols-4">
      <button
        v-for="p in filteredProfiles"
        :key="String(p.id)"
        type="button"
        class="text-left rounded-ui border p-3 transition-colors cursor-pointer"
        :class="
          String(p.id) === selectedId
            ? 'border-accent bg-accent/10 ring-1 ring-accent/40'
            : 'border-border bg-card hover:border-border-strong'
        "
        @click="emit('select', p)"
      >
        <div class="flex items-center justify-between gap-2">
          <span class="text-xs font-semibold text-fg truncate">{{ p.name }}</span>
          <span class="chip uppercase text-[10px] shrink-0">{{ p.source }}</span>
        </div>
        <div class="mt-1 flex items-center justify-between gap-2 text-[11px] text-muted">
          <span class="truncate">{{ profileTargetLabel(p) }}</span>
          <span class="uppercase shrink-0">{{ p.media_type }}</span>
        </div>
      </button>
    </div>
  </div>
</template>
