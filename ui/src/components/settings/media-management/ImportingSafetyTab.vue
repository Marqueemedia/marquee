<script setup lang="ts">
import { ref } from 'vue';
import {
  FolderOpen,
  HardDrive,
  Loader2,
  Save,
  ShieldAlert,
  Trash2,
} from 'lucide-vue-next';
import FolderBrowser from '@/components/common/FolderBrowser.vue';
import type { MediaManagementConfig } from '@/api/mediaManagement';

defineProps<{
  config: MediaManagementConfig;
  extraExtText: string;
  hasAutomationSettings: boolean;
  warnOnCopyFallback: boolean;
  ffprobeAvailable: boolean;
  readOnlyEnvLocked: boolean;
  isReadOnlyEffective: boolean;
  hasRecycleBin: boolean;
  isDirty: boolean;
  saving: boolean;
  cleaningRecycleBin: boolean;
}>();

const emit = defineEmits<{
  'update:extraExtText': [value: string];
  'update:warnOnCopyFallback': [value: boolean];
  save: [];
  requestCleanup: [];
}>();

const showRecycleBrowser = ref(false);
</script>

<template>
  <form
    class="border border-border bg-card rounded-ui overflow-hidden"
    @submit.prevent="emit('save')"
  >
    <header class="flex flex-wrap items-center justify-between gap-2 border-b border-border bg-obi px-4 py-2.5">
      <div class="flex items-center gap-2">
        <HardDrive class="h-3.5 w-3.5 text-muted" />
        <span class="micro-label">FILE HANDLING, HARDLINKS &amp; IMPORT SAFETY</span>
        <span
          v-if="isDirty"
          class="px-2 py-0.5 text-[10px] font-mono border border-warn/40 bg-warn-soft text-warn rounded-chip"
        >
          Unsaved changes
        </span>
      </div>
    </header>

    <div class="p-4 space-y-5">
      <p class="text-xs text-muted">
        Control how completed downloads are hardlinked or moved into your library, sidecar subtitle handling, MediaInfo verification, Unix permissions, and Recycle Bin safety.
      </p>

      <div class="grid grid-cols-1 sm:grid-cols-2 gap-3">
        <label class="flex items-start gap-2.5 border border-border bg-bg rounded-ui p-3.5 cursor-pointer transition-colors hover:border-accent/50">
          <input v-model="config.use_hardlinks" type="checkbox" class="mt-0.5 h-4 w-4 shrink-0 accent-[var(--accent)]" />
          <div class="min-w-0 space-y-0.5">
            <div class="text-xs font-semibold text-fg">Use Hardlinks instead of Copy</div>
            <p class="text-xs text-muted">
              Zero duplicate disk space while seeding torrents on the same filesystem; automatically falls back to atomic copy across mounts.
            </p>
          </div>
        </label>

        <label class="flex items-start gap-2.5 border border-border bg-bg rounded-ui p-3.5 cursor-pointer transition-colors hover:border-accent/50">
          <input v-model="config.use_ffprobe" type="checkbox" class="mt-0.5 h-4 w-4 shrink-0 accent-[var(--accent)]" />
          <div class="min-w-0 space-y-0.5">
            <div class="flex flex-wrap items-center gap-2 text-xs font-semibold text-fg">
              <span>Inspect Files with ffprobe</span>
              <span
                class="px-1.5 py-0.5 font-mono text-[10px] rounded-chip border"
                :class="
                  ffprobeAvailable
                    ? 'border-ok/40 bg-ok-soft text-ok'
                    : 'border-border bg-chip text-muted'
                "
              >
                {{ ffprobeAvailable ? 'Installed' : 'Not Detected' }}
              </span>
            </div>
            <p class="text-xs text-muted">
              Verify actual resolution, HEVC/AV1 codec, Dolby Vision/HDR10, and audio channels from the file itself.
            </p>
          </div>
        </label>

        <label class="flex items-start gap-2.5 border border-border bg-bg rounded-ui p-3.5 cursor-pointer transition-colors hover:border-accent/50">
          <input v-model="config.import_extra_files" type="checkbox" class="mt-0.5 h-4 w-4 shrink-0 accent-[var(--accent)]" />
          <div class="min-w-0 space-y-0.5">
            <div class="text-xs font-semibold text-fg">Import Sidecar / Extra Files</div>
            <p class="text-xs text-muted">
              Automatically import and rename matching subtitles (.srt, .ass) and metadata files alongside the video.
            </p>
          </div>
        </label>

        <label class="flex items-start gap-2.5 border border-border bg-bg rounded-ui p-3.5 cursor-pointer transition-colors hover:border-accent/50">
          <input v-model="config.delete_empty_folders" type="checkbox" class="mt-0.5 h-4 w-4 shrink-0 accent-[var(--accent)]" />
          <div class="min-w-0 space-y-0.5">
            <div class="text-xs font-semibold text-fg">Delete Empty Folders</div>
            <p class="text-xs text-muted">
              Clean up empty old movie/season directories after organizing or deleting files.
            </p>
          </div>
        </label>

        <label class="flex items-start gap-2.5 border border-border bg-bg rounded-ui p-3.5 cursor-pointer transition-colors hover:border-accent/50">
          <input v-model="config.create_empty_folders" type="checkbox" class="mt-0.5 h-4 w-4 shrink-0 accent-[var(--accent)]" />
          <div class="min-w-0 space-y-0.5">
            <div class="text-xs font-semibold text-fg">Create Empty Media Folders</div>
            <p class="text-xs text-muted">
              Pre-create the target movie/series folder on disk when adding a new title to a library.
            </p>
          </div>
        </label>

        <label class="flex items-start gap-2.5 border border-border bg-bg rounded-ui p-3.5 cursor-pointer transition-colors hover:border-accent/50">
          <input v-model="config.unmonitor_deleted_media" type="checkbox" class="mt-0.5 h-4 w-4 shrink-0 accent-[var(--accent)]" />
          <div class="min-w-0 space-y-0.5">
            <div class="text-xs font-semibold text-fg">Unmonitor Deleted Media</div>
            <p class="text-xs text-muted">
              Automatically unmonitor movies or episodes when their files are removed from disk and pruned on scan.
            </p>
          </div>
        </label>

        <label
          v-if="hasAutomationSettings"
          class="flex items-start gap-2.5 border border-border bg-bg rounded-ui p-3.5 sm:col-span-2 cursor-pointer transition-colors hover:border-accent/50"
        >
          <input
            :checked="warnOnCopyFallback"
            type="checkbox"
            class="mt-0.5 h-4 w-4 shrink-0 accent-[var(--accent)]"
            @change="emit('update:warnOnCopyFallback', ($event.target as HTMLInputElement).checked)"
          />
          <div class="min-w-0 space-y-0.5">
            <div class="text-xs font-semibold text-fg">Warn When Hardlink Falls Back to Copy</div>
            <p class="text-xs text-muted">
              Record a warning when a completed download cannot be hardlinked or zero-copy reflinked and must fall back to a full byte-for-byte copy.
            </p>
          </div>
        </label>

        <!-- Read-Only Safe Mode Callout -->
        <label
          class="flex items-start gap-2.5 border rounded-ui p-3.5 sm:col-span-2 transition-colors"
          :class="[
            isReadOnlyEffective
              ? 'border-warn/50 border-l-2 border-l-[var(--warn)] bg-warn-soft'
              : 'border-border bg-bg hover:border-warn/50',
            readOnlyEnvLocked ? 'cursor-not-allowed' : 'cursor-pointer',
          ]"
        >
          <input
            :checked="isReadOnlyEffective"
            type="checkbox"
            :disabled="readOnlyEnvLocked"
            class="mt-0.5 h-4 w-4 shrink-0 accent-[var(--warn)]"
            @change="config.read_only_mode = ($event.target as HTMLInputElement).checked"
          />
          <div class="min-w-0 space-y-0.5">
            <div class="flex flex-wrap items-center gap-2 text-xs font-semibold" :class="isReadOnlyEffective ? 'text-warn' : 'text-fg'">
              <ShieldAlert class="h-4 w-4 shrink-0 text-warn" />
              <span>Read-Only Safe Mode</span>
              <span
                v-if="readOnlyEnvLocked"
                class="px-1.5 py-0.5 font-mono text-[10px] rounded-chip border border-warn/50 bg-warn-soft text-warn"
              >
                Locked via MARQUEE_READ_ONLY
              </span>
            </div>
            <p class="text-xs text-muted">
              Blocks all disk writes, imports, renames, recycle bin purges, and file deletions across Marquee while still allowing read-only library scanning and UI browsing. Ideal when testing against a large library.
            </p>
          </div>
        </label>
      </div>

      <!-- Sidecar Extensions & Minimum Free Space -->
      <div class="grid grid-cols-1 sm:grid-cols-2 gap-4 border-t border-border pt-4">
        <label class="block space-y-1">
          <span class="micro-label">Sidecar Extensions (comma-separated)</span>
          <input
            :value="extraExtText"
            type="text"
            :disabled="!config.import_extra_files"
            placeholder="srt, ass, ssa, sub, idx, vtt, nfo"
            class="field font-mono text-base sm:text-sm disabled:opacity-50"
            @input="emit('update:extraExtText', ($event.target as HTMLInputElement).value)"
          />
        </label>
        <label class="block space-y-1">
          <span class="micro-label">Minimum Free Space (MB)</span>
          <input
            v-model.number="config.minimum_free_space_mb"
            type="number"
            min="0"
            placeholder="100"
            class="field font-mono text-base sm:text-sm"
          />
          <span class="block text-[11px] text-muted">
            Prevent imports when the destination drive has less free space than this threshold (0 disables).
          </span>
        </label>
      </div>

      <!-- Recycle Bin -->
      <div class="space-y-3 border-t border-border pt-4">
        <div class="grid grid-cols-1 sm:grid-cols-2 lg:grid-cols-3 gap-4">
          <div class="space-y-1.5 lg:col-span-2">
            <span class="micro-label">Recycle Bin Path (optional)</span>
            <div class="flex gap-2">
              <input
                v-model="config.recycle_bin_path"
                type="text"
                class="field font-mono text-base sm:text-sm flex-1 min-w-0"
                placeholder="/media/.recycle"
              />
              <button
                type="button"
                class="btn btn-sm shrink-0"
                @click="showRecycleBrowser = !showRecycleBrowser"
              >
                <FolderOpen class="h-3.5 w-3.5" />
                <span>Browse</span>
              </button>
            </div>
            <div
              v-if="!hasRecycleBin"
              role="status"
              class="flex items-start gap-2 border border-warn/40 border-l-2 border-l-[var(--warn)] bg-warn-soft text-warn rounded-ui px-3 py-2 text-xs"
            >
              <ShieldAlert class="h-3.5 w-3.5 shrink-0 mt-0.5" />
              <span>
                <strong class="font-semibold">Recycle Bin is not configured.</strong>
                Quality upgrades and disk deletions will permanently delete files with no recovery. Set a dedicated folder outside your library roots to enable safe recycling.
              </span>
            </div>
          </div>

          <label class="block space-y-1.5">
            <span class="micro-label">Recycle Bin Cleanup (Days)</span>
            <input
              v-model.number="config.recycle_bin_cleanup_days"
              type="number"
              min="0"
              :disabled="!hasRecycleBin"
              placeholder="7"
              class="field font-mono text-base sm:text-sm disabled:opacity-50"
            />
            <span class="block text-[11px] text-muted">
              0 keeps recycled files indefinitely.
            </span>
          </label>
        </div>

        <FolderBrowser
          v-if="showRecycleBrowser"
          :initial-path="config.recycle_bin_path || '/'"
          @select="(p) => { config.recycle_bin_path = p; showRecycleBrowser = false; }"
          @cancel="showRecycleBrowser = false"
        />
      </div>

      <!-- Unix Permissions (chmod) -->
      <div class="space-y-3 border-t border-border pt-4">
        <h3 class="micro-label">UNIX PERMISSIONS (CHMOD)</h3>
        <div class="grid grid-cols-1 sm:grid-cols-2 lg:grid-cols-3 gap-4 items-end">
          <label class="flex min-h-10 sm:min-h-9 items-center gap-2 text-xs font-medium text-fg cursor-pointer">
            <input v-model="config.set_permissions" type="checkbox" class="h-4 w-4 accent-[var(--accent)]" />
            <span>Set Unix Permissions (chmod)</span>
          </label>
          <label class="block space-y-1">
            <span class="micro-label">Folder chmod</span>
            <input
              v-model="config.chmod_folder"
              type="text"
              :disabled="!config.set_permissions"
              placeholder="755"
              class="field font-mono text-base sm:text-sm disabled:opacity-50"
            />
          </label>
          <label class="block space-y-1">
            <span class="micro-label">File chmod</span>
            <input
              v-model="config.chmod_file"
              type="text"
              :disabled="!config.set_permissions"
              placeholder="644"
              class="field font-mono text-base sm:text-sm disabled:opacity-50"
            />
          </label>
        </div>
      </div>
    </div>

    <footer class="border-t border-border bg-obi px-4 py-2.5 flex flex-wrap items-center justify-between gap-2">
      <button
        type="button"
        class="btn btn-sm"
        :disabled="!hasRecycleBin || isReadOnlyEffective || cleaningRecycleBin"
        @click="emit('requestCleanup')"
      >
        <Trash2 class="h-3.5 w-3.5" />
        <span>Run Recycle Bin Cleanup</span>
      </button>
      <button type="submit" class="btn btn-primary" :disabled="saving">
        <Loader2 v-if="saving" class="h-3.5 w-3.5 animate-spin" />
        <Save v-else class="h-3.5 w-3.5" />
        <span>Save Importing Settings</span>
      </button>
    </footer>
  </form>
</template>
