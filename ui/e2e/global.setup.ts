/**
 * Global Playwright setup: initializes the isolated Marquee instance, creates realistic
 * Movie / TV Series / Anime libraries + a mixed Virtual Library, seeds deterministic
 * catalog items/targets/episodes into SQLite, and saves authenticated admin `storageState`.
 */
import fs from 'node:fs';
import path from 'node:path';
import { DatabaseSync } from 'node:sqlite';
import { expect, test as setup } from '@playwright/test';
import {
  loadRuntimePaths,
  SEED_STATE_PATH,
  STATE_DIR,
  STORAGE_STATE_PATH,
  type SeedState,
} from './fixtures';

const ADMIN_USERNAME = 'e2eadmin';
const ADMIN_PASSWORD = 'MarqueeE2E!Password2026';

setup('initialize admin, seed libraries and deterministic catalog', async ({ page, baseURL }) => {
  if (!baseURL) throw new Error('baseURL is required in playwright.config.ts');
  fs.mkdirSync(STATE_DIR, { recursive: true });

  const runtime = loadRuntimePaths();
  const csrfHeaders = {
    'X-Requested-With': 'Marquee',
    Origin: baseURL,
  };

  // 1. Check auth status and initialize first admin account via real API.
  const statusRes = await page.request.get(`${baseURL}/api/v1/auth/status`);
  expect(statusRes.ok(), `auth/status failed: ${statusRes.status()}`).toBeTruthy();
  const status = (await statusRes.json()) as { initialized: boolean };

  if (!status.initialized) {
    const setupRes = await page.request.post(`${baseURL}/api/v1/auth/setup`, {
      headers: csrfHeaders,
      data: {
        username: ADMIN_USERNAME,
        password: ADMIN_PASSWORD,
        email: 'e2e@example.local',
      },
    });
    expect(setupRes.ok(), `auth/setup failed (${setupRes.status()}): ${await setupRes.text()}`).toBeTruthy();
  } else {
    const loginRes = await page.request.post(`${baseURL}/api/v1/auth/login`, {
      headers: csrfHeaders,
      data: {
        username: ADMIN_USERNAME,
        password: ADMIN_PASSWORD,
      },
    });
    expect(loginRes.ok(), `auth/login failed (${loginRes.status()}): ${await loginRes.text()}`).toBeTruthy();
  }

  // 2. Seed recommended Anime profiles and read available quality profiles.
  const seedAnimeRes = await page.request.post(`${baseURL}/api/v1/quality/profiles/seed-anime`, {
    headers: csrfHeaders,
  });
  expect(
    seedAnimeRes.ok(),
    `seed-anime failed (${seedAnimeRes.status()}): ${await seedAnimeRes.text()}`,
  ).toBeTruthy();

  const profilesRes = await page.request.get(`${baseURL}/api/v1/quality/profiles`);
  expect(profilesRes.ok()).toBeTruthy();
  const profiles = (await profilesRes.json()) as Array<{
    id: string | number;
    name: string;
    media_type: string;
  }>;

  const movieProfile = profiles.find((p) => p.media_type === 'movie') ?? profiles[0];
  const seriesProfile = profiles.find((p) => p.media_type === 'series') ?? profiles[0];
  const animeProfile = profiles.find((p) => p.media_type === 'anime') ?? profiles[0];

  // 3. Create Tags via API.
  const createdTags: Array<{ id: string; name: string }> = [];
  for (const tagName of ['4k', 'favorites', 'anime-sub']) {
    const tagRes = await page.request.post(`${baseURL}/api/v1/tags`, {
      headers: csrfHeaders,
      data: { name: tagName },
    });
    expect(tagRes.ok(), `create tag ${tagName} failed: ${await tagRes.text()}`).toBeTruthy();
    const tag = (await tagRes.json()) as { id: string | number; name: string };
    createdTags.push({ id: String(tag.id), name: tag.name });
  }

  // 4. Create Movie, TV Series, and Anime libraries via real API.
  const createLib = async (payload: Record<string, unknown>) => {
    const res = await page.request.post(`${baseURL}/api/v1/libraries`, {
      headers: csrfHeaders,
      data: payload,
    });
    expect(res.ok(), `create library failed (${res.status()}): ${await res.text()}`).toBeTruthy();
    return (await res.json()) as {
      id: string | number;
      name: string;
      root_folders: Array<{ id: string | number; path: string }>;
    };
  };

  const movieRoot = path.join(runtime.mediaRoot, 'movies');
  const seriesRoot = path.join(runtime.mediaRoot, 'series');
  const animeRoot = path.join(runtime.mediaRoot, 'anime');

  const moviesLib = await createLib({
    name: 'Movies',
    media_type: 'movie',
    default_quality_profile_id: movieProfile ? String(movieProfile.id) : null,
    default_minimum_availability: 'released',
    enabled: true,
    is_default: true,
    root_folders: [movieRoot],
  });

  const seriesLib = await createLib({
    name: 'TV Series',
    media_type: 'series',
    default_quality_profile_id: seriesProfile ? String(seriesProfile.id) : null,
    default_monitor_preset: 'all',
    default_use_season_folders: true,
    enabled: true,
    is_default: true,
    root_folders: [seriesRoot],
  });

  const animeLib = await createLib({
    name: 'Anime',
    media_type: 'anime',
    default_quality_profile_id: animeProfile ? String(animeProfile.id) : null,
    default_monitor_preset: 'all',
    default_use_season_folders: true,
    enabled: true,
    is_default: true,
    root_folders: [animeRoot],
  });

  // 5. Create a Mixed Virtual Library ("All Media") to exercise mixed-type browse & Mass Edit.
  const vlRes = await page.request.post(`${baseURL}/api/v1/libraries/virtual`, {
    headers: csrfHeaders,
    data: {
      name: 'All Media',
      media_type: 'any',
      enabled: true,
      rules: {},
    },
  });
  expect(vlRes.ok(), `create virtual library failed (${vlRes.status()}): ${await vlRes.text()}`).toBeTruthy();
  const allMediaVl = (await vlRes.json()) as { id: string | number; name: string };

  // 5b. Seed Viewer and Requester users for multi-role RBAC E2E tests.
  const rolesRes = await page.request.get(`${baseURL}/api/v1/iam/roles`);
  expect(rolesRes.ok(), `list roles failed: ${rolesRes.status()}`).toBeTruthy();
  const roles = (await rolesRes.json()) as Array<{
    id: string | number;
    name: string;
    permissions: string[];
  }>;
  const requesterRole =
    roles.find((r) => r.name.toLowerCase() === 'requester') ??
    roles.find((r) => r.permissions.includes('requests.create') && !r.permissions.includes('system.settings'));
  const viewerRole =
    roles.find((r) => r.name.toLowerCase() === 'viewer') ??
    roles.find(
      (r) =>
        r.permissions.includes('library.view') &&
        !r.permissions.includes('library.manage') &&
        !r.permissions.includes('requests.create') &&
        !r.permissions.includes('system.settings'),
    );
  expect(requesterRole, 'Expected built-in Requester role').toBeTruthy();
  expect(viewerRole, 'Expected built-in Viewer role').toBeTruthy();

  const createSeededUser = async (username: string, password: string, roleId: string) => {
    const res = await page.request.post(`${baseURL}/api/v1/iam/users`, {
      headers: csrfHeaders,
      data: {
        username,
        password,
        email: `${username}@example.local`,
        role_ids: [roleId],
        disabled: false,
      },
    });
    expect(res.ok(), `create user ${username} failed (${res.status()}): ${await res.text()}`).toBeTruthy();
    const u = (await res.json()) as { id: string | number; username: string };
    return { id: String(u.id), username: u.username, password };
  };

  const viewerUser = await createSeededUser('e2eviewer', 'ViewerE2E!Pass2026', String(viewerRole!.id));
  const requesterUser = await createSeededUser('e2erequester', 'RequesterE2E!Pass2026', String(requesterRole!.id));

  // 6. Seed deterministic Movies, TV Series, and Anime directly into the isolated SQLite DB
  //    so all browse, detail, quick-inspector, and Mass Edit flows work 100% offline.
  const db = new DatabaseSync(runtime.dbPath);
  db.exec('PRAGMA foreign_keys = ON; PRAGMA busy_timeout = 5000;');
  const nowIso = new Date().toISOString();

  const insertMediaItem = db.prepare(`
    INSERT INTO media_items (
      media_type, title, original_title, sort_title, year, overview, status,
      runtime_mins, content_rating, tmdb_rating, tmdb_votes, original_language,
      created_at, updated_at
    ) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)
  `);
  const insertExtId = db.prepare(`
    INSERT INTO media_external_ids (media_item_id, provider, external_id) VALUES (?, ?, ?)
  `);
  const insertMovieDetails = db.prepare(`
    INSERT INTO movie_details (media_item_id, in_cinemas_date, digital_release_date, studio, popularity)
    VALUES (?, ?, ?, ?, ?)
  `);
  const insertSeriesDetails = db.prepare(`
    INSERT INTO series_details (media_item_id, series_type, broadcast_type, network_name, episode_ordering)
    VALUES (?, ?, ?, ?, ?)
  `);
  const insertSeason = db.prepare(`
    INSERT INTO seasons (media_item_id, season_number, name, air_date)
    VALUES (?, ?, ?, ?)
  `);
  const insertEpisode = db.prepare(`
    INSERT INTO episodes (media_item_id, season_id, season_number, episode_number, absolute_number, title, air_date, runtime_mins)
    VALUES (?, ?, ?, ?, ?, ?, ?, ?)
  `);
  const insertTarget = db.prepare(`
    INSERT INTO version_targets (
      media_item_id, library_id, root_folder_id, label, folder_path, quality_profile_id,
      monitored, monitor_preset, monitor_new_items, minimum_availability, use_season_folders,
      source_kind, file_count, total_size_bytes, monitored_episode_count, available_episode_count,
      missing_monitored_count, best_resolution, cutoff_met, routing_mode, created_at, updated_at
    ) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)
  `);
  const insertTargetEp = db.prepare(`
    INSERT INTO version_target_episodes (version_target_id, episode_id, monitored, has_file, cutoff_met)
    VALUES (?, ?, ?, ?, ?)
  `);

  const seedMovie = (
    title: string,
    sortTitle: string,
    year: number,
    tmdbId: string,
    folderName: string,
  ) => {
    const res = insertMediaItem.run(
      'movie',
      title,
      title,
      sortTitle,
      year,
      `Seeded E2E movie fixture for ${title}.`,
      'released',
      148,
      'PG-13',
      8.2,
      12400,
      'en',
      nowIso,
      nowIso,
    );
    const mediaItemId = Number(res.lastInsertRowid);
    insertExtId.run(mediaItemId, 'tmdb_movie', tmdbId);
    insertMovieDetails.run(mediaItemId, `${year}-03-01`, `${year}-05-15`, 'Warner Bros.', 85.4);
    const folderPath = path.join(movieRoot, folderName);
    fs.mkdirSync(folderPath, { recursive: true });
    const tRes = insertTarget.run(
      mediaItemId,
      Number(moviesLib.id),
      Number(moviesLib.root_folders[0].id),
      '1080p',
      folderPath,
      movieProfile ? Number(movieProfile.id) : null,
      1,
      'all',
      'all',
      'released',
      0,
      'manual',
      0,
      0,
      0,
      0,
      0,
      null,
      0,
      'auto',
      nowIso,
      nowIso,
    );
    return { mediaItemId: String(mediaItemId), targetId: String(tRes.lastInsertRowid), title };
  };

  const seedEpisodic = (opts: {
    mediaType: 'series' | 'anime';
    title: string;
    sortTitle: string;
    year: number;
    tmdbId: string;
    folderName: string;
    libraryId: number;
    rootFolderId: number;
    rootPath: string;
    profileId: number | null;
    network: string;
    lang: string;
  }) => {
    const res = insertMediaItem.run(
      opts.mediaType,
      opts.title,
      opts.title,
      opts.sortTitle,
      opts.year,
      `Seeded E2E ${opts.mediaType} fixture for ${opts.title}.`,
      'continuing',
      45,
      'TV-14',
      8.7,
      6200,
      opts.lang,
      nowIso,
      nowIso,
    );
    const mediaItemId = Number(res.lastInsertRowid);
    insertExtId.run(mediaItemId, 'tmdb_tv', opts.tmdbId);
    insertSeriesDetails.run(
      mediaItemId,
      opts.mediaType === 'anime' ? 'anime' : 'standard',
      'weekly',
      opts.network,
      'tvdb_aired',
    );
    const folderPath = path.join(opts.rootPath, opts.folderName);
    fs.mkdirSync(folderPath, { recursive: true });
    const tRes = insertTarget.run(
      mediaItemId,
      opts.libraryId,
      opts.rootFolderId,
      'Default',
      folderPath,
      opts.profileId,
      1,
      'all',
      'all',
      'released',
      1,
      'manual',
      0,
      0,
      4,
      0,
      4,
      null,
      0,
      'auto',
      nowIso,
      nowIso,
    );
    const targetId = Number(tRes.lastInsertRowid);

    let abs = 1;
    for (const seasonNum of [1, 2]) {
      const sRes = insertSeason.run(
        mediaItemId,
        seasonNum,
        `Season ${seasonNum}`,
        `${opts.year + seasonNum - 1}-01-10`,
      );
      const seasonId = Number(sRes.lastInsertRowid);
      for (const epNum of [1, 2]) {
        const epRes = insertEpisode.run(
          mediaItemId,
          seasonId,
          seasonNum,
          epNum,
          opts.mediaType === 'anime' ? abs : null,
          `Episode ${seasonNum}.${epNum}`,
          `${opts.year + seasonNum - 1}-0${epNum}-15`,
          42,
        );
        insertTargetEp.run(targetId, Number(epRes.lastInsertRowid), 1, 0, 0);
        abs += 1;
      }
    }

    return { mediaItemId: String(mediaItemId), targetId: String(targetId), title: opts.title };
  };

  let seed: SeedState;
  db.exec('BEGIN IMMEDIATE');
  try {
    const movie1 = seedMovie('Blade Runner 2049', 'blade runner 2049', 2017, '335984', 'Blade Runner 2049 (2017)');
    const movie2 = seedMovie('Dune: Part Two', 'dune part two', 2024, '693134', 'Dune Part Two (2024)');
    const series1 = seedEpisodic({
      mediaType: 'series',
      title: 'Severance',
      sortTitle: 'severance',
      year: 2022,
      tmdbId: '95396',
      folderName: 'Severance (2022)',
      libraryId: Number(seriesLib.id),
      rootFolderId: Number(seriesLib.root_folders[0].id),
      rootPath: seriesRoot,
      profileId: seriesProfile ? Number(seriesProfile.id) : null,
      network: 'Apple TV+',
      lang: 'en',
    });
    const series2 = seedEpisodic({
      mediaType: 'series',
      title: 'Andor',
      sortTitle: 'andor',
      year: 2022,
      tmdbId: '83867',
      folderName: 'Andor (2022)',
      libraryId: Number(seriesLib.id),
      rootFolderId: Number(seriesLib.root_folders[0].id),
      rootPath: seriesRoot,
      profileId: seriesProfile ? Number(seriesProfile.id) : null,
      network: 'Disney+',
      lang: 'en',
    });
    const anime1 = seedEpisodic({
      mediaType: 'anime',
      title: "Frieren: Beyond Journey's End",
      sortTitle: 'frieren beyond journeys end',
      year: 2023,
      tmdbId: '209867',
      folderName: 'Frieren (2023)',
      libraryId: Number(animeLib.id),
      rootFolderId: Number(animeLib.root_folders[0].id),
      rootPath: animeRoot,
      profileId: animeProfile ? Number(animeProfile.id) : null,
      network: 'Nippon TV',
      lang: 'ja',
    });
    const anime2 = seedEpisodic({
      mediaType: 'anime',
      title: 'Delicious in Dungeon',
      sortTitle: 'delicious in dungeon',
      year: 2024,
      tmdbId: '207768',
      folderName: 'Delicious in Dungeon (2024)',
      libraryId: Number(animeLib.id),
      rootFolderId: Number(animeLib.root_folders[0].id),
      rootPath: animeRoot,
      profileId: animeProfile ? Number(animeProfile.id) : null,
      network: 'Tokyo MX',
      lang: 'ja',
    });
    db.exec('COMMIT');

    seed = {
      adminUsername: ADMIN_USERNAME,
      users: {
        viewer: {
          ...viewerUser,
          roleId: String(viewerRole!.id),
          roleName: viewerRole!.name,
        },
        requester: {
          ...requesterUser,
          roleId: String(requesterRole!.id),
          roleName: requesterRole!.name,
        },
      },
      libraries: {
        movies: {
          id: String(moviesLib.id),
          name: moviesLib.name,
          rootFolderId: String(moviesLib.root_folders[0].id),
          rootPath: movieRoot,
        },
        series: {
          id: String(seriesLib.id),
          name: seriesLib.name,
          rootFolderId: String(seriesLib.root_folders[0].id),
          rootPath: seriesRoot,
        },
        anime: {
          id: String(animeLib.id),
          name: animeLib.name,
          rootFolderId: String(animeLib.root_folders[0].id),
          rootPath: animeRoot,
        },
      },
      virtualLibraries: {
        allMedia: { id: String(allMediaVl.id), name: allMediaVl.name },
      },
      media: { movie1, movie2, series1, series2, anime1, anime2 },
      profiles: {
        movieId: movieProfile ? String(movieProfile.id) : null,
        seriesId: seriesProfile ? String(seriesProfile.id) : null,
        animeId: animeProfile ? String(animeProfile.id) : null,
      },
      tags: createdTags,
    };
  } catch (err) {
    db.exec('ROLLBACK');
    throw err;
  } finally {
    db.close();
  }

  fs.writeFileSync(SEED_STATE_PATH, JSON.stringify(seed, null, 2));

  // 7. Open the dashboard in the browser context so cookies + localStorage settle,
  //    dismiss the first-run "What's New" modal if it appears, and persist `storageState`.
  await page.goto('/');
  await expect(page).not.toHaveURL(/\/login|\/setup/);
  const whatsNewDialog = page.getByRole('dialog', { name: /What's New/i });
  if (await whatsNewDialog.isVisible({ timeout: 3_000 }).catch(() => false)) {
    await whatsNewDialog.getByRole('button', { name: /Close|Got it|Dismiss/i }).first().click();
    await expect(whatsNewDialog).toBeHidden();
  }
  await page.waitForTimeout(300);
  await page.context().storageState({ path: STORAGE_STATE_PATH });
});
