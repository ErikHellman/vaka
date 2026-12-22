# Privacy and data retention

Vaka is designed so that analytics need no cookie banner and crash reports contain as little
personal data as possible. The defaults are strict. User identification is opt-in.

## Web analytics

- Vaka uses no cookies, no localStorage, and no fingerprinting other than what this section
  describes. The opt-in `cookie` option (see below) is the only exception.
- The browser SDK keeps a random session id in `sessionStorage`. It groups the pageviews, events
  and errors of one visit. The id is for one tab only. The browser deletes it when the tab
  closes, and the SDK replaces it after 30 minutes without activity. Vaka never shares it across
  tabs, sites or days. To turn it off, set `sessions: false`.
- Vaka counts visitors with `hash(daily salt + project + IP + User-Agent)`. The salt changes each
  day, and Vaka deletes old salts. Thus Vaka cannot link the same person across days, and nobody
  can reverse the hash.
- With the `cookie` option of the browser SDK, the SDK keeps a random visitor id in a first-party
  cookie (`vaka_vid`, 365 days by default) and sends it as `anon_id`. Vaka hashes it for each
  project and uses it instead of the daily hash. Thus Vaka recognizes a browser across days.
  Where the ePrivacy rules apply, this needs consent. Use `enableCookies()` and
  `disableCookies()` to follow the choice of the visitor.
- Vaka uses IP addresses for the hash and the country lookup, then discards them. Vaka never
  stores them. The country lookup runs on your server with a bundled database. Vaka sends no
  address to other systems ([country lookup](self-hosting.md#country-lookup)).
- For each pageview, Vaka stores: the URL path and host name, the referrer, UTM tags, browser,
  OS, device type, country, and the custom properties that you send.

## Mobile analytics

- The SDKs make a random install id (`anon_id`) and keep it in app storage. Vaka hashes it with a
  key for each project before it stores it. A new installation of the app makes a new id.
- Vaka does not store advertising ids, device ids or IP addresses.

## User identification (opt-in)

Data is not linked to a person until the app calls `identify(userId)`. Use an internal, opaque
id, not an email address. `identify(null)` stops sending it.

Anyone with read access to the project can list identified users
(`GET /api/v1/projects/{p}/users`) and read their activity as a timeline. Anonymous visitors are
never in this list.

## Crash report scrubbing

Before it stores an error event, Vaka scrubs it. This is a project setting, and it is on by
default:

- Vaka replaces the values of keys such as `password`, `secret`, `token`, `api_key`,
  `access_token`, `authorization`, `cookie`, `session`, `credit_card`, `cvv`, `ssn` and
  `private_key` with `[Filtered]`. Add your own keys with `scrub_fields` on the project.
- Vaka masks email addresses, numbers that look like card numbers, bearer and basic credentials,
  and secrets in URL query strings in messages, breadcrumbs, tags and extra data.

The SDKs also have a `beforeSend` hook to drop or change data on the device.

The browser SDK never sends the `#fragment` of a page URL, because apps often keep keys or tokens
there. The only exception is when the app turns on `hashRouting`.

## User feedback

A person chooses to send feedback, so Vaka keeps the text as it is written, with two exceptions:
Vaka filters card numbers and secrets (tokens, `password=...`) as in crash reports.

- The contact email is optional. Only write tokens and admins can see it. Vaka never includes it
  in alerts, digests or LLM requests.
- Screenshots mask password fields and elements with `data-vaka-mask`.

See [feedback](feedback.md#privacy).

## Session replay

Replay is off until an admin turns it on for a project and the app calls `startReplay()`.

- By default, the browser masks all text and inputs, and blocks media.
- You cannot unmask password, email, phone and card fields.
- The SDK uploads only sessions with an error, unless you sample full sessions.
- Replays have their own retention (default 30 days). Vaka deletes them with the data of a user.

See [replay](replay.md#what-is-masked).

## Event attachments

When scrubbing is on, Vaka scrubs text attachments (logs, configuration) like error messages.
Vaka stores binary files as they are. See [attachments](attachments.md#privacy).

## Retention

Each project has a retention period (default 90 days, `VAKA_DEFAULT_RETENTION_DAYS`). Vaka
automatically deletes errors, events, sessions, feedback and event attachments that are older.
To change it, send `PATCH /api/v1/projects/{p}` with `{"retention_days": 30}`. When you make it
shorter, Vaka deletes the older data within one hour.

## Delete the data of a user

To complete a deletion request (GDPR article 17), delete all data that Vaka stores for a user id:

```sh
curl -X DELETE -H "Authorization: Bearer $VAKA_TOKEN" {{ENDPOINT}}/api/v1/projects/web/users/user-123
```

You can also use the MCP tool `delete_user_data`. It deletes these items:

- errors, events, sessions, replays and event attachments of the user,
- feedback that matches the user id or the contact email, with its screenshots.

The audit log records the deletion.

- Data sent without `identify` is not linked to a user id. You cannot find it for one person.
- [Custom metrics](metrics.md) have no user ids. Vaka stores set members only as one-way hashes.
  Thus there is no data for one person to delete in them.

## Delete a project

An admin can delete a project from its page in the admin UI (**Danger zone**). This needs two
confirmations:

1. The first page shows how much data Vaka will delete.
2. The second page asks for the slug of the project.

The deletion has these steps:

1. Vaka revokes the ingest keys.
2. Vaka deletes all error, event, session, span, log, replay, metric and profile rows in
   ClickHouse.
3. Vaka deletes the files of the project (debug files, attachments, feedback screenshots,
   replays, exports) on disk and in S3.
4. Vaka deletes the metadata: issues, releases, alert rules, monitors, flags, cohorts, API tokens
   for the project, and settings.

If the deletion stops before it is complete, the project stays in the list, and you can run the
deletion again. The audit log keeps a record.

Admin users can also call `DELETE /api/v1/projects/{p}?confirm={p}` with their session. API
tokens and the MCP server cannot delete projects. Vaka does not touch files that were already
exported to other locations.

## Where data is stored

All data stays on your server: ClickHouse for events, SQLite or Postgres for metadata, and the
data directory for uploaded files. Vaka sends nothing to third parties. The only exceptions are
the services that you configure: an email provider (Scaleway Transactional Email or Resend), an
SMS provider, an LLM, an S3 bucket, and the targets of alerts and exports.

Exported files ([export](export.md)) are copies. When you delete the data of a user in Vaka, Vaka
does not delete it in files that were already exported. On-demand exports expire after 7 days.
