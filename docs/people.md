# User profiles, identity merge and groups

Vaka keeps profiles for identified users and for groups (accounts such as companies or
workspaces), merges a person's anonymous activity into their user id once they identify, and can
count groups instead of people in every people-based analysis. Everything is opt-in: nothing here
happens until the app identifies users or attaches groups.

## Sending data

All items go to `POST /ingest/v1/batch` (or the single-kind endpoints `/ingest/v1/users`,
`/ingest/v1/groups` and `/ingest/v1/identify`) with the project's ingest key.

```json
{"items": [
  {"type": "identify", "user_id": "u_42", "anon_id": "<install id on mobile>"},
  {"type": "user", "user_id": "u_42",
   "set": {"plan": "pro", "email_verified": true},
   "set_once": {"first_plan": "free"},
   "unset": ["trial_ends"],
   "increment": {"logins": 1}},
  {"type": "group", "group_type": "company", "group_id": "acme",
   "set": {"name": "Acme Inc", "tier": "gold", "seats": 12}},
  {"type": "event", "name": "invite_sent", "user_id": "u_42", "anon_id": "<install id>",
   "groups": {"company": "acme"}}
]}
```

- `user` and `group` items: `set` (alias `properties`) overwrites, `set_once` only sets a property
  that has no value yet, `unset` removes, `increment` (alias `add`) adds to a number (negative to
  subtract). Setting a property to `null` unsets it. At most 64 operations per item, keys up to 128
  characters, values up to 1024. An optional `timestamp` orders operations; the latest `set` or
  `unset` wins.
- `identify` links the anonymous visitor (the hashed install id on mobile, today's cookieless
  visitor on the web) to the user id. Any event that carries both an `anon_id`/visitor and a
  `user_id` links them too, so SDKs that send `user_id` after `identify()` need nothing extra.
  `alias` is accepted as a synonym.
- `groups` on an event: `{"<group type>": "<group id>"}`, at most 8. Group types are letters,
  digits, `_`, `-` and `.`.

SDKs expose this as `identify(userId)`, `setUserProperties({...})` and `group(type, id, properties)`
(which also adds the group to later events).

## Identity merge

`identity=auto` (the default for retention, stickiness, lifecycle and cohorts, and available for
funnels and paths) counts a person by user id, and attributes anonymous events to the user that
visitor later identified as. A device used by several people is attributed to the user it
identified as most recently. Web visitor ids rotate daily (cookieless) by default, so on the web merging
covers the day the person logged in. With the browser SDK's opt-in `cookie` option the visitor id
persists, and merging covers all of that browser's earlier visits.

## Counting groups

Pass `identity=group:<type>` (MCP also accepts `count_by`) to `analytics_funnel`,
`analytics_retention`, `analytics_paths`, `analytics_stickiness`, `analytics_lifecycle` and cohort
definitions to count accounts instead of people: "how many companies converted", "weekly active
workspaces".

## Filters and breakdowns

These dimensions work in `filters` of every analytics tool, in funnel step filters, in cohort
`properties`, and as breakdown dimensions:

| Dimension | Meaning |
| --- | --- |
| `group:<type>` | The event's group id, e.g. `{"group:company": "acme"}` |
| `user_prop:<name>` | The current value of a user property, e.g. `{"user_prop:plan": "pro"}` |
| `group_prop:<type>:<name>` | The current value of a group property, e.g. `{"group_prop:company:tier": "gold"}` |

Prefix a value with `~` for contains or `!` for not equal (`!` also matches people without the
property). In REST query strings write `filter=user_prop:plan:pro`.

## Tools and endpoints

| MCP tool | REST | What |
| --- | --- | --- |
| `get_user` | `GET /api/v1/projects/{p}/users/{user_id}` | Properties, activity (including merged anonymous events), errors, groups |
| `list_identified_users` | `GET /api/v1/projects/{p}/users?property=plan:pro` | Identified users with properties; filter by property |
| `list_groups` | `GET /api/v1/projects/{p}/groups[?group_type=company&property=tier:gold]` | Group types, or groups of a type with activity and properties |
| `get_group` | `GET /api/v1/projects/{p}/groups/{type}/{id}` | One account: properties, activity, daily trend, top users |

## Privacy and retention

Profiles and identity links follow the project's retention: a property not updated within the
retention period expires. `delete_user_data` (`DELETE /api/v1/projects/{p}/users/{user_id}`)
removes the user's profile, identity links and the anonymous events merged into them, in addition
to their events, errors, sessions and feedback. Group profiles hold whatever the app sends; don't
put personal data in group properties.
