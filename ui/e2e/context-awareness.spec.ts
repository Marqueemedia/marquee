/**
 * Interactive context-awareness, persistence & modal hygiene E2E regression suite across
 * Movies, TV Series, Anime, and Mixed selections.
 *
 * Covers:
 * - LibraryFormModal (Movie / TV Series / Anime fields, placeholders, and sidebar version badge)
 * - VirtualLibraryFormModal (media-type filtering of libraries, profiles, ratings, and statuses)
 * - RoutingRuleFormModal (strict Series vs Anime profile separation, ratings, and placeholders)
 * - RetentionRuleEditorModal (full Scope & Conditions editor, episodic filtering, action-aware flags, DB persistence)
 * - ImportListsSettingsView (provider/media_filter filtering of Target Library & Quality Profile)
 * - DelayProfileFormModal (protocol-aware controls & live summary)
 * - LibraryView Secondary Filters & MassEditModal (Movie / Series / Anime / Mixed)
 * - MediaDetailView & VersionTargetFormModal (profile filtering & movie-only edition presets)
 * - Sidebar queue telemetry using lightweight `/api/v1/downloads/queue/status`
 */
import { expect, test, waitForAppSettled } from './fixtures';

test.describe('Context-aware forms and modals', () => {
  test('LibraryFormModal adapts fields and placeholders across Movie, TV Series, and Anime contexts and sidebar shows live version', async ({
    page,
  }) => {
    await page.goto('/settings/libraries');
    await waitForAppSettled(page);

    // Sidebar footer should show real package version (not stale "v2.0")
    await expect(page.locator('aside').getByText(/^v2\.1\./)).toBeVisible();

    const openEditFor = async (libraryName: string) => {
      const card = page.locator('article').filter({ hasText: libraryName }).first();
      await expect(card).toBeVisible();
      await card.getByRole('button', { name: /Edit/i }).click();
      const dialog = page.getByRole('dialog');
      await expect(dialog).toBeVisible();
      return dialog;
    };

    // 1. Movie library edit
    let dialog = await openEditFor('Movies');
    await expect(dialog.getByText('Default Minimum Availability')).toBeVisible();
    await expect(dialog.getByText('Default Monitor Preset')).toHaveCount(0);
    await expect(dialog.getByText('Default Daily Show Profile')).toHaveCount(0);
    await expect(dialog.getByText('Use Season Folders')).toHaveCount(0);
    await expect(dialog.getByLabel('Root folder path')).toHaveAttribute('placeholder', '/media/movies');
    await dialog.getByRole('button', { name: /Cancel|Close/i }).first().click();
    await expect(dialog).toBeHidden();

    // 2. TV Series library edit
    dialog = await openEditFor('TV Series');
    await expect(dialog.getByText('Default Monitor Preset')).toBeVisible();
    await expect(dialog.getByText('Default Daily Show Profile')).toBeVisible();
    await expect(dialog.getByText('Use Season Folders')).toBeVisible();
    await expect(dialog.getByText('Default Minimum Availability')).toHaveCount(0);
    await expect(dialog.getByLabel('Root folder path')).toHaveAttribute('placeholder', '/media/tv');
    await dialog.getByRole('button', { name: /Cancel|Close/i }).first().click();
    await expect(dialog).toBeHidden();

    // 3. Anime library edit
    dialog = await openEditFor('Anime');
    await expect(dialog.getByText('Default Monitor Preset')).toBeVisible();
    await expect(dialog.getByText('Use Season Folders')).toBeVisible();
    await expect(dialog.getByText('Default Daily Show Profile')).toHaveCount(0);
    await expect(dialog.getByText('Default Minimum Availability')).toHaveCount(0);
    await expect(dialog.getByLabel('Root folder path')).toHaveAttribute('placeholder', '/media/anime');
    await dialog.getByRole('button', { name: /Cancel|Close/i }).first().click();
    await expect(dialog).toBeHidden();
  });

  test('VirtualLibraryFormModal filters libraries, profiles, content ratings, and statuses by media type', async ({
    page,
  }) => {
    await page.goto('/settings/libraries?tab=virtual');
    await waitForAppSettled(page);

    await page.getByRole('button', { name: /Add Virtual Library|New Virtual Library/i }).click();
    const dialog = page.getByRole('dialog');
    await expect(dialog).toBeVisible();

    const mediaTypeSelect = dialog.locator('select').first();

    // Switch to Movies: TV Series & Anime libraries hidden, TV-MA hidden, PG-13 visible
    await mediaTypeSelect.selectOption('movie');
    await expect(dialog.getByRole('button', { name: 'Movies', exact: true })).toBeVisible();
    await expect(dialog.getByRole('button', { name: 'TV Series', exact: true })).toHaveCount(0);
    await expect(dialog.getByRole('button', { name: 'Anime', exact: true })).toHaveCount(0);
    await expect(dialog.getByRole('button', { name: 'PG-13', exact: true })).toBeVisible();
    await expect(dialog.getByRole('button', { name: 'TV-MA', exact: true })).toHaveCount(0);
    const statusOptionsMovie = await dialog.locator('label', { hasText: /^Status/ }).locator('option').allTextContents();
    expect(statusOptionsMovie).toContain('Released');
    expect(statusOptionsMovie).not.toContain('Continuing');
    expect(statusOptionsMovie).not.toContain('Ended');

    // Switch to TV Series: Movies & Anime libraries hidden, TV-MA visible, PG-13 hidden
    await mediaTypeSelect.selectOption('series');
    await expect(dialog.getByRole('button', { name: 'TV Series', exact: true })).toBeVisible();
    await expect(dialog.getByRole('button', { name: 'Movies', exact: true })).toHaveCount(0);
    await expect(dialog.getByRole('button', { name: 'Anime', exact: true })).toHaveCount(0);
    await expect(dialog.getByRole('button', { name: 'TV-MA', exact: true })).toBeVisible();
    await expect(dialog.getByRole('button', { name: 'PG-13', exact: true })).toHaveCount(0);
    const statusOptionsTv = await dialog.locator('label', { hasText: /^Status/ }).locator('option').allTextContents();
    expect(statusOptionsTv).toContain('Continuing');
    expect(statusOptionsTv).toContain('Ended');
    expect(statusOptionsTv).not.toContain('Released');

    await dialog.getByRole('button', { name: /Cancel|Close/i }).first().click();
    await expect(dialog).toBeHidden();
  });

  test('RoutingRuleFormModal separates Series and Anime profiles and filters content ratings', async ({
    page,
  }) => {
    await page.goto('/settings/versions');
    await waitForAppSettled(page);

    await page.getByRole('button', { name: /New Rule|Add Rule|Add Routing Rule/i }).first().click();
    const dialog = page.getByRole('dialog');
    await expect(dialog).toBeVisible();

    const mediaTypeSelect = dialog.locator('label', { hasText: /^Media Type/ }).locator('select');

    // Movies: MPAA ratings only, movie placeholder
    await mediaTypeSelect.selectOption('movie');
    await expect(dialog.getByRole('button', { name: 'PG-13', exact: true })).toBeVisible();
    await expect(dialog.getByRole('button', { name: 'TV-MA', exact: true })).toHaveCount(0);

    // TV Series: TV ratings only, no Anime profiles shown
    await mediaTypeSelect.selectOption('series');
    await expect(dialog.getByRole('button', { name: 'TV-MA', exact: true })).toBeVisible();
    await expect(dialog.getByRole('button', { name: 'PG-13', exact: true })).toHaveCount(0);
    await expect(dialog.getByRole('button', { name: /Anime —/i })).toHaveCount(0);

    // Anime: TV ratings only, Anime profiles shown, no TV-only profiles shown
    await mediaTypeSelect.selectOption('anime');
    await expect(dialog.getByRole('button', { name: /Anime —/i }).first()).toBeVisible();
    await expect(dialog.getByRole('button', { name: /TV —/i })).toHaveCount(0);

    await dialog.getByRole('button', { name: /Cancel|Close/i }).first().click();
    await expect(dialog).toBeHidden();
  });

  test('RetentionRuleEditorModal configures Scope & Conditions, adapts to media scope & action, and persists rule', async ({
    page,
  }) => {
    await page.goto('/settings/retention');
    await waitForAppSettled(page);

    await page.locator('[data-new-rule]').click();
    const dialog = page.getByRole('dialog');
    await expect(dialog).toBeVisible();

    // Scope & Conditions sections visible
    await expect(dialog.getByText(/SCOPE/i)).toBeVisible();
    await expect(dialog.getByText(/CONDITIONS/i)).toBeVisible();
    await expect(dialog.getByText(/Ended series only/i)).toBeVisible();

    // Select Movies scope -> episodic-only conditions & non-movie libraries hide
    await dialog.locator('[data-retention-scope-media="movie"]').click();
    await expect(dialog.getByText(/Ended series only/i)).toHaveCount(0);
    await expect(dialog.getByText(/Series Abandoned/i)).toHaveCount(0);

    // Action-aware flags: Rolling Window hides prune-only flags and shows Keep Newest Episodes
    const actionSelect = dialog.locator('label', { hasText: /^Action/ }).locator('select');
    await actionSelect.selectOption('rolling_series_window');
    await expect(dialog.getByText(/Keep Newest Episodes/i)).toBeVisible();
    await expect(dialog.getByText(/Keep unmonitored target/i)).toHaveCount(0);
    await expect(dialog.getByText(/Add retention import exclusion/i)).toHaveCount(0);

    // Switch back to Prune Target, fill form & save to verify real DB persistence
    await actionSelect.selectOption('prune_target');
    await expect(dialog.getByText(/Keep unmonitored target/i)).toBeVisible();
    await dialog.locator('label', { hasText: /Rule Name/i }).locator('input').fill('E2E Watched Movies Rule');
    await dialog.locator('label', { hasText: /Min Days Since Import/i }).locator('input').fill('30');
    await dialog.getByRole('button', { name: /Save Rule/i }).click();
    await expect(dialog).toBeHidden();

    // Reload and verify persisted rule row appears
    await page.reload();
    await waitForAppSettled(page);
    const createdRow = page.locator('[data-retention-rule-row]').filter({ hasText: 'E2E Watched Movies Rule' });
    await expect(createdRow).toBeVisible();

    // Clean up created rule so state remains tidy
    await createdRow.getByRole('button', { name: /Delete retention rule/i }).click();
    const confirmDialog = page.getByRole('dialog');
    await expect(confirmDialog).toBeVisible();
    await confirmDialog.getByRole('button', { name: /^Delete$/i }).click();
    await expect(createdRow).toHaveCount(0);
  });

  test('Import Lists modal filters Target Library and Quality Profile by provider and media filter', async ({
    page,
  }) => {
    await page.goto('/settings/import-lists');
    await waitForAppSettled(page);

    await page.getByRole('button', { name: /Add Import List/i }).click();
    const dialog = page.getByRole('dialog');
    await expect(dialog).toBeVisible();

    // Switch Sync Action to Add to Library so Target Library & Quality Profile appear
    await dialog.locator('select[data-field="action"]').selectOption('add_to_library');

    // Select Letterboxd (movies-only): Media Filter locks to movie, only Movie libraries listed
    await dialog.locator('button[data-provider="letterboxd"]').click();
    const mediaFilterSelect = dialog.locator('label', { hasText: /^Media Filter/ }).locator('select');
    await expect(mediaFilterSelect).toBeDisabled();
    await expect(mediaFilterSelect).toHaveValue('movie');
    const libOptions = await dialog
      .locator('label', { hasText: /Target Library/i })
      .locator('option')
      .allTextContents();
    expect(libOptions.some((t) => t.includes('Movies'))).toBe(true);
    expect(libOptions.some((t) => t.includes('TV Series'))).toBe(false);
    expect(libOptions.some((t) => t.includes('Anime'))).toBe(false);

    // Select AniList (anime-only): Media Filter locks to anime, only Anime libraries listed
    await dialog.locator('button[data-provider="anilist"]').click();
    await expect(mediaFilterSelect).toBeDisabled();
    await expect(mediaFilterSelect).toHaveValue('anime');
    const animeLibOptions = await dialog
      .locator('label', { hasText: /Target Library/i })
      .locator('option')
      .allTextContents();
    expect(animeLibOptions.some((t) => t.includes('Anime'))).toBe(true);
    expect(animeLibOptions.some((t) => t.includes('Movies'))).toBe(false);

    await dialog.getByRole('button', { name: /Cancel|Close/i }).first().click();
    await expect(dialog).toBeHidden();
  });

  test('DelayProfileFormModal hides Usenet-only controls when Usenet is disabled', async ({
    page,
  }) => {
    await page.goto('/settings/quality?tab=rules');
    await waitForAppSettled(page);

    await page.getByRole('button', { name: /Add Delay Profile|New Delay Profile/i }).first().click();
    const dialog = page.getByRole('dialog');
    await expect(dialog).toBeVisible();

    await expect(dialog.getByText(/Minimum Usenet Propagation Age/i)).toBeVisible();
    await expect(dialog.getByText(/Source Priority/i)).toBeVisible();

    // Disable Usenet -> Source Priority & Usenet Propagation Age hide, summary reflects Torrents only
    await dialog.getByLabel('Enable Usenet').uncheck();
    await expect(dialog.getByText(/Minimum Usenet Propagation Age/i)).toHaveCount(0);
    await expect(dialog.getByText(/Source Priority/i)).toHaveCount(0);
    await expect(dialog.getByText(/Torrents only \(Usenet disabled\)/i)).toBeVisible();

    await dialog.getByRole('button', { name: /Cancel|Close/i }).first().click();
    await expect(dialog).toBeHidden();
  });

  test('MassEditModal and Secondary Filters adapt cleanly across Movie, Series, Anime, and Mixed libraries', async ({
    page,
    seed,
  }) => {
    // Check LibrarySecondaryFilters profile scoping on Movies vs Anime libraries
    await page.goto(`/library/${seed.libraries.movies.id}`);
    await waitForAppSettled(page);
    await page.getByRole('button', { name: /^Filters$/i }).first().click();
    const movieFilterOpts = await page
      .getByLabel('Filter by quality profile')
      .locator('option')
      .allTextContents();
    expect(movieFilterOpts.some((t) => /Movies/i.test(t))).toBe(true);
    expect(movieFilterOpts.some((t) => /Anime/i.test(t))).toBe(false);
    expect(movieFilterOpts.some((t) => /TV —/i.test(t))).toBe(false);

    const openMassEditOn = async (route: string) => {
      await page.goto(route);
      await waitForAppSettled(page);
      await page.getByRole('button', { name: /^Select$/i }).first().click();
      const selectBar = page.locator('[data-select-mode-bar]');
      await expect(selectBar).toBeVisible();
      await selectBar.getByRole('button', { name: /^Select Loaded/i }).click();
      const massEditBtn = selectBar.getByRole('button', { name: /^Mass Edit$/i });
      await expect(massEditBtn).toBeEnabled();
      await massEditBtn.click();
      const dialog = page.getByRole('dialog');
      await expect(dialog).toBeVisible();
      return dialog;
    };

    // Movie library: movie-only fields visible, episodic fields hidden
    let dialog = await openMassEditOn(`/library/${seed.libraries.movies.id}`);
    await expect(dialog.getByLabel(/Minimum Availability/i)).toBeVisible();
    await expect(dialog.getByLabel(/Season Folders/i)).toHaveCount(0);
    await expect(dialog.getByLabel(/Monitor Episodes/i)).toHaveCount(0);
    await expect(dialog.getByLabel(/Monitor New Seasons/i)).toHaveCount(0);
    await dialog.getByRole('button', { name: /Cancel|Close/i }).first().click();

    // TV Series library: episodic fields visible, movie-only hidden
    dialog = await openMassEditOn(`/library/${seed.libraries.series.id}`);
    await expect(dialog.getByLabel(/Season Folders/i)).toBeVisible();
    await expect(dialog.getByLabel(/Monitor Episodes/i)).toBeVisible();
    await expect(dialog.getByLabel(/Monitor New Seasons/i)).toBeVisible();
    await expect(dialog.getByLabel(/Minimum Availability/i)).toHaveCount(0);
    await dialog.getByRole('button', { name: /Cancel|Close/i }).first().click();

    // Anime library: episodic fields visible, movie-only hidden
    dialog = await openMassEditOn(`/library/${seed.libraries.anime.id}`);
    await expect(dialog.getByLabel(/Season Folders/i)).toBeVisible();
    await expect(dialog.getByLabel(/Monitor Episodes/i)).toBeVisible();
    await expect(dialog.getByLabel(/Monitor New Seasons/i)).toBeVisible();
    await expect(dialog.getByLabel(/Minimum Availability/i)).toHaveCount(0);
    await dialog.getByRole('button', { name: /Cancel|Close/i }).first().click();

    // Mixed Virtual Library: shows mixed context note + both field groups
    dialog = await openMassEditOn(`/virtual-library/${seed.virtualLibraries.allMedia.id}`);
    await expect(dialog.getByText(/Mixed selection/i)).toBeVisible();
    await expect(dialog.getByLabel(/Minimum Availability/i)).toBeVisible();
    await expect(dialog.getByLabel(/Monitor Episodes/i)).toBeVisible();
    await expect(dialog.getByLabel(/Season Folders/i)).toBeVisible();
    await dialog.getByRole('button', { name: /Cancel|Close/i }).first().click();
  });

  test('Library browse view modes (Shelf, Overview, Ledger, Compact, Split Studio) render cleanly', async ({
    page,
    seed,
  }) => {
    await page.goto(`/library/${seed.libraries.movies.id}`);
    await waitForAppSettled(page);
    await expect(page.getByText('Blade Runner 2049').first()).toBeVisible();

    for (const label of ['Overview Cards', 'Ledger Table', 'Compact List', 'Split Studio', 'Poster Grid']) {
      await page.getByRole('button', { name: label }).click();
      await page.waitForTimeout(250);
      await expect(page.getByText('Blade Runner 2049').first()).toBeVisible();
    }
  });

  test('Media Detail and VersionTargetFormModal filter quality profiles and edition presets by media type', async ({
    page,
    seed,
  }) => {
    // 1. Movie detail + Add Version Target
    await page.goto(`/media/${seed.media.movie1.mediaItemId}`);
    await waitForAppSettled(page);
    await expect(page.getByRole('heading', { name: /Blade Runner 2049/i })).toBeVisible();
    await expect(page.getByText(/Season 1/i)).toHaveCount(0);

    await page.getByRole('button', { name: /Add Version/i }).first().click();
    let dialog = page.getByRole('dialog');
    await expect(dialog).toBeVisible();
    const movieTargetProfiles = await dialog
      .locator('label', { hasText: /^Quality Profile/ })
      .locator('option')
      .allTextContents();
    expect(movieTargetProfiles.some((t) => /Movies/i.test(t))).toBe(true);
    expect(movieTargetProfiles.some((t) => /Anime/i.test(t))).toBe(false);
    expect(movieTargetProfiles.some((t) => /TV —/i.test(t))).toBe(false);
    await expect(dialog.getByRole('button', { name: /Director's Cut/i })).toBeVisible();
    await dialog.getByRole('button', { name: /Cancel|Close/i }).first().click();

    // 2. TV Series detail
    await page.goto(`/media/${seed.media.series1.mediaItemId}`);
    await waitForAppSettled(page);
    await expect(page.getByRole('heading', { name: /Severance/i })).toBeVisible();
    await expect(page.getByText(/Season 1/i).first()).toBeVisible();

    // 3. Anime detail + Add Version Target (movie edition presets hidden, Anime profiles only)
    await page.goto(`/media/${seed.media.anime1.mediaItemId}`);
    await waitForAppSettled(page);
    await expect(page.getByRole('heading', { name: /Frieren/i })).toBeVisible();
    await expect(page.getByText(/Season 1/i).first()).toBeVisible();

    await page.getByRole('button', { name: /Add Version/i }).first().click();
    dialog = page.getByRole('dialog');
    await expect(dialog).toBeVisible();
    const animeTargetProfiles = await dialog
      .locator('label', { hasText: /^Quality Profile/ })
      .locator('option')
      .allTextContents();
    expect(animeTargetProfiles.some((t) => /Anime/i.test(t))).toBe(true);
    expect(animeTargetProfiles.some((t) => /Movies/i.test(t))).toBe(false);
    await expect(dialog.getByRole('button', { name: /Director's Cut/i })).toHaveCount(0);
    await dialog.getByRole('button', { name: /Cancel|Close/i }).first().click();
  });

  test('Shell telemetry uses lightweight /api/v1/downloads/queue/status endpoint', async ({
    page,
  }) => {
    const queuePaths: string[] = [];
    page.on('request', (req) => {
      const u = req.url();
      if (u.includes('/api/v1/downloads/queue')) {
        queuePaths.push(new URL(u).pathname);
      }
    });
    await page.goto('/settings/general');
    await waitForAppSettled(page);
    expect(queuePaths).toContain('/api/v1/downloads/queue/status');
    expect(queuePaths).not.toContain('/api/v1/downloads/queue');
  });
});
