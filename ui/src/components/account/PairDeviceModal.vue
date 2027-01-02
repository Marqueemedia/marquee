<script setup lang="ts">
/**
 * Mobile companion device pairing modal (`/account/profile`).
 *
 * Provides two onboarding tabs:
 * 1. **Scan QR Code**: Calls `POST /api/v1/auth/device/pair` and renders a local zero-dependency
 *    SVG QR code plus copyable 8-char Crockford code and live expiry countdown.
 * 2. **Enter Device Code**: Approves or denies a 6-char couch/no-camera code shown on the phone.
 */
import { computed, onUnmounted, ref, watch } from 'vue';
import { Check, Copy, Loader2, QrCode, RefreshCw, Smartphone } from 'lucide-vue-next';
import ArchitecturalModal from '@/components/primitives/ArchitecturalModal.vue';
import { approveDeviceCode, createDevicePair, type DevicePairQrResponse } from '@/api/security';
import { ApiClientError } from '@/lib/api';
import { encodeQrSvg } from '@/lib/qrSvg';

const props = defineProps<{
  open: boolean;
}>();

const emit = defineEmits<{
  close: [];
  paired: [message: string];
}>();

const activeTab = ref<'qr' | 'code'>('qr');
const pairData = ref<DevicePairQrResponse | null>(null);
const loadingQr = ref(false);
const qrError = ref('');
const copied = ref(false);
const nowMs = ref(Date.now());

const userCode = ref('');
const busyCode = ref(false);
const codeError = ref('');
const codeFeedback = ref('');

let ticker: ReturnType<typeof setInterval> | null = null;
let copyTimer: ReturnType<typeof setTimeout> | null = null;

function clearTimers(): void {
  if (ticker) {
    clearInterval(ticker);
    ticker = null;
  }
  if (copyTimer) {
    clearTimeout(copyTimer);
    copyTimer = null;
  }
}

const qrSvg = computed(() => {
  if (!pairData.value?.qr_payload) return null;
  try {
    return encodeQrSvg(pairData.value.qr_payload);
  } catch {
    return null;
  }
});

const pairDeepLink = computed(() => {
  const payload = pairData.value?.qr_payload;
  return payload && payload.startsWith('marquee-pair://') ? payload : null;
});

const remainingSecs = computed(() => {
  if (!pairData.value) return 0;
  const diff = Math.floor((new Date(pairData.value.expires_at).getTime() - nowMs.value) / 1000);
  return Math.max(0, diff);
});

const remainingLabel = computed(() => {
  const s = remainingSecs.value;
  const mins = Math.floor(s / 60);
  const secs = s % 60;
  return `${mins}:${String(secs).padStart(2, '0')}`;
});

async function generatePairCode(): Promise<void> {
  loadingQr.value = true;
  qrError.value = '';
  copied.value = false;
  try {
    pairData.value = await createDevicePair();
    nowMs.value = Date.now();
  } catch (err) {
    qrError.value =
      err instanceof ApiClientError ? err.message : 'Unable to create pairing code.';
  } finally {
    loadingQr.value = false;
  }
}

async function copyCode(): Promise<void> {
  if (!pairData.value?.code) return;
  try {
    await navigator.clipboard.writeText(pairData.value.code);
    copied.value = true;
    if (copyTimer) clearTimeout(copyTimer);
    copyTimer = setTimeout(() => {
      copied.value = false;
    }, 2000);
  } catch {
    copied.value = false;
  }
}

async function submitCodeDecision(approve: boolean): Promise<void> {
  const trimmed = userCode.value.trim();
  if (!trimmed) {
    codeError.value = 'Enter the 6-character code displayed on your mobile device.';
    return;
  }
  busyCode.value = true;
  codeError.value = '';
  codeFeedback.value = '';
  try {
    await approveDeviceCode(trimmed, approve);
    const msg = approve ? 'Mobile device approved.' : 'Mobile device request declined.';
    userCode.value = '';
    codeFeedback.value = msg;
    emit('paired', msg);
  } catch (err) {
    codeError.value =
      err instanceof ApiClientError ? err.message : 'Unable to update pairing code.';
  } finally {
    busyCode.value = false;
  }
}

watch(
  () => props.open,
  (isOpen) => {
    if (isOpen) {
      activeTab.value = 'qr';
      codeError.value = '';
      codeFeedback.value = '';
      userCode.value = '';
      if (!ticker) {
        ticker = setInterval(() => {
          nowMs.value = Date.now();
        }, 1000);
      }
      void generatePairCode();
    } else {
      clearTimers();
      pairData.value = null;
    }
  },
  { immediate: true },
);

onUnmounted(() => {
  clearTimers();
});
</script>

<template>
  <ArchitecturalModal
    :open="open"
    title="Pair Mobile Device"
    subtitle="Connect the Marquee iOS or Android app directly to this account."
    size="sm"
    :busy="busyCode"
    @close="emit('close')"
  >
    <div class="space-y-4">
      <div role="tablist" aria-label="Pairing method" class="grid grid-cols-2 gap-1 rounded-ui border border-border bg-bg p-1">
        <button
          role="tab"
          :aria-selected="activeTab === 'qr'"
          type="button"
          class="inline-flex h-9 items-center justify-center gap-1.5 rounded-ui text-xs font-medium transition-colors cursor-pointer"
          :class="activeTab === 'qr' ? 'bg-card text-fg border border-border' : 'text-muted hover:text-fg'"
          @click="activeTab = 'qr'"
        >
          <QrCode class="h-3.5 w-3.5" />
          Scan QR Code
        </button>
        <button
          role="tab"
          :aria-selected="activeTab === 'code'"
          type="button"
          class="inline-flex h-9 items-center justify-center gap-1.5 rounded-ui text-xs font-medium transition-colors cursor-pointer"
          :class="activeTab === 'code' ? 'bg-card text-fg border border-border' : 'text-muted hover:text-fg'"
          @click="activeTab = 'code'"
        >
          <Smartphone class="h-3.5 w-3.5" />
          Enter Code
        </button>
      </div>

      <div v-if="activeTab === 'qr'" class="space-y-3">
        <div
          v-if="qrError"
          role="alert"
          class="border border-err/50 bg-err-soft px-3 py-2 text-xs text-err rounded-ui"
        >
          {{ qrError }}
        </div>

        <div v-if="loadingQr" class="flex h-56 items-center justify-center text-xs text-muted">
          Generating pairing code...
        </div>

        <div v-else-if="pairData" class="flex flex-col items-center gap-3">
          <div v-if="qrSvg" class="rounded-lg border border-border bg-white p-3">
            <svg
              :viewBox="`0 0 ${qrSvg.size} ${qrSvg.size}`"
              class="h-44 w-44 sm:h-48 sm:w-48"
              role="img"
              aria-label="Mobile device pairing QR code"
              shape-rendering="crispEdges"
            >
              <rect width="100%" height="100%" fill="#ffffff" />
              <path :d="qrSvg.path" fill="#09090b" />
            </svg>
          </div>
          <p
            v-else
            class="w-full rounded-ui border border-border bg-bg px-3 py-2 text-center text-xs text-muted"
          >
            Server URL is too long for a QR code — enter the pairing code below manually.
          </p>

          <div class="flex flex-wrap items-center justify-center gap-2">
            <span class="rounded-ui border border-border bg-bg px-3 py-1.5 font-mono text-base font-semibold tracking-widest text-fg">
              {{ pairData.code }}
            </span>
            <button
              type="button"
              class="inline-flex h-9 items-center gap-1 rounded-ui border border-border bg-card px-2.5 text-xs text-fg hover:border-border-strong cursor-pointer"
              @click="copyCode"
            >
              <Check v-if="copied" class="h-3.5 w-3.5 text-ok" />
              <Copy v-else class="h-3.5 w-3.5 text-muted" />
              <span>{{ copied ? 'Copied' : 'Copy' }}</span>
            </button>
          </div>

          <a
            v-if="pairDeepLink && remainingSecs > 0"
            :href="pairDeepLink"
            class="btn btn-primary btn-sm inline-flex items-center gap-1.5"
          >
            <Smartphone class="h-3.5 w-3.5" />
            <span>Open in Marquee App</span>
          </a>

          <p class="text-center font-mono text-[11px] text-muted tabular-nums">
            <span v-if="remainingSecs > 0">Expires in {{ remainingLabel }} · Single-use code</span>
            <span v-else class="text-err">Code expired — generate a new one</span>
          </p>
        </div>

        <div class="flex justify-center pt-1">
          <button
            type="button"
            class="btn btn-sm"
            :disabled="loadingQr"
            @click="generatePairCode"
          >
            <RefreshCw class="h-3.5 w-3.5" :class="{ 'animate-spin': loadingQr }" />
            <span>Regenerate Code</span>
          </button>
        </div>
      </div>

      <div v-else class="space-y-3">
        <p class="text-xs text-muted">
          Enter the 6-character code displayed on your phone to authorize it on this account.
        </p>
        <div
          v-if="codeError"
          role="alert"
          class="border border-err/50 bg-err-soft px-3 py-2 text-xs text-err rounded-ui"
        >
          {{ codeError }}
        </div>
        <div
          v-if="codeFeedback"
          role="status"
          class="border border-ok/40 bg-ok-soft px-3 py-2 text-xs text-ok rounded-ui"
        >
          {{ codeFeedback }}
        </div>
        <label class="block space-y-1.5">
          <span class="font-mono text-[10px] uppercase tracking-wider text-muted">Device Code</span>
          <input
            v-model="userCode"
            type="text"
            maxlength="12"
            autocomplete="off"
            placeholder="ABC-123"
            class="h-10 w-full rounded-ui border border-border bg-bg px-3 font-mono text-base sm:text-sm uppercase tracking-widest text-fg focus:border-accent focus:outline-none"
          />
        </label>
        <div class="flex flex-wrap justify-end gap-2 pt-1">
          <button
            type="button"
            class="btn btn-sm text-err inline-flex items-center gap-1.5"
            :disabled="busyCode"
            @click="submitCodeDecision(false)"
          >
            <Loader2 v-if="busyCode" class="h-3.5 w-3.5 animate-spin" />
            Decline
          </button>
          <button
            type="button"
            class="btn btn-sm btn-primary inline-flex items-center gap-1.5"
            :disabled="busyCode"
            @click="submitCodeDecision(true)"
          >
            <Loader2 v-if="busyCode" class="h-3.5 w-3.5 animate-spin" />
            Approve Device
          </button>
        </div>
      </div>
    </div>

    <template #footer>
      <div class="flex justify-end">
        <button type="button" class="btn btn-sm" @click="emit('close')">Done</button>
      </div>
    </template>
  </ArchitecturalModal>
</template>
