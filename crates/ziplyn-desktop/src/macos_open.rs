//! macOS Finder / "Open With" document-opening bridge (`application:openURLs:`).
//!
//! When a user double-clicks an archive or chooses "Open With → Ziplyn" in Finder,
//! macOS Launch Services delivers `kAEOpenDocuments` to the `NSApplicationDelegate`
//! instead of passing the file path in `argv`. Neither `winit 0.30.13` nor `cpui 0.4.0`
//! implements `application:openURLs:`, so AppKit falls back to `NSDocumentController`
//! and displays *"Ziplyn cannot open files in the “ZIP Archive” format."*
//!
//! Calling [`install_before_run`] before `cpui::run` swizzles `-[NSApplication setDelegate:]`
//! so `application:openURLs:` is added to winit's delegate class *before* AppKit caches
//! its delegate flags, capturing both cold-launch and warm-launch open events.

use cpui::Waker;
use std::path::PathBuf;
use std::sync::Mutex;

static PENDING_PATHS: Mutex<Vec<PathBuf>> = Mutex::new(Vec::new());
static WAKER: Mutex<Option<Waker>> = Mutex::new(None);

/// Register (or update) the CPUI event-loop waker notified when new file paths arrive.
pub fn set_waker(waker: Waker) {
    *WAKER.lock().unwrap_or_else(|e| e.into_inner()) = Some(waker);
}

/// Drain all queued file paths delivered by macOS `application:openURLs:`.
pub fn take_opened_paths() -> Vec<PathBuf> {
    let mut queue = PENDING_PATHS.lock().unwrap_or_else(|e| e.into_inner());
    std::mem::take(&mut *queue)
}

#[cfg(any(target_os = "macos", test))]
pub(crate) fn push_opened_paths(paths: Vec<PathBuf>) {
    if paths.is_empty() {
        return;
    }
    {
        let mut queue = PENDING_PATHS.lock().unwrap_or_else(|e| e.into_inner());
        for path in paths {
            if !queue.contains(&path) {
                queue.push(path);
            }
        }
    }
    let waker = WAKER.lock().unwrap_or_else(|e| e.into_inner()).clone();
    if let Some(waker) = waker {
        waker.wake();
    }
}

/// Install the macOS `application:openURLs:` delegate hook before `cpui::run`.
/// No-op on non-macOS platforms.
pub fn install_before_run() {
    #[cfg(target_os = "macos")]
    macos::install_before_run();
}

#[cfg(target_os = "macos")]
mod macos {
    use super::push_opened_paths;
    use objc2::ffi;
    use objc2::runtime::{AnyObject, Bool, Imp, Sel};
    use objc2::{class, msg_send, sel};
    use std::ffi::{c_char, CStr, OsString};
    use std::os::unix::ffi::OsStringExt;
    use std::path::PathBuf;
    use std::sync::{Once, OnceLock};

    type SetDelegateImp = extern "C-unwind" fn(*mut AnyObject, Sel, *mut AnyObject);
    type OpenUrlsImp = extern "C-unwind" fn(*mut AnyObject, Sel, *mut AnyObject, *mut AnyObject);

    static INSTALL_ONCE: Once = Once::new();
    static ORIG_SET_DELEGATE: OnceLock<SetDelegateImp> = OnceLock::new();

    pub(super) fn install_before_run() {
        INSTALL_ONCE.call_once(|| {
            // SAFETY: Called on the main thread before `cpui::run` creates the winit
            // event loop and calls `-[NSApplication setDelegate:]`. The original IMP
            // is stored in `ORIG_SET_DELEGATE` before replacing it, and the replacement
            // signature matches `-[NSApplication setDelegate:]` (`v@:@`).
            unsafe {
                let ns_app = class!(NSApplication);
                let method = ffi::class_getInstanceMethod(ns_app, sel!(setDelegate:));
                if method.is_null() {
                    return;
                }
                let Some(orig_imp) = ffi::method_getImplementation(method) else {
                    return;
                };
                let orig = std::mem::transmute::<Imp, SetDelegateImp>(orig_imp);
                let _ = ORIG_SET_DELEGATE.set(orig);
                let replacement = std::mem::transmute::<SetDelegateImp, Imp>(swizzled_set_delegate);
                let _ = ffi::method_setImplementation(method, replacement);
            }
        });
    }

    extern "C-unwind" fn swizzled_set_delegate(
        this: *mut AnyObject,
        cmd: Sel,
        delegate: *mut AnyObject,
    ) {
        if !delegate.is_null() {
            // SAFETY: `delegate` is a valid non-null Objective-C delegate object.
            // Adding `application:openURLs:` before invoking the original `setDelegate:`
            // ensures AppKit's cached delegate selector flags include it immediately.
            unsafe {
                attach_open_urls_to_delegate(delegate);
            }
        }
        if let Some(orig) = ORIG_SET_DELEGATE.get() {
            orig(this, cmd, delegate);
        }
    }

    /// # Safety
    /// Must run on the main thread with a valid non-null Objective-C `delegate`.
    unsafe fn attach_open_urls_to_delegate(delegate: *mut AnyObject) {
        // SAFETY: `object_getClass` returns a valid class for non-null `delegate`.
        // `class_addMethod` is a safe no-op returning NO if the method already exists,
        // and `open_urls` matches the Objective-C type encoding `v@:@@`.
        unsafe {
            let cls = ffi::object_getClass(delegate);
            if cls.is_null() {
                return;
            }
            let imp = std::mem::transmute::<OpenUrlsImp, Imp>(open_urls);
            let _ = ffi::class_addMethod(
                cls.cast_mut(),
                sel!(application:openURLs:),
                imp,
                c"v@:@@".as_ptr(),
            );
        }
    }

    extern "C-unwind" fn open_urls(
        _this: *mut AnyObject,
        _cmd: Sel,
        _sender: *mut AnyObject,
        urls: *mut AnyObject,
    ) {
        if urls.is_null() {
            return;
        }
        let mut paths = Vec::new();
        // SAFETY: AppKit passes an `NSArray<NSURL *>` on the main thread for
        // `application:openURLs:`. Every pointer is null-checked before messaging,
        // and `fileSystemRepresentation` is copied into an owned `PathBuf` immediately.
        unsafe {
            let count: usize = msg_send![urls, count];
            for i in 0..count {
                let url: *mut AnyObject = msg_send![urls, objectAtIndex: i];
                if url.is_null() {
                    continue;
                }
                let is_file: Bool = msg_send![url, isFileURL];
                if !is_file.as_bool() {
                    continue;
                }
                let raw: *const c_char = msg_send![url, fileSystemRepresentation];
                if raw.is_null() {
                    continue;
                }
                let bytes = CStr::from_ptr(raw).to_bytes();
                if bytes.is_empty() {
                    continue;
                }
                let path = PathBuf::from(OsString::from_vec(bytes.to_vec()));
                if path.is_file() && !paths.contains(&path) {
                    paths.push(path);
                }
            }
        }
        push_opened_paths(paths);
    }
}

#[cfg(test)]
pub(crate) fn test_lock() -> std::sync::MutexGuard<'static, ()> {
    static TEST_LOCK: Mutex<()> = Mutex::new(());
    TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::Arc;

    #[test]
    fn queues_deduplicates_preserves_order_and_wakes() {
        let _guard = test_lock();
        let _ = take_opened_paths();

        let wakes = Arc::new(AtomicUsize::new(0));
        let wakes_cb = wakes.clone();
        set_waker(Waker::new(move || {
            wakes_cb.fetch_add(1, Ordering::SeqCst);
        }));

        push_opened_paths(Vec::new());
        assert_eq!(wakes.load(Ordering::SeqCst), 0);

        let a = PathBuf::from("/tmp/a.zip");
        let b = PathBuf::from("/tmp/b.7z");
        let c = PathBuf::from("/tmp/c.tar");
        push_opened_paths(vec![a.clone(), b.clone(), a.clone()]);
        push_opened_paths(vec![b.clone(), c.clone()]);
        assert_eq!(wakes.load(Ordering::SeqCst), 2);

        assert_eq!(take_opened_paths(), vec![a, b, c]);
        assert!(take_opened_paths().is_empty());

        *WAKER.lock().unwrap_or_else(|e| e.into_inner()) = None;
    }

    #[test]
    fn install_before_run_is_safe_on_host() {
        install_before_run();
    }
}
