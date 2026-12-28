//! The bookshelf: comics in one folder of the user's computer.
//!
//! Studio asks here (https://lilyzono-library.localhost) which series and
//! chapters the folder holds, for a small cover of each series, and for the
//! files of a chapter the user opens. The folder is chosen in a Windows dialog,
//! never by the page, and only pictures and chapter files inside it are read.
//! New chapters are added to it (library/add.rs), from files the user drops or
//! from catalogs on the web (library/sources.rs); what is there is never changed
//! or removed. It also tells about a comic and where its publisher shows it
//! (library/about.rs). The folder, the catalogs and the chapters marked as translated are
//! kept in `%LOCALAPPDATA%\Lilyzono\library.json`.

mod about;
mod add;
mod anilist;
mod catalog;
mod sources;
mod web;

pub use about::official;

use crate::route::{self, Answer, Pick, Reply, failed, refuse};
use lilyzono_pipeline::project::{image_archive_mime, is_supported_archive_image_entry};
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::{
    collections::{BTreeMap, BTreeSet},
    fs, io,
    io::{Cursor, Read},
    path::{Component, Path, PathBuf},
    sync::{Arc, Mutex, PoisonError},
    time::UNIX_EPOCH,
};

pub const SCHEME: &str = "lilyzono-library";

/// Series, volume, chapter, pages, and one to spare.
const DEPTH: usize = 5;
/// Someone who picks a whole drive should hear so instead of waiting.
const ENTRIES: usize = 200_000;
/// What Studio reads as one file.
const FILE_LIMIT: u64 = 384 * 1024 * 1024;
const COVER: (u32, u32) = (300, 450);

#[derive(Default, Serialize, Deserialize)]
#[serde(default)]
struct Saved {
    folder: Option<PathBuf>,
    /// Full paths, so choosing another folder and coming back loses nothing.
    translated: BTreeSet<PathBuf>,
    /// The catalogs the user added.
    sources: Vec<sources::Source>,
    /// Where chapters from the web are, by source and address.
    origins: BTreeMap<String, PathBuf>,
}

#[derive(Debug, Serialize, PartialEq)]
struct Chapter {
    /// The folders below the series, "Volume 1/Chapter 2".
    name: String,
    /// Inside the library, with "/".
    path: String,
    /// Pictures in a folder; unknown for a file until it is opened.
    pages: Option<usize>,
    translated: bool,
    /// When it came on the shelf, in seconds since 1970.
    added: u64,
    /// The pages in reading order, or the one CBZ, ZIP or PDF.
    #[serde(skip)]
    files: Vec<PathBuf>,
}

#[derive(Debug, Serialize, PartialEq)]
struct Series {
    name: String,
    cover: Option<String>,
    chapters: Vec<Chapter>,
}

pub struct Library {
    file: PathBuf,
    pick: Pick,
    saved: Mutex<Saved>,
    /// Covers are made one at a time: a shelf asks for many at once.
    drawing: Mutex<()>,
    /// Chapters Studio is sending, by number.
    adding: Mutex<(u32, BTreeMap<u32, add::Staged>)>,
    web: sources::Web,
}

/// What one folder holds, in reading order.
#[derive(Default)]
struct Listing {
    pictures: Vec<PathBuf>,
    archives: Vec<PathBuf>,
    folders: Vec<PathBuf>,
}

struct Walk<'a> {
    root: &'a Path,
    translated: &'a BTreeSet<PathBuf>,
    left: usize,
    /// Folders Windows did not let the app read.
    unreadable: usize,
}

fn name_of(path: &Path) -> String {
    path.file_name()
        .unwrap_or(path.as_os_str())
        .to_string_lossy()
        .into_owned()
}

fn extension_of(name: &str) -> String {
    let extension = Path::new(name).extension().unwrap_or_default();
    extension.to_string_lossy().to_lowercase()
}

fn is_archive(name: &str) -> bool {
    matches!(extension_of(name).as_str(), "cbz" | "zip" | "pdf")
}

fn is_picture(name: &str) -> bool {
    image_archive_mime(&extension_of(name)).is_some()
}

/// Folders that only hold the pages of the chapter above them. The same names
/// as `pagesFolder` in frontend/batch/batch-queue.ts.
fn is_pages_folder(name: &str) -> bool {
    let name = name.to_lowercase();
    matches!(
        name.as_str(),
        "page" | "pages" | "image" | "images" | "scan" | "scans" | "trang" | "ảnh"
    ) || name
        .strip_prefix("part")
        .filter(|rest| rest.starts_with(char::is_whitespace))
        .is_some_and(|rest| {
            let rest = rest.trim_start();
            !rest.is_empty() && rest.bytes().all(|b| b.is_ascii_digit())
        })
}

fn is_cover_name(path: &Path) -> bool {
    let stem = path.file_stem().unwrap_or_default().to_string_lossy();
    matches!(
        stem.to_lowercase().as_str(),
        "cover" | "folder" | "poster" | "bìa" | "bia"
    )
}

impl Walk<'_> {
    fn list(&mut self, folder: &Path) -> Result<Listing, (u16, String)> {
        let mut listing = Listing::default();
        for entry in fs::read_dir(folder).map_err(failed)? {
            let entry = entry.map_err(failed)?;
            self.left = self.left.checked_sub(1).ok_or((
                413,
                "The folder holds too many files. Choose the folder with your comics".to_string(),
            ))?;
            let name = entry.file_name().to_string_lossy().into_owned();
            if name.starts_with('.') || name == "__MACOSX" {
                continue;
            }
            // Links are left out: they may lead out of the library, or around in it.
            let kind = entry.file_type().map_err(failed)?;
            if kind.is_dir() {
                listing.folders.push(entry.path());
            } else if kind.is_file() && is_picture(&name) {
                listing.pictures.push(entry.path());
            } else if kind.is_file() && is_archive(&name) {
                listing.archives.push(entry.path());
            }
        }
        for paths in [
            &mut listing.pictures,
            &mut listing.archives,
            &mut listing.folders,
        ] {
            paths.sort_by(|a, b| natord::compare_ignore_case(&name_of(a), &name_of(b)));
        }
        Ok(listing)
    }

    /// Like `list`, but a folder that cannot be read is counted and passed over.
    fn try_list(&mut self, folder: &Path) -> Result<Listing, (u16, String)> {
        match self.list(folder) {
            Err((500, _)) => {
                self.unreadable += 1;
                Ok(Listing::default())
            }
            other => other,
        }
    }

    /// `files` are the pages in the folder `path`, or `path` itself.
    fn chapter(&self, series: &Path, path: &Path, files: Vec<PathBuf>) -> Chapter {
        let folder = files.first().is_none_or(|first| first != path);
        let inside = relative(series, path);
        Chapter {
            name: match (inside.is_empty(), folder) {
                (true, _) => name_of(path),
                (false, true) => inside,
                // Without ".cbz".
                (false, false) => inside[..inside.rfind('.').unwrap_or(inside.len())].to_string(),
            },
            path: relative(self.root, path),
            pages: folder.then_some(files.len()),
            translated: self.translated.contains(path),
            added: added(path),
            files,
        }
    }

    /// Adds the chapters in `folder`. Returns a picture that is named as the
    /// cover and lies beside them.
    fn chapters(
        &mut self,
        series: &Path,
        folder: &Path,
        depth: usize,
        found: &mut Vec<Chapter>,
    ) -> Result<Option<PathBuf>, (u16, String)> {
        let Listing {
            mut pictures,
            archives,
            folders,
        } = self.try_list(folder)?;
        let mut inner = Vec::new();
        for path in archives {
            inner.push(self.chapter(series, &path, vec![path.clone()]));
        }
        for path in folders {
            if is_pages_folder(&name_of(&path)) {
                pictures.append(&mut self.try_list(&path)?.pictures);
            } else if depth < DEPTH {
                self.chapters(series, &path, depth + 1, &mut inner)?;
            }
        }
        // Beside chapters, "cover.jpg" is not a page.
        let mut cover = None;
        if !inner.is_empty()
            && let Some(at) = pictures.iter().position(|path| is_cover_name(path))
        {
            cover = Some(pictures.remove(at));
        }
        if !pictures.is_empty() {
            found.push(self.chapter(series, folder, pictures));
        }
        found.append(&mut inner);
        Ok(cover)
    }

    /// Every folder in the library is a series, also one with nothing but
    /// pages. Only when no folder has chapters is the library itself the one
    /// series, and its folders are the chapters. Files in the library, and
    /// pages, have a place of their own under its name.
    fn shelf(&mut self) -> Result<Vec<Series>, (u16, String)> {
        let root = self.root;
        let top = self.list(root)?;
        let mut loose = Vec::new();
        if !top.pictures.is_empty() {
            loose.push(self.chapter(root, root, top.pictures));
        }
        for path in top.archives {
            loose.push(self.chapter(root, &path, vec![path.clone()]));
        }
        let mut shelf = Vec::new();
        let mut single = Vec::new();
        for folder in top.folders {
            let mut chapters = Vec::new();
            let cover = self.chapters(&folder, &folder, 1, &mut chapters)?;
            if chapters.len() == 1 && chapters[0].path == relative(root, &folder) {
                single.append(&mut chapters);
            } else if !chapters.is_empty() {
                shelf.push(self.series(name_of(&folder), cover, chapters));
            }
        }
        if shelf.is_empty() {
            loose.append(&mut single);
        }
        for chapter in single {
            shelf.push(self.series(chapter.name.clone(), None, vec![chapter]));
        }
        if !loose.is_empty() {
            shelf.push(self.series(name_of(root), None, loose));
        }
        Ok(shelf)
    }

    fn series(&self, name: String, cover: Option<PathBuf>, chapters: Vec<Chapter>) -> Series {
        let cover = cover.or_else(|| {
            let mut covers = chapters.iter().filter_map(|chapter| chapter.files.first());
            // A PDF is not drawn here.
            covers
                .find(|path| extension_of(&name_of(path)) != "pdf")
                .cloned()
        });
        Series {
            name,
            cover: cover.map(|path| relative(self.root, &path)),
            chapters,
        }
    }
}

/// `path` inside `base`, with "/".
fn relative(base: &Path, path: &Path) -> String {
    let inside = path.strip_prefix(base).unwrap_or(path);
    let names: Vec<_> = inside.iter().map(|name| name.to_string_lossy()).collect();
    names.join("/")
}

/// When a folder was made or a file was copied here; 0 when Windows does not say.
fn added(path: &Path) -> u64 {
    fs::metadata(path)
        .and_then(|data| data.created())
        .ok()
        .and_then(|time| time.duration_since(UNIX_EPOCH).ok())
        .map_or(0, |since| since.as_secs())
}

/// A small JPEG of a page.
fn thumbnail(bytes: &[u8]) -> image::ImageResult<Vec<u8>> {
    let page = image::ImageReader::new(Cursor::new(bytes))
        .with_guessed_format()?
        .decode()?;
    let mut small = Vec::new();
    page.thumbnail(COVER.0, COVER.1)
        .to_rgb8()
        .write_to(&mut Cursor::new(&mut small), image::ImageFormat::Jpeg)?;
    Ok(small)
}

/// The first page in a CBZ or ZIP.
fn first_page(path: &Path) -> io::Result<Vec<u8>> {
    let mut archive = zip::ZipArchive::new(fs::File::open(path)?).map_err(io::Error::other)?;
    let first = archive
        .file_names()
        .flatten()
        .filter(|name| is_supported_archive_image_entry(name))
        .min_by(|a, b| natord::compare_ignore_case(a, b))
        .ok_or(io::ErrorKind::NotFound)?
        .into_owned();
    let entry = archive.by_name(&first).map_err(io::Error::other)?;
    let mut bytes = Vec::new();
    entry.take(FILE_LIMIT).read_to_end(&mut bytes)?;
    Ok(bytes)
}

impl Library {
    /// `file`: where the choice of folder is kept.
    fn new(file: PathBuf, pick: Pick) -> Self {
        let saved = fs::read(&file)
            .ok()
            .and_then(|bytes| serde_json::from_slice(&bytes).ok())
            .unwrap_or_default();
        Self {
            file,
            pick,
            saved: Mutex::new(saved),
            drawing: Mutex::default(),
            adding: Mutex::default(),
            web: sources::Web::default(),
        }
    }

    fn saved(&self) -> std::sync::MutexGuard<'_, Saved> {
        self.saved.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn store(&self, saved: &Saved) -> Result<(), (u16, String)> {
        // Write a sibling then rename, so a crash never leaves half a file.
        let temp = self.file.with_extension("json.tmp");
        let bytes = serde_json::to_vec_pretty(saved).map_err(|e| failed(e.into()))?;
        fs::write(&temp, bytes).map_err(failed)?;
        fs::rename(temp, &self.file).map_err(failed)
    }

    fn folder(&self) -> Result<PathBuf, (u16, String)> {
        let folder = self.saved().folder.clone();
        folder.ok_or((404, "No comic folder is chosen".to_string()))
    }

    /// Where `path` is, which must be inside the library.
    fn inside(&self, path: &str) -> Result<PathBuf, (u16, String)> {
        let folder = self.folder()?;
        let names = Path::new(path);
        // No "..", drive or root, and no "page.png:stream".
        if path.contains([':', '\\'])
            || !names
                .components()
                .all(|part| matches!(part, Component::Normal(_)))
        {
            return refuse("Bad path");
        }
        // Path::join("") would add a separator.
        let full = match path {
            "" => folder.clone(),
            _ => names
                .iter()
                .fold(folder.clone(), |full, name| full.join(name)),
        };
        let root = folder.canonicalize().map_err(failed)?;
        if !full.canonicalize().map_err(failed)?.starts_with(root) {
            return refuse("Bad path");
        }
        Ok(full)
    }

    fn list(&self) -> Reply {
        let Ok(folder) = self.folder() else {
            return Ok(Answer::Json(json!({ "folder": null })));
        };
        let translated = self.saved().translated.clone();
        let mut walk = Walk {
            root: &folder,
            translated: &translated,
            left: ENTRIES,
            unreadable: 0,
        };
        let shelf = walk.shelf();
        let unreadable = walk.unreadable;
        Ok(Answer::Json(match shelf {
            // Studio says this one in the language of its interface.
            Err((413, _)) => json!({ "folder": folder, "tooMany": true }),
            Ok(series) => json!({ "folder": folder, "series": series, "unreadable": unreadable }),
            // Such as a disk that is not plugged in; the choice is kept.
            Err((_, why)) => json!({ "folder": folder, "problem": why }),
        }))
    }

    fn choose(&self) -> Reply {
        let start = self.folder().ok().filter(|dir| dir.is_dir());
        let start = start.or_else(dirs::download_dir).unwrap_or_default();
        let picked = (self.pick)(&start);
        if let Some(folder) = &picked {
            let mut saved = self.saved();
            saved.folder = Some(folder.clone());
            self.store(&saved)?;
        }
        Ok(Answer::Json(json!({ "chosen": picked.is_some() })))
    }

    /// The files Studio opens for a chapter, inside the library.
    fn files(&self, path: &str) -> Reply {
        let full = self.inside(path)?;
        if full.is_file() {
            return Ok(Answer::Json(json!([path])));
        }
        let folder = self.folder()?;
        let mut walk = Walk {
            root: &folder,
            translated: &BTreeSet::new(),
            left: ENTRIES,
            unreadable: 0,
        };
        let pages = if full == folder {
            walk.list(&full)?.pictures
        } else {
            // The same walk as the shelf's, so the pages are the ones it counted.
            let mut found = Vec::new();
            walk.chapters(&full, &full, path.split('/').count(), &mut found)?;
            let chapter = found.into_iter().find(|chapter| chapter.path == path);
            chapter.map(|chapter| chapter.files).unwrap_or_default()
        };
        let files: Vec<_> = pages.iter().map(|page| relative(&folder, page)).collect();
        Ok(Answer::Json(json!(files)))
    }

    fn file(&self, path: &str) -> Reply {
        let full = self.inside(path)?;
        let extension = extension_of(path);
        let kind = match extension.as_str() {
            "cbz" | "zip" => "application/zip",
            "pdf" => "application/pdf",
            other => image_archive_mime(other).ok_or((400, "Bad file type".to_string()))?,
        };
        if fs::metadata(&full).map_err(failed)?.len() > FILE_LIMIT {
            return Err((413, "The file is larger than 384 MB".into()));
        }
        Ok(Answer::Bytes(kind, fs::read(full).map_err(failed)?))
    }

    fn cover(&self, path: &str) -> Reply {
        let full = self.inside(path)?;
        let _one = self.drawing.lock().unwrap_or_else(PoisonError::into_inner);
        let (kind, page) = if is_archive(path) {
            (
                "application/octet-stream",
                first_page(&full).map_err(failed)?,
            )
        } else {
            match self.file(path)? {
                Answer::Bytes(kind, bytes) => (kind, bytes),
                Answer::Json(_) => return refuse("Bad file type"),
            }
        };
        Ok(match thumbnail(&page) {
            Ok(small) => Answer::Bytes("image/jpeg", small),
            // AVIF: WebView2 can show it, this decoder cannot.
            Err(_) => Answer::Bytes(kind, page),
        })
    }

    fn mark(&self, path: &str, translated: bool) -> Reply {
        let full = self.inside(path)?;
        let mut saved = self.saved();
        let changed = if translated {
            saved.translated.insert(full)
        } else {
            saved.translated.remove(&full)
        };
        if changed {
            self.store(&saved)?;
        }
        Ok(Answer::Json(json!(null)))
    }

    fn adding(&self) -> std::sync::MutexGuard<'_, (u32, BTreeMap<u32, add::Staged>)> {
        self.adding.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Begins a chapter whose files Studio sends.
    fn add(&self) -> Reply {
        let staged = add::Staged::new(&self.folder()?).map_err(failed)?;
        let mut adding = self.adding();
        adding.0 += 1;
        let id = adding.0;
        adding.1.insert(id, staged);
        Ok(Answer::Json(json!({ "add": id })))
    }

    /// Adds to page `page` of the chapter, or to its one CBZ, ZIP or PDF.
    fn part(&self, id: u32, page: Option<usize>, extension: &str, part: &[u8]) -> Reply {
        let adding = self.adding();
        let staged = adding.1.get(&id).ok_or((404, "No such chapter".into()))?;
        let file = match page {
            Some(page) => staged.page(page, extension),
            None => Some(staged.archive()),
        };
        let file = file.ok_or((400, "Bad file type".to_string()))?;
        let done = add::Staged::append(&file, part, FILE_LIMIT);
        Ok(Answer::Json(
            done.map_or_else(|p| json!(p), |()| json!(null)),
        ))
    }

    fn keep(&self, id: u32, series: &str, chapter: &str) -> Reply {
        let staged = self.adding().1.remove(&id);
        let staged = staged.ok_or((404, "No such chapter".to_string()))?;
        let folder = self.folder()?;
        Ok(Answer::Json(match staged.keep(series, chapter) {
            Ok(place) => json!({ "path": relative(&folder, &place) }),
            Err(problem) => json!(problem),
        }))
    }

    /// Shows a series or chapter in Explorer.
    fn show(&self, path: &str) -> Reply {
        let full = self.inside(path)?;
        let folder = match full.is_dir() {
            true => Some(full.as_path()),
            false => full.parent(),
        };
        crate::save::show(folder.unwrap_or(&full));
        Ok(Answer::Json(json!(null)))
    }

    fn handle(self: &Arc<Self>, method: &str, action: &str, query: &str, body: &[u8]) -> Reply {
        let value = |key: &str| route::query(query, key);
        let text = |key: &str| value(key).unwrap_or_default();
        let id = || text("add").parse().unwrap_or(0);
        let path = value("path");
        let path = || path.as_deref().ok_or((400, "No path".to_string()));
        match (method, action) {
            ("OPTIONS", _) => Ok(Answer::Json(json!(null))),
            ("GET", "/cover") => self.cover(path()?),
            ("POST", "/list") => self.list(),
            ("POST", "/choose") => self.choose(),
            ("POST", "/files") => self.files(path()?),
            ("POST", "/file") => self.file(path()?),
            ("POST", "/mark") => {
                let translated = route::query(query, "translated").as_deref() == Some("1");
                self.mark(path()?, translated)
            }
            ("POST", "/show") => self.show(path()?),
            ("POST", "/add") => self.add(),
            ("POST", "/part") => {
                let page = value("page").and_then(|page| page.parse().ok());
                self.part(id(), page, &text("type"), body)
            }
            ("POST", "/keep") => self.keep(id(), &text("series"), &text("chapter")),
            ("POST", "/drop") => {
                self.adding().1.remove(&id());
                Ok(Answer::Json(json!(null)))
            }
            ("POST", "/sources") => self.sources(),
            ("POST", "/source") => self.add_source(body),
            ("POST", "/unsource") => self.remove_source(&text("source")),
            ("POST", "/browse") => self.browse(
                &text("source"),
                value("open").as_deref(),
                value("search").as_deref(),
            ),
            ("POST", "/titles") => self.titles(&text("search")),
            ("POST", "/title") => self.title(&text("id"), &text("language")),
            ("GET", "/picture") => self.picture(&text("source"), &text("url")),
            ("POST", "/download") => self.download(
                &text("source"),
                &text("get"),
                &text("series"),
                &text("chapter"),
            ),
            ("POST", "/downloads") => self.downloads(),
            ("POST", "/cancel") => self.cancel(&text("id")),
            _ => Err((404, "Not found".into())),
        }
    }
}

/// `home`: the app's own folder; `window`: the handle of its main window.
pub fn create(home: &Path, window: isize) -> Arc<Library> {
    let file = home.join("library.json");
    Arc::new(Library::new(file, route::folder_dialog(window)))
}

pub fn serve(
    library: &Arc<Library>,
    request: wry::http::Request<Vec<u8>>,
    responder: wry::RequestAsyncResponder,
) {
    let library = Arc::clone(library);
    route::serve(request, responder, move |method, path, query, body| {
        library.handle(method, path, query, body)
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::Value;
    use std::io::Write;

    fn put(root: &Path, path: &str, bytes: &[u8]) {
        let path = root.join(path);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, bytes).unwrap();
    }

    pub(super) fn page(width: u32, height: u32) -> Vec<u8> {
        let mut bytes = Vec::new();
        image::RgbImage::from_pixel(width, height, image::Rgb([200, 30, 30]))
            .write_to(&mut Cursor::new(&mut bytes), image::ImageFormat::Png)
            .unwrap();
        bytes
    }

    pub(super) fn cbz(names: &[(&str, &[u8])]) -> Vec<u8> {
        let mut zip = zip::ZipWriter::new(Cursor::new(Vec::new()));
        for (name, bytes) in names {
            zip.start_file(*name, zip::write::SimpleFileOptions::default())
                .unwrap();
            zip.write_all(bytes).unwrap();
        }
        zip.finish().unwrap().into_inner()
    }

    /// A library whose dialog returns `home/comics`.
    pub(super) fn library(home: &Path) -> Arc<Library> {
        let chosen = home.join("comics");
        Arc::new(Library::new(
            home.join("library.json"),
            Box::new(move |_| chosen.is_dir().then(|| chosen.clone())),
        ))
    }

    pub(super) fn json(reply: Reply) -> Value {
        match reply {
            Ok(Answer::Json(value)) => value,
            Ok(Answer::Bytes(..)) => panic!("bytes"),
            Err((status, why)) => panic!("{status} {why}"),
        }
    }

    pub(super) fn post(library: &Arc<Library>, action: &str, path: &str) -> Reply {
        let query: String = url::form_urlencoded::Serializer::new(String::new())
            .append_pair("path", path)
            .finish();
        library.handle("POST", action, &query, b"")
    }

    /// "Series: chapter (pages), …" for each series.
    pub(super) fn shelf(library: &Arc<Library>) -> Vec<String> {
        let list = json(library.handle("POST", "/list", "", b""));
        let series = list["series"].as_array().unwrap().iter();
        series
            .map(|series| {
                let chapters = series["chapters"].as_array().unwrap().iter();
                let chapters: Vec<_> = chapters
                    .map(|chapter| {
                        format!(
                            "{} ({})",
                            chapter["name"].as_str().unwrap(),
                            chapter["pages"]
                        )
                    })
                    .collect();
                format!(
                    "{}: {}",
                    series["name"].as_str().unwrap(),
                    chapters.join(", ")
                )
            })
            .collect()
    }

    #[test]
    fn folders_become_series_and_chapters_in_reading_order() {
        let home = tempfile::tempdir().unwrap();
        let root = home.path().join("comics");
        for path in [
            "Ánh trăng/Chương 10/1.jpg",
            "Ánh trăng/Chương 2/10.png",
            "Ánh trăng/Chương 2/9.png",
            "Ánh trăng/Chương 2/notes.txt",
            "Ánh trăng/Chương 2/README",
            "Ánh trăng/Chương 3.cbz",
            "Ánh trăng/cover.jpg",
            "Ánh trăng/.hidden/1.png",
            "Long/Volume 1/Chapter 1/pages/1.webp",
            "Long/Volume 1/Chapter 1/part 2/2.webp",
            "Long/Volume 2/Chapter 5.pdf",
            "One shot/1.png",
            "One shot/cover.png",
            "loose.zip",
            "Empty/readme.txt",
        ] {
            put(&root, path, b"x");
        }
        let library = library(home.path());
        assert_eq!(
            json(library.handle("POST", "/list", "", b"")),
            json!({ "folder": null })
        );
        assert_eq!(
            json(library.handle("POST", "/choose", "", b""))["chosen"],
            true
        );
        let mut found = shelf(&library);
        found.sort();
        assert_eq!(
            found,
            [
                "Long: Volume 1/Chapter 1 (2), Volume 2/Chapter 5 (null)",
                "One shot: One shot (2)",
                "comics: loose (null)",
                "Ánh trăng: Chương 3 (null), Chương 2 (2), Chương 10 (1)",
            ]
        );
        let files = |path| json(post(&library, "/files", path));
        assert_eq!(
            files("Ánh trăng/Chương 2"),
            json!(["Ánh trăng/Chương 2/9.png", "Ánh trăng/Chương 2/10.png"])
        );
        assert_eq!(
            files("Long/Volume 1/Chapter 1"),
            json!([
                "Long/Volume 1/Chapter 1/pages/1.webp",
                "Long/Volume 1/Chapter 1/part 2/2.webp"
            ])
        );
        // In a one-shot "cover.png" is its first or last page, not a cover beside chapters.
        assert_eq!(
            files("One shot"),
            json!(["One shot/1.png", "One shot/cover.png"])
        );
        assert_eq!(files("loose.zip"), json!(["loose.zip"]));
        // The choice is there again after a restart.
        assert_eq!(shelf(&self::library(home.path())).len(), 4);
    }

    #[test]
    fn a_folder_of_chapters_alone_is_one_series() {
        let home = tempfile::tempdir().unwrap();
        for path in ["Chapter 10/1.png", "Chapter 2/1.png", "Chapter 3.cbz"] {
            put(&home.path().join("comics"), path, b"x");
        }
        let library = library(home.path());
        json(library.handle("POST", "/choose", "", b""));
        assert_eq!(
            shelf(&library),
            ["comics: Chapter 3 (null), Chapter 2 (1), Chapter 10 (1)"]
        );
    }

    #[test]
    fn marks_are_kept_and_the_library_itself_is_not_changed() {
        let home = tempfile::tempdir().unwrap();
        let root = home.path().join("comics");
        put(&root, "A/1/1.png", b"x");
        put(&root, "A/2/1.png", b"x");
        let library = library(home.path());
        json(library.handle("POST", "/choose", "", b""));
        json(library.handle("POST", "/mark", "path=A%2F2&translated=1", b""));
        let marks = || {
            let list = json(self::library(home.path()).handle("POST", "/list", "", b""));
            [0, 1].map(|i| list["series"][0]["chapters"][i]["translated"].clone())
        };
        assert_eq!(marks(), [false, true]);
        json(library.handle("POST", "/mark", "path=A%2F2", b""));
        assert_eq!(marks(), [false, false]);
        assert_eq!(fs::read_dir(root.join("A/2")).unwrap().count(), 1);
    }

    #[test]
    fn covers_are_small_and_come_from_the_named_picture_or_the_first_page() {
        let home = tempfile::tempdir().unwrap();
        let root = home.path().join("comics");
        let (tall, wide) = (page(600, 1200), page(900, 300));
        put(&root, "A/cover.png", &wide);
        put(&root, "A/1/1.png", &tall);
        put(
            &root,
            "B/1.cbz",
            &cbz(&[
                ("10.png", &wide),
                ("__MACOSX/1.png", b"x"),
                ("2.png", &tall),
            ]),
        );
        put(&root, "C/1.pdf", b"%PDF");
        let library = library(home.path());
        json(library.handle("POST", "/choose", "", b""));
        let list = json(library.handle("POST", "/list", "", b""));
        let mut covers = Vec::new();
        for series in list["series"].as_array().unwrap() {
            let Some(path) = series["cover"].as_str() else {
                covers.push(None);
                continue;
            };
            let query = format!("path={}", path.replace('/', "%2F"));
            let Ok(Answer::Bytes(kind, bytes)) = library.handle("GET", "/cover", &query, b"")
            else {
                panic!("no cover");
            };
            assert_eq!(kind, "image/jpeg");
            let small = image::load_from_memory(&bytes).unwrap();
            covers.push(Some((small.width(), small.height())));
        }
        assert_eq!(covers, [Some((300, 100)), Some((225, 450)), None]);
    }

    #[test]
    fn only_comics_inside_the_library_are_read() {
        let home = tempfile::tempdir().unwrap();
        let root = home.path().join("comics");
        put(&root, "A/1.png", b"page");
        put(&root, "A/notes.txt", b"private");
        put(home.path(), "secret.png", b"private");
        put(home.path(), "comics 2/1.png", b"private");
        let library = library(home.path());
        let status = |path: &str| {
            post(&library, "/file", path)
                .err()
                .map(|(status, _)| status)
        };
        assert_eq!(status("A/1.png"), Some(404), "nothing chosen yet");
        json(library.handle("POST", "/choose", "", b""));
        assert_eq!(status("A/1.png"), None);
        let absolute = home.path().join("secret.png");
        for path in [
            "../secret.png",
            "A/../../secret.png",
            "../comics 2/1.png",
            "/secret.png",
            "A\\..\\..\\secret.png",
            absolute.to_str().unwrap(),
            "A/notes.txt",
            "A/1.png:stream.png",
        ] {
            assert_eq!(status(path), Some(400), "{path}");
        }
        assert!(
            library
                .handle("GET", "/file", "path=A%2F1.png", b"")
                .is_err()
        );
    }

    #[test]
    fn a_folder_that_is_gone_keeps_the_choice_and_says_why() {
        let home = tempfile::tempdir().unwrap();
        let root = home.path().join("comics");
        put(&root, "A/1.png", b"x");
        let library = library(home.path());
        json(library.handle("POST", "/choose", "", b""));
        fs::rename(&root, home.path().join("away")).unwrap();
        let list = json(library.handle("POST", "/list", "", b""));
        assert!(list["folder"].as_str().unwrap().ends_with("comics"));
        assert!(!list["problem"].as_str().unwrap().is_empty());
        // The dialog now returns nothing, which changes nothing.
        assert_eq!(
            json(library.handle("POST", "/choose", "", b""))["chosen"],
            false
        );
        fs::rename(home.path().join("away"), &root).unwrap();
        assert_eq!(shelf(&library), ["comics: A (1)"]);
    }

    #[test]
    fn new_chapters_are_added_whole_and_replace_nothing() {
        let home = tempfile::tempdir().unwrap();
        let root = home.path().join("comics");
        put(&root, "A/1/1.png", b"old");
        let library = library(home.path());
        assert_eq!(library.add().err().map(|(status, _)| status), Some(404));
        json(library.handle("POST", "/choose", "", b""));
        let add = |series: &str, chapter: &str, parts: &[(&str, &[u8])]| {
            let id = json(library.handle("POST", "/add", "", b""))["add"].to_string();
            for (query, part) in parts {
                let reply =
                    json(library.handle("POST", "/part", &format!("add={id}&{query}"), part));
                assert_eq!(reply, Value::Null);
            }
            let query: String = url::form_urlencoded::Serializer::new(String::new())
                .extend_pairs([
                    ("add", id.as_str()),
                    ("series", series),
                    ("chapter", chapter),
                ])
                .finish();
            let reply = json(library.handle("POST", "/keep", &query, b""));
            reply["path"]
                .as_str()
                .or(reply["problem"].as_str())
                .unwrap()
                .to_string()
        };
        let comic = cbz(&[("1.png", b"x")]);
        let (start, rest) = comic.split_at(10);
        assert_eq!(
            add(
                "A",
                "1",
                &[
                    ("page=1&type=PNG", b"ne"),
                    ("page=1&type=PNG", b"w"),
                    ("page=2&type=jpg", b"x")
                ]
            ),
            "A/1 (2)"
        );
        assert_eq!(fs::read(root.join("A/1/1.png")).unwrap(), b"old");
        assert_eq!(fs::read(root.join("A/1 (2)/0001.png")).unwrap(), b"new");
        assert_eq!(
            add(
                "B/..",
                "2: end?",
                &[("type=zip", start), ("type=zip", rest)]
            ),
            "B_/2_ end_.cbz"
        );
        assert_eq!(
            add("B_", "2: end?", &[("type=zip", &comic)]),
            "B_/2_ end_ (2).cbz"
        );
        // Names the shelf would pass over, or take for the pages of the series.
        assert_eq!(
            add(".hack", "Part 1", &[("page=1&type=png", b"x")]),
            "_.hack/_Part 1"
        );
        assert_eq!(add("C", "1", &[("", b"not a comic")]), "format");
        assert_eq!(add("C", "1", &[]), "format");
        assert_eq!(add(" ", "1", &[("page=1&type=png", b"x")]), "name");
        let id = json(library.handle("POST", "/add", "", b""))["add"].to_string();
        assert!(
            library
                .handle("POST", "/part", &format!("add={id}&page=1&type=exe"), b"x")
                .is_err()
        );
        json(library.handle("POST", "/drop", &format!("add={id}"), b""));
        let mut left: Vec<_> = fs::read_dir(&root)
            .unwrap()
            .map(|e| name_of(&e.unwrap().path()))
            .collect();
        left.sort();
        assert_eq!(left, ["A", "B_", "_.hack"]);
        let mut found = shelf(&library);
        found.sort();
        assert_eq!(
            found,
            [
                "A: 1 (1), 1 (2) (2)",
                "B_: 2_ end_ (2) (null), 2_ end_ (null)",
                "_.hack: _Part 1 (1)"
            ]
        );
    }
}
