<script setup lang="ts">
import { useI18n } from 'vue-i18n';
import {
  Check,
  Copy,
  Info,
  Link2,
  Loader2,
  Plus,
  RotateCcw,
  Save,
} from 'lucide-vue-next';
import type { ProxyDiagnosticsResponse } from '@/api/settings';
import type { ProxyPreset } from './types';

const { t } = useI18n();

defineProps<{
  proxyPresets: ProxyPreset[];
  activePreset: ProxyPreset;
  diagnostics: ProxyDiagnosticsResponse | null;
  isDirty: boolean;
  saving: boolean;
  canEditSecurity?: boolean;
  copiedKey: string | null;
}>();

const selectedPreset = defineModel<string>('selectedPreset', { required: true });
const publicUrlInput = defineModel<string>('publicUrlInput', { required: true });
const trustedProxiesInput = defineModel<string>('trustedProxiesInput', { required: true });
const frameAncestorsInput = defineModel<string>('frameAncestorsInput', { required: true });

const emit = defineEmits<{
  presetChange: [];
  useCurrentUrl: [];
  trustPeerIp: [];
  copySnippet: [text: string];
  discard: [];
  save: [];
}>();
</script>

<template>
  <form class="border border-border bg-card rounded-ui overflow-hidden" @submit.prevent="emit('save')">
    <header
      class="border-b border-border bg-obi px-4 py-3 flex flex-col gap-3 sm:flex-row sm:items-center sm:justify-between"
    >
      <div class="min-w-0 space-y-0.5">
        <div class="flex flex-wrap items-center gap-2">
          <span class="micro-label">{{ t('settingsNetwork.proxyCardTitle') }}</span>
          <span
            v-if="isDirty"
            class="inline-flex items-center px-1.5 py-0.5 rounded-chip border border-warn/40 bg-warn-soft text-warn font-mono text-[10px] uppercase tracking-wider"
          >
            {{ t('settingsNetwork.unsavedChanges') }}
          </span>
        </div>
        <p class="text-xs text-muted">{{ t('settingsNetwork.proxyCardDesc') }}</p>
      </div>

      <!-- Live Peer IP Status Strip -->
      <div
        v-if="diagnostics"
        class="flex flex-wrap items-center gap-2 border border-border bg-bg/80 rounded-ui px-2.5 py-1.5 text-xs shrink-0"
      >
        <span class="micro-label text-[10px]">{{ t('settingsNetwork.peerIpLabel') }}</span>
        <code class="font-mono tabular-nums text-fg break-all">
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
        <button
          v-if="!diagnostics.matched_trusted_proxy && diagnostics.observed_peer_ip && canEditSecurity !== false"
          type="button"
          class="btn btn-sm h-9 sm:h-7"
          @click="emit('trustPeerIp')"
        >
          <Plus class="h-3 w-3" />
          <span>{{ t('settingsNetwork.trustIp') }}</span>
        </button>
      </div>
    </header>

    <div class="p-4 sm:p-5 space-y-5">
      <div
        v-if="canEditSecurity === false"
        class="flex items-start gap-2 rounded-ui border border-border bg-bg px-3 py-2.5 text-xs text-muted"
        role="status"
      >
        <Info class="mt-0.5 h-3.5 w-3.5 shrink-0 text-accent" />
        <span>Read-only: modifying reverse-proxy security settings requires an interactive Admin session with <code class="font-mono text-fg">system.users</code>.</span>
      </div>

      <!-- Preset Selector & Guidance -->
      <div class="space-y-2.5">
        <label class="block space-y-1">
          <span class="micro-label">{{ t('settingsNetwork.presetLabel') }}</span>
          <select
            v-model="selectedPreset"
            class="field text-base sm:text-sm"
            :disabled="canEditSecurity === false"
            @change="emit('presetChange')"
          >
            <option v-for="p in proxyPresets" :key="p.id" :value="p.id">
              {{ p.label }}
            </option>
          </select>
        </label>

        <div class="flex items-start gap-2.5 border border-border bg-bg rounded-ui p-3 text-xs text-muted">
          <Info class="mt-0.5 h-4 w-4 shrink-0 text-fg" />
          <div class="min-w-0 flex-1 space-y-2.5">
            <p class="leading-relaxed">{{ activePreset.tip }}</p>
            <div v-if="activePreset.snippet" class="space-y-1.5">
              <div class="flex items-center justify-between gap-2">
                <span class="micro-label text-[10px]">
                  {{ t('settingsNetwork.recommendedConfig') }}
                </span>
                <button
                  type="button"
                  class="btn btn-sm h-8 sm:h-7"
                  @click="emit('copySnippet', activePreset.snippet!)"
                >
                  <Check v-if="copiedKey === 'snippet'" class="h-3.5 w-3.5 text-ok" />
                  <Copy v-else class="h-3.5 w-3.5" />
                  <span>
                    {{ copiedKey === 'snippet' ? t('settingsNetwork.copied') : t('settingsNetwork.copy') }}
                  </span>
                </button>
              </div>
              <pre
                class="overflow-x-auto border border-border bg-card rounded-ui p-2.5 font-mono text-[11px] text-fg"
              >{{ activePreset.snippet }}</pre>
            </div>
          </div>
        </div>
      </div>

      <!-- Public URL -->
      <div class="space-y-1.5">
        <span class="micro-label">{{ t('settingsNetwork.publicUrlLabel') }}</span>
        <div class="flex flex-col gap-2 sm:flex-row sm:items-center">
          <input
            v-model="publicUrlInput" aria-label="Public URL"
            type="url"
            class="field min-w-0 flex-1 font-mono text-base sm:text-sm"
            placeholder="https://marquee.example.com"
            :disabled="canEditSecurity === false"
          />
          <button
            type="button"
            class="btn h-10 sm:h-9 shrink-0"
            :disabled="canEditSecurity === false"
            @click="emit('useCurrentUrl')"
          >
            <Link2 class="h-3.5 w-3.5" />
            <span>{{ t('settingsNetwork.useCurrentUrl') }}</span>
          </button>
        </div>
        <p class="text-xs text-muted leading-relaxed">
          {{ t('settingsNetwork.publicUrlHint') }}
        </p>
      </div>

      <!-- Trusted Proxies & CSP frame-ancestors -->
      <div class="grid grid-cols-1 md:grid-cols-2 gap-4">
        <label class="block space-y-1.5">
          <span class="micro-label">{{ t('settingsNetwork.trustedProxiesLabel') }}</span>
          <input
            v-model="trustedProxiesInput"
            type="text"
            class="field font-mono text-base sm:text-sm"
            placeholder="127.0.0.1/32,172.16.0.0/12,10.0.0.0/8,192.168.0.0/16"
            :disabled="canEditSecurity === false"
          />
          <p class="text-xs text-muted leading-relaxed">
            {{ t('settingsNetwork.trustedProxiesHint') }}
          </p>
        </label>

        <label class="block space-y-1.5">
          <span class="micro-label">{{ t('settingsNetwork.frameAncestorsLabel') }}</span>
          <input
            v-model="frameAncestorsInput"
            type="text"
            class="field font-mono text-base sm:text-sm"
            placeholder="'self'"
            :disabled="canEditSecurity === false"
          />
          <p class="text-xs text-muted leading-relaxed">
            {{ t('settingsNetwork.frameAncestorsHint') }}
          </p>
        </label>
      </div>
    </div>

    <footer
      class="border-t border-border bg-obi px-4 py-3 flex flex-col gap-2 sm:flex-row sm:items-center sm:justify-between"
    >
      <span class="text-xs text-muted">{{ t('settingsNetwork.liveApplyNote') }}</span>
      <div class="flex flex-wrap items-center gap-2 sm:justify-end">
        <button
          v-if="isDirty"
          type="button"
          class="btn h-10 sm:h-8"
          :disabled="saving"
          @click="emit('discard')"
        >
          <RotateCcw class="h-3.5 w-3.5" />
          <span>{{ t('settingsNetwork.discard') }}</span>
        </button>
        <button type="submit" class="btn btn-primary h-10 sm:h-8" :disabled="saving || canEditSecurity === false">
          <Loader2 v-if="saving" class="h-3.5 w-3.5 animate-spin" />
          <Save v-else class="h-3.5 w-3.5" />
          <span>{{ saving ? t('settingsNetwork.saving') : t('settingsNetwork.saveProxy') }}</span>
        </button>
      </div>
    </footer>
  </form>
</template>
