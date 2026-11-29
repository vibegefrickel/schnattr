//! Names for phone numbers and e-mail addresses from the macOS Contacts database
//! (`~/Library/Application Support/AddressBook/**/AddressBook-v22.abcddb`, readable with Full
//! Disk Access). The daemon loads them at its start. When the database files change, it loads
//! them again.

use std::{
    collections::HashMap,
    path::PathBuf,
    sync::{Arc, RwLock},
    time::SystemTime,
};

use anyhow::Result;
use sqlx::{
    Row,
    sqlite::{SqliteConnectOptions, SqlitePool},
};

use crate::{adapters::common, macos, paths::home_dir};

/// One thumbnail shared by every key it is reachable under.
type Photo = Arc<[u8]>;

/// A database, its modification time and the one of its WAL file.
type Stamp = (PathBuf, Option<SystemTime>, Option<SystemTime>);

#[derive(Default, Debug)]
struct Book {
    by_key: HashMap<String, String>,
    by_suffix: HashMap<String, String>,
    /// Contact thumbnails (JPEG/PNG bytes) by the same keys as the names.
    photo_by_key: HashMap<String, Photo>,
    photo_by_suffix: HashMap<String, Photo>,
    entries: usize,
}

/// Interior mutability, so that adapters keep a plain `Arc<Contacts>` while the daemon reloads
/// it.
#[derive(Default, Debug)]
pub(crate) struct Contacts {
    book: RwLock<Book>,
    /// The modification times of the databases that the last load read, and of their WAL files,
    /// to notice changes cheaply.
    loaded_from: RwLock<Vec<Stamp>>,
}

impl Contacts {
    pub(crate) async fn load() -> Self {
        let c = Self::default();
        c.reload().await;
        c
    }

    /// Entries in the current book.
    pub(crate) fn entries(&self) -> usize {
        self.read().entries
    }

    /// Read every database again. The previous book stays in place until the new one is
    /// complete.
    pub(crate) async fn reload(&self) {
        self.reload_from(db_paths()).await;
    }

    /// `reload` from the given databases.
    async fn reload_from(&self, dbs: Vec<PathBuf>) {
        let mut book = Book::default();
        let mut sources = Vec::new();
        for db in dbs {
            match book.load_db(&db).await {
                Ok(n) => tracing::debug!("contacts: {n} entries from {}", db.display()),
                Err(e) if macos::open_denied(&e, &db) => warn_denied(&db),
                Err(e) => tracing::debug!("contacts: skip {}: {e}", db.display()),
            }
            sources.push(stamp(db));
        }
        *self
            .book
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = book;
        *self
            .loaded_from
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = sources;
    }

    /// Whether a database changed (or appeared) since the last load.
    pub(crate) fn stale(&self) -> bool {
        self.stale_against(db_paths())
    }

    /// `stale` against the given databases.
    fn stale_against(&self, dbs: Vec<PathBuf>) -> bool {
        let loaded = self
            .loaded_from
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let current: Vec<Stamp> = dbs.into_iter().map(stamp).collect();
        *loaded != current
    }

    fn read(&self) -> std::sync::RwLockReadGuard<'_, Book> {
        self.book
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// Name for a phone number (any formatting, with or without country code) or e-mail address.
    pub(crate) fn name_for(&self, handle: &str) -> Option<String> {
        self.read().name_for(handle)
    }

    /// `name_for` with the handle itself as fallback.
    pub(crate) fn display(&self, handle: &str) -> String {
        self.name_for(handle).unwrap_or_else(|| handle.to_owned())
    }

    /// Contact picture for a phone number or e-mail address.
    pub(crate) fn photo_for(&self, handle: &str) -> Option<Photo> {
        self.read().photo_for(handle)
    }

    /// The contact picture written once under `<media_dir>/avatars/`, for the TUI to show.
    pub(crate) fn photo_file(&self, handle: &str, media_dir: &std::path::Path) -> Option<PathBuf> {
        common::cache_picture(media_dir, "contact", &self.photo_for(handle)?)
    }
}

#[cfg(test)]
impl Contacts {
    /// A book entry for adapter tests: `handle` (phone number or e-mail) is known as `name`.
    pub(crate) fn insert(&self, handle: &str, name: &str) {
        let mut book = self
            .book
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if handle.contains('@') {
            book.by_key.insert(handle.to_lowercase(), name.to_owned());
        } else {
            let digits = normalize_phone(handle);
            if let Some(suffix) = suffix_key(&digits) {
                book.by_suffix.insert(suffix, name.to_owned());
            }
            book.by_key.insert(digits, name.to_owned());
        }
        book.entries += 1;
    }
}

/// Without Full Disk Access, every name silently becomes a number. Say why, once per load.
fn warn_denied(db: &std::path::Path) {
    tracing::warn!(
        "contacts: {} ({}). Names fall back to phone numbers and addresses.",
        macos::full_disk_access_hint("Contacts"),
        db.display()
    );
}

/// The picture in the Core Data form for data that can live outside the database. The form is
/// `0x01` and the bytes, or `0x02`, the id of a file in
/// `.AddressBook-v22_SUPPORT/_EXTERNAL_DATA/` next to `db`, and a NUL. Anything else is the
/// picture itself. If the marker stays, no decoder can read the picture.
fn photo_bytes(stored: Vec<u8>, db: &std::path::Path) -> Option<Vec<u8>> {
    let bytes = match stored.split_first() {
        Some((1, bytes)) => bytes.to_vec(),
        Some((2, reference)) => {
            let id = std::str::from_utf8(reference).ok()?.trim_end_matches('\0');
            // An id only, never a path: the function reads nothing outside the support directory.
            if id.is_empty() || !id.chars().all(|c| c.is_ascii_hexdigit() || c == '-') {
                return None;
            }
            let support = db.parent()?.join(".AddressBook-v22_SUPPORT/_EXTERNAL_DATA");
            std::fs::read(support.join(id)).ok()?
        }
        _ => stored,
    };
    (!bytes.is_empty()).then_some(bytes)
}

fn mtime(p: &std::path::Path) -> Option<SystemTime> {
    std::fs::metadata(p).and_then(|m| m.modified()).ok()
}

/// Core Data writes a new or renamed contact into `<db>-wal` first, and `db` changes only at a
/// checkpoint. So the stamp holds both times.
fn stamp(db: PathBuf) -> Stamp {
    let main = mtime(&db);
    let wal = mtime(&wal_path(&db));
    (db, main, wal)
}

/// The WAL file of SQLite next to `db`.
fn wal_path(db: &std::path::Path) -> PathBuf {
    let mut wal = db.as_os_str().to_owned();
    wal.push("-wal");
    wal.into()
}

impl Book {
    async fn load_db(&mut self, path: &PathBuf) -> Result<usize> {
        let opts = SqliteConnectOptions::new().filename(path).read_only(true);
        let pool = SqlitePool::connect_with(opts).await?;
        let rows = sqlx::query(
            "SELECT r.ZFIRSTNAME AS first, r.ZLASTNAME AS last, r.ZORGANIZATION AS org, r.ZNICKNAME AS nick,
                    p.ZFULLNUMBER AS number, NULL AS email, r.ZTHUMBNAILIMAGEDATA AS photo
             FROM ZABCDPHONENUMBER p JOIN ZABCDRECORD r ON r.Z_PK = p.ZOWNER
             UNION ALL
             SELECT r.ZFIRSTNAME, r.ZLASTNAME, r.ZORGANIZATION, r.ZNICKNAME, NULL, e.ZADDRESS, r.ZTHUMBNAILIMAGEDATA
             FROM ZABCDEMAILADDRESS e JOIN ZABCDRECORD r ON r.Z_PK = e.ZOWNER",
        )
        .fetch_all(&pool)
        .await?;
        let mut n = 0;
        for r in rows {
            let name = display_name(
                r.get::<Option<String>, _>("first").as_deref(),
                r.get::<Option<String>, _>("last").as_deref(),
                r.get::<Option<String>, _>("org").as_deref(),
                r.get::<Option<String>, _>("nick").as_deref(),
            );
            let Some(name) = name else { continue };
            let photo: Option<Photo> = r
                .get::<Option<Vec<u8>>, _>("photo")
                .and_then(|stored| photo_bytes(stored, path))
                .map(Arc::from);
            if let Some(number) = r.get::<Option<String>, _>("number") {
                let digits = normalize_phone(&number);
                if digits.len() >= 5 {
                    self.by_key
                        .entry(digits.clone())
                        .or_insert_with(|| name.clone());
                    if let Some(k) = suffix_key(&digits) {
                        if let Some(p) = &photo {
                            self.photo_by_suffix
                                .entry(k.clone())
                                .or_insert_with(|| Arc::clone(p));
                        }
                        self.by_suffix.entry(k).or_insert_with(|| name.clone());
                    }
                    if let Some(p) = &photo {
                        self.photo_by_key
                            .entry(digits)
                            .or_insert_with(|| Arc::clone(p));
                    }
                    n += 1;
                }
            }
            if let Some(email) = r.get::<Option<String>, _>("email") {
                let key = email.trim().to_lowercase();
                if let Some(p) = photo {
                    self.photo_by_key.entry(key.clone()).or_insert(p);
                }
                self.by_key.entry(key).or_insert(name);
                n += 1;
            }
        }
        pool.close().await;
        self.entries += n;
        Ok(n)
    }

    fn name_for(&self, handle: &str) -> Option<String> {
        let h = handle.trim();
        if h.is_empty() {
            return None;
        }
        if h.contains('@') {
            return self.by_key.get(&h.to_lowercase()).cloned();
        }
        let digits = normalize_phone(h);
        if digits.len() < 5 {
            return None;
        }
        self.by_key
            .get(&digits)
            .cloned()
            .or_else(|| suffix_key(&digits).and_then(|k| self.by_suffix.get(&k).cloned()))
    }

    fn photo_for(&self, handle: &str) -> Option<Photo> {
        let h = handle.trim();
        if h.is_empty() {
            return None;
        }
        if h.contains('@') {
            return self.photo_by_key.get(&h.to_lowercase()).cloned();
        }
        let digits = normalize_phone(h);
        if digits.len() < 5 {
            return None;
        }
        self.photo_by_key
            .get(&digits)
            .or_else(|| suffix_key(&digits).and_then(|k| self.photo_by_suffix.get(&k)))
            .cloned()
    }
}

fn display_name(
    first: Option<&str>,
    last: Option<&str>,
    org: Option<&str>,
    nick: Option<&str>,
) -> Option<String> {
    let full = [first, last]
        .iter()
        .filter_map(|s| s.map(str::trim).filter(|s| !s.is_empty()))
        .collect::<Vec<_>>()
        .join(" ");
    if !full.is_empty() {
        return Some(full);
    }
    nick.or(org)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
}

/// Digits only. The international prefix `00` becomes nothing, like a leading `+`.
pub(crate) fn normalize_phone(s: &str) -> String {
    let digits: String = s.chars().filter(char::is_ascii_digit).collect();
    digits
        .strip_prefix("00")
        .map(str::to_owned)
        .unwrap_or(digits)
}

/// Last nine digits: enough to match national and international spellings of one number.
fn suffix_key(digits: &str) -> Option<String> {
    (digits.len() >= 9).then(|| digits.split_at(digits.len() - 9).1.to_owned())
}

/// The address books that `address_books` found.
pub(crate) fn db_paths() -> Vec<PathBuf> {
    address_books().paths
}

/// The Contacts databases that a listing finds, and whether macOS refused the listing.
#[derive(Debug, Default, PartialEq, Eq)]
pub(crate) struct AddressBooks {
    /// The address books of every Contacts account that exist, readable or not.
    pub paths: Vec<PathBuf>,
    /// macOS refused to list the accounts (no Full Disk Access), so books can be missing.
    pub refused: bool,
}

/// The address books below the home directory. Without a home directory, there are none.
pub(crate) fn address_books() -> AddressBooks {
    home_dir().map_or_else(|_| AddressBooks::default(), |home| address_books_in(&home))
}

/// `address_books` below the home directory `home`.
fn address_books_in(home: &std::path::Path) -> AddressBooks {
    let base = home.join("Library/Application Support/AddressBook");
    let mut out = vec![base.join("AddressBook-v22.abcddb")];
    let mut refused = false;
    match std::fs::read_dir(base.join("Sources")) {
        Ok(entries) => {
            for e in entries.flatten() {
                out.push(e.path().join("AddressBook-v22.abcddb"));
            }
        }
        Err(e) => refused = e.kind() == std::io::ErrorKind::PermissionDenied,
    }
    AddressBooks {
        paths: out.into_iter().filter(|p| p.exists()).collect(),
        refused,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn core_data_markers_are_removed_and_external_pictures_are_read() {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("AddressBook-v22.abcddb");
        let jpeg = [0xFF, 0xD8, 0xFF, 0xE0];
        let inline = [&[1u8][..], &jpeg].concat();
        assert_eq!(
            photo_bytes(inline, &db).unwrap(),
            jpeg,
            "0x01: the bytes follow"
        );
        assert_eq!(
            photo_bytes(jpeg.to_vec(), &db).unwrap(),
            jpeg,
            "no marker: kept"
        );
        assert_eq!(
            photo_bytes(vec![1], &db),
            None,
            "a marker without a picture"
        );

        let id = "A6B49D09-0000-4000-8000-000000000003";
        let external = [&[2u8][..], id.as_bytes(), &[0]].concat();
        assert_eq!(
            photo_bytes(external.clone(), &db),
            None,
            "the file is not there"
        );
        let support = dir.path().join(".AddressBook-v22_SUPPORT/_EXTERNAL_DATA");
        std::fs::create_dir_all(&support).unwrap();
        std::fs::write(support.join(id), jpeg).unwrap();
        assert_eq!(
            photo_bytes(external, &db).unwrap(),
            jpeg,
            "0x02: the file of the id"
        );

        std::fs::write(dir.path().join("secret"), "x").unwrap();
        let escape = [&[2u8][..], b"../../secret", &[0]].concat();
        assert_eq!(photo_bytes(escape, &db), None, "an id is never a path");
    }

    #[test]
    fn address_books_are_the_main_one_and_one_per_account_that_exist() {
        let home = tempfile::tempdir().unwrap();
        assert_eq!(
            address_books_in(home.path()),
            AddressBooks::default(),
            "no Contacts data at all"
        );
        let base = home.path().join("Library/Application Support/AddressBook");
        let account = |name: &str| base.join("Sources").join(name);
        for dir in [account("A"), account("B")] {
            std::fs::create_dir_all(dir).unwrap();
        }
        std::fs::write(account("A").join("AddressBook-v22.abcddb"), "").unwrap();
        assert_eq!(
            address_books_in(home.path()).paths,
            [account("A").join("AddressBook-v22.abcddb")],
            "an account without a database is left out"
        );
        std::fs::write(base.join("AddressBook-v22.abcddb"), "").unwrap();
        assert_eq!(
            address_books_in(home.path()).paths[0],
            base.join("AddressBook-v22.abcddb"),
            "the main book comes first"
        );
    }

    #[test]
    fn a_refused_account_listing_is_reported() {
        use std::os::unix::fs::PermissionsExt as _;
        let home = tempfile::tempdir().unwrap();
        let sources = home
            .path()
            .join("Library/Application Support/AddressBook/Sources");
        std::fs::create_dir_all(&sources).unwrap();
        let mode = |m| std::fs::set_permissions(&sources, std::fs::Permissions::from_mode(m));
        mode(0o000).unwrap();
        // root can list it anyway: then there is nothing to show.
        let listable = std::fs::read_dir(&sources).is_ok();
        let books = address_books_in(home.path());
        mode(0o700).unwrap();
        if !listable {
            assert!(books.refused && books.paths.is_empty(), "{books:?}");
        }
    }

    #[test]
    fn phone_matching_ignores_formatting_and_country_prefix() {
        let c = Contacts::default();
        let d = normalize_phone("+49 (171) 234-5678");
        {
            let mut book = c.book.write().unwrap();
            book.by_key.insert(d.clone(), "Alice".into());
            book.by_suffix
                .insert(suffix_key(&d).unwrap(), "Alice".into());
            book.by_key
                .insert("alice@example.org".into(), "Alice".into());
        }
        assert_eq!(c.name_for("+491712345678").as_deref(), Some("Alice"));
        assert_eq!(c.name_for("0171 2345678").as_deref(), Some("Alice"));
        assert_eq!(c.name_for("0049 171 2345678").as_deref(), Some("Alice"));
        assert_eq!(c.name_for("Alice@Example.org").as_deref(), Some("Alice"));
        assert_eq!(c.name_for("+4917199999999"), None);
        assert_eq!(c.display("+4917199999999"), "+4917199999999");
        assert_eq!(normalize_phone("0049 30 123"), "4930123");
        assert_eq!(
            display_name(None, None, Some("ACME"), None).as_deref(),
            Some("ACME")
        );
        assert_eq!(
            display_name(Some(" Bob "), Some("B"), None, None).as_deref(),
            Some("Bob B")
        );
    }

    /// An `AddressBook-v22.abcddb` stand-in. It holds Alice with phone, e-mail and photo, an
    /// organisation with a short number, a record without any name and one with a too-short
    /// number.
    async fn address_book(path: &std::path::Path) {
        let opts = SqliteConnectOptions::new()
            .filename(path)
            .create_if_missing(true);
        let pool = SqlitePool::connect_with(opts).await.unwrap();
        sqlx::raw_sql(
            "CREATE TABLE ZABCDRECORD (Z_PK INTEGER PRIMARY KEY, ZFIRSTNAME TEXT, ZLASTNAME TEXT,
                 ZORGANIZATION TEXT, ZNICKNAME TEXT, ZTHUMBNAILIMAGEDATA BLOB);
             CREATE TABLE ZABCDPHONENUMBER (ZOWNER INTEGER, ZFULLNUMBER TEXT);
             CREATE TABLE ZABCDEMAILADDRESS (ZOWNER INTEGER, ZADDRESS TEXT);
             INSERT INTO ZABCDRECORD VALUES (1, 'Alice', 'Smith', NULL, NULL, X'FFD8FF'),
                 (2, NULL, NULL, 'ACME', NULL, X''), (3, NULL, ' ', NULL, NULL, NULL),
                 (4, 'Bob', NULL, NULL, NULL, NULL);
             INSERT INTO ZABCDPHONENUMBER VALUES (1, '+49 171 2345678'), (2, '030 1234'),
                 (3, '+49 999 9999999'), (4, '12');
             INSERT INTO ZABCDEMAILADDRESS VALUES (1, ' Alice@Example.org ');",
        )
        .execute(&pool)
        .await
        .unwrap();
        pool.close().await;
    }

    #[tokio::test]
    async fn a_loaded_address_book_names_numbers_and_addresses() {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("AddressBook-v22.abcddb");
        address_book(&db).await;
        let c = Contacts::default();
        c.reload_from(vec![db.clone(), dir.path().join("missing.abcddb")])
            .await;
        assert_eq!(c.entries(), 3, "two numbers and one address");
        assert_eq!(c.name_for("0171 2345678").as_deref(), Some("Alice Smith"));
        assert_eq!(
            c.name_for("alice@example.org").as_deref(),
            Some("Alice Smith")
        );
        assert_eq!(
            c.name_for("+49 30 1234"),
            None,
            "short numbers match exactly"
        );
        assert_eq!(c.name_for("0301234").as_deref(), Some("ACME"));
        assert_eq!(
            c.name_for("+49 999 9999999"),
            None,
            "a record without a name"
        );
        assert_eq!(c.name_for("12"), None);
        assert_eq!(c.name_for("  "), None);

        let photo = c.photo_for("+491712345678").unwrap();
        assert_eq!(&*photo, [0xFF, 0xD8, 0xFF]);
        assert!(c.photo_for("01712345678").is_some(), "by suffix");
        assert!(c.photo_for("ALICE@example.org").is_some());
        assert!(
            c.photo_for("0301234").is_none(),
            "an empty thumbnail is none"
        );
        assert!(c.photo_for("123").is_none() && c.photo_for(" ").is_none());
    }

    #[tokio::test]
    async fn photos_are_written_once_under_avatars() {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("AddressBook-v22.abcddb");
        address_book(&db).await;
        let c = Contacts::default();
        c.reload_from(vec![db]).await;
        let media = dir.path().join("media");
        let path = c.photo_file("alice@example.org", &media).unwrap();
        assert!(path.starts_with(media.join("avatars")));
        assert_eq!(std::fs::read(&path).unwrap(), [0xFF, 0xD8, 0xFF]);
        assert_eq!(c.photo_file("+491712345678", &media), Some(path));
        assert_eq!(c.photo_file("bob@example.org", &media), None);
    }

    #[tokio::test]
    async fn a_changed_or_new_database_makes_the_book_stale() {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("AddressBook-v22.abcddb");
        address_book(&db).await;
        let c = Contacts::default();
        c.reload_from(vec![db.clone()]).await;
        assert!(!c.stale_against(vec![db.clone()]));
        assert!(c.stale_against(vec![db.clone(), dir.path().join("other.abcddb")]));
        std::fs::File::options()
            .write(true)
            .open(&db)
            .unwrap()
            .set_modified(SystemTime::UNIX_EPOCH)
            .unwrap();
        assert!(c.stale_against(vec![db.clone()]));

        // A WAL-only change: Core Data writes there until a checkpoint.
        let wal = std::fs::File::options()
            .create(true)
            .append(true)
            .open(wal_path(&db))
            .unwrap();
        c.reload_from(vec![db.clone()]).await;
        assert!(!c.stale_against(vec![db.clone()]));
        wal.set_modified(SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(60))
            .unwrap();
        assert!(c.stale_against(vec![db]));
    }

    #[tokio::test]
    async fn an_unreadable_address_book_leaves_the_others_loaded() {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("AddressBook-v22.abcddb");
        address_book(&db).await;
        let Some(denied) = macos::unreadable_file(dir.path(), "denied.abcddb") else {
            return;
        };
        let c = Contacts::default();
        c.reload_from(vec![denied, db]).await;
        assert!(c.entries() > 0);
    }

    #[test]
    fn inserted_entries_are_found_by_number_and_address() {
        let c = Contacts::default();
        c.insert("+49 171 2345678", "Alice");
        c.insert("Bob@Example.org", "Bob");
        assert_eq!(c.entries(), 2);
        assert_eq!(c.display("01712345678"), "Alice");
        assert_eq!(c.display("bob@example.org"), "Bob");
    }
}
