# Platform Docker Compose Examples

Ready-to-use Docker Compose files tailored for popular self-hosted and NAS platforms. All examples use the multi-arch image (`linux/amd64` + `linux/arm64`) at `ghcr.io/marqueemedia/marquee:latest`.

| Platform | File | Default `PUID` / `PGID` | Notes |
| :--- | :--- | :--- | :--- |
| **Unraid (SQLite)** | [`../../docker-compose.unraid.yml`](../../docker-compose.unraid.yml) | `99` / `100` | Also available as a 1-click [Unraid Docker Template XML](../unraid/marquee.xml) |
| **Unraid (PostgreSQL 17)** | [`unraid-postgres.yml`](./unraid-postgres.yml) | `99` / `100` | Includes Postgres 17 healthcheck + Unraid WebUI/icon labels |
| **Synology DSM** | [`synology.yml`](./synology.yml) | `1026` / `100` | Built for Container Manager; verify UID/GID with `id <user>` |
| **TrueNAS SCALE** | [`truenas-scale.yml`](./truenas-scale.yml) | `568` / `568` | Electric Eel / Fangtooth Custom App YAML (`apps` user) |
| **QNAP** | [`qnap.yml`](./qnap.yml) | `1000` / `100` | Built for Container Station; adjust `/share/...` volume paths |
| **Linux / Proxmox LXC / Raspberry Pi** | [`linux.yml`](./linux.yml) | `1000` / `1000` | Native `amd64` and `arm64` support |
| **Portainer / Dockge / Komodo** | [`portainer-dockge.yml`](./portainer-dockge.yml) | `${PUID:-1000}` / `${PGID:-1000}` | Parameterized stack file for UI env-var configuration |
| **Traefik v3 (Reverse Proxy)** | [`traefik.yml`](./traefik.yml) | `1000` / `1000` | External `proxy` network, `PUBLIC_URL`, `TRUSTED_PROXIES`, and Traefik labels |
| **Generic (SQLite + Optional Postgres)** | [`../../docker-compose.yml`](../../docker-compose.yml) | `1000` / `1000` | Includes `--profile postgres` for optional PostgreSQL 17 |

## Universal Best Practices

- **Single `/data` mount:** Keep downloads (`/data/torrents`, `/data/usenet`) and media (`/data/media`) inside **one** mount (and on TrueNAS, inside the **same** ZFS dataset) so hardlinks and atomic moves work instantaneously.
- **Fast local storage for `/config`:** Keep `/config` on local SSD/NVMe storage (e.g. an Unraid cache pool or TrueNAS app pool) rather than NFS/SMB for optimal SQLite WAL reliability.
- **Test safely first:** Mount `/data` read-only (`:ro`) or set `MARQUEE_READ_ONLY=true` while testing your initial library scan.
- **Image channels:**
  - `:latest` — latest release from `main`
  - `:2.0` — minor release pin for predictable upgrades
  - `:develop` — bleeding-edge builds from `develop`
