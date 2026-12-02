//! A live window crop uses a layer-shell surface for display and the original surface for input.

use anyhow::{ensure, Context as _, Result};
use smithay::desktop::{layer_map_for_output, LayerSurface, WindowSurfaceType};
use smithay::output::Output;
use smithay::reexports::wayland_server::protocol::wl_surface::WlSurface;
use smithay::utils::{Logical, Physical, Point, Rectangle, Scale};
use smithay::wayland::pointer_constraints::with_pointer_constraint;
use smithay::wayland::shell::wlr_layer::Layer;

use crate::layout::LayoutElement;
use crate::niri::{LockState, Niri, PointContents, PointerVisibility, State};
use crate::render_helpers::RenderTarget;
use crate::window::mapped::MappedId;
use crate::window::Mapped;

const NAMESPACE_PREFIX: &str = "angelos-live-crop-";

pub(crate) fn is_live_crop(namespace: &str) -> bool {
    namespace.starts_with(NAMESPACE_PREFIX)
}

/// Shared by the capture helper and the pointer transform so both use the same pixel bounds.
#[derive(Debug, Clone, Copy)]
pub struct NormalizedCrop {
    x: f64,
    y: f64,
    width: f64,
    height: f64,
}

impl NormalizedCrop {
    pub fn parse(value: &str) -> Result<Self> {
        let [x, y, width, height] = parse_rectangle(value)?;
        ensure!(
            (0.0..1.0).contains(&x)
                && (0.0..1.0).contains(&y)
                && width > 0.0
                && height > 0.0
                && x + width <= 1.0 + f64::EPSILON
                && y + height <= 1.0 + f64::EPSILON,
            "crop must be a non-empty rectangle inside the unit square"
        );
        Ok(Self {
            x,
            y,
            width,
            height,
        })
    }

    pub fn pixel_bounds(self, width: usize, height: usize) -> (usize, usize, usize, usize) {
        let axis = |start: f64, span: f64, dimension: usize| {
            let start_px = ((start * dimension as f64).round() as usize).min(dimension - 1);
            let end_px = (((start + span) * dimension as f64).round() as usize)
                .clamp(start_px + 1, dimension);
            (start_px, end_px - start_px)
        };
        let (x, width) = axis(self.x, self.width, width);
        let (y, height) = axis(self.y, self.height, height);
        (x, y, width, height)
    }

    fn pointer_transform(
        self,
        bbox: Rectangle<i32, Physical>,
        scale: f64,
        content: Rectangle<f64, Logical>,
    ) -> Option<PointerTransform> {
        if bbox.is_empty() {
            return None;
        }
        let (x, y, width, height) = self.pixel_bounds(bbox.size.w as usize, bbox.size.h as usize);
        let source_origin = bbox.loc.to_f64() + Point::new(x as f64, y as f64);
        Some(PointerTransform {
            content_origin: content.loc,
            source_origin: source_origin.to_logical(scale),
            scale: Scale::from((
                width as f64 / scale / content.size.w,
                height as f64 / scale / content.size.h,
            )),
        })
    }
}

pub(crate) struct LiveCrop {
    window_id: MappedId,
    crop: NormalizedCrop,
    content: Rectangle<f64, Logical>,
    show_in_cast: bool,
}

impl LiveCrop {
    pub fn parse(
        namespace: &str,
        window_id: u64,
        crop: Option<&str>,
        content: Option<&str>,
        show_in_cast: bool,
    ) -> Result<Option<Self>> {
        ensure!(
            is_live_crop(namespace) && namespace.len() > NAMESPACE_PREFIX.len(),
            "expected a layer namespace starting with {NAMESPACE_PREFIX}"
        );
        if window_id == 0 {
            return Ok(None);
        }
        let crop = NormalizedCrop::parse(crop.context("missing --crop")?)?;
        let [x, y, width, height] = parse_rectangle(content.context("missing --content")?)?;
        ensure!(
            x >= 0.
                && y >= 0.
                && width >= 1.
                && height >= 1.
                && (x + width).is_finite()
                && (y + height).is_finite(),
            "content must be a non-empty rectangle in layer coordinates"
        );
        Ok(Some(Self {
            window_id: MappedId::specific(window_id),
            crop,
            content: Rectangle::new((x, y).into(), (width, height).into()),
            show_in_cast,
        }))
    }
}

fn parse_rectangle(value: &str) -> Result<[f64; 4]> {
    let mut numbers = value.split(',');
    let mut parsed = [0.; 4];
    for number in &mut parsed {
        *number = numbers
            .next()
            .context("expected X,Y,W,H")?
            .parse()
            .context("expected a number in X,Y,W,H")?;
    }
    ensure!(numbers.next().is_none(), "expected X,Y,W,H");
    Ok(parsed)
}

#[derive(Debug, Clone, Copy, PartialEq)]
struct PointerTransform {
    content_origin: Point<f64, Logical>,
    source_origin: Point<f64, Logical>,
    scale: Scale<f64>,
}

impl PointerTransform {
    fn map(self, point: Point<f64, Logical>) -> Point<f64, Logical> {
        self.source_origin + (point - self.content_origin).upscale(self.scale)
    }

    // Smithay computes surface coordinates as pointer location minus focus origin. Moving
    // the origin accounts for scaling while keeping the on-screen pointer in screen space.
    fn drag_origin(
        self,
        start_origin: Point<f64, Logical>,
        delta: Point<f64, Logical>,
    ) -> Point<f64, Logical> {
        start_origin + delta - delta.upscale(self.scale)
    }
}

#[derive(Debug, Clone, PartialEq)]
pub(crate) struct LiveCropPointer {
    layer: LayerSurface,
    window_id: MappedId,
    transform: PointerTransform,
}

impl LiveCropPointer {
    pub fn is_available(&self, niri: &Niri) -> bool {
        niri.live_crop_input_allowed()
            && niri.mapped_layer_surfaces.contains_key(&self.layer)
            && self.layer.cached_state().layer == Layer::Overlay
            && niri
                .live_crops
                .get(self.layer.namespace())
                .is_some_and(|crop| crop.window_id == self.window_id)
            && niri.live_crop_source(self.window_id).is_some()
    }

    pub fn scale_delta(&self, delta: Point<f64, Logical>) -> Point<f64, Logical> {
        delta.upscale(self.transform.scale)
    }

    pub fn drag_origin(
        &self,
        start_origin: Point<f64, Logical>,
        delta: Point<f64, Logical>,
    ) -> Point<f64, Logical> {
        self.transform.drag_origin(start_origin, delta)
    }
}

impl PointContents {
    pub(crate) fn is_live_crop_layer(&self) -> bool {
        self.layer
            .as_ref()
            .is_some_and(|layer| is_live_crop(layer.namespace()))
    }
}

impl Niri {
    fn live_crop_input_allowed(&self) -> bool {
        matches!(self.lock_state, LockState::Unlocked)
            && !self.exit_confirm_dialog.is_open()
            && !self.screenshot_ui.is_open()
            && !self.window_mru_ui.is_open()
    }

    fn live_crop_source(&self, id: MappedId) -> Option<(&Mapped, &Output)> {
        let (mapped, output) = self.find_capture_window_by_id(id)?;
        if mapped.rules().block_out_from.is_some() {
            return None;
        }
        Some((mapped, output?))
    }

    pub(crate) fn has_live_crops(&self) -> bool {
        matches!(self.lock_state, LockState::Unlocked)
            && self.mapped_layer_surfaces.keys().any(|layer| {
                layer.cached_state().layer == Layer::Overlay
                    && self
                        .live_crops
                        .get(layer.namespace())
                        .is_some_and(|crop| self.live_crop_source(crop.window_id).is_some())
            })
    }

    pub(crate) fn hide_live_crop_layer(&self, namespace: &str, target: RenderTarget) -> bool {
        target == RenderTarget::Screencast
            && is_live_crop(namespace)
            && !self.live_crops.get(namespace).is_some_and(|crop| {
                crop.show_in_cast && self.live_crop_source(crop.window_id).is_some()
            })
    }

    pub(crate) fn pointer_contents_under(&self, pos: Point<f64, Logical>) -> PointContents {
        let mut contents = self.contents_under(pos);
        self.redirect_live_crop_pointer(pos, &mut contents);
        contents
    }

    fn redirect_live_crop_pointer(
        &self,
        pos: Point<f64, Logical>,
        contents: &mut PointContents,
    ) -> Option<()> {
        let layer = contents.layer.as_ref()?;
        let crop = self.live_crops.get(layer.namespace())?;
        if layer.cached_state().layer != Layer::Overlay || !self.live_crop_input_allowed() {
            return None;
        }
        let output = contents.output.as_ref()?;
        let output_origin = self.global_space.output_geometry(output)?.loc.to_f64();
        let mapped_layer = self.mapped_layer_surfaces.get(layer)?;
        let layer_origin = layer_map_for_output(output)
            .layer_geometry(layer)?
            .loc
            .to_f64();
        let layer_pos = pos - output_origin - layer_origin - mapped_layer.bob_offset();
        if !crop.content.contains(layer_pos) {
            return None;
        }

        // The normal hit test picked the topmost layer. Its popups keep their pointer input.
        let toplevel = WindowSurfaceType::TOPLEVEL | WindowSurfaceType::SUBSURFACE;
        let (surface, _) = layer.surface_under(layer_pos, toplevel)?;
        if contents.surface.as_ref()?.0 != surface {
            return None;
        }

        let (mapped, source_output) = self.live_crop_source(crop.window_id)?;
        let scale = source_output.current_scale().fractional_scale();
        let transform =
            crop.crop
                .pointer_transform(mapped.capture_bbox(scale.into()), scale, crop.content)?;
        let source_pos = transform.map(layer_pos);
        let (surface, origin) = mapped
            .window
            .surface_under(source_pos, WindowSurfaceType::ALL)?;
        contents.surface = Some((surface, pos - (source_pos - origin.to_f64())));
        contents.live_crop = Some(LiveCropPointer {
            layer: layer.clone(),
            window_id: crop.window_id,
            transform,
        });
        Some(())
    }
}

pub(crate) struct PointerRelease {
    return_target: Option<PointerReturnTarget>,
}

struct PointerReturnTarget {
    location: Point<f64, Logical>,
    pointer_surface: WlSurface,
    keyboard_surface: Option<WlSurface>,
}

impl PointerReturnTarget {
    fn is_available(&self, niri: &Niri) -> bool {
        let keyboard_surface = niri.seat.get_keyboard().unwrap().current_focus();
        let under = niri.pointer_contents_under(self.location);
        keyboard_surface == self.keyboard_surface
            && under.live_crop.is_none()
            && under
                .surface
                .is_some_and(|(surface, _)| surface == self.pointer_surface)
    }
}

impl State {
    pub(crate) fn set_live_crop(
        &mut self,
        namespace: String,
        window_id: u64,
        crop: Option<&str>,
        content: Option<&str>,
        show_in_cast: bool,
    ) {
        match LiveCrop::parse(&namespace, window_id, crop, content, show_in_cast) {
            Ok(Some(crop)) => {
                self.niri.live_crops.insert(namespace, crop);
            }
            Ok(None) => {
                self.niri.live_crops.remove(&namespace);
            }
            Err(err) => {
                warn!("error setting live crop: {err:#}");
                return;
            }
        }
        if self.update_pointer_contents() {
            self.niri.seat.get_pointer().unwrap().frame(self);
        }
        self.niri.queue_redraw_all();
    }

    pub(crate) fn toggle_live_crop_pointer(&mut self) {
        if !self.niri.live_crop_input_allowed() || !self.niri.has_live_crops() {
            return;
        }
        let pointer = self.niri.seat.get_pointer().unwrap();
        if let Some(release) = self.niri.live_crop_pointer_release.take() {
            if let Some(target) = release
                .return_target
                .filter(|target| target.is_available(&self.niri))
            {
                self.niri.pointer_visibility = PointerVisibility::Visible;
                self.niri.tablet_cursor_location = None;
                self.move_cursor(target.location);
                return;
            }
        } else {
            let location = pointer.current_location();
            let output_confined = self
                .niri
                .pointer_lock_geometry()
                .is_some_and(|geometry| geometry.to_f64().contains(location));
            let under = self.niri.contents_under(location);
            let return_target = pointer.current_focus().and_then(|surface| {
                let protocol_constrained =
                    with_pointer_constraint(&surface, &pointer, |constraint| {
                        let Some(constraint) = constraint else {
                            return false;
                        };
                        let active = constraint.is_active();
                        constraint.deactivate();
                        active
                    });
                let in_game = under.window.is_some()
                    && under
                        .surface
                        .as_ref()
                        .is_some_and(|(pointed, _)| *pointed == surface);
                ((output_confined || protocol_constrained) && in_game).then(|| {
                    PointerReturnTarget {
                        location,
                        pointer_surface: surface,
                        keyboard_surface: self.niri.seat.get_keyboard().unwrap().current_focus(),
                    }
                })
            });
            self.niri.live_crop_pointer_release = Some(PointerRelease { return_target });
            self.niri.pointer_constraint_position_hint = None;
            self.niri.pointer_visibility = PointerVisibility::Visible;
            self.niri.tablet_cursor_location = None;
        }
        self.update_pointer_contents();
        pointer.frame(self);
        self.niri.maybe_activate_pointer_constraint();
        self.niri.queue_redraw_all();
    }
}

#[cfg(test)]
mod tests {
    use smithay::utils::{Point, Rectangle};

    use super::*;

    #[test]
    fn live_crop_uses_capture_pixels_and_scales_pointer_motion() {
        let crop = NormalizedCrop::parse("0.25,0.2,0.5,0.5").unwrap();
        let bbox = Rectangle::new((-5, -12).into(), (101, 81).into());
        let content = Rectangle::new((10., 20.).into(), (20., 15.).into());
        let transform = crop.pointer_transform(bbox, 1.25, content).unwrap();

        assert_eq!(crop.pixel_bounds(101, 81), (25, 16, 51, 41));
        let mapped = transform.map(Point::from((20., 27.5)));
        assert!((mapped.x - 36.4).abs() < 1e-10);
        assert!((mapped.y - 19.6).abs() < 1e-10);

        // Moving by one preview width and height crosses the full cropped source.
        let offset = transform.drag_origin((40., 50.).into(), (20., 15.).into());
        assert!((offset.x - 19.2).abs() < 1e-10);
        assert!((offset.y - 32.2).abs() < 1e-10);
    }

    #[test]
    fn live_crop_registration_rejects_bad_geometry_and_is_private_by_default() {
        assert!(LiveCrop::parse("overlay", 1, Some("0,0,1,1"), Some("0,0,10,10"), false).is_err());
        assert!(
            LiveCrop::parse("angelos-live-crop-test", 0, None, None, false)
                .unwrap()
                .is_none()
        );
        for content in ["0,0,0,1", "0,0,NaN,1", "0,0,1,inf"] {
            assert!(LiveCrop::parse(
                "angelos-live-crop-test",
                1,
                Some("0,0,1,1"),
                Some(content),
                false
            )
            .is_err());
        }
        let crop = LiveCrop::parse(
            "angelos-live-crop-test",
            1,
            Some("0,0,1,1"),
            Some("5,7,10,10"),
            false,
        )
        .unwrap()
        .unwrap();
        assert!(!crop.show_in_cast);
        assert!(crop.content.contains(Point::from((5., 7.))));
        assert!(!crop.content.contains(Point::from((15., 17.))));
    }
}
