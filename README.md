![Laravel Rust Short URL](banners/laravel-rust-short-url.png)

# Laravel Rust Short URL

[![Release](https://img.shields.io/github/v/release/jeffersongoncalves/laravel-rust-short-url?style=flat-square)](https://github.com/jeffersongoncalves/laravel-rust-short-url/releases)
[![Tests](https://img.shields.io/github/actions/workflow/status/jeffersongoncalves/laravel-rust-short-url/tests.yml?branch=main&label=tests&style=flat-square)](https://github.com/jeffersongoncalves/laravel-rust-short-url/actions/workflows/tests.yml)
[![License](https://img.shields.io/github/license/jeffersongoncalves/laravel-rust-short-url?style=flat-square)](LICENSE.md)

Short URLs for [Laravel for Rust](https://laravel.com/rust):

- **Links:** random (7 chars, reserved words skipped) or custom keys, title/notes, owner id, enable/disable.
- **Availability:** expiry (`410 Gone` or a fallback redirect), visit limit, single-use links (atomic: two simultaneous first visits can't both pass), 301/302/307/308.
- **Destination:** forwards the visitor's query string (optionally without its UTM tags) and appends the link's own UTM tags; required UTM tags per app.
- **Visit tracking**, in the background after the redirect: hashed + anonymized IP, unique visits, bots, device, browser, OS, referer type (search/social/email/internal/direct), language, UTM tags and country/city from Cloudflare/CloudFront headers, via [laravel-rust-visitor-fingerprint](https://github.com/jeffersongoncalves/laravel-rust-visitor-fingerprint). Counters: total, unique and bot visits.
- **Retention:** `short-url:prune`, scheduled daily, deletes visits older than 400 days.

Rust port of [jeffersongoncalves/laravel-short-url](https://github.com/jeffersongoncalves/laravel-short-url), **core only**. Not ported yet (later releases): custom domains, password and warning pages, targeting/A-B rotation/geo-fencing, tracking pixels and interstitials, analytics and conversion API forwarding, importers, alerts and scheduled reports, daily stats aggregation, tenancy and plan limits, ClickHouse and Redis counter buffering, Safe Browsing, QR codes, rate limiting and VPN blocking.

> Laravel for Rust is in beta (0.x). This crate follows it and may break with it until 1.0.

## Installation

```toml
[dependencies]
laravel-rust-short-url = { git = "https://github.com/jeffersongoncalves/laravel-rust-short-url" }
laravel-rust-visitor-fingerprint = { git = "https://github.com/jeffersongoncalves/laravel-rust-visitor-fingerprint" }
```

```rust
providers.add(laravel_rust_visitor_fingerprint::VisitorFingerprintServiceProvider);
providers.add(laravel_rust_short_url::ShortUrlServiceProvider);
```

The provider registers the migration (`short_url_urls`, `short_url_visits`), the `GET /<prefix>/{key}` route (no middleware group), the prune command and its daily schedule. Run the app's migrations.

| Env | Default | |
|---|---|---|
| `SHORT_URL_ROUTE_PREFIX` | empty | Links at `/{key}`; `go` → `/go/{key}` |
| `SHORT_URL_KEY_LENGTH` | `7` | Random key length (4–32) |
| `SHORT_URL_REQUIRED_UTM` | empty | Comma-separated UTM tags every link must carry, e.g. `utm_medium` |
| `SHORT_URL_DEFAULT_STATUS_CODE` | `302` | 301, 302, 307 or 308 |
| `SHORT_URL_VISIT_RETENTION_DAYS` | `400` | `0` keeps visits forever |

IP hashes use `VISITOR_FINGERPRINT_HASH_SALT` (falls back to `APP_KEY`). The key blacklist lives in `ShortUrlConfig::blacklist`.

## Usage

```rust
use laravel_rust_short_url::{ShortUrl, Visit, destination};

let link = destination("https://example.com/launch")
    .key("launch")                       // or a random key
    .utm("utm_medium", "email")
    .expires_at(friday, Some("https://example.com/over"))
    .max_visits(1_000)
    .create()
    .await?;

link.url();                              // https://your.app/launch
link.total_visits; link.unique_visits; link.bot_visits;

ShortUrl::find_by_key("launch").await?;
Visit::query().filter(Visit::short_url_id.eq(link.id)).get().await?;
```

Builder options: `key`, `title`, `notes`, `user_id`, `expires_at(at, redirect_to)`, `max_visits`, `enabled`, `redirect_status_code`, `single_use`, `forward_query_params`, `strip_utm_from_destination`, `utm`, `without_tracking`, `without_ip_address`.

## Errors

`create` returns a `422` error for a destination that isn't `http(s)`, an invalid, reserved or taken key, a bad status code, or an unknown or missing required UTM tag. The redirect answers `404` for unknown, disabled, deactivated, archived, used-up or already-used single-use links, and `410` for expired links without a fallback.

## Testing

```bash
cargo test
```

## License

The MIT License (MIT). See [LICENSE](LICENSE.md).
