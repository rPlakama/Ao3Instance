//! EPUB library for cached works.
//!
//! When the reader enables **Save cached works as epubs in `<path>`**, every
//! work this instance caches is also written to disk as one EPUB per chapter:
//!
//! ```text
//! <path>/<work name>/<work name>-chapter-<n>.epub
//! ```
//!
//! The folder is the AO3 title made filesystem-safe (path separators and other
//! reserved characters become `-`); a title that sanitizes to nothing falls
//! back to `work-<ao3 id>`. A second work whose title collides gets
//! `<folder> [<ao3 id>]`, so two works never share (and prune) one folder. Each
//! file is a self-contained EPUB 3 book with the work's metadata (creators,
//! tags, language, summary, date, source), a random colour cover and that
//! chapter's sanitized text.
//!
//! Export is deliberately local: no upstream request is made, so it cannot add
//! load to AO3 and works offline. AO3 images are not embedded (see
//! [`package`]); the chapter text and its formatting are preserved.

mod checksum;
mod cover;
mod package;
mod zip;

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use crate::error::{Error, Result};
use crate::store::{Store, StoredChapter, StoredWork};

/// Settings keys: one source of truth for load, save and tests.
pub const KEY_ENABLED: &str = "library.epub_enabled";
pub const KEY_ROOT: &str = "library.epub_root";

/// Default library root when the preference is empty.
pub fn default_root(data_dir: &Path) -> PathBuf {
    data_dir.join("library")
}

/// The on-disk EPUB library preference.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Preferences {
    pub enabled: bool,
    /// Absolute library root (`<path>` in the setting's label).
    pub root: PathBuf,
}

impl Preferences {
    /// Loads the saved preference, falling back to disabled + the default path.
    pub async fn load(store: &Store, data_dir: &Path) -> Self {
        let default = default_root(data_dir);
        let enabled = match store.get_setting(KEY_ENABLED).await {
            Ok(Some(value)) => matches!(value.trim(), "1" | "true" | "on" | "yes"),
            Ok(None) => false,
            Err(error) => {
                eprintln!("epub preferences: {error}");
                false
            }
        };
        let root = match store.get_setting(KEY_ROOT).await {
            Ok(Some(raw)) => match resolve_root(&raw, &default) {
                Ok(root) => root,
                Err(error) => {
                    eprintln!("epub preferences: saved folder ignored: {error}");
                    default
                }
            },
            Ok(None) => default,
            Err(error) => {
                eprintln!("epub preferences: {error}");
                default
            }
        };
        Self { enabled, root }
    }

    pub async fn save(&self, store: &Store) -> Result<()> {
        store
            .set_setting(KEY_ENABLED, if self.enabled { "1" } else { "0" })
            .await?;
        store
            .set_setting(KEY_ROOT, &self.root.to_string_lossy())
            .await?;
        Ok(())
    }
}

/// Validates the folder a user typed into the preference.
///
/// An empty value means the default (`<data dir>/library`). The path must be
/// absolute: resolving `~` or relative names here would depend on the service's
/// working directory, which is not something a web form should guess.
pub fn resolve_root(input: &str, default: &Path) -> Result<PathBuf> {
    let trimmed = input.trim();
    if trimmed.is_empty() {
        return Ok(default.to_path_buf());
    }
    if trimmed.contains('\0') {
        return Err(Error::Config(
            "The EPUB library folder contains a NUL byte.".into(),
        ));
    }
    let path = PathBuf::from(trimmed);
    if !path.is_absolute() {
        return Err(Error::Config(
            "The EPUB library folder must be an absolute path, for example \
             /home/you/AO3 library."
                .into(),
        ));
    }
    if path.parent().is_none() {
        return Err(Error::Config(
            "Refusing to use the filesystem root as the EPUB library folder.".into(),
        ));
    }
    Ok(path)
}

/// Creates the library root, rejecting a path that is not a directory.
pub fn prepare_root(root: &Path) -> Result<()> {
    if root.parent().is_none() {
        return Err(Error::Config(
            "Refusing to write EPUBs into the filesystem root.".into(),
        ));
    }
    std::fs::create_dir_all(root)
        .map_err(|error| Error::Io(format!("create EPUB library {}: {error}", root.display())))?;
    if !root.is_dir() {
        return Err(Error::Io(format!(
            "EPUB library {} is not a directory",
            root.display()
        )));
    }
    Ok(())
}

/// A filesystem-safe folder name for a work, derived from its AO3 title.
///
/// The first work with a title gets exactly that folder. A second work whose
/// title collides gets `<name> [<ao3 id>]`, so one export can never delete or
/// overwrite another work's books.
pub fn work_name(title: &str, ao3_id: &str) -> String {
    sanitize_component(title, ao3_id)
}

/// `<work name>-chapter-<n>.epub`.
pub fn chapter_file_name(work_name: &str, chapter_idx: i64) -> String {
    format!("{work_name}-chapter-{chapter_idx}.epub")
}

/// One image ready to be embedded in an EPUB.
///
/// The server builds the map from the image cache (`raw <img src> →
/// EmbeddedImage`), so the packager never does I/O or knows about the store.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EmbeddedImage {
    /// `sha256(resolved URL)`, also the cache key and the file-name stem.
    pub key: String,
    pub media_type: String,
    pub bytes: Vec<u8>,
}

impl EmbeddedImage {
    /// `images/<key>.<ext>` inside the EPUB.
    pub fn file_name(&self) -> String {
        format!(
            "{}.{}",
            self.key,
            crate::images::image_extension(&self.media_type)
        )
    }
}

/// What one work's export produced.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExportReport {
    pub work_dir: PathBuf,
    pub chapter_files: usize,
}

/// Writes one cached work to the library: one EPUB per chapter.
///
/// `images` maps the authored `<img src>` value to a cached image; only images
/// used by a chapter are packaged into that chapter's book. Re-running replaces
/// the chapter files atomically and removes chapter files that no longer exist
/// in the cache (for example after a chapter delete).
pub fn export_work(
    root: &Path,
    work: &StoredWork,
    chapters: &[StoredChapter],
    images: &HashMap<String, EmbeddedImage>,
) -> Result<ExportReport> {
    prepare_root(root)?;
    let preferred = work_name(&work.title, &work.ao3_id);
    if chapters.is_empty() {
        return Ok(ExportReport {
            work_dir: root.join(preferred),
            chapter_files: 0,
        });
    }
    let work_dir = claim_work_dir(root, &preferred, &work.ao3_id)?;
    let name = work_dir
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or(&preferred)
        .to_string();

    let mut ordered: Vec<&StoredChapter> = chapters.iter().collect();
    ordered.sort_by_key(|chapter| chapter.idx);
    let modified = crate::time::now_secs();

    let mut expected = HashSet::new();
    for chapter in ordered {
        let file_name = chapter_file_name(&name, chapter.idx);
        expected.insert(file_name.clone());
        let bytes = package::chapter_epub(work, chapter, modified, images);
        write_atomic(&work_dir.join(&file_name), &bytes)?;
    }
    remove_stale_chapters(&work_dir, &name, &expected)?;

    Ok(ExportReport {
        work_dir,
        chapter_files: expected.len(),
    })
}

/// Hidden marker recording which AO3 work owns a folder. Without it a
/// same-titled work could write into (and prune) another work's books.
const WORK_MARKER: &str = ".ao3-work-id";

/// Finds or creates the folder for this work, disambiguating title collisions.
fn claim_work_dir(root: &Path, preferred: &str, ao3_id: &str) -> Result<PathBuf> {
    for attempt in 0..100 {
        let suffix = if attempt == 0 {
            String::new()
        } else if attempt == 1 {
            format!(" [{}]", sanitize_component(ao3_id, "id"))
        } else {
            format!(" [{} {attempt}]", sanitize_component(ao3_id, "id"))
        };
        let name = truncate_bytes(&format!("{preferred}{suffix}"), 150);
        let candidate = root.join(&name);
        if candidate.is_dir() {
            match std::fs::read_to_string(candidate.join(WORK_MARKER)) {
                Ok(owner) if owner.trim() == ao3_id => return Ok(candidate),
                Ok(_) => continue, // another work owns this folder
                Err(_) => {
                    if !is_dir_empty(&candidate)? {
                        continue;
                    }
                    if claim_marker(&candidate, ao3_id)? {
                        return Ok(candidate);
                    }
                    // Lost an exclusive-create race; re-read the marker.
                }
            }
        } else if candidate.exists() {
            return Err(Error::Io(format!(
                "EPUB library path {} exists and is not a directory",
                candidate.display()
            )));
        } else {
            std::fs::create_dir_all(&candidate)
                .map_err(|error| Error::Io(format!("create {}: {error}", candidate.display())))?;
            if claim_marker(&candidate, ao3_id)? {
                return Ok(candidate);
            }
        }
    }
    Err(Error::Io(format!(
        "could not find a free EPUB library folder for work {ao3_id}"
    )))
}

fn claim_marker(work_dir: &Path, ao3_id: &str) -> Result<bool> {
    use std::io::Write;
    let marker = work_dir.join(WORK_MARKER);
    match std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&marker)
    {
        Ok(mut file) => {
            writeln!(file, "{ao3_id}")
                .map_err(|error| Error::Io(format!("write {}: {error}", marker.display())))?;
            Ok(true)
        }
        Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => Ok(false),
        Err(error) => Err(Error::Io(format!("claim {}: {error}", marker.display()))),
    }
}

fn is_dir_empty(dir: &Path) -> Result<bool> {
    let mut entries = std::fs::read_dir(dir)
        .map_err(|error| Error::Io(format!("read {}: {error}", dir.display())))?;
    Ok(entries.next().is_none())
}

fn remove_stale_chapters(work_dir: &Path, name: &str, expected: &HashSet<String>) -> Result<()> {
    let prefix = format!("{name}-chapter-");
    let entries = std::fs::read_dir(work_dir)
        .map_err(|error| Error::Io(format!("read {}: {error}", work_dir.display())))?;
    for entry in entries {
        let entry =
            entry.map_err(|error| Error::Io(format!("read {}: {error}", work_dir.display())))?;
        let file_name = entry.file_name();
        let Some(file_name) = file_name.to_str() else {
            continue;
        };
        if !file_name.starts_with(&prefix) || !file_name.ends_with(".epub") {
            continue;
        }
        let number = &file_name[prefix.len()..file_name.len() - ".epub".len()];
        if number.chars().all(|ch| ch.is_ascii_digit()) && !expected.contains(file_name) {
            let path = entry.path();
            if entry
                .file_type()
                .map(|kind| kind.is_file())
                .unwrap_or(false)
            {
                std::fs::remove_file(&path).map_err(|error| {
                    Error::Io(format!("remove stale {}: {error}", path.display()))
                })?;
            }
        }
    }
    Ok(())
}

fn write_atomic(path: &Path, bytes: &[u8]) -> Result<()> {
    static SEQ: AtomicU64 = AtomicU64::new(0);
    let sequence = SEQ.fetch_add(1, Ordering::Relaxed);
    let file_name = path
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or("chapter.epub");
    let temporary = path.with_file_name(format!(
        ".{file_name}.{}.{sequence}.tmp",
        std::process::id()
    ));
    std::fs::write(&temporary, bytes)
        .map_err(|error| Error::Io(format!("write {}: {error}", temporary.display())))?;
    if let Err(error) = std::fs::rename(&temporary, path) {
        drop(std::fs::remove_file(&temporary));
        return Err(Error::Io(format!("rename to {}: {error}", path.display())));
    }
    Ok(())
}

/// Makes one path component safe on Linux and Windows alike.
fn sanitize_component(raw: &str, fallback: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    let mut pending_space = false;
    for ch in raw.chars() {
        let mapped = match ch {
            '/' | '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|' => '-',
            ch if ch.is_control() => '-',
            ch => ch,
        };
        if mapped.is_whitespace() {
            pending_space = !out.is_empty();
            continue;
        }
        if pending_space {
            out.push(' ');
            pending_space = false;
        }
        if mapped == '-' {
            if !out.ends_with('-') {
                out.push('-');
            }
        } else {
            out.push(mapped);
        }
    }
    let mut name = out
        .trim()
        .trim_start_matches('.')
        .trim_end_matches(['.', ' ', '-'])
        .to_string();
    if name.is_empty() || name == "." || name == ".." {
        let fallback = fallback.trim();
        name = if fallback.is_empty() {
            "work-unknown".to_string()
        } else {
            format!("work-{fallback}")
        };
    }
    name = truncate_bytes(&name, 100);
    if name.is_empty() {
        name = "work-unknown".to_string();
    }
    if is_windows_reserved(&name) {
        name.insert(0, '_');
    }
    name
}

fn truncate_bytes(name: &str, max: usize) -> String {
    if name.len() <= max {
        return name.to_string();
    }
    let mut end = max;
    while end > 0 && !name.is_char_boundary(end) {
        end -= 1;
    }
    name[..end].trim_end_matches(['.', ' ', '-']).to_string()
}

fn is_windows_reserved(name: &str) -> bool {
    let stem = name.split('.').next().unwrap_or(name).to_ascii_uppercase();
    matches!(stem.as_str(), "CON" | "PRN" | "AUX" | "NUL")
        || ((stem.starts_with("COM") || stem.starts_with("LPT"))
            && stem.len() == 4
            && stem[3..].chars().all(|ch| ch.is_ascii_digit() && ch != '0'))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::TagGroups;

    fn work() -> StoredWork {
        StoredWork {
            ao3_id: "12345".into(),
            title: "The Map: A Mirror / Story".into(),
            authors: vec!["tester".into()],
            summary: Some("<p>Summary.</p>".into()),
            tags: TagGroups {
                fandoms: vec!["Original Work".into()],
                ..TagGroups::default()
            },
            rating: Some("General Audiences".into()),
            language: Some("English".into()),
            published_at: Some("2025-01-02".into()),
            complete: Some(true),
            word_count: Some(100),
            kudos: None,
            comment_count: None,
            hits: None,
            bookmarks: None,
            chapter_count: 3,
            content_hash: "hash".into(),
            fetched_at: 1_700_000_000,
        }
    }

    fn chapter(idx: i64) -> StoredChapter {
        StoredChapter {
            idx,
            title: Some(format!("Title {idx}")),
            body_html: format!("<p>Body {idx}.</p>"),
            notes_html: None,
            ao3_chapter_id: Some(format!("90{idx:03}")),
        }
    }

    fn chapter_file_count(dir: &Path) -> usize {
        std::fs::read_dir(dir)
            .unwrap()
            .map(|entry| entry.unwrap().file_name())
            .filter(|name| name.to_string_lossy().ends_with(".epub"))
            .count()
    }

    fn temp_dir(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("ao3i-epub-{}-{tag}", std::process::id()));
        drop(std::fs::remove_dir_all(&dir));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn work_names_are_filesystem_safe() {
        assert_eq!(
            work_name("The Map: A Mirror / Story", "1"),
            "The Map- A Mirror - Story"
        );
        assert_eq!(work_name("  ...  ", "42"), "work-42");
        assert_eq!(work_name("..", "42"), "work-42");
        assert_eq!(work_name("", ""), "work-unknown");
        assert_eq!(work_name("CON", "1"), "_CON");
        assert!(!work_name("../../etc/passwd", "1").contains('/'));
        assert!(!work_name("a\nb", "1").contains('\n'));
        let long = work_name(&"é".repeat(200), "1");
        assert!(long.len() <= 100, "{} bytes", long.len());
        assert!(std::str::from_utf8(long.as_bytes()).is_ok());
    }

    #[test]
    fn chapter_files_follow_the_requested_scheme() {
        assert_eq!(chapter_file_name("The Map", 3), "The Map-chapter-3.epub");
    }

    #[test]
    fn roots_must_be_absolute_and_not_the_filesystem_root() {
        let default = Path::new("/tmp/data/library");
        assert_eq!(resolve_root("", default).unwrap(), default);
        assert_eq!(
            resolve_root("  /srv/ao3  ", default).unwrap(),
            PathBuf::from("/srv/ao3")
        );
        assert!(resolve_root("relative/library", default).is_err());
        assert!(resolve_root("/", default).is_err());
        assert!(prepare_root(Path::new("/")).is_err());
    }

    #[test]
    fn export_writes_one_epub_per_chapter_and_removes_stale_files() {
        let dir = temp_dir("export");
        let root = dir.join("library");
        let report = export_work(
            &root,
            &work(),
            &[chapter(2), chapter(1), chapter(3)],
            &HashMap::new(),
        )
        .unwrap();
        assert_eq!(report.chapter_files, 3);
        let work_dir = root.join("The Map- A Mirror - Story");
        assert_eq!(report.work_dir, work_dir);

        for idx in 1..=3 {
            let path = work_dir.join(chapter_file_name(&work_name(&work().title, "12345"), idx));
            let bytes = std::fs::read(&path).unwrap();
            assert_eq!(&bytes[..2], b"PK", "{} is a ZIP", path.display());
        }
        let files: Vec<String> = std::fs::read_dir(&work_dir)
            .unwrap()
            .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
            .filter(|name| name.ends_with(".epub"))
            .collect();
        assert_eq!(files.len(), 3, "{files:?}");
        assert_eq!(
            std::fs::read_to_string(work_dir.join(WORK_MARKER))
                .unwrap()
                .trim(),
            "12345",
            "the folder records which work owns it"
        );

        // A shorter work removes chapter 3's old book.
        let report =
            export_work(&root, &work(), &[chapter(1), chapter(2)], &HashMap::new()).unwrap();
        assert_eq!(report.chapter_files, 2);
        let stale = work_dir.join(chapter_file_name(&work_name(&work().title, "12345"), 3));
        assert!(!stale.exists(), "stale chapter removed");
        // Unrelated files stay put.
        std::fs::write(work_dir.join("keep.txt"), b"keep").unwrap();
        export_work(&root, &work(), &[chapter(1)], &HashMap::new()).unwrap();
        assert!(work_dir.join("keep.txt").exists());

        drop(std::fs::remove_dir_all(&dir));
    }

    #[test]
    fn same_titled_works_never_share_a_folder() {
        let dir = temp_dir("collision");
        let root = dir.join("library");
        let mut first = work();
        first.ao3_id = "111".into();
        first.chapter_count = 1;
        let mut second = work();
        second.ao3_id = "222".into();
        second.chapter_count = 1;

        // A pre-existing empty folder is claimed by the first export.
        let preferred = work_name(&first.title, &first.ao3_id);
        std::fs::create_dir_all(root.join(&preferred)).unwrap();
        let first_report = export_work(&root, &first, &[chapter(1)], &HashMap::new()).unwrap();
        assert_eq!(first_report.work_dir, root.join(&preferred));
        assert_eq!(
            std::fs::read_to_string(first_report.work_dir.join(WORK_MARKER))
                .unwrap()
                .trim(),
            "111"
        );

        let second_report = export_work(&root, &second, &[chapter(1)], &HashMap::new()).unwrap();
        assert_ne!(first_report.work_dir, second_report.work_dir);
        assert!(
            second_report
                .work_dir
                .file_name()
                .unwrap()
                .to_string_lossy()
                .contains("222"),
            "collision folder is disambiguated: {}",
            second_report.work_dir.display()
        );
        assert_eq!(
            std::fs::read_to_string(second_report.work_dir.join(WORK_MARKER))
                .unwrap()
                .trim(),
            "222"
        );
        assert_eq!(
            chapter_file_count(&first_report.work_dir),
            1,
            "the first work keeps its book"
        );
        assert_eq!(chapter_file_count(&second_report.work_dir), 1);

        // Re-exporting the first work must not prune the second work's books.
        export_work(&root, &first, &[chapter(1)], &HashMap::new()).unwrap();
        assert_eq!(chapter_file_count(&second_report.work_dir), 1);
        assert_eq!(
            std::fs::read_to_string(second_report.work_dir.join(WORK_MARKER))
                .unwrap()
                .trim(),
            "222"
        );

        drop(std::fs::remove_dir_all(&dir));
    }

    #[test]
    fn empty_work_writes_nothing() {
        let dir = temp_dir("empty");
        let report = export_work(&dir, &work(), &[], &HashMap::new()).unwrap();
        assert_eq!(report.chapter_files, 0);
        assert!(!report.work_dir.exists());
        drop(std::fs::remove_dir_all(&dir));
    }

    #[tokio::test]
    async fn preferences_round_trip_through_the_settings_table() {
        let dir = temp_dir("prefs");
        let pool = crate::db::open(&dir.join("test.db")).await.unwrap();
        let store = Store::new(pool);

        let loaded = Preferences::load(&store, &dir).await;
        assert!(!loaded.enabled);
        assert_eq!(loaded.root, default_root(&dir));

        let saved = Preferences {
            enabled: true,
            root: dir.join("books"),
        };
        saved.save(&store).await.unwrap();
        let reloaded = Preferences::load(&store, &dir).await;
        assert_eq!(reloaded, saved);

        // A relative saved value is ignored instead of escaping the data dir.
        store.set_setting(KEY_ROOT, "relative/books").await.unwrap();
        let fallback = Preferences::load(&store, &dir).await;
        assert_eq!(fallback.root, default_root(&dir));

        drop(std::fs::remove_dir_all(&dir));
    }
}
