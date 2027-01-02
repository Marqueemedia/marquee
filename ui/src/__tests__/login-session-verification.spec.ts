import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { flushPromises, mount } from '@vue/test-utils';
import { createPinia, setActivePinia } from 'pinia';
import { createMemoryHistory, createRouter } from 'vue-router';
import { i18n } from '@/i18n';
import LoginView from '@/views/auth/LoginView.vue';
import { useAuthStore } from '@/stores/auth';
import { useShellStore } from '@/stores/shell';
import { ApiClientError } from '@/lib/api';

const mockLoginLocal = vi.fn();
const mockGetCurrentUser = vi.fn();
const mockGetAuthProviders = vi.fn();

vi.mock('@/api/auth', () => ({
  getAuthProviders: () => mockGetAuthProviders(),
  getAuthStatus: vi.fn().mockResolvedValue({ initialized: true }),
  getCurrentUser: () => mockGetCurrentUser(),
  loginLocal: (...args: unknown[]) => mockLoginLocal(...args),
  loginJellyfin: vi.fn(),
  loginForwardAuth: vi.fn(),
  pollPlexLogin: vi.fn(),
  startOidcLogin: vi.fn(),
  startPlexLogin: vi.fn(),
  logoutSession: vi.fn().mockResolvedValue(undefined),
  setupInitialAdmin: vi.fn(),
}));

const ADMIN_PRINCIPAL = {
  user_id: '01900000-0000-7000-8000-000000000001',
  username: 'admin',
  email: 'admin@example.com',
  roles: ['Admin'],
  permissions: ['library.view', 'system.settings', 'system.users'],
  read_only_mode: false,
  recycle_bin_path: null,
};

function makeRouter() {
  return createRouter({
    history: createMemoryHistory(),
    routes: [
      { path: '/login', name: 'login', component: LoginView, meta: { public: true } },
      { path: '/', name: 'dashboard', component: { template: '<div>Dashboard</div>' } },
    ],
  });
}

async function mountAndSubmitLogin() {
  const router = makeRouter();
  await router.push('/login');
  await router.isReady();

  const wrapper = mount(LoginView, {
    global: {
      plugins: [i18n, router],
      stubs: { MarqueeLogo: true },
    },
  });
  await flushPromises();

  await wrapper.find('#login-username').setValue('admin');
  await wrapper.find('#login-password').setValue('StrongPassword123!');
  await wrapper.find('form').trigger('submit.prevent');
  await flushPromises();

  return { wrapper, router };
}

describe('LoginView session cookie verification', () => {
  beforeEach(() => {
    setActivePinia(createPinia());
    vi.clearAllMocks();
    mockGetAuthProviders.mockResolvedValue({
      local_enabled: true,
      oidc_enabled: false,
      oidc_display_name: null,
      plex_enabled: false,
      jellyfin_enabled: false,
      jellyfin_server_type: null,
      forward_auth_enabled: false,
    });
  });

  afterEach(() => {
    vi.restoreAllMocks();
  });

  it('adopts live principal from /auth/me and redirects to dashboard on success', async () => {
    const auth = useAuthStore();
    const shell = useShellStore();
    vi.spyOn(shell, 'initShellTelemetry').mockResolvedValue(undefined);
    mockLoginLocal.mockResolvedValue(ADMIN_PRINCIPAL);
    mockGetCurrentUser.mockResolvedValue({
      ...ADMIN_PRINCIPAL,
      read_only_mode: true,
    });

    const { router } = await mountAndSubmitLogin();

    expect(mockLoginLocal).toHaveBeenCalledWith({
      username: 'admin',
      password: 'StrongPassword123!',
    });
    expect(mockGetCurrentUser).toHaveBeenCalledTimes(1);
    expect(auth.isAuthenticated).toBe(true);
    expect(auth.readOnlyMode).toBe(true);
    expect(router.currentRoute.value.path).toBe('/');
  });

  it('stays on /login and shows cookieRejected error when /auth/me returns 401', async () => {
    const auth = useAuthStore();
    const shell = useShellStore();
    const initSpy = vi.spyOn(shell, 'initShellTelemetry').mockResolvedValue(undefined);
    mockLoginLocal.mockResolvedValue(ADMIN_PRINCIPAL);
    mockGetCurrentUser.mockRejectedValue(
      new ApiClientError(401, 'Authentication required', 'unauthorized'),
    );

    const { wrapper, router } = await mountAndSubmitLogin();

    expect(auth.isAuthenticated).toBe(false);
    expect(initSpy).not.toHaveBeenCalled();
    expect(router.currentRoute.value.path).toBe('/login');
    expect(wrapper.find('[role="alert"]').text()).toBe(i18n.global.t('auth.login.cookieRejected'));
  });

  it('stays on /login and shows rate-limit alert when /auth/me returns 429', async () => {
    const auth = useAuthStore();
    const shell = useShellStore();
    const initSpy = vi.spyOn(shell, 'initShellTelemetry').mockResolvedValue(undefined);
    mockLoginLocal.mockResolvedValue(ADMIN_PRINCIPAL);
    mockGetCurrentUser.mockRejectedValue(
      new ApiClientError(
        429,
        'Too many failed authentication attempts; please try again later',
        'rate_limited',
      ),
    );

    const { wrapper, router } = await mountAndSubmitLogin();

    expect(auth.isAuthenticated).toBe(false);
    expect(initSpy).not.toHaveBeenCalled();
    expect(router.currentRoute.value.path).toBe('/login');
    expect(wrapper.find('[role="alert"]').text()).toBe(
      'Too many failed authentication attempts; please try again later',
    );
  });
});
