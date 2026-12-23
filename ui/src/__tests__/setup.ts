/**
 * Global Vitest setup ensuring monotonic `Date.now()` across JSDOM tests.
 *
 * Vue 3's DOM event invoker drops events whose `_vts` (`Date.now() + 1` in `@vue/test-utils`)
 * falls behind `invoker.attached` (`Date.now()`), which caused rare spurious click/change
 * flakes whenever host/VM NTP synchronization stepped `CLOCK_REALTIME` backwards mid-test.
 */
const nativeDateNow = Date.now.bind(Date);
let monotonicNow = nativeDateNow();

Date.now = (): number => {
  const current = nativeDateNow();
  if (current > monotonicNow) {
    monotonicNow = current;
  }
  return monotonicNow;
};
