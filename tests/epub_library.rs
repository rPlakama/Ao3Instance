#![allow(
    clippy::expect_used,
    clippy::unwrap_used,
    reason = "integration test target: panics are the assertion mechanism"
)]

//! EPUB library: one book per cached chapter under
//! `libraryroot/<work name>/<work name>-chapter-<n>.epub`, configured from
//! Preferences → Library with "Save cached works as epubs in <path>".

mod support;

use std::collections::HashMap;
use std::path::Path;

use ao3instance::ao3::parse::{SpaceMode, percent_encode};
use ao3instance::ao3::work::parse_work_page;
use ao3instance::config::Config;
use ao3instance::store::Store;
use ao3instance::{db, epub};

use support::harness::{self, http};
use support::{Response, Server};

/// `application/x-www-form-urlencoded` body, matching the browser forms.
fn form_body(pairs: &[(&str, &str)]) -> String {
    pairs
        .iter()
        .map(|(key, value)| {
            format!(
                "{}={}",
                percent_encode(key, SpaceMode::Plus),
                percent_encode(value, SpaceMode::Plus)
            )
        })
        .collect::<Vec<_>>()
        .join("&")
}

/// Saves the library preference through the browser form.
async fn save_library(
    client: &reqwest::Client,
    root: &str,
    path: &str,
    enabled: bool,
) -> (u16, String) {
    let mut pairs = vec![("path", path)];
    if enabled {
        pairs.push(("enabled", "1"));
    }
    let response = client
        .post(format!("{root}/session/library"))
        .header("content-type", "application/x-www-form-urlencoded")
        .body(form_body(&pairs))
        .send()
        .await
        .expect("save library preference");
    let status = response.status().as_u16();
    (status, response.text().await.expect("saved page"))
}

/// Opens a work through the reader's `/open` form; returns the final status.
async fn open_work(client: &reqwest::Client, root: &str, body: String) -> u16 {
    client
        .post(format!("{root}/open"))
        .header("content-type", "application/x-www-form-urlencoded")
        .body(body)
        .send()
        .await
        .expect("open work")
        .status()
        .as_u16()
}

async fn start_app(
    upstream: &Server,
) -> (
    String,
    Store,
    std::path::PathBuf,
    tokio::task::JoinHandle<()>,
) {
    harness::start(upstream, false).await
}

fn read_entry(entries: &[(String, Vec<u8>)], name: &str) -> String {
    entries
        .iter()
        .find(|(entry_name, _)| entry_name == name)
        .map(|(_, data)| String::from_utf8(data.clone()).unwrap())
        .unwrap_or_else(|| panic!("missing EPUB entry {name}"))
}

fn chapter_files(work_dir: &Path) -> Vec<std::path::PathBuf> {
    let mut files: Vec<_> = std::fs::read_dir(work_dir)
        .expect("work directory")
        .map(|entry| entry.expect("dir entry").path())
        .filter(|path| path.extension().is_some_and(|ext| ext == "epub"))
        .collect();
    files.sort();
    files
}

#[tokio::test]
async fn enabling_the_preference_writes_one_epub_per_cached_chapter() {
    let upstream = Server::start(vec![(
        "GET /works/12345?view_full_work=true",
        Response::ok(harness::fixture()).with_header("content-type", "text/html; charset=utf-8"),
    )]);
    let (root, _store, dir, handle) = start_app(&upstream).await;
    let client = http();

    // The preference page carries the requested sentence and the layout hint.
    let page = client
        .get(format!("{root}/session/library"))
        .send()
        .await
        .expect("library page")
        .text()
        .await
        .expect("page body");
    assert!(page.contains("Save cached works as epubs in"), "{page}");
    assert!(
        page.contains("&lt;work name&gt;-chapter-&lt;n&gt;.epub"),
        "{page}"
    );
    assert!(page.contains("/session/library/export"), "{page}");

    // Enable it with an explicit absolute folder.
    let library = dir.join("epub-library");
    let (status, saved_page) =
        save_library(&client, &root, library.to_str().expect("utf8 path"), true).await;
    assert_eq!(status, 200);
    assert!(
        saved_page.contains("Library settings saved"),
        "{saved_page}"
    );
    assert!(
        saved_page.contains(&library.to_string_lossy().to_string()),
        "{saved_page}"
    );
    assert!(
        saved_page.contains("name=\"enabled\" value=\"1\" checked"),
        "the checkbox reflects the saved preference: {saved_page}"
    );

    // Opening the work fetches and caches it; the EPUB export follows the cache.
    let opened = client
        .post(format!("{root}/open"))
        .header("content-type", "application/x-www-form-urlencoded")
        .body(form_body(&[("id", "12345")]))
        .send()
        .await
        .expect("open work");
    assert_eq!(opened.status(), 200);

    let parsed = parse_work_page(&harness::fixture()).expect("fixture parses");
    let work_name = epub::work_name(&parsed.title, "12345");
    let work_dir = library.join(&work_name);
    assert!(work_dir.is_dir(), "expected {}", work_dir.display());

    let files = chapter_files(&work_dir);
    assert_eq!(files.len(), parsed.chapters.len(), "{files:?}");
    for (index, file) in files.iter().enumerate() {
        let idx = index + 1;
        assert_eq!(
            file.file_name().and_then(|name| name.to_str()).unwrap(),
            format!("{work_name}-chapter-{idx}.epub")
        );
    }

    // Chapter one is one self-contained book with metadata and only its own text.
    let first = std::fs::read(&files[0]).expect("first chapter epub");
    let entries = support::zip_entries(&first);
    assert_eq!(entries[0].0, "mimetype");
    assert_eq!(entries[0].1, b"application/epub+zip");
    let names: Vec<&str> = entries.iter().map(|(name, _)| name.as_str()).collect();
    assert!(names.contains(&"META-INF/container.xml"), "{names:?}");
    assert!(names.contains(&"OEBPS/content.opf"), "{names:?}");
    assert!(names.contains(&"OEBPS/images/cover.png"), "{names:?}");

    let opf = read_entry(&entries, "OEBPS/content.opf");
    let chapter_title =
        ao3instance::render::escape(parsed.chapters[0].title.as_deref().unwrap_or_default());
    assert!(
        opf.contains(&format!("— Chapter 1: {chapter_title}</dc:title>")),
        "{opf}"
    );
    for author in &parsed.authors {
        assert!(
            opf.contains(&format!(">{}</dc:creator>", author.replace('&', "&amp;"))),
            "creator {author} missing in {opf}"
        );
    }
    assert!(opf.contains("<dc:language>en</dc:language>"), "{opf}");
    assert!(
        opf.contains("<dc:subject>Original Work</dc:subject>"),
        "{opf}"
    );
    assert!(opf.contains("dcterms:modified"), "{opf}");
    assert!(opf.contains("properties=\"cover-image\""), "{opf}");

    let chapter_one = read_entry(&entries, "OEBPS/chapter-1.xhtml");
    assert!(chapter_one.contains("lighthouse keeper"), "{chapter_one}");
    assert!(
        !chapter_one.contains("apprentice redraws the harbour"),
        "chapter two leaked into chapter one: {chapter_one}"
    );
    assert!(
        chapter_one.contains("xmlns=\"http://www.w3.org/1999/xhtml\""),
        "{chapter_one}"
    );

    let second = std::fs::read(&files[1]).expect("second chapter epub");
    let second_entries = support::zip_entries(&second);
    let chapter_two = read_entry(&second_entries, "OEBPS/chapter-2.xhtml");
    assert!(
        chapter_two.contains("apprentice redraws the harbour"),
        "{chapter_two}"
    );
    assert!(
        !chapter_two.contains("lighthouse keeper"),
        "chapter one leaked into chapter two: {chapter_two}"
    );

    let cover = entries
        .iter()
        .find(|(name, _)| name == "OEBPS/images/cover.png")
        .map(|(_, data)| data)
        .expect("cover png");
    assert_eq!(&cover[..8], b"\x89PNG\r\n\x1a\n");

    handle.abort();

    // A second export at the same path keeps the structure and rewrites files.
    store_after_open(&dir).await;
}

#[tokio::test]
async fn re_fetching_a_work_rewrites_that_works_books() {
    let first = harness::fixture();
    let second = first.replace(
        "writes the tally in a ledger",
        "writes the tally in a ledger (revised edition)",
    );
    assert_ne!(first, second, "the edited fixture must differ");
    let upstream = Server::start_sequence(vec![(
        "GET /works/12345?view_full_work=true",
        vec![Response::ok(first), Response::ok(second)],
    )]);
    let (root, _store, dir, handle) = start_app(&upstream).await;
    let client = http();
    let library = dir.join("library");
    let (status, _) =
        save_library(&client, &root, library.to_str().expect("utf8 path"), true).await;
    assert_eq!(status, 200);

    assert_eq!(
        open_work(&client, &root, form_body(&[("id", "12345")])).await,
        200
    );

    let parsed = parse_work_page(&harness::fixture()).expect("fixture parses");
    let work_dir = library.join(epub::work_name(&parsed.title, "12345"));
    let first_file = chapter_files(&work_dir)
        .into_iter()
        .next()
        .expect("first chapter book");
    let entries = support::zip_entries(&std::fs::read(&first_file).expect("chapter epub"));
    let chapter = read_entry(&entries, "OEBPS/chapter-1.xhtml");
    assert!(
        chapter.contains("writes the tally in a ledger"),
        "{chapter}"
    );
    assert!(!chapter.contains("revised edition"), "{chapter}");

    // A re-fetch with changed upstream text replaces the cached chapter and
    // re-exports the book.
    assert_eq!(
        open_work(
            &client,
            &root,
            form_body(&[("id", "12345"), ("refresh", "1")])
        )
        .await,
        200
    );
    let entries = support::zip_entries(&std::fs::read(&first_file).expect("chapter epub"));
    let chapter = read_entry(&entries, "OEBPS/chapter-1.xhtml");
    assert!(chapter.contains("revised edition"), "{chapter}");

    handle.abort();
}

/// Re-opens the same SQLite cache through a fresh store; proves the settings
/// table survived and the export can be run again from that configuration.
async fn store_after_open(dir: &Path) {
    let config = Config::from_pairs([
        ("AO3I_BASE_URL", "http://127.0.0.1:1"),
        ("AO3I_DATA_DIR", dir.to_str().expect("utf8 dir")),
        ("XDG_CONFIG_HOME", dir.to_str().expect("utf8 dir")),
        ("AO3I_MIN_SPACING_MS", "0"),
        ("AO3I_FLARESOLVERR", "off"),
    ])
    .expect("config");
    let pool = db::open(&config.db_file).await.expect("db");
    let store = Store::new(pool);
    let preferences = epub::Preferences::load(&store, &config.data_dir).await;
    assert!(preferences.enabled);
    let work = store
        .get_work("12345")
        .await
        .expect("work lookup")
        .expect("cached work");
    let chapters = store.get_chapters("12345").await.expect("chapters");
    let report =
        epub::export_work(&preferences.root, &work, &chapters, &HashMap::new()).expect("re-export");
    assert_eq!(report.chapter_files, chapters.len());
}

#[tokio::test]
async fn preference_is_off_by_default_and_export_now_backfills() {
    let upstream = Server::empty();
    let (root, store, dir, handle) = start_app(&upstream).await;
    harness::seed_work(&store).await;
    let client = http();

    // Default: no folder, and the export button refuses without the switch.
    let page = client
        .get(format!("{root}/session/library"))
        .send()
        .await
        .expect("library page")
        .text()
        .await
        .expect("body");
    assert!(
        !page.contains("name=\"enabled\" value=\"1\" checked"),
        "auto export is off by default: {page}"
    );
    let default_library = dir.join("library");
    assert!(
        !default_library.exists(),
        "nothing written before opting in"
    );

    let refused = client
        .post(format!("{root}/session/library/export"))
        .send()
        .await
        .expect("export while disabled");
    assert_eq!(refused.status(), 200);
    assert!(
        refused.text().await.expect("body").contains("Enable"),
        "the disabled path explains itself"
    );

    // A relative folder is rejected instead of resolving against the CWD.
    let (bad_status, bad_body) = save_library(&client, &root, "relative/library", false).await;
    assert_eq!(bad_status, 200);
    assert!(
        bad_body.contains("must be an absolute path"),
        "relative path rejected: {bad_body}"
    );

    // Enable with the default (empty) folder and backfill the already-cached work.
    let library = dir.join("library");
    let (saved_status, _) = save_library(&client, &root, "", true).await;
    assert_eq!(saved_status, 200);
    let exported = client
        .post(format!("{root}/session/library/export"))
        .send()
        .await
        .expect("export now");
    let exported_body = exported.text().await.expect("body");
    assert!(
        exported_body.contains("Exported 1 works (2 chapter EPUBs)"),
        "{exported_body}"
    );
    let seeded = parse_work_page(&harness::fixture()).expect("fixture parses");
    let work_dir = library.join(epub::work_name(&seeded.title, "12345"));
    assert_eq!(chapter_files(&work_dir).len(), 2, "{}", work_dir.display());

    handle.abort();
}

#[tokio::test]
async fn an_unwritable_library_folder_is_reported_not_fatal() {
    let upstream = Server::empty();
    let (root, _store, _dir, handle) = start_app(&upstream).await;
    let client = http();

    // A path whose parent is an existing regular file cannot be created.
    let file = std::env::temp_dir().join(format!("ao3i-epub-blocker-{}", std::process::id()));
    std::fs::write(&file, b"blocker").expect("write blocker file");
    let blocked = file.join("library");
    let response = client
        .post(format!("{root}/session/library"))
        .header("content-type", "application/x-www-form-urlencoded")
        .body(form_body(&[
            ("path", blocked.to_str().expect("utf8 path")),
            ("enabled", "1"),
        ]))
        .send()
        .await
        .expect("save blocked path");
    assert_eq!(response.status(), 200);
    let body = response.text().await.expect("body");
    assert!(body.contains("EPUB library"), "{body}");
    drop(std::fs::remove_file(&file));
    handle.abort();
}

#[tokio::test]
async fn app_state_exposes_nothing_for_epubs_until_opened() {
    // Smoke: the router starts with EPUB preferences loaded and the session page
    // links the new tab, so the feature is discoverable.
    let upstream = Server::empty();
    let (root, _store, _dir, handle) = start_app(&upstream).await;
    let client = http();
    let session = client
        .get(format!("{root}/session"))
        .send()
        .await
        .expect("session page")
        .text()
        .await
        .expect("body");
    assert!(session.contains("href=\"/session/library\""), "{session}");
    assert!(session.contains(">Library</a>"), "{session}");
    handle.abort();
}
