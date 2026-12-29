import { describe, expect, it, vi, beforeEach } from 'vitest';
import { flushPromises, mount } from '@vue/test-utils';
import { createPinia, setActivePinia } from 'pinia';
import QuotaLimitEditor from '@/components/settings/requests/QuotaLimitEditor.vue';
import RolePolicyEditorModal from '@/components/settings/requests/RolePolicyEditorModal.vue';
import UserRequestPolicyModal from '@/components/settings/requests/UserRequestPolicyModal.vue';
import AddRequesterUserModal from '@/components/settings/requests/AddRequesterUserModal.vue';
import InvitesModal from '@/components/settings/requests/InvitesModal.vue';
import IamUsersTab from '@/components/settings/iam/IamUsersTab.vue';
import IamRolesTab from '@/components/settings/iam/IamRolesTab.vue';
import IamUserModal from '@/components/settings/iam/IamUserModal.vue';
import { useAuthStore } from '@/stores/auth';
import { useShellStore } from '@/stores/shell';
import type { RoleRequestPolicyResponse, UserRequestPolicyResponse } from '@/api/requests';

const mockCreateInvite = vi.fn();
const mockListInvites = vi.fn();
const mockGetInviteEmailStatus = vi.fn();
const mockGetAuthProviders = vi.fn();
const mockPutRoleRequestPolicy = vi.fn();
const mockPutUserRequestPolicy = vi.fn();
const mockCreateUser = vi.fn();
const mockGetGeneralSettings = vi.fn();

vi.mock('@/api/requests', () => ({
  createInvite: (...a: unknown[]) => mockCreateInvite(...a),
  listInvites: (...a: unknown[]) => mockListInvites(...a),
  revokeInvite: vi.fn().mockResolvedValue(undefined),
  getInviteEmailStatus: (...a: unknown[]) => mockGetInviteEmailStatus(...a),
  putRoleRequestPolicy: (...a: unknown[]) => mockPutRoleRequestPolicy(...a),
  putUserRequestPolicy: (...a: unknown[]) => mockPutUserRequestPolicy(...a),
}));

vi.mock('@/api/auth', async (importOriginal) => {
  const actual = await importOriginal<typeof import('@/api/auth')>();
  return {
    ...actual,
    getAuthProviders: (...a: unknown[]) => mockGetAuthProviders(...a),
  };
});

vi.mock('@/api/iam', async (importOriginal) => {
  const actual = await importOriginal<typeof import('@/api/iam')>();
  return {
    ...actual,
    createUser: (...a: unknown[]) => mockCreateUser(...a),
    listUserSessionsAdmin: vi.fn().mockResolvedValue([]),
  };
});

vi.mock('@/api/settings', async (importOriginal) => {
  const actual = await importOriginal<typeof import('@/api/settings')>();
  return {
    ...actual,
    getGeneralSettings: (...a: unknown[]) => mockGetGeneralSettings(...a),
  };
});

const ROLE_POLICY: RoleRequestPolicyResponse = {
  role_id: '2',
  role_name: 'Requester',
  is_system: false,
  permissions: ['requests.create'],
  profile_grants: [],
  quota: {
    movie_limit: 5,
    movie_window_days: 7,
    tv_limit: 3,
    tv_window_days: 7,
  },
};

const USER_POLICY: UserRequestPolicyResponse = {
  user_id: 'u-1',
  username: 'alice',
  email: 'alice@example.com',
  disabled: false,
  roles: ['Requester'],
  role_ids: ['2'],
  auth_providers: ['local'],
  plex_watchlist_connected: false,
  plex_token_stale: false,
  plex_auto_request_movies: false,
  plex_auto_request_tv: false,
  profile_overrides: [],
  quota_override: {
    movie_limit: null,
    movie_window_days: null,
    tv_limit: null,
    tv_window_days: null,
  },
  quota_usage: {
    tv_quota_mode: 'series',
    movie: { limit: 5, window_days: 7, used: 0, remaining: 5, unlimited: false, resets_at: null },
    tv: { limit: 3, window_days: 7, used: 0, remaining: 3, unlimited: false, resets_at: null },
  },
};

describe('Wave 6D users, roles, request policies, and invites regressions', () => {
  beforeEach(() => {
    setActivePinia(createPinia());
    vi.clearAllMocks();
    mockListInvites.mockResolvedValue([]);
    mockGetInviteEmailStatus.mockResolvedValue({
      smtp_configured: false,
      public_url_configured: true,
      public_url: 'https://marquee.example.test',
    });
    mockGetAuthProviders.mockResolvedValue({
      local_enabled: true,
      plex_enabled: true,
      oidc_enabled: false,
      jellyfin_enabled: false,
      forward_auth_enabled: false,
    });
    mockCreateInvite.mockResolvedValue({
      id: '1',
      code: 'abc',
      status: 'active',
    });
    mockPutRoleRequestPolicy.mockResolvedValue(ROLE_POLICY);
    mockPutUserRequestPolicy.mockResolvedValue(USER_POLICY);
    mockCreateUser.mockResolvedValue({ id: 'u-new', username: 'newuser' });
  });

  it('keeps QuotaLimitEditor numeric input mounted on Backspace in custom mode', async () => {
    const wrapper = mount(QuotaLimitEditor, {
      props: {
        movieLimit: 5,
        movieWindowDays: 7,
        tvLimit: 3,
        tvWindowDays: 7,
        allowInherit: false,
        'onUpdate:movieLimit': (v: string | number) => {
          void wrapper.setProps({ movieLimit: v });
        },
        'onUpdate:movieWindowDays': (v: string | number) => {
          void wrapper.setProps({ movieWindowDays: v });
        },
      },
    });
    const input = wrapper.find('input[aria-label="Max movie requests"]');
    expect(input.exists()).toBe(true);
    await input.setValue('');
    await flushPromises();
    expect(wrapper.find('input[aria-label="Max movie requests"]').exists()).toBe(true);
  });

  it('forces allow_local=false and allow_plex=true for Plex-targeted invites without calling getGeneralSettings', async () => {
    const auth = useAuthStore();
    auth.principal = {
      user_id: 'admin-1',
      username: 'admin',
      email: null,
      roles: ['Admin'],
      permissions: ['system.users', 'requests.manage'],
      read_only_mode: false,
      recycle_bin_path: null,
    };

    const plexUser = {
      external_id: 'plex-42',
      username: 'plexpal',
      email: 'pal@example.com',
      disabled: false,
      is_admin: false,
      is_owner: false,
      linked_roles: [],
    };
    const wrapper = mount(InvitesModal, {
      props: {
        open: false,
        profiles: [],
        rolePolicies: [ROLE_POLICY],
        plexUsers: [plexUser],
      },
      global: { stubs: { ArchitecturalModal: { template: '<div><slot /><slot name="footer" /></div>' } } },
    });

    await wrapper.setProps({
      open: true,
      initialTargetPlexUser: plexUser,
    });
    await flushPromises();

    expect(mockGetGeneralSettings).not.toHaveBeenCalled();

    await wrapper.find('form').trigger('submit');
    await flushPromises();

    expect(mockCreateInvite).toHaveBeenCalledTimes(1);
    const payload = mockCreateInvite.mock.calls[0]?.[0];
    expect(payload.target_plex_id).toBe('plex-42');
    expect(payload.allow_plex).toBe(true);
    expect(payload.allow_local).toBe(false);
  });

  it('emits close on save for RolePolicyEditorModal, UserRequestPolicyModal, and AddRequesterUserModal', async () => {
    const stubs = {
      ArchitecturalModal: { template: '<div><slot /><slot name="footer" /></div>' },
      RouterLink: { template: '<a><slot /></a>' },
    };

    const roleModal = mount(RolePolicyEditorModal, {
      props: { role: ROLE_POLICY, profiles: [], tvQuotaMode: 'series' },
      global: { stubs },
    });
    const roleBtn = roleModal.findAll('button').find((b) => b.text().includes('Save Policy'));
    expect(roleBtn).toBeDefined();
    await roleBtn!.trigger('click');
    await flushPromises();
    expect(roleModal.emitted('saved')).toBeTruthy();
    expect(roleModal.emitted('close')).toBeTruthy();

    const userModal = mount(UserRequestPolicyModal, {
      props: {
        user: USER_POLICY,
        profiles: [],
        rolePolicyById: new Map([['2', ROLE_POLICY]]),
        tvQuotaMode: 'series',
      },
      global: { stubs },
    });
    const userBtn = userModal.findAll('button').find((b) => b.text().includes('Save Access'));
    expect(userBtn).toBeDefined();
    await userBtn!.trigger('click');
    await flushPromises();
    expect(userModal.emitted('saved')).toBeTruthy();
    expect(userModal.emitted('close')).toBeTruthy();

    const addModal = mount(AddRequesterUserModal, {
      props: {
        open: true,
        profiles: [],
        requesterRolePolicies: [ROLE_POLICY],
        rolePolicyById: new Map([['2', ROLE_POLICY]]),
        tvQuotaMode: 'series',
      },
      global: { stubs },
    });
    await addModal.find('input[type="text"]').setValue('newuser');
    const pw = addModal.find('input[type="password"]');
    if (pw.exists()) await pw.setValue('StrongPass123!');
    await addModal.find('form').trigger('submit');
    await flushPromises();
    expect(addModal.emitted('created')).toBeTruthy();
    expect(addModal.emitted('close')).toBeTruthy();
  });

  it('disables IAM User/Role/Invite mutations in Read-Only Safe Mode', async () => {
    const usersTab = mount(IamUsersTab, {
      props: {
        users: [],
        isSelfUser: () => false,
        canManageUser: () => true,
        canWriteIam: false,
      },
    });
    const addUserBtn = usersTab.findAll('button').find((b) => b.text().includes('Add User'));
    expect(addUserBtn?.attributes('disabled')).toBeDefined();

    const rolesTab = mount(IamRolesTab, {
      props: {
        roles: [
          {
            id: '10',
            name: 'CustomRole',
            description: null,
            is_system: false,
            permissions: ['library.view'],
            created_at: '2026-01-01T00:00:00Z',
            updated_at: '2026-01-01T00:00:00Z',
          },
        ],
        canWriteIam: false,
      },
    });
    const addRoleBtn = rolesTab.findAll('button').find((b) => b.text().includes('Add Role'));
    expect(addRoleBtn?.attributes('disabled')).toBeDefined();
    const cloneBtn = rolesTab.findAll('button').find((b) => b.text().includes('Clone'));
    expect(cloneBtn?.attributes('disabled')).toBeDefined();
    expect(rolesTab.find('button[aria-label="Edit role CustomRole"]').attributes('disabled')).toBeDefined();
  });

  it('tears down prior user shell state when auth.adoptPrincipal switches users', () => {
    const auth = useAuthStore();
    const shell = useShellStore();
    auth.principal = {
      user_id: 'admin-1',
      username: 'admin',
      email: null,
      roles: ['Admin'],
      permissions: ['system.users'],
      read_only_mode: false,
      recycle_bin_path: null,
    };
    shell.lastSettingsRoute = '/settings/security';
    const teardownSpy = vi.spyOn(shell, 'teardownShellTelemetry');

    auth.adoptPrincipal({
      user_id: 'requester-2',
      username: 'req',
      email: null,
      roles: ['Requester'],
      permissions: ['requests.create'],
      read_only_mode: false,
      recycle_bin_path: null,
    });

    expect(teardownSpy).toHaveBeenCalledTimes(1);
    expect(shell.lastSettingsRoute).toBe('');
    expect(auth.principal?.user_id).toBe('requester-2');
  });

  it('clears stale QuotaLimitEditor sentinel when clicking active mode then switching props', async () => {
    const wrapper = mount(QuotaLimitEditor, {
      props: {
        movieLimit: '',
        movieWindowDays: '',
        tvLimit: '',
        tvWindowDays: '',
        allowInherit: true,
        'onUpdate:movieLimit': (v: string | number) => {
          void wrapper.setProps({ movieLimit: v });
        },
        'onUpdate:movieWindowDays': (v: string | number) => {
          void wrapper.setProps({ movieWindowDays: v });
        },
      },
    });
    const defaultBtn = wrapper.findAll('button').find((b) => b.text() === 'Default');
    expect(defaultBtn).toBeDefined();
    await defaultBtn!.trigger('click');
    await flushPromises();

    // Switch to Role B (custom numeric limit)
    await wrapper.setProps({ movieLimit: '5', movieWindowDays: '7' });
    await flushPromises();
    expect(wrapper.find('input[aria-label="Max movie requests"]').exists()).toBe(true);

    // Switch to Role C (inherit '') — must not be swallowed by a stale sentinel
    await wrapper.setProps({ movieLimit: '', movieWindowDays: '' });
    await flushPromises();
    expect(wrapper.find('input[aria-label="Max movie requests"]').exists()).toBe(false);
  });

  it('preserves Plex target and blocks invite creation when plex_enabled resolves false', async () => {
    const auth = useAuthStore();
    auth.principal = {
      user_id: 'admin-1',
      username: 'admin',
      email: null,
      roles: ['Admin'],
      permissions: ['system.users', 'requests.manage'],
      read_only_mode: false,
      recycle_bin_path: null,
    };
    mockGetAuthProviders.mockResolvedValueOnce({
      local_enabled: true,
      plex_enabled: false,
      oidc_enabled: false,
      jellyfin_enabled: false,
      forward_auth_enabled: false,
    });

    const plexUser = {
      external_id: 'plex-42',
      username: 'plexpal',
      email: 'pal@example.com',
      disabled: false,
      is_admin: false,
      is_owner: false,
      linked_roles: [],
    };
    const wrapper = mount(InvitesModal, {
      props: {
        open: false,
        profiles: [],
        rolePolicies: [ROLE_POLICY],
        plexUsers: [plexUser],
      },
      global: { stubs: { ArchitecturalModal: { template: '<div><slot /><slot name="footer" /></div>' } } },
    });

    await wrapper.setProps({ open: true, initialTargetPlexUser: plexUser });
    await flushPromises();

    const targetSelect = wrapper.find('select[aria-label="Target Plex user"]');
    expect(targetSelect.exists()).toBe(true);
    expect((targetSelect.element as HTMLSelectElement).value).toBe('plex-42');
    expect(wrapper.find('[role="alert"]').text()).toContain('Plex Authentication');

    await wrapper.find('form').trigger('submit');
    await flushPromises();
    expect(mockCreateInvite).not.toHaveBeenCalled();
  });

  it('disables per-user permission override selects on non-Admin self-edit in IamUserModal', async () => {
    const selfUser = {
      id: 'u-mod',
      username: 'moderator',
      email: 'mod@example.com',
      disabled: false,
      has_local_password: true,
      roles: ['Moderator'],
      role_ids: ['3'],
      role_assignments: [{ role_id: '3', role_name: 'Moderator', source: 'manual' as const }],
      permissions: ['system.users', 'requests.manage'],
      overrides: [],
      identities: [],
      created_at: '2026-01-01T00:00:00Z',
      updated_at: '2026-01-01T00:00:00Z',
    };
    const wrapper = mount(IamUserModal, {
      props: {
        open: true,
        user: selfUser,
        roles: [
          {
            id: '3',
            name: 'Moderator',
            description: null,
            is_system: false,
            permissions: ['system.users', 'requests.manage'],
            created_at: '2026-01-01T00:00:00Z',
            updated_at: '2026-01-01T00:00:00Z',
          },
        ],
        isSelf: true,
        isActorAdmin: false,
        canAssignRole: () => true,
        canGrantPermission: () => true,
      },
      global: { stubs: { ArchitecturalModal: { template: '<div><slot /><slot name="footer" /></div>' } } },
    });
    await flushPromises();

    const overrideSelects = wrapper.findAll('select[aria-label^="Override for "]');
    expect(overrideSelects.length).toBeGreaterThan(0);
    for (const sel of overrideSelects) {
      expect(sel.attributes('disabled')).toBeDefined();
    }
  });
});
