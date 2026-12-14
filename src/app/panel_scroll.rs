use super::egui;

mod frame_clock;

// Match the terminal's wheel ramp. Sample it at paint time, not at a fixed tick rate.
const DURATION: f64 = 0.155;

struct Motion {
    start: f64,
    from: f32,
    target: f32,
    tangent: f32,
}

impl Motion {
    // Cubic Hermite with zero final velocity. The derivative is in points per duration.
    fn sample(&self, now: f64) -> (f32, f32) {
        let t = ((now - self.start) / DURATION).clamp(0.0, 1.0) as f32;
        let remaining = 1.0 - t;
        let distance = self.target - self.from;
        let offset = self.from
            + distance * t * t * (3.0 - 2.0 * t)
            + self.tangent * t * remaining * remaining;
        let tangent = remaining * (6.0 * distance * t + self.tangent * (1.0 - 3.0 * t));
        (offset, tangent)
    }
}

struct PaintedList {
    rect: egui::Rect,
    layer: egui::LayerId,
    offset: f32,
    max: f32,
}

#[derive(Default)]
struct PaneScroll {
    list: Option<PaintedList>,
    motion: Option<Motion>,
}

#[derive(Clone, Copy)]
pub(super) enum ScrollPane {
    Windows,
    MainAppGrid,
    MainAppList,
    SideApps,
}

impl ScrollPane {
    fn id(self) -> &'static str {
        match self {
            Self::Windows => "windows_main_list_scroll",
            Self::MainAppGrid => "apps_main_icon_grid_scroll",
            Self::MainAppList => "apps_main_list_scroll",
            Self::SideApps => "apps_side_panel_scroll",
        }
    }
}

#[derive(Default)]
pub(super) struct PanelScroll {
    panes: [PaneScroll; 4],
    clock: frame_clock::FrameClock,
}

impl PanelScroll {
    pub(super) fn begin_paint(&mut self) {
        for pane in &mut self.panes {
            pane.list = None;
        }
    }

    pub(super) fn record(
        &mut self,
        pane: ScrollPane,
        ui: &egui::Ui,
        output: &egui::scroll_area::ScrollAreaOutput<()>,
    ) {
        let max = output.content_size.y - output.inner_rect.height();
        self.panes[pane as usize].list = (max > 0.0 && ui.is_enabled()).then(|| PaintedList {
            rect: output.inner_rect.intersect(ui.clip_rect()),
            layer: ui.layer_id(),
            offset: output.state.offset.y,
            max,
        });
    }

    // Take only notches over the last painted list, before egui puts them in its
    // global smoothing queue. Otherwise the tail can also scroll the adjacent grid.
    pub(super) fn input(
        &mut self,
        ctx: &egui::Context,
        input: &mut egui::RawInput,
        window_sensitivity: f32,
        app_sensitivity: f32,
    ) {
        // Paint repopulates these bounds. A hidden pane must not handle later input.
        let lists = self.panes.each_mut().map(|pane| pane.list.take());
        let Some(now) = input.time else {
            self.cancel();
            return;
        };
        if input.events.is_empty() || lists.iter().all(Option::is_none) {
            return;
        }
        let (mut pointer, mut accept_wheel) = ctx.input(|i| {
            (
                i.pointer.hover_pos(),
                input.focused && !i.pointer.any_down(),
            )
        });
        let mut travel = [0.0; 4];
        input.events.retain(|event| {
            match event {
                egui::Event::PointerMoved(pos) => pointer = Some(*pos),
                egui::Event::PointerGone => pointer = None,
                egui::Event::PointerButton { pressed: true, .. }
                | egui::Event::WindowFocused(false) => {
                    for pane in &mut self.panes {
                        pane.motion = None;
                    }
                    travel.fill(0.0);
                    accept_wheel = false;
                }
                egui::Event::MouseWheel {
                    unit,
                    delta,
                    modifiers,
                } if accept_wheel && modifiers.is_none() && delta.x == 0.0 && delta.y != 0.0 => {
                    let Some(pos) = pointer else { return true };
                    let layer = ctx.layer_id_at(pos);
                    let Some(index) = lists.iter().position(|list| {
                        list.as_ref().is_some_and(|list| {
                            list.rect.contains(pos) && layer == Some(list.layer)
                        })
                    }) else {
                        return true;
                    };
                    let scale = match unit {
                        egui::MouseWheelUnit::Line => {
                            ctx.options(|o| o.input_options.line_scroll_speed)
                        }
                        egui::MouseWheelUnit::Point if delta.y.abs() >= 8.0 => 1.0,
                        _ => {
                            self.panes[index].motion = None;
                            travel[index] = 0.0;
                            return true;
                        }
                    };
                    let sensitivity = if index == ScrollPane::Windows as usize {
                        window_sensitivity
                    } else {
                        app_sensitivity
                    };
                    travel[index] -= delta.y * scale * sensitivity;
                    return false;
                }
                _ => {}
            }
            true
        });
        for ((pane, list), delta) in self.panes.iter_mut().zip(lists).zip(travel) {
            if let Some(list) = list
                && delta != 0.0
            {
                pane.retarget(now, &list, delta);
            }
        }
    }

    pub(super) fn area(
        &mut self,
        ctx: &egui::Context,
        pane: ScrollPane,
        height: f32,
        sensitivity: f32,
        interrupt: bool,
    ) -> egui::ScrollArea {
        let area = egui::ScrollArea::vertical()
            .wheel_scroll_multiplier(egui::vec2(1.0, sensitivity))
            .auto_shrink([false, true])
            .id_salt(pane.id())
            .max_height(height);
        self.panes[pane as usize].animate(ctx, area, interrupt)
    }

    pub(super) fn schedule(
        &mut self,
        ctx: &egui::Context,
        window: &impl wgpu::rwh::HasWindowHandle,
    ) {
        for pane in &mut self.panes {
            if pane.list.is_none() {
                pane.motion = None;
            }
        }
        if !self.panes.iter().any(|pane| pane.motion.is_some()) {
            self.clock.cancel();
        } else if self.clock.request(ctx, window) {
            // A hidden surface or a skipped present may not get a frame callback.
            ctx.request_repaint_after(std::time::Duration::from_millis(50));
        } else {
            ctx.request_repaint();
        }
    }

    pub(super) fn cancel(&mut self) {
        self.panes = Default::default();
        self.clock.cancel();
    }
}

impl PaneScroll {
    fn retarget(&mut self, now: f64, list: &PaintedList, travel: f32) {
        // Only extend a burst in the same direction. On reversal, start at the
        // last painted position, not the old destination beyond it.
        let mut from = list.offset;
        let mut tangent = 0.0;
        let mut target = (from + travel).clamp(0.0, list.max);
        if let Some(motion) = &self.motion
            && (motion.target - from) * travel > 0.0
        {
            target = (motion.target + travel).clamp(0.0, list.max);
            if target == motion.target {
                return; // Already travelling to the edge.
            }
            (from, tangent) = motion.sample(now);
        }
        let distance = target - from;
        self.motion = (distance != 0.0).then(|| Motion {
            start: now,
            from,
            target,
            tangent: distance * (tangent / distance).clamp(0.0, 1.5),
        });
    }

    fn animate(
        &mut self,
        ctx: &egui::Context,
        list: egui::ScrollArea,
        interrupt: bool,
    ) -> egui::ScrollArea {
        if interrupt {
            self.motion = None;
        }
        let Some(motion) = &self.motion else {
            return list;
        };
        let now = ctx.input(|i| i.time);
        let offset = if now - motion.start >= DURATION {
            let target = motion.target;
            self.motion = None;
            target
        } else {
            motion.sample(now).0
        };
        list.vertical_scroll_offset(offset)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use egui::{Event, MouseWheelUnit};

    struct Panels {
        ctx: egui::Context,
        scroll: PanelScroll,
        layout: [Option<ScrollPane>; 2],
        app_sensitivity: f32,
    }

    fn wheel(unit: MouseWheelUnit, delta: f32) -> Event {
        Event::MouseWheel {
            unit,
            delta: egui::vec2(0.0, delta),
            modifiers: egui::Modifiers::NONE,
        }
    }

    impl Panels {
        fn frame(&mut self, time: f64, events: Vec<Event>, interrupt: bool) -> [f32; 2] {
            let mut input = egui::RawInput {
                time: Some(time),
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(800.0, 600.0),
                )),
                events,
                ..Default::default()
            };
            self.scroll
                .input(&self.ctx, &mut input, 2.5, self.app_sensitivity);
            let mut painted = [0.0; 2];
            let _ = self.ctx.run(input, |ctx| {
                self.scroll.begin_paint();
                egui::CentralPanel::default().show(ctx, |ui| {
                    ui.columns(2, |panes| {
                        for (index, ui) in panes.iter_mut().enumerate() {
                            let Some(pane) = self.layout[index] else {
                                continue;
                            };
                            let sensitivity = if matches!(pane, ScrollPane::Windows) {
                                2.5
                            } else {
                                self.app_sensitivity
                            };
                            let area = self.scroll.area(ctx, pane, 600.0, sensitivity, interrupt);
                            let top = ui.next_widget_position().y;
                            let output = area.show_viewport(ui, |ui, _| {
                                painted[index] = top - ui.next_widget_position().y;
                                ui.set_height(68.0 * 28.0);
                            });
                            self.scroll.record(pane, ui, &output);
                        }
                    });
                });
                self.scroll.schedule(ctx, &eframe::Frame::_new_kittest());
            });
            painted
        }

        fn ready() -> Self {
            let mut panels = Self {
                ctx: egui::Context::default(),
                scroll: PanelScroll::default(),
                layout: [Some(ScrollPane::Windows), Some(ScrollPane::SideApps)],
                app_sensitivity: 2.5,
            };
            panels.frame(
                0.0,
                vec![Event::PointerMoved(egui::pos2(100.0, 100.0))],
                false,
            );
            panels.frame(0.25, vec![], false);
            panels
        }

        fn window_motion(&self) -> Option<&Motion> {
            self.scroll.panes[ScrollPane::Windows as usize]
                .motion
                .as_ref()
        }
    }

    #[test]
    fn missing_native_handle_keeps_repainting_only_until_settled() {
        let mut panels = Panels::ready();
        panels.frame(1.0, vec![wheel(MouseWheelUnit::Line, -1.0)], false);
        panels.frame(1.05, vec![], false);
        assert!(panels.ctx.has_requested_repaint());
        for time in [1.20, 1.25, 1.35, 1.45] {
            assert_eq!(panels.frame(time, vec![], false)[0], 100.0);
        }
        assert!(!panels.ctx.has_requested_repaint());
    }

    #[test]
    fn wheel_ramp_is_time_based_and_settles_without_a_first_frame_jump() {
        for hz in [60, 120, 180, 240] {
            let mut panes = Panels::ready();
            assert_eq!(
                panes.frame(1.0, vec![wheel(MouseWheelUnit::Line, -1.0)], false),
                [0.0; 2]
            );
            let mut prev = 0.0;
            let mut moved = 0;
            for frame in 1..=hz / 5 {
                let [y, side] = panes.frame(1.0 + frame as f64 / hz as f64, vec![], false);
                assert!((prev..=100.0).contains(&y));
                assert_eq!(side, 0.0);
                if hz == 180 {
                    assert!(y - prev <= 6.0, "jump from {prev} to {y}");
                }
                if y > prev {
                    moved += 1;
                }
                prev = y;
            }
            if hz == 180 {
                assert!(moved >= 25);
            }
            assert_eq!(prev, 100.0);
            assert!(panes.window_motion().is_none());
        }
    }

    #[test]
    fn notches_extend_motion_and_reversal_cancels_unpainted_travel() {
        let mut panes = Panels::ready();
        let down = || wheel(MouseWheelUnit::Line, -1.0);
        panes.frame(1.0, vec![down()], false);
        panes.frame(1.05, vec![down()], false);
        assert!(panes.window_motion().unwrap().tangent > 0.0);
        assert_eq!(panes.frame(1.22, vec![], false)[0], 200.0);
        panes.frame(1.25, vec![down(), down(), down()], false);
        let y = panes.frame(1.30, vec![], false)[0];
        assert!(y > 200.0);
        assert_eq!(
            panes.frame(1.31, vec![wheel(MouseWheelUnit::Line, 1.0)], false)[0],
            y
        );
        assert!(panes.frame(1.34, vec![], false)[0] < y);
        assert_eq!(panes.frame(1.5, vec![], false)[0], y - 100.0);
    }

    #[test]
    fn a_notch_stays_in_its_pane_and_precise_input_remains_direct() {
        let mut panes = Panels::ready();
        let point = |delta| wheel(MouseWheelUnit::Point, delta);
        panes.frame(1.0, vec![point(-16.0)], false);
        let right = Event::PointerMoved(egui::pos2(700.0, 100.0));
        let [y, side] = panes.frame(1.05, vec![right], false);
        assert!(y > 0.0 && y < 40.0);
        assert_eq!(side, 0.0);
        assert_eq!(panes.frame(1.2, vec![point(-2.0)], false), [40.0, 0.0]);
        let left = Event::PointerMoved(egui::pos2(100.0, 100.0));
        panes.frame(1.21, vec![left, point(-2.0)], false);
        assert_eq!(panes.frame(1.22, vec![], false), [45.0, 5.0]);
        assert!(panes.window_motion().is_none());
    }

    #[test]
    fn modified_and_off_list_wheel_events_still_reach_egui() {
        let mut panes = Panels::ready();
        let mut input = egui::RawInput {
            time: Some(1.0),
            events: vec![
                Event::MouseWheel {
                    unit: MouseWheelUnit::Line,
                    delta: egui::vec2(0.0, -1.0),
                    modifiers: egui::Modifiers::CTRL,
                },
                Event::PointerMoved(egui::pos2(600.0, 2.0)),
                wheel(MouseWheelUnit::Line, -1.0),
            ],
            ..Default::default()
        };
        let events = input.events.clone();
        panes.scroll.input(&panes.ctx, &mut input, 2.5, 2.5);
        assert_eq!(input.events, events);
        assert!(panes.window_motion().is_none());
    }

    #[test]
    fn no_motion_past_the_edge_or_after_keyboard_navigation() {
        let mut panes = Panels::ready();
        panes.frame(1.0, vec![wheel(MouseWheelUnit::Line, 1.0)], false);
        assert!(panes.window_motion().is_none());
        panes.frame(1.1, vec![wheel(MouseWheelUnit::Line, -1.0)], false);
        let y = panes.frame(1.16, vec![], false)[0];
        assert!(y > 0.0 && y < 100.0);
        panes.frame(1.17, vec![], true);
        assert_eq!(panes.frame(1.4, vec![], false)[0], y);
        assert!(panes.window_motion().is_none());
    }

    #[test]
    fn both_panes_use_their_own_sensitivity_and_can_animate_in_one_pass() {
        let mut panes = Panels::ready();
        panes.app_sensitivity = 1.25;
        let notches = vec![
            wheel(MouseWheelUnit::Line, -1.0),
            Event::PointerMoved(egui::pos2(700.0, 100.0)),
            wheel(MouseWheelUnit::Line, -1.0),
        ];
        assert_eq!(panes.frame(1.0, notches, false), [0.0; 2]);
        let [window, app] = panes.frame(1.0 + 1.0 / 180.0, vec![], false);
        assert!(window <= 1.0 && app <= 1.0, "{window}, {app}");
        assert_eq!(panes.frame(1.2, vec![], false), [100.0, 50.0]);
    }

    #[test]
    fn both_main_app_layouts_use_the_curve_without_leaking_motion_on_switch() {
        let mut panes = Panels::ready();
        for (index, app_pane) in [ScrollPane::MainAppGrid, ScrollPane::MainAppList]
            .into_iter()
            .enumerate()
        {
            let t = 1.0 + index as f64;
            panes.layout = [Some(app_pane), None];
            assert_eq!(panes.frame(t, vec![], false)[0], 0.0);
            panes.frame(t + 0.010, vec![wheel(MouseWheelUnit::Line, -1.0)], false);
            let partial = panes.frame(t + 0.080, vec![], false)[0];
            assert!(partial > 0.0 && partial < 100.0);
            panes.layout = [None; 2];
            panes.frame(t + 0.1, vec![], false);
            assert!(panes.scroll.panes[app_pane as usize].motion.is_none());
            panes.layout = [Some(app_pane), None];
            assert_eq!(panes.frame(t + 0.2, vec![], false)[0], partial);
        }
    }

    #[test]
    fn pointer_press_cancels_app_motion_and_wheel_during_drag_reaches_egui() {
        let mut panes = Panels::ready();
        let pos = egui::pos2(700.0, 100.0);
        panes.frame(
            1.0,
            vec![Event::PointerMoved(pos), wheel(MouseWheelUnit::Line, -1.0)],
            false,
        );
        let press = Event::PointerButton {
            pos,
            button: egui::PointerButton::Primary,
            pressed: true,
            modifiers: egui::Modifiers::NONE,
        };
        panes.frame(1.05, vec![press], false);
        let event = wheel(MouseWheelUnit::Line, -1.0);
        let mut input = egui::RawInput {
            time: Some(1.06),
            events: vec![event.clone()],
            ..Default::default()
        };
        panes.scroll.input(&panes.ctx, &mut input, 2.5, 2.5);
        assert_eq!(input.events, [event]);
        assert!(
            panes.scroll.panes[ScrollPane::SideApps as usize]
                .motion
                .is_none()
        );
    }
}
