//! What a paste finds on the general pasteboard (macOS): the files on it, whether it holds plain text, and the image data
//! a paste would take.
use std::path::PathBuf;

use objc2::rc::Retained;
use objc2_app_kit::{NSPasteboard, NSPasteboardItem, NSPasteboardTypeFileURL, NSPasteboardTypeString};
use objc2_foundation::{NSArray, NSString, NSURL};

use crate::attach::{PasteOffer, PASTE_IMAGE_TYPES, PASTE_TIFF};

/// What the general pasteboard offers (`attach::choose_paste` picks from it): the file each item names, whether there is
/// plain text, and image data. Only data a paste could take is read: none when there are files or text (a paste takes
/// those first), else the first type there of `PASTE_IMAGE_TYPES`, then TIFF.
pub fn read() -> PasteOffer {
    let pb = NSPasteboard::generalPasteboard();
    let files: Vec<PathBuf> = pb.pasteboardItems().map(|items| items.iter().filter_map(|i| file_of(&i)).collect()).unwrap_or_default();
    // SAFETY: AppKit's pasteboard type constants are immutable `NSString`s, valid for the life of the process.
    let has_text = pb.availableTypeFromArray(&NSArray::from_slice(&[unsafe { NSPasteboardTypeString }])).is_some();
    let mut images = Vec::new();
    if files.is_empty() && !has_text {
        let types: Vec<Retained<NSString>> = PASTE_IMAGE_TYPES.iter().map(|(uti, _)| *uti).chain([PASTE_TIFF]).map(NSString::from_str).collect();
        let types: Vec<&NSString> = types.iter().map(|t| &**t).collect();
        // The first of `types` (in their order) that is there.
        if let Some(uti) = pb.availableTypeFromArray(&NSArray::from_slice(&types)) {
            match pb.dataForType(&uti) {
                Some(data) => images.push((uti.to_string(), data.to_vec())),
                None => log::warn!("the pasteboard offered {uti} but gave no data"),
            }
        }
    }
    PasteOffer { files, has_text, images }
}

/// The file `item` names, by its path (a Finder copy names it by a file reference URL, resolved here); `None` when it
/// names none.
fn file_of(item: &NSPasteboardItem) -> Option<PathBuf> {
    // SAFETY: as in `read`.
    let url = item.stringForType(unsafe { NSPasteboardTypeFileURL })?;
    let path = NSURL::URLWithString(&url)?.filePathURL()?.path()?;
    Some(PathBuf::from(path.to_string()))
}
