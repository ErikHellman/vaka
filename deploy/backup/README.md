# Backups for a Docker Compose host

`backup.sh` saves everything a Vaka host holds to an encrypted [restic](https://restic.net)
repository in any S3-compatible bucket: a consistent ClickHouse `BACKUP`, a consistent copy of
the metadata database, the stored files (debug files, attachments, replays), Caddy's certificates
and `.env`. A systemd timer runs it every night and keeps 7 daily, 4 weekly and 6 monthly snapshots.

## Set up

1. Create a private bucket and an access key that can only use that bucket.
2. As root on the server:

   ```sh
   apt-get install -y restic sqlite3
   install -m 600 /dev/null /etc/vaka-backup.env
   cat >> /etc/vaka-backup.env <<CONF
   RESTIC_REPOSITORY=s3:https://s3.fr-par.scw.cloud/<bucket>/vaka
   RESTIC_PASSWORD=$(openssl rand -base64 32)
   AWS_ACCESS_KEY_ID=<key id>
   AWS_SECRET_ACCESS_KEY=<secret>
   CONF
   cp /opt/vaka/deploy/backup/vaka-backup.{service,timer} /etc/systemd/system/
   systemctl daemon-reload && systemctl enable --now vaka-backup.timer
   systemctl start vaka-backup.service && journalctl -u vaka-backup -n 20   # first run
   ```

3. **Copy `RESTIC_PASSWORD` to a password manager.** The backups are unreadable without it, and
   the only other copy is on the server you are protecting against losing.

ClickHouse needs the `backups` disk from `deploy/clickhouse/backups.xml`, which
`docker-compose.yml` mounts; run `docker compose up -d clickhouse` once after updating the checkout.

`backup.sh snapshots` lists what is stored and `backup.sh check` verifies it. A failed run shows
in `systemctl status vaka-backup` and `journalctl -u vaka-backup`.

## Restore

On a fresh host prepared with `deploy/hetzner/setup.sh`, with `/etc/vaka-backup.env` in place:

```sh
set -a; . /etc/vaka-backup.env; set +a
restic restore latest --tag vaka --target /tmp/restore
cd /opt/vaka
cp /tmp/restore/opt/vaka/.env .env
docker compose up -d clickhouse && docker compose stop vaka

# Files and metadata into Vaka's data volume
data=$(docker volume inspect -f '{{.Mountpoint}}' vaka_vaka-data)
cp -a /tmp/restore/var/lib/docker/volumes/vaka_vaka-data/_data/. "$data"/
cp /tmp/restore/var/backups/vaka/vaka.db "$data"/vaka.db && rm -f "$data"/vaka.db-wal "$data"/vaka.db-shm
chown -R 10001 "$data"

# ClickHouse
backups=$(docker volume inspect -f '{{.Mountpoint}}' vaka_clickhouse-backups)
cp -a /tmp/restore/var/lib/docker/volumes/vaka_clickhouse-backups/_data/vaka-* "$backups"/
docker compose exec -u root clickhouse chown -R clickhouse:clickhouse /backups
name=$(basename "$backups"/vaka-*)
docker compose exec clickhouse sh -c "clickhouse-client --user \$CLICKHOUSE_USER --password \$CLICKHOUSE_PASSWORD -q \"RESTORE DATABASE vaka FROM Disk('backups', '$name')\""

docker compose up -d
```

Try a restore on a scratch VM once, so you know it works before you need it.
