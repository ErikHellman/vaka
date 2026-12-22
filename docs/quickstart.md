# Quickstart

## 1. Run Vaka

1. Get the source and copy the example settings:

   ```sh
   git clone https://github.com/ErikHellman/vaka && cd vaka
   cp .env.example .env
   ```

2. In `.env`, set `VAKA_ADMIN_EMAIL`, `VAKA_ADMIN_PASSWORD` (at least 12 characters),
   `CLICKHOUSE_PASSWORD` and `VAKA_PUBLIC_URL`.
3. Start Vaka and check that it is healthy:

   ```sh
   docker compose up -d
   curl http://localhost:8080/health    # {"ok":true,...}
   ```

This starts Vaka and ClickHouse. Vaka keeps its metadata in SQLite. For Postgres, TLS and other
options, see [self-hosting](self-hosting.md).

## 2. Create an API token

1. Open `http://localhost:8080/ui`.
2. Sign in with the admin account from `.env`.
3. Open **Tokens** and create a token:
   - Select **write** and **all projects** for an agent that creates projects.
   - Select **read** for agents or team members that only investigate. They do not see the
     write tools ([read-only access](mcp.md#read-only-access-for-a-team-read-write-for-yourself)).

A token starts with `vt_`. Vaka shows it only one time.

## 3. Connect your coding agent

Add Vaka as an MCP server (Streamable HTTP). Use the token as a bearer token. For Claude Code:

```sh
claude mcp add --transport http vaka http://localhost:8080/mcp \
  --header "Authorization: Bearer vt_..."
```

Then ask the agent: *"Create a Vaka project for this app and install the SDK."* The agent uses
the `create_project` and `get_install_instructions` tools and follows the install guide.

## 4. Or do it manually

```sh
export VAKA_URL=http://localhost:8080 VAKA_TOKEN=vt_...
curl -s -X POST $VAKA_URL/api/v1/projects -H "Authorization: Bearer $VAKA_TOKEN" \
  -H 'Content-Type: application/json' -d '{"name": "My web app", "platform": "javascript"}'
```

The response contains:

- `ingest_key`: the project's ingest key (`vk_...`).
- `install_instructions_url`: a URL that returns the install guide in Markdown, with the key and
  the endpoint filled in.

Follow the install guide, or read the SDK pages: [JavaScript](sdk-javascript.md),
[Android](sdk-android.md), [iOS](sdk-ios.md), [Rust](sdk-rust.md), [Go](sdk-go.md),
[JVM](sdk-jvm.md), [Node.js](sdk-node.md), [Python](sdk-python.md), [.NET](sdk-dotnet.md),
[HTTP](sdk-http.md).

## 5. Check that data arrives

```sh
vaka send-test-event --key vk_...       # or: VAKA_KEY=vk_... vaka send-test-event
vaka issues -p my-web-app
```

To get the CLI, do one of these:

- Install it with `cargo install --git https://github.com/ErikHellman/vaka vaka`.
- Use the binary in the Docker image: `docker compose exec vaka vaka --help`.
