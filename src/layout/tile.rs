use core::f64;
use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;

use niri_config::utils::MergeWith as _;
use niri_config::{Color, CornerRadius, GradientInterpolation};
use niri_ipc::WindowLayout;
use smithay::backend::renderer::element::utils::{
    Relocate, RelocateRenderElement, RescaleRenderElement,
};
use smithay::backend::renderer::element::{Element, Kind};
use smithay::backend::renderer::gles::{GlesRenderer, GlesTexture, Uniform};
use smithay::backend::renderer::Texture as _;
use smithay::utils::{Logical, Point, Rectangle, Scale, Size};

use super::focus_ring::{FocusRing, FocusRingRenderElement};
use super::opening_window::{OpenAnimation, OpeningWindowRenderElement};
use super::shadow::Shadow;
use super::{
    HitType, LayoutElement, LayoutElementRenderElement, LayoutElementRenderSnapshot, Options,
    SizeFrac, RESIZE_ANIMATION_THRESHOLD,
};
use crate::animation::{Animation, Clock};
use crate::layout::SizingMode;
use crate::niri_render_elements;
use crate::render_helpers::background_effect::BackgroundEffectElement;
use crate::render_helpers::border::BorderRenderElement;
use crate::render_helpers::clipped_surface::{ClippedSurfaceRenderElement, RoundedCornerDamage};
use crate::render_helpers::damage::ExtraDamage;
use crate::render_helpers::offscreen::{OffscreenBuffer, OffscreenRenderElement};
use crate::render_helpers::primary_gpu_texture::PrimaryGpuTextureRenderElement;
use crate::render_helpers::renderer::NiriRenderer;
use crate::render_helpers::resize::ResizeRenderElement;
use crate::render_helpers::shader_element::ShaderRenderElement;
use crate::render_helpers::shaders::{mat3_uniform, ProgramType, Shaders};
use crate::render_helpers::shadow::ShadowRenderElement;
use crate::render_helpers::snapshot::RenderSnapshot;
use crate::render_helpers::solid_color::{SolidColorBuffer, SolidColorRenderElement};
use crate::render_helpers::texture::TextureRenderElement;
use crate::render_helpers::xray::{Xray, XrayPos};
use crate::render_helpers::{RenderCtx, RenderTarget};
use crate::stacking_title::{self, title_height, FramePart, TitleBar};
use crate::utils::transaction::Transaction;
use crate::utils::{
    baba_is_float_offset, ensure_min_max_size, round_logical_in_physical,
    round_logical_in_physical_max1,
};
use crate::window_throw::{self, Hit, Wobble};

/// Toplevel window with decorations.
#[derive(Debug)]
pub struct Tile<W: LayoutElement> {
    /// The toplevel window itself.
    window: W,

    /// The border around the window.
    border: FocusRing,

    /// The focus ring around the window.
    focus_ring: FocusRing,

    /// The shadow around the window.
    shadow: Shadow,

    /// angel-niri (inactive_dim.rs): dots over the window while it isn't the focused one, and
    /// what they were last drawn with (the element is only damaged when that changes).
    dim: ShaderRenderElement,
    dim_drawn: Option<(Size<f64, Logical>, f32, f32, f32)>,

    /// This tile's current sizing mode.
    ///
    /// This will update only when the `window` actually goes maximized or fullscreen, rather than
    /// right away, to avoid black backdrop flicker before the window has had a chance to resize.
    sizing_mode: SizingMode,

    /// The backdrop for fullscreen windows.
    fullscreen_backdrop: SolidColorBuffer,

    /// Whether the tile should float upon unfullscreening.
    pub(super) restore_to_floating: bool,

    /// The size that the window should assume when going floating.
    ///
    /// This is generally the last size the window had when it was floating. It can be unknown if
    /// the window starts out in the tiling layout or fullscreen.
    pub(super) floating_window_size: Option<Size<i32, Logical>>,

    /// The position that the tile should assume when going floating, relative to the floating
    /// space working area.
    ///
    /// This is generally the last position the tile had when it was floating. It can be unknown if
    /// the window starts out in the tiling layout.
    pub(super) floating_pos: Option<Point<f64, SizeFrac>>,

    /// angel-niri (stacking.rs): the snap the tile had when it left the floating space (to be
    /// minimized, or taken to another desk), with its place and size before it snapped and the
    /// working area they were in, to snap again where it comes back.
    pub(super) floating_snap: Option<(
        crate::stacking::Snap,
        Option<Rectangle<f64, Logical>>,
        Rectangle<f64, Logical>,
    )>,

    /// Currently selected preset width index when this tile is floating.
    pub(super) floating_preset_width_idx: Option<usize>,

    /// Currently selected preset height index when this tile is floating.
    pub(super) floating_preset_height_idx: Option<usize>,

    /// The animation upon opening a window.
    open_animation: Option<OpenAnimation>,

    /// The animation of the window resizing.
    resize_animation: Option<ResizeAnimation>,

    /// The animation of a tile visually moving horizontally.
    move_x_animation: Option<MoveAnimation>,

    /// The animation of a tile visually moving vertically.
    move_y_animation: Option<MoveAnimation>,

    /// The animation of the tile's opacity.
    pub(super) alpha_animation: Option<AlphaAnimation>,

    /// Offset during the initial interactive move rubberband.
    pub(super) interactive_move_offset: Point<f64, Logical>,

    /// angel-niri (window_throw.rs): squashing against the edge a throw hit.
    squash: Option<(Animation, Hit)>,

    /// angel-niri (window_throw.rs): lagging behind the pointer while dragged, and where the
    /// pointer holds it (ratio of the tile size) for the stretch.
    wobble: Option<Wobble>,
    wobble_grab: (f64, f64),

    /// angel-niri (window_throw.rs): the tile drawn once more to be squashed or stretched.
    deform_offscreen: OffscreenBuffer,

    /// angel-niri (stacking_title.rs): whether the tile is floating (or dragged from floating),
    /// where it gets a title bar while stacking.
    pub(super) in_floating: bool,
    /// angel-niri (stacking_title.rs): its title bar, and whether it shows as the active one.
    title_bar: RefCell<TitleBar>,
    title_active: bool,

    /// angel-niri (desk_flags.rs): rolling up into the title bar or down from it, and whether it
    /// was shaded when last looked at.
    shade_anim: Option<Animation>,
    /// angel-niri (stacking.rs): a hop up and back as the mode switches.
    hop_anim: Option<Animation>,
    /// angel-niri (desk_peek.rs): how far across it parts to show the desktop, how far it is
    /// there (0 .. 1) and the way it goes now.
    desk_peek: Option<(f64, f64, Option<Animation>)>,
    /// angel-niri (window_peek.rs): melted away while another window is peeked at: how far (0
    /// whole .. 1 a ghost) and the way it goes now.
    ghost: Option<(f64, Option<Animation>)>,
    /// angel-niri (desk_throw.rs): thrown onto desk 1 or back off it as stacking starts or ends.
    fly: Option<crate::desk_throw::Fly>,
    /// angel-niri (minimize.rs): brought back from the taskbar, growing out of its button (in
    /// the space of its render location), and drawn offscreen for that.
    restore: Option<(Animation, Rectangle<f64, Logical>)>,
    restore_offscreen: OffscreenBuffer,
    /// angel-niri (desk_throw.rs): crushed by a hit for real: the window's own size to go back
    /// to, the size last asked for.
    desk_squash: Option<(Size<i32, Logical>, Size<i32, Logical>)>,
    shade_seen: bool,

    /// Snapshot of the last render for use in the close animation.
    unmap_snapshot: Option<TileRenderSnapshot>,

    /// Extra damage for clipped surface corner radius changes.
    rounded_corner_damage: RoundedCornerDamage,

    /// angel-niri (window_dither.rs): the window's dots as last seen, and their damage when they
    /// change (the surfaces themselves did not commit).
    dither_seen: f32,
    dither_damage: ExtraDamage,

    /// The view size for the tile's workspace.
    ///
    /// Used as the fullscreen target size.
    view_size: Size<f64, Logical>,

    /// Scale of the output the tile is on (and rounds its sizes to).
    scale: f64,

    /// Clock for driving animations.
    pub(super) clock: Clock,

    /// Configurable properties of the layout.
    pub(super) options: Rc<Options>,
}

niri_render_elements! {
    TileRenderElement<R> => {
        LayoutElement = LayoutElementRenderElement<R>,
        FocusRing = FocusRingRenderElement,
        SolidColor = SolidColorRenderElement,
        Opening = OpeningWindowRenderElement,
        Resize = ResizeRenderElement,
        Border = BorderRenderElement,
        Shadow = ShadowRenderElement,
        Dim = ShaderRenderElement,
        ClippedSurface = ClippedSurfaceRenderElement<R>,
        Offscreen = OffscreenRenderElement,
        Deform = RescaleRenderElement<OffscreenRenderElement>,
        Throw = RelocateRenderElement<ShaderRenderElement>,
        ExtraDamage = ExtraDamage,
        BackgroundEffect = BackgroundEffectElement,
        Title = PrimaryGpuTextureRenderElement,
    }
}

pub type TileRenderSnapshot =
    RenderSnapshot<TileRenderElement<GlesRenderer>, TileRenderElement<GlesRenderer>>;

#[derive(Debug)]
struct ResizeAnimation {
    anim: Animation,
    size_from: Size<f64, Logical>,
    snapshot: LayoutElementRenderSnapshot,
    offscreen: OffscreenBuffer,
    tile_size_from: Size<f64, Logical>,
    // If the resize involved the fullscreen state at some point, this is the progress toward the
    // fullscreen state. Used for things like fullscreen backdrop alpha.
    //
    // Note that this can be set even if this specific resize is between two non-fullscreen states,
    // for example when issuing a new resize during an unfullscreen resize.
    fullscreen_progress: Option<Animation>,
    // Similar to above but for fullscreen-or-maximized.
    expanded_progress: Option<Animation>,
}

#[derive(Debug)]
struct MoveAnimation {
    anim: Animation,
    from: f64,
    /// Whether this animation is for moving the tile between workspaces.
    ///
    /// Controls whether the tile is rendered uncropped and above others.
    is_between_workspaces: bool,
}

#[derive(Debug)]
pub(super) struct AlphaAnimation {
    pub(super) anim: Animation,
    /// Whether the animation should persist after it's done.
    ///
    /// This is used by things like interactive move which need to animate alpha to
    /// semitransparent, then hold it at semitransparent for a while, until the operation
    /// completes.
    pub(super) hold_after_done: bool,
    offscreen: OffscreenBuffer,
}

impl<W: LayoutElement> Tile<W> {
    pub fn new(
        window: W,
        view_size: Size<f64, Logical>,
        scale: f64,
        clock: Clock,
        options: Rc<Options>,
    ) -> Self {
        let rules = window.rules();
        let border_config = options.layout.border.merged_with(&rules.border);
        let focus_ring_config = options.layout.focus_ring.merged_with(&rules.focus_ring);
        let shadow_config =
            crate::pixel_shadow::over(options.layout.shadow).merged_with(&rules.shadow);
        let sizing_mode = window.sizing_mode();
        let fullscreen_backdrop_color = options.layout.fullscreen_backdrop_color;

        Self {
            window,
            border: FocusRing::new(border_config.into()),
            focus_ring: FocusRing::new(focus_ring_config),
            shadow: Shadow::new(shadow_config),
            dim: ShaderRenderElement::empty(ProgramType::Dim, Kind::Unspecified),
            dim_drawn: None,
            sizing_mode,
            fullscreen_backdrop: SolidColorBuffer::new((0., 0.), fullscreen_backdrop_color),
            restore_to_floating: false,
            floating_window_size: None,
            floating_pos: None,
            floating_snap: None,
            floating_preset_width_idx: None,
            floating_preset_height_idx: None,
            open_animation: None,
            resize_animation: None,
            move_x_animation: None,
            move_y_animation: None,
            alpha_animation: None,
            interactive_move_offset: Point::from((0., 0.)),
            squash: None,
            wobble: None,
            wobble_grab: (0.5, 0.5),
            deform_offscreen: OffscreenBuffer::default(),
            in_floating: false,
            title_bar: RefCell::default(),
            title_active: false,
            shade_anim: None,
            hop_anim: None,
            desk_peek: None,
            ghost: None,
            fly: None,
            restore: None,
            restore_offscreen: OffscreenBuffer::default(),
            desk_squash: None,
            shade_seen: false,
            unmap_snapshot: None,
            rounded_corner_damage: Default::default(),
            dither_seen: 1.,
            dither_damage: ExtraDamage::new(),
            view_size,
            scale,
            clock,
            options,
        }
    }

    pub fn update_config(
        &mut self,
        view_size: Size<f64, Logical>,
        scale: f64,
        options: Rc<Options>,
    ) {
        // If preset widths or heights changed, clear our stored preset index.
        if self.options.layout.preset_column_widths != options.layout.preset_column_widths {
            self.floating_preset_width_idx = None;
        }
        if self.options.layout.preset_window_heights != options.layout.preset_window_heights {
            self.floating_preset_height_idx = None;
        }

        self.view_size = view_size;
        self.scale = scale;
        self.options = options;

        self.fullscreen_backdrop
            .set_color(self.options.layout.fullscreen_backdrop_color);

        let round_max1 = |logical| round_logical_in_physical_max1(self.scale, logical);

        let rules = self.window.rules();

        let mut border_config = self.options.layout.border.merged_with(&rules.border);
        border_config.width = round_max1(border_config.width);
        self.border.update_config(border_config.into());

        let mut focus_ring_config = self
            .options
            .layout
            .focus_ring
            .merged_with(&rules.focus_ring);
        focus_ring_config.width = round_max1(focus_ring_config.width);
        self.focus_ring.update_config(focus_ring_config);

        let shadow_config =
            crate::pixel_shadow::over(self.options.layout.shadow).merged_with(&rules.shadow);
        self.shadow.update_config(shadow_config);

        self.window.update_config(self.options.blur);
    }

    pub fn update_shaders(&mut self) {
        self.border.update_shaders();
        self.focus_ring.update_shaders();
        self.shadow.update_shaders();
    }

    pub fn update_window(&mut self) {
        let prev_sizing_mode = self.sizing_mode;
        self.sizing_mode = self.window.sizing_mode();

        if let Some(animate_from) = self.window.take_animation_snapshot() {
            let params = if let Some(resize) = self.resize_animation.take() {
                // Compute like in animated_window_size(), but using the snapshot geometry (since
                // the current one is already overwritten).
                let mut size = animate_from.size;

                let val = resize.anim.value();
                let size_from = resize.size_from;
                let tile_size_from = resize.tile_size_from;

                size.w = size_from.w + (size.w - size_from.w) * val;
                size.h = size_from.h + (size.h - size_from.h) * val;

                let mut tile_size = animate_from.size;
                if prev_sizing_mode.is_fullscreen() {
                    tile_size.w = f64::max(tile_size.w, self.view_size.w);
                    tile_size.h = f64::max(tile_size.h, self.view_size.h);
                } else if prev_sizing_mode.is_normal() && !self.border.is_off() {
                    let width = self.border.width();
                    tile_size.w += width * 2.;
                    tile_size.h += width * 2.;
                }

                tile_size.w = tile_size_from.w + (tile_size.w - tile_size_from.w) * val;
                tile_size.h = tile_size_from.h + (tile_size.h - tile_size_from.h) * val;

                let fullscreen_from = resize
                    .fullscreen_progress
                    .map(|anim| anim.clamped_value().clamp(0., 1.))
                    .unwrap_or(if prev_sizing_mode.is_fullscreen() {
                        1.
                    } else {
                        0.
                    });

                let expanded_from = resize
                    .expanded_progress
                    .map(|anim| anim.clamped_value().clamp(0., 1.))
                    .unwrap_or(if prev_sizing_mode.is_normal() { 0. } else { 1. });

                // Also try to reuse the existing offscreen buffer if we have one.
                (
                    size,
                    tile_size,
                    fullscreen_from,
                    expanded_from,
                    resize.offscreen,
                )
            } else {
                let size = animate_from.size;

                // Compute like in tile_size().
                let mut tile_size = size;
                if prev_sizing_mode.is_fullscreen() {
                    tile_size.w = f64::max(tile_size.w, self.view_size.w);
                    tile_size.h = f64::max(tile_size.h, self.view_size.h);
                } else if prev_sizing_mode.is_normal() && !self.border.is_off() {
                    let width = self.border.width();
                    tile_size.w += width * 2.;
                    tile_size.h += width * 2.;
                }

                let fullscreen_from = if prev_sizing_mode.is_fullscreen() {
                    1.
                } else {
                    0.
                };

                let expanded_from = if prev_sizing_mode.is_normal() { 0. } else { 1. };

                (
                    size,
                    tile_size,
                    fullscreen_from,
                    expanded_from,
                    OffscreenBuffer::default(),
                )
            };
            let (size_from, tile_size_from, fullscreen_from, expanded_from, offscreen) = params;

            let change = self.window.size().to_f64().to_point() - size_from.to_point();
            let change = f64::max(change.x.abs(), change.y.abs());
            let tile_change = self.tile_size().to_f64().to_point() - tile_size_from.to_point();
            let tile_change = f64::max(tile_change.x.abs(), tile_change.y.abs());
            let change = f64::max(change, tile_change);
            if change > RESIZE_ANIMATION_THRESHOLD {
                let anim = Animation::new(
                    self.clock.clone(),
                    0.,
                    1.,
                    0.,
                    self.options.animations.window_resize.anim,
                );

                let fullscreen_to = if self.sizing_mode.is_fullscreen() {
                    1.
                } else {
                    0.
                };
                let expanded_to = if self.sizing_mode.is_normal() { 0. } else { 1. };
                let fullscreen_progress = (fullscreen_from != fullscreen_to)
                    .then(|| anim.restarted(fullscreen_from, fullscreen_to, 0.));
                let expanded_progress = (expanded_from != expanded_to)
                    .then(|| anim.restarted(expanded_from, expanded_to, 0.));

                self.resize_animation = Some(ResizeAnimation {
                    anim,
                    size_from,
                    snapshot: animate_from,
                    offscreen,
                    tile_size_from,
                    fullscreen_progress,
                    expanded_progress,
                });
            } else {
                self.resize_animation = None;
            }
        }

        let round_max1 = |logical| round_logical_in_physical_max1(self.scale, logical);

        let rules = self.window.rules();
        let mut border_config = self.options.layout.border.merged_with(&rules.border);
        border_config.width = round_max1(border_config.width);
        self.border.update_config(border_config.into());

        let mut focus_ring_config = self
            .options
            .layout
            .focus_ring
            .merged_with(&rules.focus_ring);
        focus_ring_config.width = round_max1(focus_ring_config.width);
        self.focus_ring.update_config(focus_ring_config);

        let shadow_config =
            crate::pixel_shadow::over(self.options.layout.shadow).merged_with(&rules.shadow);
        self.shadow.update_config(shadow_config);

        let window_size = self.window_size();
        let radius = self
            .window_clip_radius()
            .fit_to(window_size.w as f32, window_size.h as f32);
        self.rounded_corner_damage.set_corner_radius(radius);
    }

    pub fn advance_animations(&mut self) {
        // angel-niri (window_dither.rs): the dots redrawn when they change
        let dither = self.window.dither();
        if dither != self.dither_seen {
            self.dither_seen = dither;
            self.dither_damage.damage_all();
        }

        // angel-niri (desk_flags.rs): the window rolls up under its title bar, or down
        let shaded = self.is_shaded();
        if shaded != self.shade_seen {
            let from = self.shade_progress();
            let to = if shaded { 1. } else { 0. };
            let config = self.options.animations.window_resize.anim;
            self.shade_anim = Some(Animation::new(self.clock.clone(), from, to, 0., config));
            self.shade_seen = shaded;
        }
        if self.shade_anim.as_ref().is_some_and(|a| a.is_done()) {
            self.shade_anim = None;
        }
        if self.hop_anim.as_ref().is_some_and(|a| a.is_done()) {
            self.hop_anim = None;
        }
        if let Some((_, at, anim)) = &mut self.desk_peek {
            if let Some(a) = anim.take_if(|a| a.is_done()) {
                *at = a.to();
            }
            if anim.is_none() && *at == 0. {
                self.desk_peek = None;
            }
        }
        if let Some((at, anim)) = &mut self.ghost {
            if let Some(a) = anim.take_if(|a| a.is_done()) {
                *at = a.to();
            }
            if anim.is_none() && *at == 0. {
                self.ghost = None;
            }
        }
        // a window leaving keeps its flight's end (below the output) until it goes
        if self.fly.as_ref().is_some_and(|f| f.is_done() && !f.leaving) {
            self.fly = None;
        }
        self.squash_for_real();

        if let Some(open) = &mut self.open_animation {
            if open.is_done() {
                self.open_animation = None;
            }
        }
        if self
            .restore
            .as_ref()
            .is_some_and(|(anim, _)| anim.is_done())
        {
            self.restore = None;
        }

        if let Some(resize) = &mut self.resize_animation {
            if resize.anim.is_done() {
                self.resize_animation = None;
            }
        }

        if let Some(move_) = &mut self.move_x_animation {
            if move_.anim.is_done() {
                self.move_x_animation = None;
            }
        }
        if let Some(move_) = &mut self.move_y_animation {
            if move_.anim.is_done() {
                self.move_y_animation = None;
            }
        }

        if let Some(alpha) = &mut self.alpha_animation {
            if !alpha.hold_after_done && alpha.anim.is_done() {
                self.alpha_animation = None;
            }
        }

        if let Some((anim, _)) = &self.squash {
            if anim.is_done() {
                self.squash = None;
            }
        }

        if let Some(wobble) = &mut self.wobble {
            if !wobble.step(self.clock.now()) {
                self.wobble = None;
            }
        }
    }

    pub fn are_animations_ongoing(&self) -> bool {
        self.are_transitions_ongoing() || self.window.rules().baba_is_float == Some(true)
    }

    pub fn are_transitions_ongoing(&self) -> bool {
        self.open_animation.is_some()
            || self.restore.is_some()
            || self.resize_animation.is_some()
            || self.move_x_animation.is_some()
            || self.move_y_animation.is_some()
            || self
                .alpha_animation
                .as_ref()
                .is_some_and(|alpha| !alpha.anim.is_done())
            || self.squash.is_some()
            || self.wobble.is_some()
            || self.shade_anim.is_some()
            || self.hop_anim.is_some()
            || self.desk_peek.as_ref().is_some_and(|(_, _, a)| a.is_some())
            || self.ghost.as_ref().is_some_and(|(_, a)| a.is_some())
            || self.fly.as_ref().is_some_and(|f| !f.is_done())
    }

    /// angel-niri (window_throw.rs): squashes the tile against the edge a throw hit.
    pub fn squash(&mut self, hit: Hit) {
        if window_throw::squash() <= 0. {
            return;
        }
        let config = niri_config::Animation {
            off: false,
            kind: niri_config::animations::Kind::Spring(niri_config::animations::SpringParams {
                damping_ratio: 0.45,
                stiffness: 700,
                epsilon: 0.001,
            }),
        };
        self.squash = Some((Animation::new(self.clock.clone(), 1., 0., 0., config), hit));
    }

    /// angel-niri (window_throw.rs): the pointer dragging the tile moved by `delta`; `grab` is
    /// where it holds the tile (ratio of its size).
    pub fn wobble_pull(&mut self, delta: Point<f64, Logical>, grab: (f64, f64)) {
        // The stacking mode drags windows to snap them to the edges: they follow exactly.
        if window_throw::wobble() <= 0. || crate::stacking::on() {
            self.wobble = None;
            return;
        }
        let wobble = self.wobble.get_or_insert_with(|| {
            let mut wobble = Wobble::default();
            wobble.step(self.clock.now());
            wobble
        });
        wobble.pull(delta);
        self.wobble_grab = grab;
    }

    /// angel-niri (window_throw.rs): how far the tile lags behind the pointer dragging it.
    pub fn wobble_offset(&self) -> Point<f64, Logical> {
        self.wobble
            .map_or_else(Point::default, |wobble| wobble.offset)
    }

    /// angel-niri (window_throw.rs): the squash or stretch to draw the tile with: the (x, y)
    /// scale and its origin in the tile, in whole pixels; `None` when it is drawn as is.
    fn deform(&self) -> Option<(Scale<f64>, Point<f64, Logical>)> {
        let size = self.animated_tile_size();
        let ((sx, sy), origin) = if let Some((anim, hit)) = &self.squash {
            let scale = window_throw::squash_scale(hit, anim.value());
            let edge = |side: f64, len: f64| if side < 0. { 0. } else { len };
            let origin = if hit.horizontal {
                Point::from((edge(hit.side, size.w), size.h / 2.))
            } else {
                Point::from((size.w / 2., edge(hit.side, size.h)))
            };
            (scale, origin)
        } else if let Some(wobble) = &self.wobble {
            let (gx, gy) = self.wobble_grab;
            (
                wobble.stretch(size),
                Point::from((size.w * gx, size.h * gy)),
            )
        } else {
            return None;
        };
        let sx = window_throw::quantize(sx, size.w);
        let sy = window_throw::quantize(sy, size.h);
        (sx != 1. || sy != 1.).then(|| (Scale { x: sx, y: sy }, origin))
    }

    /// angel-niri (window_pulse.rs): grown around its middle on the music's kick, in whole pixels
    /// of the pixel corners: the scale and its origin in the tile. The space wraps the tile's
    /// elements in a rescale as they are, nothing is drawn offscreen. Not fullscreen ones, nor
    /// one already squashed, stretched, thrown or opening.
    pub fn pulse(&self) -> Option<(Scale<f64>, Point<f64, Logical>)> {
        let grow = crate::window_pulse::grow(self.clock.now());
        let size = self.animated_tile_size();
        if grow <= 0.
            || self.sizing_mode.is_fullscreen()
            || size.w <= 0.
            || size.h <= 0.
            || self.squash.is_some()
            || self.wobble.is_some()
            || self.fly.is_some()
            || self.open_animation.is_some()
            || self.restore.is_some()
        {
            return None;
        }
        let px = f64::from(crate::pixel_corners::pixel()).max(1.);
        let grow = (grow / px).round() * px;
        (grow > 0.).then(|| {
            (
                Scale {
                    x: 1. + 2. * grow / size.w,
                    y: 1. + 2. * grow / size.h,
                },
                Point::from((size.w / 2., size.h / 2.)),
            )
        })
    }

    pub fn is_moving_between_workspaces(&self) -> bool {
        self.move_y_animation
            .as_ref()
            .is_some_and(|anim| anim.is_between_workspaces)
            || self
                .move_x_animation
                .as_ref()
                .is_some_and(|anim| anim.is_between_workspaces)
    }

    pub fn update_render_elements(&mut self, is_active: bool, view_rect: Rectangle<f64, Logical>) {
        self.title_active = is_active;
        let rules = self.window.rules();
        let animated_tile_size = self.animated_tile_size();
        let expanded_progress = self.expanded_progress();

        // angel-niri (window_dither.rs): through a see-through window shows what is under it
        let draw_border_with_background = rules
            .draw_border_with_background
            .unwrap_or_else(|| !self.window.has_ssd())
            && self.window.dither() >= 1.;
        let border_width = self.visual_border_width().unwrap_or(0.);

        // Do the inverse of tile_size() in order to handle the unfullscreen animation for windows
        // that were smaller than the fullscreen size, and therefore their animated_window_size() is
        // currently much smaller than the tile size.
        let mut border_window_size = animated_tile_size;
        border_window_size.w -= border_width * 2.;
        border_window_size.h -= border_width * 2.;

        // FIXME: this takes into account the animation from normal sizing mode to
        // maximized/fullscreen, but it doesn't take into account the corner radius animation from
        // the window itself.
        //
        // Currently, an easy way to see the problem is to start from a window with a nonzero
        // radius, then go from windowed fullscreen (that forces 0 radius) to regular fullscreen.
        // At the start of the animation, windowed fullscreen becomes false, but the window hasn't
        // animated to the normal fullscreen yet, so the radius here jumps to its nonzero value,
        // even though it should remain zero throughout.
        //
        // Later, when windows get the surface shape protocol with radii, this issue will happen
        // when that changes between animated commits.
        let radius = self
            .window
            .geometry_corner_radius()
            .expanded_by(border_width as f32)
            .scaled_by(1. - expanded_progress as f32);
        self.border.update_render_elements(
            border_window_size,
            is_active,
            !draw_border_with_background,
            self.window.is_urgent(),
            Rectangle::new(
                view_rect.loc - Point::from((border_width, border_width)),
                view_rect.size,
            ),
            radius,
            self.scale,
            1. - expanded_progress as f32,
        );

        let radius = if self.visual_border_width().is_some() {
            radius
        } else {
            self.window
                .geometry_corner_radius()
                .scaled_by(1. - expanded_progress as f32)
        };
        self.shadow.update_render_elements(
            animated_tile_size,
            is_active,
            radius,
            self.scale,
            1. - expanded_progress as f32,
        );

        let draw_focus_ring_with_background = if self.border.is_off() {
            draw_border_with_background
        } else {
            false
        };
        let radius = radius.expanded_by(self.focus_ring.width() as f32);
        self.focus_ring.update_render_elements(
            animated_tile_size,
            is_active,
            !draw_focus_ring_with_background,
            self.window.is_urgent(),
            view_rect,
            radius,
            self.scale,
            1. - expanded_progress as f32,
        );

        // angel-niri (inactive_dim.rs)
        let (pixel, alpha) = (crate::inactive_dim::pixel(), crate::inactive_dim::alpha());
        self.dim_drawn = if pixel > 0. && !is_active && expanded_progress < 1. {
            let corner = self
                .window
                .geometry_corner_radius()
                .scaled_by(1. - expanded_progress as f32)
                .top_left;
            let params = (self.animated_window_size(), pixel, alpha, corner);
            if self.dim_drawn != Some(params) {
                self.dim.update(
                    params.0,
                    None,
                    self.scale as f32,
                    1.,
                    Rc::new([
                        Uniform::new("dim_color", [0., 0., 0., alpha]),
                        Uniform::new("dim_pixel", pixel),
                        Uniform::new("dim_corner", corner),
                    ]),
                    HashMap::new(),
                );
            }
            Some(params)
        } else {
            None
        };

        self.fullscreen_backdrop.resize(animated_tile_size);
    }

    pub fn scale(&self) -> f64 {
        self.scale
    }

    pub fn render_offset(&self) -> Point<f64, Logical> {
        let mut offset = Point::from((0., 0.));

        if let Some(move_) = &self.move_x_animation {
            offset.x += move_.from * move_.anim.value();
        }
        if let Some(move_) = &self.move_y_animation {
            offset.y += move_.from * move_.anim.value();
        }

        offset += self.interactive_move_offset;

        if let Some(wobble) = &self.wobble {
            offset += wobble.offset;
        }

        if let Some(hop) = &self.hop_anim {
            offset.y -= crate::stacking::hop_height(hop.value());
        }

        if let Some(fly) = &self.fly {
            offset += fly.offset();
        }

        offset.x += self.desk_peek_offset();

        offset
    }

    /// angel-niri (desk_peek.rs): how far across it is now, parting to show the desktop.
    pub fn desk_peek_offset(&self) -> f64 {
        (self.desk_peek.as_ref()).map_or(0., |(dx, at, anim)| {
            dx * anim.as_ref().map_or(*at, Animation::value)
        })
    }

    /// angel-niri (desk_peek.rs): parts `dx` across to show the desktop, from wherever it is.
    pub fn desk_peek_out(&mut self, dx: f64) {
        let now = self.desk_peek_offset();
        let from = if dx == 0. { 0. } else { now / dx };
        let anim = crate::desk_peek::animation(self.clock.clone(), from, 1.);
        self.desk_peek = Some((dx, from, Some(anim)));
    }

    /// angel-niri (desk_peek.rs): comes back from the edge.
    pub fn desk_peek_back(&mut self) {
        if let Some((_, at, anim)) = &mut self.desk_peek {
            *at = anim.as_ref().map_or(*at, Animation::value);
            *anim = Some(crate::desk_peek::animation(self.clock.clone(), *at, 0.));
        }
    }

    /// angel-niri (window_peek.rs): how far it has melted away, 0 whole .. 1 a ghost.
    pub fn ghost(&self) -> f64 {
        (self.ghost.as_ref()).map_or(0., |(at, anim)| anim.as_ref().map_or(*at, Animation::value))
    }

    /// angel-niri (window_peek.rs): melts away while another window is peeked at, or comes back.
    pub fn set_ghost(&mut self, on: bool) {
        let to = if on { 1. } else { 0. };
        let going =
            (self.ghost.as_ref()).map_or(0., |(at, anim)| anim.as_ref().map_or(*at, Animation::to));
        if going == to {
            return;
        }
        let from = self.ghost();
        let anim = crate::window_peek::animation(self.clock.clone(), from, to);
        self.ghost = Some((from, Some(anim)));
    }

    /// angel-niri (desk_throw.rs): throws the tile; as in `Fly::new`. Not with the window
    /// movement animation off.
    pub fn throw(
        &mut self,
        delay: std::time::Duration,
        leaving: bool,
        far: bool,
        rest: Point<f64, Logical>,
        view: Size<f64, Logical>,
        path: crate::desk_throw::Path,
    ) {
        if self.options.animations.window_movement.0.off {
            return;
        }
        let size = self.animated_tile_size();
        // from where it really is: the move that brought it here (from its desk) goes
        let rest = rest - self.render_offset();
        self.stop_move_animations();
        self.hop_anim = None;
        self.fly = None;
        let rest = rest + self.render_offset();
        self.fly = Some(crate::desk_throw::Fly::new(
            self.clock.clone(),
            delay,
            leaving,
            far,
            (rest.x, rest.y),
            (size.w, size.h),
            (view.w, view.h),
            path,
        ));
    }

    /// angel-niri (desk_throw.rs): crushed by a hit for real — the window asked to take the
    /// squashed size (`Fly::squash`), then its own again.
    fn squash_for_real(&mut self) {
        let scale = self.fly.as_ref().and_then(|fly| fly.squash());
        match (scale, self.desk_squash) {
            (Some((sx, sy)), squash) => {
                let own = squash.map(|(own, _)| own).unwrap_or_else(|| {
                    let win = self.window();
                    win.expected_size().unwrap_or_else(|| win.size())
                });
                let (min, max) = (self.window().min_size(), self.window().max_size());
                let size = Size::from((
                    ensure_min_max_size((f64::from(own.w) * sx).round() as i32, min.w, max.w),
                    ensure_min_max_size((f64::from(own.h) * sy).round() as i32, min.h, max.h),
                ));
                if squash.is_none_or(|(_, sent)| sent != size) {
                    self.window_mut().request_size_once(size, false);
                }
                self.desk_squash = Some((own, size));
            }
            (None, Some((own, _))) => {
                self.window_mut().request_size_once(own, false);
                self.desk_squash = None;
            }
            (None, None) => (),
        }
    }

    /// angel-niri (desk_throw.rs): thrown and not landed yet.
    pub fn is_flying(&self) -> bool {
        self.fly.as_ref().is_some_and(|fly| !fly.is_done())
    }

    pub fn fly(&self) -> Option<&crate::desk_throw::Fly> {
        self.fly.as_ref()
    }

    pub fn fly_mut(&mut self) -> Option<&mut crate::desk_throw::Fly> {
        self.fly.as_mut()
    }

    pub fn stop_fly(&mut self) {
        self.fly = None;
    }

    /// angel-niri (stacking.rs): hops up and back down, starting `delay` from now; not with the
    /// window movement animation off.
    pub fn hop(&mut self, delay: std::time::Duration) {
        if self.options.animations.window_movement.0.off {
            return;
        }
        self.hop_anim = Some(crate::stacking::hop_animation(self.clock.clone(), delay));
    }

    /// angel-niri (minimize.rs): brought back from the taskbar, it grows out of `from` (in the
    /// space of its render location) into its place, alive, instead of opening.
    pub fn start_restore_animation(&mut self, from: Rectangle<f64, Logical>) {
        self.open_animation = None;
        self.restore = Some((
            crate::minimize::flight(
                self.clock.clone(),
                self.options.animations.window_minimize.0,
            ),
            from,
        ));
    }

    /// angel-niri (minimize.rs): whether it is growing out of the taskbar, and opening.
    #[cfg(test)]
    pub fn is_restoring(&self) -> (bool, bool) {
        (self.restore.is_some(), self.open_animation.is_some())
    }

    pub fn start_open_animation(&mut self) {
        self.open_animation = Some(OpenAnimation::new(Animation::new(
            self.clock.clone(),
            0.,
            1.,
            0.,
            self.options.animations.window_open.anim,
        )));
    }

    pub fn resize_animation(&self) -> Option<&Animation> {
        self.resize_animation.as_ref().map(|resize| &resize.anim)
    }

    pub fn animate_move_from(&mut self, from: Point<f64, Logical>) {
        self.animate_move_from_with_config(from, self.options.animations.window_movement.0);
    }

    pub fn animate_move_from_with_config(
        &mut self,
        from: Point<f64, Logical>,
        config: niri_config::Animation,
    ) {
        self.animate_move_x_from_with_config(from.x, config);
        self.animate_move_y_from_with_config(from.y, config);
    }

    pub fn animate_move_x_from(&mut self, from: f64) {
        self.animate_move_x_from_with_config(from, self.options.animations.window_movement.0);
    }

    pub fn animate_move_x_from_with_config(&mut self, from: f64, config: niri_config::Animation) {
        let current_offset = self.render_offset().x;

        // Preserve the previous config if ongoing.
        let move_ = self.move_x_animation.take();
        let current_between = move_
            .as_ref()
            .is_some_and(|move_| move_.is_between_workspaces);
        let anim = move_.map(|move_| move_.anim);
        let anim = anim
            .map(|anim| anim.restarted(1., 0., 0.))
            .unwrap_or_else(|| Animation::new(self.clock.clone(), 1., 0., 0., config));

        self.move_x_animation = Some(MoveAnimation {
            anim,
            from: from + current_offset,
            is_between_workspaces: current_between,
        });
    }

    pub fn animate_move_y_from(&mut self, from: f64) {
        self.animate_move_y_from_with_config(from, self.options.animations.window_movement.0);
    }

    pub fn animate_move_y_from_with_config(&mut self, from: f64, config: niri_config::Animation) {
        let current_offset = self.render_offset().y;

        // Preserve the previous config if ongoing.
        let move_ = self.move_y_animation.take();
        let current_between = move_
            .as_ref()
            .is_some_and(|move_| move_.is_between_workspaces);
        let anim = move_.map(|move_| move_.anim);
        let anim = anim
            .map(|anim| anim.restarted(1., 0., 0.))
            .unwrap_or_else(|| Animation::new(self.clock.clone(), 1., 0., 0., config));

        self.move_y_animation = Some(MoveAnimation {
            anim,
            from: from + current_offset,
            is_between_workspaces: current_between,
        });
    }

    pub fn offset_move_y_anim_current(&mut self, offset: f64) {
        if let Some(move_) = self.move_y_animation.as_mut() {
            // If the anim is almost done, there's little point trying to offset it; we can let
            // things jump. If it turns out like a bad idea, we could restart the anim instead.
            let value = move_.anim.value();
            if value > 0.001 {
                move_.from += offset / value;
            }
        }
    }

    pub fn stop_move_animations(&mut self) {
        self.move_x_animation = None;
        self.move_y_animation = None;
        // (taken out of its workspace, it is in place at once)
        self.desk_peek = None;
    }

    pub fn set_anim_y_between_workspaces(&mut self) {
        if let Some(anim) = &mut self.move_y_animation {
            anim.is_between_workspaces = true;
        }
    }

    pub fn animate_alpha(&mut self, from: f64, to: f64, config: niri_config::Animation) {
        let from = from.clamp(0., 1.);
        let to = to.clamp(0., 1.);

        let (current, offscreen) = if let Some(alpha) = self.alpha_animation.take() {
            (alpha.anim.clamped_value(), alpha.offscreen)
        } else {
            (from, OffscreenBuffer::default())
        };

        self.alpha_animation = Some(AlphaAnimation {
            anim: Animation::new(self.clock.clone(), current, to, 0., config),
            hold_after_done: false,
            offscreen,
        });
    }

    pub fn ensure_alpha_animates_to_1(&mut self) {
        if let Some(alpha) = &self.alpha_animation {
            if alpha.anim.to() != 1. {
                // Cancel animation instead of starting a new one because the user likely wants to
                // see the tile right away.
                self.alpha_animation = None;
            }
        }
    }

    pub fn hold_alpha_animation_after_done(&mut self) {
        if let Some(alpha) = &mut self.alpha_animation {
            alpha.hold_after_done = true;
        }
    }

    pub fn window(&self) -> &W {
        &self.window
    }

    pub fn window_mut(&mut self) -> &mut W {
        &mut self.window
    }

    pub fn sizing_mode(&self) -> SizingMode {
        self.sizing_mode
    }

    fn fullscreen_progress(&self) -> f64 {
        if let Some(resize) = &self.resize_animation {
            if let Some(anim) = &resize.fullscreen_progress {
                return anim.clamped_value().clamp(0., 1.);
            }
        }

        if self.sizing_mode.is_fullscreen() {
            1.
        } else {
            0.
        }
    }

    fn expanded_progress(&self) -> f64 {
        if let Some(resize) = &self.resize_animation {
            if let Some(anim) = &resize.expanded_progress {
                return anim.clamped_value().clamp(0., 1.);
            }
        }

        if self.sizing_mode.is_normal() {
            0.
        } else {
            1.
        }
    }

    /// angel-niri (stacking_title.rs): whether the tile shows a title bar: floating while
    /// stacking, its window leaving the decorations to the compositor, not fullscreen. Maximized
    /// it keeps the bar (its lights the only way back for an app without its own: the green one
    /// maximized and the bar went with it, nothing left to restore or minimize it by).
    pub fn is_titled(&self) -> bool {
        self.titled_when(self.sizing_mode)
    }

    fn titled_when(&self, mode: SizingMode) -> bool {
        self.in_floating && crate::stacking::on() && !mode.is_fullscreen() && self.window.has_ssd()
    }

    /// angel-niri (desk_flags.rs): rolled up into its title bar — only a titled tile can.
    pub fn is_shaded(&self) -> bool {
        self.window.is_shaded() && self.is_titled()
    }

    /// How far it is rolled up: 0 open, 1 only the title bar.
    fn shade_progress(&self) -> f64 {
        match &self.shade_anim {
            Some(anim) => anim.value().clamp(0., 1.),
            None if self.shade_seen && self.is_titled() => 1.,
            None => 0.,
        }
    }

    fn title_extras(&self) -> stacking_title::Extras {
        stacking_title::Extras {
            edges: !self.is_shaded(),
            on_top: self.window.is_on_top(),
            sticky: self.window.is_sticky(),
        }
    }

    pub fn title_height(&self) -> f64 {
        if self.is_titled() {
            title_height()
        } else {
            0.
        }
    }

    pub(super) fn normal_title_height(&self) -> f64 {
        if self.titled_when(SizingMode::Normal) {
            title_height()
        } else {
            0.
        }
    }

    /// angel-niri (stacking_title.rs): the part of its frame at `point` (as for `hit()`): the
    /// title bar, a button, an edge to resize by.
    pub fn frame_part(&self, point: Point<f64, Logical>) -> Option<FramePart> {
        if !self.is_titled() {
            return None;
        }
        stacking_title::frame_part(
            point - self.bob_offset(),
            self.tile_size(),
            self.title_extras(),
        )
    }

    /// The window's corners, the top ones square under a title bar.
    fn window_clip_radius(&self) -> CornerRadius {
        let mut radius = self.window.geometry_corner_radius();
        if self.is_titled() {
            radius.top_left = 0.;
            radius.top_right = 0.;
        }
        radius
    }

    pub fn effective_border_width(&self) -> Option<f64> {
        if !self.sizing_mode.is_normal() {
            return None;
        }

        if self.border.is_off() {
            return None;
        }

        Some(self.border.width())
    }

    fn visual_border_width(&self) -> Option<f64> {
        if self.border.is_off() {
            return None;
        }

        let expanded_progress = self.expanded_progress();

        // Only hide the border when fully expanded to avoid jarring border appearance.
        if expanded_progress == 1. {
            return None;
        }

        // FIXME: would be cool to, like, gradually resize the border from full width to 0 during
        // fullscreening, but the rest of the code isn't quite ready for that yet. It needs to
        // handle things like computing intermediate tile size when an animated resize starts during
        // an animated unfullscreen resize.
        Some(self.border.width())
    }

    /// Returns the location of the window's visual geometry within this Tile.
    pub fn window_loc(&self) -> Point<f64, Logical> {
        let mut loc = Point::from((0., 0.));

        let window_size = self.animated_window_size();
        let target_size = self.animated_tile_size();

        // Center the window within its tile.
        //
        // - Without borders, the sizes match, so this difference is zero.
        // - Borders always match from all sides, so this difference is pre-rounded to physical.
        // - In fullscreen, if the window is smaller than the tile, then it gets centered, otherwise
        //   the tile size matches the window.
        // - During animations, the window remains centered within the tile; this is important for
        //   the to/from fullscreen animation.
        loc.x += (target_size.w - window_size.w) / 2.;
        // angel-niri (stacking_title.rs): below its title bar.
        let title = self.title_height();
        loc.y += title + (target_size.h - title - window_size.h) / 2.;
        // angel-niri (desk_flags.rs): rolling up shrinks the tile, not the window — it stays put
        // under the title bar instead of being centred in what is left
        if self.is_titled() {
            loc.y += (window_size.h * self.shade_progress()).round() / 2.;
        }

        // Round to physical pixels.
        loc = loc
            .to_physical_precise_round(self.scale)
            .to_logical(self.scale);

        loc
    }

    pub fn tile_size(&self) -> Size<f64, Logical> {
        let mut size = self.window_size();

        if self.sizing_mode.is_fullscreen() {
            // Normally we'd just return the fullscreen size here, but this makes things a bit
            // nicer if a fullscreen window is bigger than the fullscreen size for some reason.
            size.w = f64::max(size.w, self.view_size.w);
            size.h = f64::max(size.h, self.view_size.h);
            return size;
        }

        if let Some(width) = self.effective_border_width() {
            size.w += width * 2.;
            size.h += width * 2.;
        }
        size.h += self.title_height();
        // angel-niri (desk_flags.rs): shaded, only the title bar
        if self.is_titled() {
            size.h -= (self.window_size().h * self.shade_progress()).round();
        }

        size
    }

    pub fn tile_expected_or_current_size(&self) -> Size<f64, Logical> {
        let mut size = self.window_expected_or_current_size();

        if self.sizing_mode.is_fullscreen() {
            // Normally we'd just return the fullscreen size here, but this makes things a bit
            // nicer if a fullscreen window is bigger than the fullscreen size for some reason.
            size.w = f64::max(size.w, self.view_size.w);
            size.h = f64::max(size.h, self.view_size.h);
            return size;
        }

        if let Some(width) = self.effective_border_width() {
            size.w += width * 2.;
            size.h += width * 2.;
        }
        size.h += self.title_height();
        // angel-niri (desk_flags.rs): shaded, only the title bar
        if self.is_titled() {
            size.h -= (self.window_size().h * self.shade_progress()).round();
        }

        size
    }

    pub fn window_size(&self) -> Size<f64, Logical> {
        let mut size = self.window.size().to_f64();
        size = size
            .to_physical_precise_round(self.scale)
            .to_logical(self.scale);
        size
    }

    pub fn window_expected_or_current_size(&self) -> Size<f64, Logical> {
        let size = self.window.expected_size();
        let mut size = size.unwrap_or_else(|| self.window.size()).to_f64();
        size = size
            .to_physical_precise_round(self.scale)
            .to_logical(self.scale);
        size
    }

    pub fn animated_window_size(&self) -> Size<f64, Logical> {
        let mut size = self.window_size();

        if let Some(resize) = &self.resize_animation {
            let val = resize.anim.value();
            let size_from = resize.size_from.to_f64();

            size.w = f64::max(1., size_from.w + (size.w - size_from.w) * val);
            size.h = f64::max(1., size_from.h + (size.h - size_from.h) * val);
            size = size
                .to_physical_precise_round(self.scale)
                .to_logical(self.scale);
        }

        size
    }

    pub fn animated_tile_size(&self) -> Size<f64, Logical> {
        let mut size = self.tile_size();

        if let Some(resize) = &self.resize_animation {
            let val = resize.anim.value();
            let size_from = resize.tile_size_from.to_f64();

            size.w = f64::max(1., size_from.w + (size.w - size_from.w) * val);
            size.h = f64::max(1., size_from.h + (size.h - size_from.h) * val);
            size = size
                .to_physical_precise_round(self.scale)
                .to_logical(self.scale);
        }

        size
    }

    pub fn buf_loc(&self) -> Point<f64, Logical> {
        let mut loc = Point::from((0., 0.));
        loc += self.window_loc();
        loc += self.window.buf_loc().to_f64();
        loc
    }

    /// Returns a partially-filled [`WindowLayout`].
    ///
    /// Only the sizing properties that a [`Tile`] can fill are filled.
    pub fn ipc_layout_template(&self) -> WindowLayout {
        WindowLayout {
            pos_in_scrolling_layout: None,
            tile_size: self.tile_size().into(),
            window_size: self.window().size().into(),
            tile_pos_in_workspace_view: None,
            window_offset_in_tile: self.window_loc().into(),
        }
    }

    fn is_in_input_region(&self, mut point: Point<f64, Logical>) -> bool {
        if self.is_shaded() {
            return false;
        }
        point -= self.window_loc().to_f64();
        self.window.is_in_input_region(point)
    }

    fn is_in_activation_region(&self, point: Point<f64, Logical>) -> bool {
        let mut activation_region = Rectangle::from_size(self.tile_size());
        // angel-niri (stacking_title.rs): and the edges grabbed around it.
        if self.is_titled() {
            let grab = stacking_title::GRAB;
            activation_region.loc -= Point::from((grab, grab));
            activation_region.size += Size::from((grab * 2., grab * 2.));
        }
        activation_region.contains(point)
    }

    pub fn hit(&self, point: Point<f64, Logical>) -> Option<HitType> {
        let offset = self.bob_offset();
        let point = point - offset;

        if self.is_in_input_region(point) {
            let win_pos = self.buf_loc() + offset;
            Some(HitType::Input { win_pos })
        } else if self.is_in_activation_region(point) {
            Some(HitType::Activate {
                is_tab_indicator: false,
            })
        } else {
            None
        }
    }

    pub fn request_tile_size(
        &mut self,
        mut size: Size<f64, Logical>,
        animate: bool,
        transaction: Option<Transaction>,
    ) {
        // Can't go through effective_border_width() because we might be fullscreen.
        if !self.border.is_off() {
            let width = self.border.width();
            size.w = f64::max(1., size.w - width * 2.);
            size.h = f64::max(1., size.h - width * 2.);
        }
        size.h = f64::max(1., size.h - self.title_height());

        // The size request has to be i32 unfortunately, due to Wayland. We floor here instead of
        // round to avoid situations where proportionally-sized columns don't fit on the screen
        // exactly.
        self.window.request_size(
            size.to_i32_floor(),
            SizingMode::Normal,
            animate,
            transaction,
        );
    }

    pub fn tile_width_for_window_width(&self, size: f64) -> f64 {
        if self.border.is_off() {
            size
        } else {
            size + self.border.width() * 2.
        }
    }

    pub fn tile_height_for_window_height(&self, size: f64) -> f64 {
        let size = size + self.normal_title_height();
        if self.border.is_off() {
            size
        } else {
            size + self.border.width() * 2.
        }
    }

    pub fn window_width_for_tile_width(&self, size: f64) -> f64 {
        if self.border.is_off() {
            size
        } else {
            size - self.border.width() * 2.
        }
    }

    pub fn window_height_for_tile_height(&self, size: f64) -> f64 {
        let size = size - self.normal_title_height();
        if self.border.is_off() {
            size
        } else {
            size - self.border.width() * 2.
        }
    }

    pub fn request_maximized(
        &mut self,
        size: Size<f64, Logical>,
        animate: bool,
        transaction: Option<Transaction>,
    ) {
        // angel-niri: the area holds the title bar too, the window gets the rest under it
        let mut size = size;
        if self.titled_when(SizingMode::Maximized) {
            size.h = f64::max(1., size.h - title_height());
        }
        let size = size.to_i32_round();
        let rules = self.window.rules();
        let size = rules.apply_max_size(size);
        let size = rules.apply_min_size(size);

        self.window
            .request_size(size, SizingMode::Maximized, animate, transaction);
    }

    pub fn request_fullscreen(&mut self, animate: bool, transaction: Option<Transaction>) {
        let size = self.view_size.to_i32_round();
        let rules = self.window.rules();
        let size = rules.apply_max_size(size);
        let size = rules.apply_min_size(size);

        self.window
            .request_size(size, SizingMode::Fullscreen, animate, transaction);
    }

    pub fn min_size_nonfullscreen(&self) -> Size<f64, Logical> {
        let mut size = self.window.min_size().to_f64();

        // Can't go through effective_border_width() because we might be fullscreen.
        if !self.border.is_off() {
            let width = self.border.width();

            size.w = f64::max(1., size.w);
            size.h = f64::max(1., size.h);

            size.w += width * 2.;
            size.h += width * 2.;
        }

        size
    }

    pub fn max_size_nonfullscreen(&self) -> Size<f64, Logical> {
        let mut size = self.window.max_size().to_f64();

        // Can't go through effective_border_width() because we might be fullscreen.
        if !self.border.is_off() {
            let width = self.border.width();

            if size.w > 0. {
                size.w += width * 2.;
            }
            if size.h > 0. {
                size.h += width * 2.;
            }
        }

        size
    }

    pub fn bob_offset(&self) -> Point<f64, Logical> {
        if self.window.rules().baba_is_float != Some(true) {
            return Point::from((0., 0.));
        }

        let y = baba_is_float_offset(self.clock.now_unadjusted(), self.view_size.h);
        let y = round_logical_in_physical(self.scale, y);
        Point::from((0., y))
    }

    fn render_inner<R: NiriRenderer>(
        &self,
        mut ctx: RenderCtx<R>,
        location: Point<f64, Logical>,
        mut xray_pos: XrayPos,
        focus_ring: bool,
        push: &mut dyn FnMut(TileRenderElement<R>),
    ) {
        let _span = tracy_client::span!("Tile::render_inner");

        let scale = Scale::from(self.scale);
        let fullscreen_progress = self.fullscreen_progress();
        let expanded_progress = self.expanded_progress();

        let win_alpha = if self.window.is_ignoring_opacity_window_rule() {
            1.
        } else {
            let alpha = self.window.rules().opacity.unwrap_or(1.).clamp(0., 1.);

            // Interpolate towards alpha = 1. at fullscreen.
            let p = fullscreen_progress as f32;
            alpha * (1. - p) + 1. * p
        };

        // This is here rather than in render_offset() because render_offset() is currently assumed
        // by the code to be temporary. So, for example, interactive move will try to "grab" the
        // tile at its current render offset and reset the render offset to zero by cancelling the
        // tile move animations. On the other hand, bob_offset() is not resettable, so adding it in
        // render_offset() would cause obvious animation glitches.
        //
        // This isn't to say that adding it here is perfect; indeed, it kind of breaks view_rect
        // passed to update_render_elements(). But, it works well enough for what it is.
        let bob_offset = self.bob_offset();
        let location = location + bob_offset;
        xray_pos = xray_pos.offset(bob_offset);

        let window_loc = self.window_loc();
        let window_size = self.window_size();
        let animated_window_size = self.animated_window_size();
        let window_render_loc = location + window_loc;
        let area = Rectangle::new(window_render_loc, animated_window_size);
        xray_pos = xray_pos.offset(window_loc);

        let rules = self.window.rules();

        // Clip to geometry including during the fullscreen animation to help with buggy clients
        // that submit a full-sized buffer before acking the fullscreen state (Firefox).
        // angel-niri (desk_flags.rs): rolling, the window is cut off under the moving edge
        let shade = self.shade_progress();
        let clip_to_geometry =
            (fullscreen_progress < 1. && rules.clip_to_geometry == Some(true)) || shade > 0.;
        let radius = self
            .window_clip_radius()
            .scaled_by(1. - expanded_progress as f32);

        // angel-niri (desk_flags.rs): a shaded tile draws its title bar and frame, not the window
        let shaded = shade >= 1.;

        // Popups go on top, whether it's resize or not.
        if shade == 0. {
            self.window.render_popups(
                ctx.r(),
                window_render_loc,
                scale,
                win_alpha,
                xray_pos,
                &mut |elem| push(elem.into()),
            );
        }

        // angel-niri (stacking_title.rs): the title bar, under the popups.
        if self.is_titled() {
            // inside the border, as the window is: drawn from the tile's edge, it left a row of
            // the border's width between the bar and the window, the desktop showing through
            let inset = ((self.animated_tile_size().w - self.animated_window_size().w) / 2.)
                .max(0.);
            let inset = (inset * self.scale).round() / self.scale;
            let location = location + Point::from((inset, inset));
            let width = (self.animated_tile_size().w - 2. * inset).max(1.);
            let title = self.window.title().unwrap_or_default();
            let app_id = self.window.app_id().unwrap_or_default();
            // Desktop 10 has no focus ring: the accent is the active border's
            let color = if stacking_title::desktop10() {
                self.options.layout.border.active_color
            } else {
                self.options.layout.focus_ring.active_color
            };
            let buffer = self.title_bar.borrow_mut().texture(
                ctx.renderer.as_gles_renderer(),
                &title,
                &app_id,
                width,
                self.scale,
                self.title_active,
                self.window.title_hover(),
                self.title_extras(),
                color,
                crate::stacking::notch_over_bar(location, width),
                self.window.geometry_corner_radius().top_left,
            );
            if let Some(buffer) = buffer {
                let elem = TextureRenderElement::from_texture_buffer(
                    buffer,
                    location,
                    1.,
                    None,
                    None,
                    Kind::Unspecified,
                );
                push(PrimaryGpuTextureRenderElement(elem).into());
            }
        }

        // angel-niri (inactive_dim.rs): the dots over the window, under its popups
        if self.dim_drawn.is_some() && !shaded {
            push(self.dim.clone().with_location(window_render_loc).into());
        }

        // If we're resizing, try to render a shader, or a fallback.
        let mut pushed_resize = shaded;
        if let Some(resize) = self.resize_animation.as_ref().filter(|_| !shaded) {
            if ResizeRenderElement::has_shader(ctx.renderer) {
                let mut ctx = ctx.as_gles();

                if let Some(texture_from) = resize.snapshot.texture(ctx.r(), scale) {
                    let mut window_elements = Vec::new();
                    self.window.render_normal(
                        ctx.r(),
                        Point::from((0., 0.)),
                        scale,
                        1.,
                        &mut |elem| window_elements.push(elem),
                    );

                    let current = resize
                        .offscreen
                        .render(ctx.renderer, scale, &window_elements)
                        .map_err(|err| warn!("error rendering window to texture: {err:?}"))
                        .ok();

                    // Clip blocked-out resizes unconditionally because they use solid color render
                    // elements.
                    let clip_to_geometry =
                        if ctx.target.should_block_out(resize.snapshot.block_out_from)
                            && ctx.target.should_block_out(rules.block_out_from)
                        {
                            true
                        } else {
                            clip_to_geometry
                        };

                    if let Some((elem_current, _sync_point, mut data)) = current {
                        let texture_current = elem_current.texture().clone();
                        // The offset and size are computed in physical pixels and converted to
                        // logical with the same `scale`, so converting them back with rounding
                        // inside the geometry() call gives us the same physical result back.
                        let texture_current_geo = elem_current.geometry(scale);

                        let elem = ResizeRenderElement::new(
                            area,
                            scale,
                            texture_from.clone(),
                            resize.snapshot.size,
                            (texture_current, texture_current_geo),
                            window_size,
                            resize.anim.value() as f32,
                            resize.anim.clamped_value().clamp(0., 1.) as f32,
                            radius,
                            clip_to_geometry,
                            win_alpha,
                        );

                        // We're drawing the resize shader, not the offscreen directly.
                        data.id = elem.id().clone();

                        // This is not a problem for split popups as the code will look for them by
                        // original id when it doesn't find them on the offscreen.
                        self.window.set_offscreen_data(Some(data));
                        push(elem.into());
                        pushed_resize = true;
                    }
                }
            }

            if !pushed_resize {
                let fallback_buffer = SolidColorBuffer::new(area.size, [1., 0., 0., 1.]);
                let elem = SolidColorRenderElement::from_buffer(
                    &fallback_buffer,
                    area.loc,
                    win_alpha,
                    Kind::Unspecified,
                );
                push(elem.into());
                pushed_resize = true;
            }
        }

        // If we're not resizing, render the window itself.
        let has_border_shader = BorderRenderElement::has_shader(ctx.renderer);
        if !pushed_resize {
            let mut geo = Rectangle::new(window_render_loc, window_size);
            geo.size.h = (window_size.h * (1. - shade)).max(1.);
            let radius = radius.fit_to(window_size.w as f32, window_size.h as f32);

            let clip_shader = ClippedSurfaceRenderElement::shader(ctx.renderer).cloned();
            // angel-niri (window_dither.rs): see-through in dots, drawn by the clip shader; whole
            // when fullscreen
            let dither = if fullscreen_progress > 0. {
                1.
            } else {
                self.dither_seen
            };
            let clip = |elem| match elem {
                LayoutElementRenderElement::Wayland(elem) => {
                    // If we should clip to geometry, render a clipped window.
                    if clip_to_geometry {
                        if let Some(shader) = clip_shader.clone() {
                            if ClippedSurfaceRenderElement::will_clip(&elem, scale, geo, radius) {
                                return ClippedSurfaceRenderElement::new(
                                    elem,
                                    scale,
                                    geo,
                                    shader.clone(),
                                    radius,
                                )
                                .with_dither(dither)
                                .into();
                            }
                        }
                    }

                    // angel-niri (window_dither.rs): in dots, through the shader, unclipped
                    if dither < 1. {
                        if let Some(shader) = clip_shader.clone() {
                            let own = elem.geometry(scale).to_f64().to_logical(scale);
                            let bounds = if clip_to_geometry { geo } else { own };
                            return ClippedSurfaceRenderElement::new(
                                elem,
                                scale,
                                bounds,
                                shader.clone(),
                                if clip_to_geometry {
                                    radius
                                } else {
                                    CornerRadius::default()
                                },
                            )
                            .with_dither(dither)
                            .into();
                        }
                    }

                    // Otherwise, render it normally.
                    LayoutElementRenderElement::Wayland(elem).into()
                }
                LayoutElementRenderElement::SolidColor(elem) => {
                    // In this branch we're rendering a blocked-out window with a solid
                    // color. We need to render it with a rounded corner shader even if
                    // clip_to_geometry is false, because in this case we're assuming that
                    // the unclipped window CSD already has corners rounded to the
                    // user-provided radius, so our blocked-out rendering should match that
                    // radius.
                    if radius != CornerRadius::default() && has_border_shader {
                        return BorderRenderElement::new(
                            geo.size,
                            Rectangle::from_size(geo.size),
                            GradientInterpolation::default(),
                            Color::from_color32f(elem.color()),
                            Color::from_color32f(elem.color()),
                            0.,
                            Rectangle::from_size(geo.size),
                            0.,
                            radius,
                            scale.x as f32,
                            1.,
                        )
                        .with_location(geo.loc)
                        .into();
                    }

                    // Otherwise, render the solid color as is.
                    LayoutElementRenderElement::SolidColor(elem).into()
                }
                // angel-niri (privacy_look.rs): a blocked-out window's look, over its place.
                elem @ LayoutElementRenderElement::PrivacyLook(_) => elem.into(),
                elem @ LayoutElementRenderElement::BackgroundEffect(_) => {
                    // This is only used on popups for now. If subsurface blur is implemented, this
                    // will need to be handled somehow.
                    error!("background effect clipping is unimplemented");
                    elem.into()
                }
            };

            if clip_to_geometry && clip_shader.is_some() {
                let damage = self.rounded_corner_damage.render(geo);
                push(damage.into());
            }
            if dither < 1. {
                push(self.dither_damage.render(geo).into());
            }

            self.window
                .render_normal(ctx.r(), window_render_loc, scale, win_alpha, &mut |elem| {
                    push(clip(elem))
                });
        }

        if fullscreen_progress > 0. {
            let alpha = fullscreen_progress as f32;

            // During the un/fullscreen animation, render a border element in order to use the
            // animated corner radius.
            if fullscreen_progress < 1. && has_border_shader {
                let border_width = self.visual_border_width().unwrap_or(0.);
                let radius = self
                    .window
                    .geometry_corner_radius()
                    .expanded_by(border_width as f32)
                    .scaled_by(1. - expanded_progress as f32);

                let size = self.fullscreen_backdrop.size();
                let color = self.fullscreen_backdrop.color();
                let elem = BorderRenderElement::new(
                    size,
                    Rectangle::from_size(size),
                    GradientInterpolation::default(),
                    Color::from_color32f(color),
                    Color::from_color32f(color),
                    0.,
                    Rectangle::from_size(size),
                    0.,
                    radius,
                    scale.x as f32,
                    alpha,
                )
                .with_location(location);
                push(elem.into());
            } else {
                let elem = SolidColorRenderElement::from_buffer(
                    &self.fullscreen_backdrop,
                    location,
                    alpha,
                    Kind::Unspecified,
                );
                push(elem.into());
            }
        }

        if let Some(width) = self.visual_border_width() {
            self.border.render(
                ctx.renderer,
                location + Point::from((width, width)),
                &mut |elem| push(elem.into()),
            );
        }

        // Hide the focus ring when maximized/fullscreened. It's not normally visible anyway due to
        // being outside the monitor or obscured by a solid colored bar, but it is visible under
        // semitransparent bars in maximized state (which is a bit weird) and in the overview (also
        // a bit weird).
        if focus_ring && expanded_progress < 1. {
            self.focus_ring
                .render(ctx.renderer, location, &mut |elem| push(elem.into()));
        }

        if expanded_progress < 1. {
            self.shadow
                .render(ctx.renderer, location, &mut |elem| push(elem.into()));
        }

        let surface_anim_scale = animated_window_size / window_size;
        self.window.render_background_effect(
            ctx.as_gles(),
            area,
            self.scale,
            clip_to_geometry,
            surface_anim_scale,
            radius,
            xray_pos,
            &mut |elem| push(elem.into()),
        );
    }

    pub fn render<R: NiriRenderer>(
        &self,
        mut ctx: RenderCtx<R>,
        location: Point<f64, Logical>,
        xray_pos: XrayPos,
        focus_ring: bool,
        push: &mut dyn FnMut(TileRenderElement<R>),
    ) {
        if ctx.target.should_hide(self.window.rules().block_out_from) {
            return;
        }

        let _span = tracy_client::span!("Tile::render");

        let scale = Scale::from(self.scale);

        let tile_alpha = self
            .alpha_animation
            .as_ref()
            .map_or(1., |alpha| alpha.anim.clamped_value()) as f32;

        let mut pushed = false;
        self.window().set_offscreen_data(None);

        let fly_look = (self.fly.as_ref())
            .map(|fly| (fly.angle(), fly.trail(), fly.dent()))
            .filter(|(angle, trail, dent)| *angle != 0. || !trail.is_empty() || dent.is_some());
        // angel-niri (window_peek.rs): melted away, through the same cells as a throw; all gone,
        // not drawn at all
        let keep = crate::window_peek::keep(self.ghost());
        if keep <= 0. {
            return;
        }
        let fly_look = fly_look.or_else(|| (keep < 1.).then(|| (0., Vec::new(), None)));
        if let Some((angle, trail, dent)) = fly_look {
            let mut ctx = ctx.as_gles();
            let mut elements = Vec::new();
            self.render_inner(
                ctx.r(),
                Point::new(0., 0.),
                xray_pos,
                focus_ring,
                &mut |elem| elements.push(elem),
            );
            let has_program = Shaders::get(ctx.renderer)
                .program(ProgramType::Throw)
                .is_some();
            if has_program {
                match self.deform_offscreen.render(ctx.renderer, scale, &elements) {
                    Ok((elem, _sync, mut data)) => {
                        let throw = throw_element(
                            elem.texture(),
                            location + elem.offset(),
                            elem.logical_size(),
                            angle,
                            &trail,
                            dent,
                            keep,
                            scale,
                            tile_alpha,
                        );
                        data.id = throw.id().clone();
                        self.window().set_offscreen_data(Some(data));
                        push(TileRenderElement::Throw(
                            RelocateRenderElement::from_element(
                                throw,
                                Point::default(),
                                Relocate::Relative,
                            ),
                        ));
                        pushed = true;
                    }
                    Err(err) => {
                        warn!("error rendering tile to offscreen to throw it: {err:?}");
                    }
                }
            }
        } else if let Some((anim, from)) = &self.restore {
            // angel-niri (minimize.rs): out of the taskbar button, scaled around its top left
            let mut ctx = ctx.as_gles();
            let mut elements = Vec::new();
            self.render_inner(
                ctx.r(),
                Point::new(0., 0.),
                xray_pos,
                focus_ring,
                &mut |elem| elements.push(elem),
            );
            match self
                .restore_offscreen
                .render(ctx.renderer, scale, &elements)
            {
                Ok((elem, _sync, data)) => {
                    let p = anim.clamped_value().clamp(0., 1.);
                    let size = self.animated_tile_size();
                    let start = crate::minimize::fit(size, *from);
                    let now = crate::minimize::lerp(start, Rectangle::new(location, size), p);
                    let s = if size.w > 0. { now.size.w / size.w } else { 1. };
                    let alpha = crate::minimize::flight_alpha(1. - p) * tile_alpha;
                    let offset = elem.offset();
                    let elem = elem.with_alpha(alpha).with_offset(now.loc + offset);
                    let origin = now.loc.to_physical_precise_round(scale);
                    let elem = RescaleRenderElement::from_element(elem, origin, s);

                    self.window().set_offscreen_data(Some(data));
                    push(elem.into());
                    pushed = true;
                }
                Err(err) => {
                    warn!("error rendering tile to offscreen to restore it: {err:?}");
                }
            }
        } else if let Some(open) = &self.open_animation {
            let mut ctx = ctx.as_gles();
            let mut elements = Vec::new();
            self.render_inner(
                ctx.r(),
                Point::new(0., 0.),
                xray_pos,
                focus_ring,
                &mut |elem| elements.push(elem),
            );
            match open.render(
                ctx.renderer,
                &elements,
                self.animated_tile_size(),
                location,
                scale,
                tile_alpha,
            ) {
                Ok((elem, data)) => {
                    self.window().set_offscreen_data(Some(data));
                    push(elem.into());
                    pushed = true;
                }
                Err(err) => {
                    warn!("error rendering window opening animation: {err:?}");
                }
            }
        } else if let Some(alpha) = &self.alpha_animation {
            let mut ctx = ctx.as_gles();
            let mut elements = Vec::new();
            self.render_inner(
                ctx.r(),
                Point::new(0., 0.),
                xray_pos,
                focus_ring,
                &mut |elem| elements.push(elem),
            );
            match alpha.offscreen.render(ctx.renderer, scale, &elements) {
                Ok((elem, _sync, data)) => {
                    let offset = elem.offset();
                    let elem = elem.with_alpha(tile_alpha).with_offset(location + offset);

                    self.window().set_offscreen_data(Some(data));
                    push(elem.into());
                    pushed = true;
                }
                Err(err) => {
                    warn!("error rendering tile to offscreen for alpha animation: {err:?}");
                }
            }
        } else if let Some((deform, origin)) = self.deform() {
            let mut ctx = ctx.as_gles();
            let mut elements = Vec::new();
            self.render_inner(
                ctx.r(),
                Point::new(0., 0.),
                xray_pos,
                focus_ring,
                &mut |elem| elements.push(elem),
            );
            match self.deform_offscreen.render(ctx.renderer, scale, &elements) {
                Ok((elem, _sync, data)) => {
                    let offset = elem.offset();
                    let elem = elem.with_alpha(tile_alpha).with_offset(location + offset);
                    let origin = (location + origin).to_physical_precise_round(scale);
                    let elem = RescaleRenderElement::from_element(elem, origin, deform);

                    self.window().set_offscreen_data(Some(data));
                    push(elem.into());
                    pushed = true;
                }
                Err(err) => {
                    warn!("error rendering tile to offscreen to squash it: {err:?}");
                }
            }
        }

        if !pushed {
            self.render_inner(ctx, location, xray_pos, focus_ring, &mut |elem| push(elem));
        }
    }

    pub fn store_unmap_snapshot_if_empty(
        &mut self,
        renderer: &mut GlesRenderer,
        xray: Option<&mut Xray>,
        xray_has_blocked_out_layers: bool,
        xray_pos: XrayPos,
    ) {
        if self.unmap_snapshot.is_some() {
            return;
        }

        self.unmap_snapshot =
            Some(self.render_snapshot(renderer, xray, xray_has_blocked_out_layers, xray_pos));
    }

    fn render_snapshot(
        &self,
        renderer: &mut GlesRenderer,
        mut xray: Option<&mut Xray>,
        xray_has_blocked_out_layers: bool,
        xray_pos: XrayPos,
    ) -> TileRenderSnapshot {
        let _span = tracy_client::span!("Tile::render_snapshot");

        let mut contents = Vec::new();
        self.render(
            RenderCtx {
                target: RenderTarget::Output,
                renderer,
                xray: xray.as_deref(),
            },
            Point::from((0., 0.)),
            xray_pos,
            false,
            &mut |elem| contents.push(elem),
        );

        let mut contents_with_blocked_out_bg = None;

        // Do a bit of pointer surgery on Xray.
        //
        // The idea is to avoid the combinatorial combination of rendering snapshots for target
        // (Output, Screencast) × Xray target (Output, Screencast, ScreenCapture).
        //
        // Our main goals:
        // - Everything must look unblocked for RenderTarget::Output.
        // - If anything is potentially blocked-out, it must not show up on any screen capture.
        //
        // Right above we rendered a fully-unblocked snapshot for the Output, so that's covered.
        //
        // Next, *only if Xray has any blocked-out surfaces* (which is a rare case), we will render
        // a snapshot where the window itself is unblocked, but the Xray background is blocked. To
        // do this, we swap the Output target buffers in Xray with the Screencast target buffers
        // (which were prepared for us higher up the stack).
        //
        // Finally, we render a fully blocked-out snapshot. If Xray has blocked-out surfaces, then
        // Xray's Screencast buffers are already filled-in, but if not, then we swap in the Output
        // buffers, to avoid an extra render. This is safe since we know there are no blocked
        // surfaces there.
        let output_idx = RenderTarget::Output as usize;
        let screencast_idx = RenderTarget::Screencast as usize;
        let mut screencast_background = None;
        let mut screencast_backdrop = None;
        let mut output_background = None;
        let mut output_backdrop = None;
        if let Some(xray) = &mut xray {
            screencast_background = Some(Rc::clone(&xray.background[screencast_idx]));
            screencast_backdrop = Some(Rc::clone(&xray.backdrop[screencast_idx]));
            output_background = Some(Rc::clone(&xray.background[output_idx]));
            output_backdrop = Some(Rc::clone(&xray.backdrop[output_idx]));

            if xray_has_blocked_out_layers {
                xray.background[output_idx] = screencast_background.clone().unwrap();
                xray.backdrop[output_idx] = screencast_backdrop.clone().unwrap();

                let mut contents = Vec::new();
                self.render(
                    RenderCtx {
                        target: RenderTarget::Output,
                        renderer,
                        xray: Some(xray),
                    },
                    Point::from((0., 0.)),
                    xray_pos,
                    false,
                    &mut |elem| contents.push(elem),
                );
                contents_with_blocked_out_bg = Some(contents);
            } else {
                xray.background[screencast_idx] = output_background.clone().unwrap();
                xray.backdrop[screencast_idx] = output_backdrop.clone().unwrap();
            }
        }

        // A bit of a hack to render blocked out as for screencast, but I think it's fine here.
        let mut blocked_out_contents = Vec::new();
        self.render(
            RenderCtx {
                target: RenderTarget::Screencast,
                renderer,
                xray: xray.as_deref(),
            },
            Point::from((0., 0.)),
            xray_pos,
            false,
            &mut |elem| blocked_out_contents.push(elem),
        );

        // Put everything back to normal.
        if let Some(xray) = &mut xray {
            if xray_has_blocked_out_layers {
                xray.background[output_idx] = output_background.take().unwrap();
                xray.backdrop[output_idx] = output_backdrop.take().unwrap();
            } else {
                xray.background[screencast_idx] = screencast_background.take().unwrap();
                xray.backdrop[screencast_idx] = screencast_backdrop.take().unwrap();
            }
        }

        RenderSnapshot {
            contents,
            contents_with_blocked_out_bg,
            blocked_out_contents,
            block_out_from: self.window.rules().block_out_from,
            size: self.animated_tile_size(),
            texture: Default::default(),
            texture_with_blocked_out_bg: Default::default(),
            blocked_out_texture: Default::default(),
        }
    }

    pub fn take_unmap_snapshot(&mut self) -> Option<TileRenderSnapshot> {
        self.unmap_snapshot.take()
    }

    pub fn border(&self) -> &FocusRing {
        &self.border
    }

    pub fn focus_ring(&self) -> &FocusRing {
        &self.focus_ring
    }

    pub fn options(&self) -> &Rc<Options> {
        &self.options
    }

    #[cfg(test)]
    pub fn view_size(&self) -> Size<f64, Logical> {
        self.view_size
    }

    #[cfg(test)]
    pub fn verify_invariants(&self) {
        use approx::assert_abs_diff_eq;

        assert_eq!(self.sizing_mode, self.window.sizing_mode());

        let scale = self.scale;
        let size = self.tile_size();
        let rounded = size.to_physical_precise_round(scale).to_logical(scale);
        assert_abs_diff_eq!(size.w, rounded.w, epsilon = 1e-5);
        assert_abs_diff_eq!(size.h, rounded.h, epsilon = 1e-5);
    }
}

/// angel-niri (desk_throw.rs): the tile's offscreen `texture` (at `loc`, `size`) drawn turned by
/// `angle` in whole pixels of the pixel corners, its afterimages `trail` behind it, dented by
/// `dent` (`Fly::dent`), in a box with room for the turn and the trail.
#[allow(clippy::too_many_arguments)]
fn throw_element(
    texture: &GlesTexture,
    loc: Point<f64, Logical>,
    size: Size<f64, Logical>,
    angle: f64,
    trail: &[crate::desk_throw::Ghost],
    dent: Option<([f32; 4], [f32; 2])>,
    keep: f64,
    scale: Scale<f64>,
    alpha: f32,
) -> ShaderRenderElement {
    let turned = |angle: f64| (size.w.max(size.h) * angle.abs().sin()).ceil() + 8.;
    let room = turned(angle);
    let mut lo = Point::<f64, Logical>::from((-room, -room));
    let mut hi = Point::<f64, Logical>::from((size.w + room, size.h + room));
    for ghost in trail {
        let room = turned(ghost.angle);
        lo.x = lo.x.min(ghost.offset.x - room);
        lo.y = lo.y.min(ghost.offset.y - room);
        hi.x = hi.x.max(ghost.offset.x + size.w + room);
        hi.y = hi.y.max(ghost.offset.y + size.h + room);
    }
    let lo = lo.to_physical_precise_floor(scale).to_logical(scale);
    let hi = hi.to_physical_precise_ceil(scale).to_logical(scale);
    let area = Rectangle::new(loc + lo, (hi - lo).to_size());
    let tile_loc = loc - area.loc;
    let pixel = f64::from(crate::pixel_corners::pixel()).max(2.);
    let ghost = |i: usize| {
        trail.get(i).map_or([0., 0., 0., 0.], |g| {
            [
                g.offset.x as f32,
                g.offset.y as f32,
                g.angle as f32,
                g.alpha,
            ]
        })
    };
    ShaderRenderElement::new(
        ProgramType::Throw,
        area.size,
        None,
        scale.x as f32,
        alpha,
        Rc::new([
            Uniform::new(
                "throw_tex_size",
                [texture.width() as f32, texture.height() as f32],
            ),
            mat3_uniform("throw_geo_to_tex", glam::Mat3::IDENTITY),
            Uniform::new("throw_tile_loc", [tile_loc.x as f32, tile_loc.y as f32]),
            Uniform::new("throw_tile_size", [size.w as f32, size.h as f32]),
            Uniform::new("throw_angle", angle as f32),
            Uniform::new("throw_pixel", pixel as f32),
            Uniform::new("throw_ghost0", ghost(0)),
            Uniform::new("throw_ghost1", ghost(1)),
            Uniform::new("throw_ghost2", ghost(2)),
            Uniform::new("throw_dent", dent.map_or([0.; 4], |d| d.0)),
            Uniform::new("throw_dent_in", dent.map_or([0., 1.], |d| d.1)),
            Uniform::new("throw_keep", keep as f32),
        ]),
        HashMap::from([(String::from("niri_tex"), texture.clone())]),
        Kind::Unspecified,
    )
    .with_location(area.loc)
}
