//! A key that another view in the window has: AppKit asks GPUI's view to perform it as a key
//! equivalent first, and it must not reach that view's input context, which would write an arrow
//! key's own character into the other view's text. AppKit makes a window on the main thread alone,
//! so this test has no harness. The window is never shown.

#[cfg(target_os = "macos")]
fn main() {
    use gpui::{
        AppContext, Application, Context, FocusHandle, InteractiveElement, IntoElement,
        KeyDownEvent, Render, Styled, Window, WindowOptions, div,
    };
    use objc2::{
        class, msg_send,
        runtime::{AnyClass, AnyObject, Bool, ClassBuilder, Sel},
        sel,
    };
    use objc2_foundation::{NSPoint, NSString};
    use raw_window_handle::{HasWindowHandle, RawWindowHandle};
    use std::{
        ptr,
        rc::Rc,
        sync::atomic::{AtomicUsize, Ordering::SeqCst},
    };

    // cargo nextest asks a test binary for its tests, and takes only this form.
    let has_arg = |name: &str| std::env::args().any(|arg| arg == name);
    if has_arg("--list") {
        if !has_arg("--ignored") {
            println!("key_equivalent: test");
        }
        return;
    }

    static HEARD: AtomicUsize = AtomicUsize::new(0);
    static ASKED: AtomicUsize = AtomicUsize::new(0);

    struct Page(FocusHandle);

    impl Render for Page {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            div()
                .track_focus(&self.0)
                .on_key_down(|event: &KeyDownEvent, _, _| {
                    assert_eq!(event.keystroke.key, "left");
                    HEARD.fetch_add(1, SeqCst);
                })
                .size_full()
        }
    }

    extern "C" fn yes(_: &AnyObject, _: Sel) -> Bool {
        Bool::YES
    }

    extern "C" fn no_input_context(_: &AnyObject, _: Sel) -> *mut AnyObject {
        ASKED.fetch_add(1, SeqCst);
        ptr::null_mut()
    }

    // SAFETY: The test runs on the main thread. No Dock icon and no menu bar: the policy is
    // `NSApplicationActivationPolicyProhibited`.
    unsafe {
        let app: *mut AnyObject = msg_send![class!(NSApplication), sharedApplication];
        let _: Bool = msg_send![app, setActivationPolicy: 2isize];
    }

    Application::with_platform(Rc::new(gpui_platform_macos::MacPlatform::new(true))).run(|cx| {
        let options = WindowOptions {
            show: false,
            focus: false,
            ..Default::default()
        };
        let window = cx
            .open_window(options, |window, cx| {
                let focus = cx.focus_handle();
                window.focus(&focus, cx);
                cx.new(|_| Page(focus))
            })
            .expect("a window");

        cx.spawn(async move |cx| {
            let view = window
                .update(cx, |_, window, _| {
                    let handle = HasWindowHandle::window_handle(window).expect("a window handle");
                    let RawWindowHandle::AppKit(handle) = handle.as_raw() else {
                        panic!("not an AppKit window");
                    };
                    handle.ns_view.as_ptr().cast::<AnyObject>()
                })
                .expect("the window is open");
            gpui::AnyWindowHandle::from(window)
                .update(cx, |_, window, cx| window.draw(cx).clear(cx))
                .expect("the window is open");

            // SAFETY: The subclass adds no ivars, and the window and its views stay to the end.
            unsafe {
                let class: &AnyClass = (*view).class();
                let mut counting =
                    ClassBuilder::new(c"KeyEquivalentTestView", class).expect("a test view class");
                counting.add_method(
                    sel!(inputContext),
                    no_input_context as extern "C" fn(_, Sel) -> *mut AnyObject,
                );
                AnyObject::set_class(&*view, counting.register());

                let mut field = ClassBuilder::new(c"KeyEquivalentTestField", class!(NSView))
                    .expect("a test field class");
                field.add_method(
                    sel!(acceptsFirstResponder),
                    yes as extern "C" fn(_, Sel) -> Bool,
                );
                let field: *mut AnyObject = msg_send![field.register(), new];
                let native_window: *mut AnyObject = msg_send![view, window];
                let beside: *mut AnyObject = msg_send![view, superview];
                let _: () = msg_send![beside, addSubview: field];

                let left = NSString::from_str("\u{f702}");
                // Pressed as the hardware's: with fn and the numeric pad.
                let press = |timestamp: f64| {
                    let event: *mut AnyObject = msg_send![
                        class!(NSEvent),
                        keyEventWithType: 10usize,
                        location: NSPoint::new(0., 0.),
                        modifierFlags: (1usize << 23) | (1 << 21),
                        timestamp: timestamp,
                        windowNumber: 0isize,
                        context: ptr::null_mut::<AnyObject>(),
                        characters: &*left,
                        charactersIgnoringModifiers: &*left,
                        isARepeat: false,
                        keyCode: 123u16
                    ];
                    let performed: bool = msg_send![native_window, performKeyEquivalent: event];
                    assert!(!performed, "nothing here takes the key");
                };

                for (responder, asked) in [(field, false), (view, true)] {
                    let took: bool = msg_send![native_window, makeFirstResponder: responder];
                    assert!(took);
                    HEARD.store(0, SeqCst);
                    ASKED.store(0, SeqCst);
                    press(1.);
                    assert_eq!(HEARD.load(SeqCst), 1, "GPUI hears the key once");
                    assert_eq!(
                        ASKED.load(SeqCst) > 0,
                        asked,
                        "its input context is asked only while its view has the keys"
                    );
                }
            }
            println!("a key another view has stays out of the input context ... ok");
            std::process::exit(0);
        })
        .detach();
    });
}

#[cfg(not(target_os = "macos"))]
fn main() {}
