mod common;

use common::{Device, TestServer, config, deletion, id, tag};
use reqwest::{Method, StatusCode};
use serde_json::{Value, json};

const LINK: &str = "0123456789abcdef0123456789abcdef";
const PNG: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa.png";

/// A vault with one note in it. Returns the vault id and the note's file id.
async fn vault_with_note(device: &Device<'_>) -> (String, String) {
    let (vault, file) = (id('a'), id('1'));
    device.create_vault(&vault).await;
    let pushed = device.write(&vault, &file, 0, &tag('1'), b"note").await;
    assert_eq!(pushed["status"], "ok");
    (vault, file)
}

async fn share(device: &Device<'_>, vault: &str, file: &str, link: &str) -> Value {
    let response = device
        .post(
            &format!("/vaults/{vault}/shares"),
            json!({ "file": file, "link": link }),
        )
        .await;
    assert_eq!(response.status(), StatusCode::OK, "share");
    response.json().await.unwrap()
}

async fn publish(device: &Device<'_>, vault: &str, file: &str, body: Value) -> reqwest::Response {
    device
        .request(Method::PUT, &format!("/vaults/{vault}/shares/{file}"))
        .json(&body)
        .send()
        .await
        .unwrap()
}

async fn upload(device: &Device<'_>, vault: &str, file: &str, name: &str, bytes: &'static [u8]) -> StatusCode {
    device
        .request(Method::PUT, &format!("/vaults/{vault}/shares/{file}/assets/{name}"))
        .body(bytes)
        .send()
        .await
        .unwrap()
        .status()
}

fn no_redirects() -> reqwest::Client {
    reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .unwrap()
}

#[tokio::test]
async fn a_shared_note_becomes_a_public_page() {
    let server = TestServer::start().await;
    let device = server.user_with_device("rey").await;
    let (vault, file) = vault_with_note(&device).await;

    let created = share(&device, &vault, &file, LINK).await;
    let share_id = created["id"].as_str().unwrap().to_owned();
    assert_eq!(share_id.len(), 22);
    assert_eq!(created["url"], format!("https://share.test/{share_id}"));
    assert_eq!(created["version"], 0);
    assert_eq!(created["assets"], json!([]));
    // Sharing again changes nothing.
    assert_eq!(share(&device, &vault, &file, LINK).await["id"], share_id.as_str());

    // Nothing is public before a page is published.
    let page = server
        .http
        .get(server.share_url(&format!("/{share_id}")))
        .send()
        .await
        .unwrap();
    assert_eq!(page.status(), StatusCode::NOT_FOUND);

    assert_eq!(upload(&device, &vault, &file, PNG, b"png bytes").await, StatusCode::OK);
    let body = json!({
        "version": 1,
        "title": "Plans <for> the garden",
        "html": format!("<p>Hello <img src=\"{share_id}/a/{PNG}\"></p>"),
        "assets": [PNG],
        "digest": "abc123",
    });
    let published = publish(&device, &vault, &file, body).await;
    assert_eq!(published.status(), StatusCode::OK);
    let published: Value = published.json().await.unwrap();
    assert_eq!(published["version"], 1);
    assert_eq!(published["digest"], "abc123");

    let page = server
        .http
        .get(server.share_url(&format!("/{share_id}")))
        .send()
        .await
        .unwrap();
    assert_eq!(page.status(), StatusCode::OK);
    let headers = page.headers().clone();
    let policy = headers["content-security-policy"].to_str().unwrap();
    assert!(policy.starts_with("default-src 'none'"), "{policy}");
    assert!(!policy.contains("script"), "{policy}");
    assert_eq!(headers["x-robots-tag"], "noindex, nofollow");
    assert_eq!(headers["x-content-type-options"], "nosniff");
    let html = page.text().await.unwrap();
    assert!(html.contains("<title>Plans &lt;for&gt; the garden</title>"), "{html}");
    assert!(html.contains("<p>Hello <img"), "{html}");
    assert!(html.contains("href=\"_/style.css?v="), "{html}");

    let asset = server
        .http
        .get(server.share_url(&format!("/{share_id}/a/{PNG}")))
        .send()
        .await
        .unwrap();
    assert_eq!(asset.status(), StatusCode::OK);
    assert_eq!(asset.headers()["content-type"], "image/png");
    assert!(asset.headers().contains_key("content-security-policy"));
    assert_eq!(asset.bytes().await.unwrap().as_ref(), b"png bytes");

    let listed = device.get_json(&format!("/vaults/{vault}/shares")).await;
    assert_eq!(listed["shares"].as_array().unwrap().len(), 1);
    assert_eq!(listed["shares"][0]["file"], file.as_str());
    let shown = device.get_json(&format!("/vaults/{vault}/shares/{file}")).await;
    assert_eq!(shown["assets"], json!([PNG]));

    // Unsharing takes the page and its files down.
    let removed = device
        .request(Method::DELETE, &format!("/vaults/{vault}/shares/{file}"))
        .send()
        .await
        .unwrap();
    assert_eq!(removed.status(), StatusCode::OK);
    for path in [format!("/{share_id}"), format!("/{share_id}/a/{PNG}")] {
        let gone = server.http.get(server.share_url(&path)).send().await.unwrap();
        assert_eq!(gone.status(), StatusCode::NOT_FOUND, "{path}");
    }
    assert!(!server.dir.path().join("shares").join(&share_id).exists());
    assert_eq!(
        device.get_json(&format!("/vaults/{vault}/shares")).await["shares"],
        json!([])
    );
}

#[tokio::test]
async fn publishing_checks_what_it_is_given() {
    let server = TestServer::start().await;
    let device = server.user_with_device("rey").await;
    let (vault, file) = vault_with_note(&device).await;
    let page = |version: i64, assets: Value| json!({ "version": version, "title": "Note", "html": "<p>x</p>", "assets": assets });

    // Not shared yet.
    let early = publish(&device, &vault, &file, page(1, json!([]))).await;
    assert_eq!(early.status(), StatusCode::NOT_FOUND);
    // A file that does not exist cannot be shared.
    let unknown = device
        .post(
            &format!("/vaults/{vault}/shares"),
            json!({ "file": id('9'), "link": LINK }),
        )
        .await;
    assert_eq!(unknown.status(), StatusCode::NOT_FOUND);

    let share_id = share(&device, &vault, &file, LINK).await["id"]
        .as_str()
        .unwrap()
        .to_owned();

    // A page cannot use a file that was not uploaded.
    let missing = publish(&device, &vault, &file, page(1, json!([PNG]))).await;
    assert_eq!(missing.status(), StatusCode::BAD_REQUEST);
    // Names that could leave the folder, or kinds of file a page has no use for.
    for name in [
        "..%2F..%2Fdockersync.db",
        "evil.html",
        "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa.js",
        "short.png",
    ] {
        assert_eq!(
            upload(&device, &vault, &file, name, b"x").await,
            StatusCode::BAD_REQUEST,
            "{name}"
        );
    }

    assert_eq!(
        publish(&device, &vault, &file, page(3, json!([]))).await.status(),
        StatusCode::OK
    );
    // The same version again is fine: an embedded note may have changed.
    assert_eq!(
        publish(&device, &vault, &file, page(3, json!([]))).await.status(),
        StatusCode::OK
    );
    // A device that was slow to render does not replace a newer page.
    let old = publish(&device, &vault, &file, page(2, json!([]))).await;
    assert_eq!(old.status(), StatusCode::CONFLICT);

    // Files a page no longer uses are removed.
    assert_eq!(upload(&device, &vault, &file, PNG, b"png").await, StatusCode::OK);
    assert_eq!(
        publish(&device, &vault, &file, page(4, json!([PNG]))).await.status(),
        StatusCode::OK
    );
    assert_eq!(
        publish(&device, &vault, &file, page(5, json!([]))).await.status(),
        StatusCode::OK
    );
    let asset = server
        .http
        .get(server.share_url(&format!("/{share_id}/a/{PNG}")))
        .send()
        .await
        .unwrap();
    assert_eq!(asset.status(), StatusCode::NOT_FOUND);

    // Another user cannot see or change the share.
    let other = server.user_with_device("sam").await;
    assert_eq!(
        other.get(&format!("/vaults/{vault}/shares")).await.status(),
        StatusCode::NOT_FOUND
    );
    assert_eq!(
        publish(&other, &vault, &file, page(9, json!([]))).await.status(),
        StatusCode::NOT_FOUND
    );
}

#[tokio::test]
async fn links_between_notes_follow_what_is_shared() {
    let server = TestServer::start().await;
    let device = server.user_with_device("rey").await;
    let (vault, file) = vault_with_note(&device).await;
    let http = no_redirects();
    let link = server.share_url(&format!("/l/{LINK}"));

    // Not shared: a page that says so.
    let before = http.get(&link).send().await.unwrap();
    assert_eq!(before.status(), StatusCode::NOT_FOUND);
    let text = before.text().await.unwrap();
    assert!(text.contains("This note is not currently shared"), "{text}");
    assert!(text.contains("href=\"../_/style.css?v="), "{text}");

    // Shared but nothing published yet: still not shared for readers.
    let share_id = share(&device, &vault, &file, LINK).await["id"]
        .as_str()
        .unwrap()
        .to_owned();
    assert_eq!(http.get(&link).send().await.unwrap().status(), StatusCode::NOT_FOUND);

    let body = json!({ "version": 1, "title": "Note", "html": "<p>x</p>" });
    assert_eq!(publish(&device, &vault, &file, body).await.status(), StatusCode::OK);
    let after = http.get(&link).send().await.unwrap();
    assert_eq!(after.status(), StatusCode::FOUND);
    assert_eq!(after.headers()["location"], format!("../{share_id}"));
    // Followed, it is the page.
    let followed = server.http.get(&link).send().await.unwrap();
    assert_eq!(followed.status(), StatusCode::OK);
    assert!(followed.url().path().ends_with(&share_id));

    // Another vault cannot take over a link that is in use.
    let other = server.user_with_device("sam").await;
    let (other_vault, other_file) = (id('b'), id('2'));
    other.create_vault(&other_vault).await;
    other.write(&other_vault, &other_file, 0, &tag('2'), b"note").await;
    let taken = other
        .post(
            &format!("/vaults/{other_vault}/shares"),
            json!({ "file": other_file, "link": LINK }),
        )
        .await;
    assert_eq!(taken.status(), StatusCode::CONFLICT);

    // Deleting the note ends the share.
    let deleted = device.push(&vault, deletion(&file, 1, &tag('1'))).await;
    assert_eq!(deleted["status"], "ok");
    assert_eq!(http.get(&link).send().await.unwrap().status(), StatusCode::NOT_FOUND);
    let page = server
        .http
        .get(server.share_url(&format!("/{share_id}")))
        .send()
        .await
        .unwrap();
    assert_eq!(page.status(), StatusCode::NOT_FOUND);
    assert_eq!(
        device.get_json(&format!("/vaults/{vault}/shares")).await["shares"],
        json!([])
    );
}

#[tokio::test]
async fn the_share_site_serves_nothing_but_shares() {
    let server = TestServer::start().await;
    let device = server.user_with_device("rey").await;
    let (vault, file) = vault_with_note(&device).await;
    share(&device, &vault, &file, LINK).await;

    // The sync API is not on the share port, with or without a token.
    for path in ["/api/v1/info", "/api/v1/me", &format!("/api/v1/vaults/{vault}/shares")] {
        let response = server
            .http
            .get(server.share_url(path))
            .bearer_auth(&device.token)
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::NOT_FOUND, "{path}");
        assert!(response.text().await.unwrap().contains("Nothing here"));
    }
    // Nor anything else in the data folder.
    for path in [
        "/dockersync.db",
        "/../dockersync.db",
        "/%2e%2e/dockersync.db",
        "/_links",
        &format!("/_links/{LINK}"),
        "/aaaaaaaaaaaaaaaaaaaaaa/a/..%2F..%2F..%2Fdockersync.db",
        "/aaaaaaaaaaaaaaaaaaaaaa/meta.json",
    ] {
        let response = server.http.get(server.share_url(path)).send().await.unwrap();
        assert_eq!(response.status(), StatusCode::NOT_FOUND, "{path}");
    }
    // It only answers reads.
    let post = server.http.post(server.share_url("/l/x")).send().await.unwrap();
    assert_eq!(post.status(), StatusCode::METHOD_NOT_ALLOWED);

    let style = server.http.get(server.share_url("/_/style.css")).send().await.unwrap();
    assert_eq!(style.status(), StatusCode::OK);
    assert_eq!(style.headers()["content-type"], "text/css; charset=utf-8");
    let font = server
        .http
        .get(server.share_url("/_/fonts/geist-latin-wght-normal.woff2"))
        .send()
        .await
        .unwrap();
    assert_eq!(font.status(), StatusCode::OK);
    assert_eq!(font.headers()["content-type"], "font/woff2");
    let health = server.http.get(server.share_url("/_/health")).send().await.unwrap();
    assert_eq!(health.text().await.unwrap(), "ok");
    let robots = server.http.get(server.share_url("/robots.txt")).send().await.unwrap();
    assert!(robots.text().await.unwrap().contains("Disallow: /"));
}

#[tokio::test]
async fn sharing_is_off_without_a_public_address() {
    let dir = tempfile::tempdir().unwrap();
    let mut config = config(&dir);
    config.share_url = None;
    let server = TestServer::start_with(config, dir).await;
    assert!(server.running.share_addr.is_none());
    let device = server.user_with_device("rey").await;
    let (vault, file) = vault_with_note(&device).await;

    assert_eq!(device.get_json("/me").await["share_url"], Value::Null);
    let listed = device.get(&format!("/vaults/{vault}/shares")).await;
    assert_eq!(listed.status(), StatusCode::NOT_FOUND);
    let body: Value = listed.json().await.unwrap();
    assert_eq!(body["error"]["code"], "sharing_off");
    let created = device
        .post(
            &format!("/vaults/{vault}/shares"),
            json!({ "file": file, "link": LINK }),
        )
        .await;
    assert_eq!(created.status(), StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn deleting_a_vault_takes_its_pages_down() {
    let server = TestServer::start().await;
    let device = server.user_with_device("rey").await;
    let (vault, file) = vault_with_note(&device).await;
    let share_id = share(&device, &vault, &file, LINK).await["id"]
        .as_str()
        .unwrap()
        .to_owned();
    let body = json!({ "version": 1, "title": "Note", "html": "<p>x</p>" });
    assert_eq!(publish(&device, &vault, &file, body).await.status(), StatusCode::OK);
    assert_eq!(device.get_json("/me").await["share_url"], "https://share.test");

    let deleted = device
        .request(Method::DELETE, &format!("/vaults/{vault}"))
        .send()
        .await
        .unwrap();
    assert_eq!(deleted.status(), StatusCode::OK);
    let page = server
        .http
        .get(server.share_url(&format!("/{share_id}")))
        .send()
        .await
        .unwrap();
    assert_eq!(page.status(), StatusCode::NOT_FOUND);
    assert!(!server.dir.path().join("shares").join("_links").join(LINK).exists());
}
