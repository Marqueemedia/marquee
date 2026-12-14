#!/bin/sh
set -eu

PUID="${PUID:-1000}"
PGID="${PGID:-1000}"
UMASK="${UMASK:-002}"
CONFIG_DIR="${CONFIG_DIR:-/config}"

case "$PUID" in
    ''|*[!0-9]*) echo "Invalid PUID: $PUID (expected non-negative integer)" >&2; exit 1 ;;
esac
case "$PGID" in
    ''|*[!0-9]*) echo "Invalid PGID: $PGID (expected non-negative integer)" >&2; exit 1 ;;
esac
case "$UMASK" in
    0[0-7][0-7][0-7]|[0-7][0-7][0-7]) ;;
    *) echo "Invalid UMASK: '$UMASK' (expected 3- or 4-digit octal mask such as 002 or 0002)" >&2; exit 1 ;;
esac

umask "$UMASK"
if [ ! -d "$CONFIG_DIR" ]; then
    mkdir -p "$CONFIG_DIR"
fi

# If running as root, adjust marquee user/group to match PUID/PGID and drop privileges.
if [ "$(id -u)" = "0" ]; then
    if [ "$(id -g marquee)" != "$PGID" ]; then
        groupmod -o -g "$PGID" marquee
    fi
    if [ "$(id -u marquee)" != "$PUID" ]; then
        usermod -o -u "$PUID" marquee
    fi

    # Selectively repair ownership up to depth 2 only where owner/group differs, ignoring
    # EPERM/EROFS so NFS root_squash mounts and read-only secret mounts never fail startup.
    find "$CONFIG_DIR" -maxdepth 2 \( ! -uid "$PUID" -o ! -gid "$PGID" \) \
        -exec chown -h "$PUID:$PGID" {} + 2>/dev/null || true

    # Explicitly verify CONFIG_DIR is writable as the target PUID/PGID before launching.
    if ! gosu marquee:marquee sh -c 'test -d "$1" && test -w "$1"' _ "$CONFIG_DIR"; then
        echo "ERROR: CONFIG_DIR '$CONFIG_DIR' is not writable by PUID=$PUID PGID=$PGID." >&2
        echo "Ensure the host/NAS volume permissions allow UID $PUID / GID $PGID to write to '$CONFIG_DIR' (for NFS root_squash or read-only mounts, adjust ownership on the host)." >&2
        exit 1
    fi

    exec gosu marquee:marquee /usr/local/bin/marquee "$@"
fi

if [ ! -d "$CONFIG_DIR" ] || [ ! -w "$CONFIG_DIR" ]; then
    echo "ERROR: CONFIG_DIR '$CONFIG_DIR' is not writable by UID $(id -u) / GID $(id -g)." >&2
    exit 1
fi

exec /usr/local/bin/marquee "$@"
