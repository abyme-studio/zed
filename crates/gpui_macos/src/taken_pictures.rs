//! Sees that macOS no longer takes a window's pictures, and has it go on.
//!
//! Seen at an app's first start on a busy virtual Mac: the window server puts the window's next picture
//! off and never comes back to it. Each hand-over reports success, `presentedTime` says nothing in a
//! virtual Mac, and the screen keeps the picture from before until another app comes to the front. The
//! layer's queue alone tells: its oldest picture waits for seconds, where a healthy one waits a frame or three.
//! Asking to be active, as the app is, has the window server take them again.
use super::window::MacWindowState;
use gpui::BackgroundExecutor;
use objc2::{class, msg_send, runtime::AnyObject};
use objc2_app_kit::{NSWindow, NSWindowOcclusionState};
use objc2_quartz_core::{CACurrentMediaTime, CAMetalLayer};
use parking_lot::Mutex;
use std::{
    ffi::{c_ulong, c_void},
    rc::Weak,
    sync::OnceLock,
    time::Duration,
};

const LOOK: Duration = Duration::from_secs(1);
/// No picture of a healthy window waits this long, in seconds.
const LONG: f64 = 2.;
/// What does not help the third time never will.
const TRIES: u8 = 3;

#[derive(PartialEq, Debug)]
enum Next {
    /// Nothing waits, so nobody looks until another picture is handed over.
    Rest,
    LookAgain,
    Mend,
}

#[derive(Default)]
pub(crate) struct TakenPictures {
    looking: bool,
    tries: u8,
}

impl TakenPictures {
    /// A picture was handed over. Whether a look is to be started.
    pub(crate) fn handed(&mut self) -> bool {
        !std::mem::replace(&mut self.looking, true)
    }

    /// `waits`: for how long the oldest picture not taken has waited, in seconds.
    fn look(&mut self, waits: Option<f64>, in_front: bool) -> Next {
        let Some(waits) = waits.filter(|_| in_front) else {
            self.looking = false;
            if in_front {
                self.tries = 0;
            }
            return Next::Rest;
        };
        if waits < LONG {
            return Next::LookAgain;
        }
        if self.tries == TRIES {
            self.looking = false;
            return Next::Rest;
        }
        self.tries += 1;
        Next::Mend
    }
}

/// Looks at the queue a second after a picture was handed over, for as long as pictures wait in it.
pub(crate) async fn watch(window: Weak<Mutex<MacWindowState>>, executor: BackgroundExecutor) {
    loop {
        executor.timer(LOOK).await;
        let Some(window) = window.upgrade() else {
            return;
        };
        let mut state = window.lock();
        let waits = state.picture_layer().and_then(oldest_waits);
        let in_front = is_in_front(state.native_window());
        match state.taken_pictures.look(waits, in_front) {
            Next::Rest => return,
            Next::LookAgain => {}
            Next::Mend => {
                drop(state);
                log::warn!(
                    "macOS takes no more of the window's pictures (one waits for {:.1} s): asking it to go on",
                    waits.unwrap_or_default()
                );
                // SAFETY: the shared application takes this message on the main thread, where a window's tasks run.
                unsafe {
                    let app: *mut AnyObject = msg_send![class!(NSApplication), sharedApplication];
                    let _: () = msg_send![app, activateIgnoringOtherApps: true];
                }
            }
        }
    }
}

/// How many pictures wait; it writes the times of the oldest and the newest of them where it is given a place.
type Waiting = unsafe extern "C" fn(*const c_void, *mut f64, *mut f64) -> usize;
type TypeId = unsafe extern "C" fn() -> c_ulong;

/// For how long the oldest picture in the queue behind the layer's contents has waited; none where none waits.
/// The queue's functions are QuartzCore's own and undocumented, so they are asked for by name: without one
/// nothing is watched.
fn oldest_waits(layer: &CAMetalLayer) -> Option<f64> {
    static FUNCTIONS: OnceLock<Option<(TypeId, Waiting)>> = OnceLock::new();
    let (type_id, waiting) = (*FUNCTIONS.get_or_init(|| {
        // SAFETY: each name is looked up and, where it is there, has the signature given above, as its code in
        // macOS 26.6 reads.
        unsafe {
            Some((
                std::mem::transmute::<*mut c_void, TypeId>(function(c"CAImageQueueGetTypeID")?),
                std::mem::transmute::<*mut c_void, Waiting>(function(
                    c"CAImageQueueGetUnconsumedImageCount",
                )?),
            ))
        }
    }))?;
    let mut oldest = 0.;
    // SAFETY: `contents` is a live object or null, and only an image queue is given to its functions; the oldest's
    // time is written to a place that outlives the call, the newest's to none.
    let waiting = unsafe {
        let contents: *const AnyObject = msg_send![layer, contents];
        let queue = contents.cast::<c_void>();
        if queue.is_null() || core_foundation_sys::base::CFGetTypeID(queue) != type_id() as usize {
            return None;
        }
        waiting(queue, &mut oldest, std::ptr::null_mut())
    };
    // One to be shown at once may carry no time, which does not tell.
    (waiting > 0 && oldest > 0.).then(|| CACurrentMediaTime() - oldest)
}

fn function(name: &std::ffi::CStr) -> Option<*mut c_void> {
    // SAFETY: a lookup by a name that ends in zero.
    let found = unsafe { libc::dlsym(libc::RTLD_DEFAULT, name.as_ptr()) };
    (!found.is_null()).then_some(found)
}

fn is_in_front(window: &NSWindow) -> bool {
    // SAFETY: as in `watch`.
    let active: bool = unsafe {
        let app: *mut AnyObject = msg_send![class!(NSApplication), sharedApplication];
        msg_send![app, isActive]
    };
    active
        && window
            .occlusionState()
            .contains(NSWindowOcclusionState::Visible)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn asks_once_a_picture_waited_long() {
        let mut pictures = TakenPictures::default();
        assert!(pictures.handed());
        assert!(!pictures.handed());
        assert_eq!(pictures.look(Some(1.), true), Next::LookAgain);
        assert_eq!(pictures.look(Some(2.), true), Next::Mend);
        assert_eq!(pictures.look(None, true), Next::Rest);
        assert!(pictures.handed());
    }

    #[test]
    fn leaves_a_healthy_or_hidden_window_alone() {
        let mut pictures = TakenPictures::default();
        for (waits, in_front) in [(None, true), (Some(40.), false)] {
            assert!(pictures.handed());
            assert_eq!(pictures.look(waits, in_front), Next::Rest);
        }
        assert!(pictures.handed());
        for _ in 0..5 {
            assert_eq!(pictures.look(Some(0.05), true), Next::LookAgain);
        }
    }

    #[test]
    fn gives_up_after_three_tries() {
        let mut pictures = TakenPictures::default();
        for _ in 0..TRIES {
            assert_eq!(pictures.look(Some(4.), true), Next::Mend);
        }
        assert_eq!(pictures.look(Some(4.), true), Next::Rest);
    }
}
