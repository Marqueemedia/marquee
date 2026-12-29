#!/usr/bin/env bash
set -euo pipefail

# Marquee v2 — PostgreSQL Live Test Bench Seeder Runner
#
# Runs scripts/seed-postgres-bench.sql against either a direct PostgreSQL URL
# (via local `psql`) or a running PostgreSQL Docker container (`docker exec`),
# and optionally creates empty stub `.mkv` files on disk for testing Bulk Organize
# and Disk Rescan live.
#
# Examples:
#   # Direct PostgreSQL URL:
#   ./scripts/seed-postgres-bench.sh --url "postgres://marquee:marquee@127.0.0.1:5432/marquee" --reset
#
#   # Running Docker Postgres container (no local psql required):
#   ./scripts/seed-postgres-bench.sh --docker-container marquee-postgres --db marquee --user marquee --reset
#
#   # Custom scale + create stub files on disk for Bulk Organize testing:
#   ./scripts/seed-postgres-bench.sh --url "$DATABASE_URL" --reset --movies 3000 --series 30 \
#     --create-files-dir /mnt/test-media

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
SQL_FILE="${SCRIPT_DIR}/seed-postgres-bench.sql"

DATABASE_URL="${DATABASE_URL:-}"
DOCKER_CONTAINER=""
PG_USER="marquee"
PG_DB="marquee"
RESET="false"
MOVIES="3000"
DUAL_4K="600"
ONLY_4K="400"
SERIES="30"
ROOT_MOVIES="/media/movies"
ROOT_MOVIES_4K="/media/movies-4k"
ROOT_TV="/media/tv"
CREATE_FILES_DIR=""
MAX_STUB_FILES="0" # 0 = all files

usage() {
  sed -n '3,19p' "$0" | sed 's/^# \{0,1\}//'
  cat <<EOF

Options:
  --url <postgres_url>          PostgreSQL connection URL (or set DATABASE_URL)
  --docker-container <name>     Run psql inside this running Postgres container
  --user <pg_user>              Postgres user when using --docker-container (default: marquee)
  --db <pg_db>                  Postgres database when using --docker-container (default: marquee)
  --reset                       Clear existing media, libraries, tags, genres, and routing rules first
  --movies <N>                  Total movies to seed (default: 3000)
  --dual-4k <N>                 Movies in BOTH Movies & Movies 4K (default: 600)
  --only-4k <N>                 Movies ONLY in Movies 4K (default: 400)
  --series <N>                  Total TV series (3 seasons x 8 eps each, default: 30)
  --root-movies <path>          Root folder path for Movies library (default: /media/movies)
  --root-movies-4k <path>       Root folder path for Movies 4K library (default: /media/movies-4k)
  --root-tv <path>              Root folder path for TV Shows library (default: /media/tv)
  --create-files-dir <host_dir> Also create stub .mkv files on host under <host_dir>/{movies,movies-4k,tv}
  --max-stub-files <N>          Limit stub .mkv files created on disk (default: 0 = all)
  -h, --help                    Show this help
EOF
}

while [[ $# -gt 0 ]]; do
  case "$1" in
    --url) DATABASE_URL="$2"; shift 2 ;;
    --docker-container) DOCKER_CONTAINER="$2"; shift 2 ;;
    --user) PG_USER="$2"; shift 2 ;;
    --db) PG_DB="$2"; shift 2 ;;
    --reset) RESET="true"; shift ;;
    --movies) MOVIES="$2"; shift 2 ;;
    --dual-4k) DUAL_4K="$2"; shift 2 ;;
    --only-4k) ONLY_4K="$2"; shift 2 ;;
    --series) SERIES="$2"; shift 2 ;;
    --root-movies) ROOT_MOVIES="$2"; shift 2 ;;
    --root-movies-4k) ROOT_MOVIES_4K="$2"; shift 2 ;;
    --root-tv) ROOT_TV="$2"; shift 2 ;;
    --create-files-dir) CREATE_FILES_DIR="$2"; shift 2 ;;
    --max-stub-files) MAX_STUB_FILES="$2"; shift 2 ;;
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

echo "Seeding PostgreSQL test bench (movies=${MOVIES}, dual_4k=${DUAL_4K}, only_4k=${ONLY_4K}, series=${SERIES}, reset=${RESET})..."
run_psql -v ON_ERROR_STOP=1 \
  -v "reset=${RESET}" \
  -v "movies=${MOVIES}" \
  -v "dual_4k=${DUAL_4K}" \
  -v "only_4k=${ONLY_4K}" \
  -v "series=${SERIES}" \
  -v "root_movies=${ROOT_MOVIES}" \
  -v "root_movies_4k=${ROOT_MOVIES_4K}" \
  -v "root_tv=${ROOT_TV}" \
  -f - < "$SQL_FILE"

if [[ -n "$CREATE_FILES_DIR" ]]; then
  echo "Creating stub .mkv files under ${CREATE_FILES_DIR}..."
  mkdir -p "${CREATE_FILES_DIR}/movies" "${CREATE_FILES_DIR}/movies-4k" "${CREATE_FILES_DIR}/tv"
  LIMIT_CLAUSE=""
  if [[ "$MAX_STUB_FILES" -gt 0 ]]; then
    LIMIT_CLAUSE="LIMIT ${MAX_STUB_FILES}"
  fi
  COUNT=0
  while IFS=$'\t' read -r lib_name folder_path rel_path; do
    [[ -z "$rel_path" ]] && continue
    case "$lib_name" in
      "Movies")    sub="movies" ;;
      "Movies 4K") sub="movies-4k" ;;
      "TV Shows")  sub="tv" ;;
      *) continue ;;
    esac
    full_path="${CREATE_FILES_DIR}/${sub}/${folder_path}/${rel_path}"
    mkdir -p "$(dirname "$full_path")"
    if [[ ! -f "$full_path" ]]; then
      printf 'MARQUEE-BENCH-STUB\n' > "$full_path"
      COUNT=$((COUNT + 1))
    fi
  done < <(
    run_psql -t -A -F $'\t' -c "
      SELECT l.name, vt.folder_path, mf.relative_path
      FROM media_files mf
      JOIN version_targets vt ON vt.id = mf.version_target_id
      JOIN libraries l ON l.id = vt.library_id
      ORDER BY mf.id
      ${LIMIT_CLAUSE};
    "
  )
  echo "Created ${COUNT} stub file(s) under ${CREATE_FILES_DIR}."
fi

echo "Done."
