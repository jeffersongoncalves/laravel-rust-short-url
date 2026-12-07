//! Short URLs for Laravel for Rust.
//!
//! [`destination`] builds a link (random or custom key, expiry, visit limit, single use, UTM
//! tags); the provider registers `GET /<prefix>/{key}`, which redirects and records the visit in
//! the background: hashed and anonymized IP, bot, device, browser, OS, referer type, language,
//! UTM tags and geo from CDN headers (all from `laravel-rust-visitor-fingerprint`). The
//! `short-url:prune` command, scheduled daily, deletes visits past the retention period.

use std::time::Duration;

use laravel::config::{Config, Env};
use laravel::console::clap;
use laravel::container::Registrar;
use laravel::db::{Values, col};
use laravel::foundation::ServiceProvider;
use laravel::http::{IntoResponse, Redirect, Request, Response};
use laravel::model::{create, model};
use laravel::time::Timestamp;
use laravel_rust_visitor_fingerprint::{
    RefererDomains, VisitorFingerprintConfig, anonymize_ip, classify_referer, device_type,
    geo_from_headers, hash_ip, is_bot, parse_user_agent, preferred_language,
};
use url::Url;

const UTM_KEYS: [&str; 5] = [
    "utm_source",
    "utm_medium",
    "utm_campaign",
    "utm_term",
    "utm_content",
];
const MAX_KEY_ATTEMPTS: usize = 10;

/// Package config, read from `SHORT_URL_*` env vars.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ShortUrlConfig {
    /// `SHORT_URL_ROUTE_PREFIX`, default empty: links are `/{key}`.
    pub prefix: String,
    /// `SHORT_URL_KEY_LENGTH`, default 7.
    pub key_length: usize,
    /// Words never used or generated as a key (case-insensitive).
    pub blacklist: Vec<String>,
    /// `SHORT_URL_REQUIRED_UTM` (comma separated): UTM tags every link must carry.
    pub required_utm: Vec<String>,
    /// `SHORT_URL_DEFAULT_STATUS_CODE`, default 302.
    pub default_status_code: u16,
    /// `SHORT_URL_VISIT_RETENTION_DAYS`, default 400. `0` keeps visits forever.
    pub retention_days: u64,
}

impl Default for ShortUrlConfig {
    fn default() -> Self {
        Self {
            prefix: String::new(),
            key_length: 7,
            blacklist: [
                "admin",
                "api",
                "login",
                "logout",
                "register",
                "dashboard",
                "settings",
                "app",
                "www",
                "short-url",
            ]
            .map(str::to_owned)
            .to_vec(),
            required_utm: Vec::new(),
            default_status_code: 302,
            retention_days: 400,
        }
    }
}

fn config() -> ShortUrlConfig {
    laravel::config::config()
        .section::<ShortUrlConfig>()
        .clone()
}

/// A short link.
#[model(table = "short_url_urls")]
pub struct ShortUrl {
    pub id: i64,
    pub uuid: String,
    pub user_id: Option<i64>,
    pub url_key: String,
    pub destination_url: String,
    pub title: Option<String>,
    pub notes: Option<String>,
    pub is_enabled: bool,
    pub redirect_status_code: i64,
    pub single_use: bool,
    pub forward_query_params: bool,
    pub strip_utm_from_destination: bool,
    pub max_visits: Option<i64>,
    #[default]
    pub total_visits: i64,
    #[default]
    pub unique_visits: i64,
    #[default]
    pub bot_visits: i64,
    pub expires_at: Option<Timestamp>,
    pub deactivated_at: Option<Timestamp>,
    pub expiration_redirect_url: Option<String>,
    pub utm_source: Option<String>,
    pub utm_medium: Option<String>,
    pub utm_campaign: Option<String>,
    pub utm_term: Option<String>,
    pub utm_content: Option<String>,
    pub track_visits: bool,
    pub track_ip_address: bool,
    pub last_visited_at: Option<Timestamp>,
    pub archived_at: Option<Timestamp>,
    pub created_at: Timestamp,
    pub updated_at: Timestamp,
}

/// One recorded redirect.
#[model(table = "short_url_visits")]
pub struct Visit {
    pub id: i64,
    pub short_url_id: i64,
    pub visited_at: Timestamp,
    pub ip_hash: Option<String>,
    pub ip_anonymized: Option<String>,
    pub device_type: Option<String>,
    pub browser: Option<String>,
    pub browser_version: Option<String>,
    pub operating_system: Option<String>,
    pub operating_system_version: Option<String>,
    pub country: Option<String>,
    pub country_code: Option<String>,
    pub region: Option<String>,
    pub city: Option<String>,
    pub timezone: Option<String>,
    pub referer_url: Option<String>,
    pub referer_host: Option<String>,
    pub referer_type: Option<String>,
    pub browser_language: Option<String>,
    pub utm_source: Option<String>,
    pub utm_medium: Option<String>,
    pub utm_campaign: Option<String>,
    pub utm_term: Option<String>,
    pub utm_content: Option<String>,
    pub is_bot: bool,
    pub is_unique: bool,
    pub created_at: Timestamp,
    pub updated_at: Timestamp,
}

impl ShortUrl {
    /// Find a link by its key.
    ///
    /// # Errors
    ///
    /// Fails when the query fails.
    pub async fn find_by_key(key: &str) -> laravel::Result<Option<Self>> {
        Self::query().filter(Self::url_key.eq(key)).first().await
    }

    /// The public URL, `APP_URL` + prefix + key.
    #[must_use]
    pub fn url(&self) -> String {
        laravel::url::to(&path(&config().prefix, &self.url_key))
    }

    #[must_use]
    pub fn is_expired(&self) -> bool {
        self.expires_at.is_some_and(|at| at <= Timestamp::now())
    }

    /// Enabled, not deactivated, not archived and under its visit limit (expiry aside).
    #[must_use]
    pub fn is_active(&self) -> bool {
        self.is_enabled
            && self.deactivated_at.is_none()
            && self.archived_at.is_none()
            && self.max_visits.is_none_or(|max| self.total_visits < max)
    }

    fn utm(&self) -> [(&'static str, Option<&str>); 5] {
        [
            ("utm_source", self.utm_source.as_deref()),
            ("utm_medium", self.utm_medium.as_deref()),
            ("utm_campaign", self.utm_campaign.as_deref()),
            ("utm_term", self.utm_term.as_deref()),
            ("utm_content", self.utm_content.as_deref()),
        ]
    }

    /// Where a visit lands: the destination, plus the visitor's query string when
    /// `forward_query_params` (minus its UTM tags when `strip_utm_from_destination`), plus the
    /// link's own UTM tags, which win.
    #[must_use]
    pub fn final_url(&self, incoming_query: Option<&str>) -> String {
        let Ok(mut url) = Url::parse(&self.destination_url) else {
            return self.destination_url.clone();
        };
        let own: Vec<(&str, &str)> = self
            .utm()
            .into_iter()
            .filter_map(|(key, value)| Some((key, value.filter(|v| !v.is_empty())?)))
            .collect();
        let forwarded: Vec<(String, String)> = incoming_query
            .filter(|_| self.forward_query_params)
            .map(|query| {
                url::form_urlencoded::parse(query.as_bytes())
                    .into_owned()
                    .filter(|(key, _)| {
                        !(self.strip_utm_from_destination && UTM_KEYS.contains(&key.as_str()))
                            && !own.iter().any(|(own, _)| own == key)
                    })
                    .collect()
            })
            .unwrap_or_default();
        if forwarded.is_empty() && own.is_empty() {
            return self.destination_url.clone();
        }
        {
            let mut pairs = url.query_pairs_mut();
            pairs.extend_pairs(&forwarded);
            pairs.extend_pairs(&own);
        }
        url.into()
    }
}

fn path(prefix: &str, key: &str) -> String {
    match prefix.trim_matches('/') {
        "" => format!("/{key}"),
        prefix => format!("/{prefix}/{key}"),
    }
}

/// Start a link to `url`; finish with [`ShortUrlBuilder::create`].
pub fn destination(url: impl Into<String>) -> ShortUrlBuilder {
    ShortUrlBuilder {
        destination: url.into(),
        key: None,
        title: None,
        notes: None,
        user_id: None,
        expires_at: None,
        expiration_redirect_url: None,
        max_visits: None,
        enabled: true,
        status: None,
        single_use: false,
        forward_query_params: true,
        strip_utm: false,
        utm: Vec::new(),
        track_visits: true,
        track_ip_address: true,
    }
}

/// Link options; see [`destination`].
#[derive(Debug, Clone)]
#[must_use]
pub struct ShortUrlBuilder {
    destination: String,
    key: Option<String>,
    title: Option<String>,
    notes: Option<String>,
    user_id: Option<i64>,
    expires_at: Option<Timestamp>,
    expiration_redirect_url: Option<String>,
    max_visits: Option<i64>,
    enabled: bool,
    status: Option<u16>,
    single_use: bool,
    forward_query_params: bool,
    strip_utm: bool,
    utm: Vec<(String, String)>,
    track_visits: bool,
    track_ip_address: bool,
}

impl ShortUrlBuilder {
    /// A custom key instead of a random one: letters, digits, `-` and `_`, up to 64.
    pub fn key(mut self, key: impl Into<String>) -> Self {
        self.key = Some(key.into());
        self
    }

    pub fn title(mut self, title: impl Into<String>) -> Self {
        self.title = Some(title.into());
        self
    }

    pub fn notes(mut self, notes: impl Into<String>) -> Self {
        self.notes = Some(notes.into());
        self
    }

    pub fn user_id(mut self, id: i64) -> Self {
        self.user_id = Some(id);
        self
    }

    /// After this, visits get `410 Gone`, or go to `redirect_to` when given.
    pub fn expires_at(mut self, at: Timestamp, redirect_to: Option<&str>) -> Self {
        self.expires_at = Some(at);
        self.expiration_redirect_url = redirect_to.map(str::to_owned);
        self
    }

    pub fn max_visits(mut self, max: i64) -> Self {
        self.max_visits = Some(max);
        self
    }

    pub fn enabled(mut self, enabled: bool) -> Self {
        self.enabled = enabled;
        self
    }

    /// 301, 302, 307 or 308 (default `SHORT_URL_DEFAULT_STATUS_CODE`).
    pub fn redirect_status_code(mut self, code: u16) -> Self {
        self.status = Some(code);
        self
    }

    /// The first visit deactivates the link.
    pub fn single_use(mut self) -> Self {
        self.single_use = true;
        self
    }

    /// Forward the visitor's query string (default true).
    pub fn forward_query_params(mut self, forward: bool) -> Self {
        self.forward_query_params = forward;
        self
    }

    /// Drop UTM tags from the forwarded query string.
    pub fn strip_utm_from_destination(mut self) -> Self {
        self.strip_utm = true;
        self
    }

    /// `utm("utm_medium", "email")`: appended to the destination on every visit.
    pub fn utm(mut self, key: impl Into<String>, value: impl Into<String>) -> Self {
        self.utm.push((key.into(), value.into()));
        self
    }

    /// Don't record visits (counters stay at zero).
    pub fn without_tracking(mut self) -> Self {
        self.track_visits = false;
        self
    }

    /// Record visits without IP hash/anonymized IP, so no unique counting.
    pub fn without_ip_address(mut self) -> Self {
        self.track_ip_address = false;
        self
    }

    /// Validate and insert the link.
    ///
    /// # Errors
    ///
    /// `422` for a destination that isn't `http(s)`, an invalid/reserved/taken key, a bad status
    /// code, an unknown UTM tag or a missing required one; otherwise when the database fails.
    pub async fn create(self) -> laravel::Result<ShortUrl> {
        let config = config();
        let invalid = |message: String| laravel::abort_with(422, message);
        if !Url::parse(&self.destination).is_ok_and(|url| matches!(url.scheme(), "http" | "https"))
        {
            return Err(invalid(format!(
                "The destination must be an http(s) URL: {}",
                self.destination
            )));
        }
        let status = self.status.unwrap_or(config.default_status_code);
        if ![301, 302, 307, 308].contains(&status) {
            return Err(invalid(format!("Invalid redirect status code {status}")));
        }
        let mut utm: [Option<String>; 5] = Default::default();
        for (key, value) in self.utm {
            let Some(index) = UTM_KEYS.iter().position(|k| *k == key) else {
                return Err(invalid(format!("Unknown UTM tag {key}")));
            };
            utm[index] = Some(value).filter(|v| !v.is_empty());
        }
        if let Some(missing) = config.required_utm.iter().find(|required| {
            UTM_KEYS
                .iter()
                .position(|k| k == required)
                .is_none_or(|index| utm[index].is_none())
        }) {
            return Err(invalid(format!("The {missing} UTM tag is required")));
        }
        let url_key = match self.key {
            Some(key) => {
                if !is_valid_key(&key) || is_blacklisted(&config, &key) {
                    return Err(invalid(format!("The key {key} can't be used")));
                }
                if ShortUrl::find_by_key(&key).await?.is_some() {
                    return Err(invalid(format!("The key {key} is taken")));
                }
                key
            }
            None => generate_key(&config).await?,
        };
        let [utm_source, utm_medium, utm_campaign, utm_term, utm_content] = utm;
        create!(ShortUrl {
            uuid: laravel::str::uuid().to_string(),
            user_id: self.user_id,
            url_key,
            destination_url: self.destination,
            title: self.title,
            notes: self.notes,
            is_enabled: self.enabled,
            redirect_status_code: i64::from(status),
            single_use: self.single_use,
            forward_query_params: self.forward_query_params,
            strip_utm_from_destination: self.strip_utm,
            max_visits: self.max_visits,
            expires_at: self.expires_at,
            expiration_redirect_url: self.expiration_redirect_url,
            utm_source,
            utm_medium,
            utm_campaign,
            utm_term,
            utm_content,
            track_visits: self.track_visits,
            track_ip_address: self.track_ip_address,
        })
        .await
    }
}

fn is_valid_key(key: &str) -> bool {
    (1..=64).contains(&key.len())
        && key
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
}

fn is_blacklisted(config: &ShortUrlConfig, key: &str) -> bool {
    config
        .blacklist
        .iter()
        .any(|word| word.eq_ignore_ascii_case(key))
}

async fn generate_key(config: &ShortUrlConfig) -> laravel::Result<String> {
    for _ in 0..MAX_KEY_ATTEMPTS {
        let key = laravel::str::random(config.key_length);
        if !is_blacklisted(config, &key) && ShortUrl::find_by_key(&key).await?.is_none() {
            return Ok(key);
        }
    }
    Err(laravel::Error::msg(format!(
        "Unable to generate a unique short URL key after {MAX_KEY_ATTEMPTS} attempts"
    )))
}

/// What the redirect hands to the background tracker (the request is gone by then).
struct Hit {
    short_url_id: i64,
    track_ip_address: bool,
    ip: String,
    user_agent: String,
    referer: Option<String>,
    accept_language: Option<String>,
    host: String,
    query: Option<String>,
    geo: laravel_rust_visitor_fingerprint::GeoLocation,
}

/// `GET /<prefix>/{key}`: `404` for an unknown, disabled, deactivated, archived or used-up link;
/// expired → `410` or its expiration redirect; otherwise redirects with the link's status code
/// and records the visit in the background.
///
/// # Errors
///
/// As above, or when the database fails.
pub async fn redirect(request: Request) -> laravel::Result<Response> {
    let key = request.route("key").unwrap_or_default().to_owned();
    let Some(link) = ShortUrl::find_by_key(&key).await? else {
        return Err(laravel::abort(404));
    };
    if !link.is_active() {
        return Err(laravel::abort(404));
    }
    if link.is_expired() {
        return match &link.expiration_redirect_url {
            Some(url) => Ok(Redirect::to(url.clone()).into_response()),
            None => Err(laravel::abort(410)),
        };
    }
    if link.single_use {
        // Atomic: of two simultaneous first visits, only one gets through.
        let claimed = laravel::db::table("short_url_urls")
            .filter(col("id").eq(link.id) & col("deactivated_at").is_null())
            .update(Values::new().set("deactivated_at", Timestamp::now()))
            .await?;
        if claimed == 0 {
            return Err(laravel::abort(404));
        }
    }

    let query = request.uri().query().map(str::to_owned);
    let target = link.final_url(query.as_deref());
    if link.track_visits {
        let header = |name: &str| request.header(name).map(str::to_owned);
        let hit = Hit {
            short_url_id: link.id,
            track_ip_address: link.track_ip_address,
            ip: request.ip().to_string(),
            user_agent: header("user-agent").unwrap_or_default(),
            referer: header("referer"),
            accept_language: header("accept-language"),
            host: request.host(),
            query,
            geo: geo_from_headers(|name| request.header(name)),
        };
        laravel::task::background(async move { track(hit).await })?;
    }
    let status = u16::try_from(link.redirect_status_code).unwrap_or(302);
    Ok(Redirect::to(target).status(status).into_response())
}

async fn track(hit: Hit) -> laravel::Result<()> {
    let bot = is_bot(&hit.user_agent);
    let agent = parse_user_agent(&hit.user_agent);
    let salt = laravel::config::config()
        .get::<VisitorFingerprintConfig>()
        .map(|c| c.hash_salt.clone())
        .unwrap_or_default();
    let (ip_hash, ip_anonymized) = if hit.track_ip_address && !hit.ip.is_empty() {
        (Some(hash_ip(&hit.ip, &salt)), Some(anonymize_ip(&hit.ip)))
    } else {
        (None, None)
    };
    let unique = !bot
        && match &ip_hash {
            None => true,
            Some(hash) => {
                !Visit::query()
                    .filter(
                        Visit::short_url_id.eq(hit.short_url_id) & Visit::ip_hash.eq(hash.clone()),
                    )
                    .exists()
                    .await?
            }
        };
    let mut utm: [Option<String>; 5] = Default::default();
    if let Some(query) = &hit.query {
        for (key, value) in url::form_urlencoded::parse(query.as_bytes()) {
            if let Some(index) = UTM_KEYS.iter().position(|k| *k == key) {
                utm[index] = Some(value.into_owned());
            }
        }
    }
    let [utm_source, utm_medium, utm_campaign, utm_term, utm_content] = utm;
    let now = Timestamp::now();
    create!(Visit {
        short_url_id: hit.short_url_id,
        visited_at: now,
        ip_hash,
        ip_anonymized,
        device_type: Some(device_type(&hit.user_agent).to_owned()),
        browser: agent.browser.map(str::to_owned),
        browser_version: agent.browser_version,
        operating_system: agent.operating_system.map(str::to_owned),
        operating_system_version: agent.operating_system_version,
        country: hit.geo.country,
        country_code: hit.geo.country_code,
        region: hit.geo.region,
        city: hit.geo.city,
        timezone: hit.geo.timezone,
        referer_host: hit
            .referer
            .as_deref()
            .and_then(|r| Url::parse(r).ok()?.host_str().map(str::to_owned)),
        referer_type: Some(
            classify_referer(
                hit.referer.as_deref(),
                &hit.host,
                &RefererDomains::default()
            )
            .to_owned()
        ),
        referer_url: hit.referer,
        browser_language: preferred_language(hit.accept_language.as_deref()),
        utm_source,
        utm_medium,
        utm_campaign,
        utm_term,
        utm_content,
        is_bot: bot,
        is_unique: unique,
    })
    .await?;

    let link = laravel::db::table("short_url_urls").filter(col("id").eq(hit.short_url_id));
    if bot {
        link.increment("bot_visits", 1).await?;
    } else {
        link.increment("total_visits", 1).await?;
        if unique {
            link.increment("unique_visits", 1).await?;
        }
    }
    link.update(Values::new().set("last_visited_at", now))
        .await?;
    Ok(())
}

/// Delete visits older than `SHORT_URL_VISIT_RETENTION_DAYS` (none when it's `0`). Returns how
/// many there were.
///
/// # Errors
///
/// Fails when the query fails.
pub async fn prune(dry_run: bool) -> laravel::Result<u64> {
    let days = config().retention_days;
    if days == 0 {
        return Ok(0);
    }
    let before = Timestamp::now() - Duration::from_secs(days * 86_400);
    let old = Visit::query().filter(Visit::visited_at.lt(before));
    if dry_run {
        old.count().await
    } else {
        old.delete().await
    }
}

/// `short-url:prune [--dry-run]`.
#[derive(clap::Parser)]
#[command(
    name = "short-url:prune",
    about = "Delete short URL visits past the retention period"
)]
pub struct PruneCommand {
    /// Only count them.
    #[arg(long)]
    dry_run: bool,
}

#[laravel::console::command]
impl PruneCommand {
    async fn handle(self) -> laravel::Result<()> {
        let count = prune(self.dry_run).await?;
        let verb = if self.dry_run { "would be" } else { "were" };
        println!("{count} visit(s) {verb} deleted.");
        Ok(())
    }
}

/// Registers the migration, the redirect route (no middleware group), `short-url:prune` and a
/// daily prune. Register `VisitorFingerprintServiceProvider` too for its IP hash salt.
pub struct ShortUrlServiceProvider;

impl ServiceProvider for ShortUrlServiceProvider {
    fn config(&self, config: &mut Config, env: &Env) {
        let defaults = ShortUrlConfig::default();
        config.set(ShortUrlConfig {
            prefix: env.get("SHORT_URL_ROUTE_PREFIX").unwrap_or_default(),
            key_length: env
                .get("SHORT_URL_KEY_LENGTH")
                .unwrap_or(defaults.key_length)
                .clamp(4, 32),
            required_utm: env
                .get::<String>("SHORT_URL_REQUIRED_UTM")
                .unwrap_or_default()
                .split(',')
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_owned)
                .collect(),
            default_status_code: env
                .get("SHORT_URL_DEFAULT_STATUS_CODE")
                .unwrap_or(defaults.default_status_code),
            retention_days: env
                .get("SHORT_URL_VISIT_RETENTION_DAYS")
                .unwrap_or(defaults.retention_days),
            ..defaults
        });
    }

    fn register(&self, app: &mut Registrar) {
        app.migrations().add(migrations());
        app.commands().add::<PruneCommand>();
        app.schedule()
            .call(async || {
                prune(false).await?;
                Ok(())
            })
            .name("short-url:prune")
            .daily();
        let route = path(&app.config().section::<ShortUrlConfig>().prefix, "{key}");
        app.routing().routes(move |router| {
            router.get(&route, redirect);
        });
    }
}

laravel::db::migrations!(fn migrations = "database/migrations");

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keys_and_paths() {
        assert!(is_valid_key("promo-2026_a"));
        assert!(!is_valid_key("a/b") && !is_valid_key("") && !is_valid_key(&"x".repeat(65)));
        assert!(is_blacklisted(&ShortUrlConfig::default(), "Admin"));
        assert_eq!(path("", "abc"), "/abc");
        assert_eq!(path("/go/", "{key}"), "/go/{key}");
    }
}
