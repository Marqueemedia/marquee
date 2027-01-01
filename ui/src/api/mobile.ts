/**
 * Mobile companion push settings, device registrations, notification preferences, and inbox API wrappers.
 */
import { api, type Operation, type QueryParams, type Schema } from '@/lib/http';

export type MobileSettingsResponse = Schema<'MobileSettingsResponse'>;
export type UpdateMobileSettingsBody = Schema<'UpdateMobileSettingsBody'>;
export type PushDeviceDto = Schema<'PushDeviceDto'>;
export type TestPushResponse = Schema<'TestPushResponse'>;
export type PushPreferencesDto = Schema<'PushPreferencesDto'>;
export type UpdatePushPreferencesBody = Schema<'UpdatePushPreferencesBody'>;
export type MobileNotificationDto = Schema<'MobileNotificationDto'>;
export type MobileInboxPageResponse = Schema<'MobileInboxPageResponse'>;
export type MarkInboxReadBody = Schema<'MarkInboxReadBody'>;
export type MarkInboxReadResponse = Schema<'MarkInboxReadResponse'>;
export type MobileInboxQuery = QueryParams<Operation<'/api/v1/mobile/inbox', 'get'>>;

export function getMobileSettings(): Promise<MobileSettingsResponse> {
  return api.get('/api/v1/settings/mobile');
}

export function putMobileSettings(body: UpdateMobileSettingsBody): Promise<MobileSettingsResponse> {
  return api.put('/api/v1/settings/mobile', { body });
}

export function listMobilePushDevices(): Promise<PushDeviceDto[]> {
  return api.get('/api/v1/mobile/devices');
}

export async function deleteMobilePushDevice(id: string | number): Promise<void> {
  await api.delete('/api/v1/mobile/devices/{id}', {
    path: { id: Number(id) },
  });
}

export function sendMobileTestPush(id: string | number): Promise<TestPushResponse> {
  return api.post('/api/v1/mobile/devices/{id}/test', {
    path: { id: Number(id) },
  });
}

export function getMobilePushPreferences(): Promise<PushPreferencesDto> {
  return api.get('/api/v1/mobile/preferences');
}

export function putMobilePushPreferences(
  body: UpdatePushPreferencesBody,
): Promise<PushPreferencesDto> {
  return api.put('/api/v1/mobile/preferences', { body });
}

export function listMobileInbox(query?: MobileInboxQuery): Promise<MobileInboxPageResponse> {
  return api.get('/api/v1/mobile/inbox', { query });
}

export function markMobileInboxRead(body: MarkInboxReadBody): Promise<MarkInboxReadResponse> {
  return api.post('/api/v1/mobile/inbox/read', { body });
}
