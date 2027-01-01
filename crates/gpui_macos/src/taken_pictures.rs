//! Sees that macOS no longer takes a window's pictures, and has it go on.
//!
//! Seen at an app's first start on a busy virtual Mac: the window server puts the window's next picture
//! off and never comes back to it. Each hand-over reports success, `presentedTime` says nothing in a
//! virtual Mac, and the screen keeps the picture from before until another app comes to the front. The
//! layer's queue alone tells: pictures wait in it, and the time of the last one taken stands still.
//! Asking to be active, as the app is, has the window server take those that wait. What was handed over
//! after them is lost, so the window's picture is then handed over again.
use super::window::MacWindowState;
use gpui::BackgroundExecutor;
use objc2::{class, msg_send, rc::Retained, runtime::AnyObject};
use objc2_app_kit::{NSWindow, NSWindowOcclusionState};
use objc2_quartz_core::CAMetalLayer;
use parking_lot::Mutex;
use std::{
    ffi::{c_ulong, c_void},
    rc::Weak,
    sync::{OnceLock, atomic::Ordering},
    time::Duration,
};

const LOOK: Duration = Duration::from_secs(1);
/// What does not help the third time never will.
const TRIES: u8 = 3;

/// What a window's queue said: how many pictures wait, and when macOS took the last.
#[derive(Clone, Copy, PartialEq, Debug)]
struct Queue {
    waiting: usize,
    taken: f64,
}

#[derive(PartialEq, Debug)]
enum Next {
    /// Nothing waits, so nobody looks until another picture is handed over.
    Rest,
    LookAgain,
    /// As `LookAgain`, and the log is told why nothing is asked.
    Say,
    Ask,
    /// It takes them again: the window's picture is to be handed over once more.
    ShowAgain,
}

#[derive(Default)]
pub(crate) struct TakenPictures {
    looking: bool,
    before: Option<Queue>,
    tries: u8,
    show_again: bool,
    /// The last one taken, as a look found it while the window was not in front.
    behind: Option<f64>,
    /// The log has this wait, which ends when nobody looks any more.
    said: bool,
}

impl TakenPictures {
    /// A picture was handed over. Whether a look is to be started.
    pub(crate) fn handed(&mut self) -> bool {
        let starts = !std::mem::replace(&mut self.looking, true);
        self.said &= !starts;
        starts
    }

    /// Whether the next frame is to be handed over though nothing in it changed. Said once.
    pub(crate) fn take_show_again(&mut self) -> bool {
        std::mem::take(&mut self.show_again)
    }

    fn look(&mut self, queue: Option<Queue>, in_front: bool) -> Next {
        let before = self.before.take();
        let behind = self.behind.take();
        // Behind another app or out of sight none is taken, and coming back to the front hands none over.
        if !in_front && let Some(queue) = queue.filter(|queue| queue.waiting > 0) {
            self.behind = Some(queue.taken);
            let stands = behind == Some(queue.taken);
            return if stands && !std::mem::replace(&mut self.said, true) {
                Next::Say
            } else {
                Next::LookAgain
            };
        }
        if in_front
            && let Some(queue) = queue.filter(|queue| queue.waiting > 0)
            && before.is_none_or(|before| before.taken == queue.taken)
        {
            if before.is_some() {
                if self.tries == TRIES {
                    self.looking = false;
                    return Next::Rest;
                }
                self.tries += 1;
            }
            self.before = Some(queue);
            return if before.is_some() {
                Next::Ask
            } else {
                Next::LookAgain
            };
        }
        if in_front && std::mem::take(&mut self.tries) > 0 {
            self.looking = false;
            self.show_again = true;
            return Next::ShowAgain;
        }
        if in_front && queue.is_some_and(|queue| queue.waiting > 0) {
            self.before = queue;
            return Next::LookAgain;
        }
        self.looking = false;
        Next::Rest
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
        if state.closed.load(Ordering::Acquire) {
            return;
        }
        let queue = state.picture_layer().and_then(read);
        let (active, visible) = is_in_front(state.native_window());
        match state.taken_pictures.look(queue, active && visible) {
            Next::Rest => return,
            Next::LookAgain => {}
            Next::Say => log::warn!(
                "macOS takes no more of the window's pictures ({queue:?}), and it is not in front (app active: {active}, window visible: {visible}): nothing is asked until it is"
            ),
            Next::ShowAgain => {
                state.wake_frames();
                return;
            }
            Next::Ask => {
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

/// How many pictures wait; it writes the times of the oldest and the newest of them where it is given a place.
type Waiting = unsafe extern "C" fn(*const c_void, *mut f64, *mut f64) -> usize;
type Taken = unsafe extern "C" fn(*const c_void) -> f64;
type TypeId = unsafe extern "C" fn() -> c_ulong;

/// The queue behind the layer's contents. Its functions are QuartzCore's own and undocumented, so they
/// are asked for by name: without one nothing is watched.
fn read(layer: &CAMetalLayer) -> Option<Queue> {
    static FUNCTIONS: OnceLock<Option<(TypeId, Waiting, Taken)>> = OnceLock::new();
    let (type_id, waiting, taken) = (*FUNCTIONS.get_or_init(|| {
        // SAFETY: each name is looked up and, where it is there, has the signature given above, as its code in
        // macOS 26.6 reads.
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
    // SAFETY: `contents` is held for as long as it is asked, and only an image queue is given to its functions, with no
    // place for the times it would write.
    unsafe {
        let contents: Option<Retained<AnyObject>> = msg_send![layer, contents];
        let contents = contents?;
        let queue = Retained::as_ptr(&contents).cast::<c_void>();
        if core_foundation_sys::base::CFGetTypeID(queue) != type_id() as usize {
            return None;
        }
        Some(Queue {
            waiting: waiting(queue, std::ptr::null_mut(), std::ptr::null_mut()),
            taken: taken(queue),
        })
    }
}

fn function(name: &std::ffi::CStr) -> Option<*mut c_void> {
    // SAFETY: a lookup by a name that ends in zero.
    let found = unsafe { libc::dlsym(libc::RTLD_DEFAULT, name.as_ptr()) };
    (!found.is_null()).then_some(found)
}

/// Whether the app is the active one, and whether anything of the window is in sight: in front it is both.
fn is_in_front(window: &NSWindow) -> (bool, bool) {
    // SAFETY: as in `watch`.
    let active: bool = unsafe {
        let app: *mut AnyObject = msg_send![class!(NSApplication), sharedApplication];
        msg_send![app, isActive]
    };
    let visible = window
        .occlusionState()
        .contains(NSWindowOcclusionState::Visible);
    (active, visible)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn queue(waiting: usize, taken: f64) -> Option<Queue> {
        Some(Queue { waiting, taken })
    }

    #[test]
    fn asks_once_none_was_taken_between_two_looks_and_then_shows_again() {
        let mut pictures = TakenPictures::default();
        assert!(pictures.handed());
        assert!(!pictures.handed());
        assert_eq!(pictures.look(queue(2, 7.), true), Next::LookAgain);
        assert_eq!(pictures.look(queue(2, 7.), true), Next::Ask);
        assert!(!pictures.take_show_again());
        assert_eq!(pictures.look(queue(0, 9.), true), Next::ShowAgain);
        assert!(pictures.take_show_again());
        assert!(!pictures.take_show_again());
        assert!(pictures.handed());
        assert_eq!(pictures.look(queue(0, 9.1), true), Next::Rest);
        assert!(pictures.handed());
    }

    #[test]
    fn leaves_a_healthy_or_hidden_window_alone() {
        let mut pictures = TakenPictures::default();
        for (queue, in_front) in [(queue(0, 7.), true), (queue(0, 7.), false), (None, true)] {
            assert!(pictures.handed());
            assert_eq!(pictures.look(queue, in_front), Next::Rest);
        }
        assert!(pictures.handed());
        for second in 0..5 {
            assert_eq!(
                pictures.look(queue(2, second as f64), true),
                Next::LookAgain
            );
        }
    }

    #[test]
    fn asks_nothing_behind_another_app_and_looks_on_until_it_is_in_front() {
        let mut pictures = TakenPictures::default();
        for _ in 0..5 {
            assert_ne!(pictures.look(queue(2, 7.), false), Next::Ask);
        }
        assert_eq!(pictures.look(queue(2, 7.), true), Next::LookAgain);
        assert_eq!(pictures.look(queue(2, 7.), true), Next::Ask);
    }

    #[test]
    fn says_once_a_wait_that_it_is_not_in_front() {
        let mut pictures = TakenPictures::default();
        for _ in 0..2 {
            assert!(pictures.handed());
            // One taken between two looks is no wait.
            for (taken, next) in [
                (6., Next::LookAgain),
                (7., Next::LookAgain),
                (7., Next::Say),
                (7., Next::LookAgain),
                (8., Next::LookAgain),
                (8., Next::LookAgain),
            ] {
                assert_eq!(pictures.look(queue(2, taken), false), next);
            }
            assert_eq!(pictures.look(queue(0, 9.), false), Next::Rest);
        }
    }

    #[test]
    fn gives_up_after_three_tries() {
        let mut pictures = TakenPictures::default();
        assert_eq!(pictures.look(queue(2, 7.), true), Next::LookAgain);
        for _ in 0..TRIES {
            assert_eq!(pictures.look(queue(2, 7.), true), Next::Ask);
        }
        assert_eq!(pictures.look(queue(2, 7.), true), Next::Rest);
    }
}
