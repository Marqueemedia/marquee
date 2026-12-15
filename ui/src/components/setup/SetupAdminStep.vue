<script setup lang="ts">
import { computed, ref } from 'vue';
import {
  ArrowLeft,
  ArrowRight,
  Check,
  Eye,
  EyeOff,
  Loader2,
  Sparkles,
  Zap,
} from 'lucide-vue-next';

export type WizardMode = 'quick' | 'full';

defineProps<{
  phase: 'welcome' | 'admin';
  adminError: string;
  creatingAdmin: boolean;
}>();

const wizardMode = defineModel<WizardMode>('wizardMode', { required: true });

const emit = defineEmits<{
  proceedToAdmin: [];
  backToWelcome: [];
  submitAdmin: [payload: { username: string; email: string | null; password: string }];
}>();

const username = ref('');
const email = ref('');
const password = ref('');
const confirmPassword = ref('');
const showPassword = ref(false);
const showConfirmPassword = ref(false);
const localError = ref('');

const passwordMismatch = computed(
  () => confirmPassword.value.length > 0 && password.value !== confirmPassword.value,
);
const passwordMatched = computed(
  () => confirmPassword.value.length > 0 && password.value === confirmPassword.value,
);

function handleSubmit(): void {
  localError.value = '';
  if (password.value !== confirmPassword.value) {
    localError.value = 'Passwords do not match.';
    return;
  }
  emit('submitAdmin', {
    username: username.value.trim(),
    email: email.value.trim() || null,
    password: password.value,
  });
}
</script>

<template>
  <!-- Phase 1: Welcome & Mode Picker -->
  <div v-if="phase === 'welcome'" class="p-6 space-y-5">
    <div class="space-y-1.5">
      <div class="micro-label">FIRST-RUN SETUP</div>
      <h1 class="text-xl font-semibold tracking-tight text-fg">Welcome to Marquee v2</h1>
      <p class="text-sm text-muted">
        Create your administrator account and optionally walk through configuring TMDB, libraries, download clients, indexers, and media servers.
      </p>
    </div>

    <div class="grid grid-cols-1 sm:grid-cols-2 gap-3">
      <button
        type="button"
        class="text-left p-4 border rounded-ui space-y-1.5 cursor-pointer transition-colors"
        :class="wizardMode === 'quick' ? 'border-accent bg-obi' : 'border-border bg-bg hover:border-border-strong'"
        @click="wizardMode = 'quick'"
      >
        <div class="flex items-center gap-2 text-sm font-semibold text-fg">
          <Zap class="h-4 w-4 text-accent" />
          <span>Quick Setup</span>
        </div>
        <p class="text-xs text-muted">Admin account, TMDB metadata, and your first media libraries.</p>
      </button>

      <button
        type="button"
        class="text-left p-4 border rounded-ui space-y-1.5 cursor-pointer transition-colors"
        :class="wizardMode === 'full' ? 'border-accent bg-obi' : 'border-border bg-bg hover:border-border-strong'"
        @click="wizardMode = 'full'"
      >
        <div class="flex items-center gap-2 text-sm font-semibold text-fg">
          <Sparkles class="h-4 w-4 text-accent" />
          <span>Full Guided Setup</span>
        </div>
        <p class="text-xs text-muted">Complete stack: Metadata, Libraries, Download Clients, Indexers, and Media Servers.</p>
      </button>
    </div>

    <div class="flex justify-end">
      <button type="button" class="btn btn-primary" @click="emit('proceedToAdmin')">
        <span>Create Admin Account</span>
        <ArrowRight class="h-3.5 w-3.5" />
      </button>
    </div>
  </div>

  <!-- Phase 2: Create Initial Admin Account -->
  <form v-else class="p-6 space-y-4" @submit.prevent="handleSubmit">
    <div class="space-y-1">
      <div class="micro-label">STEP 0 · ADMINISTRATOR</div>
      <h1 class="text-lg font-semibold tracking-tight text-fg">Create Admin Account</h1>
      <p class="text-xs text-muted">This account owns full system and RBAC permissions.</p>
    </div>

    <p v-if="localError || adminError" class="alert alert-err" role="alert">{{ localError || adminError }}</p>

    <div class="flex flex-col gap-1.5">
      <label for="setup-username" class="micro-label block">Username</label>
      <input
        id="setup-username"
        v-model="username"
        name="username"
        type="text"
        autocomplete="username"
        required
        class="field text-base sm:text-sm"
      />
    </div>
    <div class="flex flex-col gap-1.5">
      <label for="setup-email" class="micro-label block">Email (optional)</label>
      <input
        id="setup-email"
        v-model="email"
        name="email"
        type="email"
        autocomplete="email"
        class="field text-base sm:text-sm"
      />
    </div>
    <div class="flex flex-col gap-1.5">
      <label for="setup-password" class="micro-label block">Password</label>
      <div class="relative">
        <input
          id="setup-password"
          v-model="password"
          name="password"
          :type="showPassword ? 'text' : 'password'"
          autocomplete="new-password"
          required
          class="field pr-11 text-base sm:text-sm"
        />
        <button
          type="button"
          class="absolute right-1.5 top-1/2 -translate-y-1/2 flex h-8 w-8 items-center justify-center rounded-ui text-muted hover:text-fg cursor-pointer"
          :aria-label="showPassword ? 'Hide password' : 'Show password'"
          :aria-pressed="showPassword"
          @click="showPassword = !showPassword"
        >
          <EyeOff v-if="showPassword" class="h-4 w-4" />
          <Eye v-else class="h-4 w-4" />
        </button>
      </div>
    </div>
    <div class="flex flex-col gap-1.5">
      <label for="setup-confirm-password" class="micro-label block">Confirm Password</label>
      <div class="relative">
        <input
          id="setup-confirm-password"
          v-model="confirmPassword"
          name="confirm-password"
          :type="showConfirmPassword ? 'text' : 'password'"
          autocomplete="new-password"
          required
          class="field pr-11 text-base sm:text-sm"
          :class="passwordMismatch ? 'border-err focus:border-err' : ''"
        />
        <button
          type="button"
          class="absolute right-1.5 top-1/2 -translate-y-1/2 flex h-8 w-8 items-center justify-center rounded-ui text-muted hover:text-fg cursor-pointer"
          :aria-label="showConfirmPassword ? 'Hide confirm password' : 'Show confirm password'"
          :aria-pressed="showConfirmPassword"
          @click="showConfirmPassword = !showConfirmPassword"
        >
          <EyeOff v-if="showConfirmPassword" class="h-4 w-4" />
          <Eye v-else class="h-4 w-4" />
        </button>
      </div>
      <p v-if="passwordMismatch" class="text-xs text-err font-mono" role="alert">
        Passwords do not match.
      </p>
      <p v-else-if="passwordMatched" class="text-xs text-ok font-mono flex items-center gap-1">
        <Check class="h-3.5 w-3.5" />
        <span>Passwords match</span>
      </p>
    </div>

    <div class="flex items-center justify-between pt-2">
      <button type="button" class="btn" @click="emit('backToWelcome')">
        <ArrowLeft class="h-3.5 w-3.5" />
        <span>Back</span>
      </button>
      <button
        type="submit"
        class="btn btn-primary"
        :disabled="creatingAdmin || passwordMismatch"
      >
        <Loader2 v-if="creatingAdmin" class="h-3.5 w-3.5 animate-spin" />
        <span>Create Admin &amp; Continue</span>
      </button>
    </div>
  </form>
</template>
