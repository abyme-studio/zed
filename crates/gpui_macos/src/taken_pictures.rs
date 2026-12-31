//! Sees that macOS no longer takes a window's pictures, and has it go on.
//!
//! Seen at an app's first start on a busy virtual Mac: the window server puts the window's next picture
//! off and never comes back to it. Each hand-over reports success, `presentedTime` says nothing in a
//! virtual Mac, and the screen keeps the picture from before until another app comes to the front. The
//! layer's queue alone tells: its pictures wait, and the time of the last one taken stands still.
//! Asking to be active, as the app is, has the window server take them again.
use super::window::MacWindowState;
use gpui::BackgroundExecutor;
use objc2::{class, msg_send, runtime::AnyObject};
use objc2_app_kit::{NSWindow, NSWindowOcclusionState};
use objc2_quartz_core::CAMetalLayer;
use parking_lot::Mutex;
use std::{
    ffi::{c_ulong, c_void},
    rc::Weak,
    sync::OnceLock,
    time::Duration,
};

const LOOK: Duration = Duration::from_secs(1);
/// A healthy queue holds the picture on its way and, in a virtual Mac, up to two more.
const WAITING: u32 = 3;
/// What does not help the third time never will.
const TRIES: u8 = 3;

/// What a window's queue said: how many pictures wait, and when macOS took the last.
#[derive(Clone, Copy, PartialEq, Debug)]
pub(crate) struct Queue {
    waiting: u32,
    taken: f64,
}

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
    before: Option<Queue>,
    tries: u8,
}

impl TakenPictures {
    /// A picture was handed over. Whether a look is to be started.
    pub(crate) fn handed(&mut self) -> bool {
        !std::mem::replace(&mut self.looking, true)
    }

    fn look(&mut self, queue: Option<Queue>, in_front: bool) -> Next {
        let before = self.before.take();
        let Some(queue) = queue.filter(|queue| queue.waiting > WAITING && in_front) else {
            self.looking = false;
            if in_front {
                self.tries = 0;
            }
            return Next::Rest;
        };
        if before.is_none_or(|before| before.taken != queue.taken) {
            self.before = Some(queue);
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
        let queue = state.picture_layer().and_then(read);
        let in_front = is_in_front(state.native_window());
        match state.taken_pictures.look(queue, in_front) {
            Next::Rest => return,
            Next::LookAgain => {}
            Next::Mend => {
                drop(state);
                log::warn!(
                    "macOS takes no more of the window's pictures ({queue:?}): asking it to go on"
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

type Waiting = unsafe extern "C" fn(*const c_void) -> u32;
type Taken = unsafe extern "C" fn(*const c_void) -> f64;
type TypeId = unsafe extern "C" fn() -> c_ulong;

/// The queue behind the layer's contents. Its functions are QuartzCore's own and undocumented, so they
/// are asked for by name: without one nothing is watched.
fn read(layer: &CAMetalLayer) -> Option<Queue> {
    static FUNCTIONS: OnceLock<Option<(TypeId, Waiting, Taken)>> = OnceLock::new();
    let (type_id, waiting, taken) = (*FUNCTIONS.get_or_init(|| {
        // SAFETY: each name is looked up and, where it is there, has the signature given above.
        unsafe {
            Some((
                std::mem::transmute::<*mut c_void, TypeId>(function(c"CAImageQueueGetTypeID")?),
                std::mem::transmute::<*mut c_void, Waiting>(function(
                    c"CAImageQueueGetUnconsumedImageCount",
                )?),
                std::mem::transmute::<*mut c_void, Taken>(function(c"CAImageQueueGetLatestTime")?),
            ))
        }
    }))?;
    // SAFETY: `contents` is a live object or null, and only an image queue is given to its functions.
    unsafe {
        let contents: *const AnyObject = msg_send![layer, contents];
        let queue = contents.cast::<c_void>();
        if queue.is_null() || core_foundation_sys::base::CFGetTypeID(queue) != type_id() as usize {
            return None;
        }
        Some(Queue {
            waiting: waiting(queue),
            taken: taken(queue),
        })
    }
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

    fn queue(waiting: u32, taken: f64) -> Option<Queue> {
        Some(Queue { waiting, taken })
    }

    #[test]
    fn asks_once_the_queue_stood_still_for_a_look() {
        let mut pictures = TakenPictures::default();
        assert!(pictures.handed());
        assert!(!pictures.handed());
        assert_eq!(pictures.look(queue(40, 7.), true), Next::LookAgain);
        assert_eq!(pictures.look(queue(90, 7.), true), Next::Mend);
        assert_eq!(pictures.look(queue(1, 9.), true), Next::Rest);
        assert!(pictures.handed());
    }

    #[test]
    fn leaves_a_healthy_or_hidden_window_alone() {
        let mut pictures = TakenPictures::default();
        for (queue, in_front) in [(queue(3, 7.), true), (queue(40, 7.), false), (None, true)] {
            assert!(pictures.handed());
            assert_eq!(pictures.look(queue, in_front), Next::Rest);
        }
        assert!(pictures.handed());
        for second in 0..5 {
            assert_eq!(
                pictures.look(queue(40, second as f64), true),
                Next::LookAgain
            );
        }
    }

    #[test]
    fn gives_up_after_three_tries() {
        let mut pictures = TakenPictures::default();
        for _ in 0..TRIES {
            assert_eq!(pictures.look(queue(40, 7.), true), Next::LookAgain);
            assert_eq!(pictures.look(queue(40, 7.), true), Next::Mend);
        }
        assert_eq!(pictures.look(queue(40, 7.), true), Next::LookAgain);
        assert_eq!(pictures.look(queue(40, 7.), true), Next::Rest);
    }
}
