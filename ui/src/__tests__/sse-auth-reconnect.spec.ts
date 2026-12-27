/**
 * Regression tests for SSE auth recovery, disabled-account `403` handling, permission downgrade
 * sync, and narrow SSE permission eligibility in `shell.ts` (H-12, M-5).
 */
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { createPinia, setActivePinia } from 'pinia';
import { ApiClientError } from '@/lib/api';
import { useAuthStore } from '@/stores/auth';
import { useJobsStore } from '@/stores/jobs';
import { useShellStore } from '@/stores/shell';

const getCurrentUserMock = vi.fn();
vi.mock('@/api/auth', async () => {
  const actual = await vi.importActual<typeof import('@/api/auth')>('@/api/auth');
  return {
    ...actual,
    getCurrentUser: (...args: unknown[]) => getCurrentUserMock(...args),
  };
});

class MockEventSource {
  static readonly CONNECTING = 0;
  static readonly OPEN = 1;
  static readonly CLOSED = 2;
  static instances: MockEventSource[] = [];

  url: string;
  readyState = MockEventSource.CONNECTING;
  onerror: ((ev: Event) => void) | null = null;
  onopen: ((ev: Event) => void) | null = null;
  closed = false;

  constructor(url: string) {
    this.url = url;
    MockEventSource.instances.push(this);
  }

  addEventListener(): void {}
  close(): void {
    this.closed = true;
    this.readyState = MockEventSource.CLOSED;
  }
}

describe('shell store SSE error recovery and eligibility', () => {
  const originalEventSource = globalThis.EventSource;

  beforeEach(() => {
    vi.useFakeTimers();
    setActivePinia(createPinia());
    MockEventSource.instances = [];
    getCurrentUserMock.mockReset();
    (globalThis as unknown as { EventSource: typeof EventSource }).EventSource =
      MockEventSource as unknown as typeof EventSource;
  });

  afterEach(() => {
    vi.useRealTimers();
    (globalThis as unknown as { EventSource: typeof EventSource }).EventSource =
      originalEventSource;
  });

  it('terminates session and stops reconnecting when /auth/me returns 403', async () => {
    const auth = useAuthStore();
    auth.principal = {
      user_id: 'u-1',
      username: 'alice',
      email: 'alice@example.com',
      roles: ['Viewer'],
      permissions: ['library.view'],
      read_only_mode: false,
    };
    const shell = useShellStore();
    shell.connectSse();
    expect(MockEventSource.instances).toHaveLength(1);

    getCurrentUserMock.mockRejectedValueOnce(new ApiClientError(403, 'account disabled'));
    const es = MockEventSource.instances[0]!;
    es.readyState = MockEventSource.CLOSED;
    es.onerror?.(new Event('error'));
    await vi.runAllTimersAsync();

    expect(auth.isAuthenticated).toBe(false);
    expect(MockEventSource.instances).toHaveLength(1);
  });

  it('syncs downgraded principal and does not reconnect when SSE permissions are revoked', async () => {
    const auth = useAuthStore();
    auth.principal = {
      user_id: 'u-2',
      username: 'bob',
      email: 'bob@example.com',
      roles: ['Viewer'],
      permissions: ['library.view'],
      read_only_mode: false,
    };
    const shell = useShellStore();
    shell.connectSse();
    expect(MockEventSource.instances).toHaveLength(1);

    getCurrentUserMock.mockResolvedValueOnce({
      user_id: 'u-2',
      username: 'bob',
      email: 'bob@example.com',
      roles: [],
      permissions: [],
      read_only_mode: false,
    });
    const es = MockEventSource.instances[0]!;
    es.readyState = MockEventSource.CLOSED;
    es.onerror?.(new Event('error'));
    await vi.runAllTimersAsync();

    expect(auth.isAuthenticated).toBe(true);
    expect(auth.principal?.permissions).toEqual([]);
    expect(MockEventSource.instances).toHaveLength(1);
  });

  it.each(['queue.view', 'system.settings', 'lists.personal'])(
    'allows SSE connection for narrow %s permission',
    (perm) => {
      const auth = useAuthStore();
      auth.principal = {
        user_id: `u-${perm}`,
        username: 'narrow',
        email: 'narrow@example.com',
        roles: [],
        permissions: [perm],
        read_only_mode: false,
      };
      const shell = useShellStore();
      shell.connectSse();
      expect(MockEventSource.instances).toHaveLength(1);
      shell.teardownShellTelemetry();
    },
  );

  it('hydrates running jobs on initial SSE open for system.settings principals', () => {
    const auth = useAuthStore();
    auth.principal = {
      user_id: 'u-admin',
      username: 'admin',
      email: 'admin@example.com',
      roles: ['Admin'],
      permissions: ['system.settings'],
      read_only_mode: false,
    };
    const jobs = useJobsStore();
    const hydrateSpy = vi.spyOn(jobs, 'hydrateRunning').mockResolvedValue(undefined);

    const shell = useShellStore();
    shell.connectSse();
    expect(MockEventSource.instances).toHaveLength(1);
    MockEventSource.instances[0]!.onopen?.(new Event('open'));

    expect(hydrateSpy).toHaveBeenCalledTimes(1);
    shell.teardownShellTelemetry();
  });

  it('aborts in-flight /auth/me verification on disconnectSse so stale errors cannot expire a new session', async () => {
    const auth = useAuthStore();
    auth.principal = {
      user_id: 'u-old',
      username: 'old-user',
      email: 'old@example.com',
      roles: ['Viewer'],
      permissions: ['library.view'],
      read_only_mode: false,
    };
    let capturedSignal: AbortSignal | undefined;
    let rejectOld!: (err: unknown) => void;
    getCurrentUserMock.mockImplementationOnce((signal?: AbortSignal) => {
      capturedSignal = signal;
      return new Promise((_resolve, reject) => {
        rejectOld = reject;
      });
    });

    const shell = useShellStore();
    shell.connectSse();
    const es = MockEventSource.instances[0]!;
    es.readyState = MockEventSource.CLOSED;
    es.onerror?.(new Event('error'));
    expect(getCurrentUserMock).toHaveBeenCalledTimes(1);

    shell.disconnectSse();
    expect(capturedSignal?.aborted).toBe(true);

    // Adopt a fresh session and settle the stale verification with 401
    auth.adoptPrincipal({
      user_id: 'u-new',
      username: 'new-user',
      email: 'new@example.com',
      roles: ['Admin'],
      permissions: ['system.settings'],
      read_only_mode: false,
    });
    rejectOld(new ApiClientError(401, 'stale unauthorized'));
    await vi.runAllTimersAsync();

    expect(auth.isAuthenticated).toBe(true);
    expect(auth.principal?.user_id).toBe('u-new');
    shell.teardownShellTelemetry();
  });
});
