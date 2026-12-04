# Issue grouping

Vaka groups error events into issues by a fingerprint. By default the fingerprint is the
exception type plus the function and module of the top five in-app frames (line numbers ignored),
or the normalized message when there is no stack trace. When that groups too much or too little,
change it with grouping rules, or merge issues by hand.

Agents: `get_grouping_rules`, `set_grouping_rules`, `preview_grouping`, `merge_issues`,
`list_issue_fingerprints` and `unmerge_issue` (see [MCP](mcp.md)). REST endpoints are listed in
the [API reference](api.md#grouping).

## Grouping rules

One rule per line; `#` starts a comment. Rules apply to events received after they are saved.

```text
# Fingerprint rules: matchers -> fingerprint parts [title="..."]. The first matching rule wins.
error.type:DatabaseError error.value:"*connection refused*" -> database-unavailable title="Database unavailable"
function:fetch* path:**/api/** -> {{ default }}, {{ tags.endpoint }}
!environment:production -> non-production, {{ type }}

# Stack trace rules: stack.* matchers then +app or -app. The last matching rule wins.
stack.path:**/node_modules/** -app
stack.module:com.example.* +app
stack.function:legacyVendored* +app
```

### Matchers

| Matcher | Matches |
| --- | --- |
| `error.type` (`type`) | Exception type of the first exception |
| `error.value` (`value`) | Exception value (message) |
| `message` | The event message, or the exception value when there is none |
| `function`, `module`, `path`, `package` | Any frame of any exception (`path` is a path glob: `**` crosses `/`) |
| `app:yes` / `app:no` | Any frame that is (not) in-app |
| `level`, `release`, `environment`, `platform` | Event fields |
| `tags.<key>` | A tag value |

Values are case-insensitive globs (`*` any text, `?` one character); quote values with spaces.
Prefix a matcher with `!` to negate it. All matchers on a line must match.

### Fingerprint parts

Parts are joined into the fingerprint, so events with equal parts share an issue. Parts can use
variables: `{{ default }}` (the built-in fingerprint, to split an issue further), `{{ type }}`,
`{{ value }}` and `{{ message }}` (numbers, ids and quoted strings removed), `{{ function }}`,
`{{ module }}` and `{{ path }}` (top in-app frame), `{{ level }}`, `{{ release }}`,
`{{ environment }}`, `{{ platform }}` and `{{ tags.<key> }}`. `title="..."` replaces the issue
title and can use the same variables.

SDKs can also send a `fingerprint` array on an error item; it may contain `{{ default }}` too.
A matching fingerprint rule wins over the SDK's fingerprint.

### Stack trace rules

`+app` marks matching frames in-app, `-app` marks them as library code. In-app frames drive the
default fingerprint, the culprit, source links and suspect commits, so marking vendored code
`-app` usually fixes both grouping and fix context.

### Preview before saving

`preview_grouping` (or `POST /projects/{p}/grouping/preview`) takes a stored event id and
optional proposed `rules`, and returns the fingerprint, the matched rule, the issue the event
would join and whether that differs from its current issue.

## Merge and unmerge

`merge_issues` merges issues into a target issue in the same project: their stored events,
comments, links and feedback move to the target, counts add up, and new events with the merged
fingerprints go to the target. Merged issues keep their short id with status `merged` and
`merged_into` set; they no longer show up in issue lists, and their status can't be changed.

`list_issue_fingerprints` shows the fingerprints that make up an issue and which of them came from
a merged issue. `unmerge_issue` moves the events of one such fingerprint back to its original
issue and reopens it.
