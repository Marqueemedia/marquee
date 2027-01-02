<script setup lang="ts">
/**
 * Public sign-in view supporting local credentials, OIDC, Plex PIN, and Jellyfin auth (`/login`).
 *
 * Uses `useAuthStore` and `useShellStore` to authenticate users and redirect to sanitized
 * internal targets after login. Public route (`meta.public`, no AppShell chrome).
 */
import { computed, onBeforeUnmount, onMounted, ref } from 'vue';
import { useRoute, useRouter } from 'vue-router';
import { useI18n } from 'vue-i18n';
import { ExternalLink, KeyRound, Loader2, Shield } from 'lucide-vue-next';
import MarqueeLogo from '@/components/MarqueeLogo.vue';
import {
  getAuthProviders,
  loginForwardAuth,
  loginJellyfin,
  pollPlexLogin,
  startOidcLogin,
  startPlexLogin,
  type AuthProvidersResponse,
  type PrincipalResponse,
} from '@/api/auth';
import { ApiClientError, apiUrl } from '@/lib/api';
import { isSafeHttpUrl, sanitizeRedirectPath } from '@/lib/navigation';
import { useAuthStore } from '@/stores/auth';
import { useShellStore } from '@/stores/shell';

const { t } = useI18n();
const route = useRoute();
const router = useRouter();
const auth = useAuthStore();
const shell = useShellStore();

const providers = ref<AuthProvidersResponse>({
  local_enabled: true,
  oidc_enabled: false,
  oidc_display_name: null,
  plex_enabled: false,
  jellyfin_enabled: false,
  jellyfin_server_type: null,
  forward_auth_enabled: false,
});

const jellyfinLabel = computed(() => {
  const st = (providers.value.jellyfin_server_type ?? '').trim().toLowerCase();
  if (st === 'emby') return 'Emby';
  if (st === 'jellyfin') return 'Jellyfin';
  return 'Jellyfin / Emby';
});

const mode = ref<'local' | 'jellyfin'>('local');
const username = ref('');
const password = ref('');
const errorMsg = ref('');
const submitting = ref(false);

// Plex PIN / OIDC / Forward-Auth login state
const plexPolling = ref(false);
const plexAuthUrl = ref<string | null>(null);
const oidcStarting = ref(false);
const forwardAuthStarting = ref(false);
let plexTimer: ReturnType<typeof setInterval> | null = null;
let plexPollInFlight = false;
let plexPollSeq = 0;
let isDisposed = false;

const showCredentialsForm = computed(
  () =>
    (mode.value === 'local' && providers.value.local_enabled) ||
    (mode.value === 'jellyfin' && providers.value.jellyfin_enabled),
);

const hasExternalButtons = computed(
  () =>
    providers.value.plex_enabled ||
    providers.value.oidc_enabled ||
    providers.value.forward_auth_enabled,
);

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

async function finishLogin(principal: PrincipalResponse): Promise<void> {
  await auth.verifyAndAdoptSession(principal);
  if (isDisposed) return;
  await shell.initShellTelemetry();
  if (isDisposed) return;
  if (!auth.isAuthenticated) {
    errorMsg.value = t('auth.login.sessionLost');
    return;
  }
  await router.replace(sanitizeRedirectPath(route.query.redirect));
}

async function submit(): Promise<void> {
  if (submitting.value) return;
  stopPlexPolling();
  errorMsg.value = '';
  submitting.value = true;
  try {
    if (mode.value === 'jellyfin') {
      const principal = await loginJellyfin({
        username: username.value.trim(),
        password: password.value,
      });
      if (isDisposed) return;
      await finishLogin(principal);
    } else {
      await auth.login({
        username: username.value.trim(),
        password: password.value,
      });
      if (isDisposed) return;
      await shell.initShellTelemetry();
      if (isDisposed) return;
      if (!auth.isAuthenticated) {
        errorMsg.value = t('auth.login.sessionLost');
        return;
      }
      await router.replace(sanitizeRedirectPath(route.query.redirect));
    }
  } catch (err) {
    if (!isDisposed) {
      errorMsg.value = err instanceof ApiClientError ? err.message : t('auth.login.failed');
    }
  } finally {
    if (!isDisposed) {
      submitting.value = false;
    }
  }
}

async function beginPlexLogin(): Promise<void> {
  stopPlexPolling();
  const seq = plexPollSeq;
  errorMsg.value = '';
  plexPolling.value = true;
  try {
    const pin = await startPlexLogin();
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
        errorMsg.value = 'Plex sign-in timed out. Please try again.';
        return;
      }
      plexPollInFlight = true;
      try {
        const res = await pollPlexLogin(pin.pin_id);
        if (isDisposed || seq !== plexPollSeq) return;
        if (res.authorized && res.principal) {
          stopPlexPolling();
          await finishLogin(res.principal);
        }
      } catch (err) {
        if (isDisposed || seq !== plexPollSeq) return;
        if (err instanceof ApiClientError && err.status === 429) {
          skipTicks = 2;
          return;
        }
        stopPlexPolling();
        errorMsg.value = err instanceof ApiClientError ? err.message : 'Plex sign-in failed.';
      } finally {
        if (seq === plexPollSeq) plexPollInFlight = false;
      }
    }, 3500);
  } catch (err) {
    if (isDisposed || seq !== plexPollSeq) return;
    stopPlexPolling();
    errorMsg.value = err instanceof ApiClientError ? err.message : 'Unable to start Plex sign-in.';
  }
}

async function beginOidcLogin(): Promise<void> {
  if (oidcStarting.value) return;
  stopPlexPolling();
  errorMsg.value = '';
  oidcStarting.value = true;
  try {
    const redirectTarget = sanitizeRedirectPath(route.query.redirect);
    try {
      if (redirectTarget && redirectTarget !== '/') {
        sessionStorage.setItem('marquee_oidc_redirect', redirectTarget);
      } else {
        sessionStorage.removeItem('marquee_oidc_redirect');
      }
    } catch {
      // Ignore storage quota / privacy mode failures
    }
    const callbackUrl = new URL(apiUrl('/auth/oidc/callback'), window.location.origin).toString();
    const res = await startOidcLogin(callbackUrl);
    if (isDisposed) return;
    if (!isSafeHttpUrl(res.authorize_url)) {
      throw new Error('Server returned an invalid SSO authorization URL.');
    }
    window.location.href = res.authorize_url;
  } catch (err) {
    if (!isDisposed) {
      errorMsg.value = err instanceof ApiClientError ? err.message : 'Unable to start SSO login.';
      oidcStarting.value = false;
    }
  }
}

async function beginForwardAuthLogin(silent = false): Promise<void> {
  if (forwardAuthStarting.value) return;
  stopPlexPolling();
  if (!silent) errorMsg.value = '';
  forwardAuthStarting.value = true;
  try {
    const principal = await loginForwardAuth();
    if (isDisposed) return;
    await finishLogin(principal);
  } catch (err) {
    if (
      !isDisposed &&
      (!silent || (err instanceof ApiClientError && err.code === 'session_cookie_rejected'))
    ) {
      errorMsg.value =
        err instanceof ApiClientError ? err.message : 'Forward-Auth sign-in failed.';
    }
  } finally {
    if (!isDisposed) {
      forwardAuthStarting.value = false;
    }
  }
}

onMounted(async () => {
  try {
    const p = await getAuthProviders();
    if (isDisposed) return;
    providers.value = p;
    if (!p.local_enabled && p.jellyfin_enabled) {
      mode.value = 'jellyfin';
    }
    if (
      p.forward_auth_enabled &&
      route.query.logged_out !== '1' &&
      route.query.reason !== 'expired'
    ) {
      await beginForwardAuthLogin(true);
    }
  } catch {
    // Fallback to local login
  }
});
</script>

<template>
  <div class="flex min-h-dvh items-center justify-center bg-bg px-4 py-8 text-fg">
    <div class="w-full max-w-sm border border-border-strong bg-card rounded-ui overflow-hidden">
      <div class="border-b border-border bg-rail px-5 py-4 text-rail-fg">
        <MarqueeLogo />
      </div>

      <div class="p-5 space-y-4">
        <div>
          <h1 class="text-base font-semibold tracking-tight text-fg">
            {{ t('auth.login.title') }}
          </h1>
          <p class="mt-1 text-xs text-muted">
            {{ t('auth.login.subtitle') }}
          </p>
        </div>

        <div
          v-if="errorMsg"
          role="alert"
          class="border border-err/50 bg-err-soft px-3 py-2 text-xs text-err rounded-ui"
        >
          {{ errorMsg }}
        </div>

        <!-- Local vs Jellyfin/Emby credentials switcher -->
        <div
          v-if="providers.local_enabled && providers.jellyfin_enabled"
          class="grid grid-cols-2 gap-1.5 rounded-ui border border-border bg-bg p-1"
        >
          <button
            type="button"
            class="h-8 rounded-ui text-xs font-medium transition-colors cursor-pointer"
            :class="mode === 'local' ? 'bg-card text-fg font-semibold border border-border-strong' : 'text-muted hover:text-fg'"
            @click="mode = 'local'"
          >
            Marquee Account
          </button>
          <button
            type="button"
            class="h-8 rounded-ui text-xs font-medium transition-colors cursor-pointer"
            :class="mode === 'jellyfin' ? 'bg-card text-fg font-semibold border border-border-strong' : 'text-muted hover:text-fg'"
            @click="mode = 'jellyfin'"
          >
            {{ jellyfinLabel }}
          </button>
        </div>

        <form v-if="showCredentialsForm" class="space-y-4" @submit.prevent="submit">
          <div class="space-y-1.5">
            <label for="login-username" class="block text-xs font-medium text-fg">
              {{ mode === 'jellyfin' ? `${jellyfinLabel} Username` : t('auth.login.username') }}
            </label>
            <input
              id="login-username"
              v-model="username"
              name="username"
              type="text"
              autocomplete="username"
              required
              class="field text-base sm:text-sm"
            />
          </div>

          <div class="space-y-1.5">
            <label for="login-password" class="block text-xs font-medium text-fg">
              {{ t('auth.login.password') }}
            </label>
            <input
              id="login-password"
              v-model="password"
              name="password"
              type="password"
              autocomplete="current-password"
              required
              class="field text-base sm:text-sm"
            />
          </div>

          <button
            type="submit"
            :disabled="submitting"
            class="btn btn-primary w-full"
          >
            <Loader2 v-if="submitting" class="h-3.5 w-3.5 animate-spin" />
            <span>
              {{
                submitting
                  ? t('auth.login.signingIn')
                  : mode === 'jellyfin'
                    ? `Sign in with ${jellyfinLabel}`
                    : t('auth.login.submit')
              }}
            </span>
          </button>
        </form>

        <!-- External Identity Providers (Plex & OIDC) -->
        <div v-if="hasExternalButtons" class="space-y-2.5 pt-1">
          <div v-if="showCredentialsForm" class="relative flex items-center py-1">
            <div class="flex-grow border-t border-border"></div>
            <span class="mx-3 font-mono text-[10px] uppercase text-muted">OR</span>
            <div class="flex-grow border-t border-border"></div>
          </div>

          <button
            v-if="providers.plex_enabled"
            type="button"
            class="btn w-full"
            :disabled="plexPolling"
            @click="beginPlexLogin"
          >
            <Loader2 v-if="plexPolling" class="h-3.5 w-3.5 animate-spin" />
            <KeyRound v-else class="h-3.5 w-3.5" />
            <span>{{ plexPolling ? 'Waiting for Plex sign-in…' : 'Sign in with Plex' }}</span>
          </button>

          <div
            v-if="plexPolling && plexAuthUrl && isSafeHttpUrl(plexAuthUrl)"
            class="flex items-center justify-between gap-2 rounded-ui border border-border bg-bg px-3 py-2 text-xs"
          >
            <span class="text-muted">Popup blocked?</span>
            <a :href="plexAuthUrl" target="_blank" rel="noopener noreferrer" class="btn btn-sm">
              <ExternalLink class="h-3.5 w-3.5" />
              <span>Open Plex</span>
            </a>
          </div>

          <button
            v-if="providers.oidc_enabled"
            type="button"
            class="btn w-full"
            :disabled="oidcStarting"
            @click="beginOidcLogin"
          >
            <Loader2 v-if="oidcStarting" class="h-3.5 w-3.5 animate-spin" />
            <Shield v-else class="h-3.5 w-3.5" />
            <span>Sign in with {{ providers.oidc_display_name || 'SSO' }}</span>
          </button>

          <button
            v-if="providers.forward_auth_enabled"
            type="button"
            class="btn w-full"
            :disabled="forwardAuthStarting"
            @click="beginForwardAuthLogin(false)"
          >
            <Loader2 v-if="forwardAuthStarting" class="h-3.5 w-3.5 animate-spin" />
            <Shield v-else class="h-3.5 w-3.5" />
            <span>{{ forwardAuthStarting ? 'Signing in via Proxy…' : 'Sign in with Forward-Auth' }}</span>
          </button>
        </div>
      </div>
    </div>
  </div>
</template>
