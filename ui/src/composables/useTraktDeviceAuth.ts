/**
 * Reusable Trakt OAuth 2.0 Device Code flow composable (`beginAuth`, `stopPolling`, `copyCode`).
 *
 * Shared by `TraktImportListFields.vue` (admin import list OAuth) and
 * `TraktWatchlistAccountCard.vue` (self-service account watchlist linking) so polling deadlines,
 * `slow_down` backoff, stale-session guards, clipboard feedback, and `onBeforeUnmount` cleanup
 * live in one place.
 */
import { onBeforeUnmount, ref } from 'vue';
import { errorMessage } from '@/lib/api';
import { copyToClipboard } from '@/lib/clipboard';
import { isSafeHttpUrl } from '@/lib/navigation';

export interface TraktDeviceAuthStartResult {
  poll_id: string;
  user_code: string;
  verification_url: string;
  expires_in: number;
  interval: number;
}

export type TraktDevicePollOutcome =
  | { status: 'complete' }
  | { status: 'pending' }
  | { status: 'slow_down' }
  | { status: 'expired' }
  | { status: 'denied' };

export interface UseTraktDeviceAuthOptions {
  start: () => Promise<TraktDeviceAuthStartResult>;
  poll: (pollId: string) => Promise<TraktDevicePollOutcome>;
  onError: (message: string) => void;
  startErrorFallback: string;
  pollErrorFallback: string;
}

export function useTraktDeviceAuth(options: UseTraktDeviceAuthOptions) {
  const deviceAuth = ref<TraktDeviceAuthStartResult | null>(null);
  const polling = ref(false);
  const copied = ref(false);

  let pollTimer: ReturnType<typeof setTimeout> | null = null;
  let copiedTimer: ReturnType<typeof setTimeout> | null = null;
  let pollInFlight = false;
  let pollDeadline = 0;
  let pollSessionId = 0;

  function stopPolling(): void {
    pollSessionId += 1;
    if (pollTimer) {
      clearTimeout(pollTimer);
      pollTimer = null;
    }
    polling.value = false;
    pollInFlight = false;
    deviceAuth.value = null;
  }

  onBeforeUnmount(() => {
    stopPolling();
    if (copiedTimer) {
      clearTimeout(copiedTimer);
      copiedTimer = null;
    }
  });

  async function copyCode(): Promise<void> {
    const code = deviceAuth.value?.user_code;
    if (!code) return;
    const ok = await copyToClipboard(code);
    if (!ok) return;
    copied.value = true;
    if (copiedTimer) clearTimeout(copiedTimer);
    copiedTimer = setTimeout(() => {
      copied.value = false;
      copiedTimer = null;
    }, 2000);
  }

  function scheduleNextPoll(sessionId: number, pollId: string, delayMs: number): void {
    if (sessionId !== pollSessionId || !polling.value) return;
    pollTimer = setTimeout(() => {
      void pollOnce(sessionId, pollId, delayMs);
    }, delayMs);
  }

  async function pollOnce(sessionId: number, pollId: string, intervalMs: number): Promise<void> {
    if (sessionId !== pollSessionId || !polling.value || pollInFlight) return;
    if (Date.now() >= pollDeadline) {
      stopPolling();
      options.onError('Trakt activation code expired. Please try again.');
      return;
    }
    pollInFlight = true;
    try {
      const outcome = await options.poll(pollId);
      if (sessionId !== pollSessionId || !polling.value) return;
      if (outcome.status === 'complete') {
        stopPolling();
        return;
      }
      if (outcome.status === 'expired') {
        stopPolling();
        options.onError('Trakt activation code expired. Please try again.');
        return;
      }
      if (outcome.status === 'denied') {
        stopPolling();
        options.onError('Trakt authorization was denied.');
        return;
      }
      const nextDelay =
        outcome.status === 'slow_down' ? Math.min(intervalMs + 3000, 15_000) : intervalMs;
      scheduleNextPoll(sessionId, pollId, nextDelay);
    } catch (err) {
      if (sessionId !== pollSessionId) return;
      stopPolling();
      options.onError(errorMessage(err, options.pollErrorFallback));
    } finally {
      if (sessionId === pollSessionId) {
        pollInFlight = false;
      }
    }
  }

  async function beginAuth(): Promise<void> {
    stopPolling();
    const sessionId = pollSessionId;
    polling.value = true;
    try {
      const started = await options.start();
      if (sessionId !== pollSessionId || !polling.value) return;
      if (!isSafeHttpUrl(started.verification_url)) {
        throw new Error('Server returned an invalid Trakt verification URL.');
      }
      deviceAuth.value = started;
      pollDeadline = Date.now() + Math.min(started.expires_in, 600) * 1000;
      const intervalMs = Math.max(started.interval, 3) * 1000;
      scheduleNextPoll(sessionId, started.poll_id, intervalMs);
    } catch (err) {
      if (sessionId !== pollSessionId) return;
      stopPolling();
      options.onError(errorMessage(err, options.startErrorFallback));
    }
  }

  return {
    deviceAuth,
    polling,
    copied,
    beginAuth,
    stopPolling,
    copyCode,
  };
}
