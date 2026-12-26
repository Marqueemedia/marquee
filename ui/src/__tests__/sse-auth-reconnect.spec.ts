/**
 * Regression tests for SSE auth recovery, disabled-account `403` handling, permission downgrade
 * sync, and narrow SSE permission eligibility in `shell.ts` (H-12, M-5).
 */
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { createPinia, setActivePinia } from 'pinia';
import { ApiClientError } from '@/lib/api';
import { useAuthStore } from '@/stores/auth';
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
});
