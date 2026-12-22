# Privacy and data retention

Vaka is built so that analytics need no cookie banner and crash reports carry as little
personal data as possible. Defaults are strict; identification is opt-in.

## Web analytics

- No cookies, no localStorage, no fingerprinting beyond what is described here, unless you turn
  on the opt-in `cookie` option (see below).
- The browser SDK keeps a random session id in `sessionStorage` (one tab, cleared when the tab
  closes, rotated after 30 idle minutes) to group one visit's pageviews, events and errors. It is
  never shared across tabs, sites or days. Turn it off with `sessions: false`.
- Visitors are counted with `hash(daily salt + project + IP + User-Agent)`. The salt rotates
  every day and old salts are deleted, so the same person cannot be linked across days and the
  hash cannot be reversed.
- With the browser SDK's `cookie` option on, a random visitor id is kept in a first-party cookie
  (`vaka_vid`, 365 days by default) and sent as `anon_id`; Vaka hashes it per project and uses it
  instead of the daily hash, so a browser is recognised across days. This needs consent where the
  ePrivacy rules apply; use `enableCookies()` / `disableCookies()` to follow the visitor's choice.
- IP addresses are used for the hash and the country lookup, then discarded. They are never stored.
  The country lookup runs on your server against a bundled database: no address is sent anywhere
  ([country lookup](self-hosting.md#country-lookup)).
- Stored per pageview: URL path and hostname, referrer, UTM tags, browser, OS, device type,
  country, and any custom properties you send.

## Mobile analytics

- The SDKs generate a random install id (`anon_id`), stored in app storage. Vaka hashes it with a
  per-project key before storage. Reinstalling the app creates a new id.
- No advertising ids, device ids or IP addresses are stored.

## User identification (opt-in)

Nothing links data to a person unless the app calls `identify(userId)`. Use an internal,
opaque id rather than an email address. `identify(null)` stops sending it.

Identified users can be listed (`GET /api/v1/projects/{p}/users`) and their activity read as a
timeline, by anyone with read access to the project. Anonymous visitors never appear there.

## Crash report scrubbing

Before storage, error events are scrubbed (per project, on by default):

- Values of keys such as `password`, `secret`, `token`, `api_key`, `access_token`,
  `authorization`, `cookie`, `session`, `credit_card`, `cvv`, `ssn`, `private_key` are replaced
  with `[Filtered]`. Add your own keys with `scrub_fields` on the project.
- Email addresses, card-like numbers, bearer/basic credentials, and secrets in URL query strings
  are masked in messages, breadcrumbs, tags and extra data.

SDKs also offer a `beforeSend`-style hook to drop or edit data on the device.

The browser SDK never sends the `#fragment` of a page URL (apps often keep keys or tokens
there), unless the app turns on `hashRouting`.

## User feedback

Feedback is text a person chose to send, so it is kept as written, with two exceptions: card
numbers and secrets (tokens, `password=...`) are filtered like in crash reports. The contact email
is optional, visible only to write tokens and admins, and never included in alerts, digests or
LLM requests. Screenshots mask password fields and elements marked `data-vaka-mask`. See
[feedback](feedback.md#privacy).

## Session replay

Replay is off until an admin enables it per project and the app calls `startReplay()`. By default
all text and inputs are masked in the browser and media is blocked; password, email, phone and card
fields can't be unmasked. Only sessions with an error are uploaded unless you sample full
sessions. Replays have their own retention (default 30 days) and are deleted with a user's data.
See [replay](replay.md#what-is-masked).

## Event attachments

Text attachments (logs, config) are scrubbed like error messages when scrubbing is on; binary files
are stored as sent. See [attachments](attachments.md#privacy).

## Retention

Each project has a retention period (default 90 days, `VAKA_DEFAULT_RETENTION_DAYS`). Errors,
events, sessions, feedback and event attachments older than that are deleted automatically. Change it with
`PATCH /api/v1/projects/{p}` `{"retention_days": 30}`; lowering it deletes older data within an hour.

## Deleting a user's data

To honour a deletion request (GDPR article 17), delete everything stored for a user id:

```sh
curl -X DELETE -H "Authorization: Bearer $VAKA_TOKEN" {{ENDPOINT}}/api/v1/projects/web/users/user-123
```

or use the MCP tool `delete_user_data`. This removes the user's errors, events, sessions, replays, event attachments and feedback (matched by user id or
contact email, with screenshots) and
is recorded in the audit log. Data sent without `identify` is not linked to a user id and cannot be
looked up per person. [Custom metrics](metrics.md) carry no user ids (set members are stored only
as one-way hashes), so there is nothing per person to delete in them.

## Deleting a project

An admin can delete a project from its page in the admin UI (**Danger zone**). It takes two
confirmations: the first page shows how much data will go, the second asks for the project's slug.
Deletion revokes the ingest keys first, then removes every error, event, session, span, log,
replay, metric and profile row in ClickHouse, the project's files (debug files, attachments,
feedback screenshots, replays, exports) on disk and in S3, and finally its metadata: issues,
releases, alert rules, monitors, flags, cohorts, project-scoped API tokens and settings. If it
fails part-way the project is still listed, so it can be run again. The audit log keeps a record.

Admin users can also call `DELETE /api/v1/projects/{p}?confirm={p}` with their session; API tokens
and the MCP server cannot delete projects. Files already exported elsewhere are not touched.

## Where data lives

Everything stays on your server: ClickHouse for events, SQLite or Postgres for metadata, and the
data directory for uploaded debug files. Vaka sends nothing to third parties, except email
through Scaleway Transactional Email or Resend if you configure one.

Exported files ([export](export.md)) are copies: deleting a user's data in Vaka does not reach
files that were already exported. On-demand exports expire after 7 days.
