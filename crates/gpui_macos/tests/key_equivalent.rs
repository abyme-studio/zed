//! A key that another view in the window has: AppKit asks GPUI's view to perform it as a key
//! equivalent first, and it must not reach that view's input context, which would write an arrow
//! key's own character into the other view's text. Nor must a Cmd key while a word is composed: the
//! input method would keep it from the app. One press of cmd-=, which AppKit offers twice, is heard
//! once. Option-Return reaches the input context before the page, Return after it. AppKit makes a window on the main thread alone,
//! so this test has no harness. The window is never shown.

#[cfg(target_os = "macos")]
fn main() {
    use gpui::{
        App, AppContext, Application, Bounds, Context, FocusHandle, InputHandler,
        InteractiveElement, IntoElement, KeyDownEvent, ParentElement, Pixels, Point, Render,
        Styled, UTF16Selection, Window, WindowOptions, canvas, div,
    };
    use objc2::{
        class, msg_send,
        runtime::{AnyClass, AnyObject, Bool, ClassBuilder, Sel},
        sel,
    };
    use objc2_foundation::{NSPoint, NSString};
    use raw_window_handle::{HasWindowHandle, RawWindowHandle};
    use std::{
        cell::Cell,
        ops::Range,
        ptr,
        rc::Rc,
        sync::atomic::{AtomicBool, AtomicUsize, Ordering::SeqCst},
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
    /// How often the input context had been asked as the page heard its last key.
    static ASKED_BEFORE: AtomicUsize = AtomicUsize::new(0);

    static COMPOSING: AtomicBool = AtomicBool::new(false);

    /// A field whose text is one letter, being composed while `COMPOSING`.
    struct Field;

    impl InputHandler for Field {
        fn selected_text_range(
            &mut self,
            _: bool,
            _: &mut Window,
            _: &mut App,
        ) -> Option<UTF16Selection> {
            Some(UTF16Selection {
                range: 1..1,
                reversed: false,
            })
        }

        fn marked_text_range(&mut self, _: &mut Window, _: &mut App) -> Option<Range<usize>> {
            COMPOSING.load(SeqCst).then_some(0..1)
        }

        fn text_for_range(
            &mut self,
            _: Range<usize>,
            _: &mut Option<Range<usize>>,
            _: &mut Window,
            _: &mut App,
        ) -> Option<String> {
            None
        }

        fn replace_text_in_range(
            &mut self,
            _: Option<Range<usize>>,
            _: &str,
            _: &mut Window,
            _: &mut App,
        ) {
        }

        fn replace_and_mark_text_in_range(
            &mut self,
            _: Option<Range<usize>>,
            _: &str,
            _: Option<Range<usize>>,
            _: &mut Window,
            _: &mut App,
        ) {
        }

        fn unmark_text(&mut self, _: &mut Window, _: &mut App) {}

        fn bounds_for_range(
            &mut self,
            _: Range<usize>,
            _: &mut Window,
            _: &mut App,
        ) -> Option<Bounds<Pixels>> {
            None
        }

        // As a field a person types in; a terminal's keeps every key its own.
        fn prefers_ime_for_printable_keys(&mut self, _: &mut Window, _: &mut App) -> bool {
            true
        }

        fn character_index_for_point(
            &mut self,
            _: Point<Pixels>,
            _: &mut Window,
            _: &mut App,
        ) -> Option<usize> {
            None
        }
    }

    struct Page(FocusHandle);

    impl Render for Page {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            let focus = self.0.clone();
            div()
                .track_focus(&self.0)
                .on_key_down(|event: &KeyDownEvent, _, _| {
                    let keys: &[&str] = if event.keystroke.modifiers.platform {
                        &["k", "=", "+"]
                    } else {
                        &["left", "enter"]
                    };
                    assert!(keys.contains(&event.keystroke.key.as_str()));
                    ASKED_BEFORE.store(ASKED.load(SeqCst), SeqCst);
                    HEARD.fetch_add(1, SeqCst);
                })
                .size_full()
                .child(canvas(
                    |_, _, _| {},
                    move |_, _, window, cx| window.handle_input(&focus, Field, cx),
                ))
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

    Application::with_platform(Rc::new(gpui_macos::MacPlatform::new(true))).run(|cx| {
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
                let letter = NSString::from_str("k");
                // The arrow as the hardware's: with fn and the numeric pad.
                let left = (&*left, (1usize << 23) | (1 << 21), 123u16);
                let command_k = (&*letter, 1usize << 20, 40u16);
                let event = |(characters, modifiers, code): (&NSString, usize, u16),
                             time: f64|
                 -> *mut AnyObject {
                    msg_send![
                        class!(NSEvent),
                        keyEventWithType: 10usize,
                        location: NSPoint::new(0., 0.),
                        modifierFlags: modifiers,
                        timestamp: time,
                        windowNumber: 0isize,
                        context: ptr::null_mut::<AnyObject>(),
                        characters: characters,
                        charactersIgnoringModifiers: characters,
                        isARepeat: false,
                        keyCode: code
                    ]
                };
                // Each press has a time of its own, as the hardware's have.
                let time = Cell::new(1f64);
                let offer = |key| {
                    let performed: bool =
                        msg_send![native_window, performKeyEquivalent: event(key, time.get())];
                    assert!(!performed, "nothing here takes the key");
                };
                let press = |key| {
                    time.set(time.get() + 1.);
                    offer(key);
                };

                for (responder, asked) in [(field, false), (view, true)] {
                    let took: bool = msg_send![native_window, makeFirstResponder: responder];
                    assert!(took);
                    HEARD.store(0, SeqCst);
                    ASKED.store(0, SeqCst);
                    press(left);
                    assert_eq!(HEARD.load(SeqCst), 1, "GPUI hears the key once");
                    assert_eq!(
                        ASKED.load(SeqCst) > 0,
                        asked,
                        "its input context is asked only while its view has the keys"
                    );
                }

                // The view has the keys here, and its field a word begun.
                COMPOSING.store(true, SeqCst);
                for (key, asked) in [(left, true), (command_k, false)] {
                    HEARD.store(0, SeqCst);
                    ASKED.store(0, SeqCst);
                    press(key);
                    assert_eq!(HEARD.load(SeqCst), 1, "GPUI hears the key once");
                    assert_eq!(
                        ASKED.load(SeqCst) > 0,
                        asked,
                        "a word being composed has every key but Cmd's first"
                    );
                }

                // What AppKit does with one press of cmd-= that nobody takes: "=", then "+", as another
                // event of the same time and key, then the key down, as the first.
                COMPOSING.store(false, SeqCst);
                let (equal, plus) = (NSString::from_str("="), NSString::from_str("+"));
                let equal = (&*equal, 1usize << 20, 24u16);
                let plus = (&*plus, 1usize << 20, 24u16);
                HEARD.store(0, SeqCst);
                for heard in 1..=2 {
                    press(equal);
                    offer(plus);
                    let _: () = msg_send![view, keyDown: event(equal, time.get())];
                    assert_eq!(HEARD.load(SeqCst), heard, "GPUI hears each press once");
                }

                // Nothing is marked: Korean writes the syllable it makes as text.
                let enter = NSString::from_str("\r");
                for (modifiers, first) in [(1usize << 19, true), (0, false), (1 << 17, false)] {
                    HEARD.store(0, SeqCst);
                    ASKED.store(0, SeqCst);
                    time.set(time.get() + 1.);
                    let _: () =
                        msg_send![view, keyDown: event((&*enter, modifiers, 36), time.get())];
                    assert_eq!(HEARD.load(SeqCst), 1, "GPUI hears the key once");
                    assert_eq!(
                        ASKED_BEFORE.load(SeqCst) > 0,
                        first,
                        "Option-Return alone is the input method's first"
                    );
                }
            }
            println!("a key another view has stays out of the input context ... ok");
            println!("a Cmd key in a composed word stays out of it too ... ok");
            println!("a press of cmd-= offered twice is heard once ... ok");
            println!("Option-Return is the input method's before the page's ... ok");
            std::process::exit(0);
        })
        .detach();
    });
}

#[cfg(not(target_os = "macos"))]
fn main() {}
