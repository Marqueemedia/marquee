# Marquee v2 Frontend Guidelines ("Modernist Obi")

All UI work in `ui/` follows `AGENTS.md`, `DESIGN.md`, and `docs/MARQUEE_V2_DESIGN.md`:

1. **Semantic Tokens Only:** Never hardcode hex values inside Vue components. Use CSS variables (`--bg`, `--rail`, `--card`, `--obi`, `--chip`, `--border`, `--fg`, `--muted`, `--accent`, `--ok`, `--warn`, `--err`, `--info`) or Tailwind v4 semantic utilities (`bg-bg`, `bg-card`, `bg-obi`, `text-fg`, `border-border`).
2. **Self-Hosted Typography:** Use `@fontsource-variable/geist` (`font-sans`) and `@fontsource-variable/geist-mono` (`font-mono`). Apply `tabular-nums` (`font-mono tabular-nums`) on all counts, sizes, scores, dates, ratios, and telemetry.
3. **Unobstructed Artwork:** Never place badges, checkboxes, ribbons, or hover-only buttons over `2:3` poster images. All status and version metadata belongs in the `2px` bottom lifecycle hairline and docked `--obi` band.
4. **Flat Architectural Discipline:** `1px` hairline borders, zero drop shadows, `2px` default sharp corner radius (`--radius-ui`), and `2px`/`3px` status edge hairlines.
5. **Responsive & Accessible:** Zero horizontal overflow at `390px`, `768px`, and `1280px`. Use `dvh` (`min-h-dvh`, `max-h-[90dvh]`) instead of `vh`, `text-base sm:text-sm` on mobile inputs/selects, `>= 40px` touch targets on mobile, explicit `aria-label` on icon buttons, and never close modals on backdrop click.
6. **Safe Coding & API Discipline:** Route all HTTP requests through `ui/src/lib/api.ts` (preserving `PUBLIC_URL` subpath routing and `X-Requested-With: Marquee` CSRF headers). Never pass Vue reactive proxies to `structuredClone()`. Externalize all user-facing strings to `ui/src/i18n/locales/en.json`.
