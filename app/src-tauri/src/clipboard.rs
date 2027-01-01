//! Copying text to the system clipboard.
//!
//! The clipboard plugin's own `write_text` command is not used: on macOS it
//! leaks. AppKit leaves the copied text in the calling thread's autorelease
//! pool, and the command runs on an async worker that lives as long as the app
//! and never empties its pool, so every copy stayed in memory (about twice the
//! size of the text, measured 2027-01-02). Reading has a pool inside `arboard`
//! already, so the plugin's `read_text` is fine as it is.

use tauri_plugin_clipboard_manager::ClipboardExt;

/// Async so it stays off the main thread, where the clipboard can block on Linux.
#[tauri::command]
pub async fn copy_text(app: tauri::AppHandle, text: String) -> Result<(), String> {
    with_pool(|| app.clipboard().write_text(text)).map_err(|e| e.to_string())
}

/// Run `f` so that whatever Apple's frameworks leave behind is freed when it
/// returns (or panics). Wrap every call into one that is made from an async
/// command. Elsewhere it is plain `f()`.
#[cfg(target_os = "macos")]
pub fn with_pool<R>(f: impl FnOnce() -> R) -> R {
    struct Pool(*mut std::ffi::c_void);
    impl Drop for Pool {
        fn drop(&mut self) {
            unsafe { objc_autoreleasePoolPop(self.0) }
        }
    }
    let _pool = Pool(unsafe { objc_autoreleasePoolPush() });
    f()
}

#[cfg(not(target_os = "macos"))]
pub fn with_pool<R>(f: impl FnOnce() -> R) -> R {
    f()
}

#[cfg(target_os = "macos")]
#[link(name = "objc")]
unsafe extern "C" {
    fn objc_autoreleasePoolPush() -> *mut std::ffi::c_void;
    fn objc_autoreleasePoolPop(pool: *mut std::ffi::c_void);
}

#[cfg(all(test, target_os = "macos"))]
mod tests {
    use super::with_pool;
    use std::ffi::{c_char, c_void};

    #[link(name = "objc")]
    unsafe extern "C" {
        fn objc_getClass(name: *const c_char) -> *mut c_void;
        fn class_createInstance(class: *mut c_void, extra: usize) -> *mut c_void;
        fn objc_autorelease(object: *mut c_void) -> *mut c_void;
        fn objc_initWeak(slot: *mut *mut c_void, object: *mut c_void) -> *mut c_void;
        fn objc_loadWeakRetained(slot: *mut *mut c_void) -> *mut c_void;
        fn objc_destroyWeak(slot: *mut *mut c_void);
        fn objc_release(object: *mut c_void);
    }

    /// Autorelease one object inside `run`, and say whether it outlived it.
    fn survives(run: impl FnOnce(&dyn Fn())) -> bool {
        unsafe {
            let object = class_createInstance(objc_getClass(c"NSObject".as_ptr()), 0);
            assert!(!object.is_null());
            let mut weak = std::ptr::null_mut();
            objc_initWeak(&mut weak, object);
            run(&|| {
                objc_autorelease(object);
            });
            let left = objc_loadWeakRetained(&mut weak);
            let alive = !left.is_null();
            if alive {
                objc_release(left);
            }
            objc_destroyWeak(&mut weak);
            alive
        }
    }

    #[test]
    fn what_a_copy_leaves_behind_is_freed_at_once() {
        // Its own thread, like an async worker: no pool but the one under test.
        std::thread::spawn(|| {
            assert!(survives(|leave| leave()), "the check itself must see a leak");
            assert!(!survives(|leave| with_pool(leave)));
        })
        .join()
        .unwrap();
    }
}
