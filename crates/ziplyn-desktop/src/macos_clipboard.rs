//! macOS file clipboard backend using `NSPasteboard` and `NSURL`.
//!
//! Writes only `NSURL` file objects (never plain-text paths), records the
//! pasteboard `changeCount` for ownership checks, and retains
//! `Arc<StagedClipboardDir>` until replaced by another copy or released by
//! [`clear_file_clipboard`] on process exit.

use crate::preview::StagedClipboardDir;
use objc2::rc::{autoreleasepool, Retained};
use objc2::runtime::ProtocolObject;
use objc2_app_kit::{NSPasteboard, NSPasteboardWriting};
use objc2_foundation::{NSArray, NSInteger, NSString, NSURL};
use std::sync::{Arc, Mutex};

struct ActiveMacClipboard {
    change_count: NSInteger,
    staged: Arc<StagedClipboardDir>,
}

static CLIPBOARD_OP_LOCK: Mutex<()> = Mutex::new(());
static ACTIVE_CLIPBOARD: Mutex<Option<ActiveMacClipboard>> = Mutex::new(None);

/// Publish `staged` files/directories to the macOS general pasteboard as file
/// `NSURL` objects without writing plain-text paths.
///
/// On failure, any previously active clipboard selection and staging directory
/// remain untouched.
pub fn copy_files_to_clipboard(staged: Arc<StagedClipboardDir>) -> Result<(), String> {
    let files = staged.files();
    if files.is_empty() {
        return Err("No files staged for clipboard copy.".to_string());
    }
    let mut path_strings = Vec::with_capacity(files.len());
    for path in files {
        if !path.is_absolute() {
            return Err("Clipboard file path must be absolute.".to_string());
        }
        let text = path
            .to_str()
            .ok_or_else(|| "Clipboard file path must be valid UTF-8.".to_string())?;
        if text.is_empty() || text.contains('\0') {
            return Err("Clipboard file path is invalid.".to_string());
        }
        path_strings.push(text);
    }

    let _op_guard = CLIPBOARD_OP_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let change_count = autoreleasepool(|_| {
        let mut items: Vec<Retained<ProtocolObject<dyn NSPasteboardWriting>>> =
            Vec::with_capacity(path_strings.len());
        for text in &path_strings {
            let ns_path = NSString::from_str(text);
            let url = NSURL::fileURLWithPath(&ns_path);
            items.push(ProtocolObject::from_retained(url));
        }
        let objects = NSArray::from_retained_slice(&items);
        let pasteboard = NSPasteboard::generalPasteboard();
        let _ = pasteboard.clearContents();
        if !pasteboard.writeObjects(&objects) {
            return Err("NSPasteboard writeObjects failed.".to_string());
        }
        Ok(pasteboard.changeCount())
    })?;

    let old = ACTIVE_CLIPBOARD
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .replace(ActiveMacClipboard {
            change_count,
            staged,
        });
    drop(old);
    Ok(())
}

/// Release any active file clipboard selection, clearing the macOS pasteboard
/// only when its `changeCount` still matches Ziplyn's last write, and
/// synchronously delete the staging directory.
pub fn clear_file_clipboard() {
    let _op_guard = CLIPBOARD_OP_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let old = ACTIVE_CLIPBOARD
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .take();
    if let Some(active) = old {
        autoreleasepool(|_| {
            let pasteboard = NSPasteboard::generalPasteboard();
            if pasteboard.changeCount() == active.change_count {
                let _ = pasteboard.clearContents();
            }
        });
        drop(active.staged);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use objc2::ClassType;
    use objc2_app_kit::{NSPasteboardTypeFileURL, NSPasteboardTypeString};
    use std::io::Write;

    static TEST_CLIP_LOCK: Mutex<()> = Mutex::new(());

    fn make_staged(names: &[(&str, &[u8])]) -> Arc<StagedClipboardDir> {
        let dir = tempfile::tempdir().unwrap();
        let archive = dir.path().join("sample.zip");
        {
            let file = std::fs::File::create(&archive).unwrap();
            let mut writer = zip::ZipWriter::new(file);
            let opts = zip::write::SimpleFileOptions::default();
            for (name, data) in names {
                writer.start_file(*name, opts).unwrap();
                writer.write_all(data).unwrap();
            }
            writer.finish().unwrap();
        }
        let entries: Vec<String> = names.iter().map(|(n, _)| (*n).to_string()).collect();
        let staged = StagedClipboardDir::extract_entries(&archive, &entries, None, None, None)
            .expect("extract staged clipboard dir");
        Arc::new(staged)
    }

    #[test]
    fn writes_file_urls_without_plain_text_replaces_and_preserves_external_content() {
        let _guard = TEST_CLIP_LOCK.lock().unwrap_or_else(|e| e.into_inner());

        let first = make_staged(&[("hello.txt", b"a"), ("中文 文件.txt", b"b")]);
        let first_dir = first.temp_dir().to_path_buf();
        let expected_paths: Vec<_> = first
            .files()
            .iter()
            .map(|p| p.canonicalize().unwrap_or_else(|_| p.clone()))
            .collect();
        copy_files_to_clipboard(first).expect("copy first batch");

        autoreleasepool(|_| {
            let pb = NSPasteboard::generalPasteboard();
            // SAFETY: Accessing standard AppKit pasteboard type constants.
            let text_type = unsafe { NSPasteboardTypeString };
            let file_url_type = unsafe { NSPasteboardTypeFileURL };
            assert!(pb.stringForType(text_type).is_none());
            assert!(pb.stringForType(file_url_type).is_some());

            let classes = NSArray::from_slice(&[NSURL::class()]);
            // SAFETY: `classes` contains only `NSURL`, which conforms to `NSPasteboardReading`.
            let objects = unsafe { pb.readObjectsForClasses_options(&classes, None) }
                .expect("expected NSURL objects on pasteboard");
            assert_eq!(objects.len(), expected_paths.len());
        });

        // Replacing synchronously deletes the old staging directory.
        let second = make_staged(&[("next.txt", b"c")]);
        let second_dir = second.temp_dir().to_path_buf();
        copy_files_to_clipboard(second).expect("copy second batch");
        assert!(!first_dir.exists());
        assert!(second_dir.exists());

        // External write changes `changeCount`; clear must not overwrite it.
        autoreleasepool(|_| {
            let pb = NSPasteboard::generalPasteboard();
            let _ = pb.clearContents();
            // SAFETY: Accessing standard AppKit pasteboard type constant.
            let text_type = unsafe { NSPasteboardTypeString };
            assert!(pb.setString_forType(&NSString::from_str("keep-me"), text_type));
        });
        clear_file_clipboard();
        assert!(!second_dir.exists());
        autoreleasepool(|_| {
            let pb = NSPasteboard::generalPasteboard();
            // SAFETY: Accessing standard AppKit pasteboard type constant.
            let text_type = unsafe { NSPasteboardTypeString };
            assert_eq!(
                pb.stringForType(text_type).map(|s| s.to_string()),
                Some("keep-me".to_string())
            );
        });

        // Clearing while Ziplyn still owns the pasteboard removes its file URLs and staging dir.
        let third = make_staged(&[("final.txt", b"d")]);
        let third_dir = third.temp_dir().to_path_buf();
        copy_files_to_clipboard(third).expect("copy third batch");
        clear_file_clipboard();
        assert!(!third_dir.exists());
        autoreleasepool(|_| {
            let pb = NSPasteboard::generalPasteboard();
            // SAFETY: Accessing standard AppKit pasteboard type constant.
            let file_url_type = unsafe { NSPasteboardTypeFileURL };
            assert!(pb.stringForType(file_url_type).is_none());
        });
    }
}
