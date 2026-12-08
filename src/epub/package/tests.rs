use super::*;
use crate::store::TagGroups;

fn work() -> StoredWork {
    StoredWork {
        ao3_id: "12345".into(),
        title: "The Map & the Mirror".into(),
        authors: vec!["test_author_one".into(), "second_pseud".into()],
        summary: Some("<p>A story about <b>maps</b>.</p>".into()),
        tags: TagGroups {
            fandoms: vec!["Original Work".into()],
            relationships: vec!["A/B".into()],
            characters: vec![],
            additional: vec!["Fluff".into()],
            warnings: vec!["No Archive Warnings Apply".into()],
            categories: vec!["Gen".into()],
        },
        rating: Some("General Audiences".into()),
        language: Some("English".into()),
        published_at: Some("2025-01-02".into()),
        complete: Some(true),
        word_count: Some(1234),
        kudos: Some(7),
        comment_count: Some(2),
        hits: Some(99),
        bookmarks: Some(3),
        chapter_count: 2,
        content_hash: "hash".into(),
        fetched_at: 1_700_000_000,
    }
}

fn chapter() -> StoredChapter {
    StoredChapter {
        idx: 2,
        title: Some("A Map of Small Things".into()),
        body_html: "<p>one<br>two &amp; three&nbsp;four</p>\
                        <p><img src=\"https://example.org/x.png\" alt=\"remote\"></p>"
            .into(),
        notes_html: Some("<p>A note.</p>".into()),
        ao3_chapter_id: Some("9002".into()),
    }
}

fn read_entry(entries: &[(String, Vec<u8>)], name: &str) -> String {
    entries
        .iter()
        .find(|(entry_name, _)| entry_name == name)
        .map(|(_, data)| String::from_utf8(data.clone()).unwrap())
        .unwrap_or_else(|| panic!("missing EPUB entry {name}"))
}

/// Reads the stored entries out of the archive this module just built.
fn archive_entries(archive: &[u8]) -> Vec<(String, Vec<u8>)> {
    let mut entries = Vec::new();
    let mut at = 0;
    while at + 30 <= archive.len() {
        let signature = u32::from_le_bytes([
            archive[at],
            archive[at + 1],
            archive[at + 2],
            archive[at + 3],
        ]);
        if signature != 0x0403_4b50 {
            break;
        }
        let method = u16::from_le_bytes([archive[at + 8], archive[at + 9]]);
        assert_eq!(method, 0, "entries are stored");
        let compressed = u32::from_le_bytes([
            archive[at + 18],
            archive[at + 19],
            archive[at + 20],
            archive[at + 21],
        ]) as usize;
        let name_len = u16::from_le_bytes([archive[at + 26], archive[at + 27]]) as usize;
        let extra_len = u16::from_le_bytes([archive[at + 28], archive[at + 29]]) as usize;
        let name = String::from_utf8(archive[at + 30..at + 30 + name_len].to_vec()).unwrap();
        let data_start = at + 30 + name_len + extra_len;
        entries.push((name, archive[data_start..data_start + compressed].to_vec()));
        at = data_start + compressed;
    }
    entries
}

#[test]
fn package_is_a_well_formed_epub_with_metadata_and_cover() {
    let bytes = chapter_epub(&work(), &chapter(), 1_800_000_000, &HashMap::new());
    let entries = archive_entries(&bytes);

    assert_eq!(entries[0].0, "mimetype");
    assert_eq!(entries[0].1, b"application/epub+zip");
    let names: Vec<&str> = entries.iter().map(|(name, _)| name.as_str()).collect();
    for required in [
        "META-INF/container.xml",
        "OEBPS/content.opf",
        "OEBPS/nav.xhtml",
        "OEBPS/cover.xhtml",
        "OEBPS/titlepage.xhtml",
        "OEBPS/chapter-2.xhtml",
        "OEBPS/images/cover.png",
        "OEBPS/style.css",
    ] {
        assert!(names.contains(&required), "missing {required}: {names:?}");
    }

    let entry = |name: &str| {
        entries
            .iter()
            .find(|(entry_name, _)| entry_name == name)
            .map(|(_, data)| String::from_utf8(data.clone()).unwrap())
            .unwrap()
    };

    let opf = entry("OEBPS/content.opf");
    assert!(opf.contains("<dc:title id=\"title\">The Map &amp; the Mirror — Chapter 2: A Map of Small Things</dc:title>"), "{opf}");
    assert!(
        opf.contains("<dc:creator id=\"creator-1\">test_author_one</dc:creator>"),
        "{opf}"
    );
    assert!(
        opf.contains("<dc:creator id=\"creator-2\">second_pseud</dc:creator>"),
        "{opf}"
    );
    assert!(opf.contains("<dc:language>en</dc:language>"), "{opf}");
    assert!(opf.contains("<dc:subject>Fluff</dc:subject>"), "{opf}");
    assert!(
        opf.contains("<dc:subject>Original Work</dc:subject>"),
        "{opf}"
    );
    assert!(
        opf.contains("<meta property=\"dcterms:modified\">2027-01-15T08:00:00Z</meta>"),
        "{opf}"
    );
    assert!(opf.contains("<dc:date>2025-01-02</dc:date>"), "{opf}");
    assert!(opf.contains("properties=\"cover-image\""), "{opf}");
    assert!(opf.contains("urn:ao3:work:12345:chapter:2"), "{opf}");
    assert!(
        opf.contains("<dc:description>A story about maps.</dc:description>"),
        "{opf}"
    );

    let chapter_html = entry("OEBPS/chapter-2.xhtml");
    assert!(
        chapter_html.contains("<h1>Chapter 2: A Map of Small Things</h1>"),
        "{chapter_html}"
    );
    assert!(
        chapter_html.contains("<br />"),
        "void tags are closed: {chapter_html}"
    );
    assert!(
        chapter_html.contains("&#160;"),
        "named entity converted: {chapter_html}"
    );
    assert!(!chapter_html.contains("&nbsp;"), "{chapter_html}");
    assert!(
        !chapter_html.contains("<img"),
        "remote images dropped: {chapter_html}"
    );
    assert!(chapter_html.contains("<p>A note.</p>"), "{chapter_html}");
    assert!(
        chapter_html.contains("xmlns=\"http://www.w3.org/1999/xhtml\""),
        "{chapter_html}"
    );

    let cover = entries
        .iter()
        .find(|(name, _)| name == "OEBPS/images/cover.png")
        .map(|(_, data)| data)
        .unwrap();
    assert_eq!(&cover[..8], b"\x89PNG\r\n\x1a\n");

    let nav = entry("OEBPS/nav.xhtml");
    assert!(
        nav.contains("<a href=\"chapter-2.xhtml\">Chapter 2: A Map of Small Things</a>"),
        "{nav}"
    );
    assert!(entry("META-INF/container.xml").contains("full-path=\"OEBPS/content.opf\""));
}

#[test]
fn single_chapter_work_uses_the_work_title() {
    let mut work = work();
    work.chapter_count = 1;
    let mut single = chapter();
    single.idx = 1;
    single.title = None;
    let bytes = chapter_epub(&work, &single, 1_800_000_000, &HashMap::new());
    let entries = archive_entries(&bytes);
    let opf = entries
        .iter()
        .find(|(name, _)| name == "OEBPS/content.opf")
        .map(|(_, data)| String::from_utf8(data.clone()).unwrap())
        .unwrap();
    assert!(
        opf.contains("<dc:title id=\"title\">The Map &amp; the Mirror</dc:title>"),
        "{opf}"
    );
    assert!(!opf.contains("Chapter 1"), "{opf}");
}

#[test]
fn cached_images_are_embedded_and_uncached_images_dropped() {
    let cached_key = crate::store::sha256_hex(b"https://example.org/cached.png");
    let unused_key = crate::store::sha256_hex(b"https://example.org/unused.png");
    let mut images = HashMap::new();
    images.insert(
        "https://example.org/cached.png".to_string(),
        EmbeddedImage {
            key: cached_key.clone(),
            media_type: "image/png".into(),
            bytes: super::super::cover::random_cover(3),
        },
    );
    images.insert(
        "https://example.org/unused.png".to_string(),
        EmbeddedImage {
            key: unused_key.clone(),
            media_type: "image/png".into(),
            bytes: super::super::cover::random_cover(4),
        },
    );
    let mut chapter = chapter();
    chapter.body_html = "<p>art</p><p><img src=\"https://example.org/cached.png\" alt=\"map\">\
             <img src=\"https://example.org/missing.png\" alt=\"missing\"></p>"
        .into();

    let bytes = chapter_epub(&work(), &chapter, 1_800_000_000, &images);
    let entries = archive_entries(&bytes);
    let names: Vec<&str> = entries.iter().map(|(name, _)| name.as_str()).collect();
    let cached_file = format!("OEBPS/images/{cached_key}.png");
    assert!(names.contains(&cached_file.as_str()), "{names:?}");
    assert!(
        !names.contains(&format!("OEBPS/images/{unused_key}.png").as_str()),
        "unused images are not packaged: {names:?}"
    );

    let opf = read_entry(&entries, "OEBPS/content.opf");
    assert!(
        opf.contains(&format!(
            "<item id=\"img-1\" href=\"images/{cached_key}.png\" media-type=\"image/png\" />"
        )),
        "{opf}"
    );
    assert!(!opf.contains(&unused_key), "{opf}");

    let html = read_entry(&entries, "OEBPS/chapter-2.xhtml");
    assert!(
        html.contains(&format!(
            "<img src=\"images/{cached_key}.png\" alt=\"map\" />"
        )),
        "{html}"
    );
    assert!(
        !html.contains("missing.png"),
        "uncached image dropped: {html}"
    );
    assert!(!html.contains("https://"), "no remote references: {html}");
}

#[test]
fn xhtml_conversion_handles_quoted_close_brackets() {
    // XML allows `>` inside attribute values; the self-closing slash for a
    // void element must still go to the real tag end.
    let converted = xhtml_fragment(r#"<p>one</p><hr title="a > b"><p>two</p>"#, &HashMap::new());
    assert!(
        converted.contains("<hr title=\"a &gt; b\" />"),
        "{converted}"
    );
    assert!(converted.contains("<p>two</p>"), "{converted}");
    assert!(!converted.contains("&nbsp;"), "{converted}");
}

#[test]
fn unknown_languages_and_missing_dates_stay_well_formed() {
    let mut work = work();
    work.language = Some("Klingon".into());
    work.published_at = Some("sometime".into());
    let bytes = chapter_epub(&work, &chapter(), 1_800_000_000, &HashMap::new());
    let entries = archive_entries(&bytes);
    let opf = entries
        .iter()
        .find(|(name, _)| name == "OEBPS/content.opf")
        .map(|(_, data)| String::from_utf8(data.clone()).unwrap())
        .unwrap();
    assert!(opf.contains("<dc:language>und</dc:language>"), "{opf}");
    assert!(!opf.contains("<dc:date>"), "{opf}");
}
