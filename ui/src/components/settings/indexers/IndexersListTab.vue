<script setup lang="ts">
import { computed, ref } from 'vue';
import {
  FlaskConical,
  Loader2,
  Pencil,
  Play,
  Plus,
  Power,
  RefreshCw,
  RotateCcw,
  Trash2,
} from 'lucide-vue-next';
import {
  resetIndexerHealth,
  runRssSync,
  runSearchSweep,
  testIndexer,
  updateIndexer,
  type DownloadClientResponse,
  type IndexerResponse,
} from '@/api/acquisition';
import { ApiClientError } from '@/lib/api';
import { useAuthStore } from '@/stores/auth';

const props = defineProps<{
  indexers: IndexerResponse[];
  downloadClients?: DownloadClientResponse[];
  tagNameMap: Record<string, string>;
}>();

const emit = defineEmits<{
  add: [];
  edit: [indexer: IndexerResponse];
  delete: [indexer: IndexerResponse];
  reload: [];
  feedback: [message: string];
  error: [message: string];
}>();

const auth = useAuthStore();
const canQueueOps = computed(() => auth.hasPermission('queue.manage'));
const canTriggerOps = computed(() => canQueueOps.value && auth.canWrite);

const testingIds = ref<Set<string>>(new Set());
const togglingIds = ref<Set<string>>(new Set());
const runningRss = ref(false);
const runningSweep = ref(false);

function setBusy(bucket: typeof testingIds, id: string, busy: boolean): void {
  const next = new Set(bucket.value);
  if (busy) next.add(id);
  else next.delete(id);
  bucket.value = next;
}

const enabledClientIds = computed(
  () => new Set((props.downloadClients ?? []).filter((c) => c.enabled).map((c) => String(c.id))),
);
const enabledClientProtocols = computed(
  () => new Set((props.downloadClients ?? []).filter((c) => c.enabled).map((c) => c.protocol.toLowerCase())),
);

function missingClientReason(idx: IndexerResponse): string | null {
  if (!idx.enabled || !props.downloadClients) return null;
  if (idx.download_client_id != null) {
    return enabledClientIds.value.has(String(idx.download_client_id))
      ? null
      : 'Pinned download client disabled';
  }
  const requiredProto = idx.protocol.toLowerCase() === 'newznab' ? 'usenet' : 'torrent';
  return enabledClientProtocols.value.has(requiredProto)
    ? null
    : `No enabled ${requiredProto} client`;
}

function capabilitySummary(idx: IndexerResponse): string {
  const modes: string[] = [];
  if (idx.enable_rss) modes.push('RSS');
  if (idx.enable_automatic_search) modes.push('Auto');
  if (idx.enable_interactive_search) modes.push('Interactive');
  return modes.length > 0 ? modes.join(' · ') : 'No search modes active';
}

async function handleToggleIndexerEnabled(idx: IndexerResponse): Promise<void> {
  const idStr = String(idx.id);
  if (togglingIds.value.has(idStr)) return;
  setBusy(togglingIds, idStr, true);
  emit('error', '');
  emit('feedback', '');
  const nextEnabled = !idx.enabled;
  try {
    await updateIndexer(idStr, {
      name: idx.name,
      protocol: idx.protocol,
      base_url: idx.base_url,
      api_path: idx.api_path,
      api_key: null,
      categories: idx.categories ?? [],
      enabled: nextEnabled,
      enable_rss: idx.enable_rss,
      enable_automatic_search: idx.enable_automatic_search,
      enable_interactive_search: idx.enable_interactive_search,
      priority: idx.priority,
      rate_limit_per_min: idx.rate_limit_per_min,
      minimum_seeders: idx.minimum_seeders,
      download_client_id: idx.download_client_id ?? null,
      additional_params: idx.additional_params ?? null,
      retention_days: idx.retention_days ?? null,
      seed_ratio_limit: idx.seed_ratio_limit ?? null,
      seed_time_limit_mins: idx.seed_time_limit_mins ?? null,
      season_pack_seed_time_mins: idx.season_pack_seed_time_mins ?? null,
      freeleech_mode: idx.freeleech_mode,
      skip_stalled_strikes: idx.skip_stalled_strikes,
      allow_insecure_tls: idx.allow_insecure_tls,
      use_proxy: idx.use_proxy,
      tag_ids: (idx.tag_ids ?? []).map((id) => String(id)),
    });
    emit('feedback', `${nextEnabled ? 'Enabled' : 'Disabled'} indexer "${idx.name}".`);
    emit('reload');
  } catch (err) {
    emit(
      'error',
      err instanceof ApiClientError
        ? err.message
        : `Failed to ${nextEnabled ? 'enable' : 'disable'} "${idx.name}".`,
    );
  } finally {
    setBusy(togglingIds, idStr, false);
  }
}

function indexerProtocolBadgeClass(protocol: string): string {
  const p = protocol.toLowerCase();
  if (p === 'torznab') return 'border-info/40 bg-info-soft text-info';
  if (p === 'newznab') return 'border-warn/40 bg-warn-soft text-warn';
  return 'border-ok/40 bg-ok-soft text-ok';
}

function indexerRowToneClass(idx: IndexerResponse): string {
  if (!idx.enabled) return 'border-l-2 border-l-muted/50 bg-bg/40 opacity-75';
  if (idx.consecutive_failures > 0 || idx.last_error) return 'border-l-2 border-l-[var(--err)]';
  return 'border-l-2 border-l-[var(--ok)]';
}

async function handleResetHealth(i: IndexerResponse): Promise<void> {
  const idStr = String(i.id);
  if (testingIds.value.has(idStr)) return;
  setBusy(testingIds, idStr, true);
  emit('error', '');
  emit('feedback', '');
  try {
    await resetIndexerHealth(idStr);
    emit('feedback', `Reset health counters for "${i.name}".`);
    emit('reload');
  } catch (err) {
    emit('error', err instanceof ApiClientError ? err.message : `Failed to reset health for "${i.name}".`);
  } finally {
    setBusy(testingIds, idStr, false);
  }
}

async function handleTestIndexer(i: IndexerResponse): Promise<void> {
  const idStr = String(i.id);
  if (testingIds.value.has(idStr)) return;
  setBusy(testingIds, idStr, true);
  emit('error', '');
  emit('feedback', '');
  try {
    const caps = await testIndexer(idStr);
    emit('feedback', `Indexer "${i.name}" OK (${caps.categories.length} categories).`);
  } catch (err) {
    emit('error', err instanceof ApiClientError ? err.message : `Test failed for "${i.name}".`);
  } finally {
    setBusy(testingIds, idStr, false);
  }
}

async function triggerRss(): Promise<void> {
  if (runningRss.value || !canTriggerOps.value) return;
  runningRss.value = true;
  emit('error', '');
  emit('feedback', '');
  try {
    const res = await runRssSync();
    emit('feedback', `RSS Sync queued (job #${res.job_id}).`);
  } catch (err) {
    emit('error', err instanceof ApiClientError ? err.message : 'Failed to queue RSS sync.');
  } finally {
    runningRss.value = false;
  }
}

async function triggerSweep(): Promise<void> {
  if (runningSweep.value || !canTriggerOps.value) return;
  runningSweep.value = true;
  emit('error', '');
  emit('feedback', '');
  try {
    const res = await runSearchSweep();
    emit('feedback', `Wanted search sweep queued (job #${res.job_id}).`);
  } catch (err) {
    emit('error', err instanceof ApiClientError ? err.message : 'Failed to queue sweep.');
  } finally {
    runningSweep.value = false;
  }
}
</script>

<template>
  <section class="space-y-3">
    <div class="flex flex-wrap items-center justify-between gap-2">
      <div class="flex items-center gap-2">
        <template v-if="canQueueOps">
          <button
            type="button"
            class="btn btn-sm"
            :disabled="runningRss || !canTriggerOps"
            :title="!auth.canWrite ? 'Disabled in Read-Only Safe Mode' : undefined"
            @click="triggerRss"
          >
            <Loader2 v-if="runningRss" class="h-3.5 w-3.5 animate-spin" />
            <Play v-else class="h-3.5 w-3.5" />
            <span>Run RSS Sync</span>
          </button>
          <button
            type="button"
            class="btn btn-sm"
            :disabled="runningSweep || !canTriggerOps"
            :title="!auth.canWrite ? 'Disabled in Read-Only Safe Mode' : undefined"
            @click="triggerSweep"
          >
            <Loader2 v-if="runningSweep" class="h-3.5 w-3.5 animate-spin" />
            <Play v-else class="h-3.5 w-3.5" />
            <span>Run Wanted Sweep</span>
          </button>
        </template>
      </div>
      <button type="button" class="btn btn-primary" @click="emit('add')">
        <Plus class="h-3.5 w-3.5" />
        <span>Add Indexer</span>
      </button>
    </div>

    <div
      v-if="indexers.length === 0"
      class="border border-dashed border-border rounded-ui py-10 text-center text-sm text-muted"
    >
      No indexers configured yet.
    </div>
    <div v-else class="divide-y divide-border border border-border rounded-ui bg-card overflow-hidden">
      <div
        v-for="idx in indexers"
        :key="String(idx.id)"
        class="p-3.5 flex flex-col sm:flex-row sm:items-center justify-between gap-2 min-w-0 transition-colors"
        :class="indexerRowToneClass(idx)"
      >
        <div class="min-w-0 space-y-1">
          <div class="flex flex-wrap items-center gap-1.5">
            <span class="text-sm font-semibold text-fg">{{ idx.name }}</span>
            <span
              class="inline-flex items-center gap-1 px-1.5 py-0.5 font-mono text-[10px] font-semibold uppercase border rounded-chip"
              :class="idx.enabled ? 'border-ok/40 bg-ok-soft text-ok' : 'border-warn/40 bg-warn-soft text-warn'"
            >
              <span
                class="h-1.5 w-1.5 rounded-full"
                :class="idx.enabled ? 'bg-[var(--ok)]' : 'bg-[var(--warn)]'"
              />
              <span>{{ idx.enabled ? 'Enabled' : 'Disabled' }}</span>
            </span>
            <span
              class="px-1.5 py-0.5 font-mono text-[10px] font-semibold uppercase border rounded-chip"
              :class="indexerProtocolBadgeClass(idx.protocol)"
            >
              {{ idx.protocol }}
            </span>
            <span
              v-if="idx.source === 'prowlarr'"
              class="inline-flex items-center gap-1 px-1.5 py-0.5 font-mono text-[10px] font-semibold uppercase border border-accent/40 bg-accent-soft text-accent rounded-chip"
              title="Synced automatically from Prowlarr"
            >
              <RefreshCw class="h-2.5 w-2.5" />
              <span>Prowlarr Sync</span>
            </span>
            <span
              v-else
              class="px-1.5 py-0.5 font-mono text-[10px] uppercase border border-border bg-chip text-muted rounded-chip"
              title="Added manually in Marquee"
            >
              Manual
            </span>
            <span
              v-if="missingClientReason(idx)"
              class="px-1.5 py-0.5 font-mono text-[10px] border border-warn/40 bg-warn-soft text-warn rounded-chip"
              title="Marquee skips querying this indexer until a matching download client is enabled"
            >
              {{ missingClientReason(idx) }}
            </span>
          </div>
          <div class="font-mono text-xs text-muted break-all">{{ idx.base_url }}</div>
          <div class="flex flex-wrap items-center gap-2 font-mono text-[11px] text-muted">
            <span>Priority {{ idx.priority }}</span>
            <span>· {{ capabilitySummary(idx) }}</span>
            <span v-if="idx.avg_response_ms">· {{ idx.avg_response_ms }}ms avg</span>
            <span v-if="idx.consecutive_failures > 0" class="text-warn">
              · {{ idx.consecutive_failures }} consecutive failure(s)
            </span>
          </div>
          <div v-if="idx.tag_ids?.length > 0" class="flex flex-wrap gap-1 pt-0.5">
            <span
              v-for="tid in idx.tag_ids"
              :key="String(tid)"
              class="px-1.5 py-0.5 font-mono text-[10px] border border-border bg-bg text-muted rounded-chip"
            >
              #{{ tagNameMap[String(tid)] ?? tid }}
            </span>
          </div>
          <div v-if="idx.last_error" class="font-mono text-[11px] text-err break-words">{{ idx.last_error }}</div>
        </div>

        <div class="flex flex-wrap items-center gap-1.5 shrink-0">
          <button
            type="button"
            class="btn btn-sm"
            :class="idx.enabled ? 'text-muted hover:text-warn' : 'border-ok/40 text-ok'"
            :disabled="togglingIds.has(String(idx.id))"
            :aria-pressed="idx.enabled"
            :aria-label="`${idx.enabled ? 'Disable' : 'Enable'} indexer ${idx.name}`"
            :title="idx.enabled ? 'Disable indexer' : 'Enable indexer'"
            @click="handleToggleIndexerEnabled(idx)"
          >
            <Loader2 v-if="togglingIds.has(String(idx.id))" class="h-3.5 w-3.5 animate-spin" />
            <Power v-else class="h-3.5 w-3.5" />
            <span>{{ idx.enabled ? 'Disable' : 'Enable' }}</span>
          </button>
          <button
            v-if="idx.consecutive_failures > 0 || idx.last_error || idx.backoff_until"
            type="button"
            class="btn btn-sm"
            title="Reset health & backoff"
            :disabled="testingIds.has(String(idx.id))"
            @click="handleResetHealth(idx)"
          >
            <RotateCcw class="h-3.5 w-3.5" />
            <span>Reset</span>
          </button>
          <button
            type="button"
            class="btn btn-sm"
            :disabled="testingIds.has(String(idx.id))"
            @click="handleTestIndexer(idx)"
          >
            <Loader2 v-if="testingIds.has(String(idx.id))" class="h-3.5 w-3.5 animate-spin" />
            <FlaskConical v-else class="h-3.5 w-3.5" />
            <span>Test</span>
          </button>
          <button type="button" class="btn btn-sm" aria-label="Edit indexer" @click="emit('edit', idx)">
            <Pencil class="h-3.5 w-3.5" />
          </button>
          <button
            type="button"
            class="btn btn-sm text-err"
            aria-label="Delete indexer"
            @click="emit('delete', idx)"
          >
            <Trash2 class="h-3.5 w-3.5" />
          </button>
        </div>
      </div>
    </div>
  </section>
</template>
