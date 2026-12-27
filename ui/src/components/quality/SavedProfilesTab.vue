<script setup lang="ts">
/**
 * Saved Quality Profiles list tab for `QualitySettingsView`.
 *
 * Provides mode filter pills, text search, and per-profile Edit, Clone to Advanced,
 * Mode Toggle, and Delete actions.
 */
import { computed, ref } from 'vue';
import { ArrowRightLeft, Copy, Pencil, Plus, Trash2 } from 'lucide-vue-next';
import type { QualityProfileResponse } from '@/api/quality';
import { qualityDisplayLabel } from '@/lib/quality';

const props = defineProps<{
  profiles: QualityProfileResponse[];
  togglingModeId: string | null;
  cloningProfileId: string | null;
}>();

const emit = defineEmits<{
  create: [mode: 'simple' | 'advanced'];
  edit: [profile: QualityProfileResponse];
  cloneToAdvanced: [profile: QualityProfileResponse];
  toggleMode: [profile: QualityProfileResponse];
  deleteProfile: [profile: QualityProfileResponse];
}>();

const savedSearch = ref('');
const savedModeFilter = ref<'all' | 'simple' | 'advanced'>('all');

const simpleCount = computed(() => props.profiles.filter((p) => p.mode === 'simple').length);
const advancedCount = computed(() => props.profiles.filter((p) => p.mode !== 'simple').length);

const filteredSavedProfiles = computed(() => {
  const q = savedSearch.value.trim().toLowerCase();
  return props.profiles.filter((p) => {
    const isSimple = p.mode === 'simple';
    if (savedModeFilter.value === 'simple' && !isSimple) return false;
    if (savedModeFilter.value === 'advanced' && isSimple) return false;
    if (!q) return true;
    return (
      p.name.toLowerCase().includes(q) ||
      p.media_type.toLowerCase().includes(q) ||
      p.source.toLowerCase().includes(q)
    );
  });
});

function targetSummary(p: QualityProfileResponse): string {
  const allowed = (p.qualities ?? []).filter((q) => q.allowed);
  if (!allowed.length) return qualityDisplayLabel(p.cutoff_quality);
  const lowest = qualityDisplayLabel(allowed[allowed.length - 1].name);
  const target = qualityDisplayLabel(p.cutoff_quality);
  return lowest === target ? target : `${lowest} → ${target}`;
}
</script>

<template>
  <section class="space-y-3">
    <div class="flex flex-wrap items-center justify-between gap-2">
      <div class="flex flex-wrap items-center gap-1.5">
        <button
          v-for="pill in ([
            { key: 'all', label: `All (${profiles.length})` },
            { key: 'simple', label: `Simple (${simpleCount})` },
            { key: 'advanced', label: `Advanced (${advancedCount})` },
          ] as const)"
          :key="pill.key"
          type="button"
          class="px-2.5 py-1 rounded-ui border text-xs font-medium cursor-pointer"
          :class="savedModeFilter === pill.key ? 'border-accent bg-accent text-accent-fg' : 'border-border bg-card text-muted'"
          @click="savedModeFilter = pill.key"
        >
          {{ pill.label }}
        </button>
      </div>
      <div class="flex flex-wrap items-center gap-2">
        <input
          v-model="savedSearch"
          type="text"
          aria-label="Search saved profiles"
          placeholder="Search profiles…"
          class="field w-full sm:w-52 text-base sm:text-xs"
        />
        <button type="button" class="btn btn-sm btn-primary" @click="emit('create', 'simple')">
          <Plus class="h-3.5 w-3.5" />
          <span>New Simple</span>
        </button>
        <button type="button" class="btn btn-sm" @click="emit('create', 'advanced')">
          <Plus class="h-3.5 w-3.5" />
          <span>New Advanced</span>
        </button>
      </div>
    </div>

    <div v-if="!filteredSavedProfiles.length" class="border border-dashed border-border rounded-ui py-10 text-center text-sm text-muted">
      No quality profiles match this filter.
    </div>
    <div v-else class="divide-y divide-border border border-border rounded-ui bg-card">
      <div
        v-for="p in filteredSavedProfiles"
        :key="String(p.id)"
        class="flex flex-wrap items-center justify-between gap-3 px-4 py-3 text-xs"
      >
        <div class="min-w-0 space-y-1">
          <div class="flex flex-wrap items-center gap-1.5">
            <span class="text-sm font-semibold text-fg">{{ p.name }}</span>
            <span class="chip" :class="p.mode === 'simple' ? 'text-ok' : 'text-info'">
              {{ p.mode === 'simple' ? 'SIMPLE' : 'TRASH / ADVANCED' }}
            </span>
            <span class="chip uppercase">{{ p.media_type }}</span>
            <span class="chip uppercase">{{ p.source }}</span>
          </div>
          <div class="font-mono text-[11px] text-muted">
            {{ targetSummary(p) }} · {{ p.upgrade_allowed ? 'Upgrades on' : 'No upgrades' }}
          </div>
        </div>

        <div class="flex flex-wrap items-center gap-1.5 shrink-0">
          <button type="button" class="btn btn-sm" @click="emit('edit', p)">
            <Pencil class="h-3.5 w-3.5" />
            <span>Edit</span>
          </button>
          <button
            v-if="p.mode === 'simple'"
            type="button"
            class="btn btn-sm"
            :disabled="cloningProfileId === String(p.id)"
            @click="emit('cloneToAdvanced', p)"
          >
            <Copy class="h-3.5 w-3.5" />
            <span>Clone to Advanced</span>
          </button>
          <button
            type="button"
            class="btn btn-sm"
            :disabled="togglingModeId === String(p.id)"
            @click="emit('toggleMode', p)"
          >
            <ArrowRightLeft class="h-3.5 w-3.5" />
            <span>{{ p.mode === 'simple' ? 'To Advanced' : 'To Simple' }}</span>
          </button>
          <button
            type="button"
            class="btn btn-sm btn-danger"
            :aria-label="`Delete profile ${p.name}`"
            @click="emit('deleteProfile', p)"
          >
            <Trash2 class="h-3.5 w-3.5" />
          </button>
        </div>
      </div>
    </div>
  </section>
</template>
