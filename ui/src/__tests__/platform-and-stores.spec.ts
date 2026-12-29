import { describe, expect, it, vi, beforeEach, afterEach } from 'vitest';
import { effectScope, ref } from 'vue';
import { createPinia, setActivePinia } from 'pinia';
import { ApiClientError, apiFetch, errorMessage } from '@/lib/api';
import { createAppRouter } from '@/router';
import { useAuthStore } from '@/stores/auth';
import {
  firstAccessibleSettingsPath,
  isSafeHttpUrl,
  sanitizeRedirectPath,
} from '@/lib/navigation';
import {
  parseLookupInput,
  resolvePublicOrigin,
  toFiniteInt,
  toFiniteNumber,
  toNullableFiniteInt,
} from '@/lib/formUtils';
import { useOverlayStack } from '@/composables/useOverlayStack';
import { useDashboardStore } from '@/stores/dashboard';
import { usePreferencesStore } from '@/stores/preferences';
import { isQuietCompletionJobKind, useJobsStore } from '@/stores/jobs';
import { useShellStore } from '@/stores/shell';
import { useToastStore } from '@/stores/toasts';

describe('navigation security & RBAC helpers', () => {
  it('sanitizes post-login redirect paths strictly to in-app relative routes', () => {
    expect(sanitizeRedirectPath('/library/1?q=dune')).toBe('/library/1?q=dune');
    expect(sanitizeRedirectPath('/media/42#files')).toBe('/media/42#files');
    expect(sanitizeRedirectPath('//evil.com/phish')).toBe('/');
    expect(sanitizeRedirectPath('https://evil.com')).toBe('/');
    expect(sanitizeRedirectPath('/\\evil.com')).toBe('/');
    expect(sanitizeRedirectPath('/login?redirect=/')).toBe('/');
    expect(sanitizeRedirectPath('/LOGIN/?redirect=/')).toBe('/');
    expect(sanitizeRedirectPath('/setup?wizard=1')).toBe('/');
    expect(sanitizeRedirectPath('/SETUP/')).toBe('/');
    expect(sanitizeRedirectPath('/auth/oidc/callback?code=1')).toBe('/');
    expect(sanitizeRedirectPath('/AUTH/oidc/callback/')).toBe('/');
    expect(sanitizeRedirectPath('/library/1\nSet-Cookie: a=b')).toBe('/');
    expect(sanitizeRedirectPath(null)).toBe('/');
  });

  it('validates external auth URLs to http/https schemes only', () => {
    expect(isSafeHttpUrl('https://app.plex.tv/auth#?clientID=1')).toBe(true);
    expect(isSafeHttpUrl('http://192.168.1.5:8096/auth')).toBe(true);
    expect(isSafeHttpUrl('javascript:alert(1)')).toBe(false);
    expect(isSafeHttpUrl('data:text/html,<script>alert(1)</script>')).toBe(false);
    expect(isSafeHttpUrl('/relative/path')).toBe(false);
    expect(isSafeHttpUrl('')).toBe(false);
  });

  it('selects the remembered or first accessible settings path for RBAC roles', () => {
    const permSet = (perms: string[]) => (required: string[]) =>
      required.length === 0 || required.some((r) => perms.includes(r));

    expect(firstAccessibleSettingsPath(permSet(['system.settings']))).toBe('/settings/libraries');
    expect(firstAccessibleSettingsPath(permSet(['library.manage']))).toBe('/settings/libraries');
    expect(firstAccessibleSettingsPath(permSet(['system.users']))).toBe('/settings/users');
    expect(firstAccessibleSettingsPath(permSet(['requests.manage']))).toBe('/settings/users');
    expect(firstAccessibleSettingsPath(permSet(['system.audit']))).toBe('/settings/system');
    expect(firstAccessibleSettingsPath(permSet(['library.view']))).toBeNull();
    expect(
      firstAccessibleSettingsPath(permSet(['library.view']), '/account/appearance'),
    ).toBeNull();

    // Honors remembered settings route when permitted, falls back when unauthorized or unknown
    expect(
      firstAccessibleSettingsPath(permSet(['system.settings']), '/settings/indexers'),
    ).toBe('/settings/indexers');
    expect(
      firstAccessibleSettingsPath(permSet(['library.manage']), '/settings/indexers'),
    ).toBe('/settings/libraries');
    expect(
      firstAccessibleSettingsPath(permSet(['system.settings']), '/settings/does-not-exist'),
    ).toBe('/settings/libraries');
  });

  it('redirects retired /settings/* routes to their new canonical tab locations', async () => {
    setActivePinia(createPinia());
    const auth = useAuthStore();
    auth.ready = true;
    auth.initialized = true;
    auth.principal = {
      user_id: 'u1',
      username: 'admin',
      email: null,
      roles: ['Admin'],
      permissions: ['system.settings', 'library.manage', 'system.users', 'system.audit'],
      read_only_mode: false,
      recycle_bin_path: null,
    };

    const router = createAppRouter();
    await router.push('/settings/tags');
    expect(router.currentRoute.value.fullPath).toBe('/settings/libraries?tab=tags');

    await router.push('/settings/iam?tab=roles');
    expect(router.currentRoute.value.fullPath).toBe('/settings/users?tab=roles');

    await router.push('/settings/requests?tab=defaults');
    expect(router.currentRoute.value.fullPath).toBe('/settings/users?tab=defaults');

    await router.push('/settings/security');
    expect(router.currentRoute.value.fullPath).toBe('/settings/integrations?tab=keys');

    await router.push('/settings/security?tab=audit');
    expect(router.currentRoute.value.fullPath).toBe('/settings/system?tab=audit');

    // Audit-only principal redirects /settings/security directly to System Audit Log
    auth.principal = {
      user_id: 'u2',
      username: 'auditor',
      email: null,
      roles: ['Auditor'],
      permissions: ['system.audit'],
      read_only_mode: false,
      recycle_bin_path: null,
    };
    await router.push('/settings/security');
    expect(router.currentRoute.value.fullPath).toBe('/settings/system?tab=audit');
  });
});

describe('apiFetch non-JSON guard and abort errors', () => {
  const originalFetch = globalThis.fetch;

  afterEach(() => {
    globalThis.fetch = originalFetch;
  });

  it('rejects 200 text/html proxy pages when JSON is expected', async () => {
    globalThis.fetch = vi.fn().mockResolvedValue(
      new Response('<html><body>SSO Login</body></html>', {
        status: 200,
        headers: { 'content-type': 'text/html; charset=utf-8' },
      }),
    );

    await expect(apiFetch('/api/v1/auth/status')).rejects.toMatchObject({
      status: 200,
      code: 'invalid_response',
    });
  });

  it('distinguishes TimeoutError from caller AbortError in errorMessage', () => {
    expect(errorMessage(new DOMException('Request timed out', 'TimeoutError'))).toBe(
      'Request timed out',
    );
    expect(errorMessage(new DOMException('Aborted', 'AbortError'))).toBe('Request cancelled');
    expect(errorMessage(new ApiClientError(422, 'Invalid input'))).toBe('Invalid input');
  });
});

describe('useOverlayStack coordination', () => {
  it('dispatches Escape only to the top-most overlay and ref-counts scroll lock', () => {
    const scope = effectScope();
    const parentOpen = ref(true);
    const childOpen = ref(false);
    const parentEsc = vi.fn();
    const childEsc = vi.fn();

    scope.run(() => {
      useOverlayStack(parentOpen, { lockScroll: true, onEscape: parentEsc });
      useOverlayStack(childOpen, { lockScroll: true, onEscape: childEsc });
    });

    expect(document.body.style.overflow).toBe('hidden');

    childOpen.value = true;
    window.dispatchEvent(new KeyboardEvent('keydown', { key: 'Escape' }));
    expect(childEsc).toHaveBeenCalledTimes(1);
    expect(parentEsc).toHaveBeenCalledTimes(0);

    // Closing child keeps scroll locked while parent remains open
    childOpen.value = false;
    expect(document.body.style.overflow).toBe('hidden');

    window.dispatchEvent(new KeyboardEvent('keydown', { key: 'Escape' }));
    expect(parentEsc).toHaveBeenCalledTimes(1);

    scope.stop();
    expect(document.body.style.overflow).toBe('');
  });
});

describe('preferences & dashboard store isolation', () => {
  const originalFetch = globalThis.fetch;

  beforeEach(() => {
    setActivePinia(createPinia());
    localStorage.clear();
  });

  afterEach(() => {
    globalThis.fetch = originalFetch;
  });

  it('dashboard.reset clears persisted layout and restores defaults', () => {
    const dashboard = useDashboardStore();
    dashboard.applyPreset('focused');
    dashboard.dismissChecklist();
    expect(dashboard.preset).toBe('focused');
    expect(dashboard.checklistDismissed).toBe(true);
    expect(localStorage.getItem('marquee.dashboard.v1')).not.toBeNull();

    dashboard.reset();
    expect(dashboard.preset).toBe('balanced');
    expect(dashboard.checklistDismissed).toBe(false);
    expect(localStorage.getItem('marquee.dashboard.v1')).toBeNull();
  });

  it('preferences.setSection serializes overlapping immediate PUTs', async () => {
    const bodies: unknown[] = [];
    let releaseFirst!: () => void;
    const firstGate = new Promise<void>((r) => {
      releaseFirst = r;
    });

    globalThis.fetch = vi.fn().mockImplementation(async (_url: string, init?: RequestInit) => {
      const parsed = init?.body ? JSON.parse(String(init.body)) : {};
      bodies.push(parsed);
      if (bodies.length === 1) {
        await firstGate;
      }
      return new Response(JSON.stringify(parsed), {
        status: 200,
        headers: { 'content-type': 'application/json' },
      });
    });

    const prefs = usePreferencesStore();
    prefs.loaded = true;
    const p1 = prefs.setSection('a', 1, true);
    const p2 = prefs.setSection('b', 2, true);
    expect(bodies).toHaveLength(1);
    releaseFirst();
    const [r1, r2] = await Promise.all([p1, p2]);
    expect(r1).toBe(true);
    expect(r2).toBe(true);
    expect(bodies).toHaveLength(2);
    expect(bodies[1]).toEqual({ a: 1, b: 2 });
  });
});

describe('formUtils helpers', () => {
  it('normalizes finite ints, nullable ints, and numbers with clamping', () => {
    expect(toFiniteInt('42', 0, { min: 1, max: 100 })).toBe(42);
    expect(toFiniteInt('', 7, { min: 1, max: 100 })).toBe(7);
    expect(toFiniteInt(NaN, 10, { min: 0 })).toBe(10);
    expect(toFiniteInt(-5, 10, { min: 0, max: 50 })).toBe(0);
    expect(toFiniteInt(999, 10, { min: 0, max: 50 })).toBe(50);

    expect(toNullableFiniteInt('', { min: 0 })).toBeNull();
    expect(toNullableFiniteInt(null, { min: 0 })).toBeNull();
    expect(toNullableFiniteInt('12.8', { min: 0, max: 10 })).toBe(10);
    expect(toNullableFiniteInt('8', { min: 0, max: 10 })).toBe(8);

    expect(toFiniteNumber('1.5', 0, { min: 0, max: 5 })).toBe(1.5);
    expect(toFiniteNumber('invalid', 2.5, { min: 0 })).toBe(2.5);
  });

  it('parses tmdb:, imdb:, tt-IDs, and plain search terms', () => {
    expect(parseLookupInput('tmdb:438631')).toEqual({ tmdb_id: 438631 });
    expect(parseLookupInput('TMDB: 530915 ')).toEqual({ tmdb_id: 530915 });
    expect(parseLookupInput('tvdb:81189')).toEqual({ tvdb_id: 81189 });
    expect(parseLookupInput('TVDB: 273181 ')).toEqual({ tvdb_id: 273181 });
    expect(parseLookupInput('imdb:tt1160419')).toEqual({ imdb_id: 'tt1160419' });
    expect(parseLookupInput('tt1160419')).toEqual({ imdb_id: 'tt1160419' });
    expect(parseLookupInput('1917')).toEqual({ term: '1917' });
    expect(parseLookupInput('Dune: Part Two')).toEqual({ term: 'Dune: Part Two' });
    expect(parseLookupInput('   ')).toEqual({});
  });

  it('resolves public origin with trailing-slash trimming and safe fallback', () => {
    expect(resolvePublicOrigin('https://marquee.example.com/app///')).toBe(
      'https://marquee.example.com/app',
    );
    expect(resolvePublicOrigin('  ')).toBe(window.location.origin);
    expect(resolvePublicOrigin(null)).toBe(window.location.origin);
  });
});

describe('jobs store completion toasts', () => {
  beforeEach(() => {
    setActivePinia(createPinia());
  });

  it('suppresses success toasts for scheduled background jobs but keeps interactive completion and admin failure toasts', () => {
    expect(isQuietCompletionJobKind('completed_download_handling')).toBe(true);
    expect(isQuietCompletionJobKind('process_delayed_grabs')).toBe(true);
    expect(isQuietCompletionJobKind('rss_sync')).toBe(true);
    expect(isQuietCompletionJobKind('missing_upgrade_sweep')).toBe(true);
    expect(isQuietCompletionJobKind('health_check')).toBe(true);
    expect(isQuietCompletionJobKind('metadata_refresh')).toBe(true);
    expect(isQuietCompletionJobKind('plex_watchlist_sync')).toBe(true);
    expect(isQuietCompletionJobKind('library_scan')).toBe(false);
    expect(isQuietCompletionJobKind('organize_apply')).toBe(false);

    const shell = useShellStore();
    const handlers: Record<string, (e: never) => void> = {};
    vi.spyOn(shell, 'onEvent').mockImplementation(((name: string, handler: (e: never) => void) => {
      handlers[name] = handler;
      return () => {};
    }) as typeof shell.onEvent);
    const jobs = useJobsStore();
    const toasts = useToastStore();
    const success = vi.spyOn(toasts, 'success');
    const error = vi.spyOn(toasts, 'error');
    jobs.wire();

    const fire = (name: string, payload: Record<string, unknown>) =>
      handlers[name]!(payload as never);

    fire('job.started', { job_id: '1', kind: 'completed_download_handling', library_id: null });
    fire('job.completed', { job_id: '1', kind: 'completed_download_handling' });
    fire('job.started', { job_id: '2', kind: 'process_delayed_grabs', library_id: null });
    fire('job.completed', { job_id: '2', kind: 'process_delayed_grabs' });
    expect(success).not.toHaveBeenCalled();

    fire('job.started', { job_id: '3', kind: 'library_scan', library_id: '1' });
    fire('job.completed', { job_id: '3', kind: 'library_scan' });
    expect(success).toHaveBeenCalledTimes(1);

    fire('job.started', { job_id: '4', kind: 'completed_download_handling', library_id: null });
    fire('job.failed', { job_id: '4', kind: 'completed_download_handling', error: 'boom' });
    expect(error).toHaveBeenCalledTimes(1);
  });
});

describe('router guard case-insensitive and trailing-slash normalization', () => {
  beforeEach(() => {
    setActivePinia(createPinia());
  });

  it('matches setup and login by route name so /SETUP, /setup/, and /LOGIN/ cannot bypass guards', async () => {
    const auth = useAuthStore();
    const shell = useShellStore();
    shell.telemetryInitialized = true;
    auth.ready = true;
    auth.initialized = true;
    auth.principal = null;

    const router = createAppRouter();
    await router.push('/SETUP');
    await router.isReady();
    expect(router.currentRoute.value.name).toBe('login');

    await router.push('/setup/');
    expect(router.currentRoute.value.name).toBe('login');

    // Uninitialized instance visiting /SETUP stays on setup without infinite redirect loop.
    auth.initialized = false;
    await router.push('/SETUP');
    expect(router.currentRoute.value.name).toBe('setup');

    // Authenticated user visiting /LOGIN/ must be redirected to dashboard, not stuck on login.
    auth.initialized = true;
    auth.principal = {
      user_id: 'u-1',
      username: 'admin',
      email: null,
      roles: ['Admin'],
      permissions: ['system.settings'],
      read_only_mode: false,
      recycle_bin_path: null,
    };
    await router.push('/LOGIN/');
    expect(router.currentRoute.value.name).toBe('dashboard');
  });
});
