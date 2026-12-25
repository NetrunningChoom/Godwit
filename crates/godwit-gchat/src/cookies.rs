// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (C) 2026 Godwit contributors
//! The sign-in's cookies as they are now. Google replaces some of them while
//! a session is used, so the ones kept from the sign-in go stale:
//! `Set-Cookie` answers are taken in (as the cookie jar of maugclib does,
//! saved by mautrix-googlechat:
//! <https://github.com/mautrix/googlechat/blob/master/mautrix_googlechat/user.py>),
//! and the short-lived `__Secure-*PSIDTS` ones are asked for again.
//!
//! Renewal ported from Gemini-API (AGPL-3.0,
//! Copyright (C) HanaokaYuzu and contributors):
//! <https://github.com/HanaokaYuzu/Gemini-API/blob/master/src/gemini_webapi/utils/rotate_1psidts.py>.

use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use anyhow::{Context, Result};
use reqwest::header::{self, HeaderMap, HeaderValue};
use tokio::time::Instant;

use crate::session::{self, Saved};

const ROTATE: &str = "https://accounts.google.com/RotateCookies";
/// How often a running session renews, as Gemini-API does.
pub const EVERY: Duration = Duration::from_secs(600);
/// Never renewed again sooner than this (Gemini-API's guard).
const APART: Duration = Duration::from_secs(60);
/// Cookies of Chat's own host, which the accounts host never gets.
const CHAT_ONLY: &[&str] = &["OSID", "COMPASS"];

/// The cookies, shared by everything that sends or receives them.
#[derive(Clone)]
pub struct Jar(Arc<Inner>);

struct Inner {
    saved: Mutex<Saved>,
    changed: tokio::sync::Notify,
    rotated: Mutex<Option<Instant>>,
}

impl Jar {
    pub fn new(saved: Saved) -> Self {
        Self(Arc::new(Inner {
            saved: Mutex::new(saved),
            changed: tokio::sync::Notify::new(),
            rotated: Mutex::new(None),
        }))
    }

    pub fn saved(&self) -> Saved {
        self.0.saved.lock().unwrap_or_else(PoisonError::into_inner).clone()
    }

    /// The `Cookie` header for a request to Chat now.
    pub fn header(&self) -> HeaderValue {
        sensitive(&self.saved())
    }

    /// Waits until there is something new worth keeping.
    pub async fn changed(&self) {
        self.0.changed.notified().await;
    }

    /// Takes in an answer's `Set-Cookie`s: only kept names, and never a
    /// removal (a session Google ended is found by its next request).
    pub fn absorb(&self, headers: &HeaderMap) {
        let mut saved = self.0.saved.lock().unwrap_or_else(PoisonError::into_inner);
        let mut worth_keeping = false;
        for line in headers.get_all(header::SET_COOKIE) {
            let Some((name, value)) = line.to_str().ok().and_then(renewed) else {
                continue;
            };
            match saved.cookies.iter_mut().find(|(n, _)| n == name) {
                Some((_, old)) if old == value => continue,
                Some((_, old)) => *old = value.to_owned(),
                None => saved.cookies.push((name.to_owned(), value.to_owned())),
            }
            // The SIDCC ones change on nearly every answer; they're saved
            // along with the next other change.
            worth_keeping |= !name.ends_with("SIDCC");
        }
        if worth_keeping {
            self.0.changed.notify_one();
        }
    }

    /// Asks Google's accounts host for fresh session cookies.
    pub async fn rotate(&self, http: &reqwest::Client) -> Result<()> {
        {
            let mut last = self.0.rotated.lock().unwrap_or_else(PoisonError::into_inner);
            if last.is_some_and(|at| at.elapsed() < APART) {
                return Ok(());
            }
            *last = Some(Instant::now());
        }
        let mut saved = self.saved();
        if saved.cookie("__Secure-1PSID").is_none() {
            return Ok(());
        }
        saved.cookies.retain(|(name, _)| !CHAT_ONLY.contains(&name.as_str()));
        let request = http
            .post(ROTATE)
            .header(header::COOKIE, sensitive(&saved))
            .header(header::CONTENT_TYPE, "application/json")
            .header(header::ORIGIN, "https://accounts.google.com")
            .body(r#"[000,"-0000000000000000000"]"#);
        let answer = godwit_core::net::stream(crate::api::NET, godwit_core::net::Class::Auth, request)
            .await
            .context("renewing the Chat sign-in")?;
        self.absorb(answer.headers());
        answer.error_for_status().context("renewing the Chat sign-in")?;
        Ok(())
    }
}

fn sensitive(saved: &Saved) -> HeaderValue {
    // Kept values are checked to fit in a header.
    let mut value =
        HeaderValue::from_str(&crate::auth::cookie_header(saved)).unwrap_or_else(|_| HeaderValue::from_static(""));
    value.set_sensitive(true);
    value
}

/// The `(name, value)` a `Set-Cookie` line renews, if it's one to keep.
fn renewed(line: &str) -> Option<(&str, &str)> {
    let mut parts = line.split(';');
    let (name, value) = parts.next()?.split_once('=')?;
    let (name, value) = (name.trim(), value.trim());
    let removal = value == "EXPIRED" || parts.any(|a| a.trim().eq_ignore_ascii_case("max-age=0"));
    (session::KEPT.contains(&name) && !value.is_empty() && !removal && session::valid_value(value))
        .then_some((name, value))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn renewed_cookies_replace_the_kept_ones() {
        let jar = Jar::new(Saved {
            cookies: vec![("SID".into(), "old".into())],
        });
        let mut headers = HeaderMap::new();
        for line in [
            "SID=new; Domain=.google.com; Secure",
            "__Secure-1PSIDTS=fresh; Path=/; HttpOnly",
            "HSID=EXPIRED; Max-Age=0",
            "NID=tracking",
        ] {
            headers.append(header::SET_COOKIE, HeaderValue::from_static(line));
        }
        jar.absorb(&headers);
        assert_eq!(
            jar.saved().cookies,
            [
                ("SID".to_owned(), "new".to_owned()),
                ("__Secure-1PSIDTS".to_owned(), "fresh".to_owned())
            ]
        );
        assert!(jar.header().is_sensitive());
    }
}
