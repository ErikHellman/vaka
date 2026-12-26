# Deploy on Fly.io

Vaka runs on [Fly.io](https://fly.io) as two apps:

- The server. It is public over HTTPS.
- ClickHouse. It is private. Only the Fly internal network can connect to it.

The metadata stays in SQLite on a volume. The approximate cost is one shared-cpu-1x machine, one
shared-cpu-2x machine and two small volumes.

## Settings

`fly.toml` does not support variables. Thus the repository has templates
(`deploy/fly/vaka.fly.toml.tmpl` and `deploy/fly/clickhouse/fly.toml.tmpl`) and a script,
`deploy/fly/fly.sh`, that fills them in.

- The script reads `deploy/fly/fly.env`. Git ignores this file. Start from
  `deploy/fly/fly.env.example`.
- Variables that are set in your shell have priority over the file.
- `VAKA_FLY_ENV=path/to/file` selects a different file. This is useful for more than one
  instance.

| Variable | Default | Meaning |
| --- | --- | --- |
| `VAKA_FLY_APP` | required | The server app name. Fly app names are global, so select a unique name. |
| `VAKA_FLY_CLICKHOUSE_APP` | `<VAKA_FLY_APP>-clickhouse` | The private ClickHouse app. The server connects to `<name>.internal:8123`. |
| `VAKA_FLY_REGION` | `arn` | The region for both apps and volumes (`fly platform regions`). |
| `VAKA_PUBLIC_URL` | `https://<VAKA_FLY_APP>.fly.dev` | The public URL for links, alerts and install guides. |
| `VAKA_FLY_ORG` | your personal organization | The organization for the apps. |
| `VAKA_FLY_IMAGE` | build from source | Deploy a published image, for example `ghcr.io/erikhellman/vaka:0.9.3`. |
| `VAKA_FLY_VM_SIZE`, `VAKA_FLY_VM_MEMORY` | `shared-cpu-1x`, `512mb` | The server machine. |
| `VAKA_FLY_VOLUME_GB` | `3` | The server volume (SQLite and debug files). |
| `VAKA_FLY_CLICKHOUSE_VM_SIZE`, `VAKA_FLY_CLICKHOUSE_VM_MEMORY` | `shared-cpu-2x`, `2gb` | The ClickHouse machine. |
| `VAKA_FLY_CLICKHOUSE_VOLUME_GB` | `10` | The ClickHouse volume. |
| `VAKA_ADMIN_EMAIL`, `VAKA_ADMIN_PASSWORD` | | The first owner account. `launch` sets them as secrets. If the password is empty, the script makes one and prints it. |

Set all other [server settings](self-hosting.md#configuration) as Fly secrets, for example
`fly secrets set -a <app> VAKA_RESEND_API_KEY=re_...`.

## First deploy

1. Install [flyctl](https://fly.io/docs/flyctl/install/).
2. Run `fly auth login`.
3. Run these commands:

```sh
git clone https://github.com/ErikHellman/vaka && cd vaka
cp deploy/fly/fly.env.example deploy/fly/fly.env   # set VAKA_FLY_APP and VAKA_ADMIN_EMAIL
deploy/fly/fly.sh config    # check the resolved settings
deploy/fly/fly.sh launch
```

`launch` does these steps:

1. It writes `fly.toml` and `deploy/fly/clickhouse/fly.toml`.
2. It creates the two apps and their volumes.
3. It makes a ClickHouse password and sets it as a secret on both apps.
4. It sets the admin account.
5. It deploys ClickHouse, then the server.

The script skips each step that is already done, so you can run it again safely. When it is
complete, open `<VAKA_PUBLIC_URL>/ui`.

Each app runs on one machine, because a volume belongs to one machine. The script deploys with
`--ha=false`, so Fly does not add a second machine. Fly makes a snapshot of the volumes each day.

## Redeploys and upgrades

```sh
git pull
deploy/fly/fly.sh deploy            # both apps
deploy/fly/fly.sh deploy server     # only the server (the usual upgrade)
deploy/fly/fly.sh render            # only write the fly.toml files, e.g. to run fly commands by hand
```

Do not edit the generated `fly.toml` files. Change `fly.env` or the templates, then run the
script again.

## Custom domain

```sh
fly certs add vaka.example.com -a <VAKA_FLY_APP>
```

1. Add the DNS records that the command prints.
2. Set `VAKA_PUBLIC_URL=https://vaka.example.com` in `fly.env`.
3. Run `deploy/fly/fly.sh deploy server`.

## Move away from Fly.io

Apps that send data to `https://<app>.fly.dev` can continue to work after you move the instance
to a different host. `deploy/fly/forward/` changes the Fly app into a small Caddy forwarder that
sends all requests to the new host:

```sh
fly deploy -a <VAKA_FLY_APP> -c deploy/fly/forward/fly.toml -e VAKA_FORWARD_TO=vaka.example.com
```

`deploy/hetzner/README.md` describes the full move to one VM, including the copy of the
ClickHouse data.
