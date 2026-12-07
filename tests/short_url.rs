use std::time::Duration;

use laravel::config::Env;
use laravel::model::update;
use laravel::testing::prelude::*;
use laravel::time::Timestamp;
use laravel_rust_short_url::{ShortUrl, ShortUrlServiceProvider, Visit, destination, prune};
use laravel_rust_visitor_fingerprint::VisitorFingerprintServiceProvider;

fn app(name: &str, extra: &[(&'static str, &'static str)]) -> Application {
    let database = format!("sqlite://target/short-url-{name}.sqlite?mode=rwc");
    let mut env = vec![
        ("APP_ENV".to_owned(), "testing".to_owned()),
        (
            "APP_KEY".to_owned(),
            "base64:AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA=".to_owned(),
        ),
        ("APP_URL".to_owned(), "https://sho.rt".to_owned()),
        ("DB_CONNECTION".to_owned(), "primary".to_owned()),
        ("DATABASE_URL".to_owned(), database),
    ];
    env.extend(
        extra
            .iter()
            .map(|(k, v)| ((*k).to_owned(), (*v).to_owned())),
    );
    Application::configure()
        .replace_env(Env::from_iter(env))
        .with_providers(|providers| {
            providers.add(VisitorFingerprintServiceProvider);
            providers.add(ShortUrlServiceProvider);
        })
        .refresh_database()
        .create()
}

async fn visits(app: &Application, id: i64, expected: usize) -> Vec<Visit> {
    for _ in 0..100 {
        let rows = app
            .scope(async || {
                Visit::query()
                    .filter(Visit::short_url_id.eq(id))
                    .get()
                    .await
            })
            .await
            .unwrap();
        let link = app.scope(async || ShortUrl::find(id).await).await.unwrap();
        if rows.len() >= expected && link.is_some_and(|l| l.last_visited_at.is_some()) {
            return rows;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    panic!("expected {expected} visit(s)");
}

#[tokio::test]
async fn creates_redirects_and_tracks() -> laravel::Result<()> {
    let app = app("track", &[]);
    let link = app
        .scope(async || {
            destination("https://example.com/landing?ref=x")
                .key("promo")
                .utm("utm_medium", "email")
                .create()
                .await
        })
        .await?;
    assert_eq!(app.scope(async || link.url()).await, "https://sho.rt/promo");

    let response = app
        .get("/promo?utm_source=news&utm_medium=sms&page=2")
        .header(
            "user-agent",
            "Mozilla/5.0 (Windows NT 10.0; Win64; x64) Chrome/120.0 Safari/537.36",
        )
        .header("referer", "https://www.google.com/search?q=x")
        .header("accept-language", "pt-BR,pt;q=0.9")
        .header("cf-ipcountry", "BR")
        .await;
    response.assert_status(302);
    response.assert_header(
        "location",
        "https://example.com/landing?ref=x&utm_source=news&page=2&utm_medium=email",
    );
    app.get("/promo")
        .header("user-agent", "Googlebot/2.1")
        .await
        .assert_status(302);

    let rows = visits(&app, link.id, 2).await;
    let human = rows.iter().find(|v| !v.is_bot).expect("a human visit");
    assert!(human.is_unique);
    assert_eq!(human.referer_type.as_deref(), Some("search"));
    assert_eq!(human.referer_host.as_deref(), Some("www.google.com"));
    assert_eq!(human.browser_language.as_deref(), Some("pt-BR"));
    assert_eq!(human.country_code.as_deref(), Some("BR"));
    assert_eq!(human.utm_source.as_deref(), Some("news"));
    assert_eq!(human.ip_hash.as_ref().map(String::len), Some(64));

    let link = app
        .scope(async || ShortUrl::find_by_key("promo").await)
        .await?
        .unwrap();
    assert_eq!(
        (link.total_visits, link.unique_visits, link.bot_visits),
        (1, 1, 1)
    );
    Ok(())
}

#[tokio::test]
async fn availability_rules() -> laravel::Result<()> {
    let app = app("rules", &[("SHORT_URL_ROUTE_PREFIX", "go")]);
    let (expired, gone, once, capped, off) = app
        .scope(async || {
            let past = Timestamp::now() - Duration::from_secs(60);
            let expired = destination("https://a.test")
                .expires_at(past, Some("https://a.test/expired"))
                .create()
                .await?;
            let gone = destination("https://a.test")
                .expires_at(past, None)
                .create()
                .await?;
            let once = destination("https://a.test")
                .single_use()
                .without_tracking()
                .create()
                .await?;
            let mut capped = destination("https://a.test").max_visits(1).create().await?;
            update!(capped { total_visits: 1 }).await?;
            let off = destination("https://a.test")
                .enabled(false)
                .create()
                .await?;
            Ok::<_, laravel::Error>((expired, gone, once, capped, off))
        })
        .await?;
    assert_eq!(once.url_key.len(), 7);

    let get = |key: &str| app.get(format!("/go/{key}"));
    get(&expired.url_key)
        .await
        .assert_header("location", "https://a.test/expired");
    get(&gone.url_key).await.assert_status(410);
    get(&once.url_key).await.assert_status(302);
    get(&once.url_key).await.assert_status(404);
    get(&capped.url_key).await.assert_status(404);
    get(&off.url_key).await.assert_status(404);
    get("missing").await.assert_status(404);
    app.get(format!("/{}", gone.url_key))
        .await
        .assert_status(404);
    Ok(())
}

#[tokio::test]
async fn validation_and_prune() -> laravel::Result<()> {
    let app = app("validate", &[("SHORT_URL_REQUIRED_UTM", "utm_medium")]);
    app.scope(async || {
        assert!(
            destination("javascript:alert(1)")
                .utm("utm_medium", "x")
                .create()
                .await
                .is_err()
        );
        assert!(
            destination("https://a.test").create().await.is_err(),
            "utm_medium is required"
        );
        assert!(
            destination("https://a.test")
                .key("admin")
                .utm("utm_medium", "x")
                .create()
                .await
                .is_err()
        );
        assert!(
            destination("https://a.test")
                .key("a b")
                .utm("utm_medium", "x")
                .create()
                .await
                .is_err()
        );
        let link = destination("https://a.test")
            .key("k")
            .utm("utm_medium", "x")
            .create()
            .await?;
        assert!(
            destination("https://a.test")
                .key("k")
                .utm("utm_medium", "x")
                .create()
                .await
                .is_err()
        );
        assert!(
            destination("https://a.test")
                .redirect_status_code(200)
                .utm("utm_medium", "x")
                .create()
                .await
                .is_err()
        );
        assert_eq!(link.final_url(None), "https://a.test/?utm_medium=x");

        assert_eq!(prune(false).await?, 0);
        Ok(())
    })
    .await
}
