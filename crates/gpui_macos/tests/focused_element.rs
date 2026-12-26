//! The element a window names to assistive technology as the one with the focus. AppKit makes a
//! window on the main thread alone, so this test has no harness. The window is never shown: a
//! subclass says it is the key one.

#[cfg(target_os = "macos")]
fn main() {
    use gpui::{
        AppContext, Application, Context, FocusHandle, InteractiveElement, IntoElement, Render,
        Role, StatefulInteractiveElement, Styled, Window, WindowOptions, div,
    };
    use objc2::{
        class, msg_send,
        rc::Retained,
        runtime::{AnyClass, AnyObject, Bool, ClassBuilder, Sel},
        sel,
    };
    use objc2_foundation::{NSArray, NSString};
    use raw_window_handle::{HasWindowHandle, RawWindowHandle};
    use std::{ptr, rc::Rc};

    // cargo nextest asks a test binary for its tests, and takes only this form.
    let has_arg = |name: &str| std::env::args().any(|arg| arg == name);
    if has_arg("--list") {
        if !has_arg("--ignored") {
            println!("focused_element: test");
        }
        return;
    }

    struct Field(FocusHandle);

    impl Render for Field {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            div()
                .id("field")
                .role(Role::TextInput)
                .aria_label("Message")
                .track_focus(&self.0)
                .size_full()
        }
    }

    extern "C" fn yes(_: &AnyObject, _: Sel) -> Bool {
        Bool::YES
    }

    // SAFETY: This runs on the main thread, and `window` is a live window.
    fn focused_label(window: *mut AnyObject) -> Option<String> {
        unsafe {
            let focused: *mut AnyObject = msg_send![window, accessibilityFocusedUIElement];
            if focused.is_null() || focused == window {
                return None;
            }
            let title: Option<Retained<NSString>> = msg_send![focused, accessibilityTitle];
            let label: Option<Retained<NSString>> = msg_send![focused, accessibilityLabel];
            [title, label]
                .into_iter()
                .flatten()
                .map(|text| text.to_string())
                .find(|text| !text.is_empty())
        }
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
                cx.new(|_| Field(focus))
            })
            .expect("a window");

        cx.spawn(async move |cx| {
            let native_window = window
                .update(cx, |_, window, _| {
                    let handle = HasWindowHandle::window_handle(window).expect("a window handle");
                    let RawWindowHandle::AppKit(handle) = handle.as_raw() else {
                        panic!("not an AppKit window");
                    };
                    // SAFETY: The handle is the window's live view.
                    let native_window: *mut AnyObject = unsafe {
                        msg_send![handle.ns_view.as_ptr().cast::<AnyObject>(), window]
                    };
                    native_window
                })
                .expect("the window is open");

            // SAFETY: The subclass adds no ivars, and the window stays open to the end.
            unsafe {
                let class: &AnyClass = (*native_window).class();
                let mut key = ClassBuilder::new(c"FocusedElementTestWindow", class)
                    .expect("a test window class");
                key.add_method(sel!(isKeyWindow), yes as extern "C" fn(_, Sel) -> Bool);
                AnyObject::set_class(&*native_window, key.register());

                let _: () =
                    msg_send![native_window, windowDidBecomeKey: ptr::null_mut::<AnyObject>()];

                // Assistive technology asks for the elements, which turns accessibility on.
                let content_view: *mut AnyObject = msg_send![native_window, contentView];
                let _: Option<Retained<NSArray>> = msg_send![content_view, accessibilityChildren];
            }

            // By the window alone: a draw renders the view, which its own handle holds.
            gpui::AnyWindowHandle::from(window)
                .update(cx, |_, window, cx| window.draw(cx).clear(cx))
                .expect("the window is open");

            assert_eq!(
                focused_label(native_window).as_deref(),
                Some("Message"),
                "the window names the focused element"
            );
            println!("the window names the focused element ... ok");
            std::process::exit(0);
        })
        .detach();
    });
}

#[cfg(not(target_os = "macos"))]
fn main() {}
