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
}

#[cfg(not(target_os = "macos"))]
fn main() {}
