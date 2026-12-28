<script setup lang="ts">
/**
 * General instance and reverse-proxy network settings view (`/settings/general`).
 *
 * Orchestrates `InstanceIdentityCard`, `ProxyConfigCard`, and `ProxyDiagnosticsTab` for
 * instance metadata, log level, `PUBLIC_URL`, trusted proxies, and framing policy.
 * Route requires `system.settings`; saving security proxy fields requires an interactive Admin session (`system.users`).
 */
import { computed, onBeforeUnmount, onMounted, reactive, ref, watch } from 'vue';
import { onBeforeRouteLeave } from 'vue-router';
import { useI18n } from 'vue-i18n';
import { Activity, AlertTriangle, CheckCircle2, Globe, Loader2, RefreshCw } from 'lucide-vue-next';
import ConfirmModal from '@/components/common/ConfirmModal.vue';
import PageTabs from '@/components/primitives/PageTabs.vue';
import type { PageTabItem } from '@/components/primitives/types';
import ProxyConfigCard from '@/components/settings/network/ProxyConfigCard.vue';
import InstanceIdentityCard from '@/components/settings/network/InstanceIdentityCard.vue';
import ProxyDiagnosticsTab from '@/components/settings/network/ProxyDiagnosticsTab.vue';
import type { InstanceFormState, ProxyPreset } from '@/components/settings/network/types';
import {
  getGeneralSettings,
  getProxyDiagnostics,
  putGeneralSettings,
  type GeneralSettingsDto,
  type ProxyDiagnosticsResponse,
} from '@/api/settings';
import { ApiClientError, resolveBasePath } from '@/lib/api';
import { copyToClipboard } from '@/lib/clipboard';
import { useSettingsTab } from '@/composables/useSettingsTab';
import { useAuthStore } from '@/stores/auth';

const { t } = useI18n();
const auth = useAuthStore();
const canEditProxySecurity = computed(
  () => Boolean(auth.principal?.roles?.includes('Admin')) && auth.hasPermission('system.users'),
);

type NetworkTabId = 'proxy' | 'diagnostics';
const PROXY_PRESET_STORAGE_KEY = 'marquee.proxy_preset';

const proxyPresets = computed<ProxyPreset[]>(() => [
  {
    id: 'direct',
    label: t('settingsNetwork.presets.directLabel'),
    cidrs: '',
    tip: t('settingsNetwork.presets.directTip'),
  },
  {
    id: 'pangolin',
    label: t('settingsNetwork.presets.pangolinLabel'),
    cidrs: '127.0.0.1/32,172.16.0.0/12,10.0.0.0/8,192.168.0.0/16',
    tip: t('settingsNetwork.presets.pangolinTip'),
  },
  {
    id: 'npm',
    label: t('settingsNetwork.presets.npmLabel'),
    cidrs: '127.0.0.1/32,172.16.0.0/12,10.0.0.0/8,192.168.0.0/16',
    tip: t('settingsNetwork.presets.npmTip'),
    snippet:
      'proxy_set_header X-Forwarded-Proto $scheme;\nproxy_set_header X-Forwarded-Host $host;\nproxy_set_header X-Forwarded-For $proxy_add_x_forwarded_for;',
  },
  {
    id: 'caddy',
    label: t('settingsNetwork.presets.caddyLabel'),
    cidrs: '127.0.0.1/32,172.16.0.0/12',
    tip: t('settingsNetwork.presets.caddyTip'),
    snippet: 'marquee.example.com {\n    reverse_proxy marquee:9898\n}',
  },
  {
    id: 'traefik',
    label: t('settingsNetwork.presets.traefikLabel'),
    cidrs: '127.0.0.1/32,172.16.0.0/12,10.0.0.0/8',
    tip: t('settingsNetwork.presets.traefikTip'),
  },
  {
    id: 'cloudflare',
    label: t('settingsNetwork.presets.cloudflareLabel'),
    cidrs: '127.0.0.1/32,172.16.0.0/12,10.0.0.0/8,192.168.0.0/16',
    tip: t('settingsNetwork.presets.cloudflareTip'),
  },
  {
    id: 'tailscale',
    label: t('settingsNetwork.presets.tailscaleLabel'),
    cidrs: '127.0.0.1/32,::1/128,172.16.0.0/12',
    tip: t('settingsNetwork.presets.tailscaleTip'),
  },
  {
    id: 'custom',
    label: t('settingsNetwork.presets.customLabel'),
    cidrs: '',
    tip: t('settingsNetwork.presets.customTip'),
  },
]);

const tabs = computed<PageTabItem[]>(() => [
  { id: 'proxy', label: t('settingsNetwork.tabProxy'), icon: Globe },
  { id: 'diagnostics', label: t('settingsNetwork.tabDiagnostics'), icon: Activity },
]);

const GENERAL_TAB_IDS = ['proxy', 'diagnostics'] as const;
const activeTab = useSettingsTab<NetworkTabId>(() => GENERAL_TAB_IDS, 'proxy');
const loading = ref(true);
const refreshing = ref(false);
const savingProxy = ref(false);
const savingInstance = ref(false);
const error = ref('');
const feedback = ref('');
const copiedKey = ref<string | null>(null);

const savedGeneral = ref<GeneralSettingsDto | null>(null);
const diagnostics = ref<ProxyDiagnosticsResponse | null>(null);

const selectedPreset = ref('direct');
const publicUrlInput = ref('');
const trustedProxiesInput = ref('');
const frameAncestorsInput = ref("'self'");

const instanceForm = reactive<InstanceFormState>({
  instance_name: 'Marquee',
  timezone: 'UTC',
  language: 'en',
  log_level: 'info',
  analytics_enabled: false,
});

const activePreset = computed(
  () =>
    proxyPresets.value.find((p) => p.id === selectedPreset.value) ??
    proxyPresets.value[proxyPresets.value.length - 1]!,
);

const isProxyDirty = computed(() => {
  const s = savedGeneral.value;
  if (!s) return false;
  return (
    publicUrlInput.value.trim().replace(/\/+$/, '') !== (s.public_url ?? '').trim().replace(/\/+$/, '') ||
    trustedProxiesInput.value.trim() !== (s.trusted_proxies ?? []).join(',') ||
    (frameAncestorsInput.value.trim() || "'self'") !== (s.frame_ancestors || "'self'")
  );
});

const isInstanceDirty = computed(() => {
  const s = savedGeneral.value;
  if (!s) return false;
  return (
    instanceForm.instance_name.trim() !== s.instance_name ||
    instanceForm.timezone.trim() !== s.timezone ||
    instanceForm.language.trim() !== s.language
  );
});

const restartRequiredForSubpath = computed(() => {
  const d = diagnostics.value;
  if (!d) return false;
  return (d.active_base_path ?? '') !== (d.mounted_base_path ?? '');
});

const leaveConfirmOpen = ref(false);
let resolveLeaveConfirm: ((allow: boolean) => void) | null = null;

function settleLeaveConfirm(allow: boolean): void {
  const resolve = resolveLeaveConfirm;
  resolveLeaveConfirm = null;
  leaveConfirmOpen.value = false;
  resolve?.(allow);
}

onBeforeRouteLeave(() => {
  if (!isProxyDirty.value && !isInstanceDirty.value) return true;
  if (resolveLeaveConfirm) {
    resolveLeaveConfirm(false);
    resolveLeaveConfirm = null;
  }
  leaveConfirmOpen.value = true;
  return new Promise<boolean>((resolve) => {
    resolveLeaveConfirm = resolve;
  });
});

onBeforeUnmount(() => {
  if (resolveLeaveConfirm) {
    resolveLeaveConfirm(false);
    resolveLeaveConfirm = null;
  }
});

function syncProxyForm(g: GeneralSettingsDto): void {
  publicUrlInput.value = g.public_url ?? '';
  trustedProxiesInput.value = (g.trusted_proxies ?? []).join(',');
  frameAncestorsInput.value = g.frame_ancestors || "'self'";

  if (!g.public_url && (g.trusted_proxies ?? []).length === 0) {
    selectedPreset.value = 'direct';
    return;
  }

  let storedPresetId: string | null = null;
  try {
    storedPresetId = localStorage.getItem(PROXY_PRESET_STORAGE_KEY);
  } catch {
    // ignore storage errors
  }

  const savedPreset = storedPresetId
    ? proxyPresets.value.find((p) => p.id === storedPresetId && p.cidrs === trustedProxiesInput.value)
    : undefined;
  const matched =
    savedPreset ?? proxyPresets.value.find((p) => p.cidrs && p.cidrs === trustedProxiesInput.value);
  selectedPreset.value = matched ? matched.id : 'custom';
}

function syncInstanceForm(g: GeneralSettingsDto): void {
  instanceForm.instance_name = g.instance_name;
  instanceForm.timezone = g.timezone;
  instanceForm.language = g.language;
  instanceForm.log_level = g.log_level;
  instanceForm.analytics_enabled = g.analytics_enabled;
}

function onPresetChange(): void {
  const preset = activePreset.value;
  try {
    localStorage.setItem(PROXY_PRESET_STORAGE_KEY, preset.id);
  } catch {
    // ignore storage errors
  }
  if (preset.id === 'direct') {
    publicUrlInput.value = '';
    trustedProxiesInput.value = '';
  } else if (preset.id !== 'custom') {
    trustedProxiesInput.value = preset.cidrs;
  }
}

function useCurrentBrowserUrl(): void {
  if (typeof window === 'undefined') return;
  const base = resolveBasePath();
  publicUrlInput.value = `${window.location.origin}${base}`.replace(/\/+$/, '');
}

function addCurrentPeerIp(switchToProxyTab = false): void {
  const ip = diagnostics.value?.observed_peer_ip;
  if (!ip) return;
  const cidr = ip.includes(':') ? `${ip}/128` : `${ip}/32`;
  const existing = trustedProxiesInput.value
    .split(',')
    .map((s) => s.trim())
    .filter(Boolean);
  if (!existing.includes(cidr) && !existing.includes(ip)) {
    existing.push(cidr);
    trustedProxiesInput.value = existing.join(',');
    selectedPreset.value = 'custom';
  }
  if (switchToProxyTab) {
    activeTab.value = 'proxy';
  }
}

function discardProxyChanges(): void {
  if (!savedGeneral.value) return;
  syncProxyForm(savedGeneral.value);
  error.value = '';
}

async function copyText(key: string, text: string): Promise<void> {
  const ok = await copyToClipboard(text);
  if (ok) {
    copiedKey.value = key;
    setTimeout(() => {
      if (copiedKey.value === key) copiedKey.value = null;
    }, 2000);
  }
}

async function loadDiagnostics(): Promise<void> {
  refreshing.value = true;
  error.value = '';
  try {
    diagnostics.value = await getProxyDiagnostics();
  } catch (err) {
    error.value = err instanceof ApiClientError ? err.message : t('settingsNetwork.diagLoadFailed');
  } finally {
    refreshing.value = false;
  }
}

async function load(isRefresh = false): Promise<void> {
  if (isRefresh) {
    refreshing.value = true;
  } else {
    loading.value = true;
  }
  error.value = '';
  try {
    const [g, d] = await Promise.all([
      getGeneralSettings(),
      getProxyDiagnostics().catch(() => null),
    ]);
    savedGeneral.value = g;
    diagnostics.value = d;
    if (!isRefresh || !isProxyDirty.value) {
      syncProxyForm(g);
    }
    if (!isRefresh || !isInstanceDirty.value) {
      syncInstanceForm(g);
    }
  } catch (err) {
    error.value = err instanceof ApiClientError ? err.message : t('settingsNetwork.loadFailed');
  } finally {
    loading.value = false;
    refreshing.value = false;
  }
}

async function saveProxy(): Promise<void> {
  if (savingProxy.value || savingInstance.value || !savedGeneral.value || !canEditProxySecurity.value) return;
  savingProxy.value = true;
  error.value = '';
  feedback.value = '';
  try {
    const trusted_proxies = trustedProxiesInput.value
      .split(',')
      .map((s) => s.trim())
      .filter(Boolean);
    const saved = await putGeneralSettings({
      ...savedGeneral.value,
      public_url: publicUrlInput.value.trim(),
      trusted_proxies,
      frame_ancestors: frameAncestorsInput.value.trim() || "'self'",
    });
    savedGeneral.value = saved;
    syncProxyForm(saved);
    const freshDiag = await getProxyDiagnostics().catch(() => diagnostics.value);
    diagnostics.value = freshDiag;
    feedback.value =
      freshDiag && freshDiag.active_base_path !== freshDiag.mounted_base_path
        ? t('settingsNetwork.savedRestartRequired')
        : t('settingsNetwork.savedImmediate');
  } catch (err) {
    error.value = err instanceof ApiClientError ? err.message : t('settingsNetwork.saveFailed');
  } finally {
    savingProxy.value = false;
  }
}

async function saveInstance(): Promise<void> {
  if (savingProxy.value || savingInstance.value || !savedGeneral.value) return;
  savingInstance.value = true;
  error.value = '';
  feedback.value = '';
  try {
    const saved = await putGeneralSettings({
      instance_name: instanceForm.instance_name.trim(),
      timezone: instanceForm.timezone.trim(),
      language: instanceForm.language.trim(),
      log_level: savedGeneral.value.log_level,
      analytics_enabled: instanceForm.analytics_enabled,
    });
    savedGeneral.value = saved;
    syncInstanceForm(saved);
    feedback.value = t('settingsNetwork.instanceSaved');
  } catch (err) {
    error.value = err instanceof ApiClientError ? err.message : t('settingsNetwork.saveFailed');
  } finally {
    savingInstance.value = false;
  }
}

watch(activeTab, (tab) => {
  if (tab === 'diagnostics') void loadDiagnostics();
});

onMounted(() => void load(false));
</script>

<template>
  <div class="space-y-4 min-w-0">
    <p class="text-sm text-muted">
      {{ t('settingsNetwork.subtitle') }}
    </p>

    <div v-if="loading && !savedGeneral" class="py-12 flex items-center justify-center gap-2 text-muted font-mono text-xs">
      <Loader2 class="h-5 w-5 animate-spin text-accent" />
      <span>{{ t('settingsNetwork.loading') }}</span>
    </div>

    <div
      v-else-if="!savedGeneral && error"
      class="alert alert-err flex flex-col gap-3 sm:flex-row sm:items-center sm:justify-between"
      role="alert"
    >
      <span>{{ error }}</span>
      <button type="button" class="btn btn-sm h-10 sm:h-8 shrink-0" @click="load(false)">
        <RefreshCw class="h-3.5 w-3.5" />
        <span>{{ t('settingsNetwork.retry') }}</span>
      </button>
    </div>

    <template v-else-if="savedGeneral">
      <PageTabs v-model="activeTab" :tabs="tabs" :aria-label="t('settingsNetwork.tabsAria')" />

      <div
        v-if="feedback"
        class="flex items-center gap-2 border border-ok/40 bg-ok-soft text-ok px-3.5 py-2.5 rounded-ui text-xs font-mono"
        role="status"
      >
        <CheckCircle2 class="h-4 w-4 shrink-0" />
        <span>{{ feedback }}</span>
      </div>

      <p v-if="error" class="alert alert-err" role="alert">{{ error }}</p>

      <!-- Persistent Subpath Restart Banner -->
      <div
        v-if="restartRequiredForSubpath && diagnostics"
        class="flex items-start gap-3 border border-warn/40 border-l-2 border-l-warn bg-warn-soft rounded-ui px-4 py-3 text-xs"
        role="status"
      >
        <AlertTriangle class="mt-0.5 h-4 w-4 shrink-0 text-warn" />
        <div class="space-y-1 min-w-0">
          <p class="font-semibold text-warn">{{ t('settingsNetwork.restartBannerTitle') }}</p>
          <p class="text-fg">
            {{
              t('settingsNetwork.restartBannerBody', {
                mounted: diagnostics.mounted_base_path || '/',
                active: diagnostics.active_base_path || '/',
              })
            }}
          </p>
        </div>
      </div>

      <div v-if="activeTab === 'proxy'" class="space-y-4">
        <InstanceIdentityCard
          :form="instanceForm"
          :is-dirty="isInstanceDirty"
          :saving="savingInstance"
          @save="saveInstance"
        />

        <ProxyConfigCard
          v-model:selected-preset="selectedPreset"
          v-model:public-url-input="publicUrlInput"
          v-model:trusted-proxies-input="trustedProxiesInput"
          v-model:frame-ancestors-input="frameAncestorsInput"
          :proxy-presets="proxyPresets"
          :active-preset="activePreset"
          :diagnostics="diagnostics"
          :is-dirty="isProxyDirty"
          :saving="savingProxy"
          :can-edit-security="canEditProxySecurity"
          :copied-key="copiedKey"
          @preset-change="onPresetChange"
          @use-current-url="useCurrentBrowserUrl"
          @trust-peer-ip="addCurrentPeerIp(false)"
          @copy-snippet="(snippet) => copyText('snippet', snippet)"
          @discard="discardProxyChanges"
          @save="saveProxy"
        />
      </div>

      <ProxyDiagnosticsTab
        v-else
        :diagnostics="diagnostics"
        :restart-required-for-subpath="restartRequiredForSubpath"
        :refreshing="refreshing"
        :can-edit-security="canEditProxySecurity"
        :copied-key="copiedKey"
        @refresh="loadDiagnostics"
        @trust-peer-and-review="addCurrentPeerIp(true)"
        @copy="copyText"
      />
    </template>

    <ConfirmModal
      :open="leaveConfirmOpen"
      :title="t('settingsNetwork.unsavedLeaveTitle')"
      :message="t('settingsNetwork.unsavedLeaveMessage')"
      :confirm-label="t('settingsNetwork.unsavedLeaveConfirm')"
      :cancel-label="t('settingsNetwork.unsavedLeaveStay')"
      danger
      @close="settleLeaveConfirm(false)"
      @confirm="settleLeaveConfirm(true)"
    />
  </div>
</template>
