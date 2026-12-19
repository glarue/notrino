//! Which lines of a note are pictures, by one rule for the panel and the browse window: a picture's file, its size and
//! its accessible label.
use std::cell::OnceCell;
use std::path::{Path, PathBuf};

use notrino_core::pictures::{attachment_folder, parse_picture_line, resolve_picture, PictureLine};

use crate::thumbs::image_size;

/// A picture's accessible label: its alt text without Markdown escapes and code-span backticks, or else the stem of
/// its file's name.
pub fn label(pic: &PictureLine, path: &Path) -> String {
    let mut alt = String::new();
    let mut chars = pic.alt.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '\\' if chars.peek().is_some_and(char::is_ascii_punctuation) => alt.extend(chars.next()),
            '`' => {}
            c => alt.push(c),
        }
    }
    match alt.trim() {
        "" => path.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default(),
        a => a.to_string(),
    }
}

/// Obsidian's attachment folder, read into `cell` once (`attachment_folder`), and only for a picture named without a
/// folder: a note without one reads nothing new.
fn attachments<'a>(root: &Path, cell: &'a OnceCell<Option<String>>, pic: &PictureLine) -> Option<&'a str> {
    // A target holding a separator is a path (percent-decoding never removes one): the folder isn't asked.
    if pic.target.contains(['/', '\\']) {
        return None;
    }
    cell.get_or_init(|| attachment_folder(root)).as_deref()
}

/// The size, in px, a picture still in the cloud shows at until its thumbnail arrives, as its own size is never read
/// (the read would wait for it to download): 4:3, and wider than any column, so it shows 4:3 at the column's width, at
/// most the usual height tall (`shown_size`).
pub const PLACEHOLDER_PX: (u32, u32) = (4000, 3000);

/// A line that is a picture (`picture_of`): its parts, its image file, and its size in px (`None`: still in the cloud).
pub type FoundPicture = (PictureLine, PathBuf, Option<(u32, u32)>);

/// The picture `line` is, for the note at `note_rel` in the notes folder `root`: it is one image embed whose file
/// resolves and whose header reads (a header that doesn't read never makes a picture), with the file's size in px. A
/// file still in the cloud (`in_cloud`) is never read: it is a picture whose size isn't known (`None`), shown at
/// `PLACEHOLDER_PX` until its thumbnail arrives. `attachments` holds Obsidian's attachment folder once read: one cell
/// per opening, or per page. The panel (openings and the watched line) and the browse window's loader read lines
/// through this, so they agree on what is a picture.
pub fn picture_of(
    root: &Path,
    note_rel: &Path,
    line: &str,
    attachments: &OnceCell<Option<String>>,
    in_cloud: &dyn Fn(&Path) -> bool,
) -> Option<FoundPicture> {
    let pic = parse_picture_line(line)?;
    let path = resolve_picture(root, note_rel, &pic, self::attachments(root, attachments, &pic))?;
    if in_cloud(&path) {
        return Some((pic, path, None));
    }
    let size = image_size(&path)?;
    Some((pic, path, Some(size)))
}
