use objc2::{
    DefinedClass, MainThreadMarker, MainThreadOnly, Message, define_class, msg_send,
    rc::Retained,
    runtime::{AnyObject, Sel},
    sel,
};
use objc2_foundation::{NSObject, NSObjectProtocol, NSRunLoop, NSRunLoopCommonModes};
pub use objc2_quartz_core::CADisplayLink;
use std::{
    cell::{Cell, RefCell},
    rc::Rc,
    time::Duration,
};

struct DisplayLinkTargetIvars {
    callback: Box<dyn Fn()>,
}

define_class!(
    // SAFETY: `NSObject` has no subclassing requirements.
    #[unsafe(super(NSObject))]
    #[thread_kind = MainThreadOnly]
    #[ivars = DisplayLinkTargetIvars]
    struct DisplayLinkTarget;

    unsafe impl NSObjectProtocol for DisplayLinkTarget {}

    impl DisplayLinkTarget {
        #[unsafe(method(displayLinkFired:))]
        fn display_link_fired(&self, _link: &CADisplayLink) {
            // The callback may drop its `DisplayLink`, which calls `invalidate`
            // and releases the link's strong reference to `self`.
            let target = self.retain();
            (target.ivars().callback)();
        }
    }
);

impl DisplayLinkTarget {
    fn new(main_thread: MainThreadMarker, callback: impl Fn() + 'static) -> Retained<Self> {
        let this = Self::alloc(main_thread).set_ivars(DisplayLinkTargetIvars {
            callback: Box::new(callback),
        });
        // SAFETY: `NSObject`'s `init` is its designated initializer.
        unsafe { msg_send![super(this), init] }
    }
}

/// A main-run-loop `CADisplayLink` shared across Apple platforms (macOS 14+ and
/// iOS/iPadOS).
///
/// Unlike `CAMetalDisplayLink`, `CADisplayLink` only paces frames: the renderer
/// acquires drawables from `CAMetalLayer` and presents them immediately instead
/// of queuing them for a `targetPresentationTimestamp` several refreshes ahead.
///
/// The system may call back into the owner from any call on the link, so none is
/// made while `link` is borrowed.
pub struct DisplayLink {
    /// `None` while a new link is being created, and once invalidated.
    link: RefCell<Option<Retained<CADisplayLink>>>,
    target: Retained<DisplayLinkTarget>,
    /// What the owner last asked for, which a new link takes up.
    paused: Cell<bool>,
    invalidated: Cell<bool>,
    _main_thread: MainThreadMarker,
}

impl DisplayLink {
    /// Starts delivering vsync ticks on the main run loop in common modes using
    /// the `CADisplayLink` returned by `create(target, selector)`.
    pub fn new(
        main_thread: MainThreadMarker,
        create: impl FnOnce(&AnyObject, Sel) -> Retained<CADisplayLink>,
        callback: impl Fn() + 'static,
    ) -> Self {
        Self::build(main_thread, false, create, callback)
    }

    /// Creates a `CADisplayLink` registered on the main run loop in common
    /// modes, initially paused until [`Self::set_paused`] resumes it.
    pub fn new_paused(
        main_thread: MainThreadMarker,
        create: impl FnOnce(&AnyObject, Sel) -> Retained<CADisplayLink>,
        callback: impl Fn() + 'static,
    ) -> Self {
        Self::build(main_thread, true, create, callback)
    }

    fn build(
        main_thread: MainThreadMarker,
        paused: bool,
        create: impl FnOnce(&AnyObject, Sel) -> Retained<CADisplayLink>,
        callback: impl Fn() + 'static,
    ) -> Self {
        let this = Self {
            link: RefCell::new(None),
            target: DisplayLinkTarget::new(main_thread, callback),
            paused: Cell::new(paused),
            invalidated: Cell::new(false),
            _main_thread: main_thread,
        };
        this.attach(create);
        this
    }

    fn attach(&self, create: impl FnOnce(&AnyObject, Sel) -> Retained<CADisplayLink>) {
        let link = create(&self.target, sel!(displayLinkFired:));
        if self.is_invalidated() {
            link.invalidate();
            return;
        }
        let replaced = self.link.replace(Some(link.clone()));
        // Read only now: a wake or a stop during `create` counts.
        link.setPaused(self.paused.get());
        // SAFETY: `DisplayLinkTarget` is main-thread-only, so this runs on the
        // main thread, and the main run loop outlives the link.
        unsafe { link.addToRunLoop_forMode(&NSRunLoop::mainRunLoop(), NSRunLoopCommonModes) };
        // Set only if `create` itself recreated the link.
        if let Some(replaced) = replaced {
            replaced.invalidate();
        }
    }

    /// Replaces the `CADisplayLink` with a new one from `create`, keeping the
    /// callback and paused state. Does nothing once invalidated.
    pub fn recreate(&self, create: impl FnOnce(&AnyObject, Sel) -> Retained<CADisplayLink>) {
        if self.is_invalidated() {
            return;
        }
        let old = self.link.take();
        if let Some(old) = old {
            old.invalidate();
        }
        self.attach(create);
    }

    /// Starts delivering vsync ticks for the main display on iOS/iPadOS.
    #[cfg(target_os = "ios")]
    pub fn for_main_display(main_thread: MainThreadMarker, callback: impl Fn() + 'static) -> Self {
        Self::new(
            main_thread,
            |target, selector| {
                // SAFETY: `DisplayLink::new` supplies a target implementing `selector`.
                unsafe { CADisplayLink::displayLinkWithTarget_selector(target, selector) }
            },
            callback,
        )
    }

    pub fn set_paused(&self, paused: bool) {
        self.paused.set(paused);
        let link = self.link.borrow().clone();
        if let Some(link) = link {
            link.setPaused(paused);
        }
    }

    pub fn is_paused(&self) -> bool {
        let link = self.link.borrow().clone();
        link.map_or(self.paused.get(), |link| link.isPaused())
    }

    pub fn invalidate(&self) {
        self.invalidated.set(true);
        let link = self.link.take();
        if let Some(link) = link {
            link.invalidate();
        }
    }

    pub fn is_invalidated(&self) -> bool {
        self.invalidated.get()
    }
}

impl Drop for DisplayLink {
    fn drop(&mut self) {
        self.invalidate();
    }
}

#[derive(Debug, Clone, Copy)]
pub struct DisplayLinkDebugState {
    pub attached: bool,
    pub active: bool,
    pub paused: bool,
    pub woken: bool,
}

#[derive(Default)]
struct FrameDemand {
    /// Whether the owner currently permits display-link ticks (e.g. visible and
    /// not inside a synchronous transaction draw).
    active: Cell<bool>,
    /// Whether GPUI asked for a frame since the current tick began.
    woken: Cell<bool>,
    /// Whether GPUI has presented since the previous tick began.
    presented: Cell<bool>,
}

impl FrameDemand {
    fn stop(&self) {
        self.active.set(false);
        self.presented.set(false);
    }

    fn wake(&self) -> bool {
        self.woken.set(true);
        self.active.get()
    }

    fn can_draw_early(&self) -> bool {
        self.active.get() && !self.presented.get()
    }

    fn begin_frame(&self) {
        self.woken.set(false);
        self.presented.set(false);
    }

    fn should_pause_after_frame(&self) -> bool {
        !self.presented.get() && !self.woken.get()
    }
}

/// Whether a running link ticks. It may stand still though nothing paused it:
/// in a virtual machine on Apple silicon for up to a minute, until the pointer
/// moves (zed-industries/gpui#222), and when its display was replaced. As every
/// frame waits for a tick, the window would keep an old picture for as long.
#[derive(Default)]
struct TickWatch {
    /// Whether somebody looks, which they do for as long as the link runs.
    armed: Cell<bool>,
    ticked: Cell<bool>,
    /// Looks in a row with no tick before them.
    missed: Cell<u32>,
}

impl TickWatch {
    /// Longer than a tick takes at any refresh rate.
    const LATE: Duration = Duration::from_millis(250);
    /// Between two frames drawn with no tick.
    const PACE: Duration = Duration::from_millis(16);

    fn tick(&self) {
        self.ticked.set(true);
        self.missed.set(0);
    }

    fn pause(&self) -> Duration {
        match self.missed.get() {
            0 | 1 => Self::LATE,
            _ => Self::PACE,
        }
    }

    fn look(&self) -> Ticks {
        if self.ticked.replace(false) {
            return Ticks::Come;
        }
        self.missed.set(self.missed.get().saturating_add(1));
        match self.missed.get() {
            // The main thread may have been busy, with a tick waiting for it too.
            1 => Ticks::Come,
            2 => Ticks::Stopped,
            _ => Ticks::Missing,
        }
    }
}

/// What a look at a running link found.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Ticks {
    Come,
    /// None came for a while, seen for the first time since one did.
    Stopped,
    /// None has come since.
    Missing,
}

/// Demand-driven `CADisplayLink` frame state shared with GPUI's frame waker so
/// that waking a paused link does not need to acquire a platform window lock.
///
/// The link pauses after any tick in which GPUI neither presented nor asked for
/// another frame, so an idle window receives no callbacks.
pub struct DisplayLinkFrames {
    link: DisplayLink,
    demand: FrameDemand,
    watch: Rc<TickWatch>,
    on_run: Box<dyn Fn()>,
}

impl DisplayLinkFrames {
    /// `on_run` is called when the link begins to run and nobody watches it: the
    /// owner then runs [`Self::stand_in`]. It may hold its lock meanwhile.
    pub fn new(
        main_thread: MainThreadMarker,
        create: impl FnOnce(&AnyObject, Sel) -> Retained<CADisplayLink>,
        callback: impl Fn() + 'static,
        on_run: impl Fn() + 'static,
    ) -> Self {
        let watch = Rc::new(TickWatch::default());
        Self {
            link: DisplayLink::new_paused(main_thread, create, {
                let watch = watch.clone();
                move || {
                    watch.tick();
                    callback();
                }
            }),
            demand: FrameDemand::default(),
            watch,
            on_run: Box::new(on_run),
        }
    }

    pub fn resume(&self) {
        self.demand.active.set(true);
        self.run();
    }

    fn run(&self) {
        self.link.set_paused(false);
        if !self.watch.armed.replace(true) {
            self.watch.ticked.set(false);
            (self.on_run)();
        }
    }

    /// Watches the link for as long as it runs, and calls `draw` in its place
    /// while no tick comes, with `stopped` before the first of them. It ends, and
    /// `timer` with it, once the link is paused: when a frame was drawn that
    /// nobody followed with another, or the owner stopped it.
    pub async fn stand_in<T: Future>(
        frames: impl Fn() -> Option<Rc<Self>>,
        timer: impl Fn(Duration) -> T,
        stopped: impl Fn(&Self),
        draw: impl Fn(),
    ) {
        // The owner may go during a wait, so nothing of it is held over one.
        while let Some(pause) = frames().map(|frames| frames.watch.pause()) {
            timer(pause).await;
            let Some(frames) = frames() else {
                return;
            };
            match frames.look() {
                None => return,
                Some(Ticks::Come) => {}
                Some(Ticks::Stopped) => {
                    stopped(&frames);
                    draw();
                }
                Some(Ticks::Missing) => draw(),
            }
        }
    }

    /// `None` once the link is not to tick, so nobody watches it any more.
    fn look(&self) -> Option<Ticks> {
        if !self.demand.active.get() || self.link.is_paused() {
            self.watch.armed.set(false);
            return None;
        }
        Some(self.watch.look())
    }

    pub fn stop(&self) {
        self.demand.stop();
        self.link.set_paused(true);
    }

    pub fn invalidate(&self) {
        self.demand.stop();
        self.link.invalidate();
    }

    /// Replaces the `CADisplayLink` with a new one from `create`, keeping the
    /// frame demand and paused state. A wake, a stop or an invalidation that
    /// comes in while `create` runs holds for the new link.
    pub fn rebuild(&self, create: impl FnOnce(&AnyObject, Sel) -> Retained<CADisplayLink>) {
        self.link.recreate(create);
    }

    pub fn wake(&self) {
        if self.demand.wake() {
            self.run();
        }
    }

    pub fn has_pending_wake(&self) -> bool {
        self.demand.woken.get()
    }

    pub fn clear_pending_wake(&self) {
        self.demand.woken.set(false);
    }

    pub fn did_present(&self) {
        self.demand.presented.set(true);
    }

    /// Whether an input-triggered draw can present immediately without
    /// presenting more than once in the current refresh interval.
    pub fn can_draw_early(&self) -> bool {
        self.demand.can_draw_early()
    }

    pub fn begin_frame(&self) {
        self.demand.begin_frame();
    }

    /// Ends a tick, pausing the link if GPUI neither presented nor asked for
    /// another frame while it ran. Returns whether it paused.
    pub fn end_frame(&self) -> bool {
        let pause = self.demand.should_pause_after_frame();
        if pause {
            self.link.set_paused(true);
        }
        pause
    }

    pub fn debug_state(&self) -> DisplayLinkDebugState {
        DisplayLinkDebugState {
            attached: !self.link.is_invalidated(),
            active: self.demand.active.get(),
            paused: self.link.is_paused(),
            woken: self.demand.woken.get(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn frames_pause_only_when_gpui_neither_presents_nor_asks_again() {
        let demand = FrameDemand::default();

        demand.begin_frame();
        demand.presented.set(true);
        assert!(
            !demand.should_pause_after_frame(),
            "a frame that presented keeps the link running"
        );

        demand.begin_frame();
        demand.wake();
        assert!(
            !demand.should_pause_after_frame(),
            "a wake during the tick, like a throttled frame's retry, keeps it running"
        );

        demand.wake();
        demand.begin_frame();
        assert!(
            demand.should_pause_after_frame(),
            "a wake before the tick was served by it"
        );

        demand.presented.set(true);
        demand.begin_frame();
        assert!(
            demand.should_pause_after_frame(),
            "a present before the tick, like an input-driven frame, was not this tick's"
        );

        demand.begin_frame();
        assert!(
            demand.should_pause_after_frame(),
            "an idle tick pauses the link"
        );
    }

    #[test]
    fn a_link_that_stands_still_is_seen_and_said_once() {
        let watch = TickWatch::default();
        watch.tick();
        assert_eq!(watch.look(), Ticks::Come);
        assert_eq!(watch.pause(), TickWatch::LATE);

        assert_eq!(
            watch.look(),
            Ticks::Come,
            "a busy main thread gets a second look"
        );
        assert_eq!(watch.pause(), TickWatch::LATE);
        assert_eq!(watch.look(), Ticks::Stopped);
        assert_eq!(watch.pause(), TickWatch::PACE);
        assert_eq!(watch.look(), Ticks::Missing);
        assert_eq!(watch.look(), Ticks::Missing);
        assert_eq!(
            watch.pause(),
            TickWatch::PACE,
            "it is drawn as smoothly without it"
        );

        watch.tick();
        assert_eq!(watch.look(), Ticks::Come);
        assert_eq!(watch.pause(), TickWatch::LATE);
        assert_eq!(watch.look(), Ticks::Come);
        assert_eq!(watch.look(), Ticks::Stopped, "and said again the next time");
    }

    #[test]
    fn early_draws_cap_at_one_present_until_next_tick() {
        let demand = FrameDemand::default();
        assert!(
            !demand.can_draw_early(),
            "an inactive link does not draw early"
        );

        demand.active.set(true);
        assert!(
            demand.can_draw_early(),
            "idle active window draws the first keypress immediately"
        );

        demand.presented.set(true);
        assert!(
            !demand.can_draw_early(),
            "a second keypress before vsync waits for the display-link tick"
        );

        demand.begin_frame();
        assert!(
            demand.can_draw_early(),
            "the next vsync tick re-allows an early draw once idle"
        );

        demand.presented.set(true);
        demand.stop();
        assert!(!demand.can_draw_early());
        demand.active.set(true);
        assert!(
            demand.can_draw_early(),
            "stopping resets the presented flag"
        );
    }
}
