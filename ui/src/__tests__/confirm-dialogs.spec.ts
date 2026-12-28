import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { flushPromises, mount } from '@vue/test-utils';
import { createPinia, setActivePinia } from 'pinia';
import { createMemoryHistory, createRouter } from 'vue-router';
import { defineComponent } from 'vue';
import { i18n } from '@/i18n';
import { useAuthStore } from '@/stores/auth';
import { useAppearanceStore } from '@/stores/appearance';
import { useDashboardStore } from '@/stores/dashboard';
import { useJobsStore } from '@/stores/jobs';

vi.mock('@/api/libraries', () => ({
  listLibraries: vi.fn(),
  listVirtualLibraries: vi.fn(),
  deleteLibrary: vi.fn(),
  deleteVirtualLibrary: vi.fn(),
  addRootFolder: vi.fn(),
  removeRootFolder: vi.fn(),
  createLibrary: vi.fn(),
  updateLibrary: vi.fn(),
  scanLibrary: vi.fn(),
  scanAllLibraries: vi.fn(),
  updateVirtualLibrary: vi.fn(),
}));

vi.mock('@/api/media', () => ({
  listGenres: vi.fn().mockResolvedValue([]),
}));

vi.mock('@/api/tags', () => ({
  listTags: vi.fn().mockResolvedValue([]),
  deleteTag: vi.fn().mockResolvedValue(undefined),
}));

vi.mock('@/api/quality', () => ({
  listQualityProfiles: vi.fn().mockResolvedValue([]),
  applyQualitySizePreset: vi.fn(),
  updateQualityDefinition: vi.fn(),
  getSimpleCatalog: vi.fn().mockResolvedValue({
    size_strategies: [
      { key: 'compact', name: 'Compact', badge: 'Smallest', description: 'Compact files', tiers: [] },
      { key: 'balanced', name: 'Balanced', badge: 'Default', description: 'Balanced files', tiers: [] },
    ],
    anime_presets: [],
    stages: { movie: [], series: [], anime: [] },
  }),
}));

vi.mock('@/api/targets', () => ({
  moveTarget: vi.fn(),
}));

vi.mock('@/api/mediaManagement', () => ({
  addImportExclusion: vi.fn(),
  removeImportExclusion: vi.fn(),
}));

vi.mock('@/api/acquisition', () => ({
  getQueue: vi.fn().mockResolvedValue([]),
  listDelayedGrabs: vi.fn(),
  listHistory: vi.fn().mockResolvedValue({ items: [], total: 0 }),
  listBlocklist: vi.fn(),
  listDownloadClients: vi.fn().mockResolvedValue([]),
  cancelDelayedGrab: vi.fn(),
  grabDelayedNow: vi.fn(),
  removeBlocklistEntry: vi.fn(),
  clearBlocklist: vi.fn(),
  removeQueueItem: vi.fn(),
  runCompletedDownloadHandling: vi.fn(),
}));

vi.mock('@/api/system', () => ({
  cancelJob: vi.fn(),
  listJobs: vi.fn().mockResolvedValue([]),
}));

vi.mock('@/api/settings', () => ({
  getGeneralSettings: vi.fn(),
  getProxyDiagnostics: vi.fn(),
  putGeneralSettings: vi.fn(),
  getAuthSettings: vi.fn(),
  putAuthSettings: vi.fn(),
  revokeExternalAuthUser: vi.fn(),
}));

vi.mock('@/api/integrations', () => ({
  listMediaServers: vi.fn().mockResolvedValue([]),
}));

vi.mock('@/api/iam', () => ({
  listRoles: vi.fn().mockResolvedValue([]),
}));

import MoveTargetModal from '@/components/media/MoveTargetModal.vue';
import LibraryFormModal from '@/components/settings/LibraryFormModal.vue';
import ImportExclusionsTab from '@/components/settings/media-management/ImportExclusionsTab.vue';
import FileSizeLimitsTab from '@/components/quality/FileSizeLimitsTab.vue';
import QueueView from '@/views/activity/QueueView.vue';
import LibrariesSettingsView from '@/views/settings/LibrariesSettingsView.vue';
import AppearanceSettings from '@/views/account/AppearanceSettings.vue';
import DashboardCustomizeBar from '@/components/dashboard/DashboardCustomizeBar.vue';
import GeneralSettingsView from '@/views/settings/GeneralSettingsView.vue';
import AuthSettingsView from '@/views/settings/AuthSettingsView.vue';

import * as targetsApi from '@/api/targets';
import * as librariesApi from '@/api/libraries';
import * as mmApi from '@/api/mediaManagement';
import * as qualityApi from '@/api/quality';
import * as acqApi from '@/api/acquisition';
import * as sysApi from '@/api/system';
import * as settingsApi from '@/api/settings';

function seedAdmin(): void {
  const auth = useAuthStore();
  auth.principal = {
    id: '1',
    username: 'admin',
    email: 'admin@example.com',
    is_admin: true,
    role: 'Admin',
    roles: ['Admin'],
    permissions: [
      'library.view',
      'library.manage',
      'library.delete',
      'queue.view',
      'queue.manage',
      'system.settings',
      'system.users',
    ],
    read_only_mode: false,
    auth_provider: 'local',
    has_password: true,
  } as never;
}

describe('Confirmation dialog safeguards', () => {
  beforeEach(() => {
    setActivePinia(createPinia());
    localStorage.clear();
    document.body.innerHTML = '';
    vi.clearAllMocks();
    seedAdmin();
  });

  afterEach(() => {
    document.body.innerHTML = '';
  });

  it('MoveTargetModal requires confirmation when collision_mode is replace_existing', async () => {
    vi.mocked(targetsApi.moveTarget).mockResolvedValue({ job_id: '77' } as never);

    const sourceTarget = {
      summary: {
        id: '10',
        media_item_id: '1',
        library_id: '1',
        library_name: 'Movies',
        root_folder_id: '100',
        label: '4K',
        edition: null,
        folder_path: '/movies/Dune (2021)',
        quality_profile_id: '1',
        monitored: true,
        routing_mode: 'auto',
        file_count: 1,
        total_size_bytes: 1000,
      },
      files: [],
    } as never;

    const existingSibling = {
      summary: {
        id: '20',
        media_item_id: '1',
        library_id: '2',
        library_name: '4K Movies',
        root_folder_id: '200',
        label: 'Existing 4K',
        edition: null,
        folder_path: '/movies-4k/Dune (2021)',
        quality_profile_id: '1',
        monitored: true,
        routing_mode: 'auto',
        file_count: 2,
        total_size_bytes: 5000,
      },
      files: [],
    } as never;

    const wrapper = mount(MoveTargetModal, {
      props: {
        open: true,
        mediaTitle: 'Dune',
        mediaType: 'movie',
        target: sourceTarget,
        allTargets: [sourceTarget, existingSibling],
        libraries: [
          {
            id: '1',
            name: 'Movies',
            media_type: 'movie',
            enabled: true,
            root_folders: [{ id: '100', path: '/movies', is_default: true }],
          },
          {
            id: '2',
            name: '4K Movies',
            media_type: 'movie',
            enabled: true,
            root_folders: [{ id: '200', path: '/movies-4k', is_default: true }],
          },
        ] as never,
        canDelete: true,
        readOnlyMode: false,
      },
      global: { plugins: [i18n] },
    });
    await flushPromises();

    // Switch destination library to 4K Movies (which has a sibling collision)
    const libSelect = document.body.querySelector('select') as HTMLSelectElement;
    libSelect.value = '2';
    libSelect.dispatchEvent(new Event('change'));
    await flushPromises();

    // Choose replace_existing collision radio
    const replaceRadio = document.body.querySelector<HTMLInputElement>(
      'input[type="radio"][value="replace_existing"]',
    );
    expect(replaceRadio).not.toBeNull();
    replaceRadio!.click();
    replaceRadio!.dispatchEvent(new Event('change'));
    await flushPromises();

    const submitBtn = Array.from(document.body.querySelectorAll('button')).find((b) =>
      b.textContent?.includes('Replace & Queue Move'),
    );
    expect(submitBtn).toBeDefined();
    submitBtn!.click();
    await flushPromises();

    // Must not call moveTarget until ConfirmModal is confirmed
    expect(targetsApi.moveTarget).not.toHaveBeenCalled();
    expect(document.body.textContent).toContain('Replace Existing Version?');
    expect(document.body.textContent).toContain('Existing 4K');

    const confirmBtn = document.body.querySelector<HTMLButtonElement>('button[data-confirm]');
    expect(confirmBtn).not.toBeNull();
    confirmBtn!.click();
    await flushPromises();

    expect(targetsApi.moveTarget).toHaveBeenCalledWith(
      '10',
      expect.objectContaining({
        dest_library_id: '2',
        collision_action: { action: 'replace_existing', replace_target_id: '20' },
      }),
    );
    wrapper.unmount();
  });

  it('LibraryFormModal confirms before removing an existing root folder', async () => {
    vi.mocked(librariesApi.removeRootFolder).mockResolvedValue(undefined as never);

    const wrapper = mount(LibraryFormModal, {
      props: {
        open: true,
        editing: {
          id: '5',
          name: 'Movies',
          media_type: 'movie',
          default_quality_profile_id: null,
          scan_quality_profile_mode: 'none',
          scan_quality_profile_id: null,
          scan_label_mode: 'auto',
          scan_custom_label: null,
          default_monitor_preset: 'all',
          default_minimum_availability: 'released',
          default_use_season_folders: true,
          monitor_on_scan: false,
          enabled: true,
          root_folders: [{ id: '55', path: '/media/movies', is_default: true }],
        } as never,
        profiles: [],
      },
      global: { plugins: [i18n] },
    });
    await flushPromises();

    const removeBtn = document.body.querySelector<HTMLButtonElement>(
      'button[aria-label="Remove folder"]',
    );
    expect(removeBtn).not.toBeNull();
    removeBtn!.click();
    await flushPromises();

    expect(librariesApi.removeRootFolder).not.toHaveBeenCalled();
    expect(document.body.textContent).toContain('Remove Root Folder');
    expect(document.body.textContent).toContain('/media/movies');

    const confirmBtn = document.body.querySelector<HTMLButtonElement>('button[data-confirm]');
    expect(confirmBtn).not.toBeNull();
    confirmBtn!.click();
    await flushPromises();

    expect(librariesApi.removeRootFolder).toHaveBeenCalledWith('55');
    wrapper.unmount();
  });

  it('LibraryFormModal validates and submits a custom scan version label', async () => {
    vi.mocked(librariesApi.createLibrary).mockResolvedValue({ id: '9' } as never);

    const wrapper = mount(LibraryFormModal, {
      props: {
        open: true,
        editing: null,
        profiles: [],
      },
      global: { plugins: [i18n] },
    });
    await flushPromises();

    const nameInput = document.body.querySelector<HTMLInputElement>('input[placeholder*="Movies"]');
    expect(nameInput).not.toBeNull();
    nameInput!.value = 'Archive Movies';
    nameInput!.dispatchEvent(new Event('input'));

    const selects = Array.from(document.body.querySelectorAll<HTMLSelectElement>('select'));
    const labelModeSelect = selects.find((s) =>
      Array.from(s.options).some((o) => o.value === 'custom'),
    );
    expect(labelModeSelect).toBeDefined();
    labelModeSelect!.value = 'custom';
    labelModeSelect!.dispatchEvent(new Event('change'));
    await flushPromises();

    // Submitting without a custom label shows validation error and does not call API
    const form = document.body.querySelector<HTMLFormElement>('form');
    expect(form).not.toBeNull();
    form!.dispatchEvent(new Event('submit', { cancelable: true }));
    await flushPromises();
    expect(librariesApi.createLibrary).not.toHaveBeenCalled();
    expect(document.body.textContent).toContain('Enter a custom version label');

    const customInput = document.body.querySelector<HTMLInputElement>(
      'input[placeholder*="Old Movies"]',
    );
    expect(customInput).not.toBeNull();
    customInput!.value = '  Old Movies  ';
    customInput!.dispatchEvent(new Event('input'));
    await flushPromises();

    form!.dispatchEvent(new Event('submit', { cancelable: true }));
    await flushPromises();

    expect(librariesApi.createLibrary).toHaveBeenCalledWith(
      expect.objectContaining({
        name: 'Archive Movies',
        scan_quality_profile_mode: 'none',
        scan_label_mode: 'custom',
        scan_custom_label: 'Old Movies',
      }),
    );
    wrapper.unmount();
  });

  it('ImportExclusionsTab confirms before deleting an exclusion', async () => {
    vi.mocked(mmApi.removeImportExclusion).mockResolvedValue(undefined as never);
    const { useAuthStore } = await import('@/stores/auth');
    const auth = useAuthStore();
    auth.$patch({
      principal: {
        user_id: '1',
        username: 'admin',
        email: null,
        permissions: ['library.manage'],
        roles: ['Admin'],
        read_only_mode: false,
      },
    });

    const wrapper = mount(ImportExclusionsTab, {
      props: {
        exclusions: [
          {
            id: '9',
            media_type: 'movie',
            tmdb_id: 438631,
            title: 'Dune',
            year: 2021,
            created_at: '2026-01-01T00:00:00Z',
          },
        ] as never,
      },
      global: { plugins: [i18n] },
    });

    const trashBtn = wrapper.find('button[aria-label="Remove exclusion for Dune"]');
    await trashBtn.trigger('click');
    await flushPromises();

    expect(mmApi.removeImportExclusion).not.toHaveBeenCalled();
    expect(document.body.textContent).toContain('Remove Import Exclusion');
    expect(document.body.textContent).toContain('TMDB #438631');

    document.body.querySelector<HTMLButtonElement>('button[data-confirm]')!.click();
    await flushPromises();

    expect(mmApi.removeImportExclusion).toHaveBeenCalledWith('9');
    wrapper.unmount();
  });

  it('QueueView confirms before canceling a delayed grab or removing a single blocklist entry', async () => {
    vi.mocked(acqApi.listDelayedGrabs).mockResolvedValue({
      items: [
        {
          id: 'd-1',
          release_title: 'Dune.2021.2160p.WEB-DL',
          grab_after_at: '2026-12-31T00:00:00Z',
          quality: 'WEBDL-2160p',
          reason: 'Delay profile',
        },
      ],
      total: 1,
    } as never);
    vi.mocked(acqApi.listBlocklist).mockResolvedValue({
      items: [
        {
          id: 'b-1',
          release_title: 'Bad.Release.2021.1080p',
          protocol: 'torrent',
          indexer_name: 'IndexerA',
          reason: 'Failed import',
          created_at: '2026-01-01T00:00:00Z',
        },
      ],
      total: 1,
    } as never);
    vi.mocked(acqApi.cancelDelayedGrab).mockResolvedValue(undefined as never);
    vi.mocked(acqApi.removeBlocklistEntry).mockResolvedValue(undefined as never);

    const wrapper = mount(QueueView, { global: { plugins: [i18n] } });
    await flushPromises();

    // Delayed Grabs tab
    const delayedTab = wrapper.findAll('button').find((b) => b.text().includes('Delayed Grabs'));
    await delayedTab!.trigger('click');
    await flushPromises();

    const cancelDelayedBtn = wrapper.find('button[aria-label="Cancel delayed grab"]');
    await cancelDelayedBtn.trigger('click');
    await flushPromises();

    expect(acqApi.cancelDelayedGrab).not.toHaveBeenCalled();
    expect(document.body.textContent).toContain('Cancel Delayed Grab');
    expect(document.body.textContent).toContain('Dune.2021.2160p.WEB-DL');

    document.body.querySelector<HTMLButtonElement>('button[data-confirm]')!.click();
    await flushPromises();
    expect(acqApi.cancelDelayedGrab).toHaveBeenCalledWith('d-1');

    // Blocklist tab
    const blocklistTab = wrapper.findAll('button').find((b) => b.text().includes('Blocklist'));
    await blocklistTab!.trigger('click');
    await flushPromises();

    const removeEntryBtn = wrapper.findAll('button').find((b) => b.text().trim() === 'Remove');
    await removeEntryBtn!.trigger('click');
    await flushPromises();

    expect(acqApi.removeBlocklistEntry).not.toHaveBeenCalled();
    expect(document.body.textContent).toContain('Remove Blocklist Entry');
    expect(document.body.textContent).toContain('Bad.Release.2021.1080p');

    document.body.querySelector<HTMLButtonElement>('button[data-confirm]')!.click();
    await flushPromises();
    expect(acqApi.removeBlocklistEntry).toHaveBeenCalledWith('b-1');
    wrapper.unmount();
  });

  it('FileSizeLimitsTab confirms before applying a global size preset', async () => {
    vi.mocked(qualityApi.applyQualitySizePreset).mockResolvedValue([
      {
        id: '1',
        quality_name: 'Bluray-1080p',
        title: '1080p Blu-ray',
        min_mb_per_min: 15,
        max_mb_per_min: 85,
        preferred_mb_per_min: 50,
      },
    ] as never);

    const wrapper = mount(FileSizeLimitsTab, {
      props: {
        definitions: [
          {
            id: '1',
            quality_name: 'Bluray-1080p',
            title: '1080p Blu-ray',
            min_mb_per_min: 30,
            max_mb_per_min: 200,
            preferred_mb_per_min: 100,
          },
        ] as never,
      },
      global: { plugins: [i18n] },
    });
    await flushPromises();

    const compactBtn = wrapper.findAll('button').find((b) => b.text().includes('Compact'));
    expect(compactBtn).toBeDefined();
    await compactBtn!.trigger('click');
    await flushPromises();

    expect(qualityApi.applyQualitySizePreset).not.toHaveBeenCalled();
    expect(document.body.textContent).toContain('Apply Global Size Preset');

    document.body.querySelector<HTMLButtonElement>('button[data-confirm]')!.click();
    await flushPromises();

    expect(qualityApi.applyQualitySizePreset).toHaveBeenCalledWith({
      preset: 'compact',
      media_type: 'movie',
    });
    wrapper.unmount();
  });

  it('FileSizeLimitsTab merges series preset updates without erasing movie definitions', async () => {
    vi.mocked(qualityApi.applyQualitySizePreset).mockResolvedValue([
      {
        id: '2',
        media_type: 'series',
        quality_name: 'Bluray-1080p',
        title: '1080p Blu-ray',
        min_mb_per_min: 10,
        max_mb_per_min: 60,
        preferred_mb_per_min: null,
      },
    ] as never);

    const wrapper = mount(FileSizeLimitsTab, {
      props: {
        definitions: [
          {
            id: '1',
            media_type: 'movie',
            quality_name: 'Bluray-1080p',
            title: '1080p Blu-ray',
            min_mb_per_min: 30,
            max_mb_per_min: 200,
            preferred_mb_per_min: 100,
          },
          {
            id: '2',
            media_type: 'series',
            quality_name: 'Bluray-1080p',
            title: '1080p Blu-ray',
            min_mb_per_min: 20,
            max_mb_per_min: 140,
            preferred_mb_per_min: null,
          },
        ] as never,
      },
      global: { plugins: [i18n] },
    });
    await flushPromises();

    const tvBtn = wrapper.findAll('button').find((b) => b.text().trim() === 'TV Series');
    expect(tvBtn).toBeDefined();
    await tvBtn!.trigger('click');
    await flushPromises();

    const compactBtn = wrapper.findAll('button').find((b) => b.text().includes('Compact'));
    await compactBtn!.trigger('click');
    await flushPromises();

    document.body.querySelector<HTMLButtonElement>('button[data-confirm]')!.click();
    await flushPromises();

    expect(qualityApi.applyQualitySizePreset).toHaveBeenCalledWith({
      preset: 'compact',
      media_type: 'series',
    });
    const emitted = wrapper.emitted('updated')?.[0]?.[0] as Array<{ id: string; media_type: string; min_mb_per_min: number }>;
    expect(emitted).toHaveLength(2);
    expect(emitted.find((d) => d.id === '1')).toMatchObject({ media_type: 'movie', min_mb_per_min: 30 });
    expect(emitted.find((d) => d.id === '2')).toMatchObject({ media_type: 'series', min_mb_per_min: 10 });
    wrapper.unmount();
  });

  it('LibrariesSettingsView explains library deletion impact and confirms scan cancellation', async () => {
    vi.mocked(librariesApi.listLibraries).mockResolvedValue([
      {
        id: '1',
        name: 'Movies',
        media_type: 'movie',
        enabled: true,
        default_quality_profile_id: null,
        scan_quality_profile_mode: 'none',
        scan_quality_profile_id: null,
        scan_label_mode: 'auto',
        scan_custom_label: null,
        default_monitor_preset: 'all',
        default_minimum_availability: 'released',
        default_use_season_folders: true,
        monitor_on_scan: false,
        root_folders: [{ id: '10', path: '/movies', is_default: true }],
      },
    ] as never);
    vi.mocked(librariesApi.listVirtualLibraries).mockResolvedValue([] as never);
    vi.mocked(librariesApi.deleteLibrary).mockResolvedValue(undefined as never);
    vi.mocked(sysApi.cancelJob).mockResolvedValue(undefined as never);

    const jobsStore = useJobsStore();
    jobsStore.track('scan-99', 'library_scan', '1');

    const wrapper = mount(LibrariesSettingsView, { global: { plugins: [i18n] } });
    await flushPromises();

    // Cancel active scan prompts ConfirmModal
    const cancelScanBtn = wrapper.find('button[title="Cancel scan"]');
    expect(cancelScanBtn.exists()).toBe(true);
    await cancelScanBtn.trigger('click');
    await flushPromises();

    expect(sysApi.cancelJob).not.toHaveBeenCalled();
    expect(document.body.textContent).toContain('Cancel Library Scan');

    document.body.querySelector<HTMLButtonElement>('button[data-confirm]')!.click();
    await flushPromises();
    expect(sysApi.cancelJob).toHaveBeenCalledWith('scan-99');

    // Delete library shows rich message clarifying files on disk are preserved
    const deleteBtn = wrapper.find('button[aria-label="Delete library Movies"]');
    expect(deleteBtn.exists()).toBe(true);
    await deleteBtn.trigger('click');
    await flushPromises();

    expect(document.body.textContent).toContain('Delete Library');
    expect(document.body.textContent).toContain('1 configured root folder');
    expect(document.body.textContent).toContain('Media files on disk are not deleted.');

    document.body.querySelector<HTMLButtonElement>('button[data-confirm]')!.click();
    await flushPromises();
    expect(librariesApi.deleteLibrary).toHaveBeenCalledWith('1');
    wrapper.unmount();
  });

  it('AppearanceSettings and DashboardCustomizeBar confirm before resetting defaults', async () => {
    const appearance = useAppearanceStore();
    const resetAppearanceSpy = vi.spyOn(appearance, 'resetDefaults').mockResolvedValue(undefined);

    const appWrapper = mount(AppearanceSettings, { global: { plugins: [i18n] } });
    const appResetBtn = appWrapper.findAll('button').find((b) => b.text().includes('Reset Defaults'));
    expect(appResetBtn).toBeDefined();
    await appResetBtn!.trigger('click');
    await flushPromises();

    expect(resetAppearanceSpy).not.toHaveBeenCalled();
    expect(document.body.textContent).toContain('Reset Appearance to Defaults');

    document.body.querySelector<HTMLButtonElement>('button[data-confirm]')!.click();
    await flushPromises();
    expect(resetAppearanceSpy).toHaveBeenCalledTimes(1);
    appWrapper.unmount();

    const dashStore = useDashboardStore();
    dashStore.customizeMode = true;
    const resetDashSpy = vi.spyOn(dashStore, 'resetDefaults');

    const router = createRouter({
      history: createMemoryHistory(),
      routes: [{ path: '/:pathMatch(.*)*', component: defineComponent({ template: '<div />' }) }],
    });
    await router.push('/');
    await router.isReady();

    const dashWrapper = mount(DashboardCustomizeBar, {
      props: { showChecklist: false, checklist: [] },
      global: { plugins: [i18n, router] },
    });

    const dashResetBtn = dashWrapper
      .findAll('button')
      .find((b) => b.text().includes('Reset Defaults'));
    expect(dashResetBtn).toBeDefined();
    await dashResetBtn!.trigger('click');
    await flushPromises();

    expect(resetDashSpy).not.toHaveBeenCalled();
    expect(document.body.textContent).toContain('Reset Dashboard Layout');

    document.body.querySelector<HTMLButtonElement>('button[data-confirm]')!.click();
    await flushPromises();
    expect(resetDashSpy).toHaveBeenCalledTimes(1);
    dashWrapper.unmount();
  });

  it('GeneralSettingsView and AuthSettingsView use ConfirmModal instead of window.confirm on dirty route leave', async () => {
    const confirmSpy = vi.spyOn(window, 'confirm');

    vi.mocked(settingsApi.getGeneralSettings).mockResolvedValue({
      instance_name: 'Marquee',
      timezone: 'UTC',
      language: 'en',
      log_level: 'info',
      analytics_enabled: false,
      public_url: null,
      trusted_proxies: [],
      frame_ancestors: "'self'",
    } as never);
    vi.mocked(settingsApi.getProxyDiagnostics).mockResolvedValue({
      observed_peer_ip: '127.0.0.1',
      peer_is_trusted: false,
      resolved_client_ip: '127.0.0.1',
      effective_origin: 'http://localhost:9898',
      is_https: false,
      active_public_url: null,
      active_base_path: '',
      mounted_base_path: '',
      trusted_proxy_count: 0,
      active_frame_ancestors: "'self'",
      headers: {},
      forward_auth_headers: {},
      suggestions: [],
    } as never);
    vi.mocked(settingsApi.getAuthSettings).mockResolvedValue({
      local_auth_enabled: true,
      session_lifetime_days: 30,
      oidc: {
        enabled: false,
        display_name: 'SSO',
        issuer_url: '',
        client_id: '',
        scopes: 'openid profile email',
        auto_provision: false,
        default_role: 'Viewer',
        group_claim: 'groups',
        group_role_map: {},
        allow_insecure_tls: false,
        has_client_secret: false,
      },
      plex: {
        enabled: false,
        auto_provision: false,
        default_role: 'Viewer',
        require_server_access: true,
        allowed_machine_ids: [],
      },
      jellyfin: {
        enabled: false,
        server_url: '',
        server_type: 'jellyfin',
        auto_provision: false,
        default_role: 'Viewer',
      },
      forward_auth: {
        enabled: false,
        user_header: 'Remote-User',
        email_header: 'Remote-Email',
        name_header: 'Remote-Name',
        groups_header: 'Remote-Groups',
        auto_provision: false,
        default_role: 'Viewer',
        group_role_map: {},
        logout_url: '',
      },
    } as never);

    const StubTarget = defineComponent({ template: '<div id="other">Other</div>' });
    const router = createRouter({
      history: createMemoryHistory(),
      routes: [
        { path: '/settings/general', component: GeneralSettingsView },
        { path: '/settings/auth', component: AuthSettingsView },
        { path: '/other', component: StubTarget },
      ],
    });
    await router.push('/settings/general');
    await router.isReady();

    const Host = defineComponent({ template: '<router-view />' });
    const wrapper = mount(Host, { global: { plugins: [i18n, router] } });
    await flushPromises();

    // Dirty the instance name on GeneralSettingsView
    const nameInput = wrapper.find('input[type="text"]');
    await nameInput.setValue('Marquee Dirty');
    await flushPromises();

    // Attempt navigation away — ConfirmModal should open and stay when canceled
    const firstNav = router.push('/other');
    await flushPromises();
    expect(confirmSpy).not.toHaveBeenCalled();
    expect(document.body.textContent).toContain('Leave Without Saving?');

    const stayBtn = Array.from(document.body.querySelectorAll('button')).find(
      (b) => b.textContent?.trim() === 'Stay',
    );
    expect(stayBtn).toBeDefined();
    stayBtn!.click();
    await firstNav;
    await flushPromises();
    expect(router.currentRoute.value.path).toBe('/settings/general');

    // Attempt navigation again and confirm leaving
    const secondNav = router.push('/settings/auth');
    await flushPromises();
    document.body.querySelector<HTMLButtonElement>('button[data-confirm]')!.click();
    await secondNav;
    await flushPromises();
    expect(router.currentRoute.value.path).toBe('/settings/auth');

    // Dirty AuthSettingsView and verify ConfirmModal opens on leave
    const sessionInput = wrapper.find('input[type="number"]');
    await sessionInput.setValue('14');
    await flushPromises();

    const authLeaveNav = router.push('/other');
    await flushPromises();
    expect(confirmSpy).not.toHaveBeenCalled();
    expect(document.body.textContent).toContain('You have unsaved authentication changes.');

    document.body.querySelector<HTMLButtonElement>('button[data-confirm]')!.click();
    await authLeaveNav;
    await flushPromises();
    expect(router.currentRoute.value.path).toBe('/other');

    wrapper.unmount();
  });
});
