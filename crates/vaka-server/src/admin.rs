//! Minimal server-rendered admin UI: login, projects and keys, users and
//! roles, API tokens, alert rules. Everything else is meant for the API/MCP.

use crate::auth::{self, Principal, Role};
use crate::db::RowExt;
use crate::query;
use crate::state::AppState;
use crate::util::{iso_time, now_ms, sha256_hex};
use axum::extract::{Form, Path, State};
use axum::http::{header, HeaderMap, StatusCode};
use axum::response::{IntoResponse, Redirect, Response};
use axum::routing::{get, post};
use axum::Router;
use maud::{html, Markup, PreEscaped, DOCTYPE};
use serde::Deserialize;
use std::collections::HashMap;

pub fn router() -> Router<AppState> {
    Router::new()
        .route("/", get(|| async { Redirect::to("/ui") }))
        .route("/ui", get(dashboard))
        .route("/ui/login", get(login_page).post(login))
        .route("/ui/login/code", get(code_page).post(request_code))
        .route("/ui/login/verify", post(verify_code))
        .route("/ui/logout", post(logout))
        .route("/ui/invite/{token}", get(invite_page).post(accept_invite))
        .route("/ui/account", get(account_page).post(change_password))
        .route("/ui/projects", post(create_project))
        .route("/ui/projects/{slug}", get(project_page).post(update_project))
        .route("/ui/projects/{slug}/keys", post(project_keys))
        .route("/ui/projects/{slug}/delete", get(delete_project_page).post(delete_project))
        .route("/ui/projects/{slug}/issues/{id}", get(issue_page).post(issue_action))
        .route("/ui/projects/{slug}/feedback", get(feedback_page))
        .route("/ui/projects/{slug}/monitors", get(monitors_page))
        .route("/ui/projects/{slug}/monitors/{monitor}", get(monitor_page).post(monitor_action))
        .route("/ui/projects/{slug}/feedback/{id}", get(feedback_detail).post(feedback_action))
        .route("/ui/tokens", get(tokens_page).post(tokens_action))
        .route("/ui/users", get(users_page).post(users_action))
        .route("/ui/alerts", get(alerts_page).post(alerts_action))
        .route("/favicon.svg", get(|| icon("image/svg+xml", include_bytes!("../assets/favicon.svg"))))
        .route("/favicon.ico", get(|| icon("image/x-icon", include_bytes!("../assets/favicon.ico"))))
        .route("/ui/assets/nunito.woff2", get(font))
        .route("/apple-touch-icon.png", get(|| icon("image/png", include_bytes!("../assets/apple-touch-icon.png"))))
}

/// Admin UI icon: the Vaka eye on a dark tile with an amber badge, so it is
/// told apart from the public docs site (vaka.hellsoft.se) in a tab bar.
async fn icon(content_type: &'static str, body: &'static [u8]) -> Response {
    (
        [(header::CONTENT_TYPE, content_type), (header::CACHE_CONTROL, "public, max-age=86400")],
        body,
    )
        .into_response()
}

/// Nunito (variable, latin subset, SIL OFL 1.1; see assets/OFL-Nunito.txt),
/// the typeface of the Honey design language shared with Ting.
async fn font() -> Response {
    (
        [(header::CONTENT_TYPE, "font/woff2"), (header::CACHE_CONTROL, "public, max-age=31536000, immutable")],
        &include_bytes!("../assets/nunito-latin-wght-normal.woff2")[..],
    )
        .into_response()
}

/// "Honey" design language (from Ting, docs/DESIGN.md there): warm cream and
/// brown surfaces, one amber accent, floating rounded panels, Nunito.
const CSS: &str = r#"
@font-face{font-family:'Nunito Variable';font-style:normal;font-display:swap;font-weight:200 1000;src:url(/ui/assets/nunito.woff2) format('woff2-variations')}
:root{--canvas:light-dark(#f5eee1,#16120e);--surface:light-dark(#fffcf6,#251f18);--surface-2:light-dark(#f2e8d6,#30281f);--surface-3:light-dark(#eadcc4,#3b3127);
--line:light-dark(#e8dac3,#3a3027);--fg:light-dark(#3b2a2f,#f6ece0);--muted:light-dark(#76615a,#b5a492);--accent:light-dark(#e09a2d,#f2a93b);--accent-fg:#2a1a08;
--accent-ink:light-dark(#995a05,#f5b656);--accent-soft:light-dark(#fbe7c2,#47331a);--focus:light-dark(#b8700e,#f2a93b);--danger:light-dark(#c2412d,#ff8a70);
--danger-fill:light-dark(#c2381c,#c8432a);--alert-soft:light-dark(#fbe1da,#4a2219);--ok:light-dark(#357a4e,#7fd09a);
--shadow-a:light-dark(rgb(110 70 20/.26),rgb(0 0 0/.55));--shadow-b:light-dark(rgb(110 70 20/.1),rgb(0 0 0/.35));
--shadow:0 10px 30px -14px var(--shadow-a),0 2px 6px -2px var(--shadow-b);--shadow-float:0 18px 40px -12px var(--shadow-a),0 4px 10px -4px var(--shadow-b);
--r-panel:20px;--r-card:16px;--r-control:12px;--r-pill:999px;--gap:10px;--side-w:240px;--rail-w:72px;
--dur-1:140ms;--dur-2:240ms;--dur-3:380ms;--ease-spring:cubic-bezier(.34,1.56,.64,1);--move:1;
--font:'Nunito Variable','Nunito',system-ui,-apple-system,'Segoe UI',Roboto,sans-serif;--mono:ui-monospace,'SF Mono','Cascadia Mono','JetBrains Mono',Menlo,Consolas,monospace;
color-scheme:light dark;font:15px/1.5 var(--font);color:var(--fg);background:var(--canvas)}
@media (prefers-reduced-motion:reduce){:root{--dur-2:140ms;--dur-3:140ms;--ease-spring:ease-out;--move:0}}
*{box-sizing:border-box}html,body{margin:0;min-height:100%}body{background:var(--canvas)}
a{color:var(--accent-ink)}h1{font-size:1.35rem;font-weight:800;margin:0 0 .6rem}h2{font-size:1.1rem;font-weight:800;margin:1.6rem 0 .6rem}h3{font-weight:800}
.shell{min-height:100vh;display:flex;gap:var(--gap);padding:var(--gap)}
.side,.panel{background:var(--surface);border-radius:var(--r-panel);box-shadow:var(--shadow)}
.side{flex:none;width:var(--side-w);position:sticky;top:var(--gap);height:calc(100vh - 2*var(--gap));display:flex;flex-direction:column;gap:1rem;padding:.9rem .7rem;overflow:hidden}
.brand{display:flex;align-items:center;gap:.55rem;padding:.2rem .4rem;font-size:1.15rem;font-weight:800;white-space:nowrap;color:var(--fg);text-decoration:none}
.side nav{display:flex;flex-direction:column;gap:.15rem}
.nav{display:flex;align-items:center;gap:.7rem;border-radius:var(--r-control);padding:.55rem .7rem;color:var(--muted);font-weight:700;text-decoration:none;white-space:nowrap;transition:background var(--dur-1) ease,color var(--dur-1) ease}
.nav:hover{background:color-mix(in srgb,var(--surface-2) 60%,transparent);color:var(--fg)}
.nav[aria-current=page]{background:var(--accent-soft);color:var(--accent-ink)}
.nav svg,.me svg{flex:none;width:18px;height:18px}
.foot{margin-top:auto;display:grid;gap:.6rem}
.me{display:flex;align-items:center;gap:.55rem;padding:.3rem .2rem 0 .3rem;min-width:0}
.avatar{flex:none;display:grid;place-items:center;width:2rem;height:2rem;border-radius:40%;background:var(--accent-soft);color:var(--accent-ink);font-weight:800;text-decoration:none;transition:border-radius var(--dur-3) var(--ease-spring)}
.avatar:hover{border-radius:50%}
.email{flex:1;min-width:0;overflow:hidden;text-overflow:ellipsis;white-space:nowrap;font-size:.88rem;font-weight:700;color:var(--fg);text-decoration:none}
.panel{flex:1;min-width:0}
main{max-width:1100px;margin:0 auto;padding:1.6rem 1.8rem 2.4rem;animation:rise var(--dur-3) var(--ease-spring)}
.solo{min-height:100vh;padding:var(--gap)}.solo main{max-width:480px;padding-top:8vh}.solo .brand{justify-content:center;margin-bottom:.6rem}
@media (max-width:1099px) and (min-width:761px){.side{width:var(--rail-w);align-items:center;padding-inline:.5rem}.side .label{display:none}.brand{padding:.2rem 0}.nav{justify-content:center;padding:.65rem}.me{flex-direction:column;padding:0}}
@media (max-width:760px){.shell{flex-direction:column;padding:0;gap:0}.side,.panel{border-radius:0;box-shadow:none}
.side{position:sticky;top:0;z-index:1;width:auto;height:auto;flex-direction:row;align-items:center;gap:.4rem;padding:.5rem .6rem;box-shadow:var(--shadow);overflow-x:auto}
.side .label{display:none}.brand{padding:0}.side nav{flex-direction:row;flex:1}.nav{padding:.55rem}.foot{margin:0;display:flex}.me{padding:0}main{padding:1.1rem 1rem 2rem}}
.card{background:var(--surface);border-radius:var(--r-card);box-shadow:var(--shadow);padding:1rem 1.1rem;margin:12px 0;overflow-x:auto}
.panel .card{background:var(--surface);box-shadow:none;border:1.5px solid var(--line)}
table{width:100%;border-collapse:separate;border-spacing:0;font-size:.92rem}
th{text-align:left;padding:.5rem .7rem;font-size:11.5px;font-weight:800;text-transform:uppercase;letter-spacing:.06em;color:var(--muted)}
td{text-align:left;padding:.6rem .7rem;vertical-align:middle;border-top:1px solid var(--line);transition:background var(--dur-1) ease}
tbody tr:first-child td,table tr:first-child td{border-top:0}
tr:hover td{background:var(--surface-2)}tr:hover td:first-child{border-radius:var(--r-control) 0 0 var(--r-control)}tr:hover td:last-child{border-radius:0 var(--r-control) var(--r-control) 0}
button,input,select,textarea{font:inherit;color:inherit}
input,select,textarea{background:var(--surface-2);border:1.5px solid transparent;border-radius:var(--r-control);padding:.5rem .8rem;transition:border-color var(--dur-1) ease,background var(--dur-1) ease,box-shadow var(--dur-2) ease}
input[type=checkbox],input[type=radio]{accent-color:var(--accent);padding:0}
input:focus,select:focus,textarea:focus{background:var(--surface);border-color:var(--focus);outline:none;box-shadow:0 0 0 3px color-mix(in srgb,var(--accent) 30%,transparent)}
button{cursor:pointer;border:0;border-radius:var(--r-pill);padding:.45rem 1rem;font-weight:700;background:var(--accent);color:var(--accent-fg);display:inline-flex;align-items:center;justify-content:center;gap:.4rem;
transition:background var(--dur-1) ease,color var(--dur-1) ease,border-radius var(--dur-3) var(--ease-spring),transform var(--dur-3) var(--ease-spring)}
button:hover{background:color-mix(in srgb,var(--accent) 88%,var(--fg))}
button:active{transform:scale(calc(1 - .04*var(--move)));border-radius:14px}
button.ghost{background:var(--surface-2);color:var(--fg)}button.ghost:hover{background:var(--surface-3)}
button.danger{background:var(--danger-fill);color:#fff}button.danger:hover{background:color-mix(in srgb,var(--danger-fill) 88%,#000)}
button.icon{background:none;color:var(--muted);padding:.4rem;border-radius:var(--r-control)}button.icon:hover{background:var(--surface-2);color:var(--fg)}
button:focus-visible,a:focus-visible{outline:3px solid var(--focus);outline-offset:2px}
form.inline{display:inline}.row{display:flex;gap:8px;flex-wrap:wrap;align-items:center}
code,pre{font:.9em var(--mono)}code{background:var(--surface-2);border-radius:6px;padding:.05em .35em}pre code{background:none;padding:0}
pre{background:var(--surface-2);padding:12px 14px;border-radius:var(--r-control);overflow:auto;white-space:pre-wrap}
.muted{color:var(--muted)}.err{color:var(--danger)}
.flash{padding:.7rem 1rem;border-radius:var(--r-card);background:var(--accent-soft);color:var(--accent-ink);font-weight:700;margin:0 0 12px;animation:rise var(--dur-3) var(--ease-spring)}
.flash.err{background:var(--alert-soft);color:var(--danger)}
.badge{display:inline-flex;align-items:center;gap:.35rem;font-size:.78rem;font-weight:800;border-radius:var(--r-pill);padding:.1rem .6rem;background:var(--surface-2);color:var(--muted);white-space:nowrap}
.st-up,.s-positive{background:color-mix(in srgb,var(--ok) 14%,var(--surface));color:var(--ok)}
.st-down,.s-negative{background:var(--alert-soft);color:var(--danger)}
.st-up::before,.st-down::before{content:'';width:.45rem;height:.45rem;border-radius:var(--r-pill);background:currentColor}
.frame{padding:4px 0;border-bottom:1px dashed var(--line)}.frame.app{font-weight:700}
.thumb{width:72px;height:48px;object-fit:cover;border-radius:8px}.shot{max-width:100%;border-radius:var(--r-control);margin:8px 0;box-shadow:var(--shadow)}
.strip{display:inline-flex;gap:2px;vertical-align:middle}.strip i{display:inline-block;width:5px;height:14px;border-radius:3px;background:var(--surface-3)}.strip i.ok{background:var(--ok)}.strip i.bad{background:var(--danger)}
.msg{white-space:pre-wrap}
.btn{display:inline-flex;align-items:center;justify-content:center;border-radius:var(--r-pill);padding:.45rem 1rem;font-weight:700;background:var(--surface-2);color:var(--fg);text-decoration:none;transition:background var(--dur-1) ease}.btn:hover{background:var(--surface-3)}
.panel .card.danger-zone{border-color:color-mix(in srgb,var(--danger) 45%,var(--line))}.danger-zone h3{margin:0 0 .2rem;color:var(--danger)}.danger-zone p{margin:0}.danger-zone button{flex:none;white-space:nowrap}
.split{justify-content:space-between;flex-wrap:nowrap}@media (max-width:760px){.split{flex-wrap:wrap}}
.steps{font-size:11.5px;font-weight:800;text-transform:uppercase;letter-spacing:.06em;color:var(--danger);margin:0 0 .3rem}
.stats{display:grid;grid-template-columns:repeat(auto-fill,minmax(150px,1fr));gap:8px;margin:.6rem 0 1rem}.stat{background:var(--surface-2);border-radius:var(--r-control);padding:.55rem .8rem}
.stat b{display:block;font-size:1.15rem;font-weight:800}.stat span{color:var(--muted);font-size:.85rem}
.confirm-input{width:100%;max-width:360px;font-family:var(--mono)}
@keyframes rise{from{opacity:0;transform:translateY(calc(12px*var(--move))) scale(calc(1 - .03*var(--move)))}}
"#;

fn page(title: &str, user: Option<&Principal>, flash: Option<&str>, body: Markup) -> Response {
    let m = html! {
        (DOCTYPE)
        html lang="en" {
            head {
                meta charset="utf-8";
                meta name="viewport" content="width=device-width, initial-scale=1";
                title { (title) " · Vaka" }
                meta name="theme-color" content="#f5eee1" media="(prefers-color-scheme: light)";
                meta name="theme-color" content="#16120e" media="(prefers-color-scheme: dark)";
                link rel="icon" href="/favicon.ico" sizes="32x32";
                link rel="icon" href="/favicon.svg" type="image/svg+xml";
                link rel="apple-touch-icon" href="/apple-touch-icon.png";
                link rel="preload" href="/ui/assets/nunito.woff2" as="font" type="font/woff2" crossorigin;
                style { (PreEscaped(CSS)) }
            }
            body {
                @if let Some(Principal::User { email, role, .. }) = user {
                    div.shell {
                        aside.side {
                            a.brand href="/ui" { img src="/favicon.svg" alt="" width="28" height="28"; span.label { "Vaka" } }
                            nav aria-label="Sections" {
                                a.nav href="/ui" title="Projects" aria-current=[nav_current(title, "Projects")] { (icon_svg(ICON_PROJECTS)) span.label { "Projects" } }
                                a.nav href="/ui/alerts" title="Alerts" aria-current=[nav_current(title, "Alerts")] { (icon_svg(ICON_ALERTS)) span.label { "Alerts" } }
                                @if *role >= Role::Admin {
                                    a.nav href="/ui/tokens" title="API tokens" aria-current=[nav_current(title, "API tokens")] { (icon_svg(ICON_TOKENS)) span.label { "API tokens" } }
                                    a.nav href="/ui/users" title="Users" aria-current=[nav_current(title, "Users")] { (icon_svg(ICON_USERS)) span.label { "Users" } }
                                }
                                a.nav href="/docs/" title="Docs" { (icon_svg(ICON_DOCS)) span.label { "Docs" } }
                            }
                            div.foot {
                                div.me {
                                    a.avatar href="/ui/account" title="Account" { (email.chars().next().unwrap_or('?').to_uppercase().to_string()) }
                                    a.email.label href="/ui/account" title=(email) { (email) }
                                    form.inline method="post" action="/ui/logout" {
                                        button.icon type="submit" title="Log out" aria-label="Log out" { (icon_svg(ICON_LOGOUT)) }
                                    }
                                }
                            }
                        }
                        div.panel { main { (notices(flash)) (body) } }
                    }
                } @else {
                    div.solo {
                        main {
                            a.brand href="/ui" { img src="/favicon.svg" alt="" width="30" height="30"; "Vaka" }
                            (notices(flash))
                            (body)
                        }
                    }
                }
            }
        }
    };
    m.into_response()
}

/// The sidebar section a page belongs to, from its title: the admin pages
/// have fixed titles and everything else is a project page.
fn nav_current(title: &str, section: &str) -> Option<&'static str> {
    let current = match title {
        "Alerts" | "API tokens" | "Users" | "Account" => title,
        _ => "Projects",
    };
    (current == section).then_some("page")
}

fn notices(flash: Option<&str>) -> Markup {
    html! {
        @if crate::readonly::requested() {
            div.flash.err { (crate::readonly::MESSAGE) "." }
        }
        @if let Some(f) = flash {
            @if let Some(e) = f.strip_prefix("error:") { div.flash.err { (e) } } @else { div.flash { (f) } }
        }
    }
}

// Lucide icons (ISC license, https://lucide.dev): folder, bell, key-round, users, book-open, log-out.
const ICON_PROJECTS: &str = r#"<path d="M20 20a2 2 0 0 0 2-2V8a2 2 0 0 0-2-2h-7.9a2 2 0 0 1-1.69-.9L9.6 3.9A2 2 0 0 0 7.93 3H4a2 2 0 0 0-2 2v13a2 2 0 0 0 2 2Z"/>"#;
const ICON_ALERTS: &str = r#"<path d="M10.268 21a2 2 0 0 0 3.464 0"/><path d="M3.262 15.326A1 1 0 0 0 4 17h16a1 1 0 0 0 .74-1.673C19.41 13.956 18 12.499 18 8A6 6 0 0 0 6 8c0 4.499-1.411 5.956-2.738 7.326"/>"#;
const ICON_TOKENS: &str = r#"<path d="M2.586 17.414A2 2 0 0 0 2 18.828V21a1 1 0 0 0 1 1h3a1 1 0 0 0 1-1v-1a1 1 0 0 1 1-1h1a1 1 0 0 0 1-1v-1a1 1 0 0 1 1-1h.172a2 2 0 0 0 1.414-.586l.814-.814a6.5 6.5 0 1 0-4-4z"/><circle cx="16.5" cy="7.5" r=".5" fill="currentColor"/>"#;
const ICON_USERS: &str = r#"<path d="M16 21v-2a4 4 0 0 0-4-4H6a4 4 0 0 0-4 4v2"/><circle cx="9" cy="7" r="4"/><path d="M22 21v-2a4 4 0 0 0-3-3.87"/><path d="M16 3.13a4 4 0 0 1 0 7.75"/>"#;
const ICON_DOCS: &str = r#"<path d="M12 7v14"/><path d="M3 18a1 1 0 0 1-1-1V4a1 1 0 0 1 1-1h5a4 4 0 0 1 4 4 4 4 0 0 1 4-4h5a1 1 0 0 1 1 1v13a1 1 0 0 1-1 1h-6a3 3 0 0 0-3 3 3 3 0 0 0-3-3z"/>"#;
const ICON_LOGOUT: &str = r#"<path d="m16 17 5-5-5-5"/><path d="M21 12H9"/><path d="M9 21H5a2 2 0 0 1-2-2V5a2 2 0 0 1 2-2h4"/>"#;

fn icon_svg(paths: &str) -> Markup {
    PreEscaped(format!(r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true">{paths}</svg>"#))
}

async fn ui_user(state: &AppState, headers: &HeaderMap) -> Option<Principal> {
    let cookie = headers
        .get_all(header::COOKIE)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .flat_map(|v| v.split(';'))
        .filter_map(|kv| kv.trim().split_once('='))
        .find(|(k, _)| *k == auth::SESSION_COOKIE)
        .map(|(_, v)| v.to_string())?;
    auth::principal_from_session(state, &cookie).await.ok().flatten()
}

fn same_origin(state: &AppState, headers: &HeaderMap) -> bool {
    auth::same_origin(state, headers)
}

macro_rules! require_user {
    ($state:expr, $headers:expr) => {
        match ui_user(&$state, &$headers).await {
            Some(u) => u,
            None => return Redirect::to("/ui/login").into_response(),
        }
    };
}

fn back(to: &str, msg: &str) -> Response {
    let sep = if to.contains('?') { '&' } else { '?' };
    Redirect::to(&format!("{to}{sep}flash={}", url::form_urlencoded::byte_serialize(msg.as_bytes()).collect::<String>())).into_response()
}

fn flash_of(q: &HashMap<String, String>) -> Option<String> {
    q.get("flash").cloned()
}

type Q = axum::extract::Query<HashMap<String, String>>;

async fn login_page(State(s): State<AppState>, axum::extract::Query(q): Q) -> Response {
    let no_users = sqlx::query("SELECT COUNT(*) AS n FROM users").fetch_one(&s.db).await.map(|r| r.i("n") == 0).unwrap_or(false);
    let (email_login, password_login) = (s.config.email_login(), s.config.password_login_enabled());
    page("Log in", None, flash_of(&q).as_deref(), html! {
        div.card style="max-width:380px;margin:60px auto" {
            h1 { "Log in to Vaka" }
            @if no_users {
                p.flash.err { "No users yet. Set VAKA_ADMIN_EMAIL and VAKA_ADMIN_PASSWORD and restart Vaka to create the first owner." }
            }
            @if email_login {
                form method="post" action="/ui/login/code" {
                    p { input type="email" name="email" placeholder="Email" required autofocus autocomplete="email" style="width:100%"; }
                    button type="submit" { "Email me a sign-in code" }
                }
            }
            @if email_login && password_login {
                p.muted style="margin:20px 0 8px" { "Or use your password" }
            }
            @if password_login {
                form method="post" action="/ui/login" {
                    p { input type="email" name="email" placeholder="Email" required autofocus[!email_login] autocomplete="username" style="width:100%"; }
                    p { input type="password" name="password" placeholder="Password" required autocomplete="current-password" style="width:100%"; }
                    @if email_login { button.ghost type="submit" { "Log in with password" } } @else { button type="submit" { "Log in" } }
                }
            }
        }
    })
}

#[derive(Deserialize)]
struct LoginForm {
    email: String,
    password: String,
}

/// Per-address and per-account limits for login, email codes and password changes
/// (15-minute windows).
const LOGIN_PER_IP: u32 = 30;
const LOGIN_FAILURES_PER_ACCOUNT: u32 = 10;
const CODE_REQUESTS_PER_IP: u32 = 10;
const TOO_MANY: &str = "error:Too many attempts. Wait 15 minutes and try again.";

fn client_key(s: &AppState, headers: &HeaderMap, peer: std::net::SocketAddr) -> String {
    crate::ingest::client_ip(headers, peer, &s.config.trusted_proxies)
        .map(crate::ratelimit::ip_key)
        .unwrap_or_default()
}

/// Counts an attempt from this address; false when the address is over its limit.
fn ip_attempt(prefix: &str, ip: &str, limit: u32) -> bool {
    crate::ratelimit::LOGIN.take(&format!("{prefix}|ip|{ip}"), limit, now_ms())
}

fn account_locked(prefix: &str, email: &str) -> bool {
    crate::ratelimit::LOGIN.count(&format!("{prefix}|acct|{email}"), now_ms())
        >= LOGIN_FAILURES_PER_ACCOUNT
}

fn account_failed(prefix: &str, email: &str) {
    crate::ratelimit::LOGIN.hit(&format!("{prefix}|acct|{email}"), now_ms());
}

async fn login(
    State(s): State<AppState>,
    axum::extract::ConnectInfo(peer): axum::extract::ConnectInfo<std::net::SocketAddr>,
    headers: HeaderMap,
    Form(f): Form<LoginForm>,
) -> Response {
    if !s.config.password_login_enabled() {
        return back(
            "/ui/login",
            "error:Password login is turned off; use an email code",
        );
    }
    if !same_origin(&s, &headers) {
        return StatusCode::FORBIDDEN.into_response();
    }
    let email = f.email.trim().to_lowercase();
    if !ip_attempt("login", &client_key(&s, &headers, peer), LOGIN_PER_IP)
        || account_locked("login", &email)
    {
        return back("/ui/login", TOO_MANY);
    }
    let row = sqlx::query("SELECT id, password_hash, disabled FROM users WHERE email = $1")
        .bind(&email)
        .fetch_optional(&s.db)
        .await
        .ok()
        .flatten();
    let ok = match &row {
        Some(r) if r.i("disabled") == 0 => {
            auth::verify_password_async(&f.password, &r.s("password_hash")).await
        }
        _ => false,
    };
    let Some(row) = row.filter(|_| ok) else {
        account_failed("login", &email);
        tokio::time::sleep(std::time::Duration::from_millis(400)).await;
        return back("/ui/login", "error:Wrong email or password");
    };
    start_session(&s, &row.s("id")).await
}

async fn start_session(s: &AppState, user_id: &str) -> Response {
    let Ok(token) = auth::create_session(s, user_id).await else {
        return back("/ui/login", "error:Could not create session");
    };
    ([(header::SET_COOKIE, auth::session_cookie(s, &token, 30 * 86400))], Redirect::to("/ui")).into_response()
}

#[derive(Deserialize)]
struct CodeRequestForm {
    email: String,
}

fn code_page_url(email: &str, msg: &str) -> String {
    let enc = |v: &str| url::form_urlencoded::byte_serialize(v.as_bytes()).collect::<String>();
    format!("/ui/login/code?email={}&flash={}", enc(email), enc(msg))
}

async fn request_code(
    State(s): State<AppState>,
    axum::extract::ConnectInfo(peer): axum::extract::ConnectInfo<std::net::SocketAddr>,
    headers: HeaderMap,
    Form(f): Form<CodeRequestForm>,
) -> Response {
    if !s.config.email_login() {
        return back(
            "/ui/login",
            "error:Email codes are not available on this server",
        );
    }
    if !same_origin(&s, &headers) {
        return StatusCode::FORBIDDEN.into_response();
    }
    if !ip_attempt(
        "code-request",
        &client_key(&s, &headers, peer),
        CODE_REQUESTS_PER_IP,
    ) {
        return back("/ui/login", TOO_MANY);
    }
    let email = f.email.trim().to_lowercase();
    if email.is_empty() {
        return back("/ui/login", "error:Enter your email address");
    }
    // Same message whether or not the account exists, or a code was sent moments ago,
    // so this form can't be used to find out which addresses have accounts.
    let msg = match crate::otp::request_code(&s, &email).await {
        crate::otp::RequestOutcome::Sent | crate::otp::RequestOutcome::TooSoon => {
            "If that address has an account, we've emailed it a 6-digit code. It's valid for 10 minutes, and you can ask for a new one once a minute."
        }
        crate::otp::RequestOutcome::SendFailed => "error:Could not send the email. Try again in a minute.",
    };
    Redirect::to(&code_page_url(&email, msg)).into_response()
}

async fn code_page(State(s): State<AppState>, axum::extract::Query(q): Q) -> Response {
    let Some(email) = q.get("email").filter(|e| !e.trim().is_empty()) else { return Redirect::to("/ui/login").into_response() };
    if !s.config.email_login() {
        return Redirect::to("/ui/login").into_response();
    }
    page("Enter code", None, flash_of(&q).as_deref(), html! {
        div.card style="max-width:380px;margin:60px auto" {
            h1 { "Check your email" }
            p.muted { "Enter the code sent to " strong { (email) } "." }
            form method="post" action="/ui/login/verify" {
                input type="hidden" name="email" value=(email);
                p { input name="code" placeholder="123456" required autofocus inputmode="numeric" autocomplete="one-time-code" pattern="[0-9 -]{6,9}" maxlength="9" style="width:100%;font-size:20px;letter-spacing:4px"; }
                button type="submit" { "Log in" }
            }
            form method="post" action="/ui/login/code" style="margin-top:12px" {
                input type="hidden" name="email" value=(email);
                button.ghost type="submit" { "Send a new code" }
                " " a href="/ui/login" { "Back" }
            }
        }
    })
}

#[derive(Deserialize)]
struct VerifyForm {
    email: String,
    code: String,
}

async fn verify_code(
    State(s): State<AppState>,
    axum::extract::ConnectInfo(peer): axum::extract::ConnectInfo<std::net::SocketAddr>,
    headers: HeaderMap,
    Form(f): Form<VerifyForm>,
) -> Response {
    if !s.config.email_login() {
        return back(
            "/ui/login",
            "error:Email codes are not available on this server",
        );
    }
    if !same_origin(&s, &headers) {
        return StatusCode::FORBIDDEN.into_response();
    }
    let email = f.email.trim().to_lowercase();
    // Codes allow 5 guesses each; this caps guesses across codes, so requesting a new code
    // every minute doesn't give an attacker unlimited tries.
    if !ip_attempt("code", &client_key(&s, &headers, peer), LOGIN_PER_IP)
        || account_locked("code", &email)
    {
        return Redirect::to(&code_page_url(&email, TOO_MANY)).into_response();
    }
    match crate::otp::verify_code(&s, &email, &f.code).await {
        Some(user_id) => start_session(&s, &user_id).await,
        None => {
            account_failed("code", &email);
            tokio::time::sleep(std::time::Duration::from_millis(400)).await;
            Redirect::to(&code_page_url(
                &email,
                "error:That code is wrong or has expired. After 5 wrong tries you need a new code.",
            ))
            .into_response()
        }
    }
}

async fn logout(State(s): State<AppState>, headers: HeaderMap) -> Response {
    if !same_origin(&s, &headers) {
        return StatusCode::FORBIDDEN.into_response();
    }
    if let Some(c) = headers
        .get_all(header::COOKIE)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .flat_map(|v| v.split(';'))
        .filter_map(|kv| kv.trim().split_once('='))
        .find(|(k, _)| *k == auth::SESSION_COOKIE)
    {
        let _ = sqlx::query("DELETE FROM web_sessions WHERE token_hash = $1")
            .bind(sha256_hex(c.1))
            .execute(&s.db)
            .await;
    }
    (
        [(header::SET_COOKIE, auth::session_cookie(&s, "", 0))],
        Redirect::to("/ui/login"),
    )
        .into_response()
}

async fn dashboard(State(s): State<AppState>, headers: HeaderMap, axum::extract::Query(q): Q) -> Response {
    let user = require_user!(s, headers);
    let projects = crate::projects::list(&s).await.unwrap_or_default();
    let mut counts = HashMap::new();
    for p in &projects {
        let n = sqlx::query("SELECT COUNT(*) AS n FROM issues WHERE project_id = $1 AND status = 'open'")
            .bind(&p.id)
            .fetch_one(&s.db)
            .await
            .map(|r| r.i("n"))
            .unwrap_or(0);
        counts.insert(p.id.clone(), n);
    }
    page("Projects", Some(&user), flash_of(&q).as_deref(), html! {
        h1 { "Projects" }
        @if projects.is_empty() {
            p.muted { "No projects yet. Create one below, or let a coding agent do it over MCP with the create_project tool." }
        } @else {
            div.card { table {
                tr { th { "Name" } th { "Slug" } th { "Platform" } th { "Open issues" } th { "Retention" } }
                @for p in &projects {
                    tr {
                        td { a href=(format!("/ui/projects/{}", p.slug)) { (p.name) } }
                        td { code { (p.slug) } }
                        td { (p.platform) }
                        td { (counts.get(&p.id).copied().unwrap_or(0)) }
                        td { (p.retention_days) " days" }
                    }
                }
            } }
        }
        @if user.is_admin() {
            h2 { "New project" }
            div.card { form.row method="post" action="/ui/projects" {
                input name="name" placeholder="Name" required;
                select name="platform" { @for pl in crate::api::PLATFORMS { option value=(pl) { (pl) } } }
                button type="submit" { "Create project" }
            } }
        }
        h2 { "Connect an agent" }
        div.card {
            p { "Agents use the MCP endpoint with an API token:" }
            pre { (format!("{{\n  \"mcpServers\": {{\n    \"vaka\": {{\n      \"type\": \"http\",\n      \"url\": \"{}/mcp\",\n      \"headers\": {{ \"Authorization\": \"Bearer <api token>\" }}\n    }}\n  }}\n}}", s.config.public_url)) }
            p.muted { "REST API: " code { (s.config.public_url) "/api/v1" } " · OpenAPI: " a href="/api/v1/openapi.json" { "/api/v1/openapi.json" } " · Agent docs: " a href="/llms.txt" { "/llms.txt" } }
        }
    })
}

#[derive(Deserialize)]
struct NewProject {
    name: String,
    platform: String,
}

async fn create_project(State(s): State<AppState>, headers: HeaderMap, Form(f): Form<NewProject>) -> Response {
    let user = require_user!(s, headers);
    if !same_origin(&s, &headers) {
        return StatusCode::FORBIDDEN.into_response();
    }
    match crate::api::create_project_inner(&s, &user, crate::api::CreateProject { name: f.name, platform: f.platform, slug: None }).await {
        Ok(v) => back(&format!("/ui/projects/{}", v["slug"].as_str().unwrap_or("")), "Project created. Install the SDK with the instructions below."),
        Err(e) => back("/ui", &format!("error:{}", e.1)),
    }
}

async fn project_page(State(s): State<AppState>, headers: HeaderMap, Path(slug): Path<String>, axum::extract::Query(q): Q) -> Response {
    let user = require_user!(s, headers);
    let Ok(Some(p)) = crate::projects::find(&s, &slug).await else { return back("/ui", "error:Project not found") };
    let keys = crate::projects::ingest_keys(&s, &p.id).await.unwrap_or_default();
    let issues = query::list_issues(&s, &user, query::IssueListParams { project: p.id.clone(), since: Some("7d".into()), limit: Some(20), ..Default::default() })
        .await
        .map(|v| v["issues"].as_array().cloned().unwrap_or_default())
        .unwrap_or_default();
    let install = crate::docs::install_markdown(&p.platform, &s.config.public_url, keys.first().map(|s| s.as_str()).unwrap_or(""), &p.slug);
    page(&p.name, Some(&user), flash_of(&q).as_deref(), html! {
        h1 { (p.name) " " span.badge { (p.platform) } }
        p { a href=(format!("/ui/projects/{}/feedback", p.slug)) { "User feedback →" } " · " a href=(format!("/ui/projects/{}/monitors", p.slug)) { "Monitors →" } }
        h2 { "Open issues (last 7 days)" }
        div.card {
            @if issues.is_empty() { p.muted { "No open issues. " } }
            @else { table {
                tr { th { "Issue" } th { "Events (7d)" } th { "Last seen" } th { "Release" } }
                @for i in &issues {
                    tr {
                        td { a href=(format!("/ui/projects/{}/issues/{}", p.slug, i["id"].as_str().unwrap_or(""))) { code { (i["short_id"].as_str().unwrap_or("")) } " " (i["title"].as_str().unwrap_or("")) } br; span.muted { (i["culprit"].as_str().unwrap_or("")) } }
                        td { (i["events_in_window"]) }
                        td.muted { (i["last_seen"].as_str().unwrap_or("")) }
                        td { (i["last_release"].as_str().unwrap_or("")) }
                    }
                }
            } }
        }
        h2 { "Ingest keys" }
        div.card {
            p.muted { "Ingest keys are write-only and safe to ship inside apps." }
            table { @for k in &keys { tr { td { code { (k) } } td { @if user.is_admin() { form.inline method="post" action=(format!("/ui/projects/{}/keys", p.slug)) { input type="hidden" name="revoke" value=(k); button.danger type="submit" { "Revoke" } } } } } } }
            @if user.is_admin() { form method="post" action=(format!("/ui/projects/{}/keys", p.slug)) { button.ghost type="submit" { "Create another key" } } }
        }
        @if user.is_admin() {
            h2 { "Settings" }
            div.card { form method="post" action=(format!("/ui/projects/{}", p.slug)) {
                p { label { "Name " input name="name" value=(p.name); } }
                p { label { "Platform " select name="platform" { @for pl in crate::api::PLATFORMS { option value=(pl) selected[*pl == p.platform] { (pl) } } } } }
                p { label { "Retention (days) " input type="number" min="1" max="3650" name="retention_days" value=(p.retention_days); } }
                p { label { input type="checkbox" name="scrub_enabled" value="1" checked[p.scrub_enabled]; " Scrub secrets and PII from error payloads" } }
                p { label { "Extra fields to scrub (comma-separated) " input name="scrub_fields" value=(p.scrub_fields) style="width:300px"; } }
                p { label { input type="checkbox" name="replay_enabled" value="1" checked[p.replay_enabled]; " Accept session replays (the SDK must also turn replay on; text and inputs are masked by default)" } }
                p { label { "Replay retention (days) " input type="number" min="1" max="365" name="replay_retention_days" value=(p.replay_retention_days); } }
                button type="submit" { "Save" }
            } }
        }
        @if let Some(md) = install {
            h2 { "Install" }
            div.card { pre { (md) } }
        }
        @if user.is_admin() {
            h2 { "Danger zone" }
            div.card.danger-zone { div.row.split {
                div {
                    h3 { "Delete this project" }
                    p.muted { "Permanently removes the project, its ingest keys and every error, event, session, replay, attachment and debug file stored for it." }
                }
                form method="get" action=(format!("/ui/projects/{}/delete", p.slug)) { button.danger type="submit" { "Delete project…" } }
            } }
        }
    })
}

fn fmt_count(n: u64) -> String {
    let s = n.to_string();
    let mut out = String::new();
    for (i, c) in s.chars().enumerate() {
        if i > 0 && (s.len() - i) % 3 == 0 {
            out.push(',');
        }
        out.push(c);
    }
    out
}

/// Deleting a project takes two confirmations: step 1 shows what will be lost and asks the
/// admin to continue; step 2 asks them to type the project's slug. The POST checks the slug.
async fn delete_project_page(State(s): State<AppState>, headers: HeaderMap, Path(slug): Path<String>, axum::extract::Query(q): Q) -> Response {
    let user = require_user!(s, headers);
    if !user.is_admin() {
        return StatusCode::FORBIDDEN.into_response();
    }
    let Ok(Some(p)) = crate::projects::find(&s, &slug).await else { return back("/ui", "error:Project not found") };
    let base = format!("/ui/projects/{}", p.slug);
    let confirm_step = q.get("step").map(String::as_str) == Some("confirm");
    let flash = flash_of(&q);
    if !confirm_step {
        let impact = match crate::project_delete::impact(&s, &p).await {
            Ok(i) => i,
            Err(e) => {
                tracing::warn!("counting data for {}: {e:#}", p.slug);
                return back(&base, "error:Could not count the project's data. Try again.");
            }
        };
        let stats: [(u64, &str); 11] = [
            (impact.issues as u64, "issues"),
            (impact.errors, "error events"),
            (impact.events, "analytics events"),
            (impact.sessions, "sessions"),
            (impact.spans + impact.logs, "spans and logs"),
            (impact.replays, "session replays"),
            (impact.feedback as u64, "feedback reports"),
            (impact.attachments as u64, "attachments"),
            (impact.debug_files as u64, "debug files"),
            (impact.monitors as u64, "monitors"),
            (impact.flags as u64 + impact.alert_rules as u64, "flags and alert rules"),
        ];
        return page("Delete project", Some(&user), flash.as_deref(), html! {
            p.steps { "Step 1 of 2" }
            h1 { "Delete " (p.name) "?" }
            div.card.danger-zone {
                p { "Deleting " strong { (p.name) } " " span.badge { (p.slug) } " permanently removes the project and everything stored for it:" }
                div.stats { @for (n, label) in &stats { div.stat { b { (fmt_count(*n)) } span { (label) } } } }
                p.muted { "Its ingest keys stop working right away, so apps still sending data to it will be rejected. Project-scoped API tokens, monitors, alert rules, export schedules and cohort syncs are removed too. This can't be undone." }
                div.row style="margin-top:1rem" {
                    form method="get" action=(format!("{base}/delete")) {
                        input type="hidden" name="step" value="confirm";
                        button.danger type="submit" { "I understand, continue" }
                    }
                    a.btn href=(base) { "Cancel" }
                }
            }
        });
    }
    page("Delete project", Some(&user), flash.as_deref(), html! {
        p.steps { "Step 2 of 2" }
        h1 { "Confirm deletion of " (p.name) }
        div.card.danger-zone {
            form method="post" action=(format!("{base}/delete")) {
                p { label for="confirm" { "To confirm, type " code { (p.slug) } " below. All of the project's data will be deleted permanently." } }
                p { input #confirm .confirm-input name="confirm" required autocomplete="off" autocapitalize="off" spellcheck="false" pattern=(regex_escape(&p.slug)) title=(format!("Type {} to confirm", p.slug)); }
                div.row {
                    button.danger type="submit" { "Delete this project permanently" }
                    a.btn href=(base) { "Cancel" }
                }
            }
        }
    })
}

/// Escape a slug for an HTML `pattern` attribute. Browsers compile it with the `v` flag, where
/// only syntax characters may be escaped outside a class, so `-` stays as it is.
fn regex_escape(s: &str) -> String {
    let mut out = String::new();
    for c in s.chars() {
        if !"^$\\.*+?()[]{}|/".contains(c) {
            out.push(c);
        } else {
            out.push('\\');
            out.push(c);
        }
    }
    out
}

#[derive(Deserialize)]
struct DeleteForm {
    confirm: String,
}

async fn delete_project(State(s): State<AppState>, headers: HeaderMap, Path(slug): Path<String>, Form(f): Form<DeleteForm>) -> Response {
    let user = require_user!(s, headers);
    if !user.is_admin() || !same_origin(&s, &headers) {
        return StatusCode::FORBIDDEN.into_response();
    }
    let Ok(Some(p)) = crate::projects::find(&s, &slug).await else { return back("/ui", "error:Project not found") };
    let again = format!("/ui/projects/{}/delete?step=confirm", p.slug);
    if f.confirm.trim() != p.slug {
        return back(&again, "error:The text you typed did not match the project slug. Nothing was deleted.");
    }
    match crate::project_delete::delete(&s, &p, &user.label()).await {
        Ok(d) => back(
            "/ui",
            &format!(
                "Deleted project {} with {} issues, {} error events, {} analytics events and {} files.",
                d.name,
                fmt_count(d.deleted.issues as u64),
                fmt_count(d.deleted.errors),
                fmt_count(d.deleted.events),
                fmt_count(d.files_deleted)
            ),
        ),
        Err(e) => {
            tracing::error!("deleting project {}: {e:#}", p.slug);
            let msg = if crate::readonly::requested() {
                format!("error:{}.", crate::readonly::MESSAGE)
            } else {
                "error:Deleting the project failed part-way. Its ingest keys are revoked; run the deletion again to finish it.".into()
            };
            back(&again, &msg)
        }
    }
}

#[derive(Deserialize)]
struct ProjectForm {
    name: String,
    platform: String,
    retention_days: i64,
    scrub_enabled: Option<String>,
    scrub_fields: String,
    replay_enabled: Option<String>,
    replay_retention_days: Option<i64>,
}

async fn update_project(State(s): State<AppState>, headers: HeaderMap, Path(slug): Path<String>, Form(f): Form<ProjectForm>) -> Response {
    let user = require_user!(s, headers);
    if !user.is_admin() || !same_origin(&s, &headers) {
        return StatusCode::FORBIDDEN.into_response();
    }
    let Ok(Some(p)) = crate::projects::find(&s, &slug).await else { return back("/ui", "error:Project not found") };
    if !(1..=3650).contains(&f.retention_days) {
        return back(&format!("/ui/projects/{slug}"), "error:Retention must be between 1 and 3650 days");
    }
    let replay_days = f.replay_retention_days.unwrap_or(p.replay_retention_days);
    if !(1..=365).contains(&replay_days) {
        return back(&format!("/ui/projects/{slug}"), "error:Replay retention must be between 1 and 365 days");
    }
    let Ok(platform) = crate::api::check_platform(&f.platform) else { return back(&format!("/ui/projects/{slug}"), "error:Unknown platform") };
    let _ = sqlx::query(
        "UPDATE projects SET name = $1, platform = $2, retention_days = $3, scrub_enabled = $4, scrub_fields = $5, replay_enabled = $6, replay_retention_days = $7 WHERE id = $8",
    )
        .bind(f.name.trim())
        .bind(&platform)
        .bind(f.retention_days)
        .bind(f.scrub_enabled.is_some() as i64)
        .bind(f.scrub_fields.trim())
        .bind(f.replay_enabled.is_some() as i64)
        .bind(replay_days)
        .bind(&p.id)
        .execute(&s.db)
        .await;
    crate::projects::invalidate_cache(&s).await;
    auth::audit(&s, &user.label(), "update_project", &p.id, "ui").await;
    back(&format!("/ui/projects/{slug}"), "Saved")
}

#[derive(Deserialize)]
struct KeyForm {
    revoke: Option<String>,
}

async fn project_keys(State(s): State<AppState>, headers: HeaderMap, Path(slug): Path<String>, Form(f): Form<KeyForm>) -> Response {
    let user = require_user!(s, headers);
    if !user.is_admin() || !same_origin(&s, &headers) {
        return StatusCode::FORBIDDEN.into_response();
    }
    let Ok(Some(p)) = crate::projects::find(&s, &slug).await else { return back("/ui", "error:Project not found") };
    match f.revoke {
        Some(k) => {
            let _ = sqlx::query("UPDATE ingest_keys SET revoked_at = $1 WHERE key = $2 AND project_id = $3").bind(now_ms()).bind(&k).bind(&p.id).execute(&s.db).await;
            crate::projects::invalidate_cache(&s).await;
            back(&format!("/ui/projects/{slug}"), "Key revoked")
        }
        None => {
            let _ = crate::projects::create_ingest_key(&s, &p.id).await;
            back(&format!("/ui/projects/{slug}"), "Key created")
        }
    }
}

fn render_frames(frames: &serde_json::Value) -> Markup {
    html! {
        @for f in frames.as_array().cloned().unwrap_or_default() {
            @let app = f["in_app"].as_bool().unwrap_or(true);
            div class=(if app { "frame app" } else { "frame" }) {
                code { (f["function"].as_str().unwrap_or("?")) }
                span.muted { " " (f["filename"].as_str().or(f["module"].as_str()).or(f["abs_path"].as_str()).unwrap_or("")) @if let Some(l) = f["lineno"].as_u64() { ":" (l) } }
                @if let Some(c) = f["context_line"].as_str() { pre { (c.trim()) } }
            }
        }
    }
}

async fn issue_page(State(s): State<AppState>, headers: HeaderMap, Path((slug, id)): Path<(String, String)>, axum::extract::Query(q): Q) -> Response {
    let user = require_user!(s, headers);
    let issue = match query::get_issue(&s, &user, &id).await {
        Ok(i) => i,
        Err(e) => return back(&format!("/ui/projects/{slug}"), &format!("error:{}", e.1)),
    };
    let ev = &issue["latest_event"];
    page(issue["title"].as_str().unwrap_or("Issue"), Some(&user), flash_of(&q).as_deref(), html! {
        p { a href=(format!("/ui/projects/{slug}")) { "← " (slug) } }
        h1 { code { (issue["short_id"].as_str().unwrap_or("")) } " " (issue["title"].as_str().unwrap_or("")) }
        p.muted { (issue["culprit"].as_str().unwrap_or("")) }
        div.row {
            span.badge { (issue["status"].as_str().unwrap_or("")) }
            span { "Seen " (issue["times_seen"]) " times · first " (issue["first_seen"].as_str().unwrap_or("")) " (" (issue["first_release"].as_str().unwrap_or("-")) ") · last " (issue["last_seen"].as_str().unwrap_or("")) " (" (issue["last_release"].as_str().unwrap_or("-")) ")" }
        }
        @if user.can_write(issue["project_id"].as_str().unwrap_or("")) {
            div.row style="margin-top:12px" {
                form.inline method="post" { input type="hidden" name="status" value="resolved"; button type="submit" { "Resolve" } }
                form.inline method="post" { input type="hidden" name="status" value="ignored"; button.ghost type="submit" { "Ignore" } }
                form.inline method="post" { input type="hidden" name="status" value="open"; button.ghost type="submit" { "Reopen" } }
            }
        }
        @if !ev.is_null() {
            h2 { "Latest event" }
            div.card {
                p.muted { (ev["timestamp"].as_str().unwrap_or("")) " · " (ev["release"].as_str().unwrap_or("")) " · " (ev["environment"].as_str().unwrap_or("")) " · " (ev["device"]["os_name"].as_str().unwrap_or("")) " " (ev["device"]["os_version"].as_str().unwrap_or("")) }
                @for exc in ev["exceptions"].as_array().cloned().unwrap_or_default() {
                    p { strong { (exc["type"].as_str().unwrap_or("")) } ": " (exc["value"].as_str().unwrap_or("")) }
                    (render_frames(&exc["stacktrace"]))
                }
                @if ev["exceptions"].as_array().map(|a| a.is_empty()).unwrap_or(true) { pre { (ev["message"].as_str().unwrap_or("")) } }
            }
            h2 { "Breadcrumbs" }
            div.card { pre { (serde_json::to_string_pretty(&ev["breadcrumbs"]).unwrap_or_default()) } }
        }
        h2 { "Releases" }
        div.card { table { @for r in issue["by_release"].as_array().cloned().unwrap_or_default() { tr { td { (r["value"].as_str().unwrap_or("")) } td { (r["events"]) } } } } }
    })
}

fn sentiment_badge(s: &serde_json::Value) -> Markup {
    match s.as_str() {
        Some(x) => html! { span class=(format!("badge s-{x}")) { (x) } },
        None => html! { span.badge.muted { "untagged" } },
    }
}

async fn feedback_page(State(s): State<AppState>, headers: HeaderMap, Path(slug): Path<String>, axum::extract::Query(q): Q) -> Response {
    let user = require_user!(s, headers);
    let Ok(Some(p)) = crate::projects::find(&s, &slug).await else { return back("/ui", "error:Project not found") };
    let status = q.get("status").cloned().filter(|v| !v.is_empty()).unwrap_or_else(|| "open".into());
    let sentiment = q.get("sentiment").cloned().filter(|v| !v.is_empty());
    let offset: i64 = q.get("offset").and_then(|o| o.parse().ok()).unwrap_or(0);
    let params = crate::feedback::ListParams {
        project: p.id.clone(),
        status: Some(status.clone()),
        sentiment: sentiment.clone(),
        since: Some("365d".into()),
        limit: Some(50),
        offset: Some(offset),
        ..Default::default()
    };
    let (items, next) = match crate::feedback::list(&s, &user, params).await {
        Ok(v) => (v["feedback"].as_array().cloned().unwrap_or_default(), v["next_offset"].as_i64()),
        Err(e) => return back(&format!("/ui/projects/{slug}"), &format!("error:{}", e.1)),
    };
    page(&format!("Feedback · {}", p.name), Some(&user), flash_of(&q).as_deref(), html! {
        p { a href=(format!("/ui/projects/{slug}")) { "← " (p.name) } }
        h1 { "User feedback" }
        form.row method="get" {
            select name="status" {
                @for st in ["open", "all", "new", "triaged", "resolved", "ignored"] { option value=(st) selected[st == status] { (st) } }
            }
            select name="sentiment" {
                option value="" { "any sentiment" }
                @for st in ["negative", "mixed", "neutral", "positive", "untagged"] { option value=(st) selected[sentiment.as_deref() == Some(st)] { (st) } }
            }
            button.ghost type="submit" { "Filter" }
        }
        div.card {
            @if items.is_empty() { p.muted { "No feedback matches. Feedback arrives from the SDK widgets, crash prompts or captureFeedback()." } }
            @else { table {
                tr { th { "" } th { "Feedback" } th { "Sentiment" } th { "Status" } th { "Release" } th { "Received" } }
                @for f in &items {
                    @let id = f["id"].as_str().unwrap_or("");
                    @let link = format!("/ui/projects/{slug}/feedback/{id}");
                    tr {
                        td { @if f["attachments"].as_array().map(|a| !a.is_empty()).unwrap_or(false) { a href=(link) { img.thumb loading="lazy" alt="screenshot" src=(format!("/api/v1/feedback/{id}/attachments/0")); } } }
                        td {
                            a href=(link) { code { (f["short_id"].as_str().unwrap_or("")) } } " " (crate::util::truncate(f["message"].as_str().unwrap_or(""), 160))
                            @let topics: Vec<String> = f["topics"].as_array().into_iter().flatten().filter_map(|t| t.as_str().map(String::from)).collect();
                            @if !topics.is_empty() || f["issue_short_id"].is_string() {
                                br; span.muted { (topics.join(", ")) @if let Some(i) = f["issue_short_id"].as_str() { " · about " (i) } }
                            }
                        }
                        td { (sentiment_badge(&f["sentiment"])) }
                        td { span.badge { (f["status"].as_str().unwrap_or("")) } }
                        td { (f["release"].as_str().unwrap_or("")) }
                        td.muted { (f["created_at"].as_str().unwrap_or("")) }
                    }
                }
            } }
        }
        @if let Some(n) = next {
            p { a href=(format!("/ui/projects/{slug}/feedback?status={status}&sentiment={}&offset={n}", sentiment.clone().unwrap_or_default())) { "Older →" } }
        }
        p.muted { "Agents read and triage feedback with the MCP tools list_feedback, get_feedback, update_feedback and feedback_summary." }
    })
}

fn state_badge(state: &str) -> Markup {
    html! { span class=(format!("badge st-{state}")) { (state) } }
}

fn pct(v: &serde_json::Value) -> String {
    v.as_f64().map(|f| format!("{f}%")).unwrap_or_else(|| "–".into())
}

async fn monitors_page(State(s): State<AppState>, headers: HeaderMap, Path(slug): Path<String>, axum::extract::Query(q): Q) -> Response {
    let user = require_user!(s, headers);
    let v = match crate::monitors::list(&s, &user, &slug).await {
        Ok(v) => v,
        Err(e) => return back("/ui", &format!("error:{}", e.1)),
    };
    let monitors = v["monitors"].as_array().cloned().unwrap_or_default();
    page(&format!("Monitors · {slug}"), Some(&user), flash_of(&q).as_deref(), html! {
        p { a href=(format!("/ui/projects/{slug}")) { "← " (slug) } }
        h1 { "Monitors" }
        div.card {
            @if monitors.is_empty() { p.muted { "No monitors yet. Create one with the API or MCP (create_monitor), or send a check-in with a schedule. See " a href="/docs/monitoring.md" { "monitoring" } "." } }
            @else { table {
                tr { th { "Monitor" } th { "State" } th { "Schedule" } th { "Last check" } th { "Uptime 24h" } th { "30d" } }
                @for m in &monitors {
                    @let ms = m["slug"].as_str().unwrap_or("");
                    tr {
                        td { a href=(format!("/ui/projects/{slug}/monitors/{ms}")) { (m["name"].as_str().unwrap_or(ms)) } br; span.muted { code { (ms) } " " (m["environment"].as_str().unwrap_or("")) } }
                        td { (state_badge(m["state"].as_str().unwrap_or(""))) @if m["flapping"] == true { " " span.badge { "flapping" } } }
                        td { (m["schedule"].as_str().unwrap_or("")) }
                        td.muted { (m["last_result"].as_str().unwrap_or("")) " " (m["last_check_at"].as_str().unwrap_or("never")) }
                        td { (pct(&m["stats"]["uptime_24h"])) }
                        td { (pct(&m["stats"]["uptime_30d"])) }
                    }
                }
            } }
        }
        p.muted { "Agents manage monitors with the MCP tools list_monitors, create_monitor and update_monitor, and ask get_incident why something went down." }
    })
}

async fn monitor_page(State(s): State<AppState>, headers: HeaderMap, Path((slug, monitor)): Path<(String, String)>, axum::extract::Query(q): Q) -> Response {
    let user = require_user!(s, headers);
    let v = match crate::monitors::get(&s, &user, &slug, &monitor).await {
        Ok(v) => v,
        Err(e) => return back(&format!("/ui/projects/{slug}/monitors"), &format!("error:{}", e.1)),
    };
    let m = &v["monitor"];
    let checks = v["recent_checks"].as_array().cloned().unwrap_or_default();
    let incidents = v["incidents"].as_array().cloned().unwrap_or_default();
    let state = m["state"].as_str().unwrap_or("");
    let can_write = crate::projects::find(&s, &slug).await.ok().flatten().map(|p| user.can_write(&p.id)).unwrap_or(false);
    page(&format!("Monitor {}", m["name"].as_str().unwrap_or("")), Some(&user), flash_of(&q).as_deref(), html! {
        p { a href=(format!("/ui/projects/{slug}/monitors")) { "← Monitors" } }
        h1 { (m["name"].as_str().unwrap_or("")) " " (state_badge(state)) @if m["flapping"] == true { " " span.badge { "flapping" } } }
        div.card {
            @if m["kind"] == "heartbeat" {
                p { "Schedule: " (m["schedule"].as_str().unwrap_or("")) " · next expected " (m["next_expected_at"].as_str().unwrap_or("–")) " · deadline " (m["deadline"].as_str().unwrap_or("–")) }
            } @else {
                p { (m["kind"].as_str().unwrap_or("").to_uppercase()) " check of " code { (m["target"].as_str().unwrap_or("")) } ", " (m["schedule"].as_str().unwrap_or("")) " · next " (m["next_check_at"].as_str().unwrap_or("–")) }
                @if let Some(d) = m["tls_days_left"].as_i64() {
                    p class=(if d < 14 { "err" } else { "muted" }) { "TLS certificate expires " (m["tls_expires_at"].as_str().unwrap_or("")) " (" (d) " days)" }
                }
            }
            @if let Some(e) = m["last_error"].as_str().filter(|e| !e.is_empty()) { p.err { (e) } }
            p { "Uptime: " (pct(&m["stats"]["uptime_24h"])) " (24h) · " (pct(&m["stats"]["uptime_7d"])) " (7d) · " (pct(&m["stats"]["uptime_30d"])) " (30d)" }
            p { "Last checks: " span.strip {
                @for c in checks.iter().take(60).rev() {
                    @let r = c["result"].as_str().unwrap_or("");
                    i class=(if r == "ok" { "ok" } else if matches!(r, "fail" | "timeout" | "missed" | "error") { "bad" } else { "" }) title=(format!("{r} {}", c["timestamp"].as_str().unwrap_or(""))) {}
                }
            } }
            @if let Some(url) = m["check_in_url"].as_str() {
                p.muted { "Check in from the job (ingest key):" }
                pre { "curl -fsS \"" (url.trim_end_matches("/check-ins")) "/ok?key=$VAKA_KEY\"" }
            }
            @if can_write {
                form.row method="post" {
                    @if m["kind"] != "heartbeat" && state != "paused" { button type="submit" name="action" value="run" { "Check now" } }
                    @if state == "paused" { button type="submit" name="action" value="resume" { "Resume" } }
                    @else { button.ghost type="submit" name="action" value="pause" { "Pause for 2 hours" } }
                }
            }
        }
        h2 { "Incidents" }
        div.card {
            @if incidents.is_empty() { p.muted { "No incidents." } }
            @else { table {
                tr { th { "Started" } th { "Duration" } th { "First error" } th { "Context" } }
                @for i in &incidents {
                    tr {
                        td { (i["started_at"].as_str().unwrap_or("")) @if i["open"] == true { " " span.badge.st-down { "open" } } }
                        td { (crate::alerts::human_duration(i["duration_ms"].as_i64().unwrap_or(0))) }
                        td { (i["first_error"].as_str().unwrap_or("")) }
                        td {
                            @for h in i["context"]["hints"].as_array().into_iter().flatten() { (h.as_str().unwrap_or("")) br; }
                            @for iss in i["context"]["issues"].as_array().into_iter().flatten().take(3) {
                                a href=(format!("/ui/projects/{slug}/issues/{}", iss["id"].as_str().unwrap_or(""))) { (iss["short_id"].as_str().unwrap_or("")) } " "
                            }
                        }
                    }
                }
            } }
        }
        h2 { "Recent checks" }
        div.card { table {
            tr { th { "Time" } th { "Result" } th { "Duration" } th { "Release" } th { "Message" } }
            @for c in checks.iter().take(20) {
                tr {
                    td.muted { (c["timestamp"].as_str().unwrap_or("")) }
                    td { (c["result"].as_str().unwrap_or("")) @if let Some(st) = c["http_status"].as_i64().filter(|s| *s > 0) { " (" (st) ")" } }
                    td { (c["duration_ms"].as_i64().filter(|d| *d > 0).map(|d| format!("{d} ms")).unwrap_or_default()) }
                    td { (c["release"].as_str().unwrap_or("")) }
                    td { (c["error"].as_str().unwrap_or("")) }
                }
            }
        } }
    })
}

#[derive(Deserialize)]
struct MonitorForm {
    action: String,
}

async fn monitor_action(State(s): State<AppState>, headers: HeaderMap, Path((slug, monitor)): Path<(String, String)>, Form(f): Form<MonitorForm>) -> Response {
    let user = require_user!(s, headers);
    if !same_origin(&s, &headers) {
        return StatusCode::FORBIDDEN.into_response();
    }
    let to = format!("/ui/projects/{slug}/monitors/{monitor}");
    if f.action == "run" {
        return match crate::monitors::run_now(&s, &user, &slug, &monitor).await {
            Ok(v) => {
                let c = &v["check"];
                let err = c["error"].as_str().unwrap_or("");
                back(&to, &format!("Check: {}{}", c["result"].as_str().unwrap_or(""), if err.is_empty() { String::new() } else { format!(" ({err})") }))
            }
            Err(e) => back(&to, &format!("error:{}", e.1)),
        };
    }
    let paused_until = match f.action.as_str() {
        "pause" => Some(Some("2h".to_string())),
        "resume" => Some(None),
        _ => return back(&to, "error:Unknown action"),
    };
    match crate::monitors::update(&s, &user, &slug, &monitor, crate::monitors::MonitorIn { paused_until, ..Default::default() }).await {
        Ok(_) => back(&to, if f.action == "pause" { "Paused for 2 hours" } else { "Resumed" }),
        Err(e) => back(&to, &format!("error:{}", e.1)),
    }
}

async fn feedback_detail(State(s): State<AppState>, headers: HeaderMap, Path((slug, id)): Path<(String, String)>, axum::extract::Query(q): Q) -> Response {
    let user = require_user!(s, headers);
    let f = match crate::feedback::get(&s, &user, &id).await {
        Ok(f) => f,
        Err(e) => return back(&format!("/ui/projects/{slug}/feedback"), &format!("error:{}", e.1)),
    };
    let fid = f["id"].as_str().unwrap_or("").to_string();
    let can_write = user.can_write(f["project_id"].as_str().unwrap_or(""));
    let status = f["status"].as_str().unwrap_or("").to_string();
    let device = &f["device"];
    let device_line: Vec<String> = ["model", "os_name", "os_version", "browser", "app_version"].iter().filter_map(|k| device[*k].as_str().filter(|v| !v.is_empty()).map(String::from)).collect();
    page(&format!("Feedback {}", f["short_id"].as_str().unwrap_or("")), Some(&user), flash_of(&q).as_deref(), html! {
        p { a href=(format!("/ui/projects/{slug}/feedback")) { "← Feedback" } }
        h1 { code { (f["short_id"].as_str().unwrap_or("")) } " " (sentiment_badge(&f["sentiment"])) " " span.badge { (status) } }
        div.card {
            p.msg { (f["message"].as_str().unwrap_or("")) }
            @if let Some(sum) = f["summary"].as_str() { p.muted { "Summary: " (sum) } }
            @let topics: Vec<String> = f["topics"].as_array().into_iter().flatten().filter_map(|t| t.as_str().map(String::from)).collect();
            @if !topics.is_empty() { p { @for t in &topics { span.badge { (t) } " " } } }
        }
        @if can_write {
            form.row method="post" {
                select name="status" { @for st in crate::feedback::STATUSES { option value=(st) selected[*st == status] { (st) } } }
                button type="submit" { "Update status" }
            }
        }
        @for a in f["attachments"].as_array().cloned().unwrap_or_default() {
            a href=(format!("/api/v1/feedback/{fid}/attachments/{}", a["index"])) target="_blank" {
                img.shot alt="screenshot" src=(format!("/api/v1/feedback/{fid}/attachments/{}", a["index"]));
            }
        }
        h2 { "Context" }
        div.card { table {
            @if let Some(e) = f["contact_email"].as_str() { tr { th { "Contact" } td { (f["contact_name"].as_str().unwrap_or("")) " " a href=(format!("mailto:{e}")) { (e) } } } }
            @if let Some(i) = f["issue"].as_object() {
                tr { th { "Issue" } td { a href=(format!("/ui/projects/{slug}/issues/{}", i.get("id").and_then(|v| v.as_str()).unwrap_or(""))) { code { (i.get("short_id").and_then(|v| v.as_str()).unwrap_or("")) } " " (i.get("title").and_then(|v| v.as_str()).unwrap_or("")) } } }
            }
            tr { th { "Source" } td { (f["source"].as_str().unwrap_or("")) } }
            tr { th { "Received" } td { (f["created_at"].as_str().unwrap_or("")) } }
            tr { th { "Release" } td { (f["release"].as_str().unwrap_or("")) " · " (f["environment"].as_str().unwrap_or("")) } }
            tr { th { "Where" } td { (f["url"].as_str().unwrap_or("")) } }
            tr { th { "Device" } td { (device_line.join(" · ")) " " (f["country"].as_str().unwrap_or("")) } }
            @if let Some(u) = f["user_id"].as_str() { tr { th { "User" } td { code { (u) } } } }
            @if let Some(sid) = f["session_id"].as_str() { tr { th { "Session" } td { code { (sid) } } } }
            @if f["flags"].as_object().map(|o| !o.is_empty()).unwrap_or(false) { tr { th { "Flags" } td { code { (f["flags"].to_string()) } } } }
            @if f["tags"].as_object().map(|o| !o.is_empty()).unwrap_or(false) { tr { th { "Tags" } td { code { (f["tags"].to_string()) } } } }
        } }
    })
}

#[derive(Deserialize)]
struct FeedbackForm {
    status: String,
}

async fn feedback_action(State(s): State<AppState>, headers: HeaderMap, Path((slug, id)): Path<(String, String)>, Form(f): Form<FeedbackForm>) -> Response {
    let user = require_user!(s, headers);
    if !same_origin(&s, &headers) {
        return StatusCode::FORBIDDEN.into_response();
    }
    let to = format!("/ui/projects/{slug}/feedback/{id}");
    match crate::feedback::update(&s, &user, &id, crate::feedback::Update { status: Some(f.status), ..Default::default() }).await {
        Ok(_) => back(&to, "Updated"),
        Err(e) => back(&to, &format!("error:{}", e.1)),
    }
}

#[derive(Deserialize)]
struct IssueForm {
    status: String,
}

async fn issue_action(State(s): State<AppState>, headers: HeaderMap, Path((slug, id)): Path<(String, String)>, Form(f): Form<IssueForm>) -> Response {
    let user = require_user!(s, headers);
    if !same_origin(&s, &headers) {
        return StatusCode::FORBIDDEN.into_response();
    }
    let to = format!("/ui/projects/{slug}/issues/{id}");
    match query::update_issue(&s, &user, &id, query::IssueUpdate { status: Some(f.status), ..Default::default() }).await {
        Ok(_) => back(&to, "Updated"),
        Err(e) => back(&to, &format!("error:{}", e.1)),
    }
}

async fn tokens_page(
    State(s): State<AppState>,
    headers: HeaderMap,
    axum::extract::Query(q): Q,
) -> Response {
    let user = require_user!(s, headers);
    if !user.is_admin() {
        return back("/ui", "error:Only admins can manage API tokens");
    }
    render_tokens(&s, &user, None, q.get("flash").map(String::as_str)).await
}

/// The tokens page. A newly created token is rendered straight into the POST response, so it
/// never appears in a URL (browser history, proxy logs).
async fn render_tokens(
    s: &AppState,
    user: &Principal,
    new_token: Option<&str>,
    flash: Option<&str>,
) -> Response {
    let rows = sqlx::query("SELECT t.id, t.name, t.token_prefix, t.scope, t.created_at, t.last_used_at, t.expires_at, p.slug FROM api_tokens t LEFT JOIN projects p ON p.id = t.project_id WHERE t.revoked_at IS NULL ORDER BY t.created_at DESC")
        .fetch_all(&s.db)
        .await
        .unwrap_or_default();
    let projects = crate::projects::list(s).await.unwrap_or_default();
    let mut resp = page(
        "API tokens",
        Some(user),
        None,
        html! {
            h1 { "API tokens" }
            @if let Some(t) = new_token {
                div.flash { "New token (copy it now, it won't be shown again): " br; code { (t) } }
            }
            @if let Some(f) = flash { @if let Some(e) = f.strip_prefix("error:") { div.flash.err { (e) } } @else { div.flash { (f) } } }
            p.muted { "Tokens authenticate the REST API (" code { "/api/v1" } ") and MCP (" code { "/mcp" } "). Read tokens can only query, and MCP clients using one see no write tools (good for a shared team connector); write tokens can also triage issues, upload debug files and create alert rules." }
            div.card { table {
                tr { th { "Name" } th { "Token" } th { "Project" } th { "Scope" } th { "Last used" } th {} }
                @for r in &rows {
                    tr {
                        td { (r.s("name")) }
                        td { code { (r.s("token_prefix")) "…" } }
                        td { (r.os("slug").unwrap_or_else(|| "all projects".into())) }
                        td { (r.s("scope")) }
                        td.muted { (r.oi("last_used_at").map(iso_time).unwrap_or_else(|| "never".into())) }
                        td { form.inline method="post" { input type="hidden" name="revoke" value=(r.s("id")); button.danger type="submit" { "Revoke" } } }
                    }
                }
            } }
            h2 { "New token" }
            div.card { form.row method="post" {
                input name="name" placeholder="Name, e.g. claude-code" required;
                select name="project" { option value="" { "All projects" } @for p in &projects { option value=(p.id) { (p.name) } } }
                select name="scope" { option value="read" { "read" } option value="write" { "write" } }
                input type="number" name="expires_in_days" placeholder="Expires in days (optional)" min="1";
                button type="submit" { "Create token" }
            } }
        },
    );
    resp.headers_mut().insert(
        header::CACHE_CONTROL,
        axum::http::HeaderValue::from_static("no-store"),
    );
    resp
}

#[derive(Deserialize)]
struct TokenForm {
    revoke: Option<String>,
    name: Option<String>,
    project: Option<String>,
    scope: Option<String>,
    expires_in_days: Option<String>,
}

async fn tokens_action(
    State(s): State<AppState>,
    headers: HeaderMap,
    Form(f): Form<TokenForm>,
) -> Response {
    let user = require_user!(s, headers);
    if !user.is_admin() || !same_origin(&s, &headers) {
        return StatusCode::FORBIDDEN.into_response();
    }
    if let Some(id) = f.revoke {
        let _ = sqlx::query("UPDATE api_tokens SET revoked_at = $1 WHERE id = $2")
            .bind(now_ms())
            .bind(&id)
            .execute(&s.db)
            .await;
        auth::audit(&s, &user.label(), "revoke_token", &id, "ui").await;
        return back("/ui/tokens", "Token revoked");
    }
    let expires = f
        .expires_in_days
        .and_then(|d| d.parse::<i64>().ok())
        .map(|d| now_ms() + d * 86_400_000);
    let project = f.project.filter(|p| !p.is_empty());
    match auth::create_api_token(
        &s,
        f.name.as_deref().unwrap_or("token"),
        project.as_deref(),
        f.scope.as_deref() == Some("write"),
        expires,
        &user.label(),
    )
    .await
    {
        Ok(t) => {
            auth::audit(&s, &user.label(), "create_token", &t.id, "ui").await;
            render_tokens(&s, &user, Some(&t.token), Some("Token created")).await
        }
        Err(e) => back("/ui/tokens", &format!("error:{e}")),
    }
}

async fn users_page(
    State(s): State<AppState>,
    headers: HeaderMap,
    axum::extract::Query(q): Q,
) -> Response {
    let user = require_user!(s, headers);
    if !user.is_admin() {
        return back("/ui", "error:Only admins can manage users");
    }
    render_users(&s, &user, None, q.get("flash").map(String::as_str)).await
}

/// The users page; a new invite link (with whether it was emailed) is rendered into the POST
/// response rather than passed in the URL.
async fn render_users(
    s: &AppState,
    user: &Principal,
    invite: Option<(&str, bool)>,
    flash: Option<&str>,
) -> Response {
    let rows = sqlx::query(
        "SELECT id, email, name, role, disabled, created_at FROM users ORDER BY created_at",
    )
    .fetch_all(&s.db)
    .await
    .unwrap_or_default();
    let invites = sqlx::query("SELECT email, role, expires_at FROM invites WHERE accepted_at IS NULL AND expires_at > $1 ORDER BY created_at DESC")
        .bind(now_ms())
        .fetch_all(&s.db)
        .await
        .unwrap_or_default();
    let mut resp = page(
        "Users",
        Some(user),
        None,
        html! {
            h1 { "Users" }
            @if let Some((link, emailed)) = invite {
                div.flash { "Invite created. " @if emailed { "We emailed it, and here is the link too: " } @else { "Send this link to the person (email is not configured): " } br; code { (link) } }
            }
            @if let Some(f) = flash { @if let Some(e) = f.strip_prefix("error:") { div.flash.err { (e) } } @else { div.flash { (f) } } }
            p.muted { "Roles: viewer (read), member (read + triage), admin (projects, tokens, users), owner (everything)." }
            div.card { table {
                tr { th { "Email" } th { "Name" } th { "Role" } th { "Status" } th {} }
                @for r in &rows {
                    tr {
                        td { (r.s("email")) }
                        td { (r.s("name")) }
                        td { form.inline method="post" {
                            input type="hidden" name="user" value=(r.s("id"));
                            select name="role" { @for role in ["viewer", "member", "admin", "owner"] { option value=(role) selected[r.s("role") == role] { (role) } } }
                            " " button.ghost type="submit" name="action" value="role" { "Change" }
                        } }
                        td { @if r.i("disabled") != 0 { "disabled" } @else { "active" } }
                        td { form.inline method="post" {
                            input type="hidden" name="user" value=(r.s("id"));
                            @if r.i("disabled") != 0 { button.ghost type="submit" name="action" value="enable" { "Enable" } }
                            @else { button.danger type="submit" name="action" value="disable" { "Disable" } }
                        } }
                    }
                }
            } }
            @if !invites.is_empty() {
                h2 { "Pending invites" }
                div.card { table { @for i in &invites { tr { td { (i.s("email")) } td { (i.s("role")) } td.muted { "expires " (iso_time(i.i("expires_at"))) } } } } }
            }
            h2 { "Invite someone" }
            div.card { form.row method="post" {
                input type="email" name="email" placeholder="Email" required;
                select name="role" { option value="viewer" { "viewer" } option value="member" selected { "member" } option value="admin" { "admin" } }
                button type="submit" name="action" value="invite" { "Invite" }
            } }
        },
    );
    resp.headers_mut().insert(
        header::CACHE_CONTROL,
        axum::http::HeaderValue::from_static("no-store"),
    );
    resp
}

#[derive(Deserialize)]
struct UserForm {
    action: String,
    user: Option<String>,
    role: Option<String>,
    email: Option<String>,
}

async fn users_action(
    State(s): State<AppState>,
    headers: HeaderMap,
    Form(f): Form<UserForm>,
) -> Response {
    let user = require_user!(s, headers);
    if !user.is_admin() || !same_origin(&s, &headers) {
        return StatusCode::FORBIDDEN.into_response();
    }
    match f.action.as_str() {
        "invite" => match crate::api::invite_inner(
            &s,
            &user,
            crate::api::InviteBody {
                email: f.email.unwrap_or_default(),
                role: f.role.unwrap_or_else(|| "member".into()),
            },
        )
        .await
        {
            Ok(v) => {
                render_users(
                    &s,
                    &user,
                    Some((
                        v["invite_link"].as_str().unwrap_or(""),
                        v["emailed"] == true,
                    )),
                    None,
                )
                .await
            }
            Err(e) => back("/ui/users", &format!("error:{}", e.1)),
        },
        action @ ("role" | "disable" | "enable") => {
            let Some(id) = f.user else {
                return back("/ui/users", "error:missing user");
            };
            let row = sqlx::query("SELECT role FROM users WHERE id = $1")
                .bind(&id)
                .fetch_optional(&s.db)
                .await
                .ok()
                .flatten();
            let Some(row) = row else {
                return back("/ui/users", "error:user not found");
            };
            let current = row.s("role");
            if !user.may_manage(Role::parse(&current).unwrap_or(Role::Viewer)) {
                return back(
                    "/ui/users",
                    "error:Only an owner can change owners or other admins",
                );
            }
            let new_role = if action == "role" {
                f.role.clone().unwrap_or(current.clone())
            } else {
                current.clone()
            };
            let my_role = match &user {
                Principal::User { role, .. } => *role,
                _ => Role::Viewer,
            };
            if Role::parse(&new_role).map(|r| r > my_role).unwrap_or(true) {
                return back(
                    "/ui/users",
                    "error:You cannot grant a higher role than your own",
                );
            }
            let disabling = action == "disable";
            if (current == "owner" && (new_role != "owner" || disabling))
                && sqlx::query(
                    "SELECT COUNT(*) AS n FROM users WHERE role = 'owner' AND disabled = 0",
                )
                .fetch_one(&s.db)
                .await
                .map(|r| r.i("n"))
                .unwrap_or(0)
                    <= 1
            {
                return back("/ui/users", "error:Cannot demote or disable the last owner");
            }
            let disabled: Option<i64> = match action {
                "disable" => Some(1),
                "enable" => Some(0),
                _ => None,
            };
            let _ = sqlx::query(
                "UPDATE users SET role = $1, disabled = COALESCE($2, disabled) WHERE id = $3",
            )
            .bind(&new_role)
            .bind(disabled)
            .bind(&id)
            .execute(&s.db)
            .await;
            if disabling {
                let _ = sqlx::query("DELETE FROM web_sessions WHERE user_id = $1")
                    .bind(&id)
                    .execute(&s.db)
                    .await;
            }
            auth::audit(&s, &user.label(), "update_user", &id, action).await;
            back("/ui/users", "Updated")
        }
        _ => back("/ui/users", "error:unknown action"),
    }
}

async fn alerts_page(
    State(s): State<AppState>,
    headers: HeaderMap,
    axum::extract::Query(q): Q,
) -> Response {
    let user = require_user!(s, headers);
    let rows = sqlx::query(&format!("SELECT {} FROM alert_rules ORDER BY created_at", crate::alerts::RULE_COLS)).fetch_all(&s.db).await.unwrap_or_default();
    let rules: Vec<_> = rows
        .iter()
        .map(crate::alerts::rule_from_row)
        .map(|mut r| {
            if !crate::api::can_write_rule(&user, &r) {
                r.target = crate::alerts::redact_target(&r.channel, &r.target);
            }
            r
        })
        .collect();
    let projects = crate::projects::list(&s).await.unwrap_or_default();
    let name_of = |id: &Option<String>| id.as_ref().and_then(|i| projects.iter().find(|p| &p.id == i).map(|p| p.name.clone())).unwrap_or_else(|| "All projects".into());
    page("Alerts", Some(&user), flash_of(&q).as_deref(), html! {
        h1 { "Alert rules" }
        p.muted { "Webhooks receive JSON (signed with HMAC-SHA256 in " code { "X-Vaka-Signature" } " when a secret is set). Email is sent through Resend." @if s.config.resend_api_key.is_none() { " Email is not configured: set VAKA_RESEND_API_KEY." }
            " SMS goes to E.164 numbers (+46701234567) through " (s.config.sms.provider) "." @if let Some(why) = s.config.sms.missing() { " SMS is not configured: " (why.trim_start_matches("SMS alerts need ")) "." } }
        div.card { table {
            tr { th { "Name" } th { "Project" } th { "Trigger" } th { "Channel" } th { "Target" } th {} }
            @for r in &rules {
                tr {
                    td { (r.name) @if !r.enabled { " " span.badge { "disabled" } } }
                    td { (name_of(&r.project_id)) }
                    td { (r.trigger) @if r.trigger == "spike" { span.muted { " ≥" (r.threshold) "/h" } } }
                    td { (r.channel) }
                    td { code { (r.target) } }
                    td { @if crate::api::can_write_rule(&user, r) {
                        form.inline method="post" { input type="hidden" name="id" value=(r.id); button.ghost type="submit" name="action" value="test" { "Test" } }
                        " "
                        form.inline method="post" { input type="hidden" name="id" value=(r.id); button.danger type="submit" name="action" value="delete" { "Delete" } }
                    } }
                }
            }
        } }
        h2 { "New rule" }
        div.card { form.row method="post" {
            input type="hidden" name="action" value="create";
            select name="project" { option value="" { "All projects" } @for p in &projects { option value=(p.slug) { (p.name) } } }
            select name="trigger" { @for t in crate::alerts::TRIGGERS { option value=(t) { (t) } } }
            select name="channel" { @for c in crate::alerts::CHANNELS { option value=(c) { (c) } } }
            input name="target" placeholder="https://…, email or +46…" required style="width:240px";
            input name="secret" placeholder="Webhook secret (optional)";
            input type="number" name="threshold" placeholder="Spike: events/hour" min="1";
            button type="submit" { "Create" }
        } }
    })
}

#[derive(Deserialize)]
struct AlertForm {
    action: String,
    id: Option<String>,
    project: Option<String>,
    trigger: Option<String>,
    channel: Option<String>,
    target: Option<String>,
    secret: Option<String>,
    threshold: Option<String>,
}

async fn alerts_action(
    State(s): State<AppState>,
    headers: HeaderMap,
    Form(f): Form<AlertForm>,
) -> Response {
    let user = require_user!(s, headers);
    if !same_origin(&s, &headers) {
        return StatusCode::FORBIDDEN.into_response();
    }
    match f.action.as_str() {
        "create" => {
            let body = crate::api::RuleBody {
                project: f.project.filter(|p| !p.is_empty()),
                name: None,
                trigger: f.trigger,
                channel: f.channel,
                target: f.target,
                secret: f.secret.filter(|s| !s.is_empty()),
                threshold: f.threshold.and_then(|t| t.parse().ok()),
                enabled: Some(true),
                ..Default::default()
            };
            match crate::api::create_rule_inner(&s, &user, body).await {
                Ok(_) => back("/ui/alerts", "Rule created"),
                Err(e) => back("/ui/alerts", &format!("error:{}", e.1)),
            }
        }
        "test" => match crate::api::test_rule_inner(&s, &user, f.id.as_deref().unwrap_or("")).await
        {
            Ok(v) if v["ok"] == true => back(
                "/ui/alerts",
                &format!("Test sent: {}", v["detail"].as_str().unwrap_or("")),
            ),
            Ok(v) => back(
                "/ui/alerts",
                &format!("error:Test failed: {}", v["error"].as_str().unwrap_or("")),
            ),
            Err(e) => back("/ui/alerts", &format!("error:{}", e.1)),
        },
        "delete" => {
            let id = f.id.unwrap_or_default();
            match crate::api::delete_rule_inner(&s, &user, &id).await {
                Ok(_) => back("/ui/alerts", "Rule deleted"),
                Err(e) => back("/ui/alerts", &format!("error:{}", e.1)),
            }
        }
        _ => back("/ui/alerts", "error:unknown action"),
    }
}

async fn invite_page(
    State(s): State<AppState>,
    Path(token): Path<String>,
    axum::extract::Query(q): Q,
) -> Response {
    let row = sqlx::query("SELECT email, role FROM invites WHERE token_hash = $1 AND accepted_at IS NULL AND expires_at > $2")
        .bind(sha256_hex(&token))
        .bind(now_ms())
        .fetch_optional(&s.db)
        .await
        .ok()
        .flatten();
    let Some(row) = row else {
        return back(
            "/ui/login",
            "error:This invite link is invalid or has expired",
        );
    };
    page(
        "Accept invite",
        None,
        flash_of(&q).as_deref(),
        html! {
            div.card style="max-width:420px;margin:60px auto" {
                h1 { "Join Vaka" }
                p { "You're invited as " strong { (row.s("role")) } " with " strong { (row.s("email")) } "." }
                form method="post" {
                    p { input name="name" placeholder="Your name" required style="width:100%"; }
                    p { input type="password" name="password" placeholder="Choose a password (min 12 characters)" minlength="12" required style="width:100%"; }
                    button type="submit" { "Create account" }
                }
            }
        },
    )
}

#[derive(Deserialize)]
struct AcceptForm {
    name: String,
    password: String,
}

async fn accept_invite(
    State(s): State<AppState>,
    headers: HeaderMap,
    Path(token): Path<String>,
    Form(f): Form<AcceptForm>,
) -> Response {
    let to = format!("/ui/invite/{token}");
    if !same_origin(&s, &headers) {
        return StatusCode::FORBIDDEN.into_response();
    }
    if let Some(problem) = auth::password_problem(&f.password) {
        return back(&to, &format!("error:{problem}"));
    }
    let row = sqlx::query("SELECT email, role FROM invites WHERE token_hash = $1 AND accepted_at IS NULL AND expires_at > $2")
        .bind(sha256_hex(&token))
        .bind(now_ms())
        .fetch_optional(&s.db)
        .await
        .ok()
        .flatten();
    let Some(row) = row else {
        return back(
            "/ui/login",
            "error:This invite link is invalid or has expired",
        );
    };
    let role = Role::parse(&row.s("role")).unwrap_or(Role::Viewer);
    // Claim the invite first so two concurrent submissions can't both use it.
    let claimed = sqlx::query(
        "UPDATE invites SET accepted_at = $1 WHERE token_hash = $2 AND accepted_at IS NULL",
    )
    .bind(now_ms())
    .bind(sha256_hex(&token))
    .execute(&s.db)
    .await
    .map(|r| r.rows_affected() == 1)
    .unwrap_or(false);
    if !claimed {
        return back(
            "/ui/login",
            "error:This invite link is invalid or has expired",
        );
    }
    let user_id =
        match auth::create_user(&s, &row.s("email"), f.name.trim(), &f.password, role).await {
            Ok(id) => id,
            Err(_) => {
                return back(
                    "/ui/login",
                    "error:An account with this email already exists; log in instead",
                )
            }
        };
    let Ok(session) = auth::create_session(&s, &user_id).await else {
        return back("/ui/login", "Account created, please log in");
    };
    (
        [(
            header::SET_COOKIE,
            auth::session_cookie(&s, &session, 30 * 86400),
        )],
        Redirect::to("/ui"),
    )
        .into_response()
}

async fn account_page(
    State(s): State<AppState>,
    headers: HeaderMap,
    axum::extract::Query(q): Q,
) -> Response {
    let user = require_user!(s, headers);
    let (name, role) = match &user {
        Principal::User { name, role, .. } => (name.clone(), role.as_str()),
        _ => (String::new(), ""),
    };
    page(
        "Account",
        Some(&user),
        flash_of(&q).as_deref(),
        html! {
            h1 { "Account" }
            p { (name) " · " span.badge { (role) } }
            div.card style="max-width:420px" { form method="post" {
                h2 { "Change password" }
                p { input type="password" name="current" placeholder="Current password" required style="width:100%"; }
                p { input type="password" name="new" placeholder="New password (min 12 characters)" minlength="12" required style="width:100%"; }
                button type="submit" { "Change password" }
            } }
        },
    )
}

#[derive(Deserialize)]
struct PasswordForm {
    current: String,
    new: String,
}

async fn change_password(
    State(s): State<AppState>,
    headers: HeaderMap,
    Form(f): Form<PasswordForm>,
) -> Response {
    let user = require_user!(s, headers);
    if !same_origin(&s, &headers) {
        return StatusCode::FORBIDDEN.into_response();
    }
    let Principal::User { id, .. } = &user else {
        return back("/ui/account", "error:not a user");
    };
    if account_locked("password", id) {
        return back("/ui/account", TOO_MANY);
    }
    let row = sqlx::query("SELECT password_hash FROM users WHERE id = $1")
        .bind(id)
        .fetch_one(&s.db)
        .await;
    let Ok(row) = row else {
        return back("/ui/account", "error:user not found");
    };
    if !auth::verify_password_async(&f.current, &row.s("password_hash")).await {
        account_failed("password", id);
        return back("/ui/account", "error:Current password is wrong");
    }
    if let Some(problem) = auth::password_problem(&f.new) {
        return back("/ui/account", &format!("error:{problem}"));
    }
    let Ok(hash) = auth::hash_password_async(&f.new).await else {
        return back("/ui/account", "error:could not hash password");
    };
    let _ = sqlx::query("UPDATE users SET password_hash = $1 WHERE id = $2")
        .bind(hash)
        .bind(id)
        .execute(&s.db)
        .await;
    // Sign out every other session: a password change is often a response to a compromise.
    let current = headers
        .get_all(header::COOKIE)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .flat_map(|v| v.split(';'))
        .filter_map(|kv| kv.trim().split_once('='))
        .find(|(k, _)| *k == auth::SESSION_COOKIE)
        .map(|(_, v)| sha256_hex(v))
        .unwrap_or_default();
    let _ = sqlx::query("DELETE FROM web_sessions WHERE user_id = $1 AND token_hash != $2")
        .bind(id)
        .bind(current)
        .execute(&s.db)
        .await;
    auth::audit(&s, &user.label(), "change_password", id, "ui").await;
    back(
        "/ui/account",
        "Password changed. Other sessions were signed out.",
    )
}

/// Email an invite link through Resend when configured. Returns whether it was sent.
pub async fn send_invite_email(s: &AppState, to: &str, link: &str) -> bool {
    send_email(s, to, "You're invited to Vaka", &format!("You have been invited to Vaka.\n\nAccept the invite (valid for 7 days):\n{link}\n")).await
}

/// Send a plain-text email through Resend when configured. Returns whether it was sent.
pub async fn send_email(s: &AppState, to: &str, subject: &str, text: &str) -> bool {
    let Some(key) = &s.config.resend_api_key else { return false };
    let res = s
        .http
        .post(format!("{}/emails", s.config.resend_api_url))
        .bearer_auth(key)
        .json(&serde_json::json!({
            "from": s.config.email_from,
            "to": [to],
            "subject": subject,
            "text": text,
        }))
        .send()
        .await;
    match res {
        Ok(r) if r.status().is_success() => true,
        Ok(r) => {
            tracing::warn!(status = %r.status(), "email delivery failed");
            false
        }
        Err(e) => {
            tracing::warn!("email delivery failed: {e}");
            false
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn counts_get_thousands_separators() {
        assert_eq!(fmt_count(0), "0");
        assert_eq!(fmt_count(999), "999");
        assert_eq!(fmt_count(1000), "1,000");
        assert_eq!(fmt_count(1234567), "1,234,567");
    }

    #[test]
    fn slug_pattern_is_valid_for_the_v_flag() {
        assert_eq!(regex_escape("my-app-2"), "my-app-2");
        assert_eq!(regex_escape("a.b(c)"), "a\\.b\\(c\\)");
    }
}
