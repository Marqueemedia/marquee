---
name: marquee-ui-frontend
description: >-
  Marquee v2 frontend architecture, Tailwind CSS v4 tokens, Reka UI 2
  primitives, typed OpenAPI client (@/lib/http), vue-i18n 11, and mobile-first
  responsive invariants. Activate whenever editing Vue views, components,
  composables, stores, styles, i18n messages, or ui/src/api/* modules.
---

# Marquee v2 — Frontend Architecture & UI Runbook

Complements your installed `vue`, `pinia`, and `vitest` skills with Marquee v2's exact conventions (Tailwind CSS v4, Reka UI 2, typed OpenAPI client, `vue-i18n` 11, and responsive invariants).

## Canonical Files
- Typed HTTP client & OpenAPI schema: [ui/src/lib/http.ts](../../../ui/src/lib/http.ts), [ui/src/lib/api.ts](../../../ui/src/lib/api.ts), [ui/src/api/schema.d.ts](../../../ui/src/api/schema.d.ts)
- Reference API module: [ui/src/api/libraries.ts](../../../ui/src/api/libraries.ts)
- Tailwind v4 theme tokens: [ui/src/styles/main.css](../../../ui/src/styles/main.css)
- Shared Reka UI 2 primitives: [ui/src/components/primitives/index.ts](../../../ui/src/components/primitives/index.ts)
- Locale files & check script: [ui/src/i18n/](../../../ui/src/i18n/), [ui/scripts/i18n-check.mjs](../../../ui/scripts/i18n-check.mjs)

## Non-Negotiable Rules

1. **Typed OpenAPI Client Only (Never Raw `fetch`):**
   - Route all `/api/v1/*` calls through `api` and `Schema<'...'>` / `Operation` / `QueryParams` from `@/lib/http` (built on `@/lib/api` which handles `PUBLIC_URL` subpath resolution, `X-Requested-With: Marquee` CSRF headers, and global `401` handling).
   - Use `isApiClientError(err, status)` and `errorMessage(err, fallback)` from `@/lib/api` for error display.
   - Never hand-edit `ui/src/api/schema.d.ts` — regenerate it with `npm run api:export && npm run api:gen` after backend DTO changes.

2. **Tailwind CSS v4 & Design Tokens (Never v3 Config or Hardcoded Hexes):**
   - Tailwind v4 is configured CSS-first via `@import "tailwindcss";` and `@theme inline { ... }` in `ui/src/styles/main.css` (no `tailwind.config.js`).
   - Always use semantic theme utilities (`bg-bg`, `bg-card`, `bg-rail`, `bg-obi`, `bg-chip`, `text-fg`, `text-muted`, `text-subtle`, `border-border`, `border-border-strong`, `rounded-ui`, `bg-accent`, `text-accent-fg`, `text-ok`, `text-warn`, `text-err`, `text-info`) instead of raw zinc/gray/hex colors so light/dark and custom themes stay consistent.

3. **Reka UI 2 Primitives (Never Radix Vue):**
   - Prefer existing primitives in `ui/src/components/primitives/` (`UiSelect`, `UiTooltip`, `ArchitecturalModal`, `SlideOverInspector`, `PageTabs`, `CommandBar`, `SignalChainCard`, `ObiPosterPlate`) before building new overlays or selects.
   - When adding a new accessible primitive, import from `reka-ui` (v2) — **never** `radix-vue`. Note that `SelectItem` in Reka UI disallows empty-string `""` values (follow `UiSelect.vue`'s `EMPTY_SENTINEL` pattern when an "empty/all" option is needed).
   - Query **Context7 MCP** (`query-docs`) if unsure about a Reka UI 2 or Tailwind v4 API.

4. **Module Boundaries & Documentation Headers:**
   - Keep reactive fetching/state in `ui/src/composables/` or `ui/src/stores/`, reusable cards/modals in `ui/src/components/`, and route-level orchestration in `ui/src/views/`.
   - Add a concise top-of-file `/** ... */` JSDoc block on every file in `ui/src/{api,stores,lib,composables,views}/` and reusable components stating its role, state ownership, and RBAC expectations.

5. **Mobile-First Responsive & i18n Invariants:**
   - Zero horizontal overflow at `390px` (mobile) and `768px` (tablet).
   - Use `text-base sm:text-sm` on `<input>` / `<select>` / `<textarea>` to prevent iOS Safari focus zoom.
   - Use `dvh` (`min-h-dvh`, `max-h-dvh`) rather than `100vh` for full-viewport layouts/drawers.
   - Never hide required actions behind hover-only states (`opacity-0 group-hover:opacity-100` without mobile/focus visibility).
   - Put all user-facing strings in `ui/src/i18n/` and keep locale keys synchronized (`npm run i18n:check`).

## Fast Verification
```bash
cd ui && npm run typecheck && npm run i18n:check && npm test && npm run build
```
