# AGENTS.md: documentation

Rules for `docs/` and the site builder in `site/`. The root [AGENTS.md](../AGENTS.md) also
applies.

## How the docs are used

- The server embeds the pages listed in `crates/vaka-server/src/docs.rs` and serves them at
  `/docs/`. `{{ENDPOINT}}` becomes the instance URL. Install guides also get the ingest key.
- `site/build.mjs` builds https://vaka.hellsoft.se from the same files (`pages.yml`).
- `llms.txt` is the index for agents. Each instance serves it at `/llms.txt`.

## Add a page

A new page needs all of these:

1. The file in `docs/`.
2. An entry in `DOCS` (or the install list) in `crates/vaka-server/src/docs.rs`.
3. An entry in `nav` in `site/build.mjs`.
4. A link in `docs/llms.txt` and in `docs/index.md`.

## Writing style: Simplified Technical English

The reader is an experienced software engineer who is not a native English speaker. Write in
Simplified Technical English (ASD-STE100) where it is practical:

- **Short sentences.** At most 20 words in a procedure step and 25 words in a description.
- **One instruction for each sentence** in procedures. Use the imperative: "Set `VAKA_DB_URL`."
- **Active voice.** "The server deletes the rows", not "the rows are deleted".
- **Simple tenses.** Present tense for facts. No "will" for normal behavior.
- **One word for one meaning.** Use the same term each time (for example "ingest key", "API
  token", "project"). Do not use synonyms for variety.
- **No idioms, no phrasal verbs that have a simple alternative** ("start", not "kick off";
  "find", not "figure out").
- **Use articles** ("the", "a") and do not leave them out to make text shorter.
- **Lists and tables** for sets of items, options and steps.
- **Explain the reason** for a rule in a separate sentence.

Technical names stay as they are: code, field names, product names and commands are not
changed to fit the rules. Do not make a sentence less exact only to make it shorter.

## Other rules

- Code examples must work. Test new commands before you document them.
- Do not put private production details (host names, IP addresses, user names) in the docs.
- `docs/releases/` and `docs/plans/` are historical records. Do not rewrite old files.
- When you change an MCP tool or a REST route, update `mcp.md`, `api.md` and, if the tool is
  part of an agent workflow, `llms.txt`.
