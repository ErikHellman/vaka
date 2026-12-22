# JavaScript browser SDK

Package `@hellsoft/vaka-browser` (source: `sdks/js`). About 3 KB gzipped, no dependencies.
Also served by every Vaka instance at `{{ENDPOINT}}/sdk/vaka.js`.

Agent-followable install guide: [`/docs/install/javascript`]({{ENDPOINT}}/docs/install/javascript)
(or `GET /api/v1/projects/{p}/install/javascript` for one with the project's key filled in).

## Init options

| Option | Default | Meaning |
| --- | --- | --- |
| `key` | required | Project ingest key (`vk_...`) |
| `endpoint` | required (script tag: script origin) | Vaka server URL |
| `release` | | App version; must match the source map upload |
| `environment` | `production` | |
| `autoPageviews` | `true` | Pageview on load and on SPA navigation |
| `hashRouting` | `false` | Treat hash changes as navigation. When off, the `#fragment` is removed from every URL the SDK sends (events, errors, feedback, replay) |
| `captureErrors` | `true` | Uncaught errors and unhandled rejections |
| `breadcrumbs` | `true` | Clicks, navigation, console warnings/errors, and fetch requests (`http` with method, URL, status and duration) |
| `sessions` | `true` | A per-tab session id (in `sessionStorage`, rotated after 30 idle minutes) on every item, for session timelines. No cookies, nothing shared across tabs or sites |
| `cookie` | `false` | Keep a random visitor id in a long-lived first-party cookie (`vaka_vid`, 365 days, renewed on each load) so returning visitors are recognised across days. `true`, or `{ days, domain, name }` (`domain: '.example.com'` shares it across subdomains). See [Returning visitors](#returning-visitors-cookie) |
| `tracesSampleRate` | `0` | Fraction of page loads to trace: a `pageload` span (with FCP), `resource.script` / `resource.css` spans for render-blocking files (Chromium), an `http.client` span per fetch and a `web.vitals` span (LCP, INP, CLS, FCP, TTFB) when the page is hidden. Errors on traced pages carry the trace id |
| `tracePropagationTargets` | same origin | URL prefixes (or RegExps) whose fetches get a W3C `traceparent` header so your backend can continue the trace |
| `flags` | `false` | Load feature flags on init (and after `identify`); their values are attached to every item |
| `distinctId` | cookie visitor id, else session id | Stable id for flag bucketing before `identify()` |
| `autocapture` | `true` | Rage clicks, dead clicks, outbound links, file downloads and form submits as `$` events (see [Autocapture](#autocapture)). `false` for none, or an object to turn single signals off |
| `engagement` | `true` | Send the time each page is visible and focused as `$engagement` when it is hidden or the app navigates, for time on page, session duration and bounce rate ([web analytics](web-analytics.md)) |
| `errorSampleRate` | `1` | Fraction of errors to send |
| `ignoreLocalhost` | `false` | Send nothing from localhost |
| `beforeSend` | | `(item) => item \| null` to edit or drop data; runs for every item, including feedback |
| `metricsFlushIntervalMs` | `10000` | How often aggregated [custom metrics](#custom-metrics) are sent |
| `debug` | `false` | Log to the console |

Script tag attributes: `data-key`, `data-endpoint`, `data-release`, `data-environment`,
`data-pageviews="false"`, `data-hash="true"`, `data-errors="false"`,
`data-ignore-localhost="true"`, `data-traces-sample-rate="0.1"`, `data-flags="true"`, `data-autocapture="false"`, `data-engagement="false"`,
`data-cookie="true"` (with `data-cookie-days`, `data-cookie-domain`), `data-debug="true"`.

## Returning visitors (cookie)

By default the SDK sets no cookies and Vaka counts visitors with a hash that rotates daily, so the
same person on two days is two visitors and retention, lifecycle and new vs returning only work
for identified users. Turn on `cookie` to keep a random visitor id in a first-party cookie instead.
It is sent as `anon_id` on every item (Vaka hashes it per project before storage, like mobile
install ids), so the same browser stays one visitor for as long as the cookie lives, and
`identify()` links that visitor's whole anonymous history to the user.

```js
init({ key, endpoint, cookie: { days: 365, domain: '.example.com' } });

// Or wait for consent:
init({ key, endpoint });
onConsent(() => enableCookies());       // starts sending the persistent visitor id
onConsentWithdrawn(() => disableCookies()); // deletes the cookie, back to cookieless
logout(() => { identify(null); resetVisitor(); }); // next person on this browser is a new visitor
visitorId();                            // the current id, or undefined
```

This is a tracking cookie: under GDPR/ePrivacy you will usually need the visitor's consent before
setting it. Safari (ITP) caps cookies set from JavaScript to 7 days, so Safari visitors who stay
away longer come back as new visitors.

## Autocapture

With `autocapture` on (the default) the SDK sends these events with the page URL and the element's
CSS `selector` (plus `tag`, and `text`: the visible label of a link or button, at most 40 characters):

| Event | When | Extra props |
| --- | --- | --- |
| `$rage_click` | 3 or more clicks within 1 s within 30 px | `clicks` |
| `$dead_click` | A click on a link or button (not a submit button) with no DOM change, scroll or navigation within 2.5 s | `timeout_ms` |
| `$outbound` | A click on a link to another host | `href` (no query or fragment), `host` |
| `$download` | A click on a link with `download` or a file extension (pdf, zip, csv, dmg, apk, ...) | `href`, `file`, `extension` |
| `$form_submit` | A form is submitted | `method`, `action` (path only), `form` (name or id), `fields` (count) |

Form field values and the text of inputs, textareas and selects are never read. Rage and dead
clicks are also added as `ui.frustration` breadcrumbs, so a crash right after one shows it.

```js
Vaka.init({ key, endpoint, autocapture: { deadClicks: false, elementText: false, deadClickTimeoutMs: 4000 } });
```

Options: `rageClicks`, `deadClicks`, `outboundLinks`, `downloads`, `formSubmits` (all `true`),
`elementText` (`true`), `deadClickTimeoutMs` (`2500`). In markup, `data-vaka-mask` on an element
drops the text of it and its children, `data-vaka-no-capture` sends nothing for clicks inside it,
and `data-vaka-name="checkout-pay"` gives an element a stable selector (`[data-vaka-name="checkout-pay"]`).

The events have type `autocapture`, so they do not count as custom events. Ask Vaka about them with
the `frustration_signals` tool (rage and dead clicks by page and selector, with errors that
followed), or break them down like any event: `analytics_breakdown` with
`filters: {"event": "$outbound"}` and `dimension: "prop:host"`.

## API

```ts
init(options)
pageview(url?, props?)                  // manual pageview (when autoPageviews is false)
track(name, props?)                     // custom event
captureError(error, { level?, tags?, extra?, handled?, fingerprint? }) // returns event id
captureMessage(message, level?)
addBreadcrumb({ category?, message?, level?, data? })
setTag(key, value)
identify(userId | null)                 // opt-in
flush()                                 // send queued items now
const span = startSpan({ name, op?, attributes?, root? }) // time an operation
span.setAttribute(k, v); span.setMeasurement(k, n); span.end(status?)
traceId()                               // current trace id on traced pages
await loadFlags(props?)                 // (re)load flags; with `flags: true` this runs on init
getFlag('pricing', 'control')           // true/false or the variant key
isEnabled('new_checkout')
onFlags((flags) => ...)
await captureFeedback({ message, email?, name?, eventId?, tags?, attachments? }) // { id, short_id }
lastEventId()                           // id of the last error sent, for feedback about it
onUnhandledError((eventId) => ...)      // after an uncaught error is captured; returns unsubscribe
```

Data is batched and sent every few seconds, and with `navigator.sendBeacon` when the page is hidden.

## Custom metrics

Counters, gauges, distributions and sets are aggregated in memory and sent every 10 seconds, on
`flush()` and when the page is hidden, with the trace id on traced pages. Query them with
`list_metrics` and `query_metric`; see [metrics](metrics.md).

```ts
import { metrics } from '@hellsoft/vaka-browser';   // script tag: Vaka.metrics

metrics.count('checkout.completed', 1, { tags: { plan: 'pro' } });
metrics.gauge('cart.items', cart.length);
metrics.distribution('search.latency', ms, { unit: 'millisecond' });
metrics.set('active.accounts', account.id);   // unique count; hashed by Vaka
const results = await metrics.timing('search.run', () => search(q));   // duration in ms
```

Keep tag values low-cardinality (no user ids or raw URLs).

## User feedback

The widget is a separate module (about 5 KB gzipped), so apps that do not use it do not load it:

```ts
import { installFeedback, showFeedback } from '@hellsoft/vaka-browser/feedback';

installFeedback({ crashPrompt: true });
showFeedback();                       // open the dialog from your own link
showFeedback({ eventId, crash: true }); // ask about a specific error
```

| Option | Default | Meaning |
| --- | --- | --- |
| `button` | `true` | Floating feedback button |
| `position` | `bottom-right` | Or `bottom-left` |
| `crashPrompt` | `false` | Ask "what happened?" after an uncaught error, at most once a minute; the answer is linked to that crash |
| `screenshot` | `true` | Offer a screenshot of the page (the user can remove it) |
| `askEmail` | `true` | Show the optional email field |
| `email` | | Prefill the email, for example, for signed-in users |
| `accent` | `#2563eb` | Button and highlight color |
| `zIndex` | | Stacking order of the widget |
| `strings` | English | Override any text: `button`, `title`, `crashTitle`, `crashIntro`, `placeholder`, `emailLabel`, `screenshotLabel`, `submit`, `cancel`, `sending`, `thanks`, `error` |
| `onSubmit` | | `(result) => ...` after sending |

Script tag: `<script defer src="{{ENDPOINT}}/sdk/vaka-feedback.js" data-crash-prompt="true"></script>`
after `vaka.js`, with `data-button`, `data-position`, `data-crash-prompt`, `data-screenshot`,
`data-ask-email`, `data-accent` and `data-auto="false"`. Add `data-vaka-mask` to elements that
must not appear in screenshots. See [feedback](feedback.md).

## Session replay

A separate module records the page for [session replay](replay.md) (about 26 KB gzipped). By
default only sessions with an error are uploaded, all text and inputs are masked and media is
blocked; the project must have replay enabled.

```ts
import { startReplay } from '@hellsoft/vaka-browser/replay';

startReplay({ sessionSampleRate: 0.05 }); // also record 5% of all sessions in full
```

Script tag: `<script defer src="{{ENDPOINT}}/sdk/vaka-replay.js"></script>` after `vaka.js`.

## Source maps

Build with source maps and upload them per release with the `@hellsoft/vaka-bundler-plugin` package
(`vakaVite()` for Vite and Rollup, `new VakaWebpackPlugin()` for webpack) or with
`vaka upload sourcemaps` (see [CLI](cli.md)). The plugin uses the bundler's `base` /
`output.publicPath` as the URL prefix, so names match what browsers load.
Frames are resolved to original files, lines and function names server-side, including
source context lines when the map contains `sourcesContent`.

## Frameworks

- **React**: errors in render are caught by React; report them from an error boundary's
  `componentDidCatch(error)` with `captureError(error)`.
- **Vue**: `app.config.errorHandler = (err) => Vaka.captureError(err)`.
- **Next.js / SSR**: call `init` in a client component or `instrumentation-client.ts`.

## User profiles and groups

Set properties on identified users and on groups (accounts such as companies), and attribute
events to groups. See [user profiles and groups](people.md) for what Vaka does with them.

```ts
identify('u_42')                                  // also links this visitor's earlier anonymous events
setUserProperties({ plan: 'pro' })
updateUser({ setOnce: { first_plan: 'free' }, increment: { logins: 1 }, unset: ['trial_ends'] })
group('company', 'acme', { name: 'Acme Inc', tier: 'gold' }) // later events carry groups.company
group('company', null)                            // leave the group
```
