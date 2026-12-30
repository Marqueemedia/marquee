<script setup lang="ts">
/**
 * Modal for moving a version target to another library or root folder.
 */
import { computed, reactive, ref, watch } from 'vue';
import { AlertTriangle, ArrowRightLeft, Loader2 } from 'lucide-vue-next';
import ConfirmModal from '@/components/common/ConfirmModal.vue';
import ArchitecturalModal from '@/components/primitives/ArchitecturalModal.vue';
import type { LibraryResponse } from '@/api/libraries';
import type { MediaType } from '@/api/media';
import type { RoutingSuggestionResponse } from '@/api/routing';
import {
  moveTarget,
  type MoveCollisionActionBody,
  type RoutingMode,
  type VersionTargetDetailResponse,
} from '@/api/targets';
import { ApiClientError } from '@/lib/api';
import { useJobsStore } from '@/stores/jobs';

const props = withDefaults(
  defineProps<{
    open: boolean;
    mediaTitle: string;
    mediaType: MediaType;
    target: VersionTargetDetailResponse | null;
    allTargets: VersionTargetDetailResponse[];
    libraries: LibraryResponse[];
    canDelete?: boolean;
    readOnlyMode?: boolean;
    initialSuggestion?: RoutingSuggestionResponse | null;
  }>(),
  {
    canDelete: false,
    readOnlyMode: false,
    initialSuggestion: null,
  },
);

const emit = defineEmits<{
  close: [];
  queued: [jobId: string];
}>();

const jobsStore = useJobsStore();
const submitting = ref(false);
const errorMsg = ref('');
const confirmReplaceOpen = ref(false);
const confirmReplaceError = ref<string | null>(null);

const form = reactive({
  dest_library_id: '',
  dest_root_folder_id: '',
  dest_folder_path: '',
  new_label: '',
  new_edition: '',
  move_files: true,
  routing_mode: 'auto' as RoutingMode,
  collision_mode: 'keep_both' as 'keep_both' | 'replace_existing',
  replace_target_id: '',
});

const compatibleLibraries = computed(() =>
  props.libraries.filter((l) => l.media_type === props.mediaType && l.enabled),
);

const selectedLibrary = computed(
  () => compatibleLibraries.value.find((l) => String(l.id) === form.dest_library_id) ?? null,
);

const availableRootFolders = computed(() => selectedLibrary.value?.root_folders ?? []);

const destSiblings = computed(() => {
  if (!props.target || !form.dest_library_id) return [];
  return props.allTargets.filter(
    (t) =>
      String(t.summary.id) !== String(props.target?.summary.id) &&
      String(t.summary.library_id) === form.dest_library_id,
  );
});

const hasSiblingCollision = computed(() => destSiblings.value.length > 0);
const replaceBlockedByReadOnly = computed(
  () =>
    props.readOnlyMode &&
    destSiblings.value.some((s) => s.summary.file_count > 0),
);

const replaceTargetObj = computed(
  () => destSiblings.value.find((s) => String(s.summary.id) === form.replace_target_id) ?? null,
);

function hydrate(): void {
  errorMsg.value = '';
  confirmReplaceOpen.value = false;
  confirmReplaceError.value = null;
  const t = props.target;
  if (!t) return;

  const sug = props.initialSuggestion;
  if (sug) {
    form.dest_library_id = String(sug.dest_library_id);
    form.dest_root_folder_id = String(sug.dest_root_folder_id);
    form.dest_folder_path = sug.suggested_folder_path ?? t.summary.folder_path;
    form.new_label = sug.suggested_label ?? sug.dest_library_name;
    form.routing_mode = 'auto';
  } else {
    const otherLib =
      compatibleLibraries.value.find((l) => String(l.id) !== String(t.summary.library_id)) ??
      compatibleLibraries.value[0] ??
      null;
    const stayingInSameLib = otherLib !== null && String(otherLib.id) === String(t.summary.library_id);
    form.dest_library_id = otherLib ? String(otherLib.id) : String(t.summary.library_id);
    const rf = stayingInSameLib
      ? (otherLib?.root_folders.find((f) => String(f.id) !== String(t.summary.root_folder_id)) ??
          otherLib?.root_folders[0])
      : (otherLib?.root_folders.find((f) => f.is_default) ?? otherLib?.root_folders[0]);
    form.dest_root_folder_id = rf ? String(rf.id) : String(t.summary.root_folder_id);
    form.dest_folder_path = t.summary.folder_path;
    form.new_label = stayingInSameLib ? t.summary.label : otherLib ? otherLib.name : t.summary.label;
    form.routing_mode = 'pinned';
  }

  form.new_edition = t.summary.edition ?? '';
  form.move_files = !props.readOnlyMode;
  form.collision_mode = 'keep_both';
  form.replace_target_id = destSiblings.value[0] ? String(destSiblings.value[0].summary.id) : '';
}

watch(
  () => props.open,
  (isOpen) => {
    if (isOpen) hydrate();
  },
  { immediate: true },
);

watch(
  () => form.dest_library_id,
  () => {
    const lib = selectedLibrary.value;
    if (lib && !lib.root_folders.some((r) => String(r.id) === form.dest_root_folder_id)) {
      const rf = lib.root_folders.find((f) => f.is_default) ?? lib.root_folders[0];
      form.dest_root_folder_id = rf ? String(rf.id) : '';
    }
    if (destSiblings.value.length > 0 && !destSiblings.value.some((s) => String(s.summary.id) === form.replace_target_id)) {
      form.replace_target_id = String(destSiblings.value[0]!.summary.id);
    }
  },
);

async function submit(confirmedReplace = false): Promise<void> {
  if (!props.target) return;
  if (!form.dest_library_id || !form.dest_root_folder_id) {
    errorMsg.value = 'Select a destination library and root folder.';
    return;
  }

  let collision_action: MoveCollisionActionBody = { action: 'fail' };
  if (hasSiblingCollision.value) {
    if (form.collision_mode === 'replace_existing') {
      if (!props.canDelete) {
        errorMsg.value = 'Replacing an existing version requires library.delete permission.';
        return;
      }
      if (replaceBlockedByReadOnly.value) {
        errorMsg.value = 'Replacing an existing version with files on disk is disabled in Read-Only Safe Mode.';
        return;
      }
      if (!form.replace_target_id) {
        errorMsg.value = 'Select the existing version target to replace.';
        return;
      }
      if (!confirmedReplace) {
        confirmReplaceError.value = null;
        confirmReplaceOpen.value = true;
        return;
      }
      collision_action = {
        action: 'replace_existing',
        replace_target_id: form.replace_target_id,
      };
    } else {
      collision_action = { action: 'keep_both' };
    }
  }

  const matchesInitialSuggestion =
    props.initialSuggestion !== null &&
    form.routing_mode === 'auto' &&
    String(props.initialSuggestion.dest_library_id) === form.dest_library_id &&
    String(props.initialSuggestion.dest_root_folder_id) === form.dest_root_folder_id;

  submitting.value = true;
  errorMsg.value = '';
  confirmReplaceError.value = null;
  try {
    const accepted = await moveTarget(String(props.target.summary.id), {
      dest_library_id: form.dest_library_id,
      dest_root_folder_id: form.dest_root_folder_id,
      dest_folder_path: form.dest_folder_path.trim() || null,
      new_label: form.new_label.trim() || null,
      new_edition: form.new_edition.trim() || null,
      move_files: props.readOnlyMode ? false : form.move_files,
      collision_action,
      routing_mode: form.routing_mode,
      routed_by_rule_id: matchesInitialSuggestion
        ? String(props.initialSuggestion!.matched_rule_id)
        : null,
    });
    confirmReplaceOpen.value = false;
    jobsStore.track(String(accepted.job_id), accepted.kind);
    emit('queued', String(accepted.job_id));
    emit('close');
  } catch (err) {
    const msg = err instanceof ApiClientError ? err.message : 'Failed to queue move job.';
    if (confirmReplaceOpen.value) confirmReplaceError.value = msg;
    errorMsg.value = msg;
  } finally {
    submitting.value = false;
  }
}
</script>

<template>
  <ArchitecturalModal
    :open="open"
    title="Move Version to Library"
    :subtitle="mediaTitle"
    size="md"
    :busy="submitting"
    @close="emit('close')"
  >
    <form id="move-target-form" class="space-y-4" @submit.prevent="submit(false)">
      <div
        v-if="errorMsg"
        role="alert"
        class="border border-err/40 bg-err-soft px-3 py-2 text-xs text-err rounded-ui"
      >
        {{ errorMsg }}
      </div>

      <div class="grid grid-cols-1 sm:grid-cols-2 gap-3">
        <label class="block space-y-1">
          <span class="micro-label">Destination Library</span>
          <select v-model="form.dest_library_id" class="field text-base sm:text-sm" required>
            <option v-for="lib in compatibleLibraries" :key="String(lib.id)" :value="String(lib.id)">
              {{ lib.name }}
            </option>
          </select>
        </label>

        <label class="block space-y-1">
          <span class="micro-label">Destination Root Folder</span>
          <select v-model="form.dest_root_folder_id" class="field text-base sm:text-sm" required>
            <option v-for="rf in availableRootFolders" :key="String(rf.id)" :value="String(rf.id)">
              {{ rf.path }}
            </option>
          </select>
        </label>
      </div>

      <!-- Inline Collision Panel -->
      <div
        v-if="hasSiblingCollision"
        class="border border-warn/40 bg-warn-soft rounded-ui p-3 space-y-2.5 text-xs"
      >
        <div class="flex items-start gap-2 text-warn font-medium">
          <AlertTriangle class="h-4 w-4 shrink-0 mt-0.5" />
          <span>
            Destination library already has {{ destSiblings.length }} version target(s) for this title
            ({{ destSiblings.map((s) => s.summary.label).join(', ') }}).
          </span>
        </div>

        <div class="space-y-1.5 text-fg">
          <label class="flex items-start gap-2 cursor-pointer">
            <input
              v-model="form.collision_mode"
              type="radio"
              value="keep_both"
              class="mt-0.5 accent-[var(--accent)]"
            />
            <span>
              <strong class="block">Keep Both (Coexisting Versions)</strong>
              <span class="text-muted">Disambiguate filenames if sharing a folder; customize version label below.</span>
            </span>
          </label>

          <label
            v-if="canDelete"
            class="flex items-start gap-2"
            :class="replaceBlockedByReadOnly ? 'opacity-50 cursor-not-allowed' : 'cursor-pointer'"
          >
            <input
              v-model="form.collision_mode"
              type="radio"
              value="replace_existing"
              :disabled="replaceBlockedByReadOnly"
              class="mt-0.5 accent-[var(--accent)]"
            />
            <span class="flex-1">
              <strong class="block text-err">Replace Existing Version</strong>
              <span class="text-muted block">
                {{
                  replaceBlockedByReadOnly
                    ? 'Disabled in Read-Only Safe Mode while the existing sibling has files on disk.'
                    : "Recycles the replaced sibling's files after this move succeeds."
                }}
              </span>
              <select
                v-if="form.collision_mode === 'replace_existing' && !replaceBlockedByReadOnly && destSiblings.length > 1"
                v-model="form.replace_target_id"
                class="field mt-1.5 text-base sm:text-xs"
              >
                <option v-for="sib in destSiblings" :key="String(sib.summary.id)" :value="String(sib.summary.id)">
                  Replace "{{ sib.summary.label }}" ({{ sib.summary.folder_path }})
                </option>
              </select>
            </span>
          </label>
        </div>
      </div>

      <div class="grid grid-cols-1 sm:grid-cols-2 gap-3">
        <label class="block space-y-1">
          <span class="micro-label">Version Label</span>
          <input v-model="form.new_label" type="text" class="field text-base sm:text-sm" />
        </label>
        <label class="block space-y-1">
          <span class="micro-label">Edition (optional)</span>
          <input v-model="form.new_edition" type="text" class="field text-base sm:text-sm" />
        </label>
      </div>

      <label class="block space-y-1">
        <span class="micro-label">Destination Folder Path</span>
        <input v-model="form.dest_folder_path" type="text" class="field font-mono text-base sm:text-sm" />
      </label>

      <div class="grid grid-cols-1 sm:grid-cols-2 gap-3 pt-1">
        <div class="space-y-1">
          <label
            class="flex items-center gap-2 text-xs text-fg"
            :class="readOnlyMode ? 'opacity-60 cursor-not-allowed' : 'cursor-pointer'"
          >
            <input
              v-model="form.move_files"
              type="checkbox"
              :disabled="readOnlyMode"
              class="accent-[var(--accent)]"
            />
            <span>Move files &amp; sidecars on disk</span>
          </label>
          <p v-if="readOnlyMode" class="text-[11px] text-warn">
            Read-Only Safe Mode: DB-only move (files on disk will not be moved).
          </p>
        </div>

        <label class="block space-y-1">
          <span class="micro-label">Routing Mode After Move</span>
          <select v-model="form.routing_mode" class="field text-base sm:text-xs py-1">
            <option value="auto">Auto (follow routing rules)</option>
            <option value="pinned">Pinned (stay in this library)</option>
          </select>
        </label>
      </div>
    </form>

    <template #footer>
      <div class="flex items-center justify-end gap-2">
        <button type="button" class="btn" :disabled="submitting" @click="emit('close')">
          Cancel
        </button>
        <button
          type="submit"
          form="move-target-form"
          class="btn"
          :class="
            hasSiblingCollision && form.collision_mode === 'replace_existing'
              ? 'border-err/50 bg-err text-white hover:opacity-90'
              : 'btn-primary'
          "
          :disabled="submitting"
        >
          <Loader2 v-if="submitting" class="h-3.5 w-3.5 animate-spin" />
          <ArrowRightLeft v-else class="h-3.5 w-3.5" />
          <span>
            {{
              hasSiblingCollision && form.collision_mode === 'replace_existing'
                ? 'Replace & Queue Move'
                : 'Queue Move'
            }}
          </span>
        </button>
      </div>
    </template>
  </ArchitecturalModal>

  <ConfirmModal
    :open="confirmReplaceOpen"
    title="Replace Existing Version?"
    :message="
      replaceTargetObj
        ? `Replace version '${replaceTargetObj.summary.label}' (${replaceTargetObj.summary.file_count} file(s)) in ${selectedLibrary?.name ?? 'destination library'}? Its tracked version will be removed and its files on disk will be recycled/deleted after the move succeeds.`
        : 'Replace the existing sibling version in the destination library and remove its files after the move succeeds?'
    "
    confirm-label="Replace & Queue Move"
    danger
    :busy="submitting"
    :error="confirmReplaceError"
    @close="confirmReplaceOpen = false; confirmReplaceError = null"
    @confirm="submit(true)"
  />
</template>
