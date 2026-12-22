# AGENTS.md: browser SDK

The browser SDK (`@hellsoft/vaka-browser`). See also [sdks/AGENTS.md](../AGENTS.md).

- Source is in `src/`. `build.mjs` (esbuild) writes `dist/`.
- `dist/` is committed on purpose. The script-tag builds (`vaka.min.js`, `vaka-feedback.min.js`,
  `vaka-replay.min.js`) are served from GitHub. Run `npm test` (it builds first) and commit
  `dist/` with every source change.
- The package has three entry points: the core, `./feedback` and `./replay`. Keep the core small.
  Replay (rrweb) and the feedback widget must stay in their own bundles.
- Privacy rules are part of the design: no cookies unless the app turns on the visitor cookie,
  URL fragments stay on the device unless `hashRouting` is on, and `beforeSend` runs for all
  data, feedback too. Do not weaken them without a decision from the maintainer.
- Document changes in `docs/sdk-javascript.md` and `docs/install/javascript.md`.
