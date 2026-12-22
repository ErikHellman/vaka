# User profiles, identity merge and groups

Vaka keeps profiles for identified users and for groups (accounts such as companies or
workspaces).

- When a person identifies, Vaka merges the earlier anonymous activity into the user id.
- In all analyses that count people, Vaka can count groups instead.

All of this is opt-in. Nothing on this page happens until the app identifies users or attaches
groups.

## Send data

Send all items to `POST /ingest/v1/batch`, or to the single-kind endpoints `/ingest/v1/users`,
`/ingest/v1/groups` and `/ingest/v1/identify`, with the ingest key of the project.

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

**`user` and `group` items** have these operations:

| Operation | Effect |
| --- | --- |
| `set` (alias `properties`) | Writes the value. A `null` value removes the property. |
| `set_once` | Sets a property only if it has no value. |
| `unset` | Removes properties. |
| `increment` (alias `add`) | Adds to a number. Use a negative number to subtract. |

- An item has at most 64 operations. Keys have up to 128 characters, values up to 1024.
- An optional `timestamp` sets the order of operations. The latest `set` or `unset` wins.

**`identify`** links the anonymous visitor to the user id. The anonymous visitor is the hashed
install id on mobile, and the cookieless visitor of the day on the web. Each event that has both
an `anon_id` (or a visitor) and a `user_id` also links them. Thus SDKs that send `user_id` after
`identify()` need nothing more. Vaka also accepts `alias`.

**`groups` on an event** is `{"<group type>": "<group id>"}`, at most 8 entries. Group types can
contain letters, digits, `_`, `-` and `.`.

The SDKs have `identify(userId)`, `setUserProperties({...})` and `group(type, id, properties)`.
`group` also adds the group to later events.

## Identity merge

`identity=auto` counts a person by user id. It gives anonymous events to the user that the
visitor identified as later. It is the default for retention, stickiness, lifecycle and cohorts,
and you can use it for funnels and paths.

- When more than one person uses a device, Vaka gives its events to the user that identified
  most recently.
- By default, web visitor ids change each day (cookieless). Thus on the web, the merge covers the
  day when the person signed in.
- With the opt-in `cookie` option of the browser SDK, the visitor id stays the same. Then the
  merge covers all earlier visits from that browser.

## Count groups

Give `identity=group:<type>` (MCP also accepts `count_by`) to `analytics_funnel`,
`analytics_retention`, `analytics_paths`, `analytics_stickiness`, `analytics_lifecycle` and
cohort definitions. Then Vaka counts accounts instead of people: "how many companies converted",
"weekly active workspaces".

## Filters and breakdowns

These dimensions work in the `filters` of all analytics tools, in funnel step filters, in cohort
`properties`, and as breakdown dimensions:

| Dimension | Meaning |
| --- | --- |
| `group:<type>` | The group id of the event, for example `{"group:company": "acme"}`. |
| `user_prop:<name>` | The current value of a user property, for example `{"user_prop:plan": "pro"}`. |
| `group_prop:<type>:<name>` | The current value of a group property, for example `{"group_prop:company:tier": "gold"}`. |

- `~` before a value means "contains".
- `!` before a value means "not equal". `!` also matches people without the property.
- In REST query strings, write `filter=user_prop:plan:pro`.

## Tools and endpoints

| MCP tool | REST | What |
| --- | --- | --- |
| `get_user` | `GET /api/v1/projects/{p}/users/{user_id}` | Properties, activity (also merged anonymous events), errors and groups. |
| `list_identified_users` | `GET /api/v1/projects/{p}/users?property=plan:pro` | Identified users with properties. Filter by property. |
| `list_groups` | `GET /api/v1/projects/{p}/groups[?group_type=company&property=tier:gold]` | Group types, or the groups of a type with activity and properties. |
| `get_group` | `GET /api/v1/projects/{p}/groups/{type}/{id}` | One account: properties, activity, daily trend and top users. |

## Privacy and retention

Profiles and identity links follow the retention of the project. A property that is not updated
within the retention period expires.

`delete_user_data` (`DELETE /api/v1/projects/{p}/users/{user_id}`) deletes the profile of the
user, the identity links and the merged anonymous events. It also deletes the events, errors,
sessions and feedback of the user.

Group profiles contain the data that the app sends. Do not put personal data in group
properties.
