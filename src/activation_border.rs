use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use wayland_client::globals::{GlobalListContents, registry_queue_init};
use wayland_client::protocol::{
    wl_buffer, wl_compositor, wl_output, wl_region, wl_registry, wl_surface,
};
use wayland_client::{Connection, Dispatch, Proxy, QueueHandle, delegate_noop};
use wayland_protocols::wp::{
    alpha_modifier::v1::client::{wp_alpha_modifier_surface_v1, wp_alpha_modifier_v1},
    single_pixel_buffer::v1::client::wp_single_pixel_buffer_manager_v1,
    viewporter::client::{wp_viewport, wp_viewporter},
};
use wayland_protocols::xdg::xdg_output::zv1::client::{zxdg_output_manager_v1, zxdg_output_v1};
use wayland_protocols_wlr::layer_shell::v1::client::{zwlr_layer_shell_v1, zwlr_layer_surface_v1};

const BORDER_WIDTH: i32 = 3;
const FLASH_DURATION: Duration = Duration::from_millis(250);
const FRAME_INTERVAL: Duration = Duration::from_millis(16);
const MAX_GEOMETRY_SAMPLES: usize = 12;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Rect {
    pub x: i32,
    pub y: i32,
    pub width: i32,
    pub height: i32,
}

impl Rect {
    fn inner(self, x: i32, y: i32, width: i32, height: i32) -> Self {
        Self {
            x: self.x + x,
            y: self.y + y,
            width,
            height,
        }
    }

    fn edges(self) -> [Self; 4] {
        let border_x = BORDER_WIDTH.min(self.width / 2);
        let border_y = BORDER_WIDTH.min(self.height / 2);
        let middle = self.height - 2 * border_y;
        [
            self.inner(0, 0, self.width, border_y),
            self.inner(0, self.height - border_y, self.width, border_y),
            self.inner(0, border_y, border_x, middle),
            self.inner(self.width - border_x, border_y, border_x, middle),
        ]
    }

    fn within(self, output: Self) -> Option<Self> {
        let x = self.x.max(output.x);
        let y = self.y.max(output.y);
        let right = (self.x + self.width).min(output.x + output.width);
        let bottom = (self.y + self.height).min(output.y + output.height);
        (x < right && y < bottom).then_some(Self {
            x: x - output.x,
            y: y - output.y,
            width: right - x,
            height: bottom - y,
        })
    }
}

pub(crate) fn settled_window_rect(id: &str, cancelled: impl Fn() -> bool) -> Option<Rect> {
    let connection = zbus::blocking::connection::Builder::session()
        .ok()?
        .method_timeout(Duration::from_millis(80))
        .build()
        .ok()?;
    let proxy =
        zbus::blocking::Proxy::new(&connection, "org.kde.KWin", "/KWin", "org.kde.KWin").ok()?;
    stable_rect(
        || {
            let details = proxy.call("getWindowInfo", &(id,)).ok()?;
            kwin_rect(&details)
        },
        cancelled,
        || std::thread::sleep(FRAME_INTERVAL),
    )
}

fn kwin_rect(details: &HashMap<String, zbus::zvariant::OwnedValue>) -> Option<Rect> {
    if bool::try_from(details.get("minimized")?).ok()? {
        return None;
    }
    let number = |key: &str| {
        let value = details.get(key)?;
        let number = f64::try_from(value)
            .ok()
            .or_else(|| i32::try_from(value).ok().map(f64::from))?;
        (number.abs() < f64::from(i32::MAX / 4)).then_some(number.round() as i32)
    };
    let rect = Rect {
        x: number("x")?,
        y: number("y")?,
        width: number("width")?,
        height: number("height")?,
    };
    (rect.width > 1 && rect.height > 1).then_some(rect)
}

fn stable_rect(
    mut sample: impl FnMut() -> Option<Rect>,
    cancelled: impl Fn() -> bool,
    mut next_frame: impl FnMut(),
) -> Option<Rect> {
    let mut previous = None;
    for index in 0..MAX_GEOMETRY_SAMPLES {
        if index != 0 {
            next_frame();
        }
        if cancelled() {
            return None;
        }
        let current = sample();
        if current.is_some() && current == previous {
            return current;
        }
        previous = current;
    }
    None
}

#[derive(Default)]
struct State {
    outputs: Vec<Rect>,
}

impl Dispatch<wl_registry::WlRegistry, GlobalListContents> for State {
    fn event(
        _: &mut Self,
        _: &wl_registry::WlRegistry,
        _: wl_registry::Event,
        _: &GlobalListContents,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<zxdg_output_v1::ZxdgOutputV1, usize> for State {
    fn event(
        state: &mut Self,
        _: &zxdg_output_v1::ZxdgOutputV1,
        event: zxdg_output_v1::Event,
        index: &usize,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        let output = &mut state.outputs[*index];
        match event {
            zxdg_output_v1::Event::LogicalPosition { x, y } => {
                output.x = x;
                output.y = y;
            }
            zxdg_output_v1::Event::LogicalSize { width, height } => {
                output.width = width;
                output.height = height;
            }
            _ => {}
        }
    }
}

impl Dispatch<zwlr_layer_surface_v1::ZwlrLayerSurfaceV1, AtomicBool> for State {
    fn event(
        _: &mut Self,
        layer: &zwlr_layer_surface_v1::ZwlrLayerSurfaceV1,
        event: zwlr_layer_surface_v1::Event,
        ready: &AtomicBool,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            zwlr_layer_surface_v1::Event::Configure { serial, .. } => {
                layer.ack_configure(serial);
                ready.store(true, Ordering::Relaxed);
            }
            zwlr_layer_surface_v1::Event::Closed => ready.store(false, Ordering::Relaxed),
            _ => {}
        }
    }
}

delegate_noop!(State: ignore wl_compositor::WlCompositor);
delegate_noop!(State: ignore wl_region::WlRegion);
delegate_noop!(State: ignore wl_output::WlOutput);
delegate_noop!(State: ignore wl_surface::WlSurface);
delegate_noop!(State: ignore wl_buffer::WlBuffer);
delegate_noop!(State: ignore zxdg_output_manager_v1::ZxdgOutputManagerV1);
delegate_noop!(State: ignore zwlr_layer_shell_v1::ZwlrLayerShellV1);
delegate_noop!(State: ignore wp_single_pixel_buffer_manager_v1::WpSinglePixelBufferManagerV1);
delegate_noop!(State: ignore wp_viewporter::WpViewporter);
delegate_noop!(State: ignore wp_viewport::WpViewport);
delegate_noop!(State: ignore wp_alpha_modifier_v1::WpAlphaModifierV1);
delegate_noop!(State: ignore wp_alpha_modifier_surface_v1::WpAlphaModifierSurfaceV1);

/// False means the compositor could not show the native border; use the legacy overlay.
pub(crate) fn flash(rect: Rect, cancelled: impl Fn() -> bool) -> bool {
    flash_native(rect, cancelled).unwrap_or(false)
}

fn flash_native(rect: Rect, cancelled: impl Fn() -> bool) -> Option<bool> {
    if cancelled() {
        return Some(true);
    }
    let connection = Connection::connect_to_env().ok()?;
    let (globals, mut queue) = registry_queue_init::<State>(&connection).ok()?;
    let qh = queue.handle();
    let compositor: wl_compositor::WlCompositor = globals.bind(&qh, 4..=6, ()).ok()?;
    let output_manager: zxdg_output_manager_v1::ZxdgOutputManagerV1 =
        globals.bind(&qh, 2..=3, ()).ok()?;
    let layer_shell: zwlr_layer_shell_v1::ZwlrLayerShellV1 = globals.bind(&qh, 1..=5, ()).ok()?;
    let viewporter: wp_viewporter::WpViewporter = globals.bind(&qh, 1..=1, ()).ok()?;
    let pixel: wp_single_pixel_buffer_manager_v1::WpSinglePixelBufferManagerV1 =
        globals.bind(&qh, 1..=1, ()).ok()?;
    let alpha: wp_alpha_modifier_v1::WpAlphaModifierV1 = globals.bind(&qh, 1..=1, ()).ok()?;

    let mut state = State::default();
    let mut outputs = Vec::new();
    for global in globals.contents().clone_list() {
        if global.interface == wl_output::WlOutput::interface().name && global.version >= 2 {
            let output = globals
                .registry()
                .bind(global.name, global.version.min(4), &qh, ());
            output_manager.get_xdg_output(&output, &qh, outputs.len());
            state.outputs.push(Rect::default());
            outputs.push(output);
        }
    }
    queue.roundtrip(&mut state).ok()?;
    if cancelled() {
        return Some(true);
    }

    // Four narrow strips avoid uploading a transparent window-sized image. The
    // compositor stretches the same solid pixel and controls its fade.
    let buffer = pixel.create_u32_rgba_buffer(
        (u32::MAX / 255) * 235,
        (u32::MAX / 255) * 40,
        (u32::MAX / 255) * 40,
        u32::MAX,
        &qh,
        (),
    );
    let mut strips = Vec::new();
    for (output, geometry) in outputs.iter().zip(&state.outputs) {
        for edge in rect
            .edges()
            .into_iter()
            .filter_map(|edge| edge.within(*geometry))
        {
            let surface = compositor.create_surface(&qh, ());
            let layer = layer_shell.get_layer_surface(
                &surface,
                Some(output),
                zwlr_layer_shell_v1::Layer::Overlay,
                applicationlauncher::tracker::BORDER_OVERLAY_APP_ID.into(),
                &qh,
                AtomicBool::new(false),
            );
            layer.set_anchor(
                zwlr_layer_surface_v1::Anchor::Top | zwlr_layer_surface_v1::Anchor::Left,
            );
            layer.set_size(edge.width as u32, edge.height as u32);
            layer.set_margin(edge.y, 0, 0, edge.x);
            layer.set_exclusive_zone(-1);
            layer.set_keyboard_interactivity(zwlr_layer_surface_v1::KeyboardInteractivity::None);
            let region = compositor.create_region(&qh, ());
            surface.set_input_region(Some(&region));
            region.destroy();
            let viewport = viewporter.get_viewport(&surface, &qh, ());
            viewport.set_destination(edge.width, edge.height);
            let opacity = alpha.get_surface(&surface, &qh, ());
            surface.commit();
            strips.push((surface, layer, opacity));
        }
    }
    if strips.is_empty() {
        return None;
    }
    let deadline = Instant::now() + Duration::from_millis(80);
    loop {
        queue.roundtrip(&mut state).ok()?;
        if cancelled() {
            return Some(true);
        }
        if strips.iter().all(|(_, layer, _)| {
            layer
                .data::<AtomicBool>()
                .is_some_and(|ready| ready.load(Ordering::Relaxed))
        }) {
            break;
        }
        if Instant::now() >= deadline {
            return None;
        }
        std::thread::sleep(Duration::from_millis(2));
    }
    for (surface, _, _) in &strips {
        surface.attach(Some(&buffer), 0, 0);
        surface.damage_buffer(0, 0, 1, 1);
        surface.commit();
    }
    queue.flush().ok()?;
    let start = Instant::now();
    queue.roundtrip(&mut state).ok()?;
    while !cancelled() && start.elapsed() < FLASH_DURATION {
        std::thread::sleep(FRAME_INTERVAL);
        let remaining = FLASH_DURATION.saturating_sub(start.elapsed());
        let multiplier =
            (remaining.as_nanos() * u128::from(u32::MAX) / FLASH_DURATION.as_nanos()) as u32;
        for (surface, _, opacity) in &strips {
            opacity.set_multiplier(multiplier);
            surface.commit();
        }
        // Once presented, never show the legacy overlay after a disconnect.
        if queue.flush().is_err() {
            break;
        }
    }
    Some(true)
}

#[cfg(test)]
mod tests {
    use super::*;

    const WINDOW: Rect = Rect {
        x: -20,
        y: 30,
        width: 80,
        height: 40,
    };

    #[test]
    fn activation_border_waits_only_for_two_consecutive_visible_matching_frames() {
        let moved = Rect { x: 50, ..WINDOW };
        let mut frames = [None, Some(WINDOW), Some(moved), Some(moved), None].into_iter();
        let mut ticks = 0;
        assert_eq!(
            stable_rect(|| frames.next().unwrap(), || false, || ticks += 1),
            Some(moved)
        );
        assert_eq!(ticks, 3);
        assert_eq!(frames.next(), Some(None));
    }

    #[test]
    fn activation_border_drops_superseded_missing_and_continuously_moving_windows() {
        assert_eq!(stable_rect(|| panic!("superseded"), || true, || {}), None);
        assert_eq!(stable_rect(|| None, || false, || {}), None);
        let mut x = 0;
        assert_eq!(
            stable_rect(
                || {
                    x += 1;
                    Some(Rect { x, ..WINDOW })
                },
                || false,
                || {}
            ),
            None
        );
        assert_eq!(x, MAX_GEOMETRY_SAMPLES as i32);
    }

    #[test]
    fn activation_border_clips_edges_across_outputs_without_creating_a_new_edge_at_the_seam() {
        let left = Rect {
            x: -100,
            y: 0,
            width: 100,
            height: 100,
        };
        let right = Rect { x: 0, ..left };
        let on_output = |output| {
            WINDOW
                .edges()
                .into_iter()
                .filter_map(|edge| edge.within(output))
                .collect::<Vec<_>>()
        };
        let left_edges = on_output(left);
        let right_edges = on_output(right);
        assert_eq!(
            left_edges,
            [
                Rect {
                    x: 80,
                    y: 30,
                    width: 20,
                    height: 3
                },
                Rect {
                    x: 80,
                    y: 67,
                    width: 20,
                    height: 3
                },
                Rect {
                    x: 80,
                    y: 33,
                    width: 3,
                    height: 34
                },
            ]
        );
        assert_eq!(
            right_edges,
            [
                Rect {
                    x: 0,
                    y: 30,
                    width: 60,
                    height: 3
                },
                Rect {
                    x: 0,
                    y: 67,
                    width: 60,
                    height: 3
                },
                Rect {
                    x: 57,
                    y: 33,
                    width: 3,
                    height: 34
                },
            ]
        );
    }

    #[test]
    #[ignore = "requires a private KWin Wayland session and a test window UUID"]
    fn activation_border_native_kwin_smoke() {
        assert_eq!(
            std::env::var("WAYLAND_DISPLAY").as_deref(),
            Ok("launcher-border-test")
        );
        let id = std::env::var("APPLICATIONLAUNCHER_TEST_BORDER_WINDOW").unwrap();
        let rect = settled_window_rect(&id, || false).expect("stable KWin window rectangle");
        assert!(
            flash(rect, || false),
            "KWin did not accept the native border surfaces"
        );
    }
}
