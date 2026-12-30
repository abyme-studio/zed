//! A view's real `CADisplayLink`, made anew while its window calls back into it.
//! AppKit makes one on the main thread alone, so this test has no harness. The
//! view is in no window: nothing is shown.

#[cfg(target_os = "macos")]
fn main() {
    use gpui_platform_apple::display_link::DisplayLinkFrames;
    use objc2::MainThreadMarker;
    use objc2_app_kit::NSView;

    // cargo nextest asks a test binary for its tests, and takes only this form.
    let has_arg = |name: &str| std::env::args().any(|arg| arg == name);
    if has_arg("--list") {
        if !has_arg("--ignored") {
            println!("display_link: test");
        }
        return;
    }

    let main_thread = MainThreadMarker::new().expect("runs on the main thread");
    let view = NSView::new(main_thread);
    let frames = DisplayLinkFrames::new(
        main_thread,
        // SAFETY: `DisplayLink` supplies a target implementing the selector.
        |target, selector| unsafe { view.displayLinkWithTarget_selector(target, selector) },
        || {},
        || {},
    );
    // What AppKit's call back into the view does comes first, as it does while
    // the link is being created.
    let rebuild = |call_back: &dyn Fn()| {
        frames.rebuild(|target, selector| {
            call_back();
            // SAFETY: as above.
            unsafe { view.displayLinkWithTarget_selector(target, selector) }
        });
    };
    let sleep = || {
        frames.resume();
        frames.begin_frame();
        assert!(frames.end_frame(), "an idle tick pauses the link");
        assert!(frames.debug_state().paused);
    };

    sleep();
    rebuild(&|| {});
    assert!(frames.debug_state().paused, "a paused link stays paused");

    rebuild(&|| frames.wake());
    assert!(!frames.debug_state().paused, "a wake during creation holds");

    rebuild(&|| {});
    assert!(!frames.debug_state().paused, "a running link keeps running");

    rebuild(&|| {
        frames.wake();
        frames.stop();
    });
    assert!(frames.debug_state().paused, "a stop after a wake holds");

    rebuild(&|| {
        frames.stop();
        frames.resume();
    });
    assert!(!frames.debug_state().paused, "a resume after a stop holds");

    rebuild(&|| rebuild(&|| frames.stop()));
    assert!(
        frames.debug_state().paused,
        "a link rebuilt within a rebuild"
    );

    rebuild(&|| frames.invalidate());
    assert!(!frames.debug_state().attached, "an invalidation holds");
    rebuild(&|| panic!("an invalidated link is not made again"));

    println!("a link made anew keeps what came in meanwhile ... ok");
    draws_while_the_link_stands_still(main_thread);
}

/// No run loop runs here, so the link never ticks: its clock stands still.
#[cfg(target_os = "macos")]
fn draws_while_the_link_stands_still(main_thread: objc2::MainThreadMarker) {
    use gpui_platform_apple::display_link::DisplayLinkFrames;
    use objc2_app_kit::NSView;
    use std::{
        cell::Cell,
        future::{Future, poll_fn},
        rc::Rc,
        task::{Context, Poll, Waker},
    };

    let view = NSView::new(main_thread);
    let runs = Rc::new(Cell::new(0));
    let frames = Rc::new(DisplayLinkFrames::new(
        main_thread,
        // SAFETY: `DisplayLink` supplies a target implementing the selector.
        |target, selector| unsafe { view.displayLinkWithTarget_selector(target, selector) },
        || panic!("the clock stands still"),
        {
            let runs = runs.clone();
            move || runs.set(runs.get() + 1)
        },
    ));

    let (timers, over) = (Cell::new(0), Cell::new(false));
    let (stops, draws, asks_again) = (Cell::new(0), Cell::new(0), Cell::new(true));
    let watch = || {
        Box::pin(DisplayLinkFrames::stand_in(
            || Some(frames.clone()),
            |_| {
                timers.set(timers.get() + 1);
                poll_fn(|_| match over.replace(false) {
                    true => Poll::Ready(()),
                    false => Poll::Pending,
                })
            },
            |_| stops.set(stops.get() + 1),
            || {
                frames.begin_frame();
                draws.set(draws.get() + 1);
                if asks_again.get() {
                    frames.wake();
                }
                frames.end_frame();
            },
        ))
    };
    let mut context = Context::from_waker(Waker::noop());

    assert_eq!(runs.get(), 0, "nobody asked for a frame: nobody watches");
    frames.wake();
    assert_eq!(runs.get(), 0, "nor for a window that is not to draw yet");

    frames.resume();
    frames.wake();
    assert_eq!(
        runs.get(),
        1,
        "one watch, however often a frame is asked for"
    );
    let mut watching = watch();
    assert!(watching.as_mut().poll(&mut context).is_pending());
    let mut wait_ends = || {
        over.set(true);
        watching.as_mut().poll(&mut context)
    };
    assert!(wait_ends().is_pending());
    assert_eq!(draws.get(), 0, "a late tick is waited for once more");
    assert!(wait_ends().is_pending());
    assert_eq!(
        (stops.get(), draws.get()),
        (1, 1),
        "then it draws by itself"
    );
    assert!(wait_ends().is_pending());
    assert_eq!((stops.get(), draws.get()), (1, 2), "and goes on doing so");

    asks_again.set(false);
    assert!(wait_ends().is_pending());
    assert_eq!(draws.get(), 3, "the last frame anybody asked for");
    let begun = timers.get();
    assert!(wait_ends().is_ready(), "at rest nobody watches");
    assert_eq!((timers.get(), draws.get()), (begun, 3), "and no timer runs");

    frames.wake();
    assert_eq!(runs.get(), 2, "the next frame asked for is watched again");
    let mut watching = watch();
    assert!(watching.as_mut().poll(&mut context).is_pending());
    let begun = timers.get();
    // What a window does as it is covered, hidden, or its display sleeps.
    frames.stop();
    frames.wake();
    over.set(true);
    assert!(watching.as_mut().poll(&mut context).is_ready());
    assert_eq!(draws.get(), 3, "a window nobody sees is not drawn");
    frames.wake();
    assert_eq!((runs.get(), timers.get()), (2, begun), "nor watched");

    frames.resume();
    assert_eq!(runs.get(), 3, "until it is seen again");

    println!("a link that stands still is stood in for, only while asked ... ok");
}

#[cfg(not(target_os = "macos"))]
fn main() {}
