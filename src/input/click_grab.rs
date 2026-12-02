use smithay::input::pointer::{
    AxisFrame, ButtonEvent, GestureHoldBeginEvent, GestureHoldEndEvent, GesturePinchBeginEvent,
    GesturePinchEndEvent, GesturePinchUpdateEvent, GestureSwipeBeginEvent, GestureSwipeEndEvent,
    GestureSwipeUpdateEvent, GrabStartData, MotionEvent, PointerGrab, PointerInnerHandle,
    RelativeMotionEvent,
};
use smithay::reexports::wayland_server::protocol::wl_surface::WlSurface;
use smithay::utils::{Logical, Point};

use crate::live_crop::LiveCropPointer;
use crate::niri::State;

// ClickGrab from Smithay, but without the grab location updates.
//
// When clicking on a partially off-screen window, such that it will scroll into the view, updating
// the focus location will cause a move event, essentially a short DnD, which might result in some
// unintended action.
//
// Not updating in this case avoids any unintentional DnD. It does cause offset cursor movement if
// you hold and keep moving, but that can't cause mistakes as easily, so it's the lesser evil.
pub struct ClickGrab {
    start_data: GrabStartData<State>,
    focus: Option<(WlSurface, Point<f64, Logical>)>,
    live_crop: Option<LiveCropPointer>,
}

impl ClickGrab {
    pub(crate) fn new(
        start_data: GrabStartData<State>,
        live_crop: Option<LiveCropPointer>,
    ) -> Self {
        Self {
            focus: start_data.focus.clone(),
            start_data,
            live_crop,
        }
    }

    fn accepts_input(&mut self, data: &State) -> bool {
        if let Some(crop) = &self.live_crop {
            if !crop.is_available(&data.niri) {
                // A canceled crop drag cannot resume if its source becomes available again.
                self.focus = None;
            }
            return self.focus.is_some();
        }
        true
    }
}

impl PointerGrab<State> for ClickGrab {
    fn motion(
        &mut self,
        data: &mut State,
        handle: &mut PointerInnerHandle<'_, State>,
        _focus: Option<(WlSurface, Point<f64, Logical>)>,
        event: &MotionEvent,
    ) {
        self.accepts_input(data);
        let mut focus = self.focus.clone();
        if let (Some(crop), Some((_, origin))) = (&self.live_crop, &mut focus) {
            let delta = event.location - self.start_data.location;
            *origin = crop.drag_origin(*origin, delta);
        }
        handle.motion(data, focus, event);
    }

    fn relative_motion(
        &mut self,
        data: &mut State,
        handle: &mut PointerInnerHandle<'_, State>,
        focus: Option<(WlSurface, Point<f64, Logical>)>,
        event: &RelativeMotionEvent,
    ) {
        if !self.accepts_input(data) {
            return;
        }
        if let Some(crop) = &self.live_crop {
            let event = RelativeMotionEvent {
                delta: crop.scale_delta(event.delta),
                delta_unaccel: crop.scale_delta(event.delta_unaccel),
                time: event.time,
            };
            handle.relative_motion(data, focus, &event);
        } else {
            handle.relative_motion(data, focus, event);
        }
    }

    fn button(
        &mut self,
        data: &mut State,
        handle: &mut PointerInnerHandle<'_, State>,
        event: &ButtonEvent,
    ) {
        let accepts_input = self.accepts_input(data);
        if accepts_input {
            handle.button(data, event);
        }
        if handle.current_pressed().is_empty() {
            // Restore the hit-tested focus immediately where a crop drag ended.
            let restore_focus = self.live_crop.is_some();
            handle.unset_grab(self, data, event.serial, event.time, restore_focus);
        }
    }

    fn axis(
        &mut self,
        data: &mut State,
        handle: &mut PointerInnerHandle<'_, State>,
        details: AxisFrame,
    ) {
        if self.accepts_input(data) {
            handle.axis(data, details);
        }
    }

    fn frame(&mut self, data: &mut State, handle: &mut PointerInnerHandle<'_, State>) {
        if self.accepts_input(data) {
            handle.frame(data);
        }
    }

    fn gesture_swipe_begin(
        &mut self,
        data: &mut State,
        handle: &mut PointerInnerHandle<'_, State>,
        event: &GestureSwipeBeginEvent,
    ) {
        if self.accepts_input(data) {
            handle.gesture_swipe_begin(data, event);
        }
    }

    fn gesture_swipe_update(
        &mut self,
        data: &mut State,
        handle: &mut PointerInnerHandle<'_, State>,
        event: &GestureSwipeUpdateEvent,
    ) {
        if self.accepts_input(data) {
            handle.gesture_swipe_update(data, event);
        }
    }

    fn gesture_swipe_end(
        &mut self,
        data: &mut State,
        handle: &mut PointerInnerHandle<'_, State>,
        event: &GestureSwipeEndEvent,
    ) {
        if self.accepts_input(data) {
            handle.gesture_swipe_end(data, event);
        }
    }

    fn gesture_pinch_begin(
        &mut self,
        data: &mut State,
        handle: &mut PointerInnerHandle<'_, State>,
        event: &GesturePinchBeginEvent,
    ) {
        if self.accepts_input(data) {
            handle.gesture_pinch_begin(data, event);
        }
    }

    fn gesture_pinch_update(
        &mut self,
        data: &mut State,
        handle: &mut PointerInnerHandle<'_, State>,
        event: &GesturePinchUpdateEvent,
    ) {
        if self.accepts_input(data) {
            handle.gesture_pinch_update(data, event);
        }
    }

    fn gesture_pinch_end(
        &mut self,
        data: &mut State,
        handle: &mut PointerInnerHandle<'_, State>,
        event: &GesturePinchEndEvent,
    ) {
        if self.accepts_input(data) {
            handle.gesture_pinch_end(data, event);
        }
    }

    fn gesture_hold_begin(
        &mut self,
        data: &mut State,
        handle: &mut PointerInnerHandle<'_, State>,
        event: &GestureHoldBeginEvent,
    ) {
        if self.accepts_input(data) {
            handle.gesture_hold_begin(data, event);
        }
    }

    fn gesture_hold_end(
        &mut self,
        data: &mut State,
        handle: &mut PointerInnerHandle<'_, State>,
        event: &GestureHoldEndEvent,
    ) {
        if self.accepts_input(data) {
            handle.gesture_hold_end(data, event);
        }
    }

    fn start_data(&self) -> &GrabStartData<State> {
        &self.start_data
    }

    fn unset(&mut self, _data: &mut State) {}
}
