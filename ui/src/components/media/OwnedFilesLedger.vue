<script setup lang="ts">
import { computed, ref } from 'vue';
import { FileVideo, Info, Link2, Trash2 } from 'lucide-vue-next';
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
  }>(),
  {
    canDelete: false,
    canAssign: false,
    readOnlyMode: false,
    recycleBinPath: null,
    heading: 'OWNED FILES',
  },
);

const effectiveCanDelete = computed(() => props.canDelete);

const emit = defineEmits<{
  deleted: [];
  assign: [file: MediaFileResponse];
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

function specChips(file: MediaFileResponse): string[] {
  const chips: string[] = [];
  if (file.resolution) chips.push(file.resolution);
  if (file.quality_source) chips.push(file.quality_source);
  else if (file.quality_tier) chips.push(file.quality_tier);
  if (file.hdr_format) chips.push(file.hdr_format);
  if (file.video_codec) chips.push(file.video_codec);
  if (file.audio_codec || file.audio_channels) {
    chips.push([file.audio_codec, file.audio_channels].filter(Boolean).join(' '));
  }
  if (file.release_group) chips.push(`-${file.release_group}`);
  if (file.edition) chips.push(file.edition);
  if (file.audio_languages) chips.push(`Audio: ${file.audio_languages}`);
  if (file.subtitle_languages) chips.push(`Subs: ${file.subtitle_languages}`);
  return chips;
}

function formatScore(score: number | null | undefined): string | null {
  if (typeof score !== 'number') return null;
  return score > 0 ? `+${score}` : String(score);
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
  <div class="space-y-2">
    <div class="flex items-center justify-between gap-2">
      <span class="micro-label">{{ heading }}</span>
      <span class="font-mono text-[11px] tabular-nums text-muted">
        {{ files.length }} {{ files.length === 1 ? 'file' : 'files' }}
      </span>
    </div>

    <div
      v-if="files.length === 0"
      class="border border-dashed border-border rounded-ui px-3 py-4 text-center text-xs text-muted"
    >
      No media files on disk for this version target.
    </div>

    <div v-else class="divide-y divide-border border border-border rounded-ui bg-card overflow-hidden">
      <div
        v-for="file in files"
        :key="String(file.id)"
        class="p-3 space-y-2 min-w-0"
      >
        <!-- Row 1: Filename + CF Score + Size + Delete -->
        <div class="flex items-start justify-between gap-2.5 min-w-0">
          <div class="flex items-start gap-2 min-w-0 flex-1">
            <FileVideo class="h-4 w-4 shrink-0 text-subtle mt-0.5" aria-hidden="true" />
            <div class="min-w-0 flex-1">
              <div class="font-mono text-xs text-fg break-all leading-snug">
                {{ file.relative_path }}
              </div>
              <div
                v-if="file.original_filename && file.original_filename !== file.relative_path"
                class="font-mono text-[11px] text-subtle break-all mt-0.5"
              >
                Original: {{ file.original_filename }}
              </div>
            </div>
          </div>

          <div class="flex items-center gap-2 shrink-0">
            <span
              v-if="formatScore(file.custom_format_score)"
              class="px-1.5 py-0.5 font-mono text-[10px] font-semibold tabular-nums border border-border bg-obi text-fg rounded-chip"
            >
              CF {{ formatScore(file.custom_format_score) }}
            </span>

            <span class="font-mono text-xs tabular-nums text-muted whitespace-nowrap">
              {{ formatBytes(file.size_bytes) }}
            </span>

            <button
              v-if="file.media_info_json"
              type="button"
              class="flex h-8 w-8 sm:h-7 sm:w-7 items-center justify-center border rounded-ui transition-colors cursor-pointer"
              :class="
                expandedInfoIds[String(file.id)]
                  ? 'border-accent bg-accent-soft text-accent'
                  : 'border-border bg-bg text-muted hover:text-fg hover:bg-chip'
              "
              title="Inspect full MediaInfo tracks"
              aria-label="Inspect full MediaInfo tracks"
              :aria-expanded="Boolean(expandedInfoIds[String(file.id)])"
              @click="toggleMediaInfo(String(file.id))"
            >
              <Info class="h-3.5 w-3.5" />
            </button>

            <button
              v-if="canAssign"
              type="button"
              class="flex h-8 w-8 sm:h-7 sm:w-7 items-center justify-center border border-border bg-bg text-muted hover:text-fg hover:bg-chip rounded-ui transition-colors cursor-pointer"
              title="Assign file to episode"
              aria-label="Assign file to episode"
              @click="emit('assign', file)"
            >
              <Link2 class="h-3.5 w-3.5" />
            </button>

            <button
              v-if="effectiveCanDelete"
              type="button"
              class="flex h-8 w-8 sm:h-7 sm:w-7 items-center justify-center border border-border bg-bg text-muted hover:text-err hover:border-err/40 hover:bg-err-soft rounded-ui transition-colors cursor-pointer disabled:opacity-40 disabled:cursor-not-allowed"
              :disabled="readOnlyMode"
              :title="readOnlyMode ? 'Disabled in Read-Only Safe Mode' : 'Delete file'"
              aria-label="Delete file"
              @click="requestDelete(file)"
            >
              <Trash2 class="h-3.5 w-3.5" />
            </button>
          </div>
        </div>

        <!-- Row 2: Monospace Spec Chip Strip -->
        <div class="flex flex-wrap items-center justify-between gap-2 pl-6">
          <div class="flex flex-wrap items-center gap-1.5 min-w-0">
            <span
              v-for="(chip, idx) in specChips(file)"
              :key="`${chip}-${idx}`"
              class="px-1.5 py-0.5 font-mono text-[10px] border border-border bg-chip text-fg rounded-chip"
            >
              {{ chip }}
            </span>
          </div>
          <span class="font-mono text-[10px] tabular-nums text-subtle shrink-0">
            Added {{ formatDate(file.discovered_at) }}
          </span>
        </div>

        <!-- Expandable MediaInfo Track Inspector -->
        <div
          v-if="file.media_info_json && expandedInfoIds[String(file.id)]"
          class="ml-6 border border-border bg-bg rounded-ui p-2.5 space-y-1"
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
