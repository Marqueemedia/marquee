<script setup lang="ts">
/**
 * Public OpenID Connect callback handler view (`/auth/oidc/callback`).
 *
 * Exchanges OIDC authorization code/state parameters with `/api/v1/auth/oidc/callback`,
 * adopts the authenticated principal via `useAuthStore`, and redirects into the app.
 * Public route (`meta.public`, no AppShell chrome).
 */
import { onMounted, ref } from 'vue';
import { useRoute, useRouter } from 'vue-router';
import MarqueeLogo from '@/components/MarqueeLogo.vue';
import { completeOidcCallback } from '@/api/auth';
import { i18n } from '@/i18n';
import { ApiClientError } from '@/lib/api';
import { sanitizeRedirectPath } from '@/lib/navigation';
import { useAuthStore } from '@/stores/auth';
import { useShellStore } from '@/stores/shell';

const route = useRoute();
const router = useRouter();
const auth = useAuthStore();
const shell = useShellStore();

const status = ref<'loading' | 'error'>('loading');
const errorMessage = ref('');

onMounted(async () => {
  const idpError = typeof route.query.error === 'string' ? route.query.error : '';
  const idpDesc =
    typeof route.query.error_description === 'string' ? route.query.error_description : '';
  if (idpError) {
    status.value = 'error';
    errorMessage.value = idpDesc ? `${idpError}: ${idpDesc}` : idpError;
    return;
  }

  const state = typeof route.query.state === 'string' ? route.query.state : '';
  const code = typeof route.query.code === 'string' ? route.query.code : '';
  if (typeof window !== 'undefined' && window.history?.replaceState) {
    window.history.replaceState({}, '', window.location.pathname);
  }
  if (!state || !code) {
    status.value = 'error';
    errorMessage.value = 'Missing OIDC state or authorization code in callback URL.';
    return;
  }

  try {
    const principal = await completeOidcCallback(state, code);
    await auth.verifyAndAdoptSession(principal);
    await shell.initShellTelemetry();
    if (!auth.isAuthenticated) {
      status.value = 'error';
      errorMessage.value = i18n.global.t('auth.login.sessionLost');
      return;
    }
    let storedRedirect: string | null = null;
    try {
      storedRedirect = sessionStorage.getItem('marquee_oidc_redirect');
      sessionStorage.removeItem('marquee_oidc_redirect');
    } catch {
      storedRedirect = null;
    }
    await router.replace(sanitizeRedirectPath(storedRedirect));
  } catch (err) {
    status.value = 'error';
    errorMessage.value =
      err instanceof ApiClientError
        ? err.message
        : 'Single sign-on failed. Please try signing in again.';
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
        <template v-if="status === 'loading'">
          <div class="space-y-1">
            <h1 class="text-base font-semibold tracking-tight text-fg">
              Completing Single Sign-On
            </h1>
            <p class="text-xs text-muted">
              Verifying your identity provider response and establishing your session...
            </p>
          </div>
          <div class="h-1 w-full overflow-hidden bg-obi rounded-ui">
            <div class="h-full w-1/2 animate-pulse bg-accent" />
          </div>
        </template>

        <template v-else>
          <div class="space-y-1">
            <h1 class="text-base font-semibold tracking-tight text-fg">
              Single Sign-On Failed
            </h1>
            <p class="text-xs text-muted">
              We could not complete your OIDC sign-in request.
            </p>
          </div>
          <div
            role="alert"
            class="border border-err/50 bg-err-soft px-3 py-2 text-xs text-err rounded-ui break-words"
          >
            {{ errorMessage }}
          </div>
          <button
            type="button"
            class="h-10 sm:h-9 w-full bg-accent text-xs font-semibold text-accent-fg rounded-ui cursor-pointer"
            @click="router.replace('/login')"
          >
            Back to Sign In
          </button>
        </template>
      </div>
    </div>
  </div>
</template>
