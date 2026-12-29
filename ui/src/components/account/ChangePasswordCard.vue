<script setup lang="ts">
import { computed, reactive, ref } from 'vue';
import { Eye, EyeOff, Lock } from 'lucide-vue-next';
import { changePassword } from '@/api/auth';
import { ApiClientError } from '@/lib/api';

const emit = defineEmits<{
  updated: [message: string];
  error: [message: string];
}>();

const pwForm = reactive({
  current: '',
  next: '',
  confirm: '',
  showCurrent: false,
  showNext: false,
});
const saving = ref(false);

const pwMismatch = computed(() => pwForm.confirm.length > 0 && pwForm.next !== pwForm.confirm);

async function handleSubmit(): Promise<void> {
  if (saving.value || !pwForm.next || pwMismatch.value) return;
  saving.value = true;
  emit('error', '');
  try {
    await changePassword({
      current_password: pwForm.current || null,
      new_password: pwForm.next,
    });
    pwForm.current = '';
    pwForm.next = '';
    pwForm.confirm = '';
    emit('updated', 'Password updated. Other active sessions have been signed out.');
  } catch (err) {
    emit('error', err instanceof ApiClientError ? err.message : 'Failed to update password.');
  } finally {
    saving.value = false;
  }
}
</script>

<template>
  <section class="border border-border bg-card rounded-ui overflow-hidden">
    <div class="flex items-center gap-2 border-b border-border bg-obi px-4 py-3">
      <Lock class="h-4 w-4 text-muted" />
      <h2 class="text-xs font-semibold uppercase tracking-wider text-fg font-mono">
        Change Password
      </h2>
    </div>
    <form class="p-4 space-y-3" @submit.prevent="handleSubmit">
      <div class="grid gap-3 sm:grid-cols-3">
        <div class="space-y-1">
          <label for="profile-cur-pw" class="micro-label block">Current Password</label>
          <div class="relative">
            <input
              id="profile-cur-pw"
              v-model="pwForm.current"
              :type="pwForm.showCurrent ? 'text' : 'password'"
              autocomplete="current-password"
              class="field pr-10 text-base sm:text-sm"
              placeholder="Required if set"
            />
            <button
              type="button"
              aria-label="Toggle current password visibility"
              :aria-pressed="pwForm.showCurrent"
              class="absolute right-1.5 top-1/2 -translate-y-1/2 flex h-8 w-8 items-center justify-center text-muted hover:text-fg cursor-pointer"
              @click="pwForm.showCurrent = !pwForm.showCurrent"
            >
              <EyeOff v-if="pwForm.showCurrent" class="h-4 w-4" />
              <Eye v-else class="h-4 w-4" />
            </button>
          </div>
        </div>

        <div class="space-y-1">
          <label for="profile-new-pw" class="micro-label block">New Password</label>
          <div class="relative">
            <input
              id="profile-new-pw"
              v-model="pwForm.next"
              :type="pwForm.showNext ? 'text' : 'password'"
              autocomplete="new-password"
              required
              class="field pr-10 text-base sm:text-sm"
            />
            <button
              type="button"
              aria-label="Toggle new password visibility"
              :aria-pressed="pwForm.showNext"
              class="absolute right-1.5 top-1/2 -translate-y-1/2 flex h-8 w-8 items-center justify-center text-muted hover:text-fg cursor-pointer"
              @click="pwForm.showNext = !pwForm.showNext"
            >
              <EyeOff v-if="pwForm.showNext" class="h-4 w-4" />
              <Eye v-else class="h-4 w-4" />
            </button>
          </div>
        </div>

        <div class="space-y-1">
          <label for="profile-confirm-pw" class="micro-label block">Confirm New Password</label>
          <input
            id="profile-confirm-pw"
            v-model="pwForm.confirm"
            :type="pwForm.showNext ? 'text' : 'password'"
            autocomplete="new-password"
            required
            class="field text-base sm:text-sm"
            :class="pwMismatch ? 'border-err' : ''"
          />
        </div>
      </div>
      <p v-if="pwMismatch" class="text-xs font-mono text-err" role="alert">New passwords do not match.</p>
      <div class="flex justify-end">
        <button
          type="submit"
          class="btn btn-primary"
          :disabled="saving || !pwForm.next || pwMismatch"
        >
          Update Password
        </button>
      </div>
    </form>
  </section>
</template>
