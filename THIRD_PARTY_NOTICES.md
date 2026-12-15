# Third-Party Notices & Attributions

Marquee v2 is licensed under the **GNU Affero General Public License v3.0 or later (`AGPL-3.0-or-later`)** — see [`LICENSE`](./LICENSE).

Marquee integrates with third-party metadata APIs, community-maintained datasets, open-source libraries, fonts, and container runtime tools. This document provides required attributions, license notices, and trademark disclaimers.

---

## 1. Metadata & Media Data Providers

### The Movie Database (TMDB)
- **Website:** https://www.themoviedb.org/
- **Notice:** *This product uses the TMDB API but is not endorsed or certified by TMDB.*
- **Terms:** Free tier usage is subject to the [TMDB API Terms of Use](https://www.themoviedb.org/api-terms-of-use).

### TheTVDB
- **Website:** https://thetvdb.com/
- **Notice:** *Metadata provided by [TheTVDB](https://thetvdb.com/). Please consider adding missing information or subscribing.*
- **Terms:** Usage of TheTVDB API v4 is subject to [TheTVDB Terms of Service](https://thetvdb.com/terms) and requires a user-supplied API key / Subscriber PIN or a licensed project key.

### TVMaze
- **Website:** https://www.tvmaze.com/
- **License:** [Creative Commons Attribution-ShareAlike 4.0 International (CC BY-SA 4.0)](https://creativecommons.org/licenses/by-sa/4.0/)
- **Notice:** Show broadcast network and episode air-time metadata is retrieved from the [TVMaze API](https://www.tvmaze.com/api), licensed under CC BY-SA 4.0. This product uses the TVMaze API but is not endorsed or certified by TVMaze.

### AniList
- **Website:** https://anilist.co/
- **Notice:** Anime title aliases, airing schedules, and relation graphs are retrieved via the [AniList GraphQL API v2](https://anilist.gitbook.io/anilist-apiv2-docs/). Marquee is an unofficial third-party client and is not affiliated with or endorsed by AniList.

### SeaDex (`releases.moe`)
- **Website:** https://releases.moe/
- **Notice:** Curated anime release recommendations are fetched at runtime from the community-maintained SeaDex API (`releases.moe`) with local response caching.

### TheXEM
- **Website:** https://thexem.info/
- **Notice:** Scene-to-TVDB/AniDB episode numbering mappings are retrieved from TheXEM (`thexem.info`).

---

## 2. Community Quality Guides & Mapping Datasets

### TRaSH Guides
- **Repository:** https://github.com/TRaSH-Guides/Guides
- **License:** MIT License
- **Usage:** Marquee includes default quality size definitions (MB/min) and recommended naming presets adapted from TRaSH Guides, and optionally syncs custom formats, quality profiles, and bad release group lists directly from `TRaSH-Guides/Guides` at runtime.

```text
MIT License

Copyright (c) TRaSH-Guides Contributors

Permission is hereby granted, free of charge, to any person obtaining a copy
of this software and associated documentation files (the "Software"), to deal
in the Software without restriction, including without limitation the rights
to use, copy, modify, merge, publish, distribute, sublicense, and/or sell
copies of the Software, and to permit persons to whom the Software is
furnished to do so, subject to the following conditions:

The above copyright notice and this permission notice shall be included in all
copies or substantial portions of the Software.

THE SOFTWARE IS PROVIDED "AS IS", WITHOUT WARRANTY OF ANY KIND, EXPRESS OR
IMPLIED, INCLUDING BUT NOT LIMITED TO THE WARRANTIES OF MERCHANTABILITY,
FITNESS FOR A PARTICULAR PURPOSE AND NONINFRINGEMENT. IN NO EVENT SHALL THE
AUTHORS OR COPYRIGHT HOLDERS BE LIABLE FOR ANY CLAIM, DAMAGES OR OTHER
LIABILITY, WHETHER IN AN ACTION OF CONTRACT, TORT OR OTHERWISE, ARISING FROM,
OUT OF OR IN CONNECTION WITH THE SOFTWARE OR THE USE OR OTHER DEALINGS IN THE
SOFTWARE.
```

### Dictionarry / Profilarr
- **Repository:** https://github.com/Dictionarry-Hub/database
- **License:** MIT License
- **Usage:** Marquee optionally syncs YAML custom formats, quality profiles, and banned release group lists from `Dictionarry-Hub/database` (or user-configured mirrors) at runtime.

### Fribb/anime-lists
- **Repository:** https://github.com/Fribb/anime-lists
- **Usage:** Cross-ID anime mappings (AniList, AniDB, MAL, TMDB, TVDB, IMDb) are fetched dynamically at runtime from `Fribb/anime-lists` (`anime-list-full.json`). This dataset is **not** vendored or redistributed inside the Marquee repository or Docker image.

---

## 3. Bundled Fonts & UI Assets

### Geist & Geist Mono (`@fontsource-variable/geist`, `@fontsource-variable/geist-mono`)
- **Copyright:** Copyright (c) 2023 Vercel Inc.
- **License:** [SIL Open Font License 1.1 (OFL-1.1)](https://openfontlicense.org/)
- **Notice:** Bundled into the embedded web UI (`ui/dist/`). The Geist font family is licensed under the SIL Open Font License, Version 1.1, with no Reserved Font Name restrictions waived except as permitted by OFL-1.1. The font files may not be sold by themselves.

### Lucide Icons (`lucide-vue-next`)
- **Copyright:** Copyright (c) Lucide Contributors (and Feather Icons, Copyright (c) 2013-2023 Cole Bemis)
- **License:** ISC License (Lucide) / MIT License (Feather)

---

## 4. Open-Source Software Dependencies

Marquee is built using permissive open-source Rust crates (`Cargo.lock`) and JavaScript/TypeScript packages (`ui/package-lock.json`), including:

- **Rust Backend:** `axum`, `tokio`, `sea-orm`, `sqlx`, `reqwest`, `rustls`, `utoipa`, `serde`, `argon2`, `chacha20poly1305`, `moka`, `governor`, `backon`, `quick-xml`, `serde-saphyr`, `tracing`, and their transitive dependencies (licensed under `MIT`, `Apache-2.0`, `BSD-2-Clause`, `BSD-3-Clause`, `ISC`, `Zlib`, `Unicode-3.0`, `CDLA-Permissive-2.0`, `CC0-1.0`, `0BSD`, and `Unlicense`).
- **Web UI:** `vue`, `vue-router`, `pinia`, `vue-i18n`, `reka-ui`, `@vueuse/core`, `tailwindcss`, `lucide-vue-next`, and their transitive dependencies (licensed under `MIT`, `Apache-2.0`, `ISC`, `BSD-2-Clause`, `BSD-3-Clause`, `OFL-1.1`, and `0BSD`).

The exact versions and license metadata for every dependency are recorded in [`Cargo.lock`](./Cargo.lock) and [`ui/package-lock.json`](./ui/package-lock.json).

---

## 5. Container Runtime Tools

The official Docker image (`Dockerfile`) is based on **Debian** (`debian:trixie-slim`) and installs runtime system packages from Debian's official repositories:
- **FFmpeg / ffprobe** — invoked as an external subprocess for media file probing (LGPL/GPL; source packages distributed by Debian).
- **gosu** — privilege-drop entrypoint helper (Apache-2.0).
- **curl**, **ca-certificates**, **tzdata** — standard Debian runtime utilities.

---

## 6. Trademark & Affiliation Disclaimer

Marquee is an independent project. All product names, logos, and brands mentioned or integrated with—including **Radarr**, **Sonarr**, **Prowlarr**, **Servarr**, **Plex**, **Jellyfin**, **Emby**, **qBittorrent**, **Transmission**, **Deluge**, **rTorrent**, **SABnzbd**, **NZBGet**, **Discord**, **Telegram**, **Pushover**, **ntfy**, and **Gotify**—are the property of their respective owners. Marquee's `/api/v3` compatibility layer is a clean-room implementation and is not affiliated with, endorsed by, or sponsored by Radarr, Sonarr, or the Servarr team.
