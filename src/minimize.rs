//! angel-niri: minimizing windows.
//!
//! The layout keeps minimized windows out of the workspaces (`Layout::minimize_window()`). Here is
//! how a window gets there. An app's own minimize button, a taskbar, a bind or
//! `niri msg action minimize-window` *ask*: niri snapshots the window as it is on screen, and when
//! a shell listens on the event stream it sends `WindowMinimizeRequested` with the snapshot and
//! where the window stands, so the shell can put the snapshot over the window and animate it into
//! its dock. The shell then minimizes it with `minimize-window --now`. Nobody listening, or no
//! answer in `HAND_OFF`: niri minimizes it itself.
//!
//! Native style (`set-minimize-style --native true`, Desktop 10): niri does it all, as Windows
//! does. The window leaves the layout at once and a GPU snapshot of it flies into its button on
//! the shell's taskbar (`set-minimize-targets`), shrinking and fading under the panel; brought
//! back, the window itself (alive, not a snapshot) grows out of the button into its place. It
//! keeps drawing a few frames a second for `AWAKE` before it is told it is Suspended, so a quick
//! way back shows it as it is.

use std::cell::{Cell, RefCell};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Mutex;
use std::thread;
use std::time::{Duration, Instant};

use niri_ipc::{Event, MinimizeTarget};
use smithay::backend::allocator::Fourcc;
use smithay::backend::renderer::gles::GlesRenderer;
use smithay::desktop::Window;
use smithay::output::Output;
use smithay::reexports::calloop::channel;
use smithay::reexports::calloop::timer::{TimeoutAction, Timer};
use smithay::utils::{Logical, Point, Rectangle, Scale, Size, Transform};

use crate::layout::workspace::WorkspaceId;
use crate::layout::LayoutElement as _;
use crate::niri::State;
use crate::render_helpers::render_to_vec;
use crate::render_helpers::{RenderCtx, RenderTarget};
use crate::utils::transaction::Transaction;
use crate::utils::write_png_rgba8;
use crate::window::Mapped;

/// How long a shell gets to take a window it was told about.
const HAND_OFF: Duration = Duration::from_millis(600);

/// Native style: how long a minimized window keeps drawing before it is Suspended.
pub const AWAKE: Duration = Duration::from_secs(10);

/// Native style: how often a minimized window still awake is let draw.
pub const AWAKE_FPS: f64 = 10.;

thread_local! {
    static NATIVE: Cell<bool> = const { Cell::new(false) };
    static TARGETS: RefCell<Vec<MinimizeTarget>> = const { RefCell::new(Vec::new()) };
}

/// `set-minimize-style`: whether niri animates minimizing itself (see the module docs).
pub fn set_native(on: bool) {
    NATIVE.set(on);
}

pub fn native() -> bool {
    NATIVE.get()
}

/// `set-minimize-targets`: the taskbar buttons, the whole set.
pub fn set_targets(targets: Vec<MinimizeTarget>) {
    TARGETS.set(targets);
}

/// Where window `id` minimizes to on `output`: its button there, if the shell gave one.
pub fn target(id: u64, output: &str) -> Option<Rectangle<f64, Logical>> {
    TARGETS.with_borrow(|targets| {
        targets
            .iter()
            .find(|t| t.window_id == id && t.output == output && t.width > 0 && t.height > 0)
            .map(|t| {
                Rectangle::new(
                    Point::from((f64::from(t.x), f64::from(t.y))),
                    Size::from((f64::from(t.width), f64::from(t.height))),
                )
            })
    })
}

/// Where a window without a button minimizes to: the middle of the bottom edge of its output
/// (`view`, its size).
pub fn bottom_middle(view: Size<f64, Logical>) -> Rectangle<f64, Logical> {
    let side = 48.;
    Rectangle::new(
        Point::from(((view.w - side) / 2., view.h - side)),
        Size::from((side, side)),
    )
}

/// A window of `size` as small as it fits into `target`, in its middle (the end of the flight;
/// it keeps its shape).
pub fn fit(size: Size<f64, Logical>, target: Rectangle<f64, Logical>) -> Rectangle<f64, Logical> {
    let s = if size.w > 0. && size.h > 0. {
        f64::min(target.size.w / size.w, target.size.h / size.h)
    } else {
        0.
    };
    let fitted = size.upscale(s);
    let loc = target.loc + (target.size.to_point() - fitted.to_point()).downscale(2.);
    Rectangle::new(loc, fitted)
}

/// The way from `a` to `b` at `t` (0 .. 1).
pub fn lerp(
    a: Rectangle<f64, Logical>,
    b: Rectangle<f64, Logical>,
    t: f64,
) -> Rectangle<f64, Logical> {
    let mix = |x: f64, y: f64| x + (y - x) * t;
    Rectangle::new(
        Point::from((mix(a.loc.x, b.loc.x), mix(a.loc.y, b.loc.y))),
        Size::from((mix(a.size.w, b.size.w), mix(a.size.h, b.size.h))),
    )
}

/// Native style: the flight into the taskbar and back out of it, as `animations {
/// window-minimize }` says (200 ms, ease-out-cubic by default).
pub fn flight(
    clock: crate::animation::Clock,
    config: niri_config::Animation,
) -> crate::animation::Animation {
    crate::animation::Animation::new(clock, 0., 1., 0., config)
}

/// Native style: how much of the window shows `p` of the way into the taskbar (it fades towards
/// the end, mostly).
pub fn flight_alpha(p: f64) -> f32 {
    let p = p.clamp(0., 1.);
    (1. - p * p) as f32
}

impl State {
    /// Asks for the window to be minimized (see the module docs).
    pub fn request_minimize(&mut self, window: &Window) {
        let Some(mapped) = self
            .niri
            .layout
            .windows()
            .find(|(_, m)| &m.window == window)
        else {
            return;
        };
        let mapped = mapped.1;
        let id = mapped.id().get();
        if self.niri.minimize_pending.contains(&id) {
            return;
        }

        let listened = self
            .niri
            .ipc_server
            .as_ref()
            .is_some_and(|server| server.has_event_streams());
        if !listened || native() {
            self.minimize_window(window);
            return;
        }

        let rect = self
            .niri
            .layout
            .window_render_rect(window)
            .map(|(output, rect)| (output.clone(), rect));

        let mut pixels = None;
        if let Some((output, _)) = &rect {
            self.backend.with_primary_renderer(|renderer| {
                match render_window(renderer, output, mapped) {
                    Ok(x) => pixels = Some(x),
                    Err(err) => warn!("error snapshotting a window to minimize: {err:?}"),
                }
            });
        }

        self.niri.minimize_pending.insert(id);

        let output_name = rect.as_ref().map(|(output, _)| output.name());
        let rect = rect.map(|(_, rect)| rect);

        let Some((w, h, pixels)) = pixels else {
            self.minimize_requested(id, output_name, rect, None);
            return;
        };

        // Encode and save in a thread, as screenshots do, then tell the shell.
        let (tx, rx) = channel::sync_channel::<Option<String>>(1);
        self.niri
            .event_loop
            .insert_source(rx, move |event, _, state| {
                if let channel::Event::Msg(path) = event {
                    state.minimize_requested(id, output_name.clone(), rect, path);
                }
            })
            .unwrap();
        let path = snapshot_path(id);
        thread::spawn(move || {
            let mut buf = vec![];
            let saved = write_png_rgba8(std::io::Cursor::new(&mut buf), w, h, &pixels)
                .map_err(anyhow::Error::from)
                .and_then(|()| {
                    if let Some(dir) = path.parent() {
                        std::fs::create_dir_all(dir)?;
                    }
                    std::fs::write(&path, &buf)?;
                    Ok(())
                });
            let path = match saved {
                Ok(()) => path.to_str().map(String::from),
                Err(err) => {
                    warn!("error saving a minimize snapshot: {err:?}");
                    None
                }
            };
            let _ = tx.send(path);
        });
    }

    /// The snapshot is ready (or there is none): tell the shell, and minimize it ourselves if the
    /// shell does not take it in time.
    fn minimize_requested(
        &mut self,
        id: u64,
        output: Option<String>,
        rect: Option<Rectangle<f64, Logical>>,
        snapshot: Option<String>,
    ) {
        if !self.niri.minimize_pending.contains(&id) {
            return;
        }

        if let Some(server) = &self.niri.ipc_server {
            server.send_transient_event(Event::WindowMinimizeRequested {
                id,
                output,
                rect: rect.map(|r| [r.loc.x, r.loc.y, r.size.w, r.size.h]),
                snapshot,
            });
        }

        self.niri
            .event_loop
            .insert_source(Timer::from_duration(HAND_OFF), move |_, _, state| {
                if state.niri.minimize_pending.remove(&id) {
                    let window = state
                        .niri
                        .layout
                        .windows()
                        .find(|(_, m)| m.id().get() == id);
                    if let Some(window) = window.map(|(_, m)| m.window.clone()) {
                        state.minimize_window(&window);
                    }
                }
                TimeoutAction::Drop
            })
            .unwrap();
    }

    /// Takes a window out of the layout now.
    pub fn minimize_window(&mut self, window: &Window) {
        let was_active = self.niri.layout.focus().map(|m| &m.window) == Some(window);

        let native = native();
        if native {
            // the shell's switchers (Alt+Tab) show a minimized window by its last picture: it
            // goes where they keep the ones they ask for, as it is now (the shell gets no
            // snapshot of its own in this style)
            let id = (self.niri.layout.windows())
                .find(|(_, m)| &m.window == window)
                .map(|(_, m)| m.id().get());
            if let Some((id, path)) = id.and_then(|id| Some((id, preview_path(id)?))) {
                self.snapshot_window(id, path);
            }
            self.start_minimize_flight(window);
        } else if fade() {
            // `set-minimize-fade`: it goes the way a closing window does
            let output = self
                .niri
                .layout
                .windows()
                .find(|(_, m)| &m.window == window)
                .and_then(|(mon, _)| mon.map(|mon| mon.output().clone()));
            if output.is_some() {
                self.store_unmap_snapshot(window, output.as_ref());
                let transaction = Transaction::new();
                let blocker = transaction.blocker();
                self.backend.with_primary_renderer(|renderer| {
                    self.niri
                        .layout
                        .start_close_animation_for_window(renderer, window, blocker);
                });
            }
        }

        if let Some(mapped) = self
            .niri
            .layout
            .windows()
            .find(|(_, m)| &m.window == window)
        {
            self.niri.minimize_pending.remove(&mapped.1.id().get());
        }

        // before it is told it is minimized, so it never hears Suspended meanwhile
        if native {
            self.keep_minimized_awake(window);
        }

        if !self.niri.layout.minimize_window(window) {
            return;
        }

        if was_active {
            self.maybe_warp_cursor_to_focus();
        }

        // FIXME: granular
        self.niri.queue_redraw_all();
    }

    /// Puts a minimized window back where it was, or onto workspace `to`. Returns whether it was
    /// minimized.
    pub fn unminimize_window(
        &mut self,
        window: &Window,
        activate: bool,
        to: Option<WorkspaceId>,
    ) -> bool {
        if !self.niri.layout.unminimize_window(window, activate, to) {
            return false;
        }

        if native() {
            // out of its button, alive (it is no longer Suspended: set_minimized(false))
            let from = self
                .niri
                .layout
                .windows()
                .find(|(_, m)| &m.window == window)
                .and_then(|(mon, m)| target(m.id().get(), mon?.output_name()));
            self.niri
                .layout
                .start_restore_animation_for_window(window, from);
        } else {
            self.niri.layout.start_open_animation_for_window(window);
        }

        if activate {
            self.niri.layer_shell_on_demand_focus = None;
            self.focus_window(window);
        } else {
            // FIXME: granular
            self.niri.queue_redraw_all();
        }
        true
    }
}

impl State {
    /// Native style: a GPU snapshot of the window flies into its taskbar button (or the bottom
    /// middle of its output), drawn with its workspace, under the panel.
    fn start_minimize_flight(&mut self, window: &Window) {
        let Some((output, id)) = self
            .niri
            .layout
            .windows()
            .find(|(_, m)| &m.window == window)
            .and_then(|(mon, m)| Some((mon?.output().clone(), m.id().get())))
        else {
            return;
        };
        let to = target(id, &output.name());
        self.store_unmap_snapshot(window, Some(&output));
        self.backend.with_primary_renderer(|renderer| {
            self.niri
                .layout
                .start_minimize_animation_for_window(renderer, window, to);
        });
    }

    /// Native style: the minimized window keeps drawing now and then for `AWAKE`, then it is
    /// Suspended (unless it was brought back or minimized again meanwhile).
    fn keep_minimized_awake(&mut self, window: &Window) {
        let until = crate::utils::get_monotonic_time() + AWAKE;
        let mut id = None;
        self.niri.layout.with_windows_mut(|mapped, _| {
            if &mapped.window == window {
                mapped.set_awake_until(Some(until));
                id = Some(mapped.id().get());
            }
        });
        let Some(id) = id else {
            return;
        };
        self.niri
            .event_loop
            .insert_source(Timer::from_duration(AWAKE), move |_, _, state| {
                let now = crate::utils::get_monotonic_time();
                state.niri.layout.with_windows_mut(|mapped, _| {
                    if mapped.id().get() == id && mapped.awake_ends(now) {
                        mapped.send_pending_configure();
                    }
                });
                TimeoutAction::Drop
            })
            .unwrap();
    }
}

impl State {
    /// `snapshot-window`: the window as it looks now, saved to `path` in a thread.
    pub fn snapshot_window(&mut self, id: u64, path: PathBuf) {
        let Some((Some(mon), mapped)) =
            self.niri.layout.windows().find(|(_, m)| m.id().get() == id)
        else {
            return;
        };
        let output = mon.output().clone();
        let mut pixels = None;
        self.backend.with_primary_renderer(|renderer| {
            match render_window(renderer, &output, mapped) {
                Ok(x) => pixels = Some(x),
                Err(err) => warn!("error snapshotting a window: {err:?}"),
            }
        });
        let Some((w, h, pixels)) = pixels else {
            return;
        };
        thread::spawn(move || {
            let mut buf = vec![];
            let saved = write_png_rgba8(std::io::Cursor::new(&mut buf), w, h, &pixels)
                .map_err(anyhow::Error::from)
                .and_then(|()| {
                    if let Some(dir) = path.parent() {
                        std::fs::create_dir_all(dir)?;
                    }
                    // written next to it and moved over, so a reader never sees half a file
                    let tmp = path.with_extension("part");
                    std::fs::write(&tmp, &buf)?;
                    std::fs::rename(&tmp, &path)?;
                    Ok(())
                });
            if let Err(err) = saved {
                warn!("error saving a window snapshot: {err:?}");
            }
        });
    }
}

/// Where the shell keeps a window's picture for its switchers:
/// `$XDG_RUNTIME_DIR/angel-niri/preview/<id>.png` (angelOS's Alt+Tab asks SnapshotWindow there).
fn preview_path(id: u64) -> Option<PathBuf> {
    let dir = PathBuf::from(std::env::var_os("XDG_RUNTIME_DIR")?);
    Some(dir.join("angel-niri/preview").join(format!("{id}.png")))
}

/// The window as it looks on `output`, cut to its geometry: (width, height, RGBA pixels).
/// Rendered as for a screen capture, so windows blocked out from casts stay blocked out.
fn render_window(
    renderer: &mut GlesRenderer,
    output: &Output,
    mapped: &Mapped,
) -> anyhow::Result<(u32, u32, Vec<u8>)> {
    let scale = Scale::from(output.current_scale().fractional_scale());
    let mut elements = Vec::new();
    let ctx = RenderCtx {
        renderer,
        target: RenderTarget::ScreenCapture,
        xray: None,
    };
    mapped.render_normal(ctx, (0., 0.).into(), scale, 1., &mut |elem| {
        elements.push(elem)
    });
    let size = mapped.size().to_f64().to_physical_precise_round(scale);
    let pixels = render_to_vec(
        renderer,
        size,
        scale,
        Transform::Normal,
        Fourcc::Abgr8888,
        elements.iter(),
    )?;
    Ok((size.w as u32, size.h as u32, pixels))
}

fn snapshot_path(id: u64) -> PathBuf {
    let dir = std::env::var_os("XDG_RUNTIME_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(std::env::temp_dir);
    let stamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_millis());
    dir.join("niri-minimize").join(format!("{id}-{stamp}.png"))
}

static FADE: AtomicBool = AtomicBool::new(false);

/// `set-minimize-fade`: whether a minimized window plays the close animation.
pub fn set_fade(on: bool) {
    FADE.store(on, Ordering::Relaxed);
}

fn fade() -> bool {
    FADE.load(Ordering::Relaxed)
}

static ON_COPY: AtomicBool = AtomicBool::new(true);
static COPIED: Mutex<Option<Instant>> = Mutex::new(None);
/// How soon after a copy a program's own minimizing counts as "minimize on copy".
const AFTER_COPY: Duration = Duration::from_secs(1);

/// `set-minimize-on-copy`: whether a program may minimize itself right after it copies.
pub fn set_on_copy(on: bool) {
    ON_COPY.store(on, Ordering::Relaxed);
}

/// A new clipboard was set.
pub fn copied() {
    *COPIED.lock().unwrap() = Some(Instant::now());
}

impl State {
    /// Whether a program's own request to minimize `window` is followed: not when it is the
    /// focused one and the clipboard has just changed, with `set-minimize-on-copy --on false`.
    pub fn self_minimize_allowed(&self, window: &Window) -> bool {
        if ON_COPY.load(Ordering::Relaxed) {
            return true;
        }
        let focused = self
            .niri
            .layout
            .focus()
            .is_some_and(|m| &m.window == window);
        let just_copied = COPIED
            .lock()
            .unwrap()
            .is_some_and(|at| at.elapsed() < AFTER_COPY);
        !(focused && just_copied)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn r(x: f64, y: f64, w: f64, h: f64) -> Rectangle<f64, Logical> {
        Rectangle::new(Point::from((x, y)), Size::from((w, h)))
    }

    #[test]
    fn the_flight_keeps_the_shape_and_ends_in_the_button() {
        // 400×200 into a 48×40 button: 48×24 in its middle
        let end = fit(Size::from((400., 200.)), r(900., 1040., 48., 40.));
        assert_eq!(end, r(900., 1048., 48., 24.));
        let start = r(100., 100., 400., 200.);
        assert_eq!(lerp(start, end, 0.), start);
        assert_eq!(lerp(start, end, 1.), end);
        assert_eq!(lerp(start, end, 0.5), r(500., 574., 224., 112.));
        assert_eq!(flight_alpha(0.), 1.);
        assert_eq!(flight_alpha(1.), 0.);

        let home = bottom_middle(Size::from((1920., 1080.)));
        assert_eq!(home, r(936., 1032., 48., 48.));
    }

    #[test]
    fn targets_are_by_window_and_output() {
        set_targets(vec![MinimizeTarget {
            window_id: 7,
            output: String::from("DP-1"),
            x: 10,
            y: 1040,
            width: 48,
            height: 40,
        }]);
        assert_eq!(target(7, "DP-1"), Some(r(10., 1040., 48., 40.)));
        assert_eq!(target(7, "HDMI-A-1"), None);
        assert_eq!(target(8, "DP-1"), None);
        set_targets(Vec::new());
        assert_eq!(target(7, "DP-1"), None);
    }
}
