<script setup lang="ts">
/**
 * Updates & Tracked GitHub Branch card with `WhatsNewModal` changelog/preview integration.
 *
 * Rendered inside `SystemSettingsView` Status tab; manages tracked branch persistence,
 * on-demand GitHub update checks, and changelog modal state. Requires `system.settings`.
 */
import { onMounted, ref } from 'vue';
import {
  AlertTriangle,
  Check,
  CheckCircle2,
  ExternalLink,
  GitBranch,
  Loader2,
  RefreshCw,
  Sparkles,
} from 'lucide-vue-next';
import WhatsNewModal from '@/components/common/WhatsNewModal.vue';
import { isSafeHttpUrl } from '@/lib/navigation';
import {
  getChangelog,
  getUpdateCheck,
  saveUpdateBranch,
  type ChangelogEntryDto,
  type UpdateCheckResponse,
} from '@/api/system';
import { ApiClientError } from '@/lib/api';
import { formatRelative } from '@/lib/format';

const updateInfo = ref<UpdateCheckResponse | null>(null);
const updateBranchInput = ref('');
const checkingUpdates = ref(false);
const savingUpdateBranch = ref(false);
const updateError = ref('');

const changelogModalOpen = ref(false);
const changelogModalTitle = ref("What's New");
const changelogModalSubtitle = ref<string | null>(null);
const changelogModalEntries = ref<ChangelogEntryDto[]>([]);
const changelogModalCommitUrl = ref<string | null>(null);
const changelogModalPreview = ref(false);

async function runUpdateCheck(refresh: boolean, branchOverride?: string): Promise<void> {
  checkingUpdates.value = true;
  updateError.value = '';
  try {
    const res = await getUpdateCheck({
      branch: branchOverride,
      refresh: refresh || undefined,
    });
    updateInfo.value = res;
    if (!updateBranchInput.value || !branchOverride) {
      updateBranchInput.value = res.branch;
    }
  } catch (err) {
    updateError.value = err instanceof ApiClientError ? err.message : 'Failed to check for updates';
  } finally {
    checkingUpdates.value = false;
  }
}

async function handleSaveUpdateBranch(branch?: string): Promise<void> {
  const target = (branch ?? updateBranchInput.value).trim();
  if (!target) return;
  savingUpdateBranch.value = true;
  updateError.value = '';
  try {
    const saved = await saveUpdateBranch(target);
    updateBranchInput.value = saved.branch;
    await runUpdateCheck(true, saved.branch);
  } catch (err) {
    updateError.value = err instanceof ApiClientError ? err.message : 'Invalid branch name';
  } finally {
    savingUpdateBranch.value = false;
  }
}

async function openFullChangelog(): Promise<void> {
  try {
    const cl = await getChangelog();
    changelogModalTitle.value = `Marquee Changelog (v${cl.current_version})`;
    changelogModalSubtitle.value = 'Release history — New, Improved, and Fixed';
    changelogModalEntries.value = cl.entries;
    changelogModalCommitUrl.value = null;
    changelogModalPreview.value = false;
    changelogModalOpen.value = true;
  } catch (err) {
    updateError.value = err instanceof ApiClientError ? err.message : 'Failed to load changelog';
  }
}

function openIncomingPreview(): void {
  const info = updateInfo.value;
  if (!info?.latest_changelog) return;
  changelogModalTitle.value = `Incoming Update · v${info.latest_changelog.version}`;
  changelogModalSubtitle.value = info.latest_sha
    ? `Branch ${info.branch} · commit ${info.latest_sha.slice(0, 8)}`
    : `Branch ${info.branch}`;
  changelogModalEntries.value = [info.latest_changelog];
  changelogModalCommitUrl.value = info.commit_url ?? null;
  changelogModalPreview.value = true;
  changelogModalOpen.value = true;
}

onMounted(() => void runUpdateCheck(false));
</script>

<template>
  <div class="border border-border bg-card rounded-ui overflow-hidden">
    <header class="border-b border-border bg-obi px-4 py-2 flex flex-wrap items-center justify-between gap-2">
      <div class="flex items-center gap-2">
        <GitBranch class="h-3.5 w-3.5 text-muted" />
        <span class="micro-label">UPDATES &amp; TRACKED BRANCH</span>
      </div>
      <div class="flex items-center gap-1.5">
        <button
          v-for="preset in ['main', 'develop']"
          :key="preset"
          type="button"
          class="btn btn-sm font-mono"
          :class="updateBranchInput === preset ? 'btn-primary' : ''"
          :disabled="savingUpdateBranch || checkingUpdates"
          @click="handleSaveUpdateBranch(preset)"
        >
          {{ preset }}
        </button>
      </div>
    </header>
    <div class="p-4 space-y-3 text-xs">
      <form class="flex flex-wrap items-center gap-2" @submit.prevent="handleSaveUpdateBranch()">
        <input
          v-model="updateBranchInput"
          type="text"
          class="field font-mono text-base sm:text-sm flex-1 min-w-[180px]"
          placeholder="Branch name (e.g. main, develop)"
          aria-label="Tracked GitHub branch"
          autocomplete="off"
        />
        <button
          type="submit"
          class="btn btn-sm btn-primary shrink-0"
          :disabled="savingUpdateBranch || checkingUpdates || !updateBranchInput.trim()"
        >
          <Loader2 v-if="savingUpdateBranch" class="h-3.5 w-3.5 animate-spin" />
          <Check v-else class="h-3.5 w-3.5" />
          <span>Save Branch</span>
        </button>
        <button
          type="button"
          class="btn btn-sm shrink-0"
          :disabled="checkingUpdates || savingUpdateBranch"
          @click="runUpdateCheck(true)"
        >
          <RefreshCw class="h-3.5 w-3.5" :class="{ 'animate-spin': checkingUpdates }" />
          <span>Check Now</span>
        </button>
        <button type="button" class="btn btn-sm shrink-0" @click="openFullChangelog()">
          <Sparkles class="h-3.5 w-3.5" />
          <span>What's New</span>
        </button>
      </form>

      <p v-if="updateError" class="text-err font-mono">{{ updateError }}</p>
      <div v-else-if="checkingUpdates && !updateInfo" class="text-muted font-mono flex items-center gap-2">
        <Loader2 class="h-3.5 w-3.5 animate-spin" />
        <span>Checking GitHub branch…</span>
      </div>
      <div v-else-if="updateInfo" class="space-y-2">
        <div v-if="updateInfo.error" class="flex items-center gap-2 text-warn font-mono">
          <AlertTriangle class="h-4 w-4 shrink-0" />
          <span>{{ updateInfo.error }}</span>
        </div>
        <div
          v-else-if="updateInfo.update_available"
          class="rounded-ui border border-warn/40 bg-warn/10 p-3 space-y-1.5"
        >
          <div class="flex flex-wrap items-center justify-between gap-2">
            <div class="flex items-center gap-2 font-mono font-semibold text-warn">
              <AlertTriangle class="h-4 w-4 shrink-0" />
              <span>
                Update available on <span class="text-fg">{{ updateInfo.branch }}</span>
                <template v-if="updateInfo.latest_version"> (v{{ updateInfo.latest_version }})</template>
              </span>
            </div>
            <div class="flex items-center gap-2 shrink-0">
              <button
                v-if="updateInfo.latest_changelog"
                type="button"
                class="btn btn-sm btn-primary shrink-0"
                @click="openIncomingPreview()"
              >
                <Sparkles class="h-3.5 w-3.5" />
                <span>Preview Changes</span>
              </button>
              <a
                v-if="isSafeHttpUrl(updateInfo.commit_url)"
                :href="updateInfo.commit_url!"
                target="_blank"
                rel="noopener noreferrer"
                class="btn btn-sm shrink-0"
              >
                <ExternalLink class="h-3.5 w-3.5" />
                <span>View Commit</span>
              </a>
            </div>
          </div>
          <div class="font-mono text-muted flex flex-wrap gap-x-4 gap-y-1">
            <span>
              Running: <strong class="text-fg">{{ updateInfo.current_version }}</strong>
              <template v-if="updateInfo.current_sha"> ({{ updateInfo.current_sha.slice(0, 8) }})</template>
            </span>
            <span v-if="updateInfo.latest_sha">
              Latest: <strong class="text-fg">{{ updateInfo.latest_sha.slice(0, 8) }}</strong>
              <template v-if="updateInfo.latest_commit_date">
                · {{ formatRelative(updateInfo.latest_commit_date) }}
              </template>
            </span>
          </div>
          <div v-if="updateInfo.latest_commit_message" class="text-fg break-words">
            {{ updateInfo.latest_commit_message }}
          </div>
        </div>
        <div v-else class="flex flex-wrap items-center justify-between gap-2 font-mono text-ok">
          <div class="flex items-center gap-2">
            <CheckCircle2 class="h-4 w-4 shrink-0" />
            <span>
              Up to date with <strong class="text-fg">{{ updateInfo.branch }}</strong>
              <template v-if="updateInfo.latest_sha"> ({{ updateInfo.latest_sha.slice(0, 8) }})</template>
            </span>
          </div>
          <span class="text-[11px] text-muted">Checked {{ formatRelative(updateInfo.checked_at) }}</span>
        </div>
      </div>
    </div>

    <WhatsNewModal
      :open="changelogModalOpen"
      :title="changelogModalTitle"
      :subtitle="changelogModalSubtitle"
      :entries="changelogModalEntries"
      :commit-url="changelogModalCommitUrl"
      :is-preview="changelogModalPreview"
      @close="changelogModalOpen = false"
    />
  </div>
</template>
