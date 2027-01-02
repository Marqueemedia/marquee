/**
 * Movie Night Matchmaker endpoints (`/api/v1/discover/matchmaker/*`).
 *
 * Exposes read-only household user discovery & Watchlist Venn overlap plus
 * interactive-session ephemeral SSE swipe-room creation, join, voting, and exit.
 */
import { api, type Operation, type QueryParams, type Schema } from '@/lib/http';

export type MatchmakerHouseholdUserResponse = Schema<'MatchmakerHouseholdUserResponse'>;
export type MatchmakerOverlapItemResponse = Schema<'MatchmakerOverlapItemResponse'>;
export type MatchmakerOverlapResponse = Schema<'MatchmakerOverlapResponse'>;
export type MatchmakerVoteChoiceDto = Schema<'MatchmakerVoteChoiceDto'>;
export type CreateMatchmakerRoomBody = Schema<'CreateMatchmakerRoomBody'>;
export type CastMatchmakerVoteBody = Schema<'CastMatchmakerVoteBody'>;
export type MatchmakerParticipantResponse = Schema<'MatchmakerParticipantResponse'>;
export type MatchmakerMatchResponse = Schema<'MatchmakerMatchResponse'>;
export type MatchmakerRoomResponse = Schema<'MatchmakerRoomResponse'>;

export type MatchmakerOverlapQuery = NonNullable<
  QueryParams<Operation<'/api/v1/discover/matchmaker/overlap', 'get'>>
>;

export function getMatchmakerUsers(
  signal?: AbortSignal,
): Promise<MatchmakerHouseholdUserResponse[]> {
  return api.get('/api/v1/discover/matchmaker/users', { signal });
}

export function getMatchmakerOverlap(
  query: MatchmakerOverlapQuery,
  signal?: AbortSignal,
): Promise<MatchmakerOverlapResponse> {
  return api.get('/api/v1/discover/matchmaker/overlap', { query, signal });
}

export function createMatchmakerRoom(
  body: CreateMatchmakerRoomBody,
): Promise<MatchmakerRoomResponse> {
  return api.post('/api/v1/discover/matchmaker/rooms', { body });
}

export function getMatchmakerRoom(
  code: string,
  signal?: AbortSignal,
): Promise<MatchmakerRoomResponse> {
  return api.get('/api/v1/discover/matchmaker/rooms/{code}', { path: { code }, signal });
}

export function joinMatchmakerRoom(code: string): Promise<MatchmakerRoomResponse> {
  return api.post('/api/v1/discover/matchmaker/rooms/{code}/join', { path: { code } });
}

export function voteMatchmakerRoom(
  code: string,
  body: CastMatchmakerVoteBody,
): Promise<MatchmakerRoomResponse> {
  return api.post('/api/v1/discover/matchmaker/rooms/{code}/vote', { path: { code }, body });
}

export async function leaveMatchmakerRoom(code: string): Promise<void> {
  await api.post('/api/v1/discover/matchmaker/rooms/{code}/leave', { path: { code } });
}
