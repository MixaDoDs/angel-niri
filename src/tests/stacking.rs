use smithay::desktop::Window;
use smithay::reexports::wayland_protocols::xdg::decoration::zv1::client::zxdg_toplevel_decoration_v1::Mode;
use smithay::utils::Point;
use wayland_client::protocol::wl_surface::WlSurface;

use super::*;
use crate::layout::{ActivateWindow, LayoutElement as _};
use crate::tests::client::ClientId;

fn open(f: &mut Fixture, id: ClientId, w: u16, h: u16) -> Window {
    open_surface(f, id, w, h).0
}

fn open_surface(f: &mut Fixture, id: ClientId, w: u16, h: u16) -> (Window, WlSurface) {
    let before: Vec<_> = f
        .niri()
        .layout
        .windows()
        .map(|(_, m)| m.window.clone())
        .collect();
    let window = f.client(id).create_window();
    let surface = window.surface.clone();
    window.commit();
    f.roundtrip(id);
    let window = f.client(id).window(&surface);
    window.attach_new_buffer();
    window.set_size(w, h);
    window.ack_last_and_commit();
    f.double_roundtrip(id);
    let mut windows = f.niri().layout.windows().map(|(_, m)| m.window.clone());
    (windows.find(|win| !before.contains(win)).unwrap(), surface)
}

// the windows of the active workspace's columns, left to right
fn columns(f: &mut Fixture) -> Vec<Vec<Window>> {
    let ws = f.niri().layout.active_workspace().unwrap();
    ws.scrolling()
        .columns()
        .map(|col| col.stacking_record().0)
        .collect()
}

fn floating(f: &mut Fixture) -> Vec<Window> {
    let ws = f.niri().layout.active_workspace().unwrap();
    ws.floating()
        .tiles()
        .map(|tile| tile.window().window.clone())
        .collect()
}

fn set_stacking(f: &mut Fixture, id: ClientId, on: bool) {
    f.niri().layout.set_stacking(on, true);
    f.double_roundtrip(id);
}

// on, the columns float where they are on screen; off, they come back in the same order
#[test]
fn stacking_floats_columns_and_puts_them_back() {
    let mut f = Fixture::new();
    f.add_output(1, (1920, 1080));
    let id = f.add_client();
    let a = open(&mut f, id, 100, 100);
    let b = open(&mut f, id, 100, 100);
    let c = open(&mut f, id, 100, 100);
    let before = columns(&mut f);
    assert_eq!(before, [vec![a], vec![b], vec![c.clone()]]);

    // the places once settled: the windows hop as the mode switches (Tile::hop)
    f.niri_complete_animations();
    let ws = f.niri().layout.active_workspace().unwrap();
    let on_screen: Vec<_> = ws
        .tiles_with_render_positions()
        .filter(|(_, _, visible)| *visible)
        .map(|(tile, pos, _)| (tile.window().window.clone(), pos))
        .collect();

    set_stacking(&mut f, id, true);
    assert!(columns(&mut f).is_empty(), "columns left");
    assert_eq!(floating(&mut f).len(), 3);
    assert_eq!(floating(&mut f)[0], c, "the active window is not on top");
    f.niri_complete_animations();
    let ws = f.niri().layout.active_workspace().unwrap();
    for (tile, pos) in ws.floating().tiles_with_render_positions() {
        if let Some((_, was)) = on_screen.iter().find(|(id, _)| *id == tile.window().window) {
            assert_eq!(pos, *was, "a visible window moved");
        }
    }

    set_stacking(&mut f, id, false);
    assert_eq!(columns(&mut f), before);
    assert!(floating(&mut f).is_empty());
}

// columns scrolled off screen come in whole, each in its own place, not stuck at the edge
#[test]
fn stacking_scrolled_away_columns_cascade() {
    let mut f = Fixture::new();
    f.add_output(1, (1920, 1080));
    let id = f.add_client();
    for _ in 0..5 {
        open(&mut f, id, 900, 500);
    }
    f.niri_complete_animations();
    let ws = f.niri().layout.active_workspace().unwrap();
    let off_screen = ws
        .scrolling()
        .tiles_with_render_positions()
        .filter(|(tile, pos, _)| pos.x + tile.tile_size().w <= 0. || pos.x >= 1920.)
        .count();
    assert!(off_screen >= 2, "nothing scrolled away");

    set_stacking(&mut f, id, true);
    f.niri_complete_animations();
    let ws = f.niri().layout.active_workspace().unwrap();
    let mut seen = Vec::new();
    for (tile, pos) in ws.floating().tiles_with_render_positions() {
        assert!(!seen.contains(&pos), "two windows at {pos:?}");
        seen.push(pos);
        let right = pos.x + tile.tile_size().w;
        assert!(
            pos.x >= 0. && right <= 1920.,
            "a window half off screen at {pos:?}"
        );
    }
}

// a window opened while stacking floats, and joins the columns at the end; one that floated
// before stays floating
#[test]
fn stacking_new_windows_join_at_the_end() {
    let mut f = Fixture::new();
    f.add_output(1, (1920, 1080));
    let id = f.add_client();
    let a = open(&mut f, id, 100, 100);
    let b = open(&mut f, id, 100, 100);
    f.niri().layout.toggle_window_floating(Some(&b));
    f.niri().layout.focus_tiling();

    set_stacking(&mut f, id, true);
    let c = open(&mut f, id, 300, 200);
    let d = open(&mut f, id, 300, 200);
    assert!(columns(&mut f).is_empty());
    let ws = f.niri().layout.active_workspace().unwrap();
    let pos = |id: &Window| {
        ws.floating()
            .tiles_with_render_positions()
            .find(|(tile, _)| tile.window().window == *id)
            .unwrap()
            .1
    };
    let step = pos(&d) - pos(&c);
    assert_eq!(
        (step.x, step.y),
        (crate::stacking::CASCADE, crate::stacking::CASCADE),
        "no step between new windows"
    );

    set_stacking(&mut f, id, false);
    assert_eq!(columns(&mut f), [vec![a], vec![c], vec![d]]);
    assert_eq!(floating(&mut f), [b]);
}

// maximized while stacking (the client asks), a window fills the working area above the others
// and stays floating; asked again (its client never hears it is maximized), it gets its place
// back
#[test]
fn stacking_maximize_stays_floating() {
    let mut f = Fixture::new();
    f.add_output(1, (1920, 1080));
    let id = f.add_client();
    set_stacking(&mut f, id, true);
    let window = f.client(id).create_window();
    let surface = window.surface.clone();
    window.commit();
    f.roundtrip(id);
    let window = f.client(id).window(&surface);
    window.attach_new_buffer();
    window.set_size(300, 200);
    window.ack_last_and_commit();
    f.double_roundtrip(id);
    let pos = |f: &mut Fixture| {
        let ws = f.niri().layout.active_workspace().unwrap();
        let (tile, pos) = ws.floating().tiles_with_offsets().next().unwrap();
        (pos, ws.floating().snap(&tile.window().window))
    };
    let before = pos(&mut f);
    let _ = f.client(id).window(&surface).format_recent_configures();

    f.client(id).window(&surface).set_maximized();
    f.double_roundtrip(id);
    let window = f.client(id).window(&surface);
    let configures = window.format_recent_configures();
    assert!(configures.contains("size: 1920 × 1080"), "{configures}");
    window.set_size(1920, 1080);
    window.ack_last_and_commit();
    f.double_roundtrip(id);
    let (at, snap) = pos(&mut f);
    assert_eq!((at.x, at.y), (0., 0.));
    assert_eq!(snap, Some(crate::stacking::Snap::Maximized));
    assert!(columns(&mut f).is_empty(), "maximized into the columns");

    f.client(id).window(&surface).set_maximized();
    f.double_roundtrip(id);
    let configures = f.client(id).window(&surface).format_recent_configures();
    assert!(configures.contains("size: 300 × 200"), "{configures}");
    assert_eq!(pos(&mut f), before);
}

// maximized, minimized and brought back, a window is still maximized and still knows the place
// and size to go back to (it used to come back with nothing to go back to)
#[test]
fn stacking_minimize_keeps_the_size_from_before_maximize() {
    let mut f = Fixture::new();
    f.add_output(1, (1920, 1080));
    let id = f.add_client();
    set_stacking(&mut f, id, true);
    let (win, surface) = open_surface(&mut f, id, 300, 200);
    let pos = |f: &mut Fixture| {
        let ws = f.niri().layout.active_workspace().unwrap();
        let (tile, pos) = ws.floating().tiles_with_offsets().next().unwrap();
        (pos, ws.floating().snap(&tile.window().window))
    };
    let before = pos(&mut f);

    f.client(id).window(&surface).set_maximized();
    f.double_roundtrip(id);
    let window = f.client(id).window(&surface);
    window.set_size(1920, 1080);
    window.ack_last_and_commit();
    f.double_roundtrip(id);
    assert_eq!(pos(&mut f).1, Some(crate::stacking::Snap::Maximized));

    assert!(f.niri().layout.minimize_window(&win));
    f.double_roundtrip(id);
    assert!(f.niri().layout.unminimize_window(&win, true, None));
    f.double_roundtrip(id);
    let window = f.client(id).window(&surface);
    window.set_size(1920, 1080);
    window.ack_last_and_commit();
    f.double_roundtrip(id);
    assert_eq!(pos(&mut f).1, Some(crate::stacking::Snap::Maximized));
    let _ = f.client(id).window(&surface).format_recent_configures();

    f.client(id).window(&surface).set_maximized();
    f.double_roundtrip(id);
    let configures = f.client(id).window(&surface).format_recent_configures();
    assert!(configures.contains("size: 300 × 200"), "{configures}");
    assert_eq!(pos(&mut f), before);
}

// DaVinci Resolve asks to open fullscreen and frameless: while stacking it opens maximized under
// niri's title bar instead
#[test]
fn stacking_opens_resolve_maximized_with_a_title() {
    let mut f = Fixture::new();
    f.add_output(1, (1920, 1080));
    let id = f.add_client();
    set_stacking(&mut f, id, true);
    let window = f.client(id).create_window();
    let surface = window.surface.clone();
    window.set_app_id("resolve");
    window.set_fullscreen(None);
    window.commit();
    f.roundtrip(id);
    let window = f.client(id).window(&surface);
    let configures = window.format_recent_configures();
    assert!(!configures.contains("Fullscreen"), "{configures}");
    window.attach_new_buffer();
    window.set_size(1920, 1048);
    window.ack_last_and_commit();
    f.double_roundtrip(id);

    let ws = f.niri().layout.active_workspace().unwrap();
    let tile = ws.floating().tiles().next().expect("not floating");
    assert_eq!(
        ws.floating().snap(&tile.window().window),
        Some(crate::stacking::Snap::Maximized)
    );
    assert!(
        !tile.window().pending_sizing_mode().is_fullscreen(),
        "fullscreen"
    );
}

// dragged to the left edge, a window snaps to the left half; dragged off it, it gets its size
// back
#[test]
fn stacking_drag_to_edge_snaps() {
    let mut f = Fixture::new();
    f.add_output(1, (1920, 1080));
    let id = f.add_client();
    set_stacking(&mut f, id, true);
    let (a, surface) = open_surface(&mut f, id, 300, 200);
    let output = f.niri_output(1);
    let snap = |f: &mut Fixture| {
        let ws = f.niri().layout.active_workspace().unwrap();
        let (tile, pos) = ws.floating().tiles_with_offsets().next().unwrap();
        (
            ws.floating().snap(&tile.window().window),
            pos,
            tile.window().requested_size(),
        )
    };

    let layout = &mut f.niri().layout;
    layout.interactive_move_begin(a.clone(), &output, Point::from((960., 540.)));
    // the first motion starts the move, the next ones move it
    layout.interactive_move_update(
        &a,
        Point::from((-950., 0.)),
        output.clone(),
        (10., 540.).into(),
    );
    layout.interactive_move_update(
        &a,
        Point::from((-8., 0.)),
        output.clone(),
        (2., 540.).into(),
    );
    layout.interactive_move_end(&a);
    f.double_roundtrip(id);
    let (at, pos, size) = snap(&mut f);
    assert_eq!(at, Some(crate::stacking::Snap::Left));
    assert_eq!((pos.x, pos.y), (0., 0.));
    assert_eq!(size.map(|s| (s.w, s.h)), Some((960, 1080)));
    let window = f.client(id).window(&surface);
    window.set_size(960, 1080);
    window.ack_last_and_commit();
    f.double_roundtrip(id);

    let layout = &mut f.niri().layout;
    layout.interactive_move_begin(a.clone(), &output, Point::from((100., 100.)));
    layout.interactive_move_update(
        &a,
        Point::from((600., 300.)),
        output.clone(),
        (700., 400.).into(),
    );
    layout.interactive_move_update(&a, Point::from((100., 0.)), output, (800., 400.).into());
    layout.interactive_move_end(&a);
    f.double_roundtrip(id);
    let (at, _, size) = snap(&mut f);
    assert_eq!(at, None);
    assert_eq!(size.map(|s| (s.w, s.h)), Some((300, 200)));
}

// a window minimized from its column before stacking comes back into that column after it
#[test]
fn stacking_keeps_the_column_of_a_minimized_window() {
    let mut f = Fixture::new();
    f.add_output(1, (1920, 1080));
    let id = f.add_client();
    let a = open(&mut f, id, 100, 100);
    let b = open(&mut f, id, 100, 100);
    let c = open(&mut f, id, 100, 100);
    assert!(f.niri().layout.minimize_window(&a));

    set_stacking(&mut f, id, true);
    set_stacking(&mut f, id, false);
    assert!(f.niri().layout.unminimize_window(&a, false, None));
    f.double_roundtrip(id);
    assert_eq!(columns(&mut f), [vec![a], vec![b], vec![c]]);
}

#[test]
fn window_capture_follows_minimized_window_when_its_output_disappears() {
    let mut f = Fixture::new();
    f.add_output(1, (1920, 1080));
    f.add_output(2, (1280, 720));
    let client = f.add_client();
    let window = open(&mut f, client, 100, 100);
    let (output, mapped) = f
        .niri()
        .layout
        .windows()
        .find(|(_, m)| m.window == window)
        .unwrap();
    let output = output.unwrap().output().clone();
    let id = mapped.id();

    assert!(f.niri().layout.minimize_window(&window));
    let (_, capture_output) = f.niri().find_capture_window_by_id(id).unwrap();
    assert_eq!(capture_output, Some(&output));
    assert!(f.niri().find_mapped_output_by_id(id).is_none());

    f.niri().remove_output(&output);
    let (mapped, capture_output) = f.niri().find_capture_window_by_id(id).unwrap();
    assert!(mapped.is_minimized());
    assert_ne!(capture_output.unwrap(), &output);
}

// in Desktop a window going full screen gets a workspace of its own right after its own, the view
// along; back from full screen it floats on its old workspace again and the other one goes
#[test]
fn stacking_fullscreen_gets_its_own_workspace() {
    let mut f = Fixture::new();
    f.add_output(1, (1920, 1080));
    let id = f.add_client();
    set_stacking(&mut f, id, true);
    let _a = open(&mut f, id, 300, 200);
    let b = open(&mut f, id, 300, 200);
    let ws_of = |f: &mut Fixture, win: &Window| {
        let layout = &f.niri().layout;
        let active = layout.monitors().next().unwrap().active_workspace_idx();
        let all: Vec<_> = layout
            .workspaces()
            .map(|(_, idx, ws)| (idx, ws.has_window(win)))
            .collect();
        let idx = all.iter().find(|(_, has)| *has).map(|(idx, _)| *idx);
        (idx, active, all.len())
    };
    assert_eq!(ws_of(&mut f, &b), (Some(0), 0, 2));

    f.niri().layout.set_fullscreen(&b, true);
    f.double_roundtrip(id);
    assert_eq!(
        ws_of(&mut f, &b),
        (Some(1), 1, 3),
        "not on a workspace of its own"
    );

    f.niri().layout.set_fullscreen(&b, false);
    f.double_roundtrip(id);
    let (idx, active, _) = ws_of(&mut f, &b);
    assert_eq!((idx, active), (Some(0), 0), "not back where it was");
    assert_eq!(floating(&mut f).len(), 2, "not floating again");
}

#[test]
fn stacking_maximize_during_fullscreen_restores_to_floating() {
    check_stacking_maximize_during_fullscreen((300, 200));
}

#[test]
fn stacking_maximize_during_fullscreen_remembers_output_sized_window() {
    check_stacking_maximize_during_fullscreen((1920, 1080));
}

fn check_stacking_maximize_during_fullscreen(original_size: (u16, u16)) {
    let config = niri_config::Config {
        prefer_no_csd: true,
        ..Default::default()
    };
    let mut f = Fixture::with_config(config);
    f.add_output(1, (1920, 1080));
    let id = f.add_client();
    set_stacking(&mut f, id, true);
    let _other = open(&mut f, id, 300, 200);
    let manager = f.client(id).state.decoration_manager.clone().unwrap();
    let client = f.client(id).create_window();
    let decoration = manager.get_toplevel_decoration(&client.xdg_toplevel, &client.qh, ());
    decoration.set_mode(Mode::ServerSide);
    let surface = client.surface.clone();
    client.commit();
    f.roundtrip(id);
    let client = f.client(id).window(&surface);
    client.attach_new_buffer();
    client.set_size(original_size.0, original_size.1);
    client.ack_last_and_commit();
    f.double_roundtrip(id);

    let window = floating(&mut f)[0].clone();
    let original_workspace = f.niri().layout.active_workspace().unwrap().id();
    let title_height = crate::stacking_title::title_height() as u16;

    f.client(id).window(&surface).set_fullscreen(None);
    f.double_roundtrip(id);
    let client = f.client(id).window(&surface);
    client.set_size(1920, 1080);
    client.ack_last_and_commit();
    f.double_roundtrip(id);

    f.client(id).window(&surface).set_maximized();
    f.double_roundtrip(id);
    assert!(columns(&mut f)
        .iter()
        .any(|column| column.contains(&window)));

    f.client(id).window(&surface).format_recent_configures();
    f.client(id).window(&surface).unset_fullscreen();
    f.double_roundtrip(id);
    assert!(floating(&mut f).contains(&window));
    let ws = f.niri().layout.active_workspace().unwrap();
    assert_eq!(ws.id(), original_workspace);
    assert_eq!(
        ws.floating().snap(&window),
        Some(crate::stacking::Snap::Maximized)
    );

    let height = 1080 - title_height;
    let client = f.client(id).window(&surface);
    let configure = client.recent_configures().last().unwrap();
    assert_eq!(configure.size, (1920, i32::from(height)));
    client.set_size(1920, height);
    client.ack_last_and_commit();
    f.double_roundtrip(id);
    f.niri_complete_animations();

    let ws = f.niri().layout.active_workspace().unwrap();
    let (tile, pos) = ws.floating().tiles_with_offsets().next().unwrap();
    assert!(tile.is_titled());
    assert_eq!((pos.x, pos.y), (0., 0.));
    assert_eq!(tile.tile_size().h, 1080.);
    assert_eq!(
        tile.frame_part(Point::from((960., 12.))),
        Some(crate::stacking_title::FramePart::Title)
    );

    f.client(id).window(&surface).unset_maximized();
    f.double_roundtrip(id);
    let client = f.client(id).window(&surface);
    assert_eq!(
        client.recent_configures().last().unwrap().size,
        (i32::from(original_size.0), i32::from(original_size.1))
    );
}

#[test]
fn stacking_windowed_fullscreen_keeps_maximized_size() {
    let mut f = Fixture::new();
    f.add_output(1, (1920, 1080));
    let id = f.add_client();
    set_stacking(&mut f, id, true);
    let (window, surface) = open_surface(&mut f, id, 300, 200);

    f.niri().layout.set_fullscreen(&window, true);
    f.niri().layout.set_maximized(&window, true);
    f.niri().layout.set_windowed_fullscreen(&window, true);
    f.double_roundtrip(id);

    assert_eq!(columns(&mut f), [vec![window]]);
    let client = f.client(id).window(&surface);
    assert_eq!(
        client.recent_configures().last().unwrap().size,
        (1920, 1080)
    );
}

// on and off, the windows of the second workspace stay there and the monitor stays on it, as
// Windows keeps its desktops
// on, each monitor's windows gather onto its first workspace, in sight, none onto another
// monitor (the owner, 26.10); off, they go back to their workspaces and columns
#[test]
fn stacking_gathers_desks_onto_the_first() {
    let mut f = Fixture::new();
    f.add_output(1, (1920, 1080));
    f.add_output(2, (1920, 1080));
    let id = f.add_client();
    f.niri_focus_output(1);
    let a = open(&mut f, id, 100, 100);
    let b = open(&mut f, id, 100, 100);
    let c = open(&mut f, id, 100, 100);
    for win in [&b, &c] {
        f.niri()
            .layout
            .move_to_workspace(Some(win), 1, ActivateWindow::No);
    }
    f.niri_focus_output(2);
    let d = open(&mut f, id, 100, 100);
    f.niri()
        .layout
        .move_to_workspace(Some(&d), 1, ActivateWindow::No);
    f.niri().layout.switch_workspace(1);
    f.double_roundtrip(id);
    let out = [f.niri_output(1).name(), f.niri_output(2).name()];

    let on = |f: &mut Fixture, win: &Window| {
        let layout = &f.niri().layout;
        let (mon, idx, _) = (layout.workspaces())
            .find(|(_, _, ws)| ws.has_window(win))
            .unwrap();
        let mon = mon.unwrap();
        let n = out.iter().position(|o| o == mon.output_name()).unwrap() + 1;
        (
            n,
            idx,
            mon.active_workspace_idx(),
            f.niri().layout.is_minimized(win),
        )
    };

    set_stacking(&mut f, id, true);
    f.niri_complete_animations();
    f.double_roundtrip(id);
    assert_eq!(on(&mut f, &a), (1, 0, 0, false));
    assert_eq!(on(&mut f, &b), (1, 0, 0, false), "not gathered");
    assert_eq!(on(&mut f, &c), (1, 0, 0, false), "not gathered");
    assert_eq!(
        on(&mut f, &d),
        (2, 0, 0, false),
        "not gathered on its own monitor"
    );
    let desks: Vec<_> = (f.niri().layout.monitors())
        .map(|mon| mon.last_reachable_workspace())
        .collect();
    assert_eq!(desks, [0, 0], "the emptied desks stayed");

    set_stacking(&mut f, id, false);
    assert_eq!(on(&mut f, &a), (1, 0, 0, false));
    assert_eq!(on(&mut f, &b), (1, 1, 0, false), "not back on its desk");
    assert_eq!(on(&mut f, &d), (2, 1, 0, false), "not back on its desk");
    let layout = &f.niri().layout;
    let ws = (layout.workspaces())
        .find(|(_, _, ws)| ws.has_window(&b))
        .unwrap()
        .2;
    let columns: Vec<_> = (ws.scrolling().columns())
        .map(|col| col.stacking_record().0)
        .collect();
    assert_eq!(
        columns,
        [vec![b], vec![c]],
        "the columns came back out of order"
    );
}

// in Desktop the empty workspace at the end is out of reach and hidden; "+" opens it, with a
// window too; back in the Strip every desk keeps its number
#[test]
fn stacking_desks_come_from_plus() {
    let mut f = Fixture::new();
    f.add_output(1, (1920, 1080));
    let id = f.add_client();
    let a = open(&mut f, id, 100, 100);
    let b = open(&mut f, id, 100, 100);
    let d = open(&mut f, id, 100, 100);
    f.niri()
        .layout
        .move_to_workspace(Some(&b), 1, ActivateWindow::No);
    f.double_roundtrip(id);

    set_stacking(&mut f, id, true);
    let active = |f: &mut Fixture| {
        let mon = f.niri().layout.monitors().next().unwrap();
        (mon.active_workspace_idx(), mon.last_reachable_workspace())
    };
    // b came onto the first desk with the rest: one desk, the spare one out of reach
    f.niri_complete_animations();
    f.double_roundtrip(id);
    assert_eq!(active(&mut f), (0, 0), "the spare workspace is reachable");
    f.niri().layout.switch_workspace(2);
    f.niri()
        .layout
        .move_to_workspace(Some(&d), 2, ActivateWindow::No);
    assert_eq!(
        active(&mut f),
        (0, 0),
        "switched or moved onto the spare one"
    );

    f.niri().layout.open_spare_workspace(None, Some(&d));
    f.double_roundtrip(id);
    assert_eq!(
        active(&mut f),
        (1, 1),
        "\"+\" didn't take the window to a new desk"
    );

    set_stacking(&mut f, id, false);
    let layout = &f.niri().layout;
    let on = |win: &Window| {
        (layout.workspaces())
            .find(|(_, _, ws)| ws.has_window(win))
            .map(|(_, idx, _)| idx)
    };
    assert_eq!(
        (on(&a), on(&b), on(&d)),
        (Some(0), Some(1), Some(2)),
        "the desks are out of order"
    );
}

// with the throw on, the gathered windows fly in (the one from desk 3 hits the top), and ending
// stacking waits for them to fly off the bottom before they go back
#[test]
fn stacking_throws_the_gathered_windows() {
    crate::desk_throw::set(true);
    let mut f = Fixture::new();
    f.add_output(1, (1920, 1080));
    let id = f.add_client();
    let a = open(&mut f, id, 100, 100);
    let b = open(&mut f, id, 100, 100);
    let c = open(&mut f, id, 100, 100);
    f.niri()
        .layout
        .move_to_workspace(Some(&b), 1, ActivateWindow::No);
    f.niri()
        .layout
        .move_to_workspace(Some(&c), 2, ActivateWindow::No);
    f.double_roundtrip(id);

    let flying = |f: &mut Fixture| -> Vec<Window> {
        let ws = f.niri().layout.active_workspace().unwrap();
        ws.tiles()
            .filter(|tile| tile.fly().is_some())
            .map(|tile| tile.window().window.clone())
            .collect()
    };

    set_stacking(&mut f, id, true);
    let fly = flying(&mut f);
    assert!(fly.len() == 2 && fly.contains(&b) && fly.contains(&c));
    let throws = std::mem::take(&mut f.niri().layout.desk_throws);
    let launch: Vec<_> = throws.iter().filter(|t| t.launch).collect();
    assert_eq!(launch.len(), 2, "every one sets off");
    assert!(
        launch.iter().all(|t| !t.bottom && t.pos[1] < 1.),
        "into the top first"
    );
    let hardest = |far: bool| {
        (throws.iter().filter(|t| t.far == far && !t.slide))
            .map(|t| t.power)
            .fold(0., f64::max)
    };
    assert!(hardest(true) > hardest(false), "the far one hits harder");
    // they stay where they stopped, on the screen
    let before: Vec<_> = (f.niri().layout.active_workspace().unwrap().tiles())
        .map(|t| t.window().id().clone())
        .collect();
    f.niri_complete_animations();
    assert!(flying(&mut f).is_empty());
    let ws = f.niri().layout.active_workspace().unwrap();
    for (tile, pos, _) in ws.tiles_with_render_positions() {
        let size = tile.tile_size();
        assert!(pos.x >= -0.5 && pos.y >= -0.5, "{pos:?}");
        assert!(
            pos.x + size.w <= 1920.5 && pos.y + size.h <= 1080.5,
            "{pos:?}"
        );
    }
    assert_eq!(before.len(), 3);

    let (wait, n) = f.niri().layout.throw_out().unwrap();
    assert!(wait <= std::time::Duration::from_millis(1500));
    assert!(crate::stacking::on(), "ended before they flew off");
    assert_eq!(flying(&mut f).len(), 2);
    let throws = std::mem::take(&mut f.niri().layout.desk_throws);
    assert!(
        throws.len() == 2 && throws.iter().all(|t| t.bottom),
        "leaving they drop, breaking nothing"
    );
    assert!(f.niri().layout.throw_out_pending(n));

    set_stacking(&mut f, id, false);
    assert!(!f.niri().layout.throw_out_pending(n));
    assert!(flying(&mut f).is_empty(), "still flying on their desks");
    let ws = f.niri().layout.active_workspace().unwrap();
    assert!(ws.has_window(&a) && !ws.has_window(&b) && !ws.has_window(&c));
    crate::desk_throw::set(false);
}

// with the throw on, the gathered windows come up from below one at a time: until its turn each
// waits out of sight under the screen, and each sets off and hits the top a pause after the one
// before, the pauses growing 0.3, 0.6, 1 s (a slow one doesn't land with a fast one)
#[test]
fn stacking_throws_one_window_at_a_time() {
    crate::desk_throw::set(true);
    let mut f = Fixture::new();
    f.add_output(1, (1920, 1080));
    let id = f.add_client();
    let _a = open(&mut f, id, 100, 100);
    let mut thrown = Vec::new();
    let mut surfaces = Vec::new();
    for desk in [1, 1, 2, 3] {
        let (win, surface) = open_surface(&mut f, id, 300, 200);
        surfaces.push(surface);
        f.niri()
            .layout
            .move_to_workspace(Some(&win), desk, ActivateWindow::No);
        thrown.push(win);
    }
    f.double_roundtrip(id);

    let set_time = |f: &mut Fixture, ms: u64| {
        let niri = f.niri();
        let now = niri.clock.now();
        niri.clock.set_unadjusted(now);
        let _ = niri.clock.now();
        niri.clock.set_unadjusted(std::time::Duration::ZERO);
        niri.clock.set_rate(1.0);
        let _ = niri.clock.now();
        niri.clock
            .set_unadjusted(std::time::Duration::from_millis(ms));
        let _ = niri.clock.now();
        niri.clock.set_rate(0.0);
    };
    let in_sight = |f: &mut Fixture| -> usize {
        let ws = f.niri().layout.active_workspace().unwrap();
        ws.tiles_with_render_positions()
            .filter(|(tile, _, _)| thrown.contains(&tile.window().window))
            .filter(|(tile, pos, _)| pos.y < 1080. && pos.y + tile.tile_size().h > 0.)
            .count()
    };

    set_time(&mut f, 0);
    set_stacking(&mut f, id, true);
    set_time(&mut f, 0);
    assert_eq!(in_sight(&mut f), 0, "all wait below at first");
    let throws = std::mem::take(&mut f.niri().layout.desk_throws);
    let mut offs: Vec<u64> = throws.iter().map(|t| t.off_ms).collect();
    offs.sort();
    offs.dedup();
    let hits: Vec<u64> = (throws.iter().filter(|t| t.launch))
        .map(|t| t.in_ms)
        .collect();
    assert_eq!(offs.len(), 4, "{offs:?}");
    assert_eq!(hits.len(), 4, "{hits:?}");
    let mut hits_sorted = hits.clone();
    hits_sorted.sort();
    // the pauses grow: 0.3, 0.6, 1 s
    for (i, w) in offs.windows(2).enumerate() {
        let gap = [300, 600, 1000][i];
        assert!(w[1] >= w[0] + gap - 1, "{offs:?}");
        let h = &hits_sorted[i..i + 2];
        assert!(h[1] >= h[0] + gap - 1, "{hits:?}");
    }
    // one more in sight at each one's turn
    for (k, off) in offs.iter().enumerate() {
        set_time(&mut f, off + 40);
        assert_eq!(in_sight(&mut f), k + 1, "{k} at {off}");
    }
    // crushed for real at each hit: the window is asked to be squashed (lower, wider) and then
    // its own size again, every client acking and committing as it goes
    let mut sizes: Vec<Vec<(i32, i32)>> = vec![Vec::new(); surfaces.len()];
    let step = |f: &mut Fixture, sizes: &mut Vec<Vec<(i32, i32)>>, ms: u64| {
        set_time(f, ms);
        f.niri().advance_animations();
        f.niri().layout.refresh(true);
        f.double_roundtrip(id);
        for (k, surface) in surfaces.iter().enumerate() {
            let win = f.client(id).window(surface);
            let new: Vec<_> = win.recent_configures().map(|c| c.size).collect();
            if !new.is_empty() {
                win.ack_last_and_commit();
            }
            sizes[k].extend(new);
        }
        f.double_roundtrip(id);
    };
    for ms in (0..hits_sorted[3] + 3000).step_by(20) {
        step(&mut f, &mut sizes, ms);
    }
    for (k, sizes) in sizes.iter().enumerate() {
        let (w, h) = (300, 200);
        assert!(
            sizes.iter().any(|&(sw, sh)| sh < h && sw > w),
            "{k} never squashed {sizes:?}"
        );
        assert_eq!(*sizes.last().unwrap(), (w, h), "{k} not back {sizes:?}");
    }
    // spread about the screen to be handy: none on top of another, all on the screen
    let ws = f.niri().layout.active_workspace().unwrap();
    let rects: Vec<_> = (ws.tiles_with_render_positions())
        .filter(|(tile, _, _)| thrown.contains(&tile.window().window))
        .map(|(tile, pos, _)| (pos, tile.tile_size()))
        .collect();
    assert_eq!(rects.len(), 4);
    for (i, (a, sa)) in rects.iter().enumerate() {
        assert!(a.x >= -0.5 && a.y >= -0.5 && a.x + sa.w <= 1920.5 && a.y + sa.h <= 1080.5);
        for (b, sb) in &rects[i + 1..] {
            let w = (a.x + sa.w).min(b.x + sb.w) - a.x.max(b.x);
            let h = (a.y + sa.h).min(b.y + sb.h) - a.y.max(b.y);
            assert!(w <= 0.5 || h <= 0.5, "{rects:?}");
        }
    }
    crate::desk_throw::set(false);
}

// show-desktop: the windows part to the nearer side edge, a strip left in sight, no window has
// the keyboard; picking one brings them all back, and so does a window opened there
#[test]
fn desk_peek_parts_windows_and_brings_them_back() {
    let mut f = Fixture::new();
    f.add_output(1, (1920, 1080));
    let id = f.add_client();
    let a = open(&mut f, id, 400, 300);
    let b = open(&mut f, id, 400, 300);
    set_stacking(&mut f, id, true);
    f.niri_complete_animations();
    // one on each side
    use niri_ipc::PositionChange::SetFixed;
    let layout = &mut f.niri().layout;
    layout.move_floating_window(Some(&a), SetFixed(100.), SetFixed(300.), false);
    layout.move_floating_window(Some(&b), SetFixed(1300.), SetFixed(300.), false);
    f.niri_complete_animations();

    let places = |f: &mut Fixture| -> Vec<(Window, f64, f64)> {
        let ws = f.niri().layout.active_workspace().unwrap();
        ws.tiles_with_render_positions()
            .map(|(tile, pos, _)| (tile.window().window.clone(), pos.x, tile.tile_size().w))
            .collect()
    };
    let rest = places(&mut f);

    f.niri().layout.toggle_desk_peek(None, false);
    f.niri_complete_animations();
    f.niri_state().update_keyboard_focus();
    for (win, x, w) in places(&mut f) {
        if win == a {
            assert_eq!(x + w, crate::desk_peek::STRIP, "the left one");
        } else {
            assert_eq!(x, 1920. - crate::desk_peek::STRIP, "the right one");
        }
    }
    assert!(
        matches!(
            f.niri().keyboard_focus,
            crate::niri::KeyboardFocus::Layout { surface: None }
        ),
        "a parted window has the keyboard"
    );

    // picked (its strip clicked, the taskbar): all come back
    f.niri().layout.activate_window(&a);
    f.niri_complete_animations();
    let back = |f: &mut Fixture| {
        let now = places(f);
        for r in &rest {
            assert!(now.contains(r), "{r:?} not back: {now:?}");
        }
    };
    back(&mut f);

    // again, and a new window there brings them back too
    f.niri().layout.toggle_desk_peek(None, false);
    f.niri_complete_animations();
    assert!(!places(&mut f).contains(&rest[0]));
    let _c = open(&mut f, id, 200, 200);
    f.niri_complete_animations();
    back(&mut f);

    // a key that parted them let go at once (a tap) leaves them parted; held, it brings them back
    f.niri().layout.toggle_desk_peek(None, false);
    f.niri().layout.release_desk_peek(None);
    f.niri_complete_animations();
    assert!(
        !places(&mut f).contains(&rest[0]),
        "a tap brought them back"
    );
    f.niri().layout.toggle_desk_peek(None, false);
    f.niri_complete_animations();
    back(&mut f);
    f.niri().layout.toggle_desk_peek(None, false);
    let niri = f.niri();
    let now = niri.clock.now_unadjusted();
    niri.clock
        .set_unadjusted(now + std::time::Duration::from_millis(400));
    f.niri().layout.release_desk_peek(None);
    f.niri_complete_animations();
    back(&mut f);
}

// peek-window: the other windows on the output melt into ghosts, the peeked one stays whole;
// another workspace in front brings them back whole, and so does peeking at nothing
#[test]
fn window_peek_melts_the_others() {
    let mut f = Fixture::new();
    f.add_output(1, (1920, 1080));
    let id = f.add_client();
    let a = open(&mut f, id, 400, 300);
    let b = open(&mut f, id, 400, 300);
    let c = open(&mut f, id, 400, 300);
    f.niri_complete_animations();

    let ghosts = |f: &mut Fixture| -> Vec<(Window, f64)> {
        let ws = f.niri().layout.active_workspace().unwrap();
        ws.tiles()
            .map(|tile| (tile.window().window.clone(), tile.ghost()))
            .collect()
    };
    f.niri().layout.set_window_peek(Some(b.clone()));
    f.niri_complete_animations();
    for (win, ghost) in ghosts(&mut f) {
        assert_eq!(ghost, if win == b { 0. } else { 1. }, "{win:?}");
    }
    assert!(ghosts(&mut f).iter().any(|(w, _)| *w == a || *w == c));

    f.niri().layout.set_window_peek(None);
    f.niri_complete_animations();
    assert!(ghosts(&mut f).iter().all(|(_, g)| *g == 0.));

    // a column scrolled out of the view: nothing to see there, so nothing melts
    let d = open(&mut f, id, 1200, 300);
    let e = open(&mut f, id, 1200, 300);
    f.niri_complete_animations();
    let seen = |f: &mut Fixture, w: &Window| {
        let ws = f.niri().layout.active_workspace().unwrap();
        let view = smithay::utils::Rectangle::from_size(ws.view_size());
        ws.tiles_with_render_positions().any(|(tile, pos, _)| {
            tile.window().window == *w
                && view
                    .intersection(smithay::utils::Rectangle::new(pos, tile.tile_size()))
                    .is_some()
        })
    };
    let out = [&a, &b, &c, &d, &e]
        .into_iter()
        .find(|w| !seen(&mut f, w))
        .cloned();
    if let Some(out) = out {
        f.niri().layout.set_window_peek(Some(out));
        f.niri_complete_animations();
        assert!(ghosts(&mut f).iter().all(|(_, g)| *g == 0.));
        f.niri().layout.set_window_peek(None);
    } else {
        panic!("all columns in view; the test needs one out of it");
    }
}

// the Snap Layouts' parts: thirds across, halves one above the other, the halves and quarters
// as before; together they fill the area without a gap
#[test]
fn snap_zones_divide_the_area() {
    use smithay::utils::{Rectangle, Size};

    use crate::stacking::Snap::{self, *};
    let area = Rectangle::new(Point::from((0., 30.)), Size::from((1921., 1051.)));
    let r = |s: Snap| {
        let r = s.rect(area, 0.);
        (r.loc.x, r.loc.y, r.size.w, r.size.h)
    };
    assert_eq!(r(LeftThird), (0., 30., 640., 1051.));
    assert_eq!(r(MiddleThird), (640., 30., 641., 1051.));
    assert_eq!(r(RightThird), (1281., 30., 640., 1051.));
    assert_eq!(r(LeftTwoThirds), (0., 30., 1281., 1051.));
    assert_eq!(r(RightTwoThirds), (640., 30., 1281., 1051.));
    assert_eq!(r(Top), (0., 30., 1921., 526.));
    assert_eq!(r(Bottom), (0., 556., 1921., 525.));
    assert_eq!(r(Left), (0., 30., 961., 1051.));
    assert_eq!(r(Right), (961., 30., 960., 1051.));
    assert_eq!(r(BottomRight), (961., 556., 960., 525.));
    assert_eq!(r(Maximized), (0., 30., 1921., 1051.));
}

// snap-window: a window snaps to a part and is told to the shell (WindowSnapped) once, with
// the room the parts divide; back to its own place is told too
#[test]
fn snap_window_is_told_to_the_shell() {
    use crate::stacking::Snap;

    let mut f = Fixture::new();
    f.add_output(1, (1920, 1080));
    let id = f.add_client();
    let a = open(&mut f, id, 400, 300);
    set_stacking(&mut f, id, true);
    f.niri_complete_animations();
    f.niri().layout.snapped.clear();

    f.niri().layout.set_floating_snap(&a, Some(Snap::LeftThird));
    f.niri().layout.refresh(true);
    let told = std::mem::take(&mut f.niri().layout.snapped);
    assert_eq!(told.len(), 1, "{told:?}");
    let (win, _, snap, area) = &told[0];
    assert_eq!(*win, a);
    assert_eq!(*snap, Some(Snap::LeftThird));
    assert_eq!(area.size.w, 1920.);
    assert_eq!(
        f.niri().layout.floating_snap(&a),
        Some(Some(Snap::LeftThird))
    );

    // the same part again: nothing new to tell
    f.niri().layout.set_floating_snap(&a, Some(Snap::LeftThird));
    f.niri().layout.refresh(true);
    assert!(f.niri().layout.snapped.is_empty());

    f.niri().layout.set_floating_snap(&a, None);
    f.niri().layout.refresh(true);
    let told = std::mem::take(&mut f.niri().layout.snapped);
    assert_eq!(told.len(), 1);
    assert_eq!(told[0].2, None);
    set_stacking(&mut f, id, false);
}

// dragged near the top: the shell hears where the pointer is (its snap bar), that it went away,
// and where it was let go; a drag that never came near the top tells nothing
#[test]
fn drag_near_the_top_is_told_to_the_shell() {
    let mut f = Fixture::new();
    f.add_output(1, (1920, 1080));
    let id = f.add_client();
    let a = open(&mut f, id, 400, 300);
    set_stacking(&mut f, id, true);
    f.niri_complete_animations();
    let output = f.niri().layout.outputs().next().unwrap().clone();

    let layout = &mut f.niri().layout;
    layout.interactive_move_begin(a.clone(), &output, Point::from((960., 540.)));
    layout.interactive_move_update(
        &a,
        Point::from((0., -200.)),
        output.clone(),
        (960., 340.).into(),
    );
    assert!(layout.drag_top_news.is_none(), "far from the top");
    layout.interactive_move_update(
        &a,
        Point::from((0., -300.)),
        output.clone(),
        (960., 40.).into(),
    );
    assert_eq!(layout.drag_top_news.take(), Some(false));
    let (win, _, pos) = layout.drag_top.clone().unwrap();
    assert_eq!(win, a);
    assert_eq!(pos, Some(Point::from((960., 40.))));
    // a pixel: not news
    layout.interactive_move_update(
        &a,
        Point::from((1., 0.)),
        output.clone(),
        (961., 40.).into(),
    );
    assert!(layout.drag_top_news.is_none());
    // away and back
    layout.interactive_move_update(
        &a,
        Point::from((0., 200.)),
        output.clone(),
        (961., 240.).into(),
    );
    assert_eq!(layout.drag_top_news.take(), Some(false));
    assert_eq!(layout.drag_top.as_ref().unwrap().2, None);
    layout.interactive_move_update(
        &a,
        Point::from((0., -220.)),
        output.clone(),
        (961., 20.).into(),
    );
    assert_eq!(layout.drag_top_news.take(), Some(false));
    layout.interactive_move_end(&a);
    assert_eq!(layout.drag_top_news, Some(true));
    f.niri().refresh_layout();
    assert!(f.niri().layout.drag_top.is_none());
    set_stacking(&mut f, id, false);
}

// Snap groups: the edge two snapped windows share moves both (the one beside gives way by its
// own edge); a window of the group brought up brings the others up under it
#[test]
fn snap_group_shares_its_edge_and_comes_up_together() {
    use crate::stacking::Snap;

    let mut f = Fixture::new();
    f.add_output(1, (1920, 1080));
    let id = f.add_client();
    let (a, sa) = open_surface(&mut f, id, 400, 300);
    let (b, sb) = open_surface(&mut f, id, 400, 300);
    let c = open(&mut f, id, 400, 300);
    set_stacking(&mut f, id, true);
    f.niri_complete_animations();
    f.niri().layout.set_floating_snap(&a, Some(Snap::Left));
    f.niri().layout.set_floating_snap(&b, Some(Snap::Right));
    f.double_roundtrip(id);
    for surface in [&sa, &sb] {
        let window = f.client(id).window(surface);
        window.set_size(960, 1080);
        window.ack_last_and_commit();
    }
    f.double_roundtrip(id);
    let ws_sizes = |f: &mut Fixture| -> Vec<(Window, Option<(i32, i32)>)> {
        let ws = f.niri().layout.active_workspace().unwrap();
        ws.floating()
            .tiles()
            .map(|t| {
                let s = t.window().requested_size().map(|s| (s.w, s.h));
                (t.window().window.clone(), s)
            })
            .collect()
    };
    let asked = ws_sizes(&mut f);
    let size_of = |list: &[(Window, Option<(i32, i32)>)], w: &Window| {
        list.iter().find(|(win, _)| win == w).and_then(|(_, s)| *s)
    };
    assert_eq!(size_of(&asked, &a).map(|s| s.0), Some(960));
    assert_eq!(size_of(&asked, &b).map(|s| s.0), Some(960));

    // brought up: the other part comes too, c (not snapped) stays under them
    f.niri().layout.activate_window(&c);
    f.niri().layout.activate_window(&a);
    let order: Vec<Window> = {
        let ws = f.niri().layout.active_workspace().unwrap();
        ws.floating()
            .tiles()
            .map(|t| t.window().window.clone())
            .collect()
    };
    assert_eq!(order, vec![a.clone(), b.clone(), c.clone()]);

    // a's right edge dragged 100 px right: b gives way by its left edge
    let layout = &mut f.niri().layout;
    assert!(layout.interactive_resize_begin(a.clone(), crate::utils::ResizeEdge::RIGHT));
    layout.interactive_resize_update(&a, Point::from((100., 0.)));
    let asked = ws_sizes(&mut f);
    assert_eq!(size_of(&asked, &a).map(|s| s.0), Some(1060));
    assert_eq!(size_of(&asked, &b).map(|s| s.0), Some(860));
    // b's left edge follows as it takes that size: no gap, no overlap
    f.double_roundtrip(id);
    for (surface, w) in [(&sa, 1060), (&sb, 860)] {
        let window = f.client(id).window(surface);
        window.set_size(w, 1080);
        window.ack_last_and_commit();
    }
    f.double_roundtrip(id);
    f.niri().layout.interactive_resize_end(&a);
    let xs: Vec<(Window, f64)> = {
        let ws = f.niri().layout.active_workspace().unwrap();
        ws.floating()
            .tiles_with_offsets()
            .map(|(t, pos)| (t.window().window.clone(), pos.x))
            .collect()
    };
    let x_of = |w: &Window| xs.iter().find(|(win, _)| win == w).map(|(_, x)| *x);
    assert_eq!(x_of(&a), Some(0.));
    assert_eq!(x_of(&b), Some(1060.));
    set_stacking(&mut f, id, false);
}

// on top and sticky hold for a floating window in the scrolling layout too (the shell's mini
// island, 24.11); leaving stacking clears them only on the windows stacking floated
#[test]
fn on_top_and_sticky_outside_stacking() {
    let mut f = Fixture::new();
    f.add_output(1, (1920, 1080));
    let id = f.add_client();
    let tiled = open(&mut f, id, 100, 100);
    let island = open(&mut f, id, 100, 100);
    f.niri().layout.toggle_window_floating(None);
    f.double_roundtrip(id);
    let flags = |f: &mut Fixture, w: &Window| {
        let (_, m) = (f.niri().layout.windows())
            .find(|(_, m)| &m.window == w)
            .unwrap();
        (m.on_top(), m.sticky(), m.id().get())
    };
    let island_id = flags(&mut f, &island).2;
    let tiled_id = flags(&mut f, &tiled).2;

    f.niri_state()
        .set_window_flags(Some(island_id), Some(true), Some(true), Some(true));
    f.niri_state()
        .set_window_flags(Some(tiled_id), None, Some(true), Some(true));
    let (on_top, sticky, _) = flags(&mut f, &island);
    assert!(
        on_top && sticky,
        "a floating window outside stacking took no flags"
    );
    assert!(!flags(&mut f, &tiled).0, "a tiled window took on top");
    let shaded = (f.niri().layout.windows()).any(|(_, m)| m.window == island && m.shaded());
    assert!(!shaded, "shaded outside stacking");

    // sticky: it follows to the next workspace
    f.niri().layout.switch_workspace(1);
    f.niri().layout.refresh_sticky();
    assert!(floating(&mut f).contains(&island), "sticky stayed behind");
    f.niri().layout.switch_workspace(0);
    f.niri().layout.refresh_sticky();

    // a stacking round: the island keeps its flags, a window stacking floated loses them
    set_stacking(&mut f, id, true);
    f.niri_state()
        .set_window_flags(Some(tiled_id), None, Some(true), None);
    assert!(flags(&mut f, &tiled).0);
    f.niri_state().clear_window_flags();
    set_stacking(&mut f, id, false);
    assert!(
        flags(&mut f, &island).0 && flags(&mut f, &island).1,
        "the island lost its flags"
    );
    assert!(
        !flags(&mut f, &tiled).0,
        "a window back in its column stayed on top"
    );
}

// the shell's opacity goes over the rules' and back (the mini island, 24.11)
#[test]
fn window_opacity_over_rules() {
    use crate::layout::LayoutElement as _;
    let mut f = Fixture::new();
    f.add_output(1, (1920, 1080));
    let id = f.add_client();
    let w = open(&mut f, id, 100, 100);
    let opacity = |f: &mut Fixture| {
        (f.niri().layout.windows())
            .find(|(_, m)| m.window == w)
            .map(|(_, m)| (m.rules().opacity, m.id().get()))
            .unwrap()
    };
    let (before, wid) = opacity(&mut f);
    f.niri_state().set_window_opacity(Some(wid), Some(0.6));
    f.double_roundtrip(id);
    assert_eq!(opacity(&mut f).0, Some(0.6));
    f.niri_state().set_window_opacity(Some(wid), Some(1.));
    f.double_roundtrip(id);
    assert_eq!(opacity(&mut f).0, before);
}

// a handle of the shell's above a floating window (the island's ear) moves it with the pointer
// keeping its hold; near an edge it clings to it, a gap in (magnet.rs)
#[test]
fn handle_above_moves_and_edges_pull() {
    let mut f = Fixture::new();
    f.add_output(1, (1920, 1080));
    let id = f.add_client();
    let a = open(&mut f, id, 300, 200);
    f.niri().layout.toggle_window_floating(None);
    f.double_roundtrip(id);
    f.niri_complete_animations();
    let output = f.niri_output(1);
    let pos = |f: &mut Fixture| {
        let ws = f.niri().layout.active_workspace().unwrap();
        ws.floating().tiles_with_offsets().next().unwrap().1
    };
    let p0 = pos(&mut f);

    let layout = &mut f.niri().layout;
    layout.grab_above = true;
    let start = p0 + Point::from((50., -10.));
    let began = layout.interactive_move_begin(a.clone(), &output, start);
    assert!(began);
    let to = start + Point::from((101., 100.));
    layout.interactive_move_update(&a, Point::from((100., 100.)), output.clone(), to);
    f.niri_complete_animations();
    let layout = &mut f.niri().layout;
    layout.interactive_move_update(&a, Point::from((1., 0.)), output.clone(), to);
    layout.interactive_move_end(&a);
    f.double_roundtrip(id);
    f.niri_complete_animations();
    let p1 = pos(&mut f);
    assert_eq!(
        (p1.x - p0.x, p1.y - p0.y),
        (101., 100.),
        "it jumped to the pointer"
    );
    assert!(
        !f.niri().layout.grab_above,
        "the leave to hold above outlived its move"
    );

    // its left edge 10 px off the gap: against the gap
    let gaps = 16.; // niri's default
    let layout = &mut f.niri().layout;
    let start = p1 + Point::from((50., 50.));
    layout.interactive_move_begin(a.clone(), &output, start);
    let to = Point::from((gaps + 10. + 50., start.y));
    layout.interactive_move_update(&a, Point::from((-300., 0.)), output.clone(), to);
    f.niri_complete_animations();
    let layout = &mut f.niri().layout;
    layout.interactive_move_update(&a, Point::from((-1., 0.)), output.clone(), to);
    layout.interactive_move_end(&a);
    f.double_roundtrip(id);
    let p2 = pos(&mut f);
    assert_eq!((p2.x, p2.y), (gaps, p1.y), "no pull to the edge");
}

// Selecting an app must wake existing minimized windows and cover future app-id changes.
#[test]
fn background_apps_keep_minimized_windows_running() {
    use smithay::backend::input::InputTime;
    use smithay::reexports::wayland_protocols::xdg::shell::client::xdg_toplevel::State;

    let mut f = Fixture::new();
    f.add_output(1, (1280, 720));
    let id = f.add_client();
    let (win, surface) = open_surface(&mut f, id, 400, 300);
    f.client(id)
        .window(&surface)
        .set_app_id("org.example.Editor");
    f.client(id).window(&surface).commit();
    f.double_roundtrip(id);
    assert!(f.niri().layout.minimize_window(&win));
    f.double_roundtrip(id);
    assert!(f
        .client(id)
        .window(&surface)
        .pending_configure
        .states
        .contains(&State::Suspended));

    let set = |f: &mut Fixture, apps: &[&str]| {
        let action: niri_ipc::Action = serde_json::from_value(serde_json::json!({
            "SetBackgroundApps": {"apps": apps}
        }))
        .unwrap();
        f.niri_state()
            .do_action(action.into(), false, InputTime::now());
        f.double_roundtrip(id);
    };
    set(&mut f, &["org.example.Editor"]);
    assert!(!f
        .client(id)
        .window(&surface)
        .pending_configure
        .states
        .contains(&State::Suspended));
    assert_eq!(f.niri().send_throttle_frame_callbacks(), 30.);
    set(&mut f, &["org.example.Edit"]);
    assert!(f
        .client(id)
        .window(&surface)
        .pending_configure
        .states
        .contains(&State::Suspended));
    assert_eq!(f.niri().send_throttle_frame_callbacks(), 0.);
    set(&mut f, &["org.example.Future"]);
    f.client(id)
        .window(&surface)
        .set_app_id("org.example.Future");
    f.client(id).window(&surface).commit();
    f.double_roundtrip(id);
    assert!(!f
        .client(id)
        .window(&surface)
        .pending_configure
        .states
        .contains(&State::Suspended));
    set(&mut f, &[]);
    assert!(f
        .client(id)
        .window(&surface)
        .pending_configure
        .states
        .contains(&State::Suspended));
}

// The taskbar (an on-demand layer) was clicked, then the shell restores a minimized window the
// way services/Minimize.qml does: MoveWindowToWorkspace without focus, then FocusWindow. The
// window comes back activated, else an app that minimized itself stays asleep until clicked.
#[test]
fn focus_window_takes_keyboard_from_on_demand_layer() {
    use smithay::backend::input::InputTime;
    use smithay::desktop::layer_map_for_output;
    use smithay::reexports::wayland_protocols::xdg::shell::client::xdg_toplevel::State;
    use smithay::reexports::wayland_protocols_wlr::layer_shell::v1::client::zwlr_layer_shell_v1::Layer;
    use smithay::reexports::wayland_protocols_wlr::layer_shell::v1::client::zwlr_layer_surface_v1::{
        Anchor, KeyboardInteractivity,
    };

    use crate::tests::client::LayerConfigureProps;

    let mut f = Fixture::new();
    f.add_output(1, (1280, 720));
    let id = f.add_client();
    let (win, surface) = open_surface(&mut f, id, 400, 300);

    let bar = f.client(id).create_layer(None, Layer::Top, "bar");
    let bar_surface = bar.surface.clone();
    bar.set_configure_props(LayerConfigureProps {
        anchor: Some(Anchor::Left | Anchor::Right | Anchor::Bottom),
        size: Some((0, 40)),
        kb_interactivity: Some(KeyboardInteractivity::OnDemand),
        ..Default::default()
    });
    bar.commit();
    f.roundtrip(id);
    let bar = f.client(id).layer(&bar_surface);
    bar.attach_new_buffer();
    bar.ack_last_and_commit();
    f.double_roundtrip(id);

    // the click on the taskbar
    let output = f.niri_output(1);
    let layer = layer_map_for_output(&output)
        .layers()
        .next()
        .unwrap()
        .clone();
    f.niri().layer_shell_on_demand_focus = Some(layer);
    f.double_roundtrip(id);
    assert!(!f
        .client(id)
        .window(&surface)
        .pending_configure
        .states
        .contains(&State::Activated));

    assert!(f.niri().layout.minimize_window(&win));
    f.double_roundtrip(id);

    let (wid, ws) = {
        let niri = f.niri();
        let wid = niri.layout.minimized_windows().next().unwrap().id().get();
        (wid, niri.layout.active_workspace().unwrap().id().get())
    };
    for action in [
        serde_json::json!({"MoveWindowToWorkspace": {
            "window_id": wid, "reference": {"Id": ws}, "focus": false
        }}),
        serde_json::json!({"FocusWindow": {"id": wid}}),
    ] {
        let action: niri_ipc::Action = serde_json::from_value(action).unwrap();
        f.niri_state()
            .do_action(action.into(), false, InputTime::now());
    }
    f.double_roundtrip(id);

    assert!(f.niri().layer_shell_on_demand_focus.is_none());
    assert!(f
        .client(id)
        .window(&surface)
        .pending_configure
        .states
        .contains(&State::Activated));
}

#[test]
fn background_apps_ipc_replaces_allowlist() {
    use smithay::backend::input::InputTime;

    let mut f = Fixture::new();
    let mut set = |apps: &[&str]| {
        let action: niri_ipc::Action = serde_json::from_value(serde_json::json!({
            "SetBackgroundApps": {"apps": apps}
        }))
        .unwrap();
        f.niri_state()
            .do_action(action.into(), false, InputTime::now());
    };
    set(&["org.example.Editor", "org.example.Editor", ""]);
    assert_eq!(f.niri().background_apps.len(), 1);
    assert!(f.niri().background_apps.contains("org.example.Editor"));
    assert!(!f.niri().background_apps.contains("org.example.Edit"));
    let action: niri_ipc::Action = serde_json::from_value(serde_json::json!({
        "SetBackgroundApps": {"apps": []}
    }))
    .unwrap();
    f.niri_state()
        .do_action(action.into(), false, InputTime::now());
    assert!(f.niri().background_apps.is_empty());
}

fn ipc_action(f: &mut Fixture, action: serde_json::Value) {
    use smithay::backend::input::InputTime;

    let action: niri_ipc::Action = serde_json::from_value(action).unwrap();
    f.niri_state()
        .do_action(action.into(), false, InputTime::now());
}

fn suspended(f: &mut Fixture, id: ClientId, surface: &WlSurface) -> bool {
    use smithay::reexports::wayland_protocols::xdg::shell::client::xdg_toplevel::State;

    f.client(id)
        .window(surface)
        .pending_configure
        .states
        .contains(&State::Suspended)
}

// native minimize (Desktop 10): the window leaves at once with no word to the shell, keeps
// drawing now and then, and comes back growing out of its button (not opening) into the same
// place and size; maximized, it is still maximized and still knows its size to go back to
#[test]
fn stacking_native_minimize_keeps_the_place_and_size() {
    let mut f = Fixture::new();
    f.add_output(1, (1920, 1080));
    let id = f.add_client();
    set_stacking(&mut f, id, true);
    ipc_action(
        &mut f,
        serde_json::json!({"SetMinimizeStyle": {"native": true}}),
    );
    let (win, surface) = open_surface(&mut f, id, 300, 200);
    let wid = f
        .niri()
        .layout
        .windows()
        .find(|(_, m)| m.window == win)
        .unwrap()
        .1
        .id()
        .get();
    ipc_action(
        &mut f,
        serde_json::json!({"SetMinimizeTargets": {"targets": [
            {"window_id": wid, "output": "headless-1", "x": 900, "y": 1040, "width": 48, "height": 40}
        ]}}),
    );
    assert!(crate::minimize::target(wid, "headless-1").is_some());
    f.niri_complete_animations();
    let place = |f: &mut Fixture| {
        let ws = f.niri().layout.active_workspace().unwrap();
        let (tile, pos) = ws.floating().tiles_with_offsets().next().unwrap();
        (
            pos,
            tile.tile_size(),
            ws.floating().snap(&tile.window().window),
        )
    };
    let before = place(&mut f);

    f.niri_state().request_minimize(&win);
    assert!(f.niri().layout.is_minimized(&win), "waited for the shell");
    assert!(f.niri().minimize_pending.is_empty());
    f.double_roundtrip(id);
    assert!(!suspended(&mut f, id, &surface), "suspended right away");
    assert_eq!(
        f.niri().send_throttle_frame_callbacks(),
        crate::minimize::AWAKE_FPS
    );

    assert!(f.niri_state().unminimize_window(&win, true, None));
    f.double_roundtrip(id);
    let ws = f.niri().layout.active_workspace().unwrap();
    let tile = ws.floating().tiles().next().unwrap();
    assert_eq!(tile.is_restoring(), (true, false), "not out of its button");
    assert_eq!(place(&mut f), before);
    f.niri_complete_animations();
    assert_eq!(place(&mut f), before);
    assert_eq!(f.niri().send_throttle_frame_callbacks(), 0.);

    // maximized
    f.client(id).window(&surface).set_maximized();
    f.double_roundtrip(id);
    let window = f.client(id).window(&surface);
    window.set_size(1920, 1080);
    window.ack_last_and_commit();
    f.double_roundtrip(id);
    assert_eq!(place(&mut f).2, Some(crate::stacking::Snap::Maximized));
    f.niri_state().request_minimize(&win);
    f.double_roundtrip(id);
    assert!(f.niri_state().unminimize_window(&win, true, None));
    f.double_roundtrip(id);
    assert_eq!(place(&mut f).2, Some(crate::stacking::Snap::Maximized));
    let _ = f.client(id).window(&surface).format_recent_configures();
    f.client(id).window(&surface).set_maximized();
    f.double_roundtrip(id);
    let configures = f.client(id).window(&surface).format_recent_configures();
    assert!(configures.contains("size: 300 × 200"), "{configures}");
    let window = f.client(id).window(&surface);
    window.set_size(300, 200);
    window.ack_last_and_commit();
    f.double_roundtrip(id);
    f.niri_complete_animations();
    assert_eq!(place(&mut f), before);
}

// native minimize: once its time awake is over, the minimized window is Suspended
#[test]
fn stacking_native_minimize_suspends_after_a_while() {
    let mut f = Fixture::new();
    f.add_output(1, (1920, 1080));
    let id = f.add_client();
    set_stacking(&mut f, id, true);
    crate::minimize::set_native(true);
    let (win, surface) = open_surface(&mut f, id, 300, 200);

    f.niri_state().minimize_window(&win);
    f.double_roundtrip(id);
    assert!(!suspended(&mut f, id, &surface));

    // not yet
    let now = crate::utils::get_monotonic_time();
    f.niri().layout.with_windows_mut(|mapped, _| {
        assert!(!mapped.awake_ends(now));
    });
    // over
    f.niri().layout.with_windows_mut(|mapped, _| {
        if mapped.awake_ends(now + crate::minimize::AWAKE) {
            mapped.send_pending_configure();
        }
    });
    f.double_roundtrip(id);
    assert!(suspended(&mut f, id, &surface), "never suspended");
    assert_eq!(f.niri().send_throttle_frame_callbacks(), 0.);

    // back: no longer suspended, from the start of its way out
    assert!(f.niri_state().unminimize_window(&win, true, None));
    f.double_roundtrip(id);
    assert!(!suspended(&mut f, id, &surface));
}

// stacking, a drag starts after 4 px (8 in the columns) and the window is under the pointer at
// once, no spring catching up
#[test]
fn stacking_drag_starts_at_4_px_and_follows_at_once() {
    let mut f = Fixture::new();
    f.add_output(1, (1920, 1080));
    let id = f.add_client();
    assert_eq!(crate::input::move_grab::start_distance(), 8.);
    set_stacking(&mut f, id, true);
    crate::stacking_title::set_style("desktop10-dark");
    assert_eq!(crate::input::move_grab::start_distance(), 4.);

    let (a, _) = open_surface(&mut f, id, 300, 200);
    f.niri_complete_animations();
    let output = f.niri_output(1);
    let p0 = {
        let ws = f.niri().layout.active_workspace().unwrap();
        ws.floating().tiles_with_offsets().next().unwrap().1
    };
    let start = p0 + Point::from((150., 100.));
    let layout = &mut f.niri().layout;
    assert!(layout.interactive_move_begin(a.clone(), &output, start));
    layout.interactive_move_update(
        &a,
        Point::from((4., 0.)),
        output.clone(),
        start + Point::from((4., 0.)),
    );
    let mut at = None;
    layout.with_windows(|mapped, _, _, layout| {
        if mapped.window == a {
            at = layout.tile_pos_in_workspace_view;
        }
    });
    assert_eq!(at, Some((p0.x + 4., p0.y)), "lagged behind the pointer");
    layout.interactive_move_end(&a);
}

// Desktop 10 has no magnetic edges: let go 10 px from the edge, a window stays there; the other
// looks still pull it to the gap
#[test]
fn stacking_desktop10_has_no_magnet() {
    for (style, want) in [("desktop10-dark", 10.), ("mac", 16.)] {
        let mut f = Fixture::new();
        f.add_output(1, (1920, 1080));
        let id = f.add_client();
        set_stacking(&mut f, id, true);
        crate::stacking_title::set_style(style);
        let (a, _) = open_surface(&mut f, id, 300, 200);
        f.niri_complete_animations();
        let output = f.niri_output(1);
        let pos = |f: &mut Fixture| {
            let ws = f.niri().layout.active_workspace().unwrap();
            ws.floating().tiles_with_offsets().next().unwrap().1
        };
        let p0 = pos(&mut f);
        let start = p0 + Point::from((150., 100.));
        let to = Point::from((10. + 150., start.y + 300.));
        let layout = &mut f.niri().layout;
        layout.interactive_move_begin(a.clone(), &output, start);
        layout.interactive_move_update(&a, to - start, output.clone(), to);
        layout.interactive_move_update(&a, Point::from((0., 0.)), output.clone(), to);
        layout.interactive_move_end(&a);
        f.double_roundtrip(id);
        f.niri_complete_animations();
        assert_eq!(pos(&mut f).x, want, "{style}");
    }
}

// the dragged window's place goes to the event stream once a frame, not on every pointer event
#[test]
fn stacking_drag_tells_the_stream_once_a_frame() {
    let mut f = Fixture::new();
    f.add_output(1, (1920, 1080));
    let id = f.add_client();
    set_stacking(&mut f, id, true);
    crate::stacking_title::set_style("desktop10-dark");
    let (a, _) = open_surface(&mut f, id, 300, 200);
    f.niri_complete_animations();
    let wid = f
        .niri()
        .layout
        .windows()
        .find(|(_, m)| m.window == a)
        .unwrap()
        .1
        .id()
        .get();
    f.niri_state().ipc_refresh_layout();
    let sent = |f: &mut Fixture| {
        let server = f.niri().ipc_server.as_ref().unwrap();
        server
            .sent_window_layout(wid)
            .unwrap()
            .tile_pos_in_workspace_view
    };
    let output = f.niri_output(1);
    let p0 = {
        let ws = f.niri().layout.active_workspace().unwrap();
        ws.floating().tiles_with_offsets().next().unwrap().1
    };
    let start = p0 + Point::from((150., 100.));
    let drag = |f: &mut Fixture, dx: f64| {
        let to = start + Point::from((dx, 0.));
        f.niri()
            .layout
            .interactive_move_update(&a, Point::from((5., 0.)), output.clone(), to);
        f.niri_state().ipc_refresh_layout();
    };
    assert!(f
        .niri()
        .layout
        .interactive_move_begin(a.clone(), &output, start));
    drag(&mut f, 5.);
    assert_eq!(sent(&mut f), Some((p0.x + 5., p0.y)));
    // many pointer events, no frame: nothing new on the stream
    drag(&mut f, 10.);
    drag(&mut f, 15.);
    assert_eq!(sent(&mut f), Some((p0.x + 5., p0.y)));

    // a frame of its output: the latest place goes, once
    f.niri().queue_redraw_all();
    f.state.server.dispatch();
    f.niri_state().ipc_refresh_layout();
    assert_eq!(sent(&mut f), Some((p0.x + 15., p0.y)));
    drag(&mut f, 20.);
    assert_eq!(sent(&mut f), Some((p0.x + 15., p0.y)));
    f.niri().layout.interactive_move_end(&a);
}

// kitty (and the other bare apps) gets its title bar before it is first shown, whichever comes
// first, its app id or its decoration request: it does not grow one as it opens
#[test]
fn stacking_bare_app_is_titled_from_its_first_frame() {
    for app_id_first in [true, false] {
        // (with prefer-no-csd the decoration global is there)
        let config = niri_config::Config {
            prefer_no_csd: true,
            ..Default::default()
        };
        let mut f = Fixture::with_config(config);
        f.add_output(1, (1920, 1080));
        let id = f.add_client();
        set_stacking(&mut f, id, true);
        let manager = f.client(id).state.decoration_manager.clone().unwrap();
        let client = f.client(id).create_window();
        if app_id_first {
            client.set_app_id("kitty");
        }
        let decoration = manager.get_toplevel_decoration(&client.xdg_toplevel, &client.qh, ());
        decoration.set_mode(Mode::ClientSide);
        if !app_id_first {
            client.set_app_id("kitty");
        }
        let surface = client.surface.clone();
        client.commit();
        f.roundtrip(id);
        let client = f.client(id).window(&surface);
        client.attach_new_buffer();
        client.set_size(600, 400);
        client.ack_last_and_commit();
        f.double_roundtrip(id);

        let ws = f.niri().layout.active_workspace().unwrap();
        let tile = ws.floating().tiles().next().expect("not mapped");
        assert!(tile.is_titled(), "app id first: {app_id_first}");
    }
}

// the shell's requests, exactly as it sends them (the contract with the shell, 10.12)
#[test]
fn minimize_style_requests_parse_as_the_shell_sends_them() {
    use niri_ipc::{Action, Request};

    let parse = |s: &str| serde_json::from_str::<Request>(s).unwrap();
    assert!(matches!(
        parse(r#"{"Action":{"SetMinimizeStyle":{"native":true}}}"#),
        Request::Action(Action::SetMinimizeStyle { native: true })
    ));
    let Request::Action(Action::SetMinimizeTargets { targets }) = parse(
        r#"{"Action":{"SetMinimizeTargets":{"targets":[{"window_id":3,"output":"DP-1","x":600,"y":1040,"width":48,"height":40}]}}}"#,
    ) else {
        panic!("not SetMinimizeTargets");
    };
    assert_eq!(targets.len(), 1);
    assert_eq!((targets[0].window_id, targets[0].width), (3, 48));
    assert!(matches!(
        parse(r#"{"Action":{"TitleIconReady":{"app_id":"kitty"}}}"#),
        Request::Action(Action::TitleIconReady { app_id }) if app_id == "kitty"
    ));
}
