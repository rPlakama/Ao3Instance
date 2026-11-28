#![allow(
    clippy::expect_used,
    clippy::unwrap_used,
    reason = "integration test target: panics are the assertion mechanism"
)]

//! Local search over the cache, and conditional refresh by content hash.

mod support;

use std::time::Duration;

use ao3instance::ao3::work::parse_work_page;
use ao3instance::config::Config;
use ao3instance::store::Store;
use ao3instance::{db, server};
use support::{Response, Server};

fn fixture() -> String {
    std::fs::read_to_string("tests/fixtures/work_full.html").expect("fixture")
}

fn config_for(dir: &std::path::Path, base: &str) -> Config {
    Config::from_pairs([
        ("AO3I_BASE_URL", base),
        ("AO3I_DATA_DIR", dir.to_str().expect("utf8 dir")),
        ("XDG_CONFIG_HOME", dir.to_str().expect("utf8 dir")),
        ("AO3I_MIN_SPACING_MS", "0"),
        ("AO3I_FLARESOLVERR", "off"),
    ])
    .expect("config")
}

fn http() -> reqwest::Client {
    reqwest::Client::builder()
        .timeout(Duration::from_secs(10))
        .build()
        .expect("http")
}

async fn start(
    dir: &std::path::Path,
    upstream: &Server,
) -> (String, Store, tokio::task::JoinHandle<()>) {
    let config = config_for(dir, &upstream.url());
    let pool = db::open(&config.db_file).await.expect("db");
    let store = Store::new(pool);
    let app = server::router(&config, store.clone())
        .await
        .expect("router");
    let (root, handle) = support::serve(app).await;
    (root, store, handle)
}

fn seeded_pages() -> (
    ao3instance::ao3::work::WorkPage,
    ao3instance::ao3::work::WorkPage,
) {
    let mut first = parse_work_page(&fixture()).expect("fixture parses");
    first.ao3_id = "111".into();
    let mut second = first.clone();
    second.ao3_id = "222".into();
    second.title = "Second Story".into();
    second.authors = vec!["otherwriter".into()];
    second.additional_tags = vec!["DistinctiveTag".into()];
    (first, second)
}

#[tokio::test]
async fn search_covers_title_author_and_tags_over_the_cache() {
    let dir = support::temp_dir("search");
    let upstream = Server::empty();
    let (root, store, handle) = start(&dir, &upstream).await;

    let (first, second) = seeded_pages();
    store.upsert_work(&first, "h1").await.expect("seed 1");
    store.upsert_work(&second, "h2").await.expect("seed 2");

    let client = http();
    let by_tag = client
        .get(format!("{root}/search?local=1&q=DistinctiveTag"))
        .send()
        .await
        .expect("search")
        .text()
        .await
        .expect("body");
    assert!(by_tag.contains("Second Story"));
    assert!(
        !by_tag.contains(&first.title),
        "tag hit must exclude the other work"
    );

    let by_author = client
        .get(format!("{root}/search?local=1&q=otherwriter"))
        .send()
        .await
        .expect("search")
        .text()
        .await
        .expect("body");
    assert!(by_author.contains("Second Story"));

    // Blank query and a miss both render the page without results or errors.
    for query in ["?q=", "?q=nothingmatchesthis"] {
        let response = client
            .get(format!("{root}/search?local=1{query}"))
            .send()
            .await
            .expect("search");
        assert_eq!(response.status(), 200);
        let body = response.text().await.expect("body");
        assert!(!body.contains("Second Story"));
    }

    // FTS syntax characters are data, never query syntax.
    let hostile_q = ao3instance::ao3::parse::percent_encode(
        "\"; DROP TABLE works; --",
        ao3instance::ao3::parse::SpaceMode::Plus,
    );
    let hostile = client
        .get(format!("{root}/search?local=1&q={hostile_q}"))
        .send()
        .await
        .expect("search");
    assert_eq!(hostile.status(), 200);
    assert_eq!(store.list_works(10).await.expect("works").len(), 2);

    handle.abort();
    drop(std::fs::remove_dir_all(dir));
}

#[tokio::test]
async fn refresh_with_unchanged_content_only_touches_the_check_time() {
    let original = fixture();
    let upstream = Server::start_sequence(vec![(
        "GET /works/111?view_full_work=true".to_string(),
        vec![
            Response::ok(original.clone()).with_header("content-type", "text/html; charset=utf-8"),
            Response::ok(original).with_header("content-type", "text/html; charset=utf-8"),
        ],
    )]);
    let dir = support::temp_dir("refresh-same");
    let (root, store, handle) = start(&dir, &upstream).await;
    let client = http();

    let opened = client
        .post(format!("{root}/open"))
        .header("content-type", "application/x-www-form-urlencoded")
        .body("id=111")
        .send()
        .await
        .expect("open");
    assert_eq!(opened.status(), 200);
    let before = store.get_work("111").await.expect("work").expect("cached");

    let refreshed = client
        .post(format!("{root}/open"))
        .header("content-type", "application/x-www-form-urlencoded")
        .body("id=111&refresh=1")
        .send()
        .await
        .expect("refresh");
    assert_eq!(refreshed.status(), 200);
    let body = refreshed.text().await.expect("body");
    assert!(
        body.contains("no changes since the cached copy"),
        "refreshed page: {body}"
    );

    let after = store.get_work("111").await.expect("work").expect("cached");
    assert_eq!(after.content_hash, before.content_hash);
    assert!(after.fetched_at >= before.fetched_at);
    assert_eq!(upstream.requests().len(), 2, "exactly open + refresh");

    handle.abort();
    drop(std::fs::remove_dir_all(dir));
}

#[tokio::test]
async fn refresh_with_changed_content_updates_cache_and_search() {
    let original = fixture();
    let changed = original.replace(
        "PLACEHOLDER: The Map and the Mirror",
        "UPDATED: The Map and the Mirror",
    );
    assert_ne!(original, changed, "fixture title must be replaceable");
    let upstream = Server::start_sequence(vec![(
        "GET /works/111?view_full_work=true".to_string(),
        vec![
            Response::ok(original).with_header("content-type", "text/html; charset=utf-8"),
            Response::ok(changed).with_header("content-type", "text/html; charset=utf-8"),
        ],
    )]);
    let dir = support::temp_dir("refresh-updated");
    let (root, store, handle) = start(&dir, &upstream).await;
    let client = http();

    client
        .post(format!("{root}/open"))
        .header("content-type", "application/x-www-form-urlencoded")
        .body("id=111")
        .send()
        .await
        .expect("open");

    let refreshed = client
        .post(format!("{root}/open"))
        .header("content-type", "application/x-www-form-urlencoded")
        .body("id=111&refresh=1")
        .send()
        .await
        .expect("refresh");
    assert_eq!(refreshed.status(), 200);
    let body = refreshed.text().await.expect("body");
    assert!(body.contains("Updated from AO3."), "{body}");
    assert!(body.contains("UPDATED: The Map and the Mirror"), "{body}");

    let stored = store.get_work("111").await.expect("work").expect("cached");
    assert_eq!(stored.title, "UPDATED: The Map and the Mirror");

    // The FTS trigger followed the update.
    let search = client
        .get(format!("{root}/search?local=1&q=UPDATED"))
        .send()
        .await
        .expect("search")
        .text()
        .await
        .expect("body");
    assert!(search.contains("UPDATED: The Map and the Mirror"));
    let stale = client
        .get(format!("{root}/search?local=1&q=PLACEHOLDER"))
        .send()
        .await
        .expect("search")
        .text()
        .await
        .expect("body");
    assert!(
        !stale.contains("PLACEHOLDER:"),
        "old title tokens must leave the index"
    );

    handle.abort();
    drop(std::fs::remove_dir_all(dir));
}

#[tokio::test]
async fn open_splits_nested_chapters_from_unclosed_author_divs_for_chapter_display() {
    let nested_html = r#"<!DOCTYPE html>
    <html><body>
      <dl class="work meta group">
        <dt class="chapters">Chapters:</dt><dd class="chapters">2/2</dd>
      </dl>
      <div class="preface group"><h2 class="title heading">Unclosed Work</h2></div>
      <div id="chapters">
        <div class="chapter" id="chapter-1">
          <div class="chapter preface group">
            <h3 class="title"><a href="/works/333/chapters/5001">Chapter 1</a>: Dawn</h3>
          </div>
          <div class="userstuff module" role="article">
            <h3 class="landmark heading" id="work">Chapter Text</h3>
            <div class="author-box"><p>Chapter one prose.</p>
            <div class="chapter" id="chapter-2">
              <div class="chapter preface group">
                <h3 class="title"><a href="/works/333/chapters/5002">Chapter 2</a>: Dusk</h3>
              </div>
              <div class="userstuff module" role="article">
                <h3 class="landmark heading">Chapter Text</h3>
                <p>Chapter two prose.</p>
              </div>
            </div>
            </div>
          </div>
        </div>
      </div>
    </body></html>"#;

    let upstream = Server::start(vec![(
        "GET /works/333?view_full_work=true".to_string(),
        Response::ok(nested_html).with_header("content-type", "text/html; charset=utf-8"),
    )]);
    let dir = support::temp_dir("nested-chapters");
    let (root, store, handle) = start(&dir, &upstream).await;
    let client = http();

    let opened = client
        .post(format!("{root}/open"))
        .header("content-type", "application/x-www-form-urlencoded")
        .body("id=333")
        .send()
        .await
        .expect("open");
    assert_eq!(opened.status(), 200);
    assert_eq!(store.get_chapters("333").await.expect("chapters").len(), 2);

    let ch1 = client
        .get(format!("{root}/read/333?chapter=1"))
        .send()
        .await
        .expect("ch1")
        .text()
        .await
        .expect("ch1 body");
    assert!(ch1.contains("Chapter one prose."), "{ch1}");
    assert!(
        !ch1.contains("Chapter two prose."),
        "chapter 1 must not leak chapter 2: {ch1}"
    );

    let ch2 = client
        .get(format!("{root}/read/333?chapter=2"))
        .send()
        .await
        .expect("ch2")
        .text()
        .await
        .expect("ch2 body");
    assert!(ch2.contains("Chapter two prose."), "{ch2}");
    assert!(!ch2.contains("Chapter one prose."), "{ch2}");

    handle.abort();
    drop(std::fs::remove_dir_all(dir));
}

#[tokio::test]
async fn partial_work_warns_and_refresh_resplits_even_with_matching_hash() {
    let partial_html = r#"<!DOCTYPE html>
    <html><body>
      <dl class="work meta group">
        <dt class="chapters">Chapters:</dt><dd class="chapters">2/2</dd>
      </dl>
      <div class="preface group"><h2 class="title heading">Partial Work</h2></div>
      <div id="chapters">
        <div class="chapter" id="chapter-1">
          <div class="chapter preface group">
            <h3 class="title"><a href="/works/444/chapters/6001">Chapter 1</a>: First</h3>
          </div>
          <div class="userstuff module" role="article"><p>Only one here.</p></div>
        </div>
      </div>
    </body></html>"#;
    let full_html = fixture();

    let upstream = Server::start_sequence(vec![
        (
            "GET /works/444?view_full_work=true".to_string(),
            vec![
                Response::ok(partial_html).with_header("content-type", "text/html; charset=utf-8"),
                Response::ok(full_html.clone())
                    .with_header("content-type", "text/html; charset=utf-8"),
            ],
        ),
        (
            "GET /works/777?view_full_work=true".to_string(),
            vec![
                Response::ok(full_html.clone())
                    .with_header("content-type", "text/html; charset=utf-8"),
            ],
        ),
    ]);
    let dir = support::temp_dir("partial-refresh");
    let (root, store, handle) = start(&dir, &upstream).await;
    let client = http();

    // Open a partial response: reader warns that only 1 of 2 chapters are cached.
    let opened = client
        .post(format!("{root}/open"))
        .header("content-type", "application/x-www-form-urlencoded")
        .body("id=444")
        .send()
        .await
        .expect("open partial");
    assert_eq!(opened.status(), 200);
    let opened_body = opened.text().await.expect("opened body");
    assert!(
        opened_body.contains("Only 1 of 2 chapters are cached for this work."),
        "{opened_body}"
    );

    // Refreshing with the full work clears the warning and stores both chapters.
    let refreshed = client
        .post(format!("{root}/open"))
        .header("content-type", "application/x-www-form-urlencoded")
        .body("id=444&refresh=1")
        .send()
        .await
        .expect("refresh full");
    assert_eq!(refreshed.status(), 200);
    let refreshed_body = refreshed.text().await.expect("refreshed body");
    assert!(
        !refreshed_body.contains("chapters are cached for this work"),
        "{refreshed_body}"
    );
    assert_eq!(store.get_chapters("444").await.expect("chapters").len(), 2);

    // Even if content_hash already matches, a truncated chapter table is re-split on refresh.
    let mut truncated = parse_work_page(&full_html).expect("fixture parses");
    truncated.ao3_id = "777".into();
    truncated.chapters.truncate(1);
    let full_hash = ao3instance::store::sha256_hex(full_html.as_bytes());
    store
        .upsert_work(&truncated, &full_hash)
        .await
        .expect("seed truncated");

    let resplit = client
        .post(format!("{root}/open"))
        .header("content-type", "application/x-www-form-urlencoded")
        .body("id=777&refresh=1")
        .send()
        .await
        .expect("refresh resplit");
    assert_eq!(resplit.status(), 200);
    let resplit_body = resplit.text().await.expect("resplit body");
    assert!(resplit_body.contains("Updated from AO3."), "{resplit_body}");
    assert_eq!(store.get_chapters("777").await.expect("chapters").len(), 2);

    handle.abort();
    drop(std::fs::remove_dir_all(dir));
}

#[tokio::test]
async fn chapter_alias_resolves_ao3_chapter_id_and_index_and_handles_uncached() {
    let dir = support::temp_dir("chapter-alias");
    let upstream = Server::empty();
    let (root, store, handle) = start(&dir, &upstream).await;

    let mut page = parse_work_page(&fixture()).expect("fixture parses");
    page.ao3_id = "12345".into();
    store.upsert_work(&page, "hash").await.expect("seed");

    let no_redirect = reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(Duration::from_secs(10))
        .build()
        .expect("no redirect client");

    let by_ao3_id = no_redirect
        .get(format!("{root}/works/12345/chapters/78902"))
        .send()
        .await
        .expect("by ao3 chapter id");
    assert!(by_ao3_id.status().is_redirection());
    assert_eq!(
        by_ao3_id
            .headers()
            .get("location")
            .and_then(|v| v.to_str().ok()),
        Some("/read/12345?chapter=2")
    );

    let by_idx = no_redirect
        .get(format!("{root}/works/12345/chapters/2"))
        .send()
        .await
        .expect("by chapter idx");
    assert!(by_idx.status().is_redirection());
    assert_eq!(
        by_idx
            .headers()
            .get("location")
            .and_then(|v| v.to_str().ok()),
        Some("/read/12345?chapter=2")
    );

    let uncached = no_redirect
        .get(format!("{root}/works/99999/chapters/78902"))
        .send()
        .await
        .expect("uncached chapter");
    assert_eq!(uncached.status(), 404);
    let body = uncached.text().await.expect("uncached body");
    assert!(body.contains("Not cached yet"), "{body}");

    handle.abort();
    drop(std::fs::remove_dir_all(dir));
}
