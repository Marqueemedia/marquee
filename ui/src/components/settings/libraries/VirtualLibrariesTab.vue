<script setup lang="ts">
import { useRouter } from 'vue-router';
import { ExternalLink, Pencil, Plus, Power, Trash2 } from 'lucide-vue-next';
import type { LibraryResponse, VirtualLibraryResponse } from '@/api/libraries';
import type { GenreResponse } from '@/api/media';
import type { QualityProfileResponse } from '@/api/quality';
import type { TagResponse } from '@/api/tags';

const props = defineProps<{
  virtualLibraries: VirtualLibraryResponse[];
  libraries: LibraryResponse[];
  profiles: QualityProfileResponse[];
  tags: TagResponse[];
  genres: GenreResponse[];
  togglingVlibId: string | null;
  canManage: boolean;
  canDelete: boolean;
}>();

const emit = defineEmits<{
  create: [];
  edit: [vlib: VirtualLibraryResponse];
  toggle: [vlib: VirtualLibraryResponse];
  delete: [vlib: VirtualLibraryResponse];
}>();

const router = useRouter();

function summarizeVlibRules(v: VirtualLibraryResponse): string[] {
  const out: string[] = [];
  const r = v.rules ?? {};
  if (r.library_ids?.length) {
    const names = r.library_ids
      .map((id) => props.libraries.find((l) => Number(l.id) === Number(id))?.name ?? `#${id}`);
    out.push(`Libraries: ${names.join(', ')}`);
  }
  if (r.resolutions?.length) out.push(`Res: ${r.resolutions.join(', ')}`);
  if (r.hdr_formats?.length) out.push(`HDR: ${r.hdr_formats.join(', ')}`);
  if (r.content_ratings?.length) out.push(`Rated: ${r.content_ratings.join(', ')}`);
  if (r.quality_profile_ids?.length) {
    const names = r.quality_profile_ids
      .map((id) => props.profiles.find((p) => Number(p.id) === Number(id))?.name ?? `#${id}`);
    out.push(`Profile: ${names.join(', ')}`);
  }
  if (r.tag_ids?.length) {
    const names = r.tag_ids
      .map((id) => props.tags.find((t) => Number(t.id) === Number(id))?.name ?? `#${id}`);
    out.push(`Tags: ${names.join(', ')}`);
  }
  if (r.genre_ids?.length) {
    const names = r.genre_ids
      .map((id) => props.genres.find((g) => Number(g.id) === Number(id))?.name ?? `#${id}`);
    out.push(`Genres: ${names.join(', ')}`);
  }
  if (r.status) out.push(`Status: ${r.status}`);
  if (r.monitored === true) out.push('Monitored');
  else if (r.monitored === false) out.push('Unmonitored');
  if (r.has_file === true) out.push('Has File');
  else if (r.has_file === false) out.push('Missing File');
  if (r.cutoff_met === true) out.push('Cutoff Met');
  else if (r.cutoff_met === false) out.push('Below Cutoff');
  if (r.year_min != null || r.year_max != null) {
    out.push(`Year: ${r.year_min ?? '…'}–${r.year_max ?? '…'}`);
  }
  if (r.search) out.push(`"${r.search}"`);
  return out;
}
</script>

<template>
  <section class="space-y-4">
    <div class="flex flex-wrap items-center justify-between gap-2">
      <p class="text-xs text-muted">
        Smart filtered views that appear in your sidebar (e.g. "4K HDR Movies", "Unmet Cutoffs", "Anime 1080p").
      </p>
      <button v-if="canManage" type="button" class="btn btn-primary" @click="emit('create')">
        <Plus class="h-3.5 w-3.5" />
        <span>Add Virtual Library</span>
      </button>
    </div>

    <div
      v-if="virtualLibraries.length === 0"
      class="border border-dashed border-border rounded-ui py-10 text-center text-sm text-muted"
    >
      No virtual libraries defined yet.
    </div>
    <div v-else class="divide-y divide-border border border-border rounded-ui bg-card">
      <div
        v-for="v in virtualLibraries"
        :key="String(v.id)"
        class="p-3.5 flex flex-col sm:flex-row sm:items-center justify-between gap-3"
      >
        <div class="min-w-0 space-y-1.5">
          <div class="flex flex-wrap items-center gap-2">
            <span class="text-sm font-semibold text-fg truncate">{{ v.name }}</span>
            <span class="chip uppercase">{{ v.media_type }}</span>
            <span v-if="!v.enabled" class="chip text-warn">DISABLED</span>
          </div>
          <div class="flex flex-wrap gap-1.5">
            <span v-for="rule in summarizeVlibRules(v)" :key="rule" class="chip text-muted">
              {{ rule }}
            </span>
            <span v-if="summarizeVlibRules(v).length === 0" class="text-xs text-muted">
              All items (no filters)
            </span>
          </div>
        </div>
        <div class="flex flex-wrap items-center gap-1.5 shrink-0">
          <button
            type="button"
            class="btn btn-sm"
            title="Open virtual library"
            @click="router.push(`/virtual-library/${v.id}`)"
          >
            <ExternalLink class="h-3.5 w-3.5" />
            <span>Open</span>
          </button>
          <button
            v-if="canManage"
            type="button"
            class="btn btn-sm"
            :disabled="togglingVlibId === String(v.id)"
            :aria-label="v.enabled ? 'Disable virtual library' : 'Enable virtual library'"
            :title="v.enabled ? 'Disable' : 'Enable'"
            @click="emit('toggle', v)"
          >
            <Power class="h-3.5 w-3.5" :class="v.enabled ? 'text-ok' : 'text-muted'" />
          </button>
          <button v-if="canManage" type="button" class="btn btn-sm" @click="emit('edit', v)">
            <Pencil class="h-3.5 w-3.5" />
            <span>Edit</span>
          </button>
          <button
            v-if="canDelete"
            type="button"
            class="btn btn-sm text-err"
            :aria-label="`Delete virtual library ${v.name}`"
            title="Delete virtual library"
            @click="emit('delete', v)"
          >
            <Trash2 class="h-3.5 w-3.5" />
          </button>
        </div>
      </div>
    </div>
  </section>
</template>
