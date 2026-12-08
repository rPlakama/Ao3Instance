#![allow(
    clippy::expect_used,
    clippy::unwrap_used,
    reason = "integration test target: panics are the assertion mechanism"
)]

//! Image caching: chapter images are fetched once from their third-party hosts,
//! stored locally, served to the reader from `/images/<key>`, and embedded in
//! the per-chapter EPUB books.

mod support;

use std::time::Duration;

use ao3instance::ao3::work::parse_work_page;
use ao3instance::config::Config;
use ao3instance::store::{Store, sha256_hex};
use ao3instance::{db, epub, server};

use support::harness::{self, http};
use support::{Response, Server};

/// A valid 2×2 RGBA PNG; the only thing that matters here is that it is a real
/// image, so the fetcher's magic-byte check accepts it.
const TINY_PNG: &[u8] = &[
    0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a, 0x00, 0x00, 0x00, 0x0d, 0x49, 0x48, 0x44, 0x52,
    0x00, 0x00, 0x00, 0x02, 0x00, 0x00, 0x00, 0x02, 0x08, 0x06, 0x00, 0x00, 0x00, 0x72, 0xb6, 0x0d,
    0x24, 0x00, 0x00, 0x00, 0x14, 0x49, 0x44, 0x41, 0x54, 0x78, 0xda, 0x63, 0xf8, 0xcf, 0xc0, 0xf0,
    0x1f, 0x0c, 0x81, 0x34, 0x10, 0x30, 0xfc, 0x07, 0x00, 0x47, 0xca, 0x08, 0xf8, 0x5b, 0x9a, 0xa4,
    0xbe, 0x00, 0x00, 0x00, 0x00, 0x49, 0x45, 0x4e, 0x44, 0xae, 0x42, 0x60, 0x82,
];

/// Fixture with one valid image and one non-image URL in chapter one.
fn fixture_with_images() -> String {
    harness::fixture().replace(
        "<p>PLACEHOLDER PROSE (chapter one):",
        "<p><img src=\"/images/pic.png\" alt=\"map\">\
         <img src=\"/images/notimage.png\" alt=\"not an image\">\
         PLACEHOLDER PROSE (chapter one):",
    )
}

fn routes() -> Vec<(&'static str, Response)> {
    vec![
        (
            "GET /works/12345?view_full_work=true",
            Response::ok(fixture_with_images())
                .with_header("content-type", "text/html; charset=utf-8"),
        ),
        (
            "GET /images/pic.png",
            Response::new(200)
                .with_body_bytes(TINY_PNG.to_vec())
                .with_header("content-type", "image/png"),
        ),
        (
            "GET /images/notimage.png",
            Response::ok("<html>not an image</html>")
                .with_header("content-type", "text/html; charset=utf-8"),
        ),
    ]
}

async fn post(client: &reqwest::Client, url: String, body: &str) -> reqwest::Response {
    client
        .post(url)
        .header("content-type", "application/x-www-form-urlencoded")
        .body(body.to_string())
        .send()
        .await
        .expect("post form")
}

async fn get_text(client: &reqwest::Client, url: String) -> String {
    let response = client.get(url).send().await.expect("get");
    assert_eq!(response.status(), 200);
    response.text().await.expect("body")
}

fn entry_text(entries: &[(String, Vec<u8>)], name: &str) -> String {
    entries
        .iter()
        .find(|(entry_name, _)| entry_name == name)
        .map(|(_, data)| String::from_utf8(data.clone()).expect("UTF-8 entry"))
        .unwrap_or_else(|| panic!("missing EPUB entry {name}"))
}

fn image_request_count(upstream: &Server, path: &str) -> usize {
    upstream
        .requests()
        .iter()
        .filter(|request| request.path == path)
        .count()
}

#[tokio::test]
async fn images_are_cached_served_locally_and_embedded_in_epubs() {
    let upstream = Server::start(routes());
    let (root, store, dir, handle) = harness::start(&upstream, false).await;
    let client = http();

    // Enable the EPUB library so the image job re-exports books too.
    let library = dir.join("library");
    let saved = post(
        &client,
        format!("{root}/session/library"),
        &support::form_body(&[
            ("path", library.to_str().expect("utf8 path")),
            ("enabled", "1"),
        ]),
    )
    .await;
    assert_eq!(saved.status(), 200);

    let opened = post(&client, format!("{root}/open"), "id=12345").await;
    assert_eq!(
        opened.status(),
        200,
        "the reader opens before images finish"
    );

    let base = upstream.url();
    let key = sha256_hex(format!("{base}/images/pic.png").as_bytes());
    let not_image_key = sha256_hex(format!("{base}/images/notimage.png").as_bytes());

    // The image follow-up runs after the response; wait for its first half.
    let mut cached = false;
    for _ in 0..200 {
        if store.count_images().await.expect("count images") >= 1 {
            cached = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    assert!(cached, "image cache job never stored the valid image");
    assert_eq!(
        store.count_images().await.expect("count images"),
        1,
        "the HTML response was rejected by the image sniff"
    );
    let image = store
        .get_image(&key)
        .await
        .expect("get image")
        .expect("the PNG is cached");
    assert_eq!(image.content_type, "image/png");
    assert_eq!(image.bytes, TINY_PNG);
    assert!(
        store
            .get_image(&not_image_key)
            .await
            .expect("lookup")
            .is_none()
    );

    // The image was fetched exactly once, without the AO3 cookie jar.
    let image_requests: Vec<_> = upstream
        .requests()
        .into_iter()
        .filter(|request| request.path == "/images/pic.png")
        .collect();
    assert_eq!(image_requests.len(), 1, "{image_requests:?}");
    assert!(
        image_requests[0].header("cookie").is_none(),
        "image hosts never receive AO3 cookies"
    );

    // The background re-export embeds the image in chapter one's book.
    let parsed = parse_work_page(&harness::fixture()).expect("fixture parses");
    let work_name = epub::work_name(&parsed.title, "12345");
    let chapter_one = dir
        .join("library")
        .join(&work_name)
        .join(format!("{work_name}-chapter-1.epub"));
    let mut epub_entries = None;
    for _ in 0..200 {
        if let Ok(bytes) = std::fs::read(&chapter_one) {
            let entries = support::zip_entries(&bytes);
            let file = format!("OEBPS/images/{key}.png");
            if entries.iter().any(|(name, _)| name == &file) {
                epub_entries = Some(entries);
                break;
            }
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    let entries = epub_entries.expect("EPUB re-exported with the cached image");
    let names: Vec<&str> = entries.iter().map(|(name, _)| name.as_str()).collect();
    assert!(
        names.contains(&format!("OEBPS/images/{key}.png").as_str()),
        "{names:?}"
    );
    assert!(
        !names.contains(&format!("OEBPS/images/{not_image_key}.png").as_str()),
        "non-image bytes are never packaged: {names:?}"
    );
    let opf = entry_text(&entries, "OEBPS/content.opf");
    assert!(
        opf.contains(&format!(
            "<item id=\"img-1\" href=\"images/{key}.png\" media-type=\"image/png\" />"
        )),
        "{opf}"
    );
    let chapter = entry_text(&entries, "OEBPS/chapter-1.xhtml");
    assert!(
        chapter.contains(&format!("src=\"images/{key}.png\"")) && chapter.contains("alt=\"map\""),
        "{chapter}"
    );
    assert!(
        !chapter.contains("notimage") && !chapter.contains("https://"),
        "uncached/remote images are dropped from the EPUB: {chapter}"
    );

    // The reader points cached images at the local route and leaves uncached
    // ones on their remote URL (the pre-cache behaviour).
    let reader = get_text(&client, format!("{root}/read/12345")).await;
    assert!(
        reader.contains(&format!("src=\"/images/{key}\"")),
        "{reader}"
    );
    assert!(
        reader.contains("src=\"/images/notimage.png\""),
        "uncached image keeps its remote URL: {reader}"
    );

    // The cached bytes are served with a safe, immutable response.
    let response = client
        .get(format!("{root}/images/{key}"))
        .send()
        .await
        .expect("local image");
    assert_eq!(response.status(), 200);
    assert_eq!(
        response
            .headers()
            .get("content-type")
            .and_then(|value| value.to_str().ok()),
        Some("image/png")
    );
    assert!(
        response
            .headers()
            .get("cache-control")
            .and_then(|value| value.to_str().ok())
            .is_some_and(|value| value.contains("immutable"))
    );
    assert_eq!(
        response.bytes().await.expect("image bytes").as_ref(),
        TINY_PNG
    );
    assert_eq!(
        client
            .get(format!("{root}/images/{not_image_key}"))
            .send()
            .await
            .expect("missing image")
            .status(),
        404
    );
    assert_eq!(
        client
            .get(format!("{root}/images/not-a-key"))
            .send()
            .await
            .expect("invalid key")
            .status(),
        404
    );

    // Re-opening a cached work and re-fetching an unchanged work never fetch
    // the image again: the cache is the only source.
    let reopened = post(&client, format!("{root}/open"), "id=12345").await;
    assert_eq!(reopened.status(), 200);
    let refreshed = post(&client, format!("{root}/open"), "id=12345&refresh=1").await;
    assert_eq!(refreshed.status(), 200);
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert_eq!(
        image_request_count(&upstream, "/images/pic.png"),
        1,
        "a cached image is not fetched again"
    );

    // Drop the upstream: reading and serving the image still work offline.
    drop(upstream);
    let offline_reader = get_text(&client, format!("{root}/read/12345")).await;
    assert!(
        offline_reader.contains(&format!("src=\"/images/{key}\"")),
        "{offline_reader}"
    );
    let offline_image = client
        .get(format!("{root}/images/{key}"))
        .send()
        .await
        .expect("offline image");
    assert_eq!(offline_image.status(), 200);
    assert_eq!(
        offline_image.bytes().await.expect("bytes").as_ref(),
        TINY_PNG
    );

    handle.abort();
}

#[tokio::test]
async fn image_caching_can_be_disabled_by_the_operator() {
    let upstream = Server::start(routes());
    let dir = support::temp_dir("images-off");
    let config = Config::from_pairs([
        ("AO3I_BASE_URL", upstream.url().as_str()),
        ("AO3I_DATA_DIR", dir.to_str().expect("utf8 dir")),
        ("XDG_CONFIG_HOME", dir.to_str().expect("utf8 dir")),
        ("AO3I_MIN_SPACING_MS", "0"),
        ("AO3I_FLARESOLVERR", "off"),
        ("AO3I_IMAGE_CACHE", "off"),
        ("AO3I_IMAGE_ALLOW_LOCAL", "1"),
    ])
    .expect("config");
    let pool = db::open(&config.db_file).await.expect("db");
    let store = Store::new(pool);
    let app = server::router(&config, store.clone())
        .await
        .expect("router");
    let (root, handle) = support::serve(app).await;
    let client = http();

    let opened = post(&client, format!("{root}/open"), "id=12345").await;
    assert_eq!(opened.status(), 200);
    tokio::time::sleep(Duration::from_millis(200)).await;

    assert_eq!(store.count_images().await.expect("count"), 0);
    assert_eq!(
        image_request_count(&upstream, "/images/pic.png"),
        0,
        "AO3I_IMAGE_CACHE=off must prevent every image request"
    );

    handle.abort();
}
