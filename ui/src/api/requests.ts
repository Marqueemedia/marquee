/**
 * Media requests, rolling quotas, request settings, role/user request policies, and shareable invites.
 */
import { api, type Operation, type QueryParams, type Schema } from '@/lib/http';

export type RequestStatus = Schema<'RequestStatus'>;
export type RequestSource = Schema<'RequestSource'>;
export type TvQuotaMode = Schema<'TvQuotaMode'>;
export type MediaRequestResponse = Schema<'MediaRequestResponse'>;
export type RequestSeasonResponse = Schema<'RequestSeasonResponse'>;
export type PaginatedMediaRequestResponse = Schema<'Paginated_MediaRequestResponse'>;
export type RequestSummaryResponse = Schema<'RequestSummaryResponse'>;
export type QuotaBucketUsageResponse = Schema<'QuotaBucketUsageResponse'>;
export type UserQuotaStatusResponse = Schema<'UserQuotaStatusResponse'>;
export type GrantedProfileOptionResponse = Schema<'GrantedProfileOptionResponse'>;
export type SeasonRequestOptionStatusDto = Schema<'SeasonRequestOptionStatusDto'>;
export type SeasonProfileStatusResponse = Schema<'SeasonProfileStatusResponse'>;
export type SeasonRequestOptionResponse = Schema<'SeasonRequestOptionResponse'>;
export type RequestOptionsResponse = Schema<'RequestOptionsResponse'>;
export type CreateRequestBody = Schema<'CreateRequestBody'>;
export type UpdateRequestBody = Schema<'UpdateRequestBody'>;
export type BulkRequestActionDto = Schema<'BulkRequestActionDto'>;
export type BulkRequestActionBody = Schema<'BulkRequestActionBody'>;
export type BulkRequestActionItemResponse = Schema<'BulkRequestActionItemResponse'>;
export type BulkRequestActionResponse = Schema<'BulkRequestActionResponse'>;
export type RequesterOptionResponse = Schema<'RequesterOptionResponse'>;
export type ApproveRequestBody = Schema<'ApproveRequestBody'>;
export type DeclineRequestBody = Schema<'DeclineRequestBody'>;
export type RequestSettingsResponse = Schema<'RequestSettingsResponse'>;
export type UpdateRequestSettingsBody = Schema<'UpdateRequestSettingsBody'>;
export type RoleProfileGrantSpec = Schema<'RoleProfileGrantSpec'>;
export type UserProfileGrantOverrideSpec = Schema<'UserProfileGrantOverrideSpec'>;
export type QuotaOverrideSpec = Schema<'QuotaOverrideSpec'>;
export type RoleRequestPolicyResponse = Schema<'RoleRequestPolicyResponse'>;
export type UpdateRoleRequestPolicyBody = Schema<'UpdateRoleRequestPolicyBody'>;
export type UserRequestPolicyResponse = Schema<'UserRequestPolicyResponse'>;
export type UpdateUserRequestPolicyBody = Schema<'UpdateUserRequestPolicyBody'>;
export type UserRequestPreferencesResponse = Schema<'UserRequestPreferencesResponse'>;
export type UpdateUserRequestPreferencesBody = Schema<'UpdateUserRequestPreferencesBody'>;
export type InviteStatusDto = Schema<'InviteStatusDto'>;
export type InviteEmailStatusResponse = Schema<'InviteEmailStatusResponse'>;
export type UserInviteResponse = Schema<'UserInviteResponse'>;
export type CreateInviteBody = Schema<'CreateInviteBody'>;

export type ListRequestsQuery = NonNullable<QueryParams<Operation<'/api/v1/requests', 'get'>>>;
export type RequestOptionsQuery = NonNullable<
  QueryParams<Operation<'/api/v1/requests/options', 'get'>>
>;

export function listRequests(
  query?: ListRequestsQuery,
  signal?: AbortSignal,
): Promise<PaginatedMediaRequestResponse> {
  return api.get('/api/v1/requests', { query, signal });
}

export function getRequestsSummary(signal?: AbortSignal): Promise<RequestSummaryResponse> {
  return api.get('/api/v1/requests/summary', { signal });
}

export function getMyRequestQuota(signal?: AbortSignal): Promise<UserQuotaStatusResponse> {
  return api.get('/api/v1/requests/quota', { signal });
}

export function getRequestOptions(
  query: RequestOptionsQuery,
  signal?: AbortSignal,
): Promise<RequestOptionsResponse> {
  return api.get('/api/v1/requests/options', { query, signal });
}

export function getRequest(id: string, signal?: AbortSignal): Promise<MediaRequestResponse> {
  return api.get('/api/v1/requests/{id}', { path: { id }, signal });
}

export function createRequest(body: CreateRequestBody): Promise<MediaRequestResponse> {
  return api.post('/api/v1/requests', { body });
}

export function updateRequest(
  id: string,
  body: UpdateRequestBody,
): Promise<MediaRequestResponse> {
  return api.put('/api/v1/requests/{id}', { path: { id }, body });
}

export function bulkRequestAction(
  body: BulkRequestActionBody,
): Promise<BulkRequestActionResponse> {
  return api.post('/api/v1/requests/bulk', { body });
}

export function listRequestRequesters(
  signal?: AbortSignal,
): Promise<RequesterOptionResponse[]> {
  return api.get('/api/v1/requests/requesters', { signal });
}

export function approveRequest(
  id: string,
  body: ApproveRequestBody = {},
): Promise<MediaRequestResponse> {
  return api.post('/api/v1/requests/{id}/approve', { path: { id }, body });
}

export function declineRequest(
  id: string,
  body: DeclineRequestBody = {},
): Promise<MediaRequestResponse> {
  return api.post('/api/v1/requests/{id}/decline', { path: { id }, body });
}

export function retryRequest(id: string): Promise<MediaRequestResponse> {
  return api.post('/api/v1/requests/{id}/retry', { path: { id } });
}

export async function cancelOrDeleteRequest(id: string): Promise<void> {
  await api.delete('/api/v1/requests/{id}', { path: { id } });
}

export function getRequestSettings(signal?: AbortSignal): Promise<RequestSettingsResponse> {
  return api.get('/api/v1/settings/requests', { signal });
}

export function updateRequestSettings(
  body: UpdateRequestSettingsBody,
): Promise<RequestSettingsResponse> {
  return api.put('/api/v1/settings/requests', { body });
}

export function listRoleRequestPolicies(
  signal?: AbortSignal,
): Promise<RoleRequestPolicyResponse[]> {
  return api.get('/api/v1/iam/roles/request-policies', { signal });
}

export function getRoleRequestPolicy(
  id: string,
  signal?: AbortSignal,
): Promise<RoleRequestPolicyResponse> {
  return api.get('/api/v1/iam/roles/{id}/request-policy', { path: { id }, signal });
}

export function putRoleRequestPolicy(
  id: string,
  body: UpdateRoleRequestPolicyBody,
): Promise<RoleRequestPolicyResponse> {
  return api.put('/api/v1/iam/roles/{id}/request-policy', { path: { id }, body });
}

export function listUserRequestPolicies(
  signal?: AbortSignal,
): Promise<UserRequestPolicyResponse[]> {
  return api.get('/api/v1/iam/users/request-policies', { signal });
}

export function getUserRequestPolicy(
  id: string,
  signal?: AbortSignal,
): Promise<UserRequestPolicyResponse> {
  return api.get('/api/v1/iam/users/{id}/request-policy', { path: { id }, signal });
}

export function putUserRequestPolicy(
  id: string,
  body: UpdateUserRequestPolicyBody,
): Promise<UserRequestPolicyResponse> {
  return api.put('/api/v1/iam/users/{id}/request-policy', { path: { id }, body });
}

export function getAccountRequestPreferences(
  signal?: AbortSignal,
): Promise<UserRequestPreferencesResponse> {
  return api.get('/api/v1/account/request-preferences', { signal });
}

export function putAccountRequestPreferences(
  body: UpdateUserRequestPreferencesBody,
): Promise<UserRequestPreferencesResponse> {
  return api.put('/api/v1/account/request-preferences', { body });
}

export function getInviteEmailStatus(signal?: AbortSignal): Promise<InviteEmailStatusResponse> {
  return api.get('/api/v1/invites/email-status', { signal });
}

export function listInvites(signal?: AbortSignal): Promise<UserInviteResponse[]> {
  return api.get('/api/v1/invites', { signal });
}

export function createInvite(body: CreateInviteBody): Promise<UserInviteResponse> {
  return api.post('/api/v1/invites', { body });
}

export async function revokeInvite(id: string): Promise<void> {
  await api.delete('/api/v1/invites/{id}', { path: { id } });
}
