use gpui::A11yCallbacks;
use objc2_ui_kit::UIView;
use std::cell::RefCell;

/// GPUI's AccessKit tree, read by VoiceOver and by XCUITest through AccessKit's iOS adapter, which
/// subclasses the window's view.
#[derive(Default)]
pub(super) struct Accessibility {
    /// `None` until GPUI starts accessibility.
    adapter: RefCell<Option<accesskit_ios::SubclassingAdapter>>,
}

impl Accessibility {
    /// Attaches the adapter to `view`. A second call keeps the first adapter.
    pub(super) fn init(&self, view: &UIView, callbacks: A11yCallbacks) {
        let mut adapter = self.adapter.borrow_mut();
        if adapter.is_some() {
            return;
        }
        // SAFETY: the pointer is of a live view, which the adapter retains, and GPUI is on the
        // main thread.
        *adapter = Some(unsafe {
            accesskit_ios::SubclassingAdapter::new(
                std::ptr::from_ref(view).cast_mut().cast(),
                ActivationHandler(callbacks.activation),
                ActionHandler(callbacks.action),
                DeactivationHandler(callbacks.deactivation),
            )
        });
    }

    pub(super) fn update(&self, tree_update: accesskit::TreeUpdate) {
        let events = self
            .adapter
            .borrow()
            .as_ref()
            .and_then(|adapter| adapter.update_if_active(|| tree_update));
        // UIKit may ask for the tree again while it hears of the changes.
        if let Some(events) = events {
            events.raise();
        }
    }
}

struct ActivationHandler(Box<dyn Fn() -> Option<accesskit::TreeUpdate> + Send + 'static>);

impl accesskit::ActivationHandler for ActivationHandler {
    fn request_initial_tree(&mut self) -> Option<accesskit::TreeUpdate> {
        (self.0)()
    }
}

struct ActionHandler(Box<dyn Fn(accesskit::ActionRequest) + Send + 'static>);

impl accesskit::ActionHandler for ActionHandler {
    fn do_action(&mut self, request: accesskit::ActionRequest) {
        (self.0)(request);
    }
}

struct DeactivationHandler(Box<dyn Fn() + Send + 'static>);

impl accesskit::DeactivationHandler for DeactivationHandler {
    fn deactivate_accessibility(&mut self) {
        (self.0)();
    }
}
