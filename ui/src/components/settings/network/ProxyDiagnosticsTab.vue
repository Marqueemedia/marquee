<script setup lang="ts">
import { computed } from 'vue';
import { useI18n } from 'vue-i18n';
import { AlertTriangle, Check, Copy, Plus, RefreshCw } from 'lucide-vue-next';
import type { ProxyDiagnosticsResponse } from '@/api/settings';

const { t } = useI18n();

const props = defineProps<{
  diagnostics: ProxyDiagnosticsResponse | null;
  effectiveOrigin: string;
  restartRequiredForSubpath: boolean;
  refreshing: boolean;
  copiedKey: string | null;
}>();

const emit = defineEmits<{
  refresh: [];
  trustPeerAndReview: [];
  copy: [key: string, text: string];
}>();

const headerRows = computed(() => {
  const h = props.diagnostics?.observed_headers;
  if (!h) return [];
  return [
    { name: 'Host', value: h.host },
    { name: 'X-Forwarded-For', value: h.x_forwarded_for },
    { name: 'X-Forwarded-Proto', value: h.x_forwarded_proto },
    { name: 'X-Forwarded-Host', value: h.x_forwarded_host },
    { name: 'CF-Connecting-IP', value: h.cf_connecting_ip },
  ];
});

const detectedForwardAuthList = computed(() => {
  const map = props.diagnostics?.detected_forward_auth_headers ?? {};
  return Object.entries(map);
});
</script>

<template>
  <section class="space-y-4">
    <div class="border border-border bg-card rounded-ui overflow-hidden">
      <header
        class="border-b border-border bg-obi px-4 py-3 flex flex-col gap-3 sm:flex-row sm:items-center sm:justify-between"
      >
        <div class="min-w-0 space-y-0.5">
          <span class="micro-label">{{ t('settingsNetwork.diagTitle') }}</span>
          <p class="text-xs text-muted">{{ t('settingsNetwork.diagDesc') }}</p>
        </div>
        <button
          type="button"
          class="btn btn-sm h-10 sm:h-8 shrink-0"
          :disabled="refreshing"
          @click="emit('refresh')"
        >
          <RefreshCw class="h-3.5 w-3.5" :class="{ 'animate-spin': refreshing }" />
          <span>{{ t('settingsNetwork.refresh') }}</span>
        </button>
      </header>

      <div v-if="diagnostics" class="p-4 sm:p-5 space-y-5">
        <!-- Actionable Suggestions -->
        <div
          v-if="diagnostics.suggestions.length"
          class="border border-warn/40 border-l-2 border-l-warn bg-warn-soft rounded-ui p-3.5 space-y-2"
        >
          <div class="flex items-center justify-between gap-2 flex-wrap">
            <div class="flex items-center gap-2 text-xs font-semibold text-warn">
              <AlertTriangle class="h-4 w-4 shrink-0" />
              <span>{{ t('settingsNetwork.suggestionsTitle') }}</span>
            </div>
            <button
              v-if="!diagnostics.matched_trusted_proxy && diagnostics.observed_peer_ip"
              type="button"
              class="btn btn-sm h-9 sm:h-7"
              @click="emit('trustPeerAndReview')"
            >
              <Plus class="h-3 w-3" />
              <span>{{ t('settingsNetwork.trustPeerAndReview', { ip: diagnostics.observed_peer_ip }) }}</span>
            </button>
          </div>
          <ul class="list-disc pl-5 space-y-1 text-xs text-fg">
            <li v-for="(s, idx) in diagnostics.suggestions" :key="idx">{{ s }}</li>
          </ul>
        </div>

        <!-- 3-Column Live Telemetry -->
        <div class="grid grid-cols-1 sm:grid-cols-3 gap-3">
          <div class="border border-border bg-bg rounded-ui p-3 space-y-1.5">
            <div class="micro-label text-[10px]">{{ t('settingsNetwork.tcpPeerIp') }}</div>
            <div class="flex flex-wrap items-center gap-2">
              <code class="font-mono tabular-nums text-sm text-fg break-all">
                {{ diagnostics.observed_peer_ip || '—' }}
              </code>
              <span
                class="inline-flex items-center px-1.5 py-0.5 rounded-chip border font-mono text-[10px]"
                :class="
                  diagnostics.matched_trusted_proxy
                    ? 'border-ok/40 bg-ok-soft text-ok'
                    : 'border-border bg-chip text-muted'
                "
              >
                {{
                  diagnostics.matched_trusted_proxy
                    ? t('settingsNetwork.trustedBadge')
                    : t('settingsNetwork.untrustedBadge')
                }}
              </span>
            </div>
          </div>

          <div class="border border-border bg-bg rounded-ui p-3 space-y-1.5">
            <div class="micro-label text-[10px]">{{ t('settingsNetwork.resolvedClientIp') }}</div>
            <code class="block font-mono tabular-nums text-sm text-fg break-all">
              {{ diagnostics.effective_client_ip || '—' }}
            </code>
          </div>

          <div class="border border-border bg-bg rounded-ui p-3 space-y-1.5">
            <div class="micro-label text-[10px]">{{ t('settingsNetwork.effectiveOriginTls') }}</div>
            <div class="flex flex-wrap items-center gap-2">
              <code class="font-mono text-sm text-fg break-all">
                {{ diagnostics.effective_origin || '—' }}
              </code>
              <span
                class="inline-flex items-center px-1.5 py-0.5 rounded-chip border font-mono text-[10px]"
                :class="
                  diagnostics.is_https
                    ? 'border-ok/40 bg-ok-soft text-ok'
                    : 'border-warn/40 bg-warn-soft text-warn'
                "
              >
                {{
                  diagnostics.is_https
                    ? t('settingsNetwork.httpsSecureCookies')
                    : t('settingsNetwork.httpBadge')
                }}
              </span>
            </div>
          </div>
        </div>

        <!-- Active Runtime Proxy State -->
        <div class="space-y-2">
          <div class="micro-label text-[10px]">{{ t('settingsNetwork.activeRuntimeTitle') }}</div>
          <div class="grid grid-cols-1 sm:grid-cols-2 lg:grid-cols-4 gap-3">
            <div class="border border-border bg-bg rounded-ui px-3 py-2 space-y-0.5">
              <div class="text-[11px] text-muted">{{ t('settingsNetwork.activePublicUrl') }}</div>
              <code class="block font-mono text-xs text-fg break-all">
                {{ diagnostics.active_public_url || t('settingsNetwork.notSet') }}
              </code>
            </div>
            <div class="border border-border bg-bg rounded-ui px-3 py-2 space-y-0.5">
              <div class="text-[11px] text-muted">{{ t('settingsNetwork.activeBasePath') }}</div>
              <code class="block font-mono text-xs text-fg break-all">
                {{ diagnostics.mounted_base_path || '/' }}
                <span v-if="restartRequiredForSubpath" class="text-warn">
                  → {{ diagnostics.active_base_path || '/' }}
                </span>
              </code>
            </div>
            <div class="border border-border bg-bg rounded-ui px-3 py-2 space-y-0.5">
              <div class="text-[11px] text-muted">{{ t('settingsNetwork.activeTrustedCount') }}</div>
              <code class="block font-mono tabular-nums text-xs text-fg">
                {{ t('settingsNetwork.rangesCount', { count: diagnostics.active_trusted_proxies.length }) }}
              </code>
            </div>
            <div class="border border-border bg-bg rounded-ui px-3 py-2 space-y-0.5">
              <div class="text-[11px] text-muted">{{ t('settingsNetwork.activeFrameAncestors') }}</div>
              <code class="block font-mono text-xs text-fg break-all">
                {{ diagnostics.active_frame_ancestors }}
              </code>
            </div>
          </div>
        </div>

        <!-- Observed Request Headers -->
        <div class="border border-border rounded-ui overflow-hidden">
          <header class="border-b border-border bg-obi px-3.5 py-2">
            <span class="micro-label text-[10px]">{{ t('settingsNetwork.observedHeadersTitle') }}</span>
          </header>
          <div class="divide-y divide-border font-mono text-xs bg-bg">
            <div
              v-for="row in headerRows"
              :key="row.name"
              class="px-3.5 py-2 flex flex-col gap-0.5 sm:flex-row sm:items-center sm:justify-between sm:gap-4"
            >
              <span class="text-muted shrink-0">{{ row.name }}</span>
              <span class="text-fg break-all sm:text-right">{{ row.value || '—' }}</span>
            </div>
            <div
              class="px-3.5 py-2 flex flex-col gap-0.5 sm:flex-row sm:items-center sm:justify-between sm:gap-4"
            >
              <span class="text-muted shrink-0">{{ t('settingsNetwork.forwardAuthHeaders') }}</span>
              <span class="text-fg break-all sm:text-right">
                {{
                  detectedForwardAuthList.length > 0
                    ? detectedForwardAuthList.map(([k, v]) => `${k}: ${v}`).join(', ')
                    : t('settingsNetwork.none')
                }}
              </span>
            </div>
          </div>
        </div>

        <!-- Derived Callback & Integration URLs -->
        <div class="border border-border rounded-ui overflow-hidden">
          <header class="border-b border-border bg-obi px-3.5 py-2">
            <span class="micro-label text-[10px]">{{ t('settingsNetwork.callbacksTitle') }}</span>
          </header>
          <div class="divide-y divide-border font-mono text-xs bg-bg">
            <div class="px-3.5 py-2 flex items-center justify-between gap-2">
              <div class="min-w-0 flex-1">
                <div class="text-[11px] font-sans text-muted">{{ t('settingsNetwork.oidcCallback') }}</div>
                <code class="text-fg break-all">{{ diagnostics.oidc_callback_url }}</code>
              </div>
              <button
                type="button"
                class="btn btn-sm h-10 w-10 sm:h-8 sm:w-8 p-0 justify-center shrink-0"
                :aria-label="t('settingsNetwork.oidcCallback')"
                @click="emit('copy', 'oidc', diagnostics.oidc_callback_url)"
              >
                <Check v-if="copiedKey === 'oidc'" class="h-3.5 w-3.5 text-ok" />
                <Copy v-else class="h-3.5 w-3.5" />
              </button>
            </div>
            <div class="px-3.5 py-2 flex items-center justify-between gap-2">
              <div class="min-w-0 flex-1">
                <div class="text-[11px] font-sans text-muted">{{ t('settingsNetwork.plexCallback') }}</div>
                <code class="text-fg break-all">{{ diagnostics.plex_callback_url }}</code>
              </div>
              <button
                type="button"
                class="btn btn-sm h-10 w-10 sm:h-8 sm:w-8 p-0 justify-center shrink-0"
                :aria-label="t('settingsNetwork.plexCallback')"
                @click="emit('copy', 'plex', diagnostics.plex_callback_url)"
              >
                <Check v-if="copiedKey === 'plex'" class="h-3.5 w-3.5 text-ok" />
                <Copy v-else class="h-3.5 w-3.5" />
              </button>
            </div>
            <div class="px-3.5 py-2 flex items-center justify-between gap-2">
              <div class="min-w-0 flex-1">
                <div class="text-[11px] font-sans text-muted">{{ t('settingsNetwork.arrShimBase') }}</div>
                <code class="text-fg break-all">{{ effectiveOrigin }}/api/v3</code>
              </div>
              <button
                type="button"
                class="btn btn-sm h-10 w-10 sm:h-8 sm:w-8 p-0 justify-center shrink-0"
                :aria-label="t('settingsNetwork.arrShimBase')"
                @click="emit('copy', 'arr', `${effectiveOrigin}/api/v3`)"
              >
                <Check v-if="copiedKey === 'arr'" class="h-3.5 w-3.5 text-ok" />
                <Copy v-else class="h-3.5 w-3.5" />
              </button>
            </div>
          </div>
        </div>
      </div>
    </div>
  </section>
</template>
