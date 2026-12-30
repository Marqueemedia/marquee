<script setup lang="ts">
/**
 * Combined Release & Delay Profiles tab for `QualitySettingsView`.
 *
 * Hosts `ReleaseProfilesTab`, `DelayProfilesTab`, `DelayProfileFormModal`, delete confirmation,
 * and the global hybrid protocol preference save (previously tucked inside Indexers settings).
 */
import { computed, ref, watch } from 'vue';
import ConfirmModal from '@/components/common/ConfirmModal.vue';
import DelayProfileFormModal from '@/components/settings/DelayProfileFormModal.vue';
import DelayProfilesTab from '@/components/settings/indexers/DelayProfilesTab.vue';
import ReleaseProfilesTab from '@/components/settings/indexers/ReleaseProfilesTab.vue';
import type { IndexerResponse } from '@/api/acquisition';
import {
  deleteDelayProfile,
  deleteReleaseProfile,
  type DelayProfileResponse,
  type ReleaseProfileResponse,
} from '@/api/quality';
import {
  getAutomationSettings,
  putAutomationSettings,
  type AutomationSettingsDto,
} from '@/api/settings';
import type { TagResponse } from '@/api/tags';
import { ApiClientError } from '@/lib/api';

const props = defineProps<{
  releaseProfiles: ReleaseProfileResponse[];
  delayProfiles: DelayProfileResponse[];
  indexers: IndexerResponse[];
  tags: TagResponse[];
  automation: AutomationSettingsDto | null;
}>();

const emit = defineEmits<{
  reload: [];
  'update:automation': [value: AutomationSettingsDto];
  notify: [message: string];
  error: [message: string];
}>();

const tagNameMap = computed<Record<string, string>>(() => {
  const map: Record<string, string> = {};
  for (const t of props.tags) map[String(t.id)] = t.name;
  return map;
});

const protocolPreference = ref<string>(props.automation?.protocol_preference ?? 'none');
watch(
  () => props.automation?.protocol_preference,
  (next) => {
    if (next) protocolPreference.value = next;
  },
);
const savingProtocolPref = ref(false);
const dpModalOpen = ref(false);
const dpEditing = ref<DelayProfileResponse | null>(null);

const deleteTarget = ref<{ kind: 'rp' | 'dp'; id: string; label: string } | null>(null);
const deleting = ref(false);
const deleteError = ref<string | null>(null);

function requestDelete(target: { kind: 'rp' | 'dp'; id: string; label: string }): void {
  deleteError.value = null;
  deleteTarget.value = target;
}

function closeDeleteModal(): void {
  deleteTarget.value = null;
  deleteError.value = null;
}

async function handleSaveProtocolPreference(): Promise<void> {
  savingProtocolPref.value = true;
  try {
    const current = props.automation ?? (await getAutomationSettings());
    const saved = await putAutomationSettings({
      ...current,
      protocol_preference: protocolPreference.value,
      cross_seed_api_key: null,
    });
    emit('update:automation', saved);
    emit('notify', 'Global protocol preference saved.');
  } catch (err) {
    emit(
      'error',
      err instanceof ApiClientError ? err.message : 'Failed to save protocol preference.',
    );
  } finally {
    savingProtocolPref.value = false;
  }
}

function onSaved(message: string): void {
  emit('notify', message);
  emit('reload');
}

async function confirmDelete(): Promise<void> {
  if (!deleteTarget.value) return;
  deleting.value = true;
  deleteError.value = null;
  try {
    const { kind, id, label } = deleteTarget.value;
    if (kind === 'rp') await deleteReleaseProfile(id);
    else await deleteDelayProfile(id);
    closeDeleteModal();
    emit('notify', `Deleted "${label}".`);
    emit('reload');
  } catch (err) {
    deleteError.value = err instanceof ApiClientError ? err.message : 'Delete failed.';
  } finally {
    deleting.value = false;
  }
}
</script>

<template>
  <div class="space-y-8">
    <section class="space-y-3">
      <div class="space-y-0.5">
        <h3 class="text-sm font-semibold text-fg">Release Profiles</h3>
        <p class="text-xs text-muted">
          Must-contain and must-not-contain term rules scoped by media type, indexer, or tag.
        </p>
      </div>
      <ReleaseProfilesTab
        :release-profiles="releaseProfiles"
        :indexers="indexers"
        :tags="tags"
        :tag-name-map="tagNameMap"
        @delete="requestDelete({ kind: 'rp', id: String($event.id), label: $event.name })"
        @saved="onSaved"
      />
    </section>

    <section class="space-y-3 pt-4 border-t border-border">
      <div class="space-y-0.5">
        <h3 class="text-sm font-semibold text-fg">Delay Profiles &amp; Protocol Preference</h3>
        <p class="text-xs text-muted">
          Wait windows before grabbing releases and hybrid Usenet/Torrent fallback behavior.
        </p>
      </div>
      <DelayProfilesTab
        v-model:protocol-preference="protocolPreference"
        :delay-profiles="delayProfiles"
        :tag-name-map="tagNameMap"
        :saving-protocol-pref="savingProtocolPref"
        @save-protocol-preference="handleSaveProtocolPreference"
        @create="dpEditing = null; dpModalOpen = true"
        @edit="dpEditing = $event; dpModalOpen = true"
        @delete="requestDelete({ kind: 'dp', id: String($event.id), label: $event.name })"
      />
    </section>

    <DelayProfileFormModal
      :open="dpModalOpen"
      :editing="dpEditing"
      :tags="tags"
      @close="dpModalOpen = false"
      @saved="onSaved"
    />

    <ConfirmModal
      :open="Boolean(deleteTarget)"
      title="Confirm Deletion"
      :message="deleteTarget ? `Delete '${deleteTarget.label}'?` : null"
      confirm-label="Delete"
      danger
      :busy="deleting"
      :error="deleteError"
      @close="closeDeleteModal"
      @confirm="confirmDelete"
    />
  </div>
</template>
