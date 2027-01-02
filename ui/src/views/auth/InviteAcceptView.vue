<script setup lang="ts">
/**
 * Public user-invitation redemption view (`/invite/:code`).
 *
 * Previews an invite code and completes local, Plex, Jellyfin, or OIDC sign-up/linking,
 * adopting the resulting session via `useAuthStore` and initializing `useShellStore`.
 * Public route (`meta.public`, no AppShell chrome).
 */
import { computed, onBeforeUnmount, ref, watch } from 'vue';
import { RouterLink, useRouter } from 'vue-router';
import {
  AlertCircle,
  ExternalLink,
  Film,
  KeyRound,
  Loader2,
  ShieldCheck,
  UserPlus,
} from 'lucide-vue-next';
import {
  acceptLocalInvite,
  pollPlexInvite,
  previewInvite,
  startPlexInvite,
  type PrincipalResponse,
  type PublicInvitePreviewResponse,
} from '@/api/auth';
import { i18n } from '@/i18n';
import { ApiClientError } from '@/lib/api';
import { isSafeHttpUrl } from '@/lib/navigation';
import { useAuthStore } from '@/stores/auth';
import { useShellStore } from '@/stores/shell';

const props = defineProps<{
  code: string;
}>();

const router = useRouter();
const auth = useAuthStore();
const shell = useShellStore();

const loading = ref(true);
const invite = ref<PublicInvitePreviewResponse | null>(null);
const loadError = ref('');
const actionError = ref('');

const username = ref('');
const email = ref('');
const password = ref('');
const confirmPassword = ref('');
const submittingLocal = ref(false);

const plexPolling = ref(false);
const plexAuthUrl = ref<string | null>(null);
let plexTimer: ReturnType<typeof setInterval> | null = null;
let plexPollInFlight = false;
let plexPollSeq = 0;
let loadSeq = 0;
let isDisposed = false;

const invalidReason = computed(() => {
  if (loadError.value) return loadError.value;
  if (!invite.value) return 'This invite link could not be found.';
  if (invite.value.valid) return '';
  if (invite.value.status === 'active' && invite.value.is_plex_targeted && !invite.value.allow_plex) {
    return 'Plex authentication is currently disabled — ask your server admin to enable Plex sign-in to redeem this invite.';
  }
  switch (invite.value.status) {
    case 'revoked':
      return 'This invite link has been revoked by an administrator.';
    case 'expired':
      return 'This invite link has expired.';
    case 'used_up':
      return 'This invite link has reached its maximum number of uses.';
    default:
      return 'This invite link is no longer valid.';
  }
});

function stopPlexPolling(): void {
  plexPollSeq += 1;
  if (plexTimer) {
    clearInterval(plexTimer);
    plexTimer = null;
  }
  plexPolling.value = false;
  plexPollInFlight = false;
  plexAuthUrl.value = null;
}

onBeforeUnmount(() => {
  isDisposed = true;
  stopPlexPolling();
});

async function finishOnboarding(principal: PrincipalResponse): Promise<void> {
  await auth.verifyAndAdoptSession(principal);
  if (isDisposed) return;
  await shell.initShellTelemetry();
  if (isDisposed) return;
  if (!auth.isAuthenticated) {
    actionError.value = i18n.global.t('auth.login.sessionLost');
    return;
  }
  await router.replace('/');
}

async function loadInvite(code: string): Promise<void> {
  const seq = ++loadSeq;
  stopPlexPolling();
  loading.value = true;
  loadError.value = '';
  actionError.value = '';
  invite.value = null;
  username.value = '';
  email.value = '';
  password.value = '';
  confirmPassword.value = '';
  try {
    const res = await previewInvite(code);
    if (isDisposed || seq !== loadSeq) return;
    invite.value = res;
    if (res.target_plex_username && !username.value) {
      username.value = res.target_plex_username;
    }
    if (res.target_plex_email && !email.value) {
      email.value = res.target_plex_email;
    }
  } catch (err) {
    if (isDisposed || seq !== loadSeq) return;
    loadError.value =
      err instanceof ApiClientError && err.status === 404
        ? 'This invite link is invalid or no longer exists.'
        : err instanceof ApiClientError
          ? err.message
          : 'Unable to verify invite link.';
  } finally {
    if (!isDisposed && seq === loadSeq) {
      loading.value = false;
    }
  }
}

async function beginPlexAccept(): Promise<void> {
  stopPlexPolling();
  const seq = plexPollSeq;
  actionError.value = '';
  plexPolling.value = true;
  try {
    const pin = await startPlexInvite(props.code);
    if (isDisposed || seq !== plexPollSeq) return;
    if (!isSafeHttpUrl(pin.auth_url)) {
      throw new Error('Server returned an invalid Plex sign-in URL.');
    }
    plexAuthUrl.value = pin.auth_url;
    window.open(pin.auth_url, '_blank', 'noopener,noreferrer');

    const startedAt = Date.now();
    let skipTicks = 0;
    plexTimer = setInterval(async () => {
      if (isDisposed || seq !== plexPollSeq) {
        stopPlexPolling();
        return;
      }
      if (plexPollInFlight) return;
      if (skipTicks > 0) {
        skipTicks -= 1;
        return;
      }
      if (Date.now() - startedAt > 180_000) {
        stopPlexPolling();
        actionError.value = 'Plex sign-in timed out. Please try again.';
        return;
      }
      plexPollInFlight = true;
      try {
        const res = await pollPlexInvite(props.code, pin.pin_id);
        if (isDisposed || seq !== plexPollSeq) return;
        if (res.authorized && res.principal) {
          stopPlexPolling();
          await finishOnboarding(res.principal);
        }
      } catch (err) {
        if (isDisposed || seq !== plexPollSeq) return;
        if (err instanceof ApiClientError && err.status === 429) {
          skipTicks = 2;
          return;
        }
        stopPlexPolling();
        actionError.value =
          err instanceof ApiClientError ? err.message : 'Plex sign-up failed.';
      } finally {
        if (seq === plexPollSeq) plexPollInFlight = false;
      }
    }, 3500);
  } catch (err) {
    if (isDisposed || seq !== plexPollSeq) return;
    stopPlexPolling();
    actionError.value =
      err instanceof ApiClientError ? err.message : 'Unable to start Plex sign-up.';
  }
}

async function submitLocal(): Promise<void> {
  if (submittingLocal.value || plexPolling.value) return;
  actionError.value = '';
  if (password.value !== confirmPassword.value) {
    actionError.value = 'Passwords do not match.';
    return;
  }
  submittingLocal.value = true;
  try {
    const principal = await acceptLocalInvite(props.code, {
      username: username.value.trim(),
      email: email.value.trim() || null,
      password: password.value,
    });
    await finishOnboarding(principal);
  } catch (err) {
    actionError.value =
      err instanceof ApiClientError ? err.message : 'Unable to create account.';
  } finally {
    submittingLocal.value = false;
  }
}

watch(
  () => props.code,
  (code) => {
    void loadInvite(code);
  },
  { immediate: true },
);
</script>

<template>
  <div class="min-h-dvh bg-bg flex items-center justify-center p-4 sm:p-6">
    <div class="w-full max-w-md border border-border bg-card rounded-ui overflow-hidden shadow-sm">
      <header class="border-b border-border bg-obi px-5 py-4 flex items-center justify-between gap-3">
        <div class="flex items-center gap-2.5 min-w-0">
          <div class="flex h-9 w-9 shrink-0 items-center justify-center rounded-ui bg-accent text-accent-fg">
            <Film class="h-4.5 w-4.5" />
          </div>
          <div class="min-w-0">
            <h1 class="text-sm font-semibold text-fg truncate">You're Invited to Marquee</h1>
            <p class="text-[11px] font-mono text-muted truncate">
              {{ invite?.label || 'Media library & requests' }}
            </p>
          </div>
        </div>
        <span
          v-if="invite?.valid"
          class="inline-flex items-center gap-1 rounded-chip border border-accent/40 bg-accent-soft px-2 py-0.5 font-mono text-[10px] font-medium text-accent shrink-0"
        >
          <ShieldCheck class="h-3 w-3" />
          <span>{{ invite.role_name }}</span>
        </span>
      </header>

      <div class="p-5 space-y-4">
        <div v-if="loading" class="py-10 flex flex-col items-center gap-2 text-xs font-mono text-muted">
          <Loader2 class="h-5 w-5 animate-spin text-accent" />
          <span>Verifying invite link…</span>
        </div>

        <div v-else-if="invalidReason" class="space-y-4 py-4 text-center">
          <div class="mx-auto flex h-10 w-10 items-center justify-center rounded-full bg-err-soft text-err">
            <AlertCircle class="h-5 w-5" />
          </div>
          <p class="text-sm text-fg font-medium">{{ invalidReason }}</p>
          <p class="text-xs text-muted">Ask your server admin for a fresh invite link or sign in if you already have an account.</p>
          <RouterLink to="/login" class="btn btn-primary inline-flex">
            Go to Sign In
          </RouterLink>
        </div>

        <template v-else-if="invite">
          <div
            v-if="invite.is_plex_targeted"
            class="rounded-ui border border-accent/30 bg-accent-soft px-3 py-2 text-xs text-fg"
          >
            <template v-if="invite.allow_plex">
              Personal invite reserved for Plex user
              <strong class="font-semibold">{{ invite.target_plex_username || 'your Plex account' }}</strong>.
            </template>
            <template v-else>
              Personal invite reserved for Plex user
              <strong class="font-semibold">{{ invite.target_plex_username || 'your Plex account' }}</strong>.
              Plex authentication is currently disabled — ask your server admin to enable Plex sign-in to redeem this invite.
            </template>
          </div>

          <div
            v-if="actionError"
            role="alert"
            class="flex items-start gap-2 rounded-ui border border-err/40 bg-err-soft px-3 py-2 text-xs text-err"
          >
            <AlertCircle class="h-4 w-4 shrink-0 mt-0.5" />
            <span>{{ actionError }}</span>
          </div>

          <div v-if="invite.allow_plex" class="space-y-2.5">
            <button
              type="button"
              class="btn btn-primary w-full justify-center"
              :disabled="plexPolling || submittingLocal"
              @click="beginPlexAccept"
            >
              <Loader2 v-if="plexPolling" class="h-4 w-4 animate-spin" />
              <KeyRound v-else class="h-4 w-4" />
              <span>{{ plexPolling ? 'Waiting for Plex sign-in…' : 'Continue with Plex' }}</span>
            </button>

            <div
              v-if="plexPolling && plexAuthUrl && isSafeHttpUrl(plexAuthUrl)"
              class="flex flex-wrap items-center justify-between gap-2 rounded-ui border border-border bg-bg px-3 py-2 text-xs"
            >
              <span class="text-muted">Complete sign-in in the Plex tab.</span>
              <div class="flex items-center gap-2">
                <a
                  :href="plexAuthUrl"
                  target="_blank"
                  rel="noopener noreferrer"
                  class="inline-flex items-center gap-1 font-medium text-accent hover:underline"
                >
                  <span>Open Plex</span>
                  <ExternalLink class="h-3 w-3" />
                </a>
                <button type="button" class="text-muted hover:text-fg cursor-pointer" @click="stopPlexPolling">
                  Cancel
                </button>
              </div>
            </div>
            <p class="text-[11px] text-muted text-center">
              Signing up with Plex also connects your Plex Watchlist automatically.
            </p>
          </div>

          <div
            v-if="invite.allow_plex && invite.allow_local"
            class="relative flex items-center py-1"
          >
            <div class="flex-1 border-t border-border" />
            <span class="px-3 font-mono text-[10px] uppercase tracking-wider text-muted">
              or create a local account
            </span>
            <div class="flex-1 border-t border-border" />
          </div>

          <form v-if="invite.allow_local" class="space-y-3" @submit.prevent="submitLocal">
            <div class="space-y-1">
              <label for="invite-username" class="text-xs font-medium text-fg">Username</label>
              <input
                id="invite-username"
                v-model="username"
                type="text"
                required
                minlength="2"
                maxlength="64"
                autocomplete="username"
                class="field w-full text-base sm:text-sm"
                placeholder="Choose a username"
              />
            </div>

            <div class="space-y-1">
              <label for="invite-email" class="text-xs font-medium text-fg">
                Email <span class="text-muted font-normal">(optional)</span>
              </label>
              <input
                id="invite-email"
                v-model="email"
                type="email"
                autocomplete="email"
                class="field w-full text-base sm:text-sm"
                placeholder="you@example.com"
              />
            </div>

            <div class="space-y-1">
              <label for="invite-password" class="text-xs font-medium text-fg">Password</label>
              <input
                id="invite-password"
                v-model="password"
                type="password"
                required
                minlength="8"
                autocomplete="new-password"
                class="field w-full text-base sm:text-sm"
                placeholder="At least 8 characters"
              />
            </div>

            <div class="space-y-1">
              <label for="invite-password-confirm" class="text-xs font-medium text-fg">Confirm Password</label>
              <input
                id="invite-password-confirm"
                v-model="confirmPassword"
                type="password"
                required
                minlength="8"
                autocomplete="new-password"
                class="field w-full text-base sm:text-sm"
                placeholder="Repeat password"
              />
            </div>

            <button
              type="submit"
              class="btn w-full justify-center"
              :class="invite.allow_plex ? '' : 'btn-primary'"
              :disabled="submittingLocal || plexPolling"
            >
              <Loader2 v-if="submittingLocal" class="h-4 w-4 animate-spin" />
              <UserPlus v-else class="h-4 w-4" />
              <span>{{ submittingLocal ? 'Creating Account…' : 'Create Account' }}</span>
            </button>
          </form>

          <div class="pt-2 border-t border-border flex items-center justify-between text-[11px] text-muted">
            <span>Already have an account?</span>
            <RouterLink to="/login" class="font-medium text-accent hover:underline">
              Sign in →
            </RouterLink>
          </div>
        </template>
      </div>
    </div>
  </div>
</template>
