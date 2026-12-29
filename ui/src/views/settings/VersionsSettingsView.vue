<script setup lang="ts">
/**
 * Multi-library versions, routing rules, simulator, and reconciliation settings view (`/settings/versions`).
 *
 * Uses `useAuthStore` to coordinate `RoutingRulesTab`, `RoutingSimulatorTab`, and `RoutingReconcileTab`.
 * Route requires `system.settings` or `library.manage`; rule edits require `system.settings` and destructive reconciles require `library.delete`.
 */
import { computed, onMounted, reactive, ref } from 'vue';
import { FolderGit2, Loader2, Plus, Save } from 'lucide-vue-next';
import ConfirmModal from '@/components/common/ConfirmModal.vue';
import PageTabs from '@/components/primitives/PageTabs.vue';
import RoutingRuleFormModal from '@/components/settings/RoutingRuleFormModal.vue';
import RoutingReconcileTab from '@/components/settings/versions/RoutingReconcileTab.vue';
import RoutingRulesTab from '@/components/settings/versions/RoutingRulesTab.vue';
import RoutingSimulatorTab from '@/components/settings/versions/RoutingSimulatorTab.vue';
import { listLibraries, type LibraryResponse } from '@/api/libraries';
import { listGenres, type GenreResponse } from '@/api/media';
import { listQualityProfiles, type QualityProfileResponse } from '@/api/quality';
import {
  deleteRoutingRule,
  getVersionsSettings,
  listRoutingRules,
  reorderRoutingRules,
  updateRoutingRule,
  updateVersionsSettings,
  type RoutingRuleResponse,
  type VersionFolderLayout,
} from '@/api/routing';
import { listTags, type TagResponse } from '@/api/tags';
import { useSettingsTab } from '@/composables/useSettingsTab';
import { ApiClientError } from '@/lib/api';
import { useAuthStore } from '@/stores/auth';

const auth = useAuthStore();

const canEditSettings = computed(() => auth.hasPermission('system.settings'));
const canManage = computed(() => auth.hasPermission('library.manage'));
const canDelete = computed(() => auth.hasPermission('library.delete'));

const VERSION_TAB_IDS = ['rules', 'simulator', 'reconcile'] as const;
const activeTab = useSettingsTab<'rules' | 'simulator' | 'reconcile'>(
  () => VERSION_TAB_IDS,
  'rules',
);
const loading = ref(true);
const error = ref('');
const feedback = ref('');

const libraries = ref<LibraryResponse[]>([]);
const profiles = ref<QualityProfileResponse[]>([]);
const tags = ref<TagResponse[]>([]);
const genres = ref<GenreResponse[]>([]);
const rules = ref<RoutingRuleResponse[]>([]);
const reconcileCount = ref(0);

const settingsForm = reactive<{
  folder_layout: VersionFolderLayout;
  default_label_from_library: boolean;
}>({
  folder_layout: 'shared_folder',
  default_label_from_library: true,
});
const savingSettings = ref(false);

const ruleModalOpen = ref(false);
const editingRule = ref<RoutingRuleResponse | null>(null);
const reordering = ref(false);
const togglingRuleId = ref<string | null>(null);
const ruleToDelete = ref<RoutingRuleResponse | null>(null);
const deletingRule = ref(false);
const deleteRuleError = ref<string | null>(null);

function requestDeleteRule(rule: RoutingRuleResponse): void {
  deleteRuleError.value = null;
  ruleToDelete.value = rule;
}

function closeDeleteRuleModal(): void {
  ruleToDelete.value = null;
  deleteRuleError.value = null;
}

const tabs = computed(() => [
  { id: 'rules', label: 'Routing Rules', count: rules.value.length },
  { id: 'simulator', label: 'Live Simulator' },
  { id: 'reconcile', label: 'Reconcile Preview', count: reconcileCount.value || undefined },
]);

const profileNameMap = computed(() => {
  const m: Record<string, string> = {};
  for (const p of profiles.value) m[String(p.id)] = p.name;
  return m;
});

const tagNameMap = computed(() => {
  const m: Record<string, string> = {};
  for (const t of tags.value) m[String(t.id)] = t.name;
  return m;
});

const genreNameMap = computed(() => {
  const m: Record<string, string> = {};
  for (const g of genres.value) m[String(g.id)] = g.name;
  return m;
});

const folderPreviewLines = computed(() => {
  if (settingsForm.folder_layout === 'separate_folders') {
    return [
      '/mnt/media/movies/Dune (2021) [1080p]/Dune (2021) - 1080p.mkv',
      '/mnt/media/movies/Dune (2021) [4K]/Dune (2021) - 4K.mkv',
    ];
  }
  return [
    '/mnt/media/movies/Dune (2021)/Dune (2021) - 1080p.mkv',
    '/mnt/media/movies/Dune (2021)/Dune (2021) - 4K.mkv',
  ];
});

async function loadAll(): Promise<void> {
  loading.value = true;
  error.value = '';
  try {
    const [settings, rls, libs, profs, tgs, gnrs] = await Promise.all([
      getVersionsSettings(),
      listRoutingRules(),
      listLibraries(),
      listQualityProfiles(),
      listTags(),
      listGenres(),
    ]);
    settingsForm.folder_layout = settings.folder_layout;
    settingsForm.default_label_from_library = settings.default_label_from_library;
    rules.value = rls;
    libraries.value = libs;
    profiles.value = profs;
    tags.value = tgs;
    genres.value = gnrs;
  } catch (err) {
    error.value =
      err instanceof ApiClientError ? err.message : 'Failed to load Versions & Multi-Library settings.';
  } finally {
    loading.value = false;
  }
}

async function saveSettings(): Promise<void> {
  if (!canEditSettings.value) return;
  savingSettings.value = true;
  error.value = '';
  feedback.value = '';
  try {
    const updated = await updateVersionsSettings({
      folder_layout: settingsForm.folder_layout,
      default_label_from_library: settingsForm.default_label_from_library,
    });
    settingsForm.folder_layout = updated.folder_layout;
    settingsForm.default_label_from_library = updated.default_label_from_library;
    feedback.value = 'Saved version storage and label preferences.';
  } catch (err) {
    error.value = err instanceof ApiClientError ? err.message : 'Failed to save settings.';
  } finally {
    savingSettings.value = false;
  }
}

function openCreateRule(): void {
  editingRule.value = null;
  ruleModalOpen.value = true;
}

function openEditRule(rule: RoutingRuleResponse): void {
  editingRule.value = rule;
  ruleModalOpen.value = true;
}

async function handleRuleSaved(): Promise<void> {
  feedback.value = editingRule.value ? 'Updated routing rule.' : 'Created routing rule.';
  rules.value = await listRoutingRules();
}

async function toggleRuleEnabled(rule: RoutingRuleResponse): Promise<void> {
  if (!canEditSettings.value) return;
  togglingRuleId.value = String(rule.id);
  error.value = '';
  try {
    await updateRoutingRule(String(rule.id), { enabled: !rule.enabled });
    rules.value = await listRoutingRules();
  } catch (err) {
    error.value = err instanceof ApiClientError ? err.message : 'Failed to toggle rule.';
  } finally {
    togglingRuleId.value = null;
  }
}

async function moveRule(index: number, delta: -1 | 1): Promise<void> {
  if (!canEditSettings.value || reordering.value) return;
  const targetIdx = index + delta;
  if (targetIdx < 0 || targetIdx >= rules.value.length) return;
  const next = [...rules.value];
  const [moved] = next.splice(index, 1);
  if (!moved) return;
  next.splice(targetIdx, 0, moved);

  reordering.value = true;
  error.value = '';
  try {
    rules.value = await reorderRoutingRules(next.map((r) => String(r.id)));
  } catch (err) {
    error.value = err instanceof ApiClientError ? err.message : 'Failed to reorder rules.';
  } finally {
    reordering.value = false;
  }
}

async function confirmDeleteRule(): Promise<void> {
  if (!ruleToDelete.value) return;
  deletingRule.value = true;
  deleteRuleError.value = null;
  error.value = '';
  try {
    await deleteRoutingRule(String(ruleToDelete.value.id));
    closeDeleteRuleModal();
    rules.value = await listRoutingRules();
    feedback.value = 'Deleted routing rule.';
  } catch (err) {
    deleteRuleError.value = err instanceof ApiClientError ? err.message : 'Failed to delete rule.';
  } finally {
    deletingRule.value = false;
  }
}

onMounted(() => void loadAll());
</script>

<template>
  <div class="space-y-6">
    <header class="flex flex-wrap items-start justify-between gap-3">
      <p class="text-sm text-muted">
        Configure multi-version folder layouts, priority-ordered library routing rules, and batch reconciliation.
      </p>
      <button
        v-if="canEditSettings && activeTab === 'rules'"
        type="button"
        class="btn btn-primary"
        @click="openCreateRule"
      >
        <Plus class="h-4 w-4" />
        <span>Add Routing Rule</span>
      </button>
    </header>

    <div
      v-if="error"
      role="alert"
      class="border border-err/40 bg-err-soft px-4 py-2.5 text-sm text-err rounded-ui"
    >
      {{ error }}
    </div>
    <div
      v-if="feedback"
      role="status"
      class="border border-ok/40 bg-ok-soft px-4 py-2.5 text-sm text-ok rounded-ui"
    >
      {{ feedback }}
    </div>

    <!-- Version Storage & Defaults Card -->
    <section class="border border-border bg-card rounded-ui overflow-hidden">
      <header class="flex items-center justify-between gap-2 border-b border-border bg-obi px-4 py-2.5">
        <div class="flex items-center gap-2">
          <FolderGit2 class="h-4 w-4 text-accent" />
          <span class="micro-label">VERSION STORAGE &amp; DEFAULTS</span>
        </div>
        <button
          v-if="canEditSettings"
          type="button"
          class="btn btn-sm btn-primary"
          :disabled="savingSettings || loading"
          @click="saveSettings"
        >
          <Loader2 v-if="savingSettings" class="h-3.5 w-3.5 animate-spin" />
          <Save v-else class="h-3.5 w-3.5" />
          <span>Save Preferences</span>
        </button>
      </header>

      <div class="p-4 space-y-4">
        <div class="grid grid-cols-1 md:grid-cols-2 gap-3">
          <label
            class="flex items-start gap-3 border rounded-ui p-3 cursor-pointer transition-colors"
            :class="
              settingsForm.folder_layout === 'shared_folder'
                ? 'border-accent bg-accent-soft/40'
                : 'border-border bg-bg hover:border-border-strong'
            "
          >
            <input
              v-model="settingsForm.folder_layout"
              type="radio"
              value="shared_folder"
              :disabled="!canEditSettings"
              class="mt-1 accent-[var(--accent)]"
            />
            <div class="min-w-0">
              <div class="text-sm font-medium text-fg">
                Shared folder per title
                <span class="ml-1.5 px-1.5 py-0.5 text-[10px] font-mono border border-accent/40 text-accent rounded-chip">
                  Default
                </span>
              </div>
              <p class="text-xs text-muted mt-0.5">
                Auto-groups versions in Plex &amp; Jellyfin with disambiguated filenames inside one title folder (TRaSH recommended).
              </p>
            </div>
          </label>

          <label
            class="flex items-start gap-3 border rounded-ui p-3 cursor-pointer transition-colors"
            :class="
              settingsForm.folder_layout === 'separate_folders'
                ? 'border-accent bg-accent-soft/40'
                : 'border-border bg-bg hover:border-border-strong'
            "
          >
            <input
              v-model="settingsForm.folder_layout"
              type="radio"
              value="separate_folders"
              :disabled="!canEditSettings"
              class="mt-1 accent-[var(--accent)]"
            />
            <div class="min-w-0">
              <div class="text-sm font-medium text-fg">Separate folder per version</div>
              <p class="text-xs text-muted mt-0.5">
                Creates an isolated subfolder per version label or edition (ideal for Plex Editions with per-edition extras).
              </p>
            </div>
          </label>
        </div>

        <div class="border border-border bg-bg rounded-ui px-3 py-2 font-mono text-[11px] text-muted space-y-0.5 overflow-x-auto">
          <div class="text-[10px] uppercase tracking-wider text-subtle mb-1">Path Preview</div>
          <div v-for="line in folderPreviewLines" :key="line" class="whitespace-nowrap">
            {{ line }}
          </div>
        </div>

        <label class="flex items-start gap-2.5 text-sm text-fg cursor-pointer">
          <input
            v-model="settingsForm.default_label_from_library"
            type="checkbox"
            :disabled="!canEditSettings"
            class="mt-1 accent-[var(--accent)]"
          />
          <span>
            <span class="font-medium block">Use owning Library name as default version label</span>
            <span class="text-xs text-muted">
              Labels multi-library versions after their library (e.g. "4K Movies", "Kids Movies") instead of "Default" when no custom label is set.
            </span>
          </span>
        </label>
      </div>
    </section>

    <PageTabs v-model="activeTab" :tabs="tabs" />

    <RoutingRulesTab
      v-if="activeTab === 'rules'"
      :loading="loading"
      :rules="rules"
      :profile-name-map="profileNameMap"
      :tag-name-map="tagNameMap"
      :genre-name-map="genreNameMap"
      :can-edit-settings="canEditSettings"
      :reordering="reordering"
      :toggling-rule-id="togglingRuleId"
      @create="openCreateRule"
      @edit="openEditRule"
      @delete="requestDeleteRule"
      @toggle-enabled="toggleRuleEnabled"
      @move="moveRule"
    />

    <RoutingSimulatorTab
      v-else-if="activeTab === 'simulator'"
      :profiles="profiles"
      :tags="tags"
      :genres="genres"
      @error="error = $event"
    />

    <RoutingReconcileTab
      v-else
      :libraries="libraries"
      :can-manage="canManage"
      :can-delete="canDelete"
      @count-change="reconcileCount = $event"
      @feedback="feedback = $event"
      @error="error = $event"
    />

    <RoutingRuleFormModal
      :open="ruleModalOpen"
      :editing="editingRule"
      :libraries="libraries"
      :profiles="profiles"
      :tags="tags"
      :genres="genres"
      @close="ruleModalOpen = false"
      @saved="handleRuleSaved"
    />

    <ConfirmModal
      :open="Boolean(ruleToDelete)"
      title="Delete Routing Rule"
      :message="`Delete routing rule '${ruleToDelete?.name ?? ''}'? Existing targets routed by this rule will stay in their current libraries.`"
      confirm-label="Delete Rule"
      danger
      :busy="deletingRule"
      :error="deleteRuleError"
      @close="closeDeleteRuleModal"
      @confirm="confirmDeleteRule"
    />
  </div>
</template>
