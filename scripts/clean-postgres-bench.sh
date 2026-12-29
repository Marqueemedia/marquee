#!/usr/bin/env bash
set -euo pipefail

# Marquee v2 — PostgreSQL Test Bench Cleanup Runner
#
# Removes benchmark entries seeded by scripts/seed-postgres-bench.sh while
# preserving users, roles, sessions, quality profiles, settings, and integrations.
#
# Examples:
#   # Targeted cleanup (only synthetic benchmark entries + empty seeded libraries):
#   ./scripts/clean-postgres-bench.sh --docker-container marquee-v2-postgres --user marquee --db marquee
#
#   # Full catalog wipe (all libraries/media/targets/tags/genres/routing rules):
#   ./scripts/clean-postgres-bench.sh --docker-container marquee-v2-postgres --user marquee --db marquee --all
#
#   # Direct PostgreSQL URL:
#   ./scripts/clean-postgres-bench.sh --url "postgres://marquee:marquee@127.0.0.1:5432/marquee"

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
SQL_FILE="${SCRIPT_DIR}/clean-postgres-bench.sql"

DATABASE_URL="${DATABASE_URL:-}"
DOCKER_CONTAINER=""
PG_USER="marquee"
PG_DB="marquee"
ALL="false"
ROOT_MOVIES="/media/movies"
ROOT_MOVIES_4K="/media/movies-4k"
ROOT_TV="/media/tv"
REMOVE_FILES_DIR=""

usage() {
  sed -n '3,17p' "$0" | sed 's/^# \{0,1\}//'
  cat <<EOF

Options:
  --url <postgres_url>          PostgreSQL connection URL (or set DATABASE_URL)
  --docker-container <name>     Run psql inside this running Postgres container
  --user <pg_user>              Postgres user when using --docker-container (default: marquee)
  --db <pg_db>                  Postgres database when using --docker-container (default: marquee)
  --all                         Wipe ALL libraries, media, targets, tags, genres, and routing rules
  --root-movies <path>          Root folder path for Movies library (default: /media/movies)
  --root-movies-4k <path>       Root folder path for Movies 4K library (default: /media/movies-4k)
  --root-tv <path>              Root folder path for TV Shows library (default: /media/tv)
  --remove-files-dir <host_dir> Also remove stub .mkv files previously created under <host_dir>/{movies,movies-4k,tv}
  -h, --help                    Show this help
EOF
}

while [[ $# -gt 0 ]]; do
  case "$1" in
    --url) DATABASE_URL="$2"; shift 2 ;;
    --docker-container) DOCKER_CONTAINER="$2"; shift 2 ;;
    --user) PG_USER="$2"; shift 2 ;;
    --db) PG_DB="$2"; shift 2 ;;
    --all) ALL="true"; shift ;;
    --root-movies) ROOT_MOVIES="$2"; shift 2 ;;
    --root-movies-4k) ROOT_MOVIES_4K="$2"; shift 2 ;;
    --root-tv) ROOT_TV="$2"; shift 2 ;;
    --remove-files-dir) REMOVE_FILES_DIR="$2"; shift 2 ;;
    -h|--help) usage; exit 0 ;;
    *) echo "Unknown option: $1" >&2; usage; exit 1 ;;
  esac
done

run_psql() {
  if [[ -n "$DOCKER_CONTAINER" ]]; then
    docker exec -i "$DOCKER_CONTAINER" psql -U "$PG_USER" -d "$PG_DB" "$@"
  elif [[ -n "$DATABASE_URL" ]]; then
    psql "$DATABASE_URL" "$@"
  else
    echo "Error: provide --url <postgres_url> (or DATABASE_URL) or --docker-container <name>" >&2
    exit 1
  fi
}

echo "Cleaning PostgreSQL test bench (all=${ALL})..."
run_psql -v ON_ERROR_STOP=1 \
  -v "all=${ALL}" \
  -v "root_movies=${ROOT_MOVIES}" \
  -v "root_movies_4k=${ROOT_MOVIES_4K}" \
  -v "root_tv=${ROOT_TV}" \
  -f - < "$SQL_FILE"

if [[ -n "$REMOVE_FILES_DIR" ]]; then
  echo "Removing stub media directories under ${REMOVE_FILES_DIR}/{movies,movies-4k,tv}..."
  rm -rf "${REMOVE_FILES_DIR}/movies" "${REMOVE_FILES_DIR}/movies-4k" "${REMOVE_FILES_DIR}/tv"
fi

echo "Done."
