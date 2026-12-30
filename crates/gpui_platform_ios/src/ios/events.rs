//! Conversion from UIKit events to GPUI input events.

use std::time::Duration;

use gpui::{
    BackGestureEvent, BackGesturePhase, Instant, Modifiers, PenTilt, Pixels, Point, PointerInfo,
    PointerKind, ScrollDelta, ScrollEvent, ScrollSource, TouchId, TouchPhase, TouchSample, px,
};
use objc2_core_foundation::CGPoint;
use objc2_foundation::NSProcessInfo;
use objc2_ui_kit::{
    UIEvent, UIGestureRecognizerState, UIKeyModifierFlags, UIPanGestureRecognizer, UIRectEdge,
    UIScreenEdgePanGestureRecognizer, UITouch, UITouchPhase, UITouchType, UIView,
};

/// A release faster than this, in points per second toward going back, commits
/// a back gesture regardless of how far it travelled.
const BACK_COMMIT_VELOCITY: f64 = 300.;

/// Converts a step of the screen-edge back gesture, whose `Started` phase was
/// already delivered when the recognizer asked to begin.
///
/// Like `UINavigationController`, a release commits when the gesture is past
/// halfway without flicking back, or when it flicks forward quickly. Returns
/// `None` for states that carry no step.
pub(super) fn back_event(
    recognizer: &UIScreenEdgePanGestureRecognizer,
    view: &UIView,
    start_position: Point<Pixels>,
) -> Option<BackGestureEvent> {
    // Gestures from the right edge move content leftward toward going back.
    let direction = if recognizer.edges() == UIRectEdge::Right {
        -1.
    } else {
        1.
    };
    let width = view.bounds().size.width.max(1.);
    let travel = recognizer.translationInView(Some(view)).x * direction;
    let progress = (travel / width).clamp(0., 1.);
    let phase = match recognizer.state() {
        UIGestureRecognizerState::Began | UIGestureRecognizerState::Changed => {
            BackGesturePhase::Progressed
        }
        UIGestureRecognizerState::Ended => {
            let velocity = recognizer.velocityInView(Some(view)).x * direction;
            if velocity > BACK_COMMIT_VELOCITY
                || (progress > 0.5 && velocity > -BACK_COMMIT_VELOCITY)
            {
                BackGesturePhase::Committed
            } else {
                BackGesturePhase::Cancelled
            }
        }
        UIGestureRecognizerState::Cancelled | UIGestureRecognizerState::Failed => {
            BackGesturePhase::Cancelled
        }
        _ => return None,
    };
    Some(BackGestureEvent {
        phase,
        start_position,
        progress: progress as f32,
    })
}

pub(super) fn touch_location_in_view(touch: &UITouch, view: &UIView) -> Point<Pixels> {
    let location = touch.locationInView(Some(view));
    Point::new(px(location.x as f32), px(location.y as f32))
}

pub(super) fn touch_phase(touch: &UITouch) -> TouchPhase {
    match touch.phase() {
        UITouchPhase::Began => TouchPhase::Started,
        UITouchPhase::Moved | UITouchPhase::Stationary => TouchPhase::Moved,
        UITouchPhase::Ended => TouchPhase::Ended,
        _ => TouchPhase::Cancelled,
    }
}

pub(super) fn touch_id(touch: &UITouch) -> TouchId {
    TouchId(touch as *const UITouch as usize as u64)
}

/// Converts one step of a trackpad or mouse-wheel scroll gesture.
///
/// The recognizer's translation is reset after each step, so every event carries
/// only the movement since the previous one. UIKit reports the translation in
/// the direction the content should move, which matches GPUI's pixel deltas.
/// Returns `None` for states that carry no scroll.
pub(super) fn scroll_event(
    recognizer: &UIPanGestureRecognizer,
    view: &UIView,
) -> Option<ScrollEvent> {
    let touch_phase = match recognizer.state() {
        UIGestureRecognizerState::Began => TouchPhase::Started,
        UIGestureRecognizerState::Changed => TouchPhase::Moved,
        UIGestureRecognizerState::Ended => TouchPhase::Ended,
        UIGestureRecognizerState::Cancelled | UIGestureRecognizerState::Failed => {
            TouchPhase::Cancelled
        }
        _ => return None,
    };
    let translation = recognizer.translationInView(Some(view));
    recognizer.setTranslation_inView(CGPoint::ZERO, Some(view));
    let location = recognizer.locationInView(Some(view));
    Some(ScrollEvent {
        position: Point::new(px(location.x as f32), px(location.y as f32)),
        delta: ScrollDelta::Pixels(Point::new(
            px(translation.x as f32),
            px(translation.y as f32),
        )),
        modifiers: modifiers(recognizer.modifierFlags()),
        touch_phase,
        source: ScrollSource::Pointer,
    })
}

fn modifiers(flags: UIKeyModifierFlags) -> Modifiers {
    Modifiers {
        control: flags.contains(UIKeyModifierFlags::Control),
        alt: flags.contains(UIKeyModifierFlags::Alternate),
        shift: flags.contains(UIKeyModifierFlags::Shift),
        platform: flags.contains(UIKeyModifierFlags::Command),
        function: false,
    }
}

/// When UIKit sampled `touch`, as an [`Instant`].
///
/// `UITouch.timestamp` counts from system boot, as
/// `NSProcessInfo.systemUptime` does, so their difference is the sample's
/// age, which is taken off [`Instant::now`].
pub(super) fn touch_sampled_at(touch: &UITouch) -> Option<Instant> {
    let age = NSProcessInfo::processInfo().systemUptime() - touch.timestamp();
    let age = Duration::try_from_secs_f64(age.max(0.)).ok()?;
    Instant::now().checked_sub(age)
}

/// The pointer behind a touch: Apple Pencil is a pen, a trackpad or mouse a mouse, anything else a
/// finger, whose contact is a circle of UIKit's major radius.
pub(super) fn touch_pointer(touch: &UITouch, view: &UIView) -> PointerInfo {
    let kind = match touch.r#type() {
        UITouchType::Pencil => PointerKind::Pen,
        UITouchType::IndirectPointer => PointerKind::Mouse,
        _ => PointerKind::Touch,
    };
    let diameter = match kind {
        PointerKind::Touch => (touch.majorRadius() * 2.) as f32,
        PointerKind::Mouse | PointerKind::Pen => 0.,
    };
    PointerInfo {
        kind,
        id: touch_id(touch).0,
        width: diameter,
        height: diameter,
        pressure: touch_force(touch),
        tilt: touch_tilt(touch, view),
    }
}

/// A Pencil's tilt; `None` for a finger. UIKit measures both angles as [`PenTilt`] does.
pub(super) fn touch_tilt(touch: &UITouch, view: &UIView) -> Option<PenTilt> {
    (touch.r#type() == UITouchType::Pencil).then(|| PenTilt {
        altitude: touch.altitudeAngle() as f32,
        azimuth: touch.azimuthAngleInView(Some(view)) as f32,
    })
}

/// The samples UIKit took of `touch` since its last delivery, `touch` itself last: up to 240 a
/// second of a Pencil. Empty when UIKit has none.
pub(super) fn touch_samples(
    touch: &UITouch,
    event: Option<&UIEvent>,
    view: &UIView,
) -> Vec<TouchSample> {
    let Some(samples) = event.and_then(|event| event.coalescedTouchesForTouch(touch)) else {
        return Vec::new();
    };
    samples
        .iter()
        .map(|sample| TouchSample {
            position: touch_location_in_view(&sample, view),
            force: touch_force(&sample),
            tilt: touch_tilt(&sample, view),
        })
        .collect()
}

pub(super) fn touch_force(touch: &UITouch) -> Option<f32> {
    let maximum_force = touch.maximumPossibleForce();
    if maximum_force <= 0.0 {
        return None;
    }
    Some((touch.force() / maximum_force).clamp(0.0, 1.0) as f32)
}
