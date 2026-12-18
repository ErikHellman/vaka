#!/usr/bin/env bash
# Nightly backup of a Docker Compose Vaka host to a restic repository (any S3-compatible bucket).
#
# What is saved, as one restic snapshot:
#   - ClickHouse: a consistent `BACKUP DATABASE` taken through the `backups` disk
#   - the metadata database: a consistent SQLite `.backup` copy (Postgres: a pg_dump)
#   - everything else in Vaka's data volume (debug files, attachments, replays, exports)
#   - Caddy's certificates and the checkout's .env
# restic encrypts on this host, so the bucket only ever sees ciphertext.
#
# Run as root (the systemd timer in this directory does). Settings come from /etc/vaka-backup.env:
#   RESTIC_REPOSITORY=s3:https://s3.fr-par.scw.cloud/<bucket>/vaka
#   RESTIC_PASSWORD=<long random value; without it the backups cannot be read. Keep a copy elsewhere>
#   AWS_ACCESS_KEY_ID=...  AWS_SECRET_ACCESS_KEY=...
# Optional: VAKA_DIR (/opt/vaka), KEEP_DAILY (7), KEEP_WEEKLY (4), KEEP_MONTHLY (6).
#
#   backup.sh            take a backup, then expire old snapshots
#   backup.sh check      verify the repository (reads a 5% sample of the data)
#   backup.sh snapshots  list snapshots
set -euo pipefail
umask 077

ENV_FILE=${VAKA_BACKUP_ENV:-/etc/vaka-backup.env}
[ -r "$ENV_FILE" ] || { echo "backup.sh: $ENV_FILE is missing (see deploy/backup/README.md)" >&2; exit 1; }
set -a
# shellcheck disable=SC1090
. "$ENV_FILE"
set +a
: "${RESTIC_REPOSITORY:?set RESTIC_REPOSITORY in $ENV_FILE}" "${RESTIC_PASSWORD:?set RESTIC_PASSWORD in $ENV_FILE}"
VAKA_DIR=${VAKA_DIR:-/opt/vaka}
STAGE=${VAKA_BACKUP_STAGE:-/var/backups/vaka}
cd "$VAKA_DIR"

case "${1:-backup}" in
  snapshots) exec restic snapshots ;;
  check) exec restic check --read-data-subset=5% ;;
  backup) ;;
  *) echo "usage: backup.sh [backup|check|snapshots]" >&2; exit 2 ;;
esac

# One value from the checkout's .env, without sourcing it.
dotenv() { sed -n "s/^$1=//p" .env | tail -n 1; }
volume() { docker volume inspect -f '{{.Mountpoint}}' "$(docker compose ps -q "$1" | xargs docker inspect -f "{{range .Mounts}}{{if eq .Destination \"$2\"}}{{.Name}}{{end}}{{end}}")"; }

restic cat config >/dev/null 2>&1 || restic init

rm -rf "$STAGE"
mkdir -p "$STAGE"
ch_dir=""
cleanup() {
  rm -rf "$STAGE"
  if [ -n "$ch_dir" ]; then rm -rf "$ch_dir"; fi
}
trap cleanup EXIT

data=$(volume vaka /data)
paths=("$STAGE" "$VAKA_DIR/.env")

# 1. Metadata. SQLite's online backup gives a consistent copy while the server keeps writing.
db_url=$(dotenv VAKA_DB_URL)
if [ -z "$db_url" ] || [[ $db_url == sqlite:* ]]; then
  sqlite3 "$data/vaka.db" ".timeout 30000" ".backup '$STAGE/vaka.db'"
  [ "$(sqlite3 "$STAGE/vaka.db" 'PRAGMA integrity_check')" = ok ] || { echo "backup.sh: the SQLite copy failed its integrity check" >&2; exit 1; }
else
  docker compose exec -T postgres pg_dump -U vaka -Fc vaka > "$STAGE/vaka.pgdump"
fi

# 2. ClickHouse. The password is read inside the container, so it never shows in a process list.
name="vaka-$(date -u +%Y%m%dT%H%M%SZ)"
db=$(dotenv VAKA_CLICKHOUSE_DATABASE)
db=${db:-vaka}
[[ $db =~ ^[A-Za-z0-9_]+$ ]] || { echo "backup.sh: unexpected ClickHouse database name" >&2; exit 1; }
backups=$(volume clickhouse /backups)
docker compose exec -T -u root clickhouse sh -c 'chown clickhouse:clickhouse /backups && rm -rf /backups/vaka-*'
ch_dir="$backups/$name"
docker compose exec -T clickhouse sh -c \
  "clickhouse-client --user \"\$CLICKHOUSE_USER\" --password \"\$CLICKHOUSE_PASSWORD\" -q \"BACKUP DATABASE $db TO Disk('backups', '$name')\"" >/dev/null
paths+=("$ch_dir")

# 3. Files in the data volume (the live database files are replaced by the copy from step 1).
paths+=("$data")
caddy=$(docker compose ps -q caddy 2>/dev/null || true)
if [ -n "$caddy" ]; then paths+=("$(volume caddy /data)"); fi

restic backup --tag vaka --host "$(hostname)" \
  --exclude "$data/vaka.db" --exclude "$data/vaka.db-wal" --exclude "$data/vaka.db-shm" \
  "${paths[@]}"

restic forget --tag vaka --host "$(hostname)" --prune \
  --keep-daily "${KEEP_DAILY:-7}" --keep-weekly "${KEEP_WEEKLY:-4}" --keep-monthly "${KEEP_MONTHLY:-6}"
echo "backup.sh: done ($name)"
