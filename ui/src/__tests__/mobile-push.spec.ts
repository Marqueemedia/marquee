import { describe, expect, it, vi, beforeEach } from 'vitest';
import { flushPromises, mount } from '@vue/test-utils';
import MobilePushSettingsCard from '@/components/settings/MobilePushSettingsCard.vue';
import MobilePushAccountCard from '@/components/account/MobilePushAccountCard.vue';
import PairDeviceModal from '@/components/account/PairDeviceModal.vue';
import * as mobileApi from '@/api/mobile';
import * as securityApi from '@/api/security';

vi.mock('@/api/security', () => ({
  createDevicePair: vi.fn(),
  approveDeviceCode: vi.fn(),
}));

vi.mock('@/api/mobile', () => ({
  getMobileSettings: vi.fn(),
  putMobileSettings: vi.fn(),
  listMobilePushDevices: vi.fn(),
  deleteMobilePushDevice: vi.fn(),
  sendMobileTestPush: vi.fn(),
  getMobilePushPreferences: vi.fn(),
  putMobilePushPreferences: vi.fn(),
}));

describe('MobilePushSettingsCard', () => {
  beforeEach(() => {
    vi.clearAllMocks();
  });

  it('loads settings, adds/removes UnifiedPush origins, and saves', async () => {
    vi.mocked(mobileApi.getMobileSettings).mockResolvedValue({
      push_relay_enabled: true,
      unified_push_allowed_origins: ['https://ntfy.lan:8443'],
      include_mobile_deep_links: false,
      relay_url_configured: false,
      relay_effective_enabled: false,
      relay_auth_configured: false,
    });
    vi.mocked(mobileApi.putMobileSettings).mockResolvedValue({
      push_relay_enabled: false,
      unified_push_allowed_origins: ['https://ntfy.lan:8443', 'http://10.0.0.5:8080'],
      include_mobile_deep_links: true,
      relay_url_configured: false,
      relay_effective_enabled: false,
      relay_auth_configured: false,
    });

    const wrapper = mount(MobilePushSettingsCard);
    await flushPromises();

    expect(wrapper.text()).toContain('Relay URL Unset');
    expect(wrapper.text()).toContain('https://ntfy.lan:8443');

    // Reject origin with path
    const originInput = wrapper.find('#unified-push-origin-input');
    await originInput.setValue('https://bad.lan/topic');
    await wrapper.find('button.btn.shrink-0').trigger('click');
    expect(wrapper.text()).toContain('no path or credentials');

    // Add valid origin
    await originInput.setValue('http://10.0.0.5:8080/');
    await wrapper.find('button.btn.shrink-0').trigger('click');
    expect(wrapper.text()).toContain('http://10.0.0.5:8080');

    const checkboxes = wrapper.findAll('input[type="checkbox"]');
    await checkboxes[0].setValue(false);
    await checkboxes[1].setValue(true);

    await wrapper.find('form').trigger('submit.prevent');
    await flushPromises();

    expect(mobileApi.putMobileSettings).toHaveBeenCalledWith({
      push_relay_enabled: false,
      unified_push_allowed_origins: ['https://ntfy.lan:8443', 'http://10.0.0.5:8080'],
      include_mobile_deep_links: true,
    });
    expect(wrapper.text()).toContain('Saved mobile push settings.');
  });

  it('locks form on load failure and auto-adds typed valid origin on Save', async () => {
    vi.mocked(mobileApi.getMobileSettings).mockRejectedValueOnce(new Error('network down'));
    const failWrapper = mount(MobilePushSettingsCard);
    await flushPromises();
    expect(failWrapper.find('form').exists()).toBe(false);
    expect(failWrapper.text()).toContain('Retry');

    vi.mocked(mobileApi.getMobileSettings).mockResolvedValueOnce({
      push_relay_enabled: true,
      unified_push_allowed_origins: [],
      include_mobile_deep_links: false,
      relay_url_configured: false,
      relay_effective_enabled: false,
      relay_auth_configured: false,
    });
    vi.mocked(mobileApi.putMobileSettings).mockResolvedValueOnce({
      push_relay_enabled: true,
      unified_push_allowed_origins: ['https://ntfy.home:8443'],
      include_mobile_deep_links: false,
      relay_url_configured: false,
      relay_effective_enabled: false,
      relay_auth_configured: false,
    });
    const okWrapper = mount(MobilePushSettingsCard);
    await flushPromises();
    await okWrapper.find('#unified-push-origin-input').setValue('https://ntfy.home:8443');
    await okWrapper.find('form').trigger('submit.prevent');
    await flushPromises();
    expect(mobileApi.putMobileSettings).toHaveBeenCalledWith({
      push_relay_enabled: true,
      unified_push_allowed_origins: ['https://ntfy.home:8443'],
      include_mobile_deep_links: false,
    });
  });
});

describe('MobilePushAccountCard', () => {
  beforeEach(() => {
    vi.clearAllMocks();
  });

  it('lists devices, queues test push, deletes device, and saves quiet hours preferences', async () => {
    vi.mocked(mobileApi.listMobilePushDevices).mockResolvedValue([
      {
        id: 7,
        session_id: 'sess-1',
        is_current_session: true,
        platform: 'ios',
        transport: 'relay',
        push_provider: 'apns',
        apns_environment: 'production',
        has_endpoint_or_token: true,
        has_e2e_key: true,
        app_version: '1.2.0',
        last_error: null,
        last_delivered_at: null,
        created_at: '2026-12-30T10:00:00Z',
        updated_at: '2026-12-30T10:00:00Z',
      },
      {
        id: 8,
        session_id: 'sess-2',
        is_current_session: false,
        platform: 'android',
        transport: 'direct_poll',
        push_provider: 'none',
        apns_environment: 'production',
        has_endpoint_or_token: false,
        has_e2e_key: false,
        app_version: '1.2.0',
        last_error: null,
        last_delivered_at: null,
        created_at: '2026-12-30T10:00:00Z',
        updated_at: '2026-12-30T10:00:00Z',
      },
    ]);
    vi.mocked(mobileApi.getMobilePushPreferences).mockResolvedValue({
      enabled: true,
      categories: {
        request_pending: true,
        request_approved: true,
        request_declined: true,
        request_available: true,
        issue_created: true,
        issue_resolved: true,
        download_failed: true,
        health_issue: true,
        leaving_soon: true,
        matchmaker_invite: true,
        activity_violation: true,
      },
      quiet_hours_start_min: 1320,
      quiet_hours_end_min: 420,
      quiet_hours_tz: 'America/New_York',
      updated_at: '2026-12-30T10:00:00Z',
    });
    vi.mocked(mobileApi.sendMobileTestPush).mockResolvedValue({
      queued: true,
      notification_id: 99,
      device_id: 7,
    });
    vi.mocked(mobileApi.deleteMobilePushDevice).mockResolvedValue();
    vi.mocked(mobileApi.putMobilePushPreferences).mockResolvedValue({
      enabled: true,
      categories: {
        request_pending: false,
        request_approved: true,
        request_declined: true,
        request_available: true,
        issue_created: true,
        issue_resolved: true,
        download_failed: true,
        health_issue: true,
        leaving_soon: true,
        matchmaker_invite: true,
        activity_violation: true,
      },
      quiet_hours_start_min: 1350,
      quiet_hours_end_min: 450,
      quiet_hours_tz: 'America/New_York',
      updated_at: '2026-12-30T12:00:00Z',
    });

    const wrapper = mount(MobilePushAccountCard, {
      global: {
        stubs: {
          ConfirmModal: {
            props: ['open'],
            emits: ['confirm', 'close'],
            template: '<div v-if="open"><button data-test="confirm-remove" @click="$emit(\'confirm\')">Confirm</button></div>',
          },
        },
      },
    });
    await flushPromises();

    expect(wrapper.text()).toContain('2 / 10 devices');
    expect(wrapper.text()).toContain('iOS · Relay');
    expect(wrapper.text()).toContain('Android · Direct Poll');

    const testBtns = wrapper.findAll('button').filter((b) => b.text().includes('Test Push'));
    expect(testBtns).toHaveLength(2);
    expect(testBtns[0].attributes('disabled')).toBeUndefined();
    expect(testBtns[1].attributes('disabled')).toBeDefined();

    await testBtns[0].trigger('click');
    await flushPromises();
    expect(mobileApi.sendMobileTestPush).toHaveBeenCalledWith(7);
    expect(wrapper.text()).toContain('Test push queued for iOS device #7.');

    // Update quiet hours and save preferences
    const timeInputs = wrapper.findAll('input[type="time"]');
    expect((timeInputs[0].element as HTMLInputElement).value).toBe('22:00');
    expect((timeInputs[1].element as HTMLInputElement).value).toBe('07:00');
    await timeInputs[0].setValue('22:30');
    await timeInputs[1].setValue('07:30');

    const catCheckboxes = wrapper.findAll('form input[type="checkbox"]');
    // Index 0 = master enabled, index 1 = request_pending
    await catCheckboxes[1].setValue(false);

    await wrapper.find('form').trigger('submit.prevent');
    await flushPromises();

    expect(mobileApi.putMobilePushPreferences).toHaveBeenCalledWith(
      expect.objectContaining({
        enabled: true,
        quiet_hours_start_min: 1350,
        quiet_hours_end_min: 450,
        quiet_hours_tz: 'America/New_York',
        categories: expect.objectContaining({ request_pending: false }),
      }),
    );

    // Delete device via confirm modal
    await wrapper.find('button[aria-label="Remove push device 8"]').trigger('click');
    await wrapper.find('[data-test="confirm-remove"]').trigger('click');
    await flushPromises();
    expect(mobileApi.deleteMobilePushDevice).toHaveBeenCalledWith(8);
    expect(wrapper.text()).toContain('1 / 10 devices');
  });
});

describe('PairDeviceModal', () => {
  beforeEach(() => {
    vi.clearAllMocks();
  });

  it('renders QR SVG, clickable marquee-pair deep link, and submits device code approval', async () => {
    const deepLink =
      'marquee-pair://v1?url=https%3A%2F%2Fhome.example.com%2Fmarquee&code=ABCD-EFGH&instance_id=0195f3c8-7a2e-7b31-9d4f-8e2c1a0b3c4d';
    vi.mocked(securityApi.createDevicePair).mockResolvedValue({
      code: 'ABCD-EFGH',
      qr_payload: deepLink,
      expires_at: new Date(Date.now() + 5 * 60_000).toISOString(),
    });
    vi.mocked(securityApi.approveDeviceCode).mockResolvedValue(undefined);

    const wrapper = mount(PairDeviceModal, {
      props: { open: false },
      global: {
        stubs: {
          ArchitecturalModal: {
            props: ['open'],
            template: '<div v-if="open"><slot /></div>',
          },
        },
      },
    });

    await wrapper.setProps({ open: true });
    await flushPromises();

    expect(securityApi.createDevicePair).toHaveBeenCalledTimes(1);
    expect(wrapper.find('svg[aria-label="Mobile device pairing QR code"]').exists()).toBe(true);
    expect(wrapper.text()).toContain('ABCD-EFGH');
    const link = wrapper.find('a');
    expect(link.exists()).toBe(true);
    expect(link.attributes('href')).toBe(deepLink);
    expect(link.text()).toContain('Open in Marquee App');

    // Switch to Enter Code tab and approve
    const enterCodeBtn = wrapper.findAll('button').find((b) => b.text().includes('Enter Code'));
    expect(enterCodeBtn).toBeDefined();
    await enterCodeBtn!.trigger('click');
    await wrapper.find('input[placeholder="ABC-123"]').setValue('ABC-123');
    const approveBtn = wrapper.findAll('button').find((b) => b.text().trim() === 'Approve Device');
    expect(approveBtn).toBeDefined();
    await approveBtn!.trigger('click');
    await flushPromises();

    expect(securityApi.approveDeviceCode).toHaveBeenCalledWith('ABC-123', true);
    wrapper.unmount();
  });
});
