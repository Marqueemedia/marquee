-- Marquee v2 — PostgreSQL Test Bench Cleanup Script
--
-- Removes entries created by scripts/seed-postgres-bench.sql while preserving
-- users, roles, sessions, settings, quality profiles, indexers, download clients,
-- media servers, notifications, and job schedules.
--
-- Modes:
--   -v all=false (default): Targeted cleanup — deletes ONLY synthetic benchmark
--                           media_items (and cascades their targets/files/episodes),
--                           the benchmark routing rule, and any empty seeded
--                           libraries, root folders, tags, and genres.
--   -v all=true           : Full catalog wipe — deletes ALL libraries, root folders,
--                           media_items, version_targets, tags, genres, and routing rules.
--
-- Usage:
--   psql "$DATABASE_URL" -v ON_ERROR_STOP=1 -f scripts/clean-postgres-bench.sql
--
--   docker exec -i marquee-v2-postgres psql -U marquee -d marquee -v ON_ERROR_STOP=1 \
--     -f - < scripts/clean-postgres-bench.sql

\if :{?all}
\else
  \set all false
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

SELECT set_config('marquee.clean_all', :'all', true);
SELECT set_config('marquee.clean_root_movies', :'root_movies', true);
SELECT set_config('marquee.clean_root_movies_4k', :'root_movies_4k', true);
SELECT set_config('marquee.clean_root_tv', :'root_tv', true);

DO $$
DECLARE
    v_all            BOOLEAN := lower(current_setting('marquee.clean_all')) IN ('true', '1', 'yes', 'on');
    v_root_movies    TEXT    := current_setting('marquee.clean_root_movies');
    v_root_movies_4k TEXT    := current_setting('marquee.clean_root_movies_4k');
    v_root_tv        TEXT    := current_setting('marquee.clean_root_tv');
BEGIN
    IF v_all THEN
        DELETE FROM library_routing_rules;
        DELETE FROM version_targets;
        DELETE FROM media_items;
        DELETE FROM root_folders;
        DELETE FROM libraries;
        DELETE FROM tags;
        DELETE FROM genres;
    ELSE
        -- 1. Remove benchmark media items (cascades targets, files, seasons, episodes, joins)
        DELETE FROM media_items
         WHERE overview LIKE 'Synthetic benchmark %';

        -- 2. Remove benchmark routing rule
        DELETE FROM library_routing_rules
         WHERE name = 'Route 4K Movies to Movies 4K';

        -- 3. Remove seeded root folders only if no version_targets remain on them
        DELETE FROM root_folders rf
         WHERE rf.path IN (v_root_movies, v_root_movies_4k, v_root_tv)
           AND NOT EXISTS (
               SELECT 1 FROM version_targets vt WHERE vt.root_folder_id = rf.id
           );

        -- 4. Remove seeded libraries only if no version_targets remain in them
        DELETE FROM libraries l
         WHERE l.name IN ('Movies', 'Movies 4K', 'TV Shows')
           AND NOT EXISTS (
               SELECT 1 FROM version_targets vt WHERE vt.library_id = l.id
           );

        -- 5. Remove seeded tags only if unused
        DELETE FROM tags t
         WHERE t.name IN ('4k', 'remux', 'dolby-vision', 'hdr10', 'classic', 'kids', 'sci-fi-fav')
           AND NOT EXISTS (SELECT 1 FROM version_target_tags vtt WHERE vtt.tag_id = t.id)
           AND NOT EXISTS (SELECT 1 FROM library_default_tags ldt WHERE ldt.tag_id = t.id);

        -- 6. Remove seeded genres only if unused
        DELETE FROM genres g
         WHERE g.name IN ('Action', 'Sci-Fi', 'Drama', 'Thriller', 'Comedy', 'Horror', 'Animation', 'Documentary', 'Crime', 'Fantasy')
           AND NOT EXISTS (SELECT 1 FROM media_item_genres mig WHERE mig.genre_id = g.id);
    END IF;
END $$;

COMMIT;

-- Summary verification (remaining rows)
SELECT 'libraries' AS table_name, COUNT(*) AS remaining_rows FROM libraries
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
