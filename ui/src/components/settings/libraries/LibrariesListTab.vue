<script setup lang="ts">
import { Folder, Pencil, Plus, RefreshCw, Star, Trash2 } from 'lucide-vue-next';
import type { LibraryResponse } from '@/api/libraries';
import type { QualityProfileResponse } from '@/api/quality';
import { useJobsStore } from '@/stores/jobs';

const props = defineProps<{
  libraries: LibraryResponse[];
  profiles: QualityProfileResponse[];
  loading: boolean;
  scanningAll: boolean;
  settingDefaultId?: string | null;
  canManage: boolean;
  canDelete: boolean;
}>();

const emit = defineEmits<{
  scanAll: [];
  create: [];
  scan: [lib: LibraryResponse];
  setDefault: [lib: LibraryResponse];
  edit: [lib: LibraryResponse];
  delete: [lib: LibraryResponse];
}>();

const jobsStore = useJobsStore();

function profileName(profileId: number | string | null | undefined): string {
  if (profileId == null) return 'None';
  return props.profiles.find((p) => String(p.id) === String(profileId))?.name ?? `Profile #${profileId}`;
}

function scanProfileLabel(lib: LibraryResponse): string {
  if (lib.scan_quality_profile_mode === 'none') return 'Scan Profile: None';
  if (lib.scan_quality_profile_mode === 'best_match') return 'Scan Profile: Auto-match (Simple)';
  if (lib.scan_quality_profile_mode === 'explicit' && lib.scan_quality_profile_id != null) {
    return `Scan Profile: ${profileName(lib.scan_quality_profile_id)}`;
  }
  return 'Scan Profile: Library Default';
}

function scanLabelModeText(lib: LibraryResponse): string {
  if (lib.scan_label_mode === 'library_name') return 'Scan Labels: Library Name';
  if (lib.scan_label_mode === 'custom' && lib.scan_custom_label) {
    return `Scan Labels: ${lib.scan_custom_label}`;
  }
  if (lib.scan_label_mode === 'default') return 'Scan Labels: Default';
  return 'Scan Labels: Auto-match';
}
</script>

<template>
  <section class="space-y-4">
    <div v-if="canManage" class="flex flex-wrap justify-end gap-2">
      <button
        v-if="libraries.length > 0"
        type="button"
        class="btn"
        :disabled="scanningAll"
        @click="emit('scanAll')"
      >
        <RefreshCw class="h-3.5 w-3.5" :class="{ 'animate-spin': scanningAll }" />
        <span>Scan All</span>
      </button>
      <button type="button" class="btn btn-primary" @click="emit('create')">
        <Plus class="h-3.5 w-3.5" />
        <span>Add Library</span>
      </button>
    </div>

    <div v-if="loading" class="py-10 text-center text-xs font-mono text-muted">Loading libraries…</div>
    <div
      v-else-if="libraries.length === 0"
      class="border border-dashed border-border rounded-ui py-10 text-center text-sm text-muted"
    >
      No libraries configured yet. Create a Movie, TV, or Anime library to get started.
    </div>

    <div v-else class="space-y-3">
      <article
        v-for="lib in libraries"
        :key="String(lib.id)"
        class="border border-border bg-card rounded-ui overflow-hidden"
      >
        <header class="flex flex-wrap items-center justify-between gap-2 bg-obi px-4 py-2.5 border-b border-border">
          <div class="flex items-center gap-2 min-w-0">
            <span class="text-sm font-semibold text-fg truncate">{{ lib.name }}</span>
            <span class="px-1.5 py-0.5 font-mono text-[10px] uppercase border border-border bg-card text-muted rounded-chip">
              {{ lib.media_type }}
            </span>
            <span
              v-if="lib.is_default"
              class="px-1.5 py-0.5 font-mono text-[10px] uppercase border border-accent/40 bg-card text-accent rounded-chip"
            >
              Default
            </span>
            <span v-if="!lib.enabled" class="px-1.5 py-0.5 font-mono text-[10px] uppercase bg-warn-soft text-warn rounded-chip">
              Disabled
            </span>
          </div>

          <div class="flex flex-wrap items-center gap-1.5 shrink-0">
            <button
              v-if="canManage && lib.enabled && !lib.is_default"
              type="button"
              class="btn btn-sm"
              :disabled="settingDefaultId === String(lib.id)"
              @click="emit('setDefault', lib)"
            >
              <Star class="h-3.5 w-3.5" />
              <span>Set Default</span>
            </button>
            <button
              v-if="canManage"
              type="button"
              class="btn btn-sm"
              :disabled="Boolean(jobsStore.activeScanForLibrary(String(lib.id)))"
              @click="emit('scan', lib)"
            >
              <RefreshCw
                class="h-3.5 w-3.5"
                :class="{ 'animate-spin': Boolean(jobsStore.activeScanForLibrary(String(lib.id))) }"
              />
              <span>{{ jobsStore.activeScanForLibrary(String(lib.id)) ? 'Scanning…' : 'Scan' }}</span>
            </button>
            <button v-if="canManage" type="button" class="btn btn-sm" @click="emit('edit', lib)">
              <Pencil class="h-3.5 w-3.5" />
              <span>Edit</span>
            </button>
            <button
              v-if="canDelete"
              type="button"
              class="btn btn-sm text-err"
              :aria-label="`Delete library ${lib.name}`"
              title="Delete library"
              @click="emit('delete', lib)"
            >
              <Trash2 class="h-3.5 w-3.5" />
            </button>
          </div>
        </header>

        <div class="p-4 space-y-3">
          <div class="flex flex-wrap gap-1.5 text-[11px] font-mono">
            <span class="px-2 py-0.5 border border-border bg-bg text-fg rounded-chip">
              Profile: {{ profileName(lib.default_quality_profile_id) }}
            </span>
            <span
              v-if="lib.media_type === 'series' && lib.default_daily_quality_profile_id != null"
              class="px-2 py-0.5 border border-border bg-bg text-fg rounded-chip"
            >
              Daily Profile: {{ profileName(lib.default_daily_quality_profile_id) }}
            </span>
            <span class="px-2 py-0.5 border border-border bg-bg text-muted rounded-chip">
              {{ scanProfileLabel(lib) }}
            </span>
            <span class="px-2 py-0.5 border border-border bg-bg text-muted rounded-chip">
              {{ scanLabelModeText(lib) }}
            </span>
            <span class="px-2 py-0.5 border border-border bg-bg text-muted rounded-chip">
              {{ lib.monitor_on_scan ? 'Monitor on scan' : 'Unmonitored on scan' }}
            </span>
            <span v-if="lib.media_type === 'movie'" class="px-2 py-0.5 border border-border bg-bg text-muted rounded-chip">
              Availability: {{ lib.default_minimum_availability.replace('_', ' ') }}
            </span>
            <span v-else class="px-2 py-0.5 border border-border bg-bg text-muted rounded-chip">
              Preset: {{ lib.default_monitor_preset.replace('_', ' ') }}
            </span>
          </div>

          <div class="space-y-1.5">
            <div class="micro-label">ROOT FOLDERS ({{ lib.root_folders.length }})</div>
            <div v-if="lib.root_folders.length === 0" class="text-xs font-mono text-muted">
              No root folders configured. Click <strong>Edit</strong> to add storage folders.
            </div>
            <ul v-else class="divide-y divide-border border border-border rounded-ui bg-bg">
              <li
                v-for="rf in lib.root_folders"
                :key="String(rf.id)"
                class="px-3 py-2 flex items-center justify-between gap-2 text-xs font-mono min-w-0"
              >
                <span class="flex items-center gap-2 min-w-0">
                  <Folder class="h-3.5 w-3.5 text-muted shrink-0" />
                  <span class="text-fg break-all">{{ rf.path }}</span>
                </span>
                <span
                  v-if="rf.is_default"
                  class="px-1.5 py-0.5 text-[10px] uppercase border border-accent/40 bg-card text-accent rounded-chip shrink-0"
                >
                  Default
                </span>
              </li>
            </ul>
          </div>
        </div>
      </article>
    </div>
  </section>
</template>
