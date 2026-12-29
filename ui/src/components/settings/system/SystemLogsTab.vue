<script setup lang="ts">
/**
 * Live Log Viewer tab for `SystemSettingsView`.
 *
 * Manages log file selection, tail filtering, live log-level updates, copy-to-clipboard,
 * plain-text download, and optional 5-second auto-refresh (cleaned up in `onUnmounted`).
 */
import { computed, onMounted, onUnmounted, ref, watch } from 'vue';
import { Check, Copy, Download, RefreshCw, Search } from 'lucide-vue-next';
import { getGeneralSettings, putGeneralSettings } from '@/api/settings';
import { logFileDownloadUrl, tailLogs, type LogFileResponse } from '@/api/system';
import { ApiClientError } from '@/lib/api';
import { copyToClipboard } from '@/lib/clipboard';
import { formatBytes } from '@/lib/format';

const props = defineProps<{
  logFiles: LogFileResponse[];
  initialLiveLogLevel: string;
}>();

const emit = defineEmits<{
  feedback: [message: string];
  error: [message: string];
}>();

const selectedLogFile = ref(props.logFiles[0]?.filename ?? '');
const logLines = ref<string[]>([]);
const logTotalMatched = ref(0);
const logLineCount = ref(200);
const logLevelFilter = ref('');
const logSearch = ref('');
const liveLogLevel = ref(props.initialLiveLogLevel || 'info');
const savedLogLevel = ref(props.initialLiveLogLevel || 'info');
const savingLogLevel = ref(false);
const autoRefreshLogs = ref(false);
const copiedLogs = ref(false);

let logRefreshTimer: ReturnType<typeof setInterval> | null = null;
let copiedLogsTimer: ReturnType<typeof setTimeout> | null = null;
let logLoadSeq = 0;

const filteredLogLines = computed(() => {
  const q = logSearch.value.trim().toLowerCase();
  if (!q) return logLines.value;
  return logLines.value.filter((line) => line.toLowerCase().includes(q));
});

const logDownloadFilename = computed(() => {
  const f = selectedLogFile.value;
  if (!f) return 'marquee.txt';
  if (f.endsWith('.log') || f.endsWith('.json')) {
    return `${f.replace(/\.(log|json)$/i, '')}.txt`;
  }
  return f.endsWith('.txt') ? f : `${f}.txt`;
});

async function loadLogTail(silent = false): Promise<void> {
  const seq = ++logLoadSeq;
  if (!silent) emit('error', '');
  try {
    const res = await tailLogs({
      filename: selectedLogFile.value || undefined,
      lines: logLineCount.value,
      level: logLevelFilter.value || undefined,
    });
    if (seq !== logLoadSeq) return;
    logLines.value = res.lines;
    logTotalMatched.value = res.total_matched;
  } catch (err) {
    if (seq !== logLoadSeq) return;
    if (!silent) {
      emit('error', err instanceof ApiClientError ? err.message : 'Failed to load log lines.');
    }
  }
}

function stopLogAutoRefresh(): void {
  if (logRefreshTimer !== null) {
    clearInterval(logRefreshTimer);
    logRefreshTimer = null;
  }
}

function syncLogAutoRefresh(): void {
  stopLogAutoRefresh();
  if (autoRefreshLogs.value) {
    logRefreshTimer = setInterval(() => {
      void loadLogTail(true);
    }, 5000);
  }
}

async function copyVisibleLogs(): Promise<void> {
  const text = filteredLogLines.value.join('\n');
  if (!text) return;
  const ok = await copyToClipboard(text);
  if (ok) {
    copiedLogs.value = true;
    if (copiedLogsTimer !== null) clearTimeout(copiedLogsTimer);
    copiedLogsTimer = setTimeout(() => {
      copiedLogs.value = false;
      copiedLogsTimer = null;
    }, 2000);
  }
}

async function updateLiveLogLevel(): Promise<void> {
  savingLogLevel.value = true;
  emit('error', '');
  emit('feedback', '');
  const previousLevel = savedLogLevel.value;
  try {
    const current = await getGeneralSettings();
    await putGeneralSettings({
      instance_name: current.instance_name,
      timezone: current.timezone,
      language: current.language,
      log_level: liveLogLevel.value,
      analytics_enabled: current.analytics_enabled,
    });
    savedLogLevel.value = liveLogLevel.value;
    emit('feedback', `Live log level updated to "${liveLogLevel.value}".`);
  } catch (err) {
    liveLogLevel.value = previousLevel;
    emit('error', err instanceof ApiClientError ? err.message : 'Failed to update log level.');
  } finally {
    savingLogLevel.value = false;
  }
}

watch(
  () => props.logFiles,
  (files) => {
    if (!selectedLogFile.value && files[0]) {
      selectedLogFile.value = files[0].filename;
    }
  },
);
watch(
  () => props.initialLiveLogLevel,
  (lvl) => {
    if (lvl) {
      liveLogLevel.value = lvl;
      savedLogLevel.value = lvl;
    }
  },
);
watch(autoRefreshLogs, syncLogAutoRefresh);
watch([selectedLogFile, logLineCount, logLevelFilter], () => void loadLogTail());
onMounted(() => void loadLogTail());
onUnmounted(() => {
  stopLogAutoRefresh();
  if (copiedLogsTimer !== null) {
    clearTimeout(copiedLogsTimer);
    copiedLogsTimer = null;
  }
});
</script>

<template>
  <section class="space-y-3">
    <div class="flex flex-wrap items-center justify-between gap-2">
      <div class="flex flex-wrap items-center gap-2 min-w-0">
        <select
          v-model="selectedLogFile"
          class="field w-auto max-w-full min-w-0 font-mono text-base sm:text-sm"
          aria-label="Log file"
        >
          <option v-for="lf in logFiles" :key="lf.filename" :value="lf.filename">
            {{ lf.filename }} ({{ formatBytes(lf.size_bytes) }})
          </option>
        </select>
        <select
          v-model.number="logLineCount"
          class="field w-auto max-w-full min-w-0 font-mono text-base sm:text-sm"
          aria-label="Line count"
        >
          <option :value="100">100 lines</option>
          <option :value="200">200 lines</option>
          <option :value="500">500 lines</option>
          <option :value="1000">1000 lines</option>
        </select>
        <select
          v-model="logLevelFilter"
          class="field w-auto max-w-full min-w-0 font-mono text-base sm:text-sm"
          aria-label="Filter level"
        >
          <option value="">All levels</option>
          <option value="ERROR">ERROR</option>
          <option value="WARN">WARN</option>
          <option value="INFO">INFO</option>
          <option value="DEBUG">DEBUG</option>
          <option value="TRACE">TRACE</option>
        </select>
      </div>

      <div class="flex flex-wrap items-center gap-2 min-w-0">
        <div class="flex items-center gap-1.5 min-w-0">
          <span class="micro-label shrink-0">LIVE LEVEL</span>
          <select
            v-model="liveLogLevel"
            class="field w-auto max-w-full min-w-0 font-mono text-base sm:text-sm"
            aria-label="Live log level"
            :disabled="savingLogLevel"
            @change="updateLiveLogLevel"
          >
            <option value="error">error</option>
            <option value="warn">warn</option>
            <option value="info">info</option>
            <option value="debug">debug</option>
            <option value="trace">trace</option>
          </select>
        </div>
        <label class="inline-flex items-center gap-1.5 text-xs font-mono text-muted cursor-pointer select-none">
          <input v-model="autoRefreshLogs" type="checkbox" class="accent-accent" />
          <span>Auto</span>
        </label>
        <button type="button" class="btn btn-sm" @click="loadLogTail()">
          <RefreshCw class="h-3.5 w-3.5" />
          <span>Refresh</span>
        </button>
        <button
          type="button"
          class="btn btn-sm"
          :disabled="filteredLogLines.length === 0"
          aria-label="Copy visible logs"
          title="Copy visible log lines to clipboard"
          @click="copyVisibleLogs"
        >
          <Check v-if="copiedLogs" class="h-3.5 w-3.5 text-ok" />
          <Copy v-else class="h-3.5 w-3.5" />
          <span>{{ copiedLogs ? 'Copied' : 'Copy' }}</span>
        </button>
        <a
          v-if="selectedLogFile"
          :href="logFileDownloadUrl(selectedLogFile)"
          :download="logDownloadFilename"
          class="btn btn-sm"
          aria-label="Download full log file as plain text"
          title="Download full secret-redacted log file (.txt)"
        >
          <Download class="h-3.5 w-3.5" />
          <span>.txt</span>
        </a>
      </div>
    </div>

    <div class="flex flex-wrap items-center justify-between gap-2">
      <div class="relative max-w-sm flex-1 min-w-[200px]">
        <Search class="h-3.5 w-3.5 text-muted absolute left-2.5 top-1/2 -translate-y-1/2" />
        <input
          v-model="logSearch" aria-label="Search log lines"
          type="search"
          class="field pl-8 text-base sm:text-sm"
          placeholder="Search log lines…"
        />
      </div>
      <span class="text-[11px] font-mono text-muted tabular-nums">
        Showing {{ filteredLogLines.length }} of {{ logTotalMatched }} matched line(s)
      </span>
    </div>

    <pre
      class="border border-border bg-bg rounded-ui p-3.5 font-mono text-[11px] text-fg overflow-x-auto max-h-[55dvh] leading-relaxed"
    >{{ filteredLogLines.length ? filteredLogLines.join('\n') : 'No log lines available.' }}</pre>
  </section>
</template>
