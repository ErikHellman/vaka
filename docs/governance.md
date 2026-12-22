# Data governance: tracking plan, annotations and lookup tables

These tools keep analytics data correct and easy to understand when agents (and people) read it
later:

- A **tracking plan** tells which events must arrive and what they mean.
- **Annotations** record what happened and when. Thus you can connect a change in a chart to its
  cause.
- **Lookup tables** add attributes to ids in your events.

## Tracking plan

A plan lists events with a description, an owner, a status and, optionally, the properties of
the event and their types.

| Field | Meaning |
| --- | --- |
| `event` | The event name, as the SDK sends it. |
| `description`, `owner` | Free text. `list_event_names` and `get_tracking_plan` show it. |
| `status` | `expected` (default), `deprecated` (must stop arriving) or `hidden` (not in `list_event_names`). |
| `properties` | `{name: {type?: string\|number\|boolean\|any, required?: bool, description?}}`. When it is set, Vaka reports other keys as unexpected. |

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

- `PUT` adds or updates events by name.
- `remove: [names]` deletes entries.
- `replace: true` makes the given events the complete plan.

`GET /projects/{p}/tracking-plan/violations?since=7d` (MCP `tracking_plan_violations`) compares
the plan with the data that arrived:

- `unexpected_events`: custom events that are not in the plan, with the volume and the top
  releases that send them. `pageview`, `screen_view` and events that start with `$` are built in.
- `missing_expected_events`: events with the status `expected` that did not arrive in the window.
- `deprecated_events_still_sent`: with the releases that still send them.
- `property_issues`: for planned events that list properties:
  - `unexpected_property`,
  - `missing_required_property`,
  - `type_mismatch`: a `number` that is not a number, or a `boolean` that is not
    true/false/1/0. Vaka stores property values as strings, so `string` and `any` always match.

A good agent procedure after a release: call `tracking_plan_violations` with `since` at the
release time. Then correct the instrumentation or update the plan.

## Annotations

An annotation is a note at a time, or over a period with `end`, with optional tags.

```sh
curl -X POST {{ENDPOINT}}/api/v1/projects/web/annotations -H "Authorization: Bearer $VAKA_TOKEN" \
  -H 'content-type: application/json' \
  -d '{"text": "Black Friday campaign", "time": "2026-11-27T00:00:00Z", "end": "2026-11-30T23:59:59Z", "tags": ["marketing"]}'
```

Vaka adds annotations for releases automatically: the time when Vaka first saw a version has
`source: "release"`.

`analytics_timeseries`, `errors_timeseries`, `performance_timeseries`, `sessions_timeseries` and
`detect_anomalies` return the annotations in their window under `annotations`. Thus an agent that
explains a decrease sees "Release 2.4.0 first seen" or "Pricing page redesign" at that time.

| Method and path | Description |
| --- | --- |
| `GET /projects/{p}/annotations` | `since` (default 30d), `until`, `tag` (`release` for releases only), `releases` (default true), `limit` |
| `POST /projects/{p}/annotations` | `{text, time?, end?, tags?}` (write access) |
| `DELETE /projects/{p}/annotations/{id}` | Delete a manual annotation. |

MCP: `create_annotation`, `list_annotations`, `delete_annotation`.

## Lookup tables

A lookup table maps the values of one dimension to more attributes. Thus you can analyze events
that only have an id by what the id means: plan ids to tier and price, product SKUs to category,
customer ids to segment.

1. Make a CSV file. The header gives the column names, and the first column holds the keys.
2. Upload it, and tell which dimension the keys match (`prop:<name>`, `user_id`, `country`,
   `path`, ...):

```sh
curl -X PUT "{{ENDPOINT}}/api/v1/projects/web/lookup-tables/plans?key=prop:plan_id" \
  -H "Authorization: Bearer $VAKA_TOKEN" -H 'content-type: text/csv' --data-binary @plans.csv
# plans.csv
# plan_id,tier,price
# p_1,pro,10
# p_2,free,0
```

Then use `lookup:plans.tier` in all places that accept a dimension: `analytics_breakdown`
(`dimension`), `analytics_timeseries` (`group_by`), funnel `breakdown`, and analytics `filters`
(`{"lookup:plans.tier": "pro"}`).

- Keys without a row map to an empty value.
- Vaka applies tables at query time. Thus a new version of a table also changes past results.

Limits: 5000 rows, 20 value columns, 1 MiB of CSV, approximately 100 KiB for each column, and 50
tables for each project.

| Method and path | Description |
| --- | --- |
| `GET /projects/{p}/lookup-tables` | Tables with the key, columns, row count and the `lookup:` dimensions that they give. |
| `GET /projects/{p}/lookup-tables/{name}` | The key, columns and `sample` rows (`limit`). |
| `PUT /projects/{p}/lookup-tables/{name}` | A raw CSV body with `?key=<dimension>`, or JSON `{key, csv}` (write access). |
| `DELETE /projects/{p}/lookup-tables/{name}` | Delete a table. |

MCP: `set_lookup_table`, `list_lookup_tables`, `get_lookup_table`, `delete_lookup_table`.
