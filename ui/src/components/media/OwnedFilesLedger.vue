<script setup lang="ts">
/**
 * Technical ledger of on-disk `MediaFileResponse` records for a movie or episode.
 *
 * Displays codec/resolution/HDR/audio specs, hardlink counts, and permission-gated file deletion
 * with `ConfirmModal` confirmation.
 */
import { computed, ref } from 'vue';
import { Captions, FileVideo, Info, Link2, Trash2 } from 'lucide-vue-next';
import ConfirmModal from '@/components/common/ConfirmModal.vue';
import { deleteMediaFile, type MediaFileResponse } from '@/api/media';
import { ApiClientError } from '@/lib/api';
import { formatBytes, formatDate } from '@/lib/format';

const props = withDefaults(
  defineProps<{
    files: MediaFileResponse[];
    canManage: boolean;
    canDelete?: boolean;
    canAssign?: boolean;
    readOnlyMode?: boolean;
    recycleBinPath?: string | null;
    heading?: string;
    cfCutoff?: number | null;
  }>(),
  {
    canDelete: false,
    canAssign: false,
    readOnlyMode: false,
    recycleBinPath: null,
    heading: 'OWNED FILES',
    cfCutoff: null,
  },
);

const effectiveCanDelete = computed(() => props.canDelete);

const emit = defineEmits<{
  deleted: [];
  assign: [file: MediaFileResponse];
  subtitles: [file: MediaFileResponse];
}>();

const fileToDelete = ref<MediaFileResponse | null>(null);
const deleting = ref(false);
const deleteError = ref<string | null>(null);
const expandedInfoIds = ref<Record<string, boolean>>({});

function toggleMediaInfo(fileId: string): void {
  expandedInfoIds.value = {
    ...expandedInfoIds.value,
    [fileId]: !expandedInfoIds.value[fileId],
  };
}

function formattedMediaInfo(raw: string | null | undefined): string {
  if (!raw) return '';
  try {
    return JSON.stringify(JSON.parse(raw), null, 2);
  } catch {
    return raw;
  }
}

function qualityLabel(file: MediaFileResponse): string | null {
  if (file.quality_tier) return file.quality_tier;
  const parts = [file.quality_source, file.resolution].filter(Boolean);
  return parts.length ? parts.join('-') : null;
}

function formatScore(score: number | null | undefined): string | null {
  if (typeof score !== 'number') return null;
  const base = score > 0 ? `+${score}` : String(score);
  if (props.cfCutoff && props.cfCutoff > 0) {
    return `${base} / ${props.cfCutoff}`;
  }
  return base;
}

function extraDetails(file: MediaFileResponse): string[] {
  const parts: string[] = [];
  if (file.edition) parts.push(file.edition);
  if (file.audio_languages) parts.push(`Audio: ${file.audio_languages}`);
  if (file.subtitle_languages) parts.push(`Subs: ${file.subtitle_languages}`);
  return parts;
}

function requestDelete(file: MediaFileResponse): void {
  if (!effectiveCanDelete.value || props.readOnlyMode) return;
  deleteError.value = null;
  fileToDelete.value = file;
}

async function confirmDelete(): Promise<void> {
  if (!fileToDelete.value || !effectiveCanDelete.value || props.readOnlyMode) return;
  deleting.value = true;
  deleteError.value = null;
  try {
    await deleteMediaFile(String(fileToDelete.value.id));
    fileToDelete.value = null;
    emit('deleted');
  } catch (err) {
    deleteError.value = err instanceof ApiClientError ? err.message : 'Failed to delete file.';
  } finally {
    deleting.value = false;
  }
}
</script>

<template>
  <div class="border-t border-border bg-bg/40 min-w-0">
    <div class="px-3.5 sm:px-4 pl-4 sm:pl-5 py-2 border-b border-border/70 bg-obi/40 flex items-center justify-between gap-2">
      <span class="micro-label">{{ heading }}</span>
      <span class="font-mono text-[11px] tabular-nums text-muted">
        {{ files.length }} {{ files.length === 1 ? 'file' : 'files' }}
      </span>
    </div>

    <div
      v-if="files.length === 0"
      class="px-3.5 sm:px-4 pl-4 sm:pl-5 py-3.5 text-xs font-mono text-muted"
    >
      No media files on disk for this version yet.
    </div>

    <div v-else class="divide-y divide-border">
      <div
        v-for="file in files"
        :key="String(file.id)"
        class="px-3.5 sm:px-4 pl-4 sm:pl-5 py-3 space-y-2 min-w-0"
      >
        <!-- Row 1: Full-width filename on mobile, inline with badges/actions on sm+ -->
        <div class="flex flex-col sm:flex-row sm:items-start justify-between gap-2 min-w-0">
          <div class="flex items-start gap-2 min-w-0 flex-1">
            <FileVideo class="h-4 w-4 shrink-0 text-subtle mt-0.5" aria-hidden="true" />
            <div class="min-w-0 flex-1 space-y-1">
              <div class="font-mono text-xs font-medium text-fg break-all leading-snug">
                {{ file.relative_path }}
              </div>

              <div class="font-mono text-[11px] text-muted flex flex-wrap items-center gap-x-2 gap-y-0.5">
                <span v-if="file.release_group">
                  Group: <strong class="font-medium text-fg">{{ file.release_group }}</strong>
                </span>
                <span
                  v-if="file.release_group && formatScore(file.custom_format_score)"
                  class="text-subtle"
                  aria-hidden="true"
                >·</span>
                <span v-if="formatScore(file.custom_format_score)" class="tabular-nums">
                  CF <strong class="font-medium text-fg">{{ formatScore(file.custom_format_score) }}</strong>
                </span>
                <template v-for="(extra, idx) in extraDetails(file)" :key="`${extra}-${idx}`">
                  <span
                    v-if="file.release_group || formatScore(file.custom_format_score) || idx > 0"
                    class="text-subtle"
                    aria-hidden="true"
                  >·</span>
                  <span>{{ extra }}</span>
                </template>
                <template v-if="file.discovered_at">
                  <span
                    v-if="file.release_group || formatScore(file.custom_format_score) || extraDetails(file).length > 0"
                    class="text-subtle"
                    aria-hidden="true"
                  >·</span>
                  <span class="text-subtle tabular-nums">Added {{ formatDate(file.discovered_at) }}</span>
                </template>
              </div>

              <div
                v-if="file.original_filename && file.original_filename !== file.relative_path"
                class="font-mono text-[11px] text-subtle break-all"
              >
                Original: {{ file.original_filename }}
              </div>
            </div>
          </div>

          <!-- Row 2 on mobile / Right column on sm+: Quality tier + Size + Action icons -->
          <div class="flex items-center justify-between sm:justify-end gap-2 pl-6 sm:pl-0 shrink-0">
            <div class="flex items-center gap-2">
              <span
                v-if="qualityLabel(file)"
                class="px-1.5 py-0.5 font-mono text-[10px] border border-border bg-card text-fg rounded-chip"
              >
                {{ qualityLabel(file) }}
              </span>

              <span class="font-mono text-xs font-medium tabular-nums text-fg whitespace-nowrap">
                {{ formatBytes(file.size_bytes) }}
              </span>
            </div>

            <div class="flex items-center gap-1.5">
              <button
                v-if="file.media_info_json"
                type="button"
                class="flex h-8 w-8 sm:h-7 sm:w-7 items-center justify-center border rounded-ui transition-colors cursor-pointer"
                :class="
                  expandedInfoIds[String(file.id)]
                    ? 'border-accent bg-accent-soft text-accent'
                    : 'border-border bg-card text-muted hover:text-fg hover:bg-chip'
                "
                title="Inspect full MediaInfo tracks"
                aria-label="Inspect full MediaInfo tracks"
                :aria-expanded="Boolean(expandedInfoIds[String(file.id)])"
                @click="toggleMediaInfo(String(file.id))"
              >
                <Info class="h-3.5 w-3.5" />
              </button>

              <button
                v-if="canManage"
                type="button"
                data-file-subtitles-btn
                class="flex h-8 w-8 sm:h-7 sm:w-7 items-center justify-center border border-border bg-card text-muted hover:text-fg hover:bg-chip rounded-ui transition-colors cursor-pointer"
                title="Manage subtitles"
                aria-label="Manage subtitles"
                @click="emit('subtitles', file)"
              >
                <Captions class="h-3.5 w-3.5" />
              </button>

              <button
                v-if="canAssign"
                type="button"
                class="flex h-8 w-8 sm:h-7 sm:w-7 items-center justify-center border border-border bg-card text-muted hover:text-fg hover:bg-chip rounded-ui transition-colors cursor-pointer"
                title="Assign file to episode"
                aria-label="Assign file to episode"
                @click="emit('assign', file)"
              >
                <Link2 class="h-3.5 w-3.5" />
              </button>

              <button
                v-if="effectiveCanDelete"
                type="button"
                class="flex h-8 w-8 sm:h-7 sm:w-7 items-center justify-center border border-border bg-card text-muted hover:text-err hover:border-err/40 hover:bg-err-soft rounded-ui transition-colors cursor-pointer disabled:opacity-40 disabled:cursor-not-allowed"
                :disabled="readOnlyMode"
                :title="readOnlyMode ? 'Disabled in Read-Only Safe Mode' : 'Delete file'"
                aria-label="Delete file"
                @click="requestDelete(file)"
              >
                <Trash2 class="h-3.5 w-3.5" />
              </button>
            </div>
          </div>
        </div>

        <!-- Expandable MediaInfo Track Inspector -->
        <div
          v-if="file.media_info_json && expandedInfoIds[String(file.id)]"
          class="ml-6 border border-border bg-card rounded-ui p-2.5 space-y-1"
        >
          <div class="micro-label text-[10px]">MEDIAINFO INSPECTION</div>
          <pre class="font-mono text-[11px] text-muted overflow-x-auto max-h-60 whitespace-pre-wrap break-all">{{ formattedMediaInfo(file.media_info_json) }}</pre>
        </div>
      </div>
    </div>

    <ConfirmModal
      :open="Boolean(fileToDelete)"
      title="Delete Media File"
      :message="
        fileToDelete
          ? recycleBinPath
            ? `Move '${fileToDelete.relative_path}' to the recycle bin (${recycleBinPath})?`
            : `Permanently delete '${fileToDelete.relative_path}' from disk? This cannot be undone.`
          : null
      "
      confirm-label="Delete File"
      danger
      :busy="deleting"
      :error="deleteError"
      @close="fileToDelete = null"
      @confirm="confirmDelete"
    />
  </div>
</template>
