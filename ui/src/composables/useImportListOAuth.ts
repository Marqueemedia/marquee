/**
 * Reusable composable for unified 1-click Import List OAuth flows (`browser_redirect` and
 * `device_code` / PIN) via `/api/v1/import-lists/providers/{provider}/oauth/{start,poll}`.
 *
 * Keeps polling timers, copy-to-clipboard state, and unmount/provider-switch cleanup self-contained
 * so `OAuthConnectCard.vue` and provider field cards stay declarative.
 */
import { onBeforeUnmount, ref, watch, type Ref } from 'vue';
import { pollAccountListOAuth, startAccountListOAuth } from '@/api/accountLists';
import {
  pollProviderImportListOAuth,
  startProviderImportListOAuth,
  type ImportListOAuthStartResponse,
  type ImportListProviderType,
} from '@/api/importLists';
import { errorMessage } from '@/lib/api';
import { copyToClipboard } from '@/lib/clipboard';
import { isSafeHttpUrl } from '@/lib/navigation';

export interface OAuthAuthorizedPayload {
  grantId: string | null;
  accountId: string | null;
  username: string | null;
  persisted: boolean;
}

const MAX_POLL_WINDOW_MS = 600_000;

export function useImportListOAuth(options: {
  provider: Ref<ImportListProviderType>;
  savedListId: Ref<string | null | undefined>;
  scope?: Ref<'admin' | 'account' | undefined>;
  onAuthorized: (payload: OAuthAuthorizedPayload) => void;
  onError?: (message: string) => void;
}) {
  const starting = ref(false);
  const polling = ref(false);
  const copied = ref(false);
  const statusText = ref('');
  const localError = ref('');
  const session = ref<ImportListOAuthStartResponse | null>(null);

  let pollTimer: ReturnType<typeof setTimeout> | null = null;
  let copyTimer: ReturnType<typeof setTimeout> | null = null;
  let pollDeadline = 0;
  let activeRun = 0;

  function clearTimer(): void {
    if (pollTimer !== null) {
      clearTimeout(pollTimer);
      pollTimer = null;
    }
  }

  function clearCopyTimer(): void {
    if (copyTimer !== null) {
      clearTimeout(copyTimer);
      copyTimer = null;
    }
  }

  function cancel(): void {
    activeRun += 1;
    clearTimer();
    clearCopyTimer();
    pollDeadline = 0;
    copied.value = false;
    starting.value = false;
    polling.value = false;
    session.value = null;
    statusText.value = '';
    localError.value = '';
  }

  async function copyCode(): Promise<void> {
    const code = session.value?.user_code;
    if (!code) return;
    const ok = await copyToClipboard(code);
    if (!ok) return;
    copied.value = true;
    clearCopyTimer();
    copyTimer = setTimeout(() => {
      copyTimer = null;
      copied.value = false;
    }, 2000);
  }

  function openAuthUrl(): void {
    const target = session.value?.authorize_url || session.value?.verification_url;
    if (!target || !isSafeHttpUrl(target) || typeof window === 'undefined') return;
    window.open(target, '_blank', 'noopener,noreferrer');
  }

  async function pollOnce(runId: number, pollId: string, intervalSec: number): Promise<void> {
    if (runId !== activeRun) return;
    if (pollDeadline > 0 && Date.now() >= pollDeadline) {
      clearTimer();
      polling.value = false;
      session.value = null;
      const msg = 'Authorization session expired. Click Sign in to start a new one.';
      localError.value = msg;
      options.onError?.(msg);
      return;
    }
    try {
      const res =
        options.scope?.value === 'account'
          ? await pollAccountListOAuth(
              options.provider.value,
              pollId,
              options.savedListId.value ?? null,
            )
          : await pollProviderImportListOAuth(
              options.provider.value,
              pollId,
              options.savedListId.value ?? null,
            );
      if (runId !== activeRun) return;

      if (res.status === 'authorized') {
        clearTimer();
        polling.value = false;
        session.value = null;
        statusText.value = '';
        options.onAuthorized({
          grantId: res.grant_id ?? null,
          accountId: res.account_id ?? null,
          username: res.username ?? null,
          persisted: Boolean(options.savedListId.value && !res.grant_id),
        });
        return;
      }

      if (res.status === 'expired' || res.status === 'denied') {
        clearTimer();
        polling.value = false;
        session.value = null;
        const msg =
          res.status === 'denied'
            ? 'Authorization was denied. Click Sign in to try again.'
            : 'Authorization session expired. Click Sign in to start a new one.';
        localError.value = msg;
        options.onError?.(msg);
        return;
      }

      const nextInterval = res.status === 'slow_down' ? intervalSec + 3 : intervalSec;
      pollTimer = setTimeout(() => {
        void pollOnce(runId, pollId, nextInterval);
      }, Math.max(2, nextInterval) * 1000);
    } catch (err) {
      if (runId !== activeRun) return;
      clearTimer();
      polling.value = false;
      session.value = null;
      const msg = errorMessage(err, 'OAuth polling failed.');
      localError.value = msg;
      options.onError?.(msg);
    }
  }

  async function start(): Promise<void> {
    cancel();
    const runId = ++activeRun;
    starting.value = true;
    localError.value = '';
    statusText.value = '';
    try {
      const started =
        options.scope?.value === 'account'
          ? await startAccountListOAuth(options.provider.value)
          : await startProviderImportListOAuth(options.provider.value);
      if (runId !== activeRun) return;
      if (started.authorize_url && !isSafeHttpUrl(started.authorize_url)) {
        const msg = 'Provider returned an unsafe authorization URL.';
        localError.value = msg;
        options.onError?.(msg);
        return;
      }
      if (started.verification_url && !isSafeHttpUrl(started.verification_url)) {
        const msg = 'Provider returned an unsafe verification URL.';
        localError.value = msg;
        options.onError?.(msg);
        return;
      }
      session.value = started;
      polling.value = true;
      const ttlMs = Math.min(
        MAX_POLL_WINDOW_MS,
        Math.max(30, Number(started.expires_in) || 300) * 1000,
      );
      pollDeadline = Date.now() + ttlMs;
      statusText.value =
        started.flow_type === 'device_code'
          ? 'Enter the code on the activation page to authorize Marquee…'
          : 'Complete authorization in the opened browser tab…';

      // Auto-open browser redirect / complete verification URLs for 1-click UX.
      if (started.authorize_url && typeof window !== 'undefined') {
        window.open(started.authorize_url, '_blank', 'noopener,noreferrer');
      }

      const intervalSec = Math.max(2, Number(started.interval) || 3);
      pollTimer = setTimeout(() => {
        void pollOnce(runId, started.poll_id, intervalSec);
      }, intervalSec * 1000);
    } catch (err) {
      if (runId !== activeRun) return;
      const msg = errorMessage(err, 'Could not start OAuth sign-in.');
      localError.value = msg;
      options.onError?.(msg);
    } finally {
      if (runId === activeRun) {
        starting.value = false;
      }
    }
  }

  watch(options.provider, () => {
    cancel();
  });

  onBeforeUnmount(() => {
    cancel();
  });

  return {
    starting,
    polling,
    copied,
    statusText,
    localError,
    session,
    start,
    cancel,
    copyCode,
    openAuthUrl,
  };
}
