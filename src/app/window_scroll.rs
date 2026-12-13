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
pub(super) struct WindowScroll {
    list: Option<PaintedList>,
    motion: Option<Motion>,
    clock: frame_clock::FrameClock,
}

impl WindowScroll {
    pub(super) fn record(
        &mut self,
        ui: &egui::Ui,
        output: &egui::scroll_area::ScrollAreaOutput<()>,
    ) {
        let max = output.content_size.y - output.inner_rect.height();
        self.list = (max > 0.0 && ui.is_enabled()).then(|| PaintedList {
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
        sensitivity: f32,
    ) {
        let (Some(list), Some(now)) = (self.list.take(), input.time) else {
            self.motion = None;
            return;
        };
        if input.events.is_empty() {
            return;
        }
        let mut pointer = ctx.input(|i| i.pointer.hover_pos());
        let mut travel = 0.0;
        input.events.retain(|event| {
            match event {
                egui::Event::PointerMoved(pos) => pointer = Some(*pos),
                egui::Event::PointerGone => pointer = None,
                egui::Event::PointerButton { pressed: true, .. }
                | egui::Event::WindowFocused(false) => {
                    self.motion = None;
                    travel = 0.0;
                }
                egui::Event::MouseWheel {
                    unit,
                    delta,
                    modifiers,
                } if modifiers.is_none()
                    && delta.x == 0.0
                    && delta.y != 0.0
                    && pointer.is_some_and(|pos| {
                        list.rect.contains(pos) && ctx.layer_id_at(pos) == Some(list.layer)
                    }) =>
                {
                    let scale = match unit {
                        egui::MouseWheelUnit::Line => {
                            ctx.options(|o| o.input_options.line_scroll_speed)
                        }
                        egui::MouseWheelUnit::Point if delta.y.abs() >= 8.0 => 1.0,
                        _ => {
                            self.motion = None;
                            return true;
                        }
                    };
                    travel -= delta.y * scale * sensitivity;
                    return false;
                }
                _ => {}
            }
            true
        });
        if travel != 0.0 {
            self.retarget(now, &list, travel);
        }
    }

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

    pub(super) fn animate(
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

    pub(super) fn schedule(&mut self, ctx: &egui::Context, frame: &eframe::Frame) {
        if self.motion.is_none() || self.list.is_none() {
            self.clock.cancel();
        } else if self.clock.request(ctx, frame) {
            // A hidden surface or a skipped present may not get a frame callback.
            ctx.request_repaint_after(std::time::Duration::from_millis(50));
        } else {
            ctx.request_repaint();
        }
    }

    pub(super) fn cancel(&mut self) {
        self.motion = None;
        self.clock.cancel();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use egui::{Event, MouseWheelUnit};

    #[derive(Default)]
    struct Panels {
        ctx: egui::Context,
        scroll: WindowScroll,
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
            self.scroll.input(&self.ctx, &mut input, 2.5);
            let mut painted = [0.0; 2];
            let _ = self.ctx.run(input, |ctx| {
                egui::CentralPanel::default().show(ctx, |ui| {
                    ui.columns(2, |panes| {
                        for (index, ui) in panes.iter_mut().enumerate() {
                            let area = egui::ScrollArea::vertical()
                                .id_salt(index)
                                .auto_shrink([false, true])
                                .wheel_scroll_multiplier(egui::vec2(1.0, 2.5));
                            let area = if index == 0 {
                                self.scroll.animate(ctx, area, interrupt)
                            } else {
                                area
                            };
                            let top = ui.next_widget_position().y;
                            let output = area.show_viewport(ui, |ui, _| {
                                painted[index] = top - ui.next_widget_position().y;
                                ui.set_height(68.0 * 28.0);
                            });
                            if index == 0 {
                                self.scroll.record(ui, &output);
                            }
                        }
                    });
                });
                self.scroll.schedule(ctx, &eframe::Frame::_new_kittest());
            });
            painted
        }

        fn ready() -> Self {
            let mut panels = Self::default();
            panels.frame(
                0.0,
                vec![Event::PointerMoved(egui::pos2(100.0, 100.0))],
                false,
            );
            panels.frame(0.25, vec![], false);
            panels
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
            assert!(panes.scroll.motion.is_none());
        }
    }

    #[test]
    fn notches_extend_motion_and_reversal_cancels_unpainted_travel() {
        let mut panes = Panels::ready();
        let down = || wheel(MouseWheelUnit::Line, -1.0);
        panes.frame(1.0, vec![down()], false);
        panes.frame(1.05, vec![down()], false);
        assert!(panes.scroll.motion.as_ref().unwrap().tangent > 0.0);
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
        assert!(panes.scroll.motion.is_none());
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
                Event::PointerMoved(egui::pos2(600.0, 120.0)),
                wheel(MouseWheelUnit::Line, -1.0),
            ],
            ..Default::default()
        };
        let events = input.events.clone();
        panes.scroll.input(&panes.ctx, &mut input, 2.5);
        assert_eq!(input.events, events);
        assert!(panes.scroll.motion.is_none());
    }

    #[test]
    fn no_motion_past_the_edge_or_after_keyboard_navigation() {
        let mut panes = Panels::ready();
        panes.frame(1.0, vec![wheel(MouseWheelUnit::Line, 1.0)], false);
        assert!(panes.scroll.motion.is_none());
        panes.frame(1.1, vec![wheel(MouseWheelUnit::Line, -1.0)], false);
        let y = panes.frame(1.16, vec![], false)[0];
        assert!(y > 0.0 && y < 100.0);
        panes.frame(1.17, vec![], true);
        assert_eq!(panes.frame(1.4, vec![], false)[0], y);
        assert!(panes.scroll.motion.is_none());
    }
}
