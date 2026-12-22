//! Outgoing email (alerts, digests, invites and login codes). One provider per server:
//! Scaleway Transactional Email (TEM) or Resend. `VAKA_EMAIL_PROVIDER` picks one; without it,
//! TEM is used when `VAKA_TEM_SECRET_KEY` is set, else Resend when `VAKA_RESEND_API_KEY` is set.

use crate::state::AppState;
use serde_json::{json, Value};
use std::time::Duration;

/// Error text when no provider is configured. Alert deliveries that fail with it are not retried.
pub const NOT_CONFIGURED: &str =
    "email is not configured: set VAKA_TEM_SECRET_KEY and VAKA_TEM_PROJECT_ID (Scaleway TEM) or VAKA_RESEND_API_KEY";

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Provider {
    Resend { api_key: String, api_url: String },
    Tem { secret_key: String, project_id: String, region: String, api_url: String },
}

impl Provider {
    pub fn name(&self) -> &'static str {
        match self {
            Provider::Resend { .. } => "Resend",
            Provider::Tem { .. } => "Scaleway TEM",
        }
    }
}

/// Read the provider from the environment. `None` when email is not configured.
pub fn from_env() -> Option<Provider> {
    let lookup = |k: &str| std::env::var(k).ok().map(|v| v.trim().to_string()).filter(|v| !v.is_empty());
    match choose(lookup) {
        Ok(p) => p,
        Err(e) => {
            tracing::warn!("{e}; email is off");
            None
        }
    }
}

fn choose(var: impl Fn(&str) -> Option<String>) -> Result<Option<Provider>, String> {
    let resend = || {
        var("VAKA_RESEND_API_KEY").map(|api_key| Provider::Resend {
            api_key,
            api_url: var("VAKA_RESEND_API_URL").unwrap_or_else(|| "https://api.resend.com".into()).trim_end_matches('/').to_string(),
        })
    };
    let tem = || -> Result<Option<Provider>, String> {
        let Some(secret_key) = var("VAKA_TEM_SECRET_KEY") else { return Ok(None) };
        let Some(project_id) = var("VAKA_TEM_PROJECT_ID") else {
            return Err("VAKA_TEM_SECRET_KEY is set but VAKA_TEM_PROJECT_ID is missing".into());
        };
        Ok(Some(Provider::Tem {
            secret_key,
            project_id,
            region: var("VAKA_TEM_REGION").unwrap_or_else(|| "fr-par".into()),
            api_url: var("VAKA_TEM_API_URL").unwrap_or_else(|| "https://api.scaleway.com".into()).trim_end_matches('/').to_string(),
        }))
    };
    let explicit = var("VAKA_EMAIL_PROVIDER").map(|p| p.to_lowercase().replace(['-', '_', ' '], ""));
    match explicit.as_deref() {
        None => match tem()? {
            Some(p) => Ok(Some(p)),
            None => Ok(resend()),
        },
        Some("tem" | "scaleway" | "scalewaytem") => match tem()? {
            Some(p) => Ok(Some(p)),
            None => Err("VAKA_EMAIL_PROVIDER=tem needs VAKA_TEM_SECRET_KEY and VAKA_TEM_PROJECT_ID".into()),
        },
        Some("resend") => resend().map(Some).ok_or_else(|| "VAKA_EMAIL_PROVIDER=resend needs VAKA_RESEND_API_KEY".into()),
        Some(other) => Err(format!("VAKA_EMAIL_PROVIDER must be tem or resend (got {other})")),
    }
}

/// Split `Name <addr@example.com>` into the address and an optional display name.
pub fn parse_address(s: &str) -> (String, Option<String>) {
    let s = s.trim();
    if let (Some(open), true) = (s.rfind('<'), s.ends_with('>')) {
        let email = s[open + 1..s.len() - 1].trim().to_string();
        let name = s[..open].trim().trim_matches('"').trim();
        return (email, (!name.is_empty()).then(|| name.to_string()));
    }
    (s.to_string(), None)
}

/// Comma-separated recipients as a list.
fn recipients(to: &str) -> Vec<&str> {
    to.split(',').map(str::trim).filter(|s| !s.is_empty()).collect()
}

/// The URL, auth header and JSON body for one send.
fn request(p: &Provider, from: &str, to: &[&str], subject: &str, text: &str, html: Option<&str>) -> (String, (&'static str, String), Value) {
    match p {
        Provider::Resend { api_key, api_url } => {
            let mut body = json!({"from": from, "to": to, "subject": subject, "text": text});
            if let Some(h) = html {
                body["html"] = json!(h);
            }
            (format!("{api_url}/emails"), ("Authorization", format!("Bearer {api_key}")), body)
        }
        Provider::Tem { secret_key, project_id, region, api_url } => {
            let (email, name) = parse_address(from);
            let mut body = json!({
                "from": {"email": email, "name": name},
                "to": to.iter().map(|t| { let (email, name) = parse_address(t); json!({"email": email, "name": name}) }).collect::<Vec<_>>(),
                "subject": subject,
                "text": text,
                "project_id": project_id,
            });
            if let Some(h) = html {
                body["html"] = json!(h);
            }
            (
                format!("{api_url}/transactional-email/v1alpha1/regions/{region}/emails"),
                ("X-Auth-Token", secret_key.clone()),
                body,
            )
        }
    }
}

/// Send a plain-text email (with an optional HTML part) to comma-separated recipients.
/// Returns a short delivery note such as `Scaleway TEM 200 OK`.
pub async fn send(state: &AppState, to: &str, subject: &str, text: &str, html: Option<&str>) -> anyhow::Result<String> {
    let Some(p) = &state.config.email else { anyhow::bail!(NOT_CONFIGURED) };
    let to = recipients(to);
    if to.is_empty() {
        anyhow::bail!("no email recipients");
    }
    let (url, (header, value), body) = request(p, &state.config.email_from, &to, subject, text, html);
    let resp = state
        .http
        .post(url)
        .header(header, value)
        .json(&body)
        .timeout(Duration::from_secs(15))
        .send()
        .await?;
    let status = resp.status();
    if !status.is_success() {
        let body = resp.text().await.unwrap_or_default();
        anyhow::bail!("{} returned {status}: {}", p.name(), crate::util::truncate(&body, 500));
    }
    Ok(format!("{} {status}", p.name()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    fn env(pairs: &[(&str, &str)]) -> impl Fn(&str) -> Option<String> {
        let m: HashMap<String, String> = pairs.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect();
        move |k| m.get(k).cloned()
    }

    #[test]
    fn picks_tem_over_resend_unless_told() {
        let both = [("VAKA_RESEND_API_KEY", "re_1"), ("VAKA_TEM_SECRET_KEY", "s"), ("VAKA_TEM_PROJECT_ID", "p")];
        assert!(matches!(choose(env(&both)), Ok(Some(Provider::Tem { .. }))));
        let mut forced = both.to_vec();
        forced.push(("VAKA_EMAIL_PROVIDER", "Resend"));
        assert!(matches!(choose(env(&forced)), Ok(Some(Provider::Resend { .. }))));
        assert!(matches!(choose(env(&[("VAKA_RESEND_API_KEY", "re_1")])), Ok(Some(Provider::Resend { .. }))));
        assert_eq!(choose(env(&[])), Ok(None));
    }

    #[test]
    fn tem_defaults_and_errors() {
        let p = choose(env(&[("VAKA_TEM_SECRET_KEY", "s"), ("VAKA_TEM_PROJECT_ID", "p")])).unwrap().unwrap();
        assert_eq!(
            p,
            Provider::Tem { secret_key: "s".into(), project_id: "p".into(), region: "fr-par".into(), api_url: "https://api.scaleway.com".into() }
        );
        assert!(choose(env(&[("VAKA_TEM_SECRET_KEY", "s")])).is_err());
        assert!(choose(env(&[("VAKA_EMAIL_PROVIDER", "tem"), ("VAKA_RESEND_API_KEY", "re")])).is_err());
        assert!(choose(env(&[("VAKA_EMAIL_PROVIDER", "smtp")])).is_err());
    }

    #[test]
    fn parses_addresses() {
        assert_eq!(parse_address("Vaka <noreply@example.com>"), ("noreply@example.com".into(), Some("Vaka".into())));
        assert_eq!(parse_address("\"Vaka Alerts\" <a@b.se>"), ("a@b.se".into(), Some("Vaka Alerts".into())));
        assert_eq!(parse_address(" a@b.se "), ("a@b.se".into(), None));
        assert_eq!(parse_address("<a@b.se>"), ("a@b.se".into(), None));
    }

    #[test]
    fn builds_tem_request() {
        let p = Provider::Tem { secret_key: "s".into(), project_id: "p".into(), region: "fr-par".into(), api_url: "https://api.scaleway.com".into() };
        let (url, header, body) = request(&p, "Vaka <noreply@x.se>", &recipients("a@x.se, b@x.se"), "Hi", "text", Some("<b>t</b>"));
        assert_eq!(url, "https://api.scaleway.com/transactional-email/v1alpha1/regions/fr-par/emails");
        assert_eq!(header, ("X-Auth-Token", "s".to_string()));
        assert_eq!(body["from"], json!({"email": "noreply@x.se", "name": "Vaka"}));
        assert_eq!(body["to"], json!([{"email": "a@x.se", "name": null}, {"email": "b@x.se", "name": null}]));
        assert_eq!(body["project_id"], "p");
        assert_eq!(body["html"], "<b>t</b>");
    }

    #[test]
    fn builds_resend_request() {
        let p = Provider::Resend { api_key: "re".into(), api_url: "https://api.resend.com".into() };
        let (url, header, body) = request(&p, "Vaka <noreply@x.se>", &["a@x.se"], "Hi", "text", None);
        assert_eq!(url, "https://api.resend.com/emails");
        assert_eq!(header, ("Authorization", "Bearer re".to_string()));
        assert_eq!(body["from"], "Vaka <noreply@x.se>");
        assert_eq!(body["to"], json!(["a@x.se"]));
        assert!(body.get("html").is_none());
    }
}
