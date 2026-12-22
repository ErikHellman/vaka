# Issue grouping

Vaka groups error events into issues by a fingerprint. The default fingerprint is:

- the exception type and the function and module of the top five in-app frames (Vaka ignores
  line numbers), or
- the normalized message, when there is no stack trace.

If this groups too much or too little, change it with grouping rules, or merge issues manually.

Agents: `get_grouping_rules`, `set_grouping_rules`, `preview_grouping`, `merge_issues`,
`list_issue_fingerprints` and `unmerge_issue` (see [MCP](mcp.md)). The
[API reference](api.md#grouping) lists the REST endpoints.

## Grouping rules

Write one rule on each line. `#` starts a comment. Rules apply to the events that Vaka receives
after you save them.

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
| `error.type` (`type`) | The exception type of the first exception. |
| `error.value` (`value`) | The exception value (message). |
| `message` | The event message, or the exception value when there is no message. |
| `function`, `module`, `path`, `package` | Any frame of any exception. `path` is a path glob: `**` also matches `/`. |
| `app:yes` / `app:no` | Any frame that is (or is not) in-app. |
| `level`, `release`, `environment`, `platform` | Event fields. |
| `tags.<key>` | A tag value. |

- Values are globs and are not case-sensitive. `*` matches any text, and `?` matches one
  character.
- Put quotes around values with spaces.
- `!` before a matcher makes it negative.
- All matchers on a line must match.

### Fingerprint parts

Vaka joins the parts into the fingerprint. Events with equal parts are in the same issue. Parts
can use these variables:

| Variable | Value |
| --- | --- |
| `{{ default }}` | The built-in fingerprint. Use it to divide an issue further. |
| `{{ type }}` | The exception type. |
| `{{ value }}`, `{{ message }}` | The value or message, without numbers, ids and quoted strings. |
| `{{ function }}`, `{{ module }}`, `{{ path }}` | From the top in-app frame. |
| `{{ level }}`, `{{ release }}`, `{{ environment }}`, `{{ platform }}` | Event fields. |
| `{{ tags.<key> }}` | A tag value. |

`title="..."` replaces the issue title. It can use the same variables.

SDKs can also send a `fingerprint` array on an error item. It can contain `{{ default }}`. A
fingerprint rule that matches has priority over the fingerprint of the SDK.

### Stack trace rules

`+app` marks matching frames as in-app. `-app` marks them as library code. In-app frames control
the default fingerprint, the culprit, source links and suspect commits. Thus, when you mark
vendored code as `-app`, you usually improve both the grouping and the fix context.

### Preview before you save

`preview_grouping` (or `POST /projects/{p}/grouping/preview`) takes the id of a stored event and
optional proposed `rules`. It returns:

- the fingerprint,
- the rule that matched,
- the issue that the event would join,
- whether that issue is different from its current issue.

## Merge and unmerge

`merge_issues` merges issues into a target issue in the same project:

- The stored events, comments, links and feedback move to the target.
- Vaka adds the counts together.
- New events with the merged fingerprints go to the target.
- Merged issues keep their short id. They get the status `merged`, and `merged_into` is set.
  They are not in issue lists, and you cannot change their status.

`list_issue_fingerprints` shows the fingerprints of an issue and which of them came from a
merged issue. `unmerge_issue` moves the events of one of these fingerprints back to the original
issue and opens it again.
