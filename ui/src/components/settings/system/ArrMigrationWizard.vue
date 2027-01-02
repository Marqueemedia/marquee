<script setup lang="ts">
/**
 * 4-step live Sonarr (v3/v4) and Radarr (v3/v4/v5) migration wizard (`/settings/system?tab=migrate`).
 *
 * State and API orchestration live in `useArrMigrationWizard` (zero browser storage of secrets;
 * API key cleared on job start and unmount). Rendered strictly for interactive Admin sessions
 * holding both `system.settings` and `system.users`.
 */
import { computed } from 'vue';
import { RouterLink } from 'vue-router';
import {
  AlertTriangle,
  ArrowLeft,
  ArrowRight,
  CheckCircle2,
  Loader2,
  Server,
  ShieldCheck,
  XCircle,
} from 'lucide-vue-next';
import type { ArrMigrationEntityDiffDto } from '@/api/arrMigration';
import { useArrMigrationWizard } from '@/composables/useArrMigrationWizard';

const w = useArrMigrationWizard();

const stepLabels = [
  { num: 1 as const, label: 'Connect' },
  { num: 2 as const, label: 'Map & Options' },
  { num: 3 as const, label: 'Preview' },
  { num: 4 as const, label: 'Migrate' },
];

const diffRows = computed<Array<{ label: string; diff: ArrMigrationEntityDiffDto }>>(() => {
  const p = w.previewResult.value;
  if (!p) return [];
  return [
    { label: 'Tags', diff: p.tags },
    { label: 'Custom Formats', diff: p.custom_formats },
    { label: 'Quality Profiles', diff: p.quality_profiles },
    { label: 'Delay Profiles', diff: p.delay_profiles },
    { label: 'Release Profiles', diff: p.release_profiles },
    { label: 'Remote Path Mappings', diff: p.remote_path_mappings },
    { label: 'Collections', diff: p.collections },
    { label: 'Movies / Series', diff: p.media_items },
    { label: 'Version Targets', diff: p.version_targets },
    { label: 'Media Files', diff: p.media_files },
    { label: 'Import Exclusions', diff: p.exclusions },
    { label: 'Download Blocklist', diff: p.blocklist },
  ];
});

const reportRows = computed<Array<{ label: string; diff: ArrMigrationEntityDiffDto }>>(() => {
  const r = w.finalReport.value;
  if (!r) return [];
  return [
    { label: 'Tags', diff: r.tags },
    { label: 'Custom Formats', diff: r.custom_formats },
    { label: 'Quality Profiles', diff: r.quality_profiles },
    { label: 'Delay Profiles', diff: r.delay_profiles },
    { label: 'Release Profiles', diff: r.release_profiles },
    { label: 'Remote Path Mappings', diff: r.remote_path_mappings },
    { label: 'Collections', diff: r.collections },
    { label: 'Movies / Series', diff: r.media_items },
    { label: 'Version Targets', diff: r.version_targets },
    { label: 'Media Files', diff: r.media_files },
    { label: 'Import Exclusions', diff: r.exclusions },
    { label: 'Download Blocklist', diff: r.blocklist },
  ];
});

function libraryRootFolders(libId: string) {
  return w.libraries.value.find((l) => String(l.id) === libId)?.root_folders ?? [];
}
</script>

<template>
  <div class="space-y-4 min-w-0">
    <!-- Step Progress Header -->
    <nav aria-label="Migration wizard steps" class="flex flex-wrap items-center gap-2 border border-border bg-card rounded-ui p-3">
      <template v-for="(s, idx) in stepLabels" :key="s.num">
        <div
          class="flex items-center gap-2 text-xs font-mono"
          :class="w.step.value === s.num ? 'text-fg font-semibold' : w.step.value > s.num ? 'text-ok' : 'text-muted'"
        >
          <span
            class="inline-flex h-6 w-6 items-center justify-center rounded-ui border text-[11px]"
            :class="
              w.step.value === s.num
                ? 'border-accent bg-accent text-accent-fg'
                : w.step.value > s.num
                  ? 'border-ok/40 bg-ok-soft text-ok'
                  : 'border-border bg-chip text-muted'
            "
          >
            {{ s.num }}
          </span>
          <span>{{ s.label }}</span>
        </div>
        <ArrowRight v-if="idx < stepLabels.length - 1" class="h-3.5 w-3.5 text-subtle shrink-0" />
      </template>
    </nav>

    <div
      v-if="w.error.value"
      class="flex items-start gap-2 border border-err/40 bg-err-soft text-err px-3.5 py-2.5 rounded-ui text-xs font-mono"
      role="alert"
    >
      <XCircle class="h-4 w-4 shrink-0 mt-0.5" />
      <span class="min-w-0 break-words">{{ w.error.value }}</span>
    </div>

    <!-- Step 1: Connect & Inventory -->
    <section v-if="w.step.value === 1" class="border border-border bg-card rounded-ui overflow-hidden">
      <header class="border-b border-border bg-obi px-4 py-2.5 flex items-center justify-between gap-2">
        <span class="micro-label">STEP 1 — CONNECT TO SONARR OR RADARR</span>
        <span class="inline-flex items-center gap-1 text-[11px] font-mono text-muted">
          <ShieldCheck class="h-3.5 w-3.5 text-ok" />
          One-shot API key (memory only)
        </span>
      </header>
      <form class="p-4 space-y-4" @submit.prevent="w.runInspect()">
        <div class="grid grid-cols-1 sm:grid-cols-2 gap-4">
          <label class="block space-y-1">
            <span class="text-xs font-mono text-muted">Source App</span>
            <select v-model="w.sourceKind.value" class="field text-base sm:text-sm w-full">
              <option value="auto">Auto-detect</option>
              <option value="radarr">Radarr (v3/v4/v5)</option>
              <option value="sonarr">Sonarr (v3/v4)</option>
            </select>
          </label>
          <label class="block space-y-1" for="arr-mig-url">
            <span class="text-xs font-mono text-muted">Base URL</span>
            <input
              id="arr-mig-url"
              v-model="w.baseUrl.value"
              type="url"
              placeholder="http://192.168.1.50:7878"
              autocomplete="off"
              class="field text-base sm:text-sm w-full"
            />
          </label>
        </div>

        <label class="block space-y-1" for="arr-mig-api-key">
          <span class="text-xs font-mono text-muted">API Key</span>
          <input
            id="arr-mig-api-key"
            v-model="w.apiKey.value"
            type="password"
            placeholder="Paste API key from Settings → General"
            autocomplete="off"
            class="field text-base sm:text-sm w-full"
          />
        </label>

        <label class="inline-flex items-center gap-2 text-xs text-muted cursor-pointer">
          <input v-model="w.allowInsecureTls.value" type="checkbox" class="rounded border-border" />
          <span>Allow self-signed HTTPS certificates on LAN</span>
        </label>

        <div class="flex flex-wrap items-center gap-2 pt-1">
          <button type="submit" class="btn btn-primary" :disabled="w.inspecting.value">
            <Loader2 v-if="w.inspecting.value" class="h-4 w-4 animate-spin" />
            <Server v-else class="h-4 w-4" />
            <span>{{ w.inspecting.value ? 'Inspecting…' : 'Connect & Inspect' }}</span>
          </button>
        </div>
      </form>

      <div v-if="w.inspectResult.value" class="border-t border-border p-4 space-y-4 bg-obi/40">
        <div class="flex flex-wrap items-center justify-between gap-2">
          <div class="space-y-0.5 min-w-0">
            <div class="flex items-center gap-2 text-sm font-semibold text-fg">
              <CheckCircle2 class="h-4 w-4 text-ok shrink-0" />
              <span class="truncate">
                {{ w.inspectResult.value.status.app_name }}
                <template v-if="w.inspectResult.value.status.instance_name">
                  — {{ w.inspectResult.value.status.instance_name }}
                </template>
              </span>
            </div>
            <div class="text-xs font-mono text-muted">
              Version {{ w.inspectResult.value.status.version }} ·
              {{ w.inspectResult.value.root_folders.length }} root folder(s)
            </div>
          </div>
          <button
            type="button"
            class="btn btn-primary"
            :disabled="w.loadingLibraries.value"
            @click="w.goToMapping()"
          >
            <Loader2 v-if="w.loadingLibraries.value" class="h-4 w-4 animate-spin" />
            <span>Continue to Mapping</span>
            <ArrowRight class="h-4 w-4" />
          </button>
        </div>

        <div class="grid grid-cols-2 sm:grid-cols-4 gap-2 font-mono text-xs tabular-nums">
          <div class="border border-border bg-card rounded-ui p-2.5">
            <div class="micro-label">{{ w.inspectResult.value.source_kind === 'sonarr' ? 'SERIES' : 'MOVIES' }}</div>
            <div class="text-sm font-semibold text-fg">
              {{ w.inspectResult.value.source_kind === 'sonarr' ? w.inspectResult.value.series_count : w.inspectResult.value.movies_count }}
            </div>
          </div>
          <div class="border border-border bg-card rounded-ui p-2.5">
            <div class="micro-label">MEDIA FILES</div>
            <div class="text-sm font-semibold text-fg">
              {{ w.inspectResult.value.source_kind === 'sonarr' ? w.inspectResult.value.episode_files_count : w.inspectResult.value.movie_files_count }}
            </div>
          </div>
          <div class="border border-border bg-card rounded-ui p-2.5">
            <div class="micro-label">PROFILES / CFS</div>
            <div class="text-sm font-semibold text-fg">
              {{ w.inspectResult.value.quality_profiles_count }} / {{ w.inspectResult.value.custom_formats_count }}
            </div>
          </div>
          <div class="border border-border bg-card rounded-ui p-2.5">
            <div class="micro-label">EXCLUSIONS / BLOCKLIST</div>
            <div class="text-sm font-semibold text-fg">
              {{ w.inspectResult.value.exclusions_count }} / {{ w.inspectResult.value.blocklist_total }}
            </div>
          </div>
        </div>

        <div
          v-if="w.inspectResult.value.phase2_infra.prowlarr_indexers > 0"
          class="flex items-start gap-2 border border-warn/40 bg-warn-soft text-warn px-3 py-2 rounded-ui text-xs"
        >
          <AlertTriangle class="h-4 w-4 shrink-0 mt-0.5" />
          <span class="min-w-0 break-words">
            Detected <strong>{{ w.inspectResult.value.phase2_infra.prowlarr_indexers }}</strong> Prowlarr-managed indexer(s). Connect Prowlarr directly in Settings → Indexers instead of recreating proxies.
          </span>
        </div>

        <p class="text-xs text-muted">
          Phase 2 preview detected: {{ w.inspectResult.value.phase2_infra.download_clients }} download client(s),
          {{ w.inspectResult.value.phase2_infra.indexers }} indexer(s),
          {{ w.inspectResult.value.phase2_infra.notifications }} notification(s),
          {{ w.inspectResult.value.phase2_infra.import_lists }} import list(s) (redacted credentials are imported in Phase 2).
        </p>
      </div>
    </section>

    <!-- Step 2: Mapping & Cutover Options -->
    <section v-else-if="w.step.value === 2" class="border border-border bg-card rounded-ui overflow-hidden">
      <header class="border-b border-border bg-obi px-4 py-2.5">
        <span class="micro-label">STEP 2 — ROOT FOLDER MAPPING & CUTOVER OPTIONS</span>
      </header>
      <div class="p-4 space-y-5">
        <div class="space-y-3">
          <div class="text-xs font-mono text-muted">
            Map each source root folder to a Marquee library and root folder (with optional Docker path prefix rewrite).
          </div>
          <p v-if="w.rootMappings.value.length === 0" class="text-xs text-muted border border-border rounded-ui p-3 bg-chip/40">
            No root folders were reported by the source server. Rules, profiles, exclusions, and blocklist can still be imported.
          </p>
          <div
            v-for="(m, idx) in w.rootMappings.value"
            :key="m.source_root_path"
            class="border border-border rounded-ui p-3.5 space-y-3 bg-obi/20"
          >
            <div class="flex flex-wrap items-center justify-between gap-2">
              <span class="font-mono text-xs font-semibold text-fg break-all">{{ m.source_root_path }}</span>
              <span class="micro-label">ROOT #{{ idx + 1 }}</span>
            </div>
            <div class="grid grid-cols-1 sm:grid-cols-2 lg:grid-cols-3 gap-3">
              <label class="block space-y-1">
                <span class="text-xs text-muted">Target Library</span>
                <select
                  :value="m.library_id"
                  class="field text-base sm:text-sm w-full"
                  @change="w.onLibraryChange(idx, ($event.target as HTMLSelectElement).value)"
                >
                  <option value="">Select library…</option>
                  <option v-for="lib in w.compatibleLibraries.value" :key="lib.id" :value="String(lib.id)">
                    {{ lib.name }} ({{ lib.media_type }})
                  </option>
                </select>
              </label>

              <label class="block space-y-1">
                <span class="text-xs text-muted">Root Folder Mode</span>
                <select v-model="m.target_mode" class="field text-base sm:text-sm w-full">
                  <option value="existing">Use existing root folder</option>
                  <option value="create">Create new root folder</option>
                </select>
              </label>

              <label v-if="m.target_mode === 'existing'" class="block space-y-1">
                <span class="text-xs text-muted">Target Root Folder</span>
                <select v-model="m.target_root_folder_id" class="field text-base sm:text-sm w-full">
                  <option value="">Select root folder…</option>
                  <option v-for="rf in libraryRootFolders(m.library_id)" :key="rf.id" :value="String(rf.id)">
                    {{ rf.path }}
                  </option>
                </select>
              </label>
              <label v-else class="block space-y-1">
                <span class="text-xs text-muted">New Root Folder Path</span>
                <input v-model="m.create_target_root_path" type="text" class="field text-base sm:text-sm w-full" placeholder="/data/movies-4k" />
              </label>

              <label class="block space-y-1">
                <span class="text-xs text-muted">Path Prefix From (optional)</span>
                <input v-model="m.path_prefix_from" type="text" class="field text-base sm:text-sm w-full" placeholder="/movies" />
              </label>
              <label class="block space-y-1">
                <span class="text-xs text-muted">Path Prefix To (optional)</span>
                <input v-model="m.path_prefix_to" type="text" class="field text-base sm:text-sm w-full" placeholder="/data/media/movies" />
              </label>
              <label class="block space-y-1">
                <span class="text-xs text-muted">Version Target Label</span>
                <input v-model="m.version_label" type="text" class="field text-base sm:text-sm w-full" placeholder="1080p / 4K / Standard" />
              </label>
            </div>
          </div>
        </div>

        <div class="grid grid-cols-1 sm:grid-cols-2 gap-4">
          <label class="block space-y-1">
            <span class="text-xs font-mono text-muted">Name Conflict Policy</span>
            <select v-model="w.conflictPolicy.value" class="field text-base sm:text-sm w-full">
              <option value="reuse_identical">Reuse identical (rename if different)</option>
              <option value="prefix_with_source">Prefix with source app ([Radarr]/[Sonarr])</option>
              <option value="skip">Skip conflicting items</option>
            </select>
          </label>
          <label class="block space-y-1">
            <span class="text-xs font-mono text-muted">Cutover Safety Mode</span>
            <select v-model="w.cutoverMode.value" class="field text-base sm:text-sm w-full">
              <option value="normal">Normal (preserve monitoring states)</option>
              <option value="import_unmonitored">Import all targets unmonitored</option>
              <option value="enable_read_only_mode">Enable Read-Only Safe Mode</option>
            </select>
          </label>
        </div>

        <fieldset class="space-y-2 border border-border rounded-ui p-3">
          <legend class="micro-label px-1">IMPORT SCOPE</legend>
          <div class="grid grid-cols-1 sm:grid-cols-2 gap-2 text-xs text-fg">
            <label class="inline-flex items-center gap-2 cursor-pointer">
              <input v-model="w.scope.import_catalog_and_files" type="checkbox" />
              <span>Catalog, monitoring states & existing media files</span>
            </label>
            <label class="inline-flex items-center gap-2 cursor-pointer">
              <input v-model="w.scope.import_quality_and_cfs" type="checkbox" />
              <span>Quality profiles & custom formats</span>
            </label>
            <label class="inline-flex items-center gap-2 cursor-pointer">
              <input v-model="w.scope.import_delay_and_release_profiles" type="checkbox" />
              <span>Delay & release profiles</span>
            </label>
            <label class="inline-flex items-center gap-2 cursor-pointer">
              <input v-model="w.scope.import_exclusions_and_blocklist" type="checkbox" />
              <span>Import exclusions & download blocklist</span>
            </label>
            <label class="inline-flex items-center gap-2 cursor-pointer">
              <input v-model="w.scope.import_remote_path_mappings" type="checkbox" />
              <span>Remote path mappings</span>
            </label>
            <label class="inline-flex items-center gap-2 cursor-pointer">
              <input v-model="w.scope.import_naming_and_management" type="checkbox" />
              <span>Naming & media management settings</span>
            </label>
            <label class="inline-flex items-center gap-2 cursor-pointer">
              <input v-model="w.scope.enqueue_metadata_refresh" type="checkbox" />
              <span>Queue background metadata refresh afterward</span>
            </label>
          </div>
        </fieldset>

        <div class="flex flex-wrap items-center justify-between gap-2 pt-1">
          <button type="button" class="btn" @click="w.step.value = 1">
            <ArrowLeft class="h-4 w-4" />
            <span>Back</span>
          </button>
          <button type="button" class="btn btn-primary" :disabled="w.previewing.value" @click="w.runPreview()">
            <Loader2 v-if="w.previewing.value" class="h-4 w-4 animate-spin" />
            <span>{{ w.previewing.value ? 'Running Preview…' : 'Run Dry-Run Preview' }}</span>
            <ArrowRight class="h-4 w-4" />
          </button>
        </div>
      </div>
    </section>

    <!-- Step 3: Dry-Run Compatibility Report -->
    <section v-else-if="w.step.value === 3 && w.previewResult.value" class="border border-border bg-card rounded-ui overflow-hidden">
      <header class="border-b border-border bg-obi px-4 py-2.5 flex items-center justify-between gap-2">
        <span class="micro-label">STEP 3 — DRY-RUN COMPATIBILITY REPORT</span>
        <span class="font-mono text-[11px] text-muted">No changes written yet</span>
      </header>
      <div class="p-4 space-y-4">
        <div
          v-if="w.previewResult.value.root_mapping_issues.length > 0"
          class="border border-err/40 bg-err-soft text-err p-3 rounded-ui space-y-1 text-xs"
          role="alert"
        >
          <div class="font-semibold">Fix these root folder mapping issues before starting:</div>
          <ul class="list-disc pl-4 space-y-0.5">
            <li v-for="issue in w.previewResult.value.root_mapping_issues" :key="issue" class="break-words">
              {{ issue }}
            </li>
          </ul>
        </div>

        <div class="overflow-x-auto border border-border rounded-ui">
          <table class="w-full text-xs font-mono tabular-nums">
            <thead class="bg-obi border-b border-border text-muted">
              <tr>
                <th class="text-left px-3 py-2 font-medium">Category</th>
                <th class="text-right px-3 py-2 font-medium">Create</th>
                <th class="text-right px-3 py-2 font-medium">Reuse</th>
                <th class="text-right px-3 py-2 font-medium">Rename</th>
                <th class="text-right px-3 py-2 font-medium">Skip</th>
              </tr>
            </thead>
            <tbody class="divide-y divide-border">
              <tr v-for="row in diffRows" :key="row.label">
                <td class="px-3 py-1.5 text-fg">{{ row.label }}</td>
                <td class="px-3 py-1.5 text-right text-ok">{{ row.diff.to_create }}</td>
                <td class="px-3 py-1.5 text-right text-muted">{{ row.diff.to_merge_or_reuse }}</td>
                <td class="px-3 py-1.5 text-right text-warn">{{ row.diff.to_rename }}</td>
                <td class="px-3 py-1.5 text-right text-muted">{{ row.diff.to_skip }}</td>
              </tr>
            </tbody>
          </table>
        </div>

        <div v-if="w.previewResult.value.warnings.length > 0" class="border border-warn/40 bg-warn-soft rounded-ui p-3 space-y-1.5">
          <div class="flex items-center gap-1.5 text-xs font-semibold text-warn">
            <AlertTriangle class="h-4 w-4 shrink-0" />
            <span>Compatibility Warnings ({{ w.previewResult.value.warnings.length }})</span>
          </div>
          <ul class="max-h-48 overflow-y-auto list-disc pl-4 space-y-0.5 text-xs text-fg">
            <li v-for="(warn, i) in w.previewResult.value.warnings" :key="i" class="break-words">{{ warn }}</li>
          </ul>
        </div>

        <div class="flex flex-wrap items-center justify-between gap-2 pt-1">
          <button type="button" class="btn" @click="w.step.value = 2">
            <ArrowLeft class="h-4 w-4" />
            <span>Back to Mapping</span>
          </button>
          <button type="button" class="btn btn-primary" :disabled="!w.canStart.value" @click="w.runStart()">
            <Loader2 v-if="w.starting.value" class="h-4 w-4 animate-spin" />
            <span>{{ w.starting.value ? 'Starting…' : 'Start Migration' }}</span>
          </button>
        </div>
      </div>
    </section>

    <!-- Step 4: Live Progress & Final Report -->
    <section v-else-if="w.step.value === 4" class="border border-border bg-card rounded-ui overflow-hidden">
      <header class="border-b border-border bg-obi px-4 py-2.5 flex items-center justify-between gap-2">
        <span class="micro-label">STEP 4 — MIGRATION PROGRESS</span>
        <span v-if="w.activeJobId.value" class="font-mono text-[11px] text-muted">
          Job #{{ w.activeJobId.value }}
        </span>
      </header>
      <div class="p-4 space-y-4">
        <div class="space-y-2" role="status">
          <div class="flex items-center justify-between gap-2 text-xs font-mono">
            <span class="text-fg min-w-0 truncate">{{ w.progressMessage.value || w.jobState.value }}</span>
            <span class="text-muted tabular-nums shrink-0">{{ w.progressPct.value }}%</span>
          </div>
          <div class="h-2 w-full bg-chip rounded-[1px] overflow-hidden">
            <div
              class="h-full transition-all duration-200"
              :class="
                w.jobState.value === 'failed' || w.jobState.value === 'cancelled'
                  ? 'bg-err'
                  : w.jobState.value === 'succeeded'
                    ? 'bg-ok'
                    : 'bg-accent'
              "
              :style="{ width: `${w.progressPct.value}%` }"
            />
          </div>
        </div>

        <div v-if="w.isJobRunning.value" class="flex items-center gap-2">
          <Loader2 class="h-4 w-4 animate-spin text-accent" />
          <span class="text-xs text-muted">Migration is running in the background…</span>
          <button type="button" class="btn btn-sm ml-auto" :disabled="w.cancelling.value" @click="w.handleCancelJob()">
            {{ w.cancelling.value ? 'Cancelling…' : 'Cancel Job' }}
          </button>
        </div>

        <div
          v-if="w.jobError.value"
          class="border border-err/40 bg-err-soft text-err p-3 rounded-ui text-xs font-mono break-words"
          role="alert"
        >
          {{ w.jobError.value }}
        </div>

        <div v-if="w.finalReport.value" class="space-y-4">
          <div class="flex items-center gap-2 text-sm font-semibold text-ok">
            <CheckCircle2 class="h-4 w-4 shrink-0" />
            <span>
              Migration completed from {{ w.finalReport.value.source_kind }}
              <template v-if="w.finalReport.value.instance_name">({{ w.finalReport.value.instance_name }})</template>
              v{{ w.finalReport.value.version }}
            </span>
          </div>

          <p
            v-if="w.finalReport.value.read_only_mode_enabled"
            class="border border-warn/40 bg-warn-soft text-warn px-3 py-2 rounded-ui text-xs"
          >
            Read-Only Safe Mode was enabled during cutover. Disable it in Settings → Media Management once you finish reviewing imported targets.
          </p>

          <div class="overflow-x-auto border border-border rounded-ui">
            <table class="w-full text-xs font-mono tabular-nums">
              <thead class="bg-obi border-b border-border text-muted">
                <tr>
                  <th class="text-left px-3 py-2 font-medium">Category</th>
                  <th class="text-right px-3 py-2 font-medium">Created</th>
                  <th class="text-right px-3 py-2 font-medium">Reused</th>
                  <th class="text-right px-3 py-2 font-medium">Renamed</th>
                  <th class="text-right px-3 py-2 font-medium">Skipped</th>
                </tr>
              </thead>
              <tbody class="divide-y divide-border">
                <tr v-for="row in reportRows" :key="row.label">
                  <td class="px-3 py-1.5 text-fg">{{ row.label }}</td>
                  <td class="px-3 py-1.5 text-right text-ok">{{ row.diff.to_create }}</td>
                  <td class="px-3 py-1.5 text-right text-muted">{{ row.diff.to_merge_or_reuse }}</td>
                  <td class="px-3 py-1.5 text-right text-warn">{{ row.diff.to_rename }}</td>
                  <td class="px-3 py-1.5 text-right text-muted">{{ row.diff.to_skip }}</td>
                </tr>
              </tbody>
            </table>
          </div>

          <div v-if="w.finalReport.value.warnings.length > 0" class="border border-warn/40 bg-warn-soft rounded-ui p-3 space-y-1">
            <div class="text-xs font-semibold text-warn">Warnings ({{ w.finalReport.value.warnings.length }})</div>
            <ul class="max-h-40 overflow-y-auto list-disc pl-4 space-y-0.5 text-xs text-fg">
              <li v-for="(warn, i) in w.finalReport.value.warnings" :key="i" class="break-words">{{ warn }}</li>
            </ul>
          </div>

          <div class="flex flex-wrap items-center gap-2">
            <RouterLink to="/libraries" class="btn btn-primary btn-sm">Browse Libraries</RouterLink>
            <RouterLink to="/settings/quality" class="btn btn-sm">Review Quality Profiles</RouterLink>
            <RouterLink to="/settings/system?tab=tasks" class="btn btn-sm">View Tasks</RouterLink>
            <button type="button" class="btn btn-sm ml-auto" @click="w.resetWizard()">
              Migrate Another Instance
            </button>
          </div>
        </div>
        <div v-else-if="!w.isJobRunning.value" class="pt-1">
          <button type="button" class="btn btn-sm" @click="w.resetWizard()">Start Over</button>
        </div>
      </div>
    </section>
  </div>
</template>
