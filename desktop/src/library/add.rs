//! Puts a new chapter on the shelf. It is gathered in a hidden folder inside
//! the comic folder and moved to its place when it is whole, so a chapter that
//! was cancelled or cut off is never seen. Nothing that is there is replaced.

use super::{first_page, is_pages_folder, is_picture, web::Problem};
use crate::save::{clean, unique};
use std::{
    fs::{self, OpenOptions},
    io::{self, Read, Write},
    path::{Component, Path, PathBuf},
    time::Duration,
};
use tempfile::TempDir;

/// The walk through the shelf passes over names that begin with a dot.
const PREFIX: &str = ".lilyzono-adding-";
const DAY: Duration = Duration::from_secs(24 * 60 * 60);

/// A chapter that is not whole yet.
pub struct Staged {
    folder: PathBuf,
    dir: TempDir,
}

/// One folder name. Windows leaves out a space or dot at the end, so " " would
/// be the comic folder itself.
fn single(name: &str) -> bool {
    if name.ends_with([' ', '.']) {
        return false;
    }
    let mut parts = Path::new(name).components();
    matches!(
        (parts.next(), parts.next()),
        (Some(Component::Normal(_)), None)
    )
}

/// A folder name the shelf shows as what it is.
fn shelf_name(name: &str) -> Option<String> {
    let name = name.trim();
    let hidden = name.starts_with('.') || is_pages_folder(name);
    clean(&format!("{}{name}", if hidden { "_" } else { "" })).filter(|_| !name.is_empty())
}

/// "cbz" or "pdf" from what is in the file, whatever it is called.
pub fn kind_of(file: &Path) -> Result<&'static str, Problem> {
    let mut start = Vec::new();
    fs::File::open(file)?.take(1024).read_to_end(&mut start)?;
    let text = start.trim_ascii_start();
    if start.starts_with(b"PK") {
        // EPUB and other ZIP files have no pages Studio could open.
        first_page(file).map_err(|_| Problem::new("format"))?;
        return Ok("cbz");
    }
    if text.starts_with(b"%PDF") {
        return Ok("pdf");
    }
    Err(Problem::new(match text {
        [b'R', b'a', b'r', b'!', ..] => "rar",
        [b'<', ..] => "page",
        _ => "format",
    }))
}

impl Staged {
    pub fn new(folder: &Path) -> io::Result<Self> {
        // What the app left behind when it was closed in the middle.
        for entry in fs::read_dir(folder)?.flatten() {
            let old = || entry.metadata().ok()?.modified().ok()?.elapsed().ok();
            if entry.file_name().to_string_lossy().starts_with(PREFIX)
                && old().is_some_and(|age| age > DAY)
            {
                let _ = fs::remove_dir_all(entry.path());
            }
        }
        Ok(Self {
            folder: folder.to_path_buf(),
            dir: tempfile::Builder::new().prefix(PREFIX).tempdir_in(folder)?,
        })
    }

    /// Pages are numbered in the order they come in, so they stay in it.
    pub fn page(&self, number: usize, extension: &str) -> Option<PathBuf> {
        let name = format!("{number:04}.{}", extension.to_lowercase());
        is_picture(&name).then(|| self.dir.path().join(name))
    }

    pub fn archive(&self) -> PathBuf {
        self.dir.path().join("archive")
    }

    /// Adds to a file, which must not grow beyond `limit`.
    pub fn append(file: &Path, part: &[u8], limit: u64) -> Result<(), Problem> {
        let mut file = OpenOptions::new().create(true).append(true).open(file)?;
        if file.metadata()?.len() + part.len() as u64 > limit {
            return Err(Problem::new("large"));
        }
        Ok(file.write_all(part)?)
    }

    /// Moves the chapter to its place and returns it. "Chapter 1 (2)" when
    /// there is a "Chapter 1".
    pub fn keep(self, series: &str, chapter: &str) -> Result<PathBuf, Problem> {
        let archive = self.archive();
        let kind = match archive.is_file() {
            true => Some(kind_of(&archive)?),
            false => None,
        };
        let mut pages: Vec<_> = fs::read_dir(self.dir.path())?.collect::<Result<_, _>>()?;
        pages.sort_by_key(fs::DirEntry::file_name);
        if pages.is_empty() {
            return Err(Problem::new("format"));
        }
        // A series on the shelf keeps the name of its folder as it is.
        let there = single(series) && self.folder.join(series).is_dir();
        let named = if there {
            Some(series.to_string())
        } else {
            shelf_name(series)
        };
        let series = self.folder.join(named.ok_or(Problem::new("name"))?);
        let chapter = shelf_name(chapter).ok_or(Problem::new("name"))?;
        let made = !series.is_dir();
        fs::create_dir_all(&series)?;
        let moved = || -> io::Result<PathBuf> {
            if let Some(kind) = kind {
                // Takes the name first: a rename would replace what is there.
                let (place, _) = unique(&series, &format!("{chapter}.{kind}"), |path| {
                    OpenOptions::new().write(true).create_new(true).open(path)
                })?;
                return fs::rename(&archive, &place)
                    .map(|()| place.clone())
                    .inspect_err(|_| {
                        let _ = fs::remove_file(&place);
                    });
            }
            let (place, ()) = unique(&series, &chapter, |path| fs::create_dir(path))?;
            for page in &pages {
                fs::rename(page.path(), place.join(page.file_name()))?;
            }
            Ok(place)
        };
        moved().map_err(|error| {
            if made {
                // Only when it is empty.
                let _ = fs::remove_dir(&series);
            }
            error.into()
        })
    }
}
