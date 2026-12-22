import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { flushPromises, mount } from '@vue/test-utils';
import { createPinia, setActivePinia } from 'pinia';
import { completeOidcCallback } from '@/api/auth';
import OidcCallbackView from '@/views/auth/OidcCallbackView.vue';

const mockRoute = vi.hoisted(() => ({
  query: {} as Record<string, string>,
}));
const mockRouterReplace = vi.hoisted(() => vi.fn().mockResolvedValue(undefined));

vi.mock('vue-router', () => ({
  useRoute: () => mockRoute,
  useRouter: () => ({ replace: mockRouterReplace }),
}));

describe('OIDC POST callback (Audit 07 #1)', () => {
  beforeEach(() => {
    setActivePinia(createPinia());
    mockRoute.query = {};
    mockRouterReplace.mockClear();
  });

  afterEach(() => {
    vi.restoreAllMocks();
  });

  it('sends POST /api/v1/auth/oidc/callback with JSON body and X-Requested-With header', async () => {
    const mockPrincipal = {
      user_id: '01900000-0000-7000-8000-000000000001',
      username: 'oidc-user',
      email: 'oidc@example.com',
      roles: ['Viewer'],
      permissions: ['library.view'],
      read_only_mode: false,
      recycle_bin_path: null,
    };

    const fetchSpy = vi.spyOn(globalThis, 'fetch').mockResolvedValue(
      new Response(JSON.stringify(mockPrincipal), {
        status: 200,
        headers: { 'Content-Type': 'application/json' },
      }),
    );

    const res = await completeOidcCallback('state-xyz', 'code-123');
    expect(res.username).toBe('oidc-user');
    expect(fetchSpy).toHaveBeenCalledTimes(1);

    const [url, init] = fetchSpy.mock.calls[0];
    expect(url).toBe('/api/v1/auth/oidc/callback');
    expect(init?.method).toBe('POST');
    const headers = new Headers(init?.headers);
    expect(headers.get('X-Requested-With')).toBe('Marquee');
    expect(headers.get('Content-Type')).toBe('application/json');
    expect(JSON.parse(String(init?.body))).toEqual({
      state: 'state-xyz',
      code: 'code-123',
    });
  });

  it('OidcCallbackView posts state/code and strips them from browser history', async () => {
    mockRoute.query = { state: 'st-abc', code: 'cd-999' };
    const replaceStateSpy = vi.spyOn(window.history, 'replaceState');

    const mockPrincipal = {
      user_id: '01900000-0000-7000-8000-000000000001',
      username: 'oidc-user',
      email: null,
      roles: ['Viewer'],
      permissions: ['library.view'],
      read_only_mode: false,
      recycle_bin_path: null,
    };

    const fetchSpy = vi.spyOn(globalThis, 'fetch').mockImplementation((input) => {
      const target = String(input);
      if (target.endsWith('/api/v1/auth/oidc/callback')) {
        return Promise.resolve(
          new Response(JSON.stringify(mockPrincipal), {
            status: 200,
            headers: { 'Content-Type': 'application/json' },
          }),
        );
      }
      return Promise.resolve(
        new Response(JSON.stringify({}), {
          status: 200,
          headers: { 'Content-Type': 'application/json' },
        }),
      );
    });

    mount(OidcCallbackView, {
      global: {
        stubs: { MarqueeLogo: true },
      },
    });
    await flushPromises();

    expect(replaceStateSpy).toHaveBeenCalled();
    const oidcCall = fetchSpy.mock.calls.find(([u]) =>
      String(u).endsWith('/api/v1/auth/oidc/callback'),
    );
    expect(oidcCall).toBeDefined();
    expect(oidcCall?.[1]?.method).toBe('POST');
    expect(JSON.parse(String(oidcCall?.[1]?.body))).toEqual({
      state: 'st-abc',
      code: 'cd-999',
    });
    expect(mockRouterReplace).toHaveBeenCalledWith('/');
  });

  it('OidcCallbackView restores sanitized post-login redirect from sessionStorage', async () => {
    sessionStorage.setItem('marquee_oidc_redirect', '/settings/iam');
    mockRoute.query = { state: 'st-redir', code: 'cd-redir' };

    const mockPrincipal = {
      user_id: '01900000-0000-7000-8000-000000000001',
      username: 'oidc-user',
      email: null,
      roles: ['Admin'],
      permissions: ['system.users'],
      read_only_mode: false,
      recycle_bin_path: null,
    };

    vi.spyOn(globalThis, 'fetch').mockImplementation((input) => {
      const target = String(input);
      if (target.endsWith('/api/v1/auth/oidc/callback')) {
        return Promise.resolve(
          new Response(JSON.stringify(mockPrincipal), {
            status: 200,
            headers: { 'Content-Type': 'application/json' },
          }),
        );
      }
      return Promise.resolve(
        new Response(JSON.stringify({}), {
          status: 200,
          headers: { 'Content-Type': 'application/json' },
        }),
      );
    });

    mount(OidcCallbackView, {
      global: {
        stubs: { MarqueeLogo: true },
      },
    });
    await flushPromises();

    expect(mockRouterReplace).toHaveBeenCalledWith('/settings/iam');
    expect(sessionStorage.getItem('marquee_oidc_redirect')).toBeNull();
  });
});
