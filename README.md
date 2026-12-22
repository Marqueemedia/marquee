<p align="center">
  <img src="./ui/public/favicon.svg" alt="Marquee" width="72" height="72" />
</p>

<h1 align="center">Marquee v2</h1>

<p align="center">
  <strong>A self-contained, single-binary media management platform for Movies, TV, Anime, and Multi-Version libraries.</strong><br />
  Built in Rust (<code>axum</code>, <code>sea-orm</code>, <code>tokio</code>, 100% <code>rustls</code>) with an embedded Vue 3 UI — supporting both <strong>SQLite</strong> and <strong>PostgreSQL</strong>.
</p>

> **Status: Release Candidate (`v2.0.0-rc.1`)** — Feature-complete and actively tested. Mount your media read-only (`:ro`) or enable **Read-Only Safe Mode** (`MARQUEE_READ_ONLY=true`) to try scanning and browsing with zero disk writes.

---

## Why Marquee?

Marquee brings Movies, TV, Anime, and native Multi-Version management (such as keeping a **4K Remux** and a **1080p Stream** copy side-by-side on the same title) into **one fast binary on one port (`9898`)** with zero external runtime dependencies (no separate Node, Redis, or Nginx processes).

---

## Screenshots

### Native Multi-Version Targets (Side-by-Side 4K Remux + 1080p Stream)
![Marquee Multi-Version Media Detail](./docs/screenshots/media-versions.png)

### Multi-Library & Automatic Version Routing Rules
![Marquee Versions and Routing Rules](./docs/screenshots/versions-routing.png)

### Unified Dashboard (Movies, TV & Anime)
![Marquee Dashboard](./docs/screenshots/dashboard.png)

### Customizable Dark & Light Themes
![Marquee Appearance and Themes](./docs/screenshots/appearance-themes.png)

---

### Key Features

- **Unified Libraries & Native Multi-Version Targets**
  - Manage physical Movies, TV, and Anime libraries alongside dynamic **Virtual Libraries** and **Automatic Routing Rules**.
  - Track multiple independent versions per title (different quality profiles, root folders, editions, and monitoring rules) without duplicating apps or libraries.
  - Built-in **Discover** shelves, TMDB **Collections** tracking, **Unmatched Media** triage queue, **Release Calendar** (with `.ics` feed), **Mass Edit**, and a **Read-Only Safe Mode** for risk-free library scanning.
  - Built-in **Requests & Quotas**, personal **Watchlists** (local, Plex, MDBList, Trakt), automated **Import Lists** (TMDB, MDBList, Trakt, IMDb, custom), and **User Invites**.
- **Zero-Config Metadata Relay, Quality Control & Anime Intelligence**
  - Works out of the box via the built-in **Marquee Metadata Relay** for **TheTVDB v4** (TV & Anime) and **TMDB** (Movies & Discover), with optional personal API keys or self-hosted relay override.
  - Choose between approachable **Simple Lifecycle Mode** (with curated presets and file size controls) or full **TRaSH Guides / Profilarr** Custom Formats, scoring, community sync, and a **Live Release Simulator**.
  - First-class anime support: fansub/batch filename parsing, **AniList**, **Fribb**, **TheXEM** scene ordering, and **SeaDex** release badges & scoring, alongside **TheTVDB**, **TMDB**, **IMDb**, **MDBList**, and **TVMaze** metadata.
- **Indexers, Download Clients & Autonomous Imports**
  - Native **Newznab / Torznab / Torrent RSS** indexers plus **Prowlarr** sync, rate limiting, freeleech preferences, and **Release Profiles**.
  - Supports **qBittorrent**, **Transmission**, **Deluge**, **rTorrent / ruTorrent**, **SABnzbd**, **NZBGet**, and **Torrent / Usenet Blackhole** with remote path mappings.
  - Tag-based **Delay Profiles**, hardlink-first atomic imports, pre-import malware/extension filtering, stalled download cleanup, optional cache-to-array seed relocation, and **Cross-Seed** webhook integration.
- **Media Servers, Notifications & `*arr` Compatibility**
  - Automatic library refreshes for **Plex**, **Jellyfin**, and **Emby**, plus configurable notification channels and HMAC-signed webhooks.
  - Native **`/api/v1`** REST API with interactive OpenAPI 3.1 docs (`/api/docs`) **plus** a built-in **Radarr / Sonarr v3 compatibility bridge** (`/radarr/api/v3`, `/sonarr/api/v3`, `/arr/library/{library_id}/api/v3`) for Overseerr, Jellyseerr, Prowlarr, Homepage, and companion tools.
- **Authentication, RBAC & Reverse-Proxy Hardening**
  - Local Argon2id accounts, **OIDC** (PKCE + group-to-role mapping), **Plex PIN OAuth**, **Jellyfin/Emby** login, and **Forward-Auth** (Authelia, Authentik, Pangolin, Cloudflare Access).
  - Granular **Role-Based Access Control** (built-in and custom roles), scoped API keys, ChaCha20-Poly1305 encrypted DB secrets, strict `TRUSTED_PROXIES` CIDR enforcement, and `PUBLIC_URL` subpath routing.
- **Responsive UI & Customizable Themes**
  - Embedded Vue 3 + Tailwind CSS v4 frontend designed for both desktop and mobile (`390px`–`1280px+`), customizable dashboard widgets, live SSE status updates, and 7 paired Dark/Light themes (`Neutral`, `Cinema Amber`, `Cobalt`, `Emerald`, `Violet`, `Crimson`, `Midnight OLED`).

---

## Quick Start (Docker)

Multi-architecture images (`linux/amd64` and `linux/arm64`) are published to GitHub Container Registry:

| Tag | Channel |
| :--- | :--- |
| `ghcr.io/marqueemedia/marquee:latest` | Latest stable release from `main` |
| `ghcr.io/marqueemedia/marquee:2.0` | Minor release series pin (recommended for production) |
| `ghcr.io/marqueemedia/marquee:develop` | Bleeding-edge test builds from `develop` |

### Option 1: Docker Compose (SQLite — Recommended Default)

Save as `docker-compose.yml`, or grab a ready-made file for your platform in [**`docker/compose/`**](./docker/compose/README.md) (Unraid SQLite & PostgreSQL, Synology DSM, TrueNAS SCALE, QNAP, Proxmox/Linux/Pi, Portainer/Dockge/Komodo, and Traefik):

```yaml
services:
  marquee:
    image: ghcr.io/marqueemedia/marquee:latest
    container_name: marquee
    restart: unless-stopped
    security_opt:
      - no-new-privileges:true
    ports:
      - "9898:9898"
    environment:
      - PUID=1000
      - PGID=1000
      - UMASK=002
      - TZ=UTC
      - CONFIG_DIR=/config
      # Uncomment if behind a reverse proxy or tunnel:
      # - PUBLIC_URL=https://marquee.example.com
      # - TRUSTED_PROXIES=127.0.0.1/32,172.16.0.0/12,10.0.0.0/8
    volumes:
      # Keep /config on local SSD/NVMe storage for SQLite WAL performance
      - ./config:/config
      # Unified data mount enables instant atomic moves & hardlinks (TRaSH Guides layout)
      - ./data:/data
      # Tip: use ./data:/data:ro while testing your first library scan
```

Start the stack and open **`http://localhost:9898`** to run the guided First-Run Setup wizard:

```bash
docker compose up -d
```

### Option 2: Docker Compose with PostgreSQL 17

The included [`docker-compose.yml`](./docker-compose.yml) bundles an optional PostgreSQL 17 service under the `postgres` profile:

1. Create a `.env` file alongside `docker-compose.yml`:
   ```env
   POSTGRES_PASSWORD=choose_a_strong_password
   DATABASE_URL=postgres://marquee:choose_a_strong_password@postgres:5432/marquee
   ```
2. Uncomment `DATABASE_URL` in `docker-compose.yml` and start with:
   ```bash
   docker compose --profile postgres up -d
   ```

### Option 3: Quick `docker run`

```bash
docker run -d \
  --name marquee \
  --restart unless-stopped \
  -p 9898:9898 \
  -e PUID=1000 \
  -e PGID=1000 \
  -e UMASK=002 \
  -e TZ=UTC \
  -v /path/to/config:/config \
  -v /path/to/data:/data \
  ghcr.io/marqueemedia/marquee:latest
```

### Option 4: Unraid Docker Template

Install the ready-to-use Unraid template ([`docker/unraid/marquee.xml`](./docker/unraid/marquee.xml)) directly from the Unraid terminal:

```bash
curl -fsSL https://raw.githubusercontent.com/Marqueemedia/marquee/main/docker/unraid/marquee.xml \
  -o /boot/config/plugins/dockerMan/templates-user/my-marquee.xml
```

Then open the Unraid WebUI → **Docker** → **Add Container** → **Select a template** → **Marquee**, adjust `/data` and `TZ`, and click **Apply**. (Prefer Docker Compose on Unraid? See [`docker-compose.unraid.yml`](./docker-compose.unraid.yml).)

### Quick Install Tips

- **Use one unified `/data` mount:** Following the [TRaSH Guides folder structure](https://trash-guides.info/File-and-Folder-Structure/How-to-set-up/Docker/) (e.g. `/data/torrents`, `/data/usenet`, `/data/media`) ensures Marquee and your download clients share a single filesystem for instant **hardlinks** and **atomic moves**.
- **Keep `/config` on local SSD/NVMe:** Avoid placing SQLite `/config/marquee.sqlite` on NFS/SMB network shares; on Unraid, prefer a cache pool path like `/mnt/cache/appdata/marquee`.
- **Platform `PUID` / `PGID` defaults:**
  - Standard Linux / Docker Desktop: `1000` / `1000`
  - Unraid: `99` (`nobody`) / `100` (`users`) — see [`docker-compose.unraid.yml`](./docker-compose.unraid.yml)
  - Synology DSM: `1026` / `100` (verify via `id <user>`)
  - TrueNAS SCALE: `568` / `568` (`apps`)
- **Test safely first:** Mount your media read-only (`-v /path/to/data:/data:ro`) or set `MARQUEE_READ_ONLY=true` to test scanning and matching without allowing any disk writes.
- **Reverse proxies:** Set `PUBLIC_URL` (supports subpaths like `https://example.com/marquee`) and `TRUSTED_PROXIES` to your proxy's IP/CIDR so forwarded IPs, HTTPS cookies, and Forward-Auth headers are trusted safely.

---

## Environment Variables

| Variable | Default | Description |
| :--- | :--- | :--- |
| `CONFIG_DIR` | `/config` (if present) else `./config` | Stores SQLite DB (`marquee.sqlite`), auto-generated `secret.key`, `backups/`, `certs/`, and logs |
| `DATABASE_URL` | *(empty → SQLite)* | Optional `postgres://...` or `postgresql://...` connection string |
| `MARQUEE_BIND` | `0.0.0.0:9898` | TCP bind address and port (use `[::]:9898` for dual-stack IPv6 + IPv4) |
| `PUBLIC_URL` | *(optional)* | Canonical external URL (e.g. `https://marquee.example.com` or `https://example.com/marquee`) |
| `TRUSTED_PROXIES` | *(empty)* | Comma-separated IPs/CIDRs permitted to supply `X-Forwarded-*` and Forward-Auth headers |
| `TRUST_CF_CONNECTING_IP` | `false` | Trust `CF-Connecting-IP` from peers matching `TRUSTED_PROXIES` (Cloudflare Tunnel / proxy) |
| `MARQUEE_SECRET_KEY` | *(auto-generated)* | 32-byte key (base64 or 64-char hex) for ChaCha20-Poly1305 DB secret encryption; falls back to `$CONFIG_DIR/secret.key` |
| `MARQUEE_PREVIOUS_SECRET_KEY` | *(optional)* | Fallback 32-byte key used during zero-downtime `marquee rotate-key` secret re-encryption |
| `MARQUEE_READ_ONLY` | `false` | Hard-locks Read-Only Safe Mode on (blocks all disk writes, imports, renames, and file deletions) |
| `MARQUEE_METADATA_RELAY_URL` | *(built-in relay)* | Override with a self-hosted relay URL, or set to `disabled` / `none` to turn off the built-in relay |
| `MARQUEE_METADATA_RELAY_TOKEN` | *(optional)* | Optional Bearer token sent only to `MARQUEE_METADATA_RELAY_URL` for private self-hosted relays |
| `FRAME_ANCESTORS` | `'self'` | CSP `frame-ancestors` directive (e.g. allow iframe embedding in Homepage/Homarr) |
| `RUST_LOG` | `marquee=info,tower_http=info` | Tracing log filter |
| `LOG_FORMAT` | `pretty` | Log output format (`pretty` or `json`) |
| `PUID` / `PGID` / `UMASK` / `TZ` | `1000` / `1000` / `002` / `UTC` | Docker runtime UID/GID, file creation mask, and container timezone |

---

## Local Development

### Prerequisites

- **Rust** (stable toolchain, edition 2024)
- **Node.js** 22+ (`24 LTS` recommended) and **npm**
- Optional: `ffprobe` on `PATH` for media file inspection

### 1. Build the Embedded Frontend

`marquee-server` embeds `ui/dist/` at compile time. Build it once before running `cargo`:

```bash
npm --prefix ui ci
npm --prefix ui run build
```

### 2. Run Backend & Frontend Dev Servers

```bash
# Terminal 1 — Rust API server on http://127.0.0.1:9898 (SQLite in ./config/marquee.sqlite)
cargo run -p marquee-server

# Terminal 2 — Vite dev server on http://localhost:5173 (proxies /api to 127.0.0.1:9898)
npm --prefix ui run dev
```

### 3. Verification & OpenAPI Codegen

```bash
# Frontend checks
npm --prefix ui run i18n:check
npm --prefix ui run typecheck
npm --prefix ui run test
npm --prefix ui run build

# Backend checks
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace

# Regenerate frontend OpenAPI types after /api/v1 changes
npm --prefix ui run api:export && npm --prefix ui run api:gen
```

---

## Architecture & Documentation

- [`docs/V2_DESIGN.md`](./docs/V2_DESIGN.md) — Workspace crate DAG (`marquee-domain`, `marquee-db`, `marquee-integrations`, `marquee-core`, `marquee-arr-v3`, `marquee-server`), database schema, and API contracts.
- [`AGENTS.md`](./AGENTS.md) — Engineering invariants and contributor guidelines.
- [`docker-compose.yml`](./docker-compose.yml) & [`docker-compose.unraid.yml`](./docker-compose.unraid.yml) — Ready-to-use Docker Compose templates (SQLite, PostgreSQL, rootless/hardened, and Unraid).

---

## Data Sources & Attributions

- **TMDB:** This product uses the [TMDB](https://www.themoviedb.org/) API but is not endorsed or certified by TMDB.
- **TheTVDB:** Metadata provided by [TheTVDB](https://thetvdb.com/). Please consider adding missing information or subscribing.
- **TVMaze:** Show schedule and network data is provided by [TVMaze](https://www.tvmaze.com/) under [CC BY-SA 4.0](https://creativecommons.org/licenses/by-sa/4.0/).
- **Anime & Community Datasets:** Anime metadata, cross-ID mappings, and release recommendations use [AniList](https://anilist.co/), [Fribb/anime-lists](https://github.com/Fribb/anime-lists), [TheXEM](https://thexem.info/), and [SeaDex](https://releases.moe/).
- **Quality & Naming Guides:** Default quality definitions, naming presets, and optional profile/bad-group syncs credit [TRaSH Guides](https://github.com/TRaSH-Guides/Guides) (MIT) and [Dictionarry / Profilarr](https://github.com/Dictionarry-Hub/database) (MIT).

Marquee is an independent project and is not affiliated with, endorsed by, or sponsored by Radarr, Sonarr, Servarr, Prowlarr, Plex, Jellyfin, Emby, or any supported download client or notification provider. See [`THIRD_PARTY_NOTICES.md`](./THIRD_PARTY_NOTICES.md) for full license notices, bundled font licenses (Geist / SIL OFL-1.1), and dependency details.

---

## License

Marquee v2 is free software licensed under the **GNU Affero General Public License v3.0 or later (`AGPL-3.0-or-later`)**. See [`LICENSE`](./LICENSE) for the full license text.
