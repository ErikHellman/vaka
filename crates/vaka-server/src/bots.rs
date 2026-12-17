//! Bot classification for ingest: headless browsers, deploy-preview screenshotters,
//! performance audits, link unfurlers, uptime monitors and crawlers.
//!
//! The first five classes come from short, case-insensitive token lists kept here. Crawlers come
//! from woothee plus the bundled pattern list from monperrus/crawler-user-agents (MIT,
//! `data/crawler-patterns.json`, refreshed monthly by `.github/workflows/bots.yml`).

use once_cell::sync::Lazy;
use regex::RegexSet;
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BotClass {
    /// Puppeteer, Playwright, Selenium, Cypress, headless Chrome, or the SDK saw `navigator.webdriver`.
    Automation,
    /// Hosting and CI screenshotters (Netlify, Vercel deploy previews) and prerender services.
    PreviewRenderer,
    /// Lighthouse, PageSpeed Insights, WebPageTest, GTmetrix.
    PerformanceAudit,
    /// Link previews in chat and social apps.
    LinkUnfurler,
    /// Uptime and synthetic monitors.
    Monitor,
    /// Search engines, SEO tools and other crawlers.
    Crawler,
}

impl BotClass {
    /// The reason recorded in ingest outcomes. Crawlers keep the original `web_crawler`.
    pub fn reason(self) -> &'static str {
        match self {
            BotClass::Automation => "bot_automation",
            BotClass::PreviewRenderer => "bot_preview_renderer",
            BotClass::PerformanceAudit => "bot_performance_audit",
            BotClass::LinkUnfurler => "bot_link_unfurler",
            BotClass::Monitor => "bot_monitor",
            BotClass::Crawler => "web_crawler",
        }
    }
}

/// Which bot classes a project drops. All on by default.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(default, deny_unknown_fields)]
pub struct BotSwitches {
    pub automation: bool,
    pub preview_renderer: bool,
    pub performance_audit: bool,
    pub link_unfurler: bool,
    pub monitor: bool,
    pub crawler: bool,
}

impl Default for BotSwitches {
    fn default() -> Self {
        BotSwitches { automation: true, preview_renderer: true, performance_audit: true, link_unfurler: true, monitor: true, crawler: true }
    }
}

impl BotSwitches {
    pub fn enabled(&self, c: BotClass) -> bool {
        match c {
            BotClass::Automation => self.automation,
            BotClass::PreviewRenderer => self.preview_renderer,
            BotClass::PerformanceAudit => self.performance_audit,
            BotClass::LinkUnfurler => self.link_unfurler,
            BotClass::Monitor => self.monitor,
            BotClass::Crawler => self.crawler,
        }
    }
}

/// Lower-case substrings per class, checked in this order.
const TOKENS: &[(BotClass, &[&str])] = &[
    (BotClass::Automation, &["headlesschrome", "headless", "phantomjs", "slimerjs", "puppeteer", "playwright", "selenium", "webdriver", "cypress/", "jsdom/", "nightmare"]),
    (BotClass::PreviewRenderer, &["vercel-screenshot", "vercelbot", "netlify", "screenshot", "prerender", "rendertron", "browserless"]),
    (BotClass::PerformanceAudit, &["chrome-lighthouse", "lighthouse", "pagespeed", "gtmetrix", "ptst/", "webpagetest", "speedcurve", "calibreapp", "debugbear"]),
    (
        BotClass::LinkUnfurler,
        &[
            "slackbot", "slack-imgproxy", "discordbot", "twitterbot", "facebookexternalhit", "facebot", "linkedinbot", "telegrambot", "whatsapp/",
            "skypeuripreview", "iframely", "embedly", "pinterestbot", "redditbot", "mastodon/", "bluesky cardyb", "cardyb/", "vkshare", "quora link preview",
            "google-pagerenderer", "snap url preview",
        ],
    ),
    (
        BotClass::Monitor,
        &[
            "uptimerobot", "pingdom", "statuscake", "betteruptime", "better uptime", "betterstack", "checkly", "datadogsynthetics", "datadog synthetics",
            "site24x7", "newrelicpinger", "freshping", "uptime-kuma", "hetrixtools", "updown.io", "nodeping", "sentryuptimebot", "uptime.com", "vaka-monitor",
        ],
    ),
];

/// Woothee-unknown UAs that obviously say what they are.
const GENERIC_BOT_WORDS: &[&str] = &["bot", "crawler", "spider", "crawl"];

/// Patterns from the community list that match real browsers or apps.
const IGNORED_PATTERNS: &[&str] = &[
    "Sonic",      // Slack desktop app: "... Sonic Slack_SSB/4.41"
    "Code\\/1\\.", // VS Code webviews: "... Code/1.90.0 Chrome/122 Electron/29"
    "Notion\\/",    // Notion desktop app
];

static CRAWLERS: Lazy<RegexSet> = Lazy::new(|| {
    let patterns: Vec<String> = serde_json::from_str(include_str!("../data/crawler-patterns.json")).expect("bundled crawler patterns");
    // A bad pattern in a refresh must not take ingest down: drop what doesn't compile.
    let ok: Vec<String> = patterns.into_iter().filter(|p| !IGNORED_PATTERNS.contains(&p.as_str()) && regex::Regex::new(p).is_ok()).collect();
    RegexSet::new(ok).expect("crawler pattern set")
});

/// Force the crawler list to compile (at start-up, not on the first request).
pub fn warm_up() {
    Lazy::force(&CRAWLERS);
}

/// Classify a request. `automation` is the SDK's own report (`webdriver`, `headless`) and wins.
pub fn classify(user_agent: &str, automation: &str) -> Option<BotClass> {
    if !automation.is_empty() {
        return Some(BotClass::Automation);
    }
    if user_agent.is_empty() {
        return None;
    }
    let lower = user_agent.to_ascii_lowercase();
    for (class, tokens) in TOKENS {
        if tokens.iter().any(|t| lower.contains(t)) {
            return Some(*class);
        }
    }
    let ua = crate::ingest::parse_ua(user_agent);
    if ua.bot {
        return Some(BotClass::Crawler);
    }
    if ua.browser.is_empty() && GENERIC_BOT_WORDS.iter().any(|w| lower.contains(w)) {
        return Some(BotClass::Crawler);
    }
    // The community list also names HTTP libraries (okhttp, Go-http-client, node-fetch) that
    // Vaka's own backend SDKs send with. Only browser-looking UAs are checked against it: a
    // page's SDK always reports with the browser's UA.
    if user_agent.starts_with("Mozilla/") && CRAWLERS.is_match(user_agent) {
        return Some(BotClass::Crawler);
    }
    None
}

/// Built-in host patterns for preview and branch deploys.
pub const PREVIEW_HOSTS: &[&str] = &[
    "*--*.netlify.app",    // deploy-preview-12--site.netlify.app, branch--site.netlify.app
    "*-git-*.vercel.app",  // project-git-branch-team.vercel.app
    "*.*.pages.dev",       // <hash>.<project>.pages.dev, <branch>.<project>.pages.dev
    "*-pr-*.onrender.com", // Render pull request previews
    "*.preview.app.github.dev",
];

pub fn is_preview_host(host: &str) -> bool {
    PREVIEW_HOSTS.iter().any(|p| crate::util::wildcard(p, host))
}

#[cfg(test)]
mod tests {
    use super::*;

    const CHROME_MAC: &str = "Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0.0.0 Safari/537.36";

    #[test]
    fn real_browsers_are_not_bots() {
        for ua in [
            CHROME_MAC,
            "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0.0.0 Safari/537.36 Edg/131.0.0.0",
            "Mozilla/5.0 (X11; Linux x86_64; rv:133.0) Gecko/20100101 Firefox/133.0",
            "Mozilla/5.0 (X11; Linux x86_64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0.0.0 Safari/537.36",
            "Mozilla/5.0 (iPhone; CPU iPhone OS 18_1 like Mac OS X) AppleWebKit/605.1.15 (KHTML, like Gecko) Version/18.1 Mobile/15E148 Safari/604.1",
            "Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/605.1.15 (KHTML, like Gecko) Version/18.1 Safari/605.1.15",
            "Mozilla/5.0 (Linux; Android 14; Pixel 8) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0.0.0 Mobile Safari/537.36",
            "Mozilla/5.0 (Linux; Android 14; SM-S918B) AppleWebKit/537.36 (KHTML, like Gecko) SamsungBrowser/26.0 Chrome/122.0.0.0 Mobile Safari/537.36",
            "Mozilla/5.0 (iPhone; CPU iPhone OS 18_1 like Mac OS X) AppleWebKit/605.1.15 (KHTML, like Gecko) Mobile/15E148 [FBAN/FBIOS;FBAV/490.0]",
            "Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/537.36 (KHTML, like Gecko) Slack/4.41.105 Chrome/130.0 Electron/33.0 Safari/537.36 Sonic Slack_SSB/4.41.105",
            "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0.0.0 Safari/537.36 OPR/115.0.0.0",
            "Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/537.36 (KHTML, like Gecko) Code/1.90.0 Chrome/122.0.6261.156 Electron/29.4.0 Safari/537.36",
            "Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/537.36 (KHTML, like Gecko) Notion/3.10.0 Chrome/124.0 Electron/30.0 Safari/537.36",
            "Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/537.36 (KHTML, like Gecko) discord/0.0.309 Chrome/120.0.6099.291 Electron/28.2.10 Safari/537.36",
            "Mozilla/5.0 (iPhone; CPU iPhone OS 17_5 like Mac OS X) AppleWebKit/605.1.15 (KHTML, like Gecko) Mobile/15E148 Instagram 339.0.3.12.91 (iPhone14,5; iOS 17_5; en_US; en; scale=3.00; 1170x2532; 618213018)",
            "Mozilla/5.0 (iPhone; CPU iPhone OS 17_5 like Mac OS X) AppleWebKit/605.1.15 (KHTML, like Gecko) GSA/322.0.648915268 Mobile/15E148 Safari/604.1",
            "Mozilla/5.0 (iPhone; CPU iPhone OS 17_5 like Mac OS X) AppleWebKit/605.1.15 (KHTML, like Gecko) Mobile/15E148 LinkedInApp/9.29.1",
            "Mozilla/5.0 (Linux; Android 13; SM-S911B Build/TP1A; wv) AppleWebKit/537.36 (KHTML, like Gecko) Version/4.0 Chrome/124.0 Mobile Safari/537.36 Snapchat/12.89.0.39 (like Safari/604.1)",
            // Backend SDKs report with HTTP library UAs; those are never bots.
            "okhttp/4.12.0",
            "Go-http-client/2.0",
            "node-fetch/1.0",
            "python-requests/2.32",
            "vaka-node/0.6.0",
        ] {
            assert_eq!(classify(ua, ""), None, "{ua}");
        }
    }

    #[test]
    fn classes() {
        let cases = [
            ("Mozilla/5.0 (X11; Linux x86_64) AppleWebKit/537.36 (KHTML, like Gecko) HeadlessChrome/131.0.0.0 Safari/537.36", BotClass::Automation),
            ("Mozilla/5.0 (X11; Linux x86_64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/120.0.0.0 Safari/537.36 PhantomJS/2.1.1", BotClass::Automation),
            ("Mozilla/5.0 (X11; Linux x86_64) AppleWebKit/537.36 (KHTML, like Gecko) Cypress/13.6.0 Chrome/118.0 Electron/27.0 Safari/537.36", BotClass::Automation),
            ("vercel-screenshot/1.0", BotClass::PreviewRenderer),
            ("Mozilla/5.0 (compatible; vercel-screenshot/1.0; +https://vercel.com)", BotClass::PreviewRenderer),
            ("Mozilla/5.0 (Linux; Android 11; moto g power (2022)) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/119.0.0.0 Mobile Safari/537.36 Chrome-Lighthouse", BotClass::PerformanceAudit),
            ("Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0 Safari/537.36 PTST/241201.123", BotClass::PerformanceAudit),
            ("Slackbot-LinkExpanding 1.0 (+https://api.slack.com/robots)", BotClass::LinkUnfurler),
            ("Mozilla/5.0 (compatible; Discordbot/2.0; +https://discordapp.com)", BotClass::LinkUnfurler),
            ("facebookexternalhit/1.1;line-poker/1.0", BotClass::LinkUnfurler),
            ("LinkedInBot/1.0 (compatible; Mozilla/5.0; Apache-HttpClient +http://www.linkedin.com)", BotClass::LinkUnfurler),
            ("Mozilla/5.0+(compatible; UptimeRobot/2.0; http://www.uptimerobot.com/)", BotClass::Monitor),
            ("Mozilla/5.0 (Windows NT 10.0; Win64; x64) Chrome/120.0 Safari/537.36 (Checkly, https://www.checklyhq.com)", BotClass::Monitor),
            ("Vaka-Monitor/1", BotClass::Monitor),
            ("Mozilla/5.0 (compatible; Googlebot/2.1; +http://www.google.com/bot.html)", BotClass::Crawler),
            ("Mozilla/5.0 (compatible; AhrefsBot/7.0; +http://ahrefs.com/robot/)", BotClass::Crawler),
            ("Mozilla/5.0 (compatible; SemrushBot/7~bl; +http://www.semrush.com/bot.html)", BotClass::Crawler),
            ("Mozilla/5.0 AppleWebKit/537.36 (KHTML, like Gecko; compatible; GPTBot/1.2; +https://openai.com/gptbot)", BotClass::Crawler),
            ("Mozilla/5.0 (compatible; Bytespider; spider-feedback@bytedance.com)", BotClass::Crawler),
        ];
        for (ua, want) in cases {
            assert_eq!(classify(ua, ""), Some(want), "{ua}");
        }
    }

    #[test]
    fn sdk_report_wins() {
        assert_eq!(classify(CHROME_MAC, "webdriver"), Some(BotClass::Automation));
        assert_eq!(classify("", "headless"), Some(BotClass::Automation));
        assert_eq!(classify("", ""), None);
    }

    #[test]
    fn bundled_list_compiles() {
        assert!(CRAWLERS.len() > 1000, "{}", CRAWLERS.len());
    }

    #[test]
    fn preview_hosts() {
        for h in ["deploy-preview-42--kunveno.netlify.app", "main--site.netlify.app", "app-git-feature-x-team.vercel.app", "a1b2c3d4.jarnvidr.pages.dev", "web-pr-12.onrender.com"] {
            assert!(is_preview_host(h), "{h}");
        }
        for h in ["kunveno.netlify.app", "jarnvidr.pages.dev", "app.vercel.app", "kunveno.io", "www.example.com"] {
            assert!(!is_preview_host(h), "{h}");
        }
    }
}
