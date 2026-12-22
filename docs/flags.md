# Feature flags and experiments

Flags are in Vaka with the crashes and analytics that they affect. Thus an agent can see that a
variant crashes more or converts better, and can roll it back with one call.

## Flags

A flag has these fields:

- `key`: the name.
- `enabled`: the main switch.
- `rollout`: a percentage (default 100).
- `variants`: optional, with weights.
- `rules`: targeting rules.
- `environments`: switches for each environment.

```sh
curl -X POST {{ENDPOINT}}/api/v1/projects/web/flags -H "Authorization: Bearer $VAKA_TOKEN" \
  -H 'Content-Type: application/json' -d '{
    "key": "new_checkout", "rollout": 50,
    "variants": [{"key": "control", "weight": 1}, {"key": "one_page", "weight": 1}],
    "rules": [{"user_ids": ["qa@example.com"], "variant": "one_page"}, {"properties": {"plan": "enterprise"}, "rollout": 0}],
    "environments": {"staging": true}
  }'
```

Vaka evaluates a flag in this order:

1. The environment switch. Environments that are not in the list follow `enabled`. If the switch
   is off, the flag is `false`.
2. The first rule that matches. A rule matches when its `user_ids` (if set) contain the person
   and all its `properties` (if set) match. `"!value"` means "not equal".
   - A rule with `variant` returns that variant.
   - A rule with `rollout` replaces the rollout of the flag.
3. The rollout. The person is in the rollout if `bucket < rollout / 100`. `bucket` is the first 53
   bits of `sha256(key + ":" + distinct_id)` as a number in [0, 1). The same person always gets the
   same answer. When you increase the rollout, Vaka only adds people.
4. The variants divide the people in the rollout by weight. Without variants, the flag is `true`.

## Evaluate flags in apps

Send `POST /ingest/v1/flags` with the ingest key:

```json
{"distinct_id": "device-or-user-id", "user_id": "optional", "environment": "production", "properties": {"plan": "pro"}}
```

The response is
`{"flags": {"new_checkout": "one_page", "dark_mode": true, "beta": false}, "details": {...}}`.

The JavaScript SDK does this with `flags: true` (see [sdk-javascript](sdk-javascript.md)):
`getFlag(key)`, `isEnabled(key)`, `onFlags(cb)`, `loadFlags(properties)`. Other SDKs can call the
endpoint and attach the values.

**Exposure**: send the values that you used as `flags` (`{"new_checkout": "one_page", "beta": "false"}`)
on each error, session and event item. Vaka divides all health and conversion numbers by these
values. Thus include `false` for flags that are off.

## Health by variant

`GET /projects/{p}/flags/{key}/health` (MCP `flag_health`) returns for each variant:

- sessions, crash-free sessions and healthy sessions,
- errors for each session,
- issues with events that come mostly from one variant. `lift` = the share of the events of the
  issue / the share of sessions.

To roll back, call `update_flag` with `rollout: 0`, with `enabled: false`, or with a rule
`{"variant": "control"}`.

## Experiments

An experiment is a flag and a goal event (step syntax):

```sh
curl -X POST {{ENDPOINT}}/api/v1/projects/web/experiments -H "Authorization: Bearer $VAKA_TOKEN" \
  -H 'Content-Type: application/json' -d '{"name": "one page checkout", "flag": "new_checkout", "goal": "purchase", "control": "control"}'
curl -H "Authorization: Bearer $VAKA_TOKEN" "{{ENDPOINT}}/api/v1/projects/web/experiments/one%20page%20checkout/results"
```

The results for each variant are:

- `exposed`: people with an event that has the flag.
- `converted`: the exposed people who did the goal while the flag was set.
- `conversion_rate`.
- `uplift` compared to the control.
- A 95% interval for the difference.
- The p-value of a two-sided two-proportion z-test.
- A `verdict`.

A result is significant when p < 0.05, with at least 30 exposed people for each variant and 10
conversions. Without a saved experiment, use `GET /projects/{p}/flags/{key}/results?goal=signup`.

| REST | MCP |
| --- | --- |
| `GET/POST /projects/{p}/flags` | `list_flags`, `create_flag` |
| `GET/PATCH/DELETE /projects/{p}/flags/{key}` | `get_flag`, `update_flag`, `delete_flag` |
| `GET /projects/{p}/flags/{key}/health` | `flag_health` |
| `GET /projects/{p}/flags/{key}/results` | `experiment_results` with `flag` and `goal` |
| `GET/POST /projects/{p}/experiments` | `list_experiments`, `create_experiment` |
| `GET /projects/{p}/experiments/{name}/results` | `experiment_results` with `experiment` |
