# User feedback

End users can tell you in their own words what went wrong or what they want. Vaka stores the
feedback with your crashes and links it to the crash that it is about. Vaka tags the feedback
with sentiment and topics. Agents read it through the [REST API](api.md#user-feedback) and the
[MCP server](mcp.md).

- **Widget**: a floating "Feedback" button for web and Android apps, and a feedback form for
  iOS, macOS and tvOS. The widget has an optional screenshot and an optional email field.
- **Crash prompt**: after an uncaught error, the app asks "what were you doing?". Vaka links the
  answer to the issue of that crash.
- **API**: `captureFeedback()` in the SDKs, or `POST /ingest/v1/feedback` from any client.
- **Sentiment and topics**: when an LLM is configured (`VAKA_LLM_*`, see
  [self-hosting](self-hosting.md#configuration)), each item gets a sentiment, 1 to 3 topics and a
  summary of one line. Without an LLM, feedback works the same, but without tags.
- **Triage**: the status (`new`, `triaged`, `resolved` or `ignored`), an assignee and a link to
  an issue. There is a `new_feedback` [alert trigger](alerts.md) and a feedback section in
  digests.

## Web widget

With the script tag, load the widget after `vaka.js`:

```html
<script defer src="{{ENDPOINT}}/sdk/vaka.js" data-key="vk_..."></script>
<script defer src="{{ENDPOINT}}/sdk/vaka-feedback.js" data-crash-prompt="true"></script>
```

Attributes:

| Attribute | Effect |
| --- | --- |
| `data-button="false"` | No floating button. You open the widget. |
| `data-position="bottom-left"` | The position of the button. |
| `data-crash-prompt="true"` | Show the crash prompt. |
| `data-screenshot="false"` | No screenshot. |
| `data-ask-email="false"` | No email field. |
| `data-accent="#16a34a"` | The accent color. |
| `data-auto="false"` | Do not install the widget. Call `window.VakaFeedback.installFeedback(...)` yourself. |

With npm:

```ts
import { init } from '@hellsoft/vaka-browser';
import { installFeedback, showFeedback } from '@hellsoft/vaka-browser/feedback';

init({ key: 'vk_...', endpoint: '{{ENDPOINT}}' });
installFeedback({ crashPrompt: true, email: currentUser?.email });

// Your own "Report a problem" link:
document.querySelector('#report')!.addEventListener('click', () => showFeedback());
```

For all options, see the [JavaScript SDK](sdk-javascript.md#user-feedback). The widget is in a
shadow root. Thus the styles of the page do not change the widget, and the widget does not change
the page.

### Screenshots

The widget makes a JPEG of the visible part of the page in the browser. It needs no extension and
no permission. The user sees the screenshot and can remove it before sending.

- Password fields and elements with `data-vaka-mask` are black.
- Canvases, videos and iframes show as empty boxes.
- To turn off screenshots, set `screenshot: false`.

## Android widget

```kotlin
Vaka.init(this, VakaConfig(...))
Vaka.installFeedback(VakaFeedbackOptions(crashPrompt = true))

Vaka.showFeedback(activity)   // open it from your own menu item
```

After a JVM or native crash, the crash prompt shows on the first screen of the next launch.
Screenshots skip `FLAG_SECURE` windows. They make password fields and the views given to
`Vaka.maskInScreenshots(view)` black. For all options, see the
[Android SDK](sdk-android.md#user-feedback).

## iOS, macOS and tvOS

```swift
Vaka.installFeedback(Vaka.FeedbackOptions(crashPrompt: true))
Vaka.showFeedback()                                   // UIKit or anywhere
VakaFeedbackButton()                                  // SwiftUI
Button("Report a problem") { show = true }.vakaFeedback(isPresented: $show)
```

- The form opens with a screenshot of the current screen. Secure text fields and `.vakaMask()`
  views are black. The user can remove the screenshot and add up to 3 images.
- With `crashPrompt`, the next launch after a crash asks what the user was doing. The app also
  asks after it recovers from a hang.
- The SDK sends feedback that the user wrote offline at a later time.

See the [iOS SDK](sdk-ios.md#user-feedback).

## Send feedback from code

```ts
import { captureFeedback, lastEventId } from '@hellsoft/vaka-browser';

const r = await captureFeedback({ message: 'The export button does nothing', email, eventId: lastEventId() });
// r = { id, short_id: 'WEB-F12' }
```

### From a backend

The server SDKs have no widget. They send the feedback that your users wrote in your own forms
(support, contact, in-app chat) immediately. The SDK adds the release, the environment, and the
user, tags and flags of the request scope:

| SDK | Call |
| --- | --- |
| [Node.js](sdk-node.md#user-feedback) | `await Vaka.captureFeedback({ message, email, issue, ip })` |
| [Python](sdk-python.md#user-feedback) | `vaka.capture_feedback(message, email=..., issue=..., ip=...)` |
| [Go](sdk-go.md#user-feedback) | `vaka.CaptureFeedback(ctx, vaka.Feedback{Message: ..., IP: ...})` |
| [Rust](sdk-rust.md#user-feedback) | `vaka_sdk::capture_feedback(vaka_sdk::Feedback { .. })` |
| [JVM](sdk-jvm.md#user-feedback) | `Vaka.captureFeedback(Feedback.of(message).email(...).ip(...))` |
| [.NET](sdk-dotnet.md#user-feedback) | `await VakaSdk.CaptureFeedbackAsync(new VakaFeedback(message) { ... })` |

- To link feedback to a crash, give `eventId` (the id that the capture call returned). To link
  it to an issue, give `issue` (`API-12`).
- Give the IP address of the end user. The SDK sends it as `X-Forwarded-For`. Thus the rate limit
  for each address applies to each user, not to your server.
  - Vaka trusts that header only from [trusted proxies](self-hosting.md#configuration).
  - By default, Vaka trusts backends on a private network (the same Docker network, VPC or
    cluster).
  - If a backend calls Vaka from a public address, add it to `VAKA_TRUSTED_PROXIES`. If you do
    not, all feedback from that server shares one limit. If necessary, increase
    `VAKA_FEEDBACK_PER_IP_HOUR`.
  - Browsers cannot use the header to avoid the limit.
- You can send up to 3 images as a multipart upload.
- The call returns `{ id, short_id }`. It fails with the HTTP status when the server refuses the
  feedback (`429` for a rate limit). Thus your form can tell the user.

All other clients can send feedback with the [ingest protocol](ingest.md#feedback-item).

## Limits

- Message: required, at most 5000 characters.
- Images: up to 3 (PNG, JPEG or WebP), each at most 5 MB and 4096 px on each side. Vaka removes
  EXIF data from JPEGs.
- Rate limits for each project: 10 each hour for each IP address, and 5 each hour for each
  session (`VAKA_FEEDBACK_PER_IP_HOUR`, `VAKA_FEEDBACK_PER_SESSION_HOUR`). Above the limit, the
  client gets `429`.
- Vaka stores retries with the same client `id` only one time.

## Read feedback

| Where | How |
| --- | --- |
| MCP | `list_feedback`, `get_feedback` (with screenshots as images), `feedback_summary`, `update_feedback` |
| REST | `GET /api/v1/projects/{p}/feedback`, `GET /api/v1/projects/{p}/feedback/summary`, `GET` / `PATCH /api/v1/feedback/{id}` |
| Admin UI | `/ui/projects/{slug}/feedback`: a list with filters, and a detail page with screenshots and status |

Feedback also shows in other places:

- `get_issue` and `get_fix_context` include the feedback that is linked to an issue.
- Session and user timelines include feedback in time order.
- `compare_releases` compares the feedback volume and sentiment.
- `flag_health` shows feedback for each variant.

`feedback_summary` groups by `sentiment`, `topic`, `release`, `flag`, `day`, `status`,
`platform` or `source`. For each group, it gives counts, the sentiment split, the negative rate
and some quotes. Vaka groups feedback only by topics. The agent that reads the feedback can find
other themes.

Example prompts:

- "What are users complaining about since the 2.4 release?"
- "Summarize negative feedback about checkout this week and link each item to an issue."
- "Does the new_checkout variant get worse feedback than control?"

## Privacy

- The message goes through the same scrubber as crash reports, but Vaka keeps email addresses,
  because the user typed them intentionally. Vaka removes card numbers and secrets.
- The contact email is optional. Only write tokens and admins can see it. Vaka never sends it in
  alerts, digests or to the LLM.
- Vaka sends only the message, the platform and the URL path to the LLM. It never sends the
  email, the user id or screenshots.
- Vaka never sends email to end users.
- Feedback follows the retention period of the project. `delete_user_data` deletes it when the
  user id or the contact email matches. See [privacy](privacy.md#user-feedback).
