//! Default channel grouping for web traffic (GA4-style): every event gets a channel such as
//! "Organic Search" or "Email" from its referrer host, UTM tags and ad click ids.
//!
//! The grouping is a ClickHouse expression over columns Vaka already stores, so it applies to
//! historical data and needs no ingest change. Rules are checked top to bottom; the first match
//! wins. See docs/web-analytics.md for the table of rules.

/// Channel names, in the order the rules are checked.
pub const CHANNELS: &[&str] = &[
    "Direct",
    "Paid Search",
    "Paid Social",
    "Display",
    "Paid Other",
    "Affiliates",
    "Email",
    "AI Assistants",
    "Organic Search",
    "Organic Social",
    "Referral",
    "Unassigned",
];

/// Search engines whose referrer host is `<brand>.<tld>` (optionally with a search subdomain).
const SEARCH_BRANDS: &[&str] = &[
    "google", "bing", "yahoo", "yandex", "baidu", "duckduckgo", "ecosia", "qwant", "startpage", "naver", "seznam", "sogou", "daum", "mojeek",
];
/// Search engines matched by host (and their subdomains).
const SEARCH_HOSTS: &[&str] = &["search.brave.com", "kagi.com", "com.google.android.googlequicksearchbox", "search.aol.com", "ask.com", "metager.org", "presearch.com"];
/// `utm_source` values that name a search engine.
const SEARCH_SOURCES: &[&str] = &["google", "bing", "yahoo", "yandex", "baidu", "duckduckgo", "ecosia", "qwant", "startpage", "brave", "kagi", "naver"];

const SOCIAL_HOSTS: &[&str] = &[
    "facebook.com", "fb.com", "fb.me", "messenger.com", "instagram.com", "l.instagram.com", "threads.net", "threads.com", "t.co", "twitter.com", "x.com",
    "linkedin.com", "lnkd.in", "reddit.com", "youtube.com", "youtu.be", "pinterest.com", "pin.it", "tiktok.com", "bsky.app", "mastodon.social",
    "mastodon.online", "mstdn.social", "fosstodon.org", "hachyderm.io", "infosec.exchange", "news.ycombinator.com", "lobste.rs", "quora.com",
    "tumblr.com", "vk.com", "discord.com", "discordapp.com", "t.me", "telegram.org", "whatsapp.com", "snapchat.com", "twitch.tv", "weibo.com",
    "xing.com", "producthunt.com", "dev.to", "stackoverflow.com", "slack.com", "teams.microsoft.com",
];
const SOCIAL_SOURCES: &[&str] = &[
    "facebook", "fb", "meta", "instagram", "ig", "threads", "twitter", "x", "linkedin", "reddit", "youtube", "pinterest", "tiktok", "bluesky",
    "bsky", "mastodon", "hackernews", "hacker news", "hn", "quora", "tumblr", "discord", "telegram", "whatsapp", "snapchat", "twitch", "slack",
];
const SOCIAL_MEDIUMS: &[&str] = &["social", "social-network", "social-media", "sm", "social network", "social media"];

const EMAIL_HOSTS: &[&str] = &[
    "mail.google.com", "inbox.google.com", "outlook.live.com", "outlook.office.com", "outlook.office365.com", "mail.yahoo.com", "mail.proton.me",
    "mail.protonmail.com", "app.fastmail.com", "mail.zoho.com", "mail.yandex.ru", "mail.aol.com", "app.hey.com", "mail.tutanota.com", "app.tuta.com",
];

const AI_HOSTS: &[&str] = &[
    "chatgpt.com", "chat.openai.com", "openai.com", "perplexity.ai", "claude.ai", "gemini.google.com", "bard.google.com", "copilot.microsoft.com",
    "copilot.cloud.microsoft", "chat.mistral.ai", "you.com", "phind.com", "poe.com", "chat.deepseek.com", "grok.com", "meta.ai", "character.ai",
    "huggingface.co", "notebooklm.google.com",
];
const AI_SOURCES: &[&str] = &[
    "chatgpt", "chatgpt.com", "openai", "perplexity", "perplexity.ai", "claude", "claude.ai", "gemini", "copilot", "mistral", "deepseek", "grok",
];

const DISPLAY_MEDIUMS: &[&str] = &["display", "banner", "expandable", "interstitial", "cpm"];
/// Mediums that mark a referral even without a referrer header.
const REFERRAL_MEDIUMS: &[&str] = &["referral", "app", "link"];

fn esc(s: &str) -> String {
    s.replace('\\', "\\\\").replace('\'', "\\'")
}

fn re_esc(s: &str) -> String {
    // Regex-escape dots, then SQL-escape the backslashes.
    s.replace('.', "\\\\.")
}

fn list(items: &[&str]) -> String {
    items.iter().map(|s| format!("'{}'", esc(s))).collect::<Vec<_>>().join(", ")
}

/// `host` is one of `hosts` or a subdomain of one.
fn host_match(host: &str, hosts: &[&str]) -> String {
    let alt = hosts.iter().map(|h| re_esc(h)).collect::<Vec<_>>().join("|");
    format!("match({host}, '(^|\\\\.)({alt})$')")
}

/// The channel of one row, from columns of the `events` table.
pub fn channel_expr() -> String {
    channel_expr_for("referrer_host", "utm_source", "utm_medium", "url")
}

/// The channel expression over arbitrary column expressions (used on session rows too).
pub fn channel_expr_for(host: &str, source: &str, medium: &str, url: &str) -> String {
    let src = format!("lower({source})");
    let med = format!("lower({medium})");
    let h = format!("lower({host})");
    let brands = SEARCH_BRANDS.join("|");
    let search = format!(
        "(match({h}, '^((www|search|m|images|news|lite|html|r|cn|go)\\\\.)?({brands})(\\\\.[a-z]{{2,3}}){{1,2}}$') OR {} OR {src} IN ({}))",
        host_match(&h, SEARCH_HOSTS),
        list(SEARCH_SOURCES)
    );
    let social = format!("({} OR {src} IN ({}))", host_match(&h, SOCIAL_HOSTS), list(SOCIAL_SOURCES));
    // GA4's paid medium pattern: anything with "cp" (cpc, cpm, cpa...), ppc, retargeting, paid*.
    let paid = format!("match({med}, '^(.*cp.*|ppc|retargeting|paid.*)$')");
    // Auto-tagged ad clicks (Google Ads, Microsoft Ads, DV360) mark paid search without UTM tags.
    let click_id = format!("match({url}, '[?&](gclid|gbraid|wbraid|msclkid|dclid)=')");
    let email = format!(
        "(match({src}, 'e[-_ ]?mail|newsletter') OR match({med}, 'e[-_ ]?mail|newsletter') OR {})",
        host_match(&h, EMAIL_HOSTS)
    );
    let ai = format!("({} OR {src} IN ({}))", host_match(&h, AI_HOSTS), list(AI_SOURCES));
    format!(
        "multiIf(\
         {h} = '' AND {src} = '' AND {med} = '' AND NOT {click_id}, 'Direct', \
         ({search} AND {paid}) OR {click_id}, 'Paid Search', \
         {social} AND {paid}, 'Paid Social', \
         {med} IN ({display}), 'Display', \
         {paid}, 'Paid Other', \
         {med} = 'affiliate', 'Affiliates', \
         {email}, 'Email', \
         {ai}, 'AI Assistants', \
         {search} OR {med} = 'organic', 'Organic Search', \
         {social} OR {med} IN ({social_med}), 'Organic Social', \
         {h} != '' OR {med} IN ({referral}), 'Referral', \
         'Unassigned')",
        display = list(DISPLAY_MEDIUMS),
        social_med = list(SOCIAL_MEDIUMS),
        referral = list(REFERRAL_MEDIUMS),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn expression_is_balanced_and_names_every_channel() {
        let e = channel_expr();
        assert_eq!(e.matches('(').count(), e.matches(')').count());
        for c in CHANNELS {
            assert!(e.contains(&format!("'{c}'")), "{c} missing");
        }
        assert_eq!(e.matches('\'').count() % 2, 0);
    }

    /// (referrer_host, utm_source, utm_medium, url, expected channel)
    const CASES: &[(&str, &str, &str, &str, &str)] = &[
        ("", "", "", "https://ex.com/", "Direct"),
        ("", "", "", "https://ex.com/?gclid=abc", "Paid Search"),
        ("", "", "", "https://ex.com/?a=1&msclkid=abc", "Paid Search"),
        ("google.com", "google", "cpc", "https://ex.com/", "Paid Search"),
        ("", "bing", "ppc", "https://ex.com/", "Paid Search"),
        ("", "facebook", "paid_social", "https://ex.com/", "Paid Social"),
        ("instagram.com", "ig", "cpc", "https://ex.com/", "Paid Social"),
        ("", "adnetwork", "display", "https://ex.com/", "Display"),
        ("", "adnetwork", "banner", "https://ex.com/", "Display"),
        ("", "partner", "cpa", "https://ex.com/", "Paid Other"),
        ("", "partner", "affiliate", "https://ex.com/", "Affiliates"),
        ("", "newsletter", "", "https://ex.com/", "Email"),
        ("", "mailchimp", "email", "https://ex.com/", "Email"),
        ("", "buttondown", "E-Mail", "https://ex.com/", "Email"),
        ("mail.google.com", "", "", "https://ex.com/", "Email"),
        ("outlook.live.com", "", "", "https://ex.com/", "Email"),
        ("chatgpt.com", "", "", "https://ex.com/", "AI Assistants"),
        ("", "chatgpt.com", "", "https://ex.com/", "AI Assistants"),
        ("perplexity.ai", "", "", "https://ex.com/", "AI Assistants"),
        ("claude.ai", "", "", "https://ex.com/", "AI Assistants"),
        ("gemini.google.com", "", "", "https://ex.com/", "AI Assistants"),
        ("google.com", "", "", "https://ex.com/", "Organic Search"),
        ("google.co.uk", "", "", "https://ex.com/", "Organic Search"),
        ("google.se", "", "", "https://ex.com/", "Organic Search"),
        ("bing.com", "", "", "https://ex.com/", "Organic Search"),
        ("duckduckgo.com", "", "", "https://ex.com/", "Organic Search"),
        ("search.brave.com", "", "", "https://ex.com/", "Organic Search"),
        ("kagi.com", "", "", "https://ex.com/", "Organic Search"),
        ("com.google.android.googlequicksearchbox", "", "", "https://ex.com/", "Organic Search"),
        ("", "", "organic", "https://ex.com/", "Organic Search"),
        ("t.co", "", "", "https://ex.com/", "Organic Social"),
        ("m.facebook.com", "", "", "https://ex.com/", "Organic Social"),
        ("news.ycombinator.com", "", "", "https://ex.com/", "Organic Social"),
        ("bsky.app", "", "", "https://ex.com/", "Organic Social"),
        ("", "hn", "", "https://ex.com/", "Organic Social"),
        ("", "", "social", "https://ex.com/", "Organic Social"),
        ("", "linkedin", "post", "https://ex.com/", "Organic Social"),
        ("example.org", "", "", "https://ex.com/", "Referral"),
        ("docs.google.com", "", "", "https://ex.com/", "Referral"),
        ("notgoogle.com", "", "", "https://ex.com/", "Referral"),
        ("", "", "referral", "https://ex.com/", "Referral"),
        ("", "podcast", "audio", "https://ex.com/", "Unassigned"),
    ];

    /// Evaluates the expression in ClickHouse for every case. Runs when VAKA_TEST_CLICKHOUSE_URL
    /// is set (CI sets it; user and password from VAKA_TEST_CLICKHOUSE_USER/PASSWORD).
    #[tokio::test]
    async fn channel_rules_in_clickhouse() {
        let Ok(url) = std::env::var("VAKA_TEST_CLICKHOUSE_URL") else {
            eprintln!("skipping: VAKA_TEST_CLICKHOUSE_URL is not set");
            return;
        };
        let rows: Vec<String> = CASES
            .iter()
            .map(|(h, s, m, u, _)| format!("('{}', '{}', '{}', '{}')", esc(h), esc(s), esc(m), esc(u)))
            .collect();
        let sql = format!(
            "SELECT {} AS channel FROM (SELECT tupleElement(t, 1) AS referrer_host, tupleElement(t, 2) AS utm_source, \
             tupleElement(t, 3) AS utm_medium, tupleElement(t, 4) AS url, rowNumberInAllBlocks() AS n FROM (SELECT arrayJoin([{}]) AS t)) ORDER BY n FORMAT TabSeparated",
            channel_expr(),
            rows.join(", ")
        );
        let user = std::env::var("VAKA_TEST_CLICKHOUSE_USER").unwrap_or_else(|_| "vaka".into());
        let pass = std::env::var("VAKA_TEST_CLICKHOUSE_PASSWORD").unwrap_or_else(|_| "vaka".into());
        let out = reqwest::Client::new()
            .post(&url)
            .basic_auth(user, Some(pass))
            .body(sql)
            .send()
            .await
            .expect("clickhouse request")
            .text()
            .await
            .unwrap();
        let got: Vec<&str> = out.lines().collect();
        assert_eq!(got.len(), CASES.len(), "clickhouse said: {out}");
        let mut failures = Vec::new();
        for (case, g) in CASES.iter().zip(got) {
            if case.4 != g {
                failures.push(format!("{case:?} -> {g}"));
            }
        }
        assert!(failures.is_empty(), "wrong channels:\n{}", failures.join("\n"));
    }
}
