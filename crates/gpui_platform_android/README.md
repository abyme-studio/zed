# gpui_platform_android

The experimental Android backend for [GPUI](https://gpui.rs) draws GPUI's
windows on the views of an app's own `Activity`. It handles touch, pens, mice
and keyboards, the soft keyboard's composing text, several windows at once,
file drops, and TalkBack and autofill through AccessKit.

Use [gpui_platform](https://crates.io/crates/gpui_platform) for the application
entry point, and this crate for what the app's Java or Kotlin side hands over:

1. The activity's `onCreate` calls a native function of the app's, which calls
   `start`. The first call starts GPUI's thread and runs `main` there.
2. Each window is a `SurfaceView`. Its callbacks call the functions in
   `windows`: `surface`, `resized` and `surface_gone`, then `touch`, `key`,
   `insets`, `focus` and the rest. Window 0 is on the activity itself. For each
   window after it, `on_opened` asks the app to show another activity.
3. The activity's lifecycle callbacks call `windows::life`.
4. `windows::on_keyboard` tells the view what its `InputConnection` holds, and
   `windows::edit` tells GPUI what the keyboard changed.
5. The view is its window's `AccessibilityNodeProvider`, answered by `a11y`.

The process ends when the activity finishes. The crate has no file picker,
credential store or `open_url` yet: they need the app's Java side.

Building an app needs the Android NDK. `cargo check --target
aarch64-linux-android` does not. The tests of `motion` and `typed_text` run on
any host.
