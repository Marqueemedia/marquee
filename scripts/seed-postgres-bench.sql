-- Marquee v2 — PostgreSQL Live Test Bench Seeder
--
-- Mimics the 3,000+ item performance test dataset directly in PostgreSQL:
--   - 3 libraries & root folders: Movies, Movies 4K, TV Shows
--   - 10 genres, 7 tags, 1 library routing rule ("Route 4K Movies to Movies 4K")
--   - 3,000 movies across #, A-Z (with 600 dual-version 1080p+4K + 400 4K-only = 3,600 movie targets)
--   - 30 TV series (90 seasons, 720 episodes, 600 episode files, mix of complete/upgrade/missing)
--   - Preserves existing users, roles, sessions, quality_profiles, settings, and job_schedules
--
-- Usage:
--   psql "$DATABASE_URL" -v ON_ERROR_STOP=1 -f scripts/seed-postgres-bench.sql
--
-- Optional psql variables (defaults shown):
--   -v reset=false           # Set true to wipe existing media/libraries/tags/genres/routing first
--   -v movies=3000           # Total movie media_items
--   -v dual_4k=600           # Movies that exist in BOTH Movies (1080p) and Movies 4K
--   -v only_4k=400           # Movies that exist ONLY in Movies 4K
--   -v series=30             # Total TV series (3 seasons x 8 episodes each)
--   -v root_movies=/media/movies
--   -v root_movies_4k=/media/movies-4k
--   -v root_tv=/media/tv
--
-- Example via Docker Compose / container:
--   docker exec -i marquee-postgres psql -U marquee -d marquee -v ON_ERROR_STOP=1 \
--     -v reset=true -f - < scripts/seed-postgres-bench.sql

\if :{?reset}
\else
  \set reset false
\endif
\if :{?movies}
\else
  \set movies 3000
\endif
\if :{?dual_4k}
\else
  \set dual_4k 600
\endif
\if :{?only_4k}
\else
  \set only_4k 400
\endif
\if :{?series}
\else
  \set series 30
\endif
\if :{?root_movies}
\else
  \set root_movies '/media/movies'
\endif
\if :{?root_movies_4k}
\else
  \set root_movies_4k '/media/movies-4k'
\endif
\if :{?root_tv}
\else
  \set root_tv '/media/tv'
\endif

BEGIN;

SELECT set_config('marquee.bench_reset', :'reset', true);
SELECT set_config('marquee.bench_movies', :'movies', true);
SELECT set_config('marquee.bench_dual_4k', :'dual_4k', true);
SELECT set_config('marquee.bench_only_4k', :'only_4k', true);
SELECT set_config('marquee.bench_series', :'series', true);
SELECT set_config('marquee.bench_root_movies', :'root_movies', true);
SELECT set_config('marquee.bench_root_movies_4k', :'root_movies_4k', true);
SELECT set_config('marquee.bench_root_tv', :'root_tv', true);

DO $$
DECLARE
    v_reset          BOOLEAN := lower(current_setting('marquee.bench_reset')) IN ('true', '1', 'yes', 'on');
    v_movies         INT     := greatest(0, current_setting('marquee.bench_movies')::INT);
    v_dual_4k        INT     := greatest(0, current_setting('marquee.bench_dual_4k')::INT);
    v_only_4k        INT     := greatest(0, current_setting('marquee.bench_only_4k')::INT);
    v_series         INT     := greatest(0, current_setting('marquee.bench_series')::INT);
    v_root_movies    TEXT    := current_setting('marquee.bench_root_movies');
    v_root_movies_4k TEXT    := current_setting('marquee.bench_root_movies_4k');
    v_root_tv        TEXT    := current_setting('marquee.bench_root_tv');

    v_qp_1080p       BIGINT;
    v_qp_4k          BIGINT;
    v_qp_tv          BIGINT;

    v_lib_movies     BIGINT;
    v_lib_movies_4k  BIGINT;
    v_lib_tv         BIGINT;
    v_rf_movies      BIGINT;
    v_rf_movies_4k   BIGINT;
    v_rf_tv          BIGINT;
    v_rule_4k        BIGINT;

    v_now            TIMESTAMPTZ := NOW();
    v_only_1080p     INT;
    v_dual_end       INT;

    v_prefixes TEXT[] := ARRAY[
        'Alpha', 'Apex', 'Arcane', 'Astral', 'Blade', 'Broken', 'Crimson', 'Cyber',
        'Dark', 'Delta', 'Echo', 'Emerald', 'Fading', 'Final', 'Ghost', 'Glass',
        'Hidden', 'Hollow', 'Iron', 'Ivory', 'Jade', 'Kinetic', 'Last', 'Lunar',
        'Midnight', 'Neon', 'Night', 'Obsidian', 'Omega', 'Phantom', 'Quantum', 'Rogue',
        'Shadow', 'Silent', 'Silver', 'Solar', 'Starlight', 'Titan', 'Twilight', 'Ultra',
        'Velvet', 'Vortex', 'Whisper', 'Winter', 'Xenon', 'Yellow', 'Zenith', 'Zero',
        '2049', '3001', '7th', '99'
    ];
    v_nouns TEXT[] := ARRAY[
        'Horizon', 'Protocol', 'Chronicle', 'Cipher', 'Citadel', 'Colony', 'Covenant',
        'Drifter', 'Empire', 'Enigma', 'Frontier', 'Genesis', 'Guardian', 'Harbor',
        'Labyrinth', 'Legacy', 'Mirage', 'Nebula', 'Odyssey', 'Oracle', 'Outpost',
        'Paradox', 'Pulse', 'Reckoning', 'Relic', 'Requiem', 'Sanctuary', 'Signal',
        'Solstice', 'Specter', 'Tempest', 'Vanguard', 'Vector', 'Voyager', 'Warden'
    ];
    v_ratings TEXT[] := ARRAY['G', 'PG', 'PG-13', 'R', 'NC-17'];
    v_series_names TEXT[] := ARRAY[
        'Andor', 'Arcane', 'Breaking Orbit', 'Chernobyl Echoes', 'Dark Matter',
        'Dune Prophecy', 'Expanse Horizon', 'Fallout Vault', 'Foundation Prime', 'Fringe Division',
        'Halo Reach', 'House of Ash', 'Invasion Earth', 'Last Frontier', 'Mandalorian Watch',
        'Mindhunter Files', 'Mr Robot Zero', 'Narcos Cartel', 'Ozark Basin', 'Severance Floor',
        'Shogunate', 'Silo Deep', 'Slow Horses', 'Star Trek Strange', 'Succession Line',
        'The Bear Kitchen', 'The Boys Seven', 'The Last Signal', 'True Detective Night', 'Westworld Park'
    ];

    i            INT;
    s_idx        INT;
    ep_idx       INT;
    v_title      TEXT;
    v_year       INT;
    v_status     TEXT;
    v_runtime    INT;
    v_rating     TEXT;
    v_mid        BIGINT;
    v_tid        BIGINT;
    v_sid        BIGINT;
    v_eid        BIGINT;
    v_fid        BIGINT;
    v_folder     TEXT;
    v_bucket     INT;
    v_res        TEXT;
    v_hdr        TEXT;
    v_tier       TEXT;
    v_src        TEXT;
    v_size       BIGINT;
    v_cutoff     BOOLEAN;
    v_has_file   BOOLEAN;
    v_show_ep_have INT;
    v_show_cutoff  BOOLEAN;
    v_show_res     TEXT;
    v_show_tier    TEXT;
    v_show_missing INT;
    v_ep_have      BOOLEAN;
    v_genre_ids  BIGINT[];
    v_tag_4k     BIGINT;
    v_tag_remux  BIGINT;
    v_tag_dv     BIGINT;
    v_tag_hdr10  BIGINT;
    v_tag_classic BIGINT;
    v_tag_kids   BIGINT;
    v_tag_scifi  BIGINT;
BEGIN
    -- Clamp dual/4k split to total movies
    v_only_4k := least(v_only_4k, v_movies);
    v_dual_4k := least(v_dual_4k, v_movies - v_only_4k);
    v_only_1080p := v_movies - v_only_4k - v_dual_4k;
    v_dual_end := v_only_1080p + v_dual_4k;

    IF v_reset THEN
        DELETE FROM library_routing_rules;
        DELETE FROM version_targets;
        DELETE FROM media_items;
        DELETE FROM root_folders;
        DELETE FROM libraries;
        DELETE FROM tags;
        DELETE FROM genres;
    END IF;

    -- Resolve Marquee's built-in quality profiles (falls back to first available profile if renamed)
    SELECT id INTO v_qp_1080p FROM quality_profiles
     WHERE name IN ('1080p Movies', 'HD-1080p')
     ORDER BY CASE name WHEN '1080p Movies' THEN 0 ELSE 1 END
     LIMIT 1;
    SELECT id INTO v_qp_4k FROM quality_profiles
     WHERE name IN ('4K Movies', 'Ultra-HD (4K HDR)', 'Remux 2160p')
     ORDER BY CASE name WHEN '4K Movies' THEN 0 WHEN 'Ultra-HD (4K HDR)' THEN 1 ELSE 2 END
     LIMIT 1;
    SELECT id INTO v_qp_tv FROM quality_profiles
     WHERE name IN ('TV Air-Night (1080p)', 'HD-1080p')
     ORDER BY CASE name WHEN 'TV Air-Night (1080p)' THEN 0 ELSE 1 END
     LIMIT 1;

    -- 1. Libraries & Root Folders (idempotent by name/path)
    INSERT INTO libraries (
        name, media_type, default_quality_profile_id, scan_quality_profile_mode,
        default_monitor_preset, default_minimum_availability, default_use_season_folders,
        monitor_on_scan, enabled, created_at, updated_at
    ) VALUES (
        'Movies', 'movie', v_qp_1080p, 'library_default',
        'all', 'released', FALSE, TRUE, TRUE, v_now, v_now
    ) ON CONFLICT (name) DO UPDATE SET updated_at = EXCLUDED.updated_at
    RETURNING id INTO v_lib_movies;

    INSERT INTO libraries (
        name, media_type, default_quality_profile_id, scan_quality_profile_mode,
        default_monitor_preset, default_minimum_availability, default_use_season_folders,
        monitor_on_scan, enabled, created_at, updated_at
    ) VALUES (
        'Movies 4K', 'movie', v_qp_4k, 'library_default',
        'all', 'released', FALSE, TRUE, TRUE, v_now, v_now
    ) ON CONFLICT (name) DO UPDATE SET updated_at = EXCLUDED.updated_at
    RETURNING id INTO v_lib_movies_4k;

    INSERT INTO libraries (
        name, media_type, default_quality_profile_id, scan_quality_profile_mode,
        default_monitor_preset, default_minimum_availability, default_use_season_folders,
        monitor_on_scan, enabled, created_at, updated_at
    ) VALUES (
        'TV Shows', 'series', v_qp_tv, 'library_default',
        'all', 'released', TRUE, TRUE, TRUE, v_now, v_now
    ) ON CONFLICT (name) DO UPDATE SET updated_at = EXCLUDED.updated_at
    RETURNING id INTO v_lib_tv;

    INSERT INTO root_folders (library_id, path, is_default, created_at)
    VALUES (v_lib_movies, v_root_movies, TRUE, v_now)
    ON CONFLICT (path) DO UPDATE SET is_default = TRUE
    RETURNING id INTO v_rf_movies;

    INSERT INTO root_folders (library_id, path, is_default, created_at)
    VALUES (v_lib_movies_4k, v_root_movies_4k, TRUE, v_now)
    ON CONFLICT (path) DO UPDATE SET is_default = TRUE
    RETURNING id INTO v_rf_movies_4k;

    INSERT INTO root_folders (library_id, path, is_default, created_at)
    VALUES (v_lib_tv, v_root_tv, TRUE, v_now)
    ON CONFLICT (path) DO UPDATE SET is_default = TRUE
    RETURNING id INTO v_rf_tv;

    -- 2. Genres
    INSERT INTO genres (name) VALUES
        ('Action'), ('Sci-Fi'), ('Drama'), ('Thriller'), ('Comedy'),
        ('Horror'), ('Animation'), ('Documentary'), ('Crime'), ('Fantasy')
    ON CONFLICT (name) DO NOTHING;

    SELECT ARRAY(SELECT id FROM genres ORDER BY id LIMIT 10) INTO v_genre_ids;

    -- 3. Tags
    INSERT INTO tags (name, created_at) VALUES
        ('4k', v_now), ('remux', v_now), ('dolby-vision', v_now), ('hdr10', v_now),
        ('classic', v_now), ('kids', v_now), ('sci-fi-fav', v_now)
    ON CONFLICT (name) DO NOTHING;

    SELECT id INTO v_tag_4k      FROM tags WHERE name = '4k';
    SELECT id INTO v_tag_remux   FROM tags WHERE name = 'remux';
    SELECT id INTO v_tag_dv      FROM tags WHERE name = 'dolby-vision';
    SELECT id INTO v_tag_hdr10   FROM tags WHERE name = 'hdr10';
    SELECT id INTO v_tag_classic FROM tags WHERE name = 'classic';
    SELECT id INTO v_tag_kids    FROM tags WHERE name = 'kids';
    SELECT id INTO v_tag_scifi   FROM tags WHERE name = 'sci-fi-fav';

    -- 4. 4K Routing Rule
    INSERT INTO library_routing_rules (
        name, priority, enabled, media_type, target_library_id, target_root_folder_id,
        default_label, conditions_json, relocate_on_import, auto_move_on_retag,
        import_conflict_policy, apply_to_unified_arr, created_at, updated_at
    ) VALUES (
        'Route 4K Movies to Movies 4K', 1, TRUE, 'movie', v_lib_movies_4k, v_rf_movies_4k,
        NULL, '{"resolutions":[],"hdr_mode":"any","hdr_formats":[],"content_ratings":[],"original_languages":[]}',
        FALSE, FALSE, 'warn_keep_current', FALSE, v_now, v_now
    ) ON CONFLICT (name) DO UPDATE SET
        target_library_id = EXCLUDED.target_library_id,
        target_root_folder_id = EXCLUDED.target_root_folder_id,
        updated_at = EXCLUDED.updated_at
    RETURNING id INTO v_rule_4k;

    IF v_qp_4k IS NOT NULL THEN
        INSERT INTO library_routing_rule_profiles (rule_id, quality_profile_id)
        VALUES (v_rule_4k, v_qp_4k)
        ON CONFLICT DO NOTHING;
    END IF;

    -- 5. Movies (default 3,000: 2,000 1080p-only + 600 dual 1080p/4K + 400 4K-only)
    FOR i IN 1..v_movies LOOP
        v_title := v_prefixes[((i - 1) % array_length(v_prefixes, 1)) + 1]
                   || ' '
                   || v_nouns[(((i - 1) / array_length(v_prefixes, 1)) % array_length(v_nouns, 1)) + 1]
                   || ' #' || i;
        v_year := 1975 + ((i - 1) % 51);
        v_status := CASE (i - 1) % 6
            WHEN 0 THEN 'announced'
            WHEN 1 THEN 'in_cinemas'
            ELSE 'released'
        END;
        v_runtime := 88 + ((i * 7) % 82);
        v_rating := v_ratings[((i - 1) % array_length(v_ratings, 1)) + 1];
        v_folder := v_title || ' (' || v_year || ')';

        INSERT INTO media_items (
            media_type, title, sort_title, year, overview, status,
            runtime_mins, content_rating, original_language,
            last_metadata_sync_at, created_at, updated_at
        ) VALUES (
            'movie', v_title, lower(v_title), v_year,
            'Synthetic benchmark movie #' || i || ' generated for PostgreSQL performance and UI testing.',
            v_status, v_runtime, v_rating, 'en',
            v_now, v_now - ((v_movies - i) || ' minutes')::INTERVAL, v_now
        ) RETURNING id INTO v_mid;

        INSERT INTO movie_details (media_item_id, in_cinemas_date, digital_release_date, physical_release_date)
        VALUES (
            v_mid,
            v_year || '-05-01',
            v_year || '-08-15',
            v_year || '-09-01'
        );

        -- 2 genres per movie
        IF array_length(v_genre_ids, 1) >= 2 THEN
            INSERT INTO media_item_genres (media_item_id, genre_id)
            VALUES
                (v_mid, v_genre_ids[((i - 1) % array_length(v_genre_ids, 1)) + 1]),
                (v_mid, v_genre_ids[((i + 2) % array_length(v_genre_ids, 1)) + 1])
            ON CONFLICT DO NOTHING;
        END IF;

        -- 5a. Standard 1080p library target (movies 1 .. v_dual_end)
        IF i <= v_dual_end THEN
            v_bucket := (i - 1) % 20;
            IF v_bucket < 2 THEN
                -- 10% missing
                v_has_file := FALSE;
                v_cutoff := FALSE;
                v_res := NULL;
                v_hdr := NULL;
                v_tier := NULL;
                v_size := 0;
            ELSIF v_bucket < 5 THEN
                -- 15% upgrade wanted (720p)
                v_has_file := TRUE;
                v_cutoff := FALSE;
                v_res := '720p';
                v_hdr := NULL;
                v_tier := 'Bluray-720p';
                v_size := 4200000000;
            ELSE
                -- 75% cutoff met (1080p)
                v_has_file := TRUE;
                v_cutoff := TRUE;
                v_res := '1080p';
                v_hdr := NULL;
                v_tier := 'Bluray-1080p';
                v_size := 10500000000::BIGINT + ((i % 6)::BIGINT * 800000000::BIGINT);
            END IF;

            INSERT INTO version_targets (
                media_item_id, library_id, root_folder_id, label, folder_path,
                quality_profile_id, monitored, monitor_preset, minimum_availability,
                use_season_folders, source_kind, file_count, total_size_bytes,
                monitored_episode_count, available_episode_count, missing_monitored_count,
                best_resolution, best_hdr, cutoff_met, routing_mode, created_at, updated_at
            ) VALUES (
                v_mid, v_lib_movies, v_rf_movies, 'Movies', v_folder,
                v_qp_1080p, TRUE, 'all', 'released',
                FALSE, 'manual',
                CASE WHEN v_has_file THEN 1 ELSE 0 END,
                v_size,
                0, 0,
                CASE WHEN v_has_file THEN 0 ELSE 1 END,
                v_res, v_hdr, v_cutoff, 'auto',
                v_now - ((v_movies - i) || ' minutes')::INTERVAL, v_now
            ) RETURNING id INTO v_tid;

            IF v_has_file THEN
                INSERT INTO media_files (
                    version_target_id, relative_path, size_bytes, resolution, video_codec,
                    hdr_format, audio_codec, audio_channels, release_group,
                    quality_source, quality_tier, custom_format_score, original_filename, discovered_at
                ) VALUES (
                    v_tid,
                    v_title || ' (' || v_year || ') [' || v_res || '].mkv',
                    v_size, v_res, 'H.264', NULL, 'DTS', '5.1', 'SPARKS',
                    'BluRay', v_tier, 120,
                    v_title || '.' || v_year || '.' || v_res || '.BluRay.x264-SPARKS.mkv',
                    v_now
                );
            END IF;

            IF v_year < 1995 THEN
                INSERT INTO version_target_tags (version_target_id, tag_id) VALUES (v_tid, v_tag_classic) ON CONFLICT DO NOTHING;
            END IF;
            IF v_rating IN ('G', 'PG') THEN
                INSERT INTO version_target_tags (version_target_id, tag_id) VALUES (v_tid, v_tag_kids) ON CONFLICT DO NOTHING;
            END IF;
            IF i % 5 = 0 THEN
                INSERT INTO version_target_tags (version_target_id, tag_id) VALUES (v_tid, v_tag_scifi) ON CONFLICT DO NOTHING;
            END IF;
        END IF;

        -- 5b. 4K library target (movies > v_only_1080p -> 600 dual + 400 4K-only = 1,000)
        IF i > v_only_1080p THEN
            v_bucket := (i - 1) % 20;
            IF v_bucket < 2 THEN
                -- 10% missing
                v_has_file := FALSE;
                v_cutoff := FALSE;
                v_res := NULL;
                v_hdr := NULL;
                v_tier := NULL;
                v_src := NULL;
                v_size := 0;
            ELSIF v_bucket < 5 THEN
                -- 15% upgrade wanted (1080p HDR10)
                v_has_file := TRUE;
                v_cutoff := FALSE;
                v_res := '1080p';
                v_hdr := 'HDR10';
                v_tier := 'Bluray-1080p';
                v_src := CASE WHEN i % 2 = 0 THEN 'Remux' ELSE 'BluRay' END;
                v_size := 14500000000;
            ELSE
                -- 75% cutoff met (2160p with mixed DV / HDR10 / HDR10+ / DV HDR10)
                v_has_file := TRUE;
                v_cutoff := TRUE;
                v_res := '2160p';
                v_hdr := CASE (i % 4)
                    WHEN 0 THEN 'DV'
                    WHEN 1 THEN 'HDR10'
                    WHEN 2 THEN 'HDR10+'
                    ELSE 'DV HDR10'
                END;
                v_src := CASE WHEN i % 2 = 0 THEN 'Remux' ELSE 'BluRay' END;
                v_tier := CASE WHEN v_src = 'Remux' THEN 'Remux-2160p' ELSE 'Bluray-2160p' END;
                v_size := CASE WHEN v_src = 'Remux' THEN 62000000000 ELSE 46000000000 END;
            END IF;

            INSERT INTO version_targets (
                media_item_id, library_id, root_folder_id, label, folder_path,
                quality_profile_id, monitored, monitor_preset, minimum_availability,
                use_season_folders, source_kind, file_count, total_size_bytes,
                monitored_episode_count, available_episode_count, missing_monitored_count,
                best_resolution, best_hdr, cutoff_met, routing_mode, routed_by_rule_id,
                created_at, updated_at
            ) VALUES (
                v_mid, v_lib_movies_4k, v_rf_movies_4k, 'Movies 4K', v_folder,
                v_qp_4k, TRUE, 'all', 'released',
                FALSE, 'manual',
                CASE WHEN v_has_file THEN 1 ELSE 0 END,
                v_size,
                0, 0,
                CASE WHEN v_has_file THEN 0 ELSE 1 END,
                v_res, v_hdr, v_cutoff, 'auto', v_rule_4k,
                v_now - ((v_movies - i) || ' minutes')::INTERVAL, v_now
            ) RETURNING id INTO v_tid;

            IF v_has_file THEN
                INSERT INTO media_files (
                    version_target_id, relative_path, size_bytes, resolution, video_codec,
                    hdr_format, audio_codec, audio_channels, release_group,
                    quality_source, quality_tier, custom_format_score, original_filename, discovered_at
                ) VALUES (
                    v_tid,
                    v_title || ' (' || v_year || ') [' || v_res || '].mkv',
                    v_size, v_res, 'HEVC', v_hdr, 'TrueHD', '7.1', 'FLUX',
                    v_src, v_tier, 350,
                    v_title || '.' || v_year || '.' || v_res || '.UHD.' || v_src || '.HEVC-FLUX.mkv',
                    v_now
                );
            END IF;

            INSERT INTO version_target_tags (version_target_id, tag_id) VALUES (v_tid, v_tag_4k) ON CONFLICT DO NOTHING;
            IF v_src = 'Remux' THEN
                INSERT INTO version_target_tags (version_target_id, tag_id) VALUES (v_tid, v_tag_remux) ON CONFLICT DO NOTHING;
            END IF;
            IF v_hdr LIKE '%DV%' THEN
                INSERT INTO version_target_tags (version_target_id, tag_id) VALUES (v_tid, v_tag_dv) ON CONFLICT DO NOTHING;
            END IF;
            IF v_hdr LIKE '%HDR10%' THEN
                INSERT INTO version_target_tags (version_target_id, tag_id) VALUES (v_tid, v_tag_hdr10) ON CONFLICT DO NOTHING;
            END IF;
        END IF;
    END LOOP;

    -- 6. TV Series (default 30 shows x 3 seasons x 8 episodes = 720 episodes)
    FOR i IN 1..v_series LOOP
        IF i <= array_length(v_series_names, 1) THEN
            v_title := v_series_names[i];
        ELSE
            v_title := 'Benchmark Series #' || i;
        END IF;
        v_year := 2015 + ((i - 1) % 12);
        v_status := CASE WHEN i % 2 = 1 THEN 'continuing' ELSE 'ended' END;
        v_folder := v_title || ' (' || v_year || ')';

        -- Mirror test instance mix: ~23% complete cutoff-met (1080p), ~50% complete 720p upgrade, ~27% missing 4 eps
        IF i % 4 = 0 THEN
            v_show_ep_have := 24;
            v_show_cutoff := TRUE;
            v_show_res := '1080p';
            v_show_tier := 'WEBDL-1080p';
        ELSIF i % 3 = 0 THEN
            v_show_ep_have := 16; -- 8 missing aired episodes
            v_show_cutoff := FALSE;
            v_show_res := '720p';
            v_show_tier := 'WEBDL-720p';
        ELSE
            v_show_ep_have := 24;
            v_show_cutoff := FALSE;
            v_show_res := '720p';
            v_show_tier := 'WEBDL-720p';
        END IF;
        v_show_missing := 24 - v_show_ep_have;

        INSERT INTO media_items (
            media_type, title, sort_title, year, overview, status,
            runtime_mins, content_rating, original_language,
            last_metadata_sync_at, created_at, updated_at
        ) VALUES (
            'series', v_title, lower(v_title), v_year,
            'Synthetic benchmark TV series (' || v_title || ') for PostgreSQL testing.',
            v_status, 52, 'TV-MA', 'en',
            v_now, v_now - ((v_series - i) || ' hours')::INTERVAL, v_now
        ) RETURNING id INTO v_mid;

        INSERT INTO series_details (media_item_id, series_type, network_name, episode_ordering)
        VALUES (v_mid, 'standard', 'HBO', 'tmdb_aired');

        IF array_length(v_genre_ids, 1) >= 2 THEN
            INSERT INTO media_item_genres (media_item_id, genre_id)
            VALUES
                (v_mid, v_genre_ids[((i - 1) % array_length(v_genre_ids, 1)) + 1]),
                (v_mid, v_genre_ids[((i + 1) % array_length(v_genre_ids, 1)) + 1])
            ON CONFLICT DO NOTHING;
        END IF;

        INSERT INTO version_targets (
            media_item_id, library_id, root_folder_id, label, folder_path,
            quality_profile_id, monitored, monitor_preset, minimum_availability,
            use_season_folders, source_kind, file_count, total_size_bytes,
            monitored_episode_count, available_episode_count, missing_monitored_count,
            best_resolution, best_hdr, cutoff_met, routing_mode, created_at, updated_at
        ) VALUES (
            v_mid, v_lib_tv, v_rf_tv, 'Default', v_folder,
            v_qp_tv, TRUE, 'all', 'released',
            TRUE, 'manual',
            v_show_ep_have,
            v_show_ep_have::BIGINT * 2400000000::BIGINT,
            24, v_show_ep_have, v_show_missing,
            v_show_res, NULL, v_show_cutoff, 'auto',
            v_now - ((v_series - i) || ' hours')::INTERVAL, v_now
        ) RETURNING id INTO v_tid;

        FOR s_idx IN 1..3 LOOP
            INSERT INTO seasons (media_item_id, season_number, name, air_date)
            VALUES (v_mid, s_idx, 'Season ' || s_idx, (v_year + s_idx - 1) || '-01-15')
            RETURNING id INTO v_sid;

            FOR ep_idx IN 1..8 LOOP
                INSERT INTO episodes (
                    media_item_id, season_id, season_number, episode_number,
                    title, air_date, runtime_mins
                ) VALUES (
                    v_mid, v_sid, s_idx, ep_idx,
                    'Episode ' || ep_idx,
                    (v_year + s_idx - 1) || '-' || lpad((ep_idx + 1)::TEXT, 2, '0') || '-10',
                    52
                ) RETURNING id INTO v_eid;

                v_ep_have := ((s_idx - 1) * 8 + ep_idx) <= v_show_ep_have;

                INSERT INTO version_target_episodes (
                    version_target_id, episode_id, monitored, has_file, cutoff_met
                ) VALUES (
                    v_tid, v_eid, TRUE, v_ep_have, (v_ep_have AND v_show_cutoff)
                );

                IF v_ep_have THEN
                    INSERT INTO media_files (
                        version_target_id, relative_path, size_bytes, resolution, video_codec,
                        hdr_format, audio_codec, audio_channels, release_group,
                        quality_source, quality_tier, custom_format_score, original_filename, discovered_at
                    ) VALUES (
                        v_tid,
                        'Season ' || lpad(s_idx::TEXT, 2, '0') || '/' || v_title || ' - S'
                            || lpad(s_idx::TEXT, 2, '0') || 'E' || lpad(ep_idx::TEXT, 2, '0')
                            || ' [' || v_show_res || '].mkv',
                        2400000000, v_show_res, 'H.264', NULL, 'EAC3', '5.1', 'NTb',
                        'WEB-DL', v_show_tier, 80,
                        v_title || '.S' || lpad(s_idx::TEXT, 2, '0') || 'E' || lpad(ep_idx::TEXT, 2, '0')
                            || '.' || v_show_res || '.WEB-DL.H.264-NTb.mkv',
                        v_now
                    ) RETURNING id INTO v_fid;

                    INSERT INTO media_file_episodes (media_file_id, episode_id)
                    VALUES (v_fid, v_eid);
                END IF;
            END LOOP;
        END LOOP;
    END LOOP;
END $$;

COMMIT;

-- Summary verification
SELECT 'libraries' AS table_name, COUNT(*) AS rows FROM libraries
UNION ALL SELECT 'root_folders', COUNT(*) FROM root_folders
UNION ALL SELECT 'genres', COUNT(*) FROM genres
UNION ALL SELECT 'tags', COUNT(*) FROM tags
UNION ALL SELECT 'library_routing_rules', COUNT(*) FROM library_routing_rules
UNION ALL SELECT 'media_items', COUNT(*) FROM media_items
UNION ALL SELECT 'seasons', COUNT(*) FROM seasons
UNION ALL SELECT 'episodes', COUNT(*) FROM episodes
UNION ALL SELECT 'version_targets', COUNT(*) FROM version_targets
UNION ALL SELECT 'media_files', COUNT(*) FROM media_files
UNION ALL SELECT 'version_target_episodes', COUNT(*) FROM version_target_episodes
UNION ALL SELECT 'version_target_tags', COUNT(*) FROM version_target_tags
UNION ALL SELECT 'media_item_genres', COUNT(*) FROM media_item_genres
ORDER BY table_name;
