# Data governance: tracking plan, annotations and lookup tables

Two small tools keep analytics trustworthy when agents (and people) read it later: a **tracking
plan** says which events should arrive and what they mean, and **annotations** record what
happened when, so a change in a chart can be tied to its cause.

## Tracking plan

A plan lists events with a description, an owner, a status and, optionally, the properties the
event should carry with their types.

| Field | Meaning |
| --- | --- |
| `event` | Event name, as sent by the SDK |
| `description`, `owner` | Free text; shown by `list_event_names` and `get_tracking_plan` |
| `status` | `expected` (default), `deprecated` (should stop arriving) or `hidden` (left out of `list_event_names`) |
| `properties` | `{name: {type?: string\|number\|boolean\|any, required?: bool, description?}}`. When present, other keys are reported as unexpected |

```sh
curl -X PUT {{ENDPOINT}}/api/v1/projects/web/tracking-plan -H "Authorization: Bearer $VAKA_TOKEN" \
  -H 'content-type: application/json' -d '{
  "events": [
    {"event": "signup", "owner": "growth", "description": "Account created",
     "properties": {"plan": {"type": "string", "required": true}, "trial_days": {"type": "number"}}},
    {"event": "legacy_click", "status": "deprecated"},
    {"event": "debug_ping", "status": "hidden"}
  ]}'
```

`PUT` upserts by event name. `remove: [names]` deletes entries and `replace: true` makes the
given events the whole plan.

`GET /projects/{p}/tracking-plan/violations?since=7d` (MCP `tracking_plan_violations`) compares
the plan with what arrived:

- `unexpected_events`: custom events that are not in the plan (`pageview`, `screen_view` and
  `$`-prefixed events are built in), with volume and the top releases sending them.
- `missing_expected_events`: planned as `expected`, but none arrived in the window.
- `deprecated_events_still_sent`: with the releases still sending them.
- `property_issues`: for planned events that list properties: `unexpected_property`,
  `missing_required_property` and `type_mismatch` (a `number` that doesn't parse as a number, a
  `boolean` that isn't true/false/1/0). Property values are stored as strings, so `string` and
  `any` never mismatch.

A good agent loop after a release: `tracking_plan_violations` with `since` at the release time,
then fix the instrumentation or update the plan.

## Annotations

An annotation is a note at a time, or over a span with `end`, with optional tags.

```sh
curl -X POST {{ENDPOINT}}/api/v1/projects/web/annotations -H "Authorization: Bearer $VAKA_TOKEN" \
  -H 'content-type: application/json' \
  -d '{"text": "Black Friday campaign", "time": "2026-11-27T00:00:00Z", "end": "2026-11-30T23:59:59Z", "tags": ["marketing"]}'
```

Releases annotate themselves: the time Vaka first saw a version is listed with `source: "release"`.
`analytics_timeseries`, `errors_timeseries`, `performance_timeseries`, `sessions_timeseries` and
`detect_anomalies` return the annotations in their window under `annotations`, so an agent explaining
a dip sees "Release 2.4.0 first seen" or "Pricing page redesign" next to it.

| Method & path | Description |
| --- | --- |
| `GET /projects/{p}/annotations` | `since` (default 30d), `until`, `tag` (`release` for releases only), `releases` (default true), `limit` |
| `POST /projects/{p}/annotations` | `{text, time?, end?, tags?}` (write scope) |
| `DELETE /projects/{p}/annotations/{id}` | Delete a manual annotation |

MCP: `create_annotation`, `list_annotations`, `delete_annotation`.

## Lookup tables

A lookup table maps the values of one dimension to extra attributes, so events that only carry an
id can be analyzed by what the id means: plan ids to tier and price, product SKUs to category,
customer ids to segment. Upload a CSV whose header names the columns and whose first column holds
the keys, and say which dimension the keys match (`prop:<name>`, `user_id`, `country`, `path`, ...):

```sh
curl -X PUT "{{ENDPOINT}}/api/v1/projects/web/lookup-tables/plans?key=prop:plan_id" \
  -H "Authorization: Bearer $VAKA_TOKEN" -H 'content-type: text/csv' --data-binary @plans.csv
# plans.csv
# plan_id,tier,price
# p_1,pro,10
# p_2,free,0
```

Then use `lookup:plans.tier` anywhere a dimension goes: `analytics_breakdown` (`dimension`),
`analytics_timeseries` (`group_by`), funnel `breakdown`, and analytics `filters`
(`{"lookup:plans.tier": "pro"}`). Keys without a row map to an empty value. Tables are applied at
query time, so replacing one changes past results too.

Limits: 5000 rows, 20 value columns, 1 MiB of CSV, about 100 KiB per column, 50 tables per project.

| Method & path | Description |
| --- | --- |
| `GET /projects/{p}/lookup-tables` | Tables with key, columns, row count and the `lookup:` dimensions they provide |
| `GET /projects/{p}/lookup-tables/{name}` | Key, columns and `sample` rows (`limit`) |
| `PUT /projects/{p}/lookup-tables/{name}` | Raw CSV body with `?key=<dimension>`, or JSON `{key, csv}` (write scope) |
| `DELETE /projects/{p}/lookup-tables/{name}` | Delete a table |

MCP: `set_lookup_table`, `list_lookup_tables`, `get_lookup_table`, `delete_lookup_table`.
