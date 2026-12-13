use super::*;
#[cfg(test)]
mod tests {
    use super::*;
    use crate::windows::versions::PackageVersionSource;
    use fuzzy_rank::fields::fuzzy::{MetadataCandidate, MetadataQuery, SearchField};

    #[test]
    fn optimization_inventory_references_all_twelve_steps_and_existing_regressions() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR"));
        let inventory: serde_json::Value =
            serde_json::from_str(include_str!("../../tests/optimization-contracts.json")).unwrap();
        let steps = inventory["steps"].as_array().unwrap();
        assert_eq!(steps.len(), 12);
        for (index, step) in steps.iter().enumerate() {
            assert_eq!(
                step["id"].as_str().unwrap(),
                format!("OPT-{:02}", index + 1)
            );
            assert!(root.join(step["owner"].as_str().unwrap()).is_file());
            assert!(!step["contract"].as_str().unwrap().is_empty());
            assert!(!step["bound"].as_str().unwrap().is_empty());
            let tests = step["tests"].as_array().unwrap();
            assert!(!tests.is_empty());
            for test in tests {
                let source =
                    std::fs::read_to_string(root.join(test["path"].as_str().unwrap())).unwrap();
                let cases = test["cases"].as_array().unwrap();
                assert!(!cases.is_empty());
                for case in cases {
                    assert!(source.contains(&format!("fn {}(", case.as_str().unwrap())));
                }
            }
        }
    }

    #[test]
    fn default_window_cache_reuses_rows_and_refreshes_transient_titles() {
        let mut windows = vec![test_window_info("codex - \u{280b} /project - Terminal")];
        let mut cache = helpers::DefaultWindowsCache::default();
        let first = cache.get(&windows, false);
        for _ in 0..100 {
            assert!(Arc::ptr_eq(&first, &cache.get(&windows, false)));
        }
        drop(first);
        let old = windows[0].clone();
        windows[0].title = "codex - \u{2819} /project - Terminal".into();
        cache.update(&[(old, windows[0].clone())]);
        assert_eq!(cache.get(&windows, false)[0].title, windows[0].title);
        windows.push(test_window_info("codex - /other - Terminal"));
        cache.invalidate();
        assert_eq!(cache.get(&windows, false).len(), 2);
    }

    #[test]
    fn cached_window_order_keeps_application_and_terminal_subgroup_rules() {
        let make = |id: &str, class: &str, program: &str, title: &str| {
            let mut window = test_window_info(title);
            window.id = id.into();
            window.class = class.into();
            window.active_process = Some(program.into());
            window.command_summary = Some(program.into());
            window
        };
        let windows = vec![
            make(
                "c2",
                "xfce4-terminal",
                "codex",
                "codex - \u{2819} z - Terminal",
            ),
            make("f", "xfce4-terminal", "fish", "fish - a - Terminal"),
            make("browser", "firefox", "firefox", "Browser"),
            make(
                "c1",
                "xfce4-terminal",
                "codex",
                "codex - \u{280b} a - Terminal",
            ),
        ];
        let mut cache = helpers::DefaultWindowsCache::default();
        assert_eq!(
            cache
                .get(&windows, false)
                .iter()
                .map(|w| w.id.as_str())
                .collect::<Vec<_>>(),
            ["browser", "f", "c1", "c2"]
        );
        let mut changed = windows.clone();
        changed[0].last_activated_at_ms = Some(999);
        cache.update(&[(windows[0].clone(), changed[0].clone())]);
        assert_eq!(cache.get(&changed, true)[0].id, "c2");
    }

    fn console_window(id: &str, program: &str, session: Option<&str>) -> WindowInfo {
        let mut window = test_window_info(&format!("{program} - {id} - Terminal"));
        window.id = id.into();
        window.active_process = Some(program.into());
        window.command_summary = Some(program.into());
        if let Some(session) = session {
            window.title = format!("tmux: {session} - {program}: /project - Terminal");
            window.tmux_pane = Some(applicationlauncher::tracker::LiveTmuxPane {
                client_pid: 123,
                session: applicationlauncher::tracker::TmuxSession {
                    socket_path: "/tmp/test-tmux.sock".into(),
                    session_name: session.into(),
                    ..Default::default()
                },
                pane_id: "%0".into(),
                pane_pid: 4320,
                process_pid: 4321,
                process_name: program.into(),
                cwd: "/project".into(),
                title: program.into(),
            });
        }
        window
    }

    #[test]
    fn console_application_groups_put_tmux_windows_before_regular_windows() {
        let windows = vec![
            console_window("codex-regular-z", "codex", None),
            console_window("htop-regular", "htop", None),
            console_window("codex-tmux-z", "codex", Some("z")),
            console_window("fish", "fish", None),
            console_window("codex-regular-a", "codex", None),
            console_window("codex-tmux-a", "codex", Some("a")),
            console_window("htop-tmux", "htop", Some("monitor")),
        ];
        let mut cache = helpers::DefaultWindowsCache::default();
        let rows = cache.get(&windows, false);
        assert_eq!(
            rows.iter()
                .map(|window| window.id.as_str())
                .collect::<Vec<_>>(),
            [
                "fish",
                "htop-tmux",
                "htop-regular",
                "codex-tmux-a",
                "codex-tmux-z",
                "codex-regular-a",
                "codex-regular-z"
            ]
        );
        assert!(Arc::ptr_eq(&rows, &cache.get(&windows, false)));
    }

    #[test]
    fn console_tmux_attachment_changes_invalidate_cached_window_order() {
        let mut windows = vec![
            console_window("a", "codex", None),
            console_window("z", "codex", None),
        ];
        let mut cache = helpers::DefaultWindowsCache::default();
        assert_eq!(cache.get(&windows, false)[0].id, "a");
        let old = windows[1].clone();
        windows[1].tmux_pane = console_window("z", "codex", Some("work")).tmux_pane;
        cache.update(&[(old, windows[1].clone())]);
        assert_eq!(cache.get(&windows, false)[0].id, "z");
        let old = windows[1].clone();
        windows[1].tmux_pane = None;
        cache.update(&[(old, windows[1].clone())]);
        assert_eq!(cache.get(&windows, false)[0].id, "a");
    }

    #[test]
    fn console_tmux_priority_does_not_override_recent_first_ordering() {
        let mut regular = console_window("regular", "codex", None);
        regular.last_activated_at_ms = Some(200);
        let mut tmux = console_window("tmux", "codex", Some("work"));
        tmux.last_activated_at_ms = Some(100);
        let windows = vec![tmux, regular];
        let mut cache = helpers::DefaultWindowsCache::default();
        assert_eq!(cache.get(&windows, true)[0].id, "regular");
        assert_eq!(cache.get(&windows, false)[0].id, "tmux");
    }

    #[test]
    fn incremental_documents_prepare_only_changed_entries_and_drop_removed_entries() {
        let mut windows = vec![test_window_info("first"), test_window_info("second")];
        windows[0].id = "first".into();
        windows[1].id = "second".into();
        let mut documents = Vec::new();
        let mut dirty = HashSet::new();
        assert_eq!(
            crate::search::update_window_search_documents(&windows, &mut documents, &mut dirty),
            2
        );
        let first_allocation = documents[0].values.as_ptr();
        windows[1].title = "changed".into();
        dirty.insert("second".into());
        assert_eq!(
            crate::search::update_window_search_documents(&windows, &mut documents, &mut dirty),
            1
        );
        assert_eq!(documents[0].values.as_ptr(), first_allocation);
        assert_eq!(documents[1].values[0].1, "changed");
        assert_eq!(
            crate::search::update_window_search_documents(&windows, &mut documents, &mut dirty),
            0
        );
        windows.remove(0);
        assert_eq!(
            crate::search::update_window_search_documents(&windows, &mut documents, &mut dirty),
            0
        );
        assert_eq!(documents.len(), 1);
        assert!(documents[0].key.ends_with("second"));
    }

    #[test]
    fn unicode_highlights_keep_all_occurrences_and_exact_overlap_precedence() {
        use fuzzy_rank::fields::fuzzy::MatchedFieldHighlight;
        let title = "\u{280b} caf\u{e9} | Whisper | WHISPER | \u{3bb}";
        let fields = [SearchField {
            priority: 0,
            value: "whisper",
        }];
        let highlights = [
            MatchedFieldHighlight {
                field_index: 0,
                ranges: vec![(0, 7, false)],
                focus_range: Some((0, 7)),
            },
            MatchedFieldHighlight {
                field_index: 0,
                ranges: vec![(0, 4, true)],
                focus_range: Some((0, 4)),
            },
            MatchedFieldHighlight {
                field_index: 9,
                ranges: vec![(0, usize::MAX, false)],
                focus_range: None,
            },
        ];
        let (ranges, focus) =
            crate::search::map_field_highlights_to_full_text(title, &fields, &highlights);
        assert_eq!(
            ranges
                .iter()
                .map(|(s, e, exact)| (&title[*s..*e], *exact))
                .collect::<Vec<_>>(),
            [
                ("Whis", true),
                ("per", false),
                ("WHIS", true),
                ("PER", false)
            ]
        );
        let first = title.find("Whisper").unwrap();
        assert_eq!(focus, Some((first, first + 4)));
    }

    #[test]
    fn virtual_rows_and_grids_render_only_viewport_and_preserve_geometry() {
        for (columns, tile, gap) in [(1, 20.0, 0.0), (4, 48.0, 10.0)] {
            let ctx = egui::Context::default();
            let mut rendered = 0;
            let output = ctx.run(
                egui::RawInput {
                    screen_rect: Some(egui::Rect::from_min_size(
                        egui::Pos2::ZERO,
                        egui::vec2(260.0, 230.0),
                    )),
                    ..Default::default()
                },
                |ctx| {
                    egui::CentralPanel::default().show(ctx, |ui| {
                        ui.spacing_mut().item_spacing = egui::vec2(gap, gap);
                        let area = egui::ScrollArea::vertical()
                            .max_height(200.0)
                            .vertical_scroll_offset(500.0)
                            .show_viewport(ui, |ui, viewport| {
                                let (range, centers) = helpers::virtual_items(
                                    ui, viewport, 400, columns, tile, gap, None,
                                );
                                assert!(range.start > 0);
                                assert!(range.len() < 60);
                                assert_eq!(centers.len(), 400);
                                assert!((centers[columns] - centers[0] - tile - gap).abs() < 0.01);
                                let mut render = |ui: &mut egui::Ui| {
                                    for index in range.clone() {
                                        helpers::virtual_item(
                                            ui,
                                            index,
                                            egui::vec2(
                                                if columns == 1 {
                                                    ui.available_width()
                                                } else {
                                                    tile
                                                },
                                                tile,
                                            ),
                                            |ui| {
                                                let (rect, _) = ui.allocate_exact_size(
                                                    egui::vec2(
                                                        if columns == 1 {
                                                            ui.available_width()
                                                        } else {
                                                            tile
                                                        },
                                                        tile,
                                                    ),
                                                    egui::Sense::click(),
                                                );
                                                assert!(
                                                    (rect.center().y - centers[index]).abs() < 0.1,
                                                    "wrong position for {index}: {rect:?}, {}",
                                                    centers[index]
                                                );
                                                rendered += 1;
                                            },
                                        );
                                    }
                                };
                                if columns == 1 {
                                    render(ui);
                                } else {
                                    ui.horizontal_wrapped(render);
                                }
                            });
                        assert!(
                            (area.content_size.y
                                - (400_usize.div_ceil(columns) as f32 * (tile + gap) - gap))
                                .abs()
                                < 1.0
                        );
                    });
                },
            );
            assert!(!output.shapes.is_empty());
            assert!(rendered < 60);
        }
    }

    #[test]
    fn virtual_item_ids_remain_stable_when_the_viewport_moves() {
        let ctx = egui::Context::default();
        let mut previous = HashMap::new();
        for offset in [0.0, 40.0, 0.0] {
            let mut ids = HashMap::new();
            let _ = ctx.run(
                egui::RawInput {
                    screen_rect: Some(egui::Rect::from_min_size(
                        egui::Pos2::ZERO,
                        egui::vec2(260.0, 230.0),
                    )),
                    ..Default::default()
                },
                |ctx| {
                    egui::CentralPanel::default().show(ctx, |ui| {
                        ui.spacing_mut().item_spacing.y = 0.0;
                        egui::ScrollArea::vertical()
                            .max_height(200.0)
                            .vertical_scroll_offset(offset)
                            .show_viewport(ui, |ui, viewport| {
                                let (range, _) =
                                    helpers::virtual_items(ui, viewport, 400, 1, 20.0, 0.0, None);
                                for index in range {
                                    let response = helpers::virtual_item(
                                        ui,
                                        index,
                                        egui::vec2(ui.available_width(), 20.0),
                                        |ui| {
                                            ui.allocate_response(
                                                egui::vec2(ui.available_width(), 20.0),
                                                egui::Sense::click(),
                                            )
                                        },
                                    );
                                    ids.insert(index, response.id);
                                }
                            });
                    });
                },
            );
            assert!(ids.contains_key(&5));
            if let Some(id) = previous.get(&5) {
                assert_eq!(*id, ids[&5]);
            }
            previous = ids;
        }
    }

    #[test]
    fn virtual_keyboard_selection_reaches_offscreen_and_partial_final_rows() {
        for columns in [1, 4] {
            let ctx = egui::Context::default();
            ctx.style_mut(|style| style.scroll_animation = egui::style::ScrollAnimation::none());
            let mut selection_visible = false;
            for frame in 0..3 {
                let _ = ctx.run(
                    egui::RawInput {
                        screen_rect: Some(egui::Rect::from_min_size(
                            egui::Pos2::ZERO,
                            egui::vec2(260.0, 230.0),
                        )),
                        ..Default::default()
                    },
                    |ctx| {
                        egui::CentralPanel::default().show(ctx, |ui| {
                            egui::ScrollArea::vertical()
                                .max_height(200.0)
                                .show_viewport(ui, |ui, viewport| {
                                    let (range, centers) = helpers::virtual_items(
                                        ui,
                                        viewport,
                                        403,
                                        columns,
                                        48.0,
                                        10.0,
                                        (frame == 0).then_some(402),
                                    );
                                    assert_eq!(centers.len(), 403);
                                    selection_visible |= range.contains(&402);
                                });
                        });
                    },
                );
            }
            assert!(
                selection_visible,
                "offscreen selection lost for {columns} columns"
            );
        }
    }

    #[test]
    fn deployment_notices_expire_after_exactly_three_seconds() {
        let now = Instant::now();
        let timer = ForegroundNoticeTimer::new(now);
        assert_eq!(timer.remaining(now), Some(Duration::from_secs(3)));
        assert_eq!(
            timer.remaining(now + Duration::from_millis(2999)),
            Some(Duration::from_millis(1))
        );
        assert_eq!(timer.remaining(now + Duration::from_secs(3)), None);
        assert_eq!(timer.remaining(now + Duration::from_secs(60)), None);
    }

    #[test]
    fn deployment_notice_timer_does_not_restart_on_focused_frames() {
        let now = Instant::now();
        let mut timer = ForegroundNoticeTimer::new(now);
        timer.update(now, true, false);
        timer.update(now + Duration::from_secs(2), true, false);
        assert_eq!(
            timer.remaining(now + Duration::from_secs(2)),
            Some(Duration::from_secs(1))
        );
        timer.update(now + Duration::from_secs(3), true, false);
        assert_eq!(timer.remaining(now + Duration::from_secs(3)), None);
    }

    #[test]
    fn deployment_notices_reappear_on_each_foreground_transition() {
        let now = Instant::now();
        let mut timer = ForegroundNoticeTimer::new(now);
        timer.update(now, true, false);
        for seconds in [10, 60, 3600] {
            let foreground_at = now + Duration::from_secs(seconds);
            timer.update(foreground_at - Duration::from_secs(1), false, false);
            assert_eq!(timer.remaining(foreground_at), None);
            timer.update(foreground_at, true, false);
            assert_eq!(timer.remaining(foreground_at), Some(Duration::from_secs(3)));
            assert_eq!(
                timer.remaining(foreground_at + Duration::from_secs(3)),
                None
            );
        }
    }

    #[test]
    fn deployment_notices_reappear_on_shortcut_relaunch_even_if_already_focused() {
        let now = Instant::now();
        let mut timer = ForegroundNoticeTimer::new(now);
        timer.update(now, true, false);
        let relaunch_at = now + Duration::from_secs(30);
        timer.update(relaunch_at, true, true);
        assert_eq!(timer.remaining(relaunch_at), Some(Duration::from_secs(3)));
        timer.update(relaunch_at + Duration::from_secs(3), true, false);
        assert_eq!(timer.remaining(relaunch_at + Duration::from_secs(3)), None);
    }

    #[test]
    fn deployment_notices_wait_for_actual_focus_after_delayed_foreground_request() {
        let now = Instant::now();
        let mut timer = ForegroundNoticeTimer::new(now);
        timer.update(now, false, true);
        let focused_at = now + Duration::from_secs(10);
        timer.update(focused_at, false, false);
        assert_eq!(timer.remaining(focused_at), None);
        timer.update(focused_at, true, false);
        assert_eq!(timer.remaining(focused_at), Some(Duration::from_secs(3)));
    }

    #[test]
    fn open_window_count_is_small_muted_and_does_not_take_search_focus() {
        let ctx = egui::Context::default();
        for count in [0, 1, 9, 10, 99, 100, 1000] {
            let output = ctx.run(egui::RawInput::default(), |ctx| {
                egui::CentralPanel::default().show(ctx, |ui| {
                    let (label, width) = super::super::view::open_window_count_label(ui, count);
                    let response = ui.add(label);
                    assert!(!response.sense.is_focusable());
                    assert!(!response.sense.senses_click());
                    assert!(!response.sense.senses_drag());
                    assert!((response.rect.width() - width).abs() < 1.0);
                });
            });
            let text = output
                .shapes
                .iter()
                .find_map(|shape| match &shape.shape {
                    egui::Shape::Text(text) if text.galley.job.text == count.to_string() => {
                        Some(text)
                    }
                    _ => None,
                })
                .expect("the full window count should be painted");
            let format = &text.galley.job.sections[0].format;
            assert_eq!(format.font_id.size, 12.0);
            assert_eq!(format.color, egui::Color32::from_gray(140));
        }
    }

    #[test]
    fn search_bar_controls_keep_symmetric_padding_without_overflow() {
        for scale in [1.0, 1.5, 2.0] {
            let ctx = egui::Context::default();
            ctx.set_pixels_per_point(scale);
            for width in [320.0, 560.0, 960.0, 1440.0] {
                for count in [0, 84, 9999] {
                    for mode in [LauncherMode::Windows, LauncherMode::Apps] {
                        for mut query in [String::new(), "long search query ".repeat(30)] {
                            let _ = ctx.run(
                                egui::RawInput {
                                    screen_rect: Some(egui::Rect::from_min_size(
                                        egui::Pos2::ZERO,
                                        egui::vec2(width, 200.0),
                                    )),
                                    ..Default::default()
                                },
                                |ctx| {
                                    egui::CentralPanel::default().show(ctx, |ui| {
                                        let available = ui.available_rect_before_wrap();
                                        let bar = super::super::view::search_bar(
                                            ui, &mut query, mode, count, false,
                                        );
                                        let rect = bar.response.rect;
                                        let controls = bar.inner;
                                        assert!(
                                            rect.right() <= available.right() + 1.0,
                                            "header overflow: {rect:?}, available={available:?}, scale={scale}, count={count}"
                                        );
                                        let left_padding = controls.icon_rect.left() - rect.left();
                                        let right_padding =
                                            rect.right() - controls.settings.rect.right();
                                        assert!((left_padding - right_padding).abs() <= 1.0);
                                        assert!(left_padding >= 12.0 && right_padding >= 12.0);
                                        let widgets = [
                                            controls.icon_rect,
                                            controls.search.rect,
                                            controls.count_rect,
                                            controls.ordering.rect,
                                            controls.history.rect,
                                            controls.settings.rect,
                                        ];
                                        for pair in widgets.windows(2) {
                                            assert!(
                                                pair[0].right() <= pair[1].left(),
                                                "header widgets overlap: {pair:?}"
                                            );
                                        }
                                    });
                                },
                            );
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn search_bar_preserves_text_input_and_control_clicks() {
        let ctx = egui::Context::default();
        let render = |query: &mut String, events, focus_search| {
            let mut response = None;
            let _ = ctx.run(
                egui::RawInput {
                    screen_rect: Some(egui::Rect::from_min_size(
                        egui::Pos2::ZERO,
                        egui::vec2(960.0, 200.0),
                    )),
                    events,
                    ..Default::default()
                },
                |ctx| {
                    egui::CentralPanel::default().show(ctx, |ui| {
                        let bar = super::super::view::search_bar(
                            ui,
                            query,
                            LauncherMode::Windows,
                            84,
                            false,
                        );
                        if focus_search {
                            bar.inner.search.request_focus();
                        }
                        response = Some(bar.inner);
                    });
                },
            );
            response.unwrap()
        };
        let mut query = String::new();
        render(&mut query, Vec::new(), true);
        let typed = render(&mut query, vec![egui::Event::Text("codex".into())], false);
        assert_eq!(query, "codex");
        assert!(typed.search.changed());
        assert!(typed.search.has_focus());
        for (index, pos) in [
            typed.ordering.rect.center(),
            typed.history.rect.center(),
            typed.settings.rect.center(),
        ]
        .into_iter()
        .enumerate()
        {
            for pressed in [true, false] {
                let response = render(
                    &mut query,
                    vec![
                        egui::Event::PointerMoved(pos),
                        egui::Event::PointerButton {
                            pos,
                            button: egui::PointerButton::Primary,
                            pressed,
                            modifiers: egui::Modifiers::NONE,
                        },
                    ],
                    false,
                );
                if !pressed {
                    for (button_index, button) in
                        [response.ordering, response.history, response.settings]
                            .into_iter()
                            .enumerate()
                    {
                        assert_eq!(button.clicked(), button_index == index);
                    }
                }
            }
        }
    }

    #[test]
    fn application_scrollbar_gutter_keeps_tiles_clear_and_columns_stable() {
        for scale in [1.0, 1.5, 2.0] {
            for width in [320.0, 367.0, 481.0, 980.0] {
                for tile in [32.0, 48.0, 72.0] {
                    let ctx = egui::Context::default();
                    ctx.set_pixels_per_point(scale);
                    let _ = ctx.run(
                        egui::RawInput {
                            screen_rect: Some(egui::Rect::from_min_size(
                                egui::Pos2::ZERO,
                                egui::vec2(width, 220.0),
                            )),
                            ..Default::default()
                        },
                        |_| {},
                    );
                    let mut first_columns = None;
                    let mut checked_bar = false;
                    for frame in 0..8 {
                        let _ = ctx.run(
                            egui::RawInput {
                                screen_rect: Some(egui::Rect::from_min_size(
                                    egui::Pos2::ZERO,
                                    egui::vec2(width, 220.0),
                                )),
                                time: Some(frame as f64 / 10.0),
                                events: vec![egui::Event::PointerMoved(egui::pos2(width - 12.0, 90.0))],
                                ..Default::default()
                            },
                            |ctx| {
                                egui::CentralPanel::default().show(ctx, |ui| {
                                    helpers::compact_panel_scrollbars(ui);
                                    let mut tiles = Vec::new();
                                    let area = egui::ScrollArea::vertical()
                                        .auto_shrink([false, true])
                                        .max_height(180.0)
                                        .show_viewport(ui, |ui, viewport| {
                                            let available_width = ui.available_width();
                                            helpers::application_scroll_content(ui, viewport);
                                            assert!((available_width - ui.available_width() - 6.0).abs() <= 1.0);
                                            ui.spacing_mut().item_spacing = egui::vec2(10.0, 10.0);
                                            let columns = helpers::grid_columns(ui.available_width(), tile, 10.0);
                                            assert_eq!(*first_columns.get_or_insert(columns), columns);
                                            let (visible, _) = helpers::virtual_items(ui, viewport, 500, columns, tile, 10.0, None);
                                            ui.horizontal_wrapped(|ui| {
                                                for index in visible {
                                                    helpers::virtual_item(ui, index, egui::vec2(tile, tile), |ui| {
                                                        let (rect, _) = ui.allocate_exact_size(egui::vec2(tile, tile), egui::Sense::click());
                                                        tiles.push(rect);
                                                    });
                                                }
                                            });
                                        });
                                    if let Some(bar) = ctx.read_response(area.id.with(1_usize)) {
                                        assert!(bar.rect.width() <= 4.0 + 1.0 / scale);
                                        for tile in tiles {
                                            assert!(
                                                tile.right() <= bar.rect.left() - 1.0,
                                                "scrollbar overlaps tile: {tile:?}, bar={:?}, scale={scale}",
                                                bar.rect
                                            );
                                        }
                                        checked_bar = true;
                                    }
                                });
                            },
                        );
                    }
                    assert!(
                        checked_bar,
                        "overflowing grids must retain a working scrollbar"
                    );
                }
            }
        }
    }

    #[test]
    fn both_launcher_panels_keep_scrollbars_narrow_when_hovered_and_dragged() {
        let ctx = egui::Context::default();
        let mut hovered = [false; 2];
        let mut dragged = [false; 2];
        let mut bars: [Option<egui::Rect>; 2] = [None; 2];
        for frame in 0..12 {
            let index = usize::from(frame >= 6);
            let x = bars[index].map_or(0.0, |bar| bar.center().x);
            let mut events = vec![egui::Event::PointerMoved(egui::pos2(x, 35.0))];
            if frame == 3 || frame == 9 {
                events.push(egui::Event::PointerButton {
                    pos: egui::pos2(x, 35.0),
                    button: egui::PointerButton::Primary,
                    pressed: true,
                    modifiers: egui::Modifiers::NONE,
                });
            } else if frame == 4 || frame == 10 {
                events[0] = egui::Event::PointerMoved(egui::pos2(x, 60.0));
            } else if frame == 5 || frame == 11 {
                events.push(egui::Event::PointerButton {
                    pos: egui::pos2(x, 60.0),
                    button: egui::PointerButton::Primary,
                    pressed: false,
                    modifiers: egui::Modifiers::NONE,
                });
            }
            let _ = ctx.run(
                egui::RawInput {
                    screen_rect: Some(egui::Rect::from_min_size(
                        egui::Pos2::ZERO,
                        egui::vec2(600.0, 240.0),
                    )),
                    time: Some(frame as f64 / 10.0),
                    events,
                    ..Default::default()
                },
                |ctx| {
                    egui::CentralPanel::default().show(ctx, |ui| {
                        helpers::compact_panel_scrollbars(ui);
                        ui.columns(2, |panes| {
                            for (index, ui) in panes.iter_mut().enumerate() {
                                let area = egui::ScrollArea::vertical()
                                    .id_salt(index)
                                    .auto_shrink([false, true])
                                    .max_height(180.0)
                                    .show_viewport(ui, |ui, viewport| {
                                        if index == 1 {
                                            helpers::application_scroll_content(ui, viewport);
                                        }
                                        ui.set_height(1000.0);
                                    });
                                if let Some(bar) = ctx.read_response(area.id.with(1_usize)) {
                                    assert!(bar.rect.width() <= 4.0);
                                    bars[index] = Some(bar.rect);
                                    hovered[index] |= bar.hovered();
                                    dragged[index] |= bar.dragged();
                                }
                            }
                        });
                    });
                },
            );
        }
        assert_eq!(hovered, [true, true]);
        assert_eq!(dragged, [true, true]);
    }

    #[test]
    fn application_panel_status_is_centered_inside_the_pane_after_resizing() {
        for loading in [false, true] {
            for scale in [1.0, 1.5, 2.0] {
                let ctx = egui::Context::default();
                ctx.set_pixels_per_point(scale);
                for width in [978.0, 480.0, 160.0, 1400.0] {
                    for _ in 0..3 {
                        let mut measured = None;
                        let _ = ctx.run(
                            egui::RawInput {
                                screen_rect: Some(egui::Rect::from_min_size(
                                    egui::Pos2::ZERO,
                                    egui::vec2(width, 380.0),
                                )),
                                ..Default::default()
                            },
                            |ctx| {
                                egui::CentralPanel::default().show(ctx, |ui| {
                                    ui.spacing_mut().item_spacing.x = 0.0;
                                    ui.columns(2, |panes| {
                                        panes[1].vertical(|ui| {
                                            egui::ScrollArea::vertical()
                                                .id_salt("apps_side_panel_scroll")
                                                .max_height(300.0)
                                                .show_viewport(ui, |ui, _| {
                                                    let pane = ui.max_rect();
                                                    let response =
                                                        helpers::application_panel_status(
                                                            ui, loading,
                                                        );
                                                    measured =
                                                        Some((pane, response.rect, ui.clip_rect()));
                                                });
                                        });
                                    });
                                });
                            },
                        );
                        let (pane, label, clip) = measured.unwrap();
                        assert!(
                            (label.center().x - pane.center().x).abs() <= 1.0,
                            "status is not centered: pane={pane:?}, label={label:?}, loading={loading}, scale={scale}"
                        );
                        assert!(
                            clip.contains_rect(label),
                            "status text should not be clipped"
                        );
                        assert!(label.top() >= pane.top() + 20.0);
                    }
                }
            }
        }
    }

    #[test]
    fn application_icon_tooltip_keeps_the_full_name_on_one_line_in_narrow_space() {
        for name in ["Tixati", "Telegram Desktop", "Firefox Web Browser"] {
            let ctx = egui::Context::default();
            ctx.style_mut(|style| style.spacing.tooltip_width = 32.0);
            let mut painted = None;
            for frame in 0..4 {
                let output = ctx.run(
                    egui::RawInput {
                        screen_rect: Some(egui::Rect::from_min_size(
                            egui::Pos2::ZERO,
                            egui::vec2(500.0, 760.0),
                        )),
                        time: Some(frame as f64 / 60.0),
                        events: vec![egui::Event::PointerMoved(egui::pos2(449.0, 224.0))],
                        ..Default::default()
                    },
                    |ctx| {
                        egui::CentralPanel::default().show(ctx, |ui| {
                            let response = ui.interact(
                                egui::Rect::from_min_size(
                                    egui::pos2(425.0, 200.0),
                                    egui::vec2(48.0, 48.0),
                                ),
                                ui.id().with("application_icon"),
                                egui::Sense::hover(),
                            );
                            show_immediate_icon_tooltip(&response, name);
                        });
                    },
                );
                painted = output.shapes.iter().find_map(|shape| match &shape.shape {
                    egui::Shape::Text(text) if text.galley.job.text == name => Some((
                        text.galley.clone(),
                        text.visual_bounding_rect(),
                        shape.clip_rect,
                    )),
                    _ => None,
                });
            }
            let (galley, bounds, clip_rect) =
                painted.expect("hovering an application should paint its full name");
            assert_eq!(galley.rows.len(), 1, "tooltip should not wrap {name:?}");
            assert_eq!(galley.rows[0].glyphs.len(), name.chars().count());
            assert!(
                clip_rect.contains_rect(bounds),
                "tooltip should not clip {name:?}"
            );
            assert!(bounds.min.x >= 0.0 && bounds.max.x <= 500.0);
        }
    }

    #[test]
    fn periodic_snapshot_labels_identify_the_tier_and_capture_time() {
        let mut snapshot = applicationlauncher::tracker::SnapshotSummary {
            id: 1,
            name: None,
            kind: "hourly".into(),
            created_at_ms: 1_672_531_200_000,
            window_count: 50,
            daemon_version: None,
            daemon_build_id: None,
        };
        assert_eq!(snapshot_label(&snapshot), "Hourly 01-01-2023 00:00 UTC");
        snapshot.created_at_ms += 3_600_000;
        assert_eq!(snapshot_label(&snapshot), "Hourly 01-01-2023 01:00 UTC");
        snapshot.kind = "recent".into();
        assert_eq!(snapshot_label(&snapshot), "5-minute 01-01-2023 01:00 UTC");
        snapshot.created_at_ms += 300_000;
        assert_eq!(snapshot_label(&snapshot), "5-minute 01-01-2023 01:05 UTC");
        snapshot.kind = "named".into();
        snapshot.name = Some("Before reconstruction".into());
        assert_eq!(snapshot_label(&snapshot), "Before reconstruction");
        assert_eq!(format_activation_time(None), "Not recorded yet");
        assert!(
            format_activation_time(Some(1_672_531_200_123))
                .starts_with("01-01-2023 00:00:00.123 UTC (")
        );
    }

    #[test]
    fn display_dates_use_day_month_year_without_changing_time_or_calendar_boundaries() {
        for (timestamp, expected) in [
            (0, "01-01-1970 00:00:00.000"),
            (-1, "31-12-1969 23:59:59.999"),
            (1_709_164_800_000, "29-02-2024 00:00:00.000"),
            (1_793_279_045_006, "29-10-2026 13:04:05.006"),
        ] {
            assert_eq!(format_utc_timestamp(timestamp), expected);
        }
    }

    #[test]
    fn snapshot_daemon_labels_show_the_saved_producer_and_accept_legacy_responses() {
        let mut snapshot: applicationlauncher::tracker::SnapshotSummary = serde_json::from_str(
            r#"{"id":1,"name":null,"kind":"recent","created_at_ms":123,"window_count":50}"#,
        )
        .unwrap();
        assert_eq!(snapshot.daemon_version, None);
        assert_eq!(snapshot.daemon_build_id, None);
        assert_eq!(
            snapshot_daemon_label(&snapshot),
            "Daemon version not recorded"
        );

        snapshot.daemon_version = Some("0.3.0".into());
        snapshot.daemon_build_id =
            Some("0.3.0-release-x86_64-unknown-linux-gnu-0123456789abcdef".into());
        assert_eq!(
            snapshot_daemon_label(&snapshot),
            "Daemon 0.3.0 - build 0123456789abcdef"
        );
        let encoded = serde_json::to_string(&snapshot).unwrap();
        let decoded =
            serde_json::from_str::<applicationlauncher::tracker::SnapshotSummary>(&encoded)
                .unwrap();
        assert_eq!(decoded, snapshot);

        snapshot.daemon_build_id = None;
        assert_eq!(snapshot_daemon_label(&snapshot), "Daemon 0.3.0");
        snapshot.daemon_version = Some(" ".into());
        snapshot.daemon_build_id = Some(String::new());
        assert_eq!(
            snapshot_daemon_label(&snapshot),
            "Daemon version not recorded"
        );
    }

    fn test_window_info(title: &str) -> WindowInfo {
        WindowInfo {
            id: "test-window".to_string(),
            title: title.to_string(),
            raw_title: title.to_string(),
            class: "xfce4-terminal".to_string(),
            desktop_file_name: Some("xfce4-terminal.desktop".to_string()),
            minimized: Some(false),
            demands_attention: false,
            icon_path: None,
            active_process: Some("codex".to_string()),
            exe_path: Some(PathBuf::from("/usr/bin/xfce4-terminal")),
            cwd_path: Some(PathBuf::from("/home/lewis/Dev/applicationlauncher")),
            command_line: Some("codex resume".to_string()),
            command_summary: Some("codex resume".to_string()),
            geometry: Some((0, 0, 800, 600)),
            process_chain: Vec::new(),
            tmux_pane: None,
            pid: Some(1234),
            last_activated_at_ms: Some(0),
            activation_sequence: 1,
        }
    }

    #[test]
    fn update_window_targets_the_terminal_owner_not_its_foreground_application_or_tmux_server() {
        for program in ["codex", "pi", "tmux", "fish", "bash"] {
            for session in [None, Some("work")] {
                let mut window = console_window("exact-window-id", program, session);
                window.exe_path = Some("/build/xfce4-terminal (deleted)".into());
                match super::super::terminal_maintenance::window_update_target(&window) {
                    Some(InfoUpdateTarget::TerminalWindow(window)) => {
                        assert_eq!(window, "exact-window-id");
                    }
                    other => panic!("expected a terminal-owner confirmation target, got {other:?}"),
                }
            }
        }
        let mut window = test_window_info("pi - Terminal");
        window.exe_path = None;
        assert!(super::super::terminal_maintenance::window_update_target(&window).is_some());
    }

    #[test]
    fn update_window_is_unavailable_for_unsupported_owners_and_invalid_window_identities() {
        for invalid in [
            "class",
            "executable",
            "missing-pid",
            "invalid-pid",
            "window-id",
        ] {
            let mut window = test_window_info("xfce4-terminal - codex - pi");
            match invalid {
                "class" => window.class = "firefox".into(),
                "executable" => window.exe_path = Some("/usr/bin/firefox".into()),
                "missing-pid" => window.pid = None,
                "invalid-pid" => window.pid = Some(1),
                "window-id" => window.id.clear(),
                _ => unreachable!(),
            }
            assert!(
                super::super::terminal_maintenance::window_update_target(&window).is_none(),
                "{invalid}"
            );
        }
    }

    #[test]
    fn update_window_menu_item_requires_the_shared_confirmation_and_keeps_open_independent() {
        fn render(
            ctx: &egui::Context,
            window: &WindowInfo,
            events: Vec<egui::Event>,
        ) -> (egui::FullOutput, Option<PopupEvent>, bool) {
            let mut actions = (None, false);
            let output = ctx.run(
                egui::RawInput {
                    screen_rect: Some(egui::Rect::from_min_size(
                        egui::Pos2::ZERO,
                        egui::vec2(640.0, 300.0),
                    )),
                    events,
                    ..Default::default()
                },
                |ctx| {
                    let mut target = None;
                    egui::CentralPanel::default().show(ctx, |ui| {
                        actions.1 = ui.button("Open window").clicked();
                        target = super::super::view::window_update_action(ui, window);
                    });
                    actions.0 = crate::popups::show_window_update_dialog(ctx, target);
                },
            );
            (output, actions.0, actions.1)
        }
        let button = |output: &egui::FullOutput, label: &str| {
            output
                .shapes
                .iter()
                .find_map(|shape| match &shape.shape {
                    egui::Shape::Text(text) if text.galley.job.text == label => {
                        Some(text.pos + text.galley.rect.center().to_vec2())
                    }
                    _ => None,
                })
                .unwrap()
        };
        let click = |pos| {
            vec![
                egui::Event::PointerMoved(pos),
                egui::Event::PointerButton {
                    pos,
                    button: egui::PointerButton::Primary,
                    pressed: true,
                    modifiers: egui::Modifiers::NONE,
                },
                egui::Event::PointerButton {
                    pos,
                    button: egui::PointerButton::Primary,
                    pressed: false,
                    modifiers: egui::Modifiers::NONE,
                },
            ]
        };
        for (supported, choice) in [
            (false, "unsupported"),
            (true, "Update this window"),
            (true, "Review all outdated"),
            (true, "Cancel"),
            (true, "Escape"),
            (true, "Enter"),
        ] {
            let ctx = egui::Context::default();
            let mut window = test_window_info("tmux - codex - Terminal");
            if !supported {
                window.class = "firefox".into();
            }
            for _ in 0..2 {
                let (_, update, open) = render(&ctx, &window, vec![]);
                assert!(update.is_none() && !open);
            }
            let (output, _, _) = render(&ctx, &window, vec![]);
            let update = button(&output, "Update window");
            let open = button(&output, "Open window");
            assert!(open.y < update.y);
            let (output, event, opened) = render(&ctx, &window, click(update));
            assert!(
                event.is_none() && !opened,
                "the opening click must never start an update"
            );
            if supported {
                assert!(crate::popups::window_update_dialog_is_open(&ctx));
                assert!(super::super::view::launcher_modal_open(&ctx));
                let mut dialog = output.clone();
                for _ in 0..3 {
                    let (output, event, opened) = render(&ctx, &window, vec![]);
                    assert!(event.is_none() && !opened);
                    dialog = output;
                }
                for label in [
                    "Update Xfce Terminal?",
                    "Cancel",
                    "Update this window",
                    "Review all outdated",
                ] {
                    button(&dialog, label);
                }
                assert!(dialog.shapes.iter().any(|shape| matches!(&shape.shape,
                    egui::Shape::Text(text) if text.galley.job.text.contains("Review opens a preview"))));
                let events = match choice {
                    "Escape" | "Enter" => vec![egui::Event::Key {
                        key: if choice == "Escape" {
                            egui::Key::Escape
                        } else {
                            egui::Key::Enter
                        },
                        physical_key: None,
                        pressed: true,
                        repeat: false,
                        modifiers: egui::Modifiers::NONE,
                    }],
                    label => click(button(&dialog, label)),
                };
                let (_, event, opened) = render(&ctx, &window, events);
                assert!(!opened);
                match (choice, event) {
                    ("Update this window", Some(PopupEvent::UpdateTerminalWindow { window, info })) => {
                        assert_eq!(window, "test-window");
                        assert_eq!(info, egui::ViewportId::ROOT);
                    }
                    ("Review all outdated", Some(PopupEvent::UpdateTerminalWindows { info })) => {
                        assert_eq!(info, egui::ViewportId::ROOT)
                    }
                    ("Cancel" | "Escape" | "Enter", None) => {}
                    (_, event) => panic!("unexpected action for {choice}: {event:?}"),
                }
                assert!(!crate::popups::window_update_dialog_is_open(&ctx));
                for _ in 0..3 {
                    let (_, event, opened) = render(&ctx, &window, vec![]);
                    assert!(event.is_none() && !opened);
                }
            } else {
                assert!(!crate::popups::window_update_dialog_is_open(&ctx));
            }
            assert!(ctx.memory(|memory| memory.top_modal_layer().is_none()));
            assert!(
                output
                    .viewport_output
                    .keys()
                    .all(|id| *id == egui::ViewportId::ROOT)
            );
            let (_, event, opened) = render(&ctx, &window, click(open));
            assert!(event.is_none() && opened);
        }
    }

    #[test]
    fn window_version_rows_preserve_loading_and_unknown_build_status() {
        let rows = |version, pending| {
            super::super::popups::process_version_rows("Application", version, pending)
        };
        assert!(rows(None, true).iter().all(|row| row.value == "Loading..."));
        assert!(rows(None, false).iter().all(|row| row.value
            == match row.label.as_str() {
                "Application languages (on disk)" => "Unknown",
                _ => "Unavailable",
            }));
        let version = crate::windows::versions::ProcessVersion {
            uncompiled_changes: Some("Unknown (no supported local build metadata)".into()),
            ..Default::default()
        };
        let rows = rows(Some(&version), false);
        assert_eq!(rows.len(), 8);
        assert!(!rows.iter().any(|row| row.label == "Build system (on disk)"));
        assert!(
            !rows
                .iter()
                .any(|row| row.label.to_ascii_lowercase().contains("version source"))
        );
        assert!(
            rows.iter()
                .find(|row| row.label == "Uncompiled changes")
                .unwrap()
                .value
                .starts_with("Unknown")
        );
        assert!(
            rows.iter()
                .all(|row| !row.separator_before && row.binary_is_current.is_none())
        );
    }

    #[test]
    fn native_info_rows_keep_all_running_identity_before_installation_metadata() {
        let version = crate::windows::versions::ProcessVersion {
            package_target: Some(crate::windows::versions::PackageTarget {
                name: "test-application".into(),
                inferred: false,
            }),
            ..Default::default()
        };
        for role in ["Application", "Runtime"] {
            for (version, pending) in [(None, true), (None, false), (Some(&version), false)] {
                let rows = super::super::popups::process_version_rows(role, version, pending);
                let mut expected = vec![
                    "Executable Version (ELF build ID)",
                    "Type",
                    "Capabilities",
                    "Description",
                    "Application languages (on disk)",
                    "Uncompiled changes",
                ];
                expected.push("Latest version on disk (ELF build ID)");
                if pending {
                    expected.push("Package");
                }
                if version.is_some() {
                    expected.push("Latest version (Pacman/AUR)");
                }
                expected.push("Launch chain");
                assert_eq!(
                    rows.iter()
                        .map(|row| row.label.as_str())
                        .collect::<Vec<_>>(),
                    expected
                );
            }
        }
    }

    #[test]
    fn unavailable_running_process_rows_keep_package_metadata_and_explain_the_missing_fields() {
        let version = crate::windows::versions::ProcessVersion {
            running_unavailable: Some("process exited before inspection"),
            installation: Some("[PDP] Pacman Dependency (Package-managed)".into()),
            package: Some("bubblewrap 0.11.2-1.1".into()),
            latest_version: Some("bubblewrap 0.11.2".into()),
            latest_build_id: Some("on-disk-build-id".into()),
            progs_metadata: crate::windows::versions::ProgsMetadata {
                capabilities: Some("CLI".into()),
                description: Some("Unprivileged sandboxing tool".into()),
                ..Default::default()
            },
            ..Default::default()
        };
        let rows = super::super::popups::process_version_rows("Application", Some(&version), false);
        let value = |label: &str| &rows.iter().find(|row| row.label == label).unwrap().value;
        assert_eq!(
            value("Executable Version (ELF build ID)"),
            "Unavailable (process exited before inspection)"
        );
        assert_eq!(value("Description"), "Unprivileged sandboxing tool");
        assert_eq!(value("Capabilities"), "CLI");
        assert_eq!(value("Package"), "bubblewrap 0.11.2-1.1");
        assert_eq!(
            value("Latest version on disk (ELF build ID)"),
            "bubblewrap 0.11.2 (on-disk-build-id)"
        );
        assert!(rows.iter().all(|row| row.binary_is_current.is_none()));
    }

    #[test]
    fn progs_capabilities_and_description_are_non_searchable_application_metadata() {
        let version = crate::windows::versions::ProcessVersion {
            progs_metadata: crate::windows::versions::ProgsMetadata {
                capabilities: Some(
                    "GUI \u{00b7} CLI  \u{2022}  Primary role: GUI application".into(),
                ),
                description: Some("A cross-platform, GPU-accelerated terminal emulator".into()),
                ..Default::default()
            },
            ..Default::default()
        };
        for role in ["Application", "Node.js runtime"] {
            let rows = super::super::popups::process_version_rows(role, Some(&version), false);
            for (suffix, expected) in [
                (
                    "capabilities",
                    "GUI \u{00b7} CLI  \u{2022}  Primary role: GUI application",
                ),
                (
                    "description",
                    "A cross-platform, GPU-accelerated terminal emulator",
                ),
            ] {
                let row = rows
                    .iter()
                    .find(|row| {
                        row.label == super::super::popups::info_metadata_label(role, suffix)
                    })
                    .unwrap();
                assert_eq!(row.value, expected);
                assert!(!row.separator_before && row.binary_is_current.is_none());
            }
        }
    }

    #[test]
    fn only_running_version_carries_freshness_without_a_separate_status_row() {
        for role in ["Application", "Node.js runtime"] {
            for current in [Some(true), Some(false), None] {
                for build_id in [
                    Some("6e689278f21a31797320afd5269395c09d75e390"),
                    None,
                    Some(""),
                ] {
                    let version = crate::windows::versions::ProcessVersion {
                        build_id: build_id.map(String::from),
                        latest_build_id: Some("on-disk-build-id".into()),
                        running_latest_binary: current,
                        ..Default::default()
                    };
                    let rows =
                        super::super::popups::process_version_rows(role, Some(&version), false);
                    assert!(!rows.iter().any(|row| row.label.ends_with("latest binary")));
                    let running_index = rows
                        .iter()
                        .position(|row| {
                            row.label
                                == super::super::popups::info_metadata_label(
                                    role,
                                    "Executable Version (ELF build ID)",
                                )
                        })
                        .unwrap();
                    let running = &rows[running_index];
                    let latest_label = super::super::popups::info_metadata_label(
                        role,
                        "Latest version on disk (ELF build ID)",
                    );
                    let latest = rows.iter().find(|row| row.label == latest_label).unwrap();
                    assert_eq!(
                        running.binary_is_current,
                        build_id.filter(|id| !id.is_empty()).and(current)
                    );
                    assert_eq!(latest.binary_is_current, None);
                    assert!(
                        rows.iter()
                            .filter(|row| row.label != running.label)
                            .all(|row| row.binary_is_current.is_none())
                    );
                }
            }
        }
    }

    #[test]
    fn on_disk_versions_stay_neutral_for_all_build_ids_and_comparisons() {
        for build_id in [None, Some(""), Some(" "), Some("installed-build-id")] {
            for unavailable in [false, true] {
                for current in [Some(true), Some(false), None] {
                    let version = crate::windows::versions::ProcessVersion {
                        latest_build_id: build_id.map(String::from),
                        running_latest_binary: current,
                        running_unavailable: unavailable.then_some("process changed"),
                        ..Default::default()
                    };
                    let rows = super::super::popups::process_version_rows(
                        "Application",
                        Some(&version),
                        false,
                    );
                    let latest = rows
                        .iter()
                        .find(|row| row.label == "Latest version on disk (ELF build ID)")
                        .unwrap();
                    assert_eq!(latest.binary_is_current, None);
                }
            }
        }
    }

    #[test]
    fn repository_version_rows_are_separate_from_running_installed_and_on_disk_versions() {
        let mut version = crate::windows::versions::ProcessVersion {
            version: Some("running binary".into()),
            latest_version: Some("on disk binary".into()),
            installation: Some("[PEP] Pacman Explicit (Package-managed)".into()),
            package_target: Some(crate::windows::versions::PackageTarget {
                name: "xfce4-terminal".into(),
                inferred: false,
            }),
            ..Default::default()
        };
        let pending =
            super::super::popups::process_version_rows("Application", Some(&version), false);
        assert!(
            pending
                .iter()
                .any(|row| row.label == "Latest version (Pacman/AUR)"
                    && row.value == "Checking available package version...")
        );
        version.latest_package_version = Some(crate::windows::versions::available_package_fixture(
            PackageVersionSource::Pacman,
            "extra/xfce4-terminal 1.2.0-1",
        ));
        let rows = super::super::popups::process_version_rows("Application", Some(&version), false);
        assert!(
            rows.iter()
                .any(|row| row.label == "Executable Version (ELF build ID)"
                    && row.value == "running binary (Unavailable)")
        );
        assert!(
            rows.iter()
                .any(|row| row.label == "Latest version on disk (ELF build ID)"
                    && row.value == "on disk binary (Unavailable)")
        );
        let repository = rows
            .iter()
            .find(|row| row.label == "Latest package (in last Pacman sync)")
            .unwrap();
        assert_eq!(
            repository.value,
            version.latest_package_version.unwrap().display()
        );
        assert!(repository.binary_is_current.is_none());
    }

    #[test]
    fn original_local_version_rows_omit_unrelated_package_information() {
        for installation in [
            "[DEV] DEV (User-managed)",
            "[NET] npm Explicit Tool (Toolchain-managed)",
        ] {
            let version = crate::windows::versions::ProcessVersion {
                installation: Some(installation.into()),
                version: Some("running version".into()),
                latest_version: Some("local on-disk version".into()),
                uncompiled_changes: Some("Yes".into()),
                latest_package_version: Some("No exact Pacman/AUR package found: progs".into()),
                ..Default::default()
            };
            for role in ["Application", "Runtime"] {
                let rows = super::super::popups::process_version_rows(role, Some(&version), false);
                assert!(
                    !rows
                        .iter()
                        .any(|row| row.label.contains("Latest package version")
                            || row.label.contains("update source")
                            || row.value.contains("No exact Pacman/AUR"))
                );
                assert!(
                    rows.iter()
                        .any(|row| row.value == "local on-disk version (Unavailable)")
                );
                assert!(rows.iter().any(|row| row.label
                    == super::super::popups::info_metadata_label(role, "uncompiled changes")
                    && row.value == "Yes"));
            }
        }
    }

    #[test]
    fn fork_and_clone_version_rows_retain_upstream_package_comparisons() {
        for installation in [
            "[FRK] Fork (User-managed)",
            "[CLO] Git Clone (External source)",
        ] {
            let mut version = crate::windows::versions::ProcessVersion {
                installation: Some(installation.into()),
                package_target: Some(crate::windows::versions::PackageTarget {
                    name: "fish".into(),
                    inferred: true,
                }),
                ..Default::default()
            };
            for latest in [
                None,
                Some(crate::windows::versions::available_package_fixture(
                    PackageVersionSource::Pacman,
                    "extra/fish 4.6.0-1",
                )),
            ] {
                version.latest_package_version = latest.clone();
                for role in ["Application", "Runtime"] {
                    let rows =
                        super::super::popups::process_version_rows(role, Some(&version), false);
                    let package = rows
                        .iter()
                        .find(|row| {
                            row.label
                                == super::super::popups::info_metadata_label(
                                    role,
                                    latest.as_ref().map_or(
                                        "latest version (Pacman/AUR)",
                                        |_| "latest package (in last Pacman sync)",
                                    ),
                                )
                        })
                        .expect("forks and clones must retain the upstream package comparison");
                    assert_eq!(
                        package.value,
                        latest
                            .as_ref()
                            .map(|version| version.display())
                            .unwrap_or_else(|| { "Checking available package version...".into() })
                    );
                    assert!(!rows.iter().any(|row| row.label.ends_with("update source")));
                }
            }
        }
    }

    #[test]
    fn hosted_applications_compare_their_own_package_not_the_runtime_package() {
        use crate::windows::versions::{NodeApplication, ProcessVersion, ScriptApplication};
        for runtime in ["Node.js", "Python", "Java"] {
            let mut version = ProcessVersion {
                runtime_name: Some(runtime),
                application_installation: Some("[DEV] DEV (User-managed)".into()),
                application_latest_package_version: Some(
                    "No exact Pacman/AUR package found: local-app".into(),
                ),
                package_target: Some(crate::windows::versions::PackageTarget {
                    name: "runtime".into(),
                    inferred: false,
                }),
                latest_package_version: Some(crate::windows::versions::available_package_fixture(
                    PackageVersionSource::Pacman,
                    "core/runtime 1.0",
                )),
                ..Default::default()
            };
            if runtime == "Node.js" {
                version.application = Some(NodeApplication {
                    package: "@local/app".into(),
                    installed_version: "1.0".into(),
                    entry_point: "/local/app/index.js".into(),
                    manifest: "/local/app/package.json".into(),
                    identification: "Test fixture",
                });
            } else {
                version.script_application = Some(ScriptApplication {
                    name: "local-app".into(),
                    target: "main".into(),
                    kind: "Local application",
                    entry_point: Some("/local/app/main".into()),
                    descriptor: None,
                    identification: "Test fixture",
                });
            }
            let application = super::super::popups::application_version_rows(
                "Application",
                Some(&version),
                false,
            );
            assert!(!application.iter().any(|row| row.label == "Identification"));
            assert!(
                !application.iter().any(|row| row.label == "Update source"),
                "{runtime}"
            );
            assert!(
                !application
                    .iter()
                    .any(|row| row.label.contains("Latest package version")),
                "{runtime}"
            );
            version.application_installation = Some("[FRK] Fork (User-managed)".into());
            version.application_package_target = Some(crate::windows::versions::PackageTarget {
                name: "upstream-app".into(),
                inferred: true,
            });
            version.application_latest_package_version =
                Some(crate::windows::versions::available_package_fixture(
                    PackageVersionSource::Aur,
                    "aur/upstream-app 2.0",
                ));
            let application = super::super::popups::application_version_rows(
                "Application",
                Some(&version),
                false,
            );
            assert!(
                application
                    .iter()
                    .any(|row| row.label == "Latest version (AUR)"
                        && row.value == "aur/upstream-app 2.0 (checked 2 minutes ago)"),
                "{runtime}"
            );
            assert!(
                !application
                    .iter()
                    .any(|row| row.value.contains("core/runtime")),
                "{runtime}"
            );
            let runtime_rows =
                super::super::popups::process_version_rows("Runtime", Some(&version), false);
            assert!(
                runtime_rows
                    .iter()
                    .any(|row| row.label == "Latest package (in last Pacman sync)"
                        && row.value == "core/runtime 1.0 (synced 2 days ago)"),
                "{runtime}"
            );
        }
    }

    #[test]
    fn node_app_versions_are_separate_from_the_runtime_executable() {
        let version = crate::windows::versions::ProcessVersion {
            runtime_name: Some("Node.js"),
            application: Some(crate::windows::versions::NodeApplication {
                package: "@earendil-works/pi-coding-agent".into(),
                installed_version: "0.84.2".into(),
                entry_point: "/installed/pi/dist/cli.js".into(),
                manifest: "/installed/pi/package.json".into(),
                identification: "Command lookup (inferred; installed metadata)",
            }),
            version: Some("v26.4.0".into()),
            latest_version: Some("v26.4.0".into()),
            package: Some("nodejs 26.4.0-2".into()),
            installation: Some("[PEP] Pacman Explicit (Package-managed)".into()),
            application_installation: Some("[NET] npm Explicit Tool (Toolchain-managed)".into()),
            application_progs_metadata: crate::windows::versions::ProgsMetadata {
                capabilities: Some("CLI  \u{2022}  Primary role: Command-line tool".into()),
                description: Some("Pi coding agent".into()),
                ..Default::default()
            },
            progs_metadata: crate::windows::versions::ProgsMetadata {
                capabilities: Some(
                    "CLI \u{00b7} LIB  \u{2022}  Primary role: Command-line tool".into(),
                ),
                description: Some("Node.js JavaScript runtime".into()),
                ..Default::default()
            },
            ..Default::default()
        };
        let rows =
            super::super::popups::application_version_rows("Application", Some(&version), false);
        let runtime_rows =
            super::super::popups::process_version_rows("Runtime", Some(&version), false);
        let value = |label: &str| {
            rows.iter()
                .find(|row| row.label == label)
                .unwrap()
                .value
                .as_str()
        };
        let runtime_value = |label: &str| {
            runtime_rows
                .iter()
                .find(|row| row.label == label)
                .unwrap()
                .value
                .as_str()
        };
        assert_eq!(
            value("Installed version (code fingerprint)"),
            "0.84.2 (Unknown)"
        );
        assert_eq!(value("Package"), "@earendil-works/pi-coding-agent");
        assert!(
            !rows
                .iter()
                .any(|row| row.label == "Executable path (on disk)")
        );
        assert_eq!(
            value("Installed package manifest"),
            "/installed/pi/package.json"
        );
        assert!(value("Running version (code fingerprint)").starts_with("Unknown"));
        assert!(value("Running version (code fingerprint)").ends_with(" (Unknown)"));
        for (label, scope) in [
            (
                "Running version (code fingerprint)",
                InfoFieldScope::RunningInstance,
            ),
            (
                "Installed version (code fingerprint)",
                InfoFieldScope::Installation,
            ),
        ] {
            let row = rows.iter().find(|row| row.label == label).unwrap();
            assert_eq!(row.scope, scope);
            assert_eq!(
                row.binary_is_current, None,
                "A Node image cannot certify Pi's code"
            );
            assert!(!row.value.contains("v26.4.0"));
        }
        assert!(!rows.iter().any(|row| matches!(
            row.label.as_str(),
            "Running version"
                | "Installed version"
                | "Running code fingerprint"
                | "Latest installed code fingerprint"
        )));
        assert_eq!(
            runtime_value("Executable Version (ELF build ID)"),
            "v26.4.0 (Unavailable)"
        );
        assert_eq!(value("Description"), "Pi coding agent");
        assert_eq!(
            value("Capabilities"),
            "CLI  \u{2022}  Primary role: Command-line tool"
        );
        assert_eq!(runtime_value("Description"), "Node.js JavaScript runtime");
        assert_eq!(
            runtime_value("Capabilities"),
            "CLI \u{00b7} LIB  \u{2022}  Primary role: Command-line tool"
        );
        assert!(
            !rows
                .iter()
                .any(|row| row.label == "Latest version (Pacman/AUR)")
        );
        assert_eq!(runtime_value("Type"), "PEP");
        assert_eq!(value("Type"), "NET");
        assert!(
            !rows
                .iter()
                .any(|row| row.label == "Executable Version (ELF build ID)")
        );
        assert!(rows.iter().all(|row| !row.separator_before));
        assert!(rows.iter().all(|row| !row.label.starts_with("Runtime ")));
        assert!(
            runtime_rows
                .iter()
                .all(|row| !row.label.starts_with("Application ")
                    || row.label == "Application languages (on disk)")
        );
    }

    fn hosted_process(name: &str, executable: &str) -> ProcessInfoNode {
        ProcessInfoNode {
            identity: ProcessIdentity {
                pid: 42,
                start_ticks: 100,
            },
            parent_pid: 41,
            depth: 2,
            name: name.into(),
            script_name: None,
            header: format!("{name} (pid 42) - {executable}").into(),
            executable: Some(executable.into()),
            executable_error: None,
            executable_identity: None,
            cwd: Some("/work".into()),
            cwd_error: None,
            raw_argv0: None,
            command_line: Some(name.into()),
        }
    }

    #[test]
    fn generic_process_fields_stay_green_scoped_across_applications() {
        let window = test_window_info("test - Terminal");
        for name in [
            "xfce4-terminal",
            "bash",
            "fish",
            "tmux",
            "ssh",
            "mosh",
            "node",
            "python3",
            "java",
        ] {
            let mut node = hosted_process(name, &format!("/usr/bin/{name}"));
            if name == "bash" {
                node.script_name = Some("pi-remote-qwen-radiance".into());
            }
            for unavailable in [false, true] {
                if unavailable {
                    node.executable = None;
                    node.cwd = None;
                }
                let rows = super::super::popups::process_info_rows(&window, &node, Vec::new());
                for row in rows {
                    assert_eq!(
                        row.scope,
                        InfoFieldScope::RunningInstance,
                        "{name}: {}",
                        row.label
                    );
                }
            }
        }
    }

    #[test]
    fn script_name_is_not_duplicated_in_process_rows() {
        let window = test_window_info("pi - ~/work - Terminal");
        let mut node = hosted_process("bash", "/usr/bin/bash");
        node.script_name = Some("pi-remote-qwen-radiance".into());
        node.command_line = Some("/usr/bin/bash /proc/self/fd/3 --session last".into());
        let rows = super::super::popups::process_info_rows(&window, &node, Vec::new());
        assert_eq!((&*rows[0].label, &*rows[0].value), ("Process name", "bash"));
        assert_eq!(
            (&*rows[2].label, &*rows[2].value),
            ("Running executable image original path", "/usr/bin/bash")
        );
        assert!(rows.iter().all(|row| row.label != "Script name"));
        for row in &rows {
            assert_eq!(row.scope, InfoFieldScope::RunningInstance, "{}", row.label);
        }
        assert_eq!(
            rows.iter()
                .find(|row| row.label == "Command line")
                .unwrap()
                .value,
            "/usr/bin/bash /proc/self/fd/3 --session last"
        );
        node.script_name = None;
        assert!(
            !super::super::popups::process_info_rows(&window, &node, Vec::new())
                .iter()
                .any(|row| row.label == "Script name")
        );
    }

    #[test]
    fn package_rows_distinguish_tools_owning_packages_and_explicit_dependency_roots() {
        let mut version = crate::windows::versions::ProcessVersion {
            installation: Some("[PDT] Pacman Dependency Tool (Package-managed)".into()),
            package: Some("bash 5.3.15-2".into()),
            progs_metadata: crate::windows::versions::ProgsMetadata {
                package_type: Some("[PDP] Pacman Dependency (Package-managed)".into()),
                root_packages: Some("base 3-3 [PEP] (132 other dependent packages; inferred from first recorded transaction)".into()),
                ..Default::default()
            },
            ..Default::default()
        };
        for role in ["Application", "Runtime"] {
            let rows = super::super::popups::process_version_rows(role, Some(&version), false);
            let owning = rows.iter().position(|row| row.label == "Package").unwrap();
            assert_eq!(rows[owning].value, "bash 5.3.15-2 [PDP]");
            assert_eq!(rows[owning + 1].label, "Root package");
            assert!(rows[owning + 1].value.starts_with("base 3-3 [PEP]"));
            assert!(
                rows[owning + 1]
                    .value
                    .contains("132 other dependent packages")
            );
            assert_eq!(
                rows.iter().find(|row| row.label == "Type").unwrap().value,
                "PDT"
            );
            assert!(rows[owning..=owning + 1].iter().all(|row| {
                row.scope == InfoFieldScope::Installation
                    && !row.separator_before
                    && row.binary_is_current.is_none()
            }));
        }
        version.progs_metadata = Default::default();
        let rows = super::super::popups::process_version_rows("Application", Some(&version), false);
        assert_eq!(
            rows.iter()
                .find(|row| row.label == "Package")
                .unwrap()
                .value,
            "bash 5.3.15-2"
        );
        assert!(
            rows.iter()
                .find(|row| row.label == "Root package")
                .unwrap()
                .value
                .starts_with("Unknown")
        );
        version.package = None;
        assert!(
            !super::super::popups::process_version_rows("Application", Some(&version), false)
                .iter()
                .any(|row| row.label == "Root package")
        );
    }

    #[test]
    fn info_fields_classify_window_process_and_installed_metadata_at_the_source() {
        let window = test_window_info("fish - ~/work - Terminal");
        let window_rows = super::super::popups::window_info_rows(&window, Vec::new());
        assert_eq!(window_rows.len(), 9);
        assert!(
            window_rows
                .iter()
                .all(|row| row.scope == InfoFieldScope::Window)
        );
        let node = hosted_process("fish", "/usr/bin/fish");
        let process_rows = super::super::popups::process_info_rows(&window, &node, Vec::new());
        assert_eq!(process_rows.len(), 7);
        for row in &process_rows {
            assert_eq!(row.scope, InfoFieldScope::RunningInstance, "{}", row.label);
        }
        for pending in [false, true] {
            for role in ["Application", "Runtime", "Custom role"] {
                let rows = super::super::popups::process_version_rows(role, None, pending);
                assert!(
                    rows[..1]
                        .iter()
                        .all(|row| row.scope == InfoFieldScope::RunningInstance)
                );
                assert!(
                    rows[1..]
                        .iter()
                        .all(|row| row.scope == InfoFieldScope::Installation)
                );
            }
        }
    }

    #[test]
    fn hosted_process_and_runtime_fields_share_one_layer_without_duplicates() {
        use crate::windows::versions::{ProcessVersion, ScriptApplication};
        let window = test_window_info("tool - Terminal");
        for (runtime, executable) in [
            ("Node.js", "/usr/bin/node"),
            ("Node.js", "/usr/bin/node (deleted)"),
            ("Python", "/usr/bin/python3"),
            ("Java", "/usr/bin/java"),
            ("Electron", "/usr/bin/electron"),
        ] {
            let mut node = hosted_process("tool", executable);
            let mut version = ProcessVersion {
                runtime_name: Some(runtime),
                version: Some("runtime 99".into()),
                build_id: Some("running-build".into()),
                latest_version: Some("runtime 100".into()),
                latest_build_id: Some("installed-build".into()),
                package: Some("runtime-package 99".into()),
                ..Default::default()
            };
            if runtime == "Python" {
                node.script_name = Some("tool.py".into());
                version.script_application = Some(ScriptApplication {
                    name: "tool".into(),
                    target: "tool.py".into(),
                    entry_point: Some("/work/tool.py".into()),
                    descriptor: None,
                    kind: "Python script",
                    identification: "Process file argument",
                });
            }
            for pending in [false, true] {
                let version = (!pending).then_some(&version);
                let runtime_name = super::super::popups::process_runtime_name(&node, version);
                assert_eq!(runtime_name, Some(runtime));
                let rows = super::super::popups::process_info_rows(
                    &window,
                    &node,
                    super::super::popups::process_version_rows("Runtime", version, pending),
                );
                assert_eq!(
                    rows.iter()
                        .take(8)
                        .map(|row| row.label.as_str())
                        .collect::<Vec<_>>(),
                    [
                        "Process name",
                        "PID",
                        "Running executable image original path",
                        "Executable Version (ELF build ID)",
                        "Command line",
                        "Working directory",
                        "Parent PID",
                        "Process start (ticks since boot)",
                    ]
                );
                assert!(
                    rows.iter()
                        .all(|row| !matches!(row.label.as_str(), "Runtime" | "Interpreter"))
                );
                assert_eq!(rows[2].value, executable);
                let application = super::super::popups::hosted_metadata_sections(
                    &egui::Context::default(),
                    egui::Id::new((runtime, pending)),
                    &node,
                    version,
                );
                assert_eq!(application.len(), 1);
                let relationship = if runtime == "Python" {
                    "Interpreter"
                } else {
                    "Runtime"
                };
                let runtime_rows: Vec<_> = application[0]
                    .rows
                    .iter()
                    .filter(|row| row.label == relationship)
                    .collect();
                if pending {
                    assert!(runtime_rows.is_empty());
                } else {
                    assert_eq!(runtime_rows.len(), 1);
                    assert_eq!(runtime_rows[0].value, runtime);
                    assert_eq!(runtime_rows[0].scope, InfoFieldScope::InstanceContext);
                    assert_eq!(runtime_rows[0].binary_is_current, None);
                    assert_eq!(application[0].rows[0].label, relationship);
                }
                let unique_labels: std::collections::HashSet<_> =
                    rows.iter().map(|row| &row.label).collect();
                assert_eq!(
                    unique_labels.len(),
                    rows.len(),
                    "Each field occurs once per PID"
                );
                if !pending {
                    assert!(
                        rows.iter()
                            .any(|row| row.label == "Executable Version (ELF build ID)"
                                && row.value == "runtime 99 (running-build)")
                    );
                    assert!(
                        rows.iter().any(|row| row.label == "Package"
                            && row.value.starts_with("runtime-package 99"))
                    );
                }
            }
        }
        let mut unknown_image = hosted_process("tool", "/usr/bin/node");
        unknown_image.executable = None;
        assert_eq!(
            super::super::popups::process_runtime_name(&unknown_image, None),
            None
        );
        assert_eq!(
            super::super::popups::process_runtime_name(
                &unknown_image,
                Some(&ProcessVersion {
                    runtime_name: Some("Node.js"),
                    ..Default::default()
                })
            ),
            Some("Node.js")
        );
    }

    #[test]
    fn hosted_metadata_keeps_only_the_application_child_with_stable_independent_state() {
        use crate::windows::versions::{NodeApplication, ProcessVersion};
        let ctx = egui::Context::default();
        let node = hosted_process("pi", "/usr/bin/node");
        let id = egui::Id::new("pi-process");
        let version = ProcessVersion {
            runtime_name: Some("Node.js"),
            application: Some(NodeApplication {
                package: "@earendil-works/pi-coding-agent".into(),
                installed_version: "0.84.2".into(),
                entry_point: "/installed/pi/dist/cli.js".into(),
                manifest: "/installed/pi/package.json".into(),
                identification: "test fixture",
            }),
            version: Some("v26.4.0".into()),
            build_id: Some("node-build-id".into()),
            ..Default::default()
        };
        let groups =
            super::super::popups::hosted_metadata_sections(&ctx, id, &node, Some(&version));
        assert_eq!(groups[0].header.as_ref(), "Application  Pi");
        assert_eq!(
            groups.len(),
            1,
            "Only application metadata needs a child section"
        );
        let application = &groups[0];
        assert_eq!(application.header.as_ref(), "Application  Pi");
        let field = application.field_header.as_ref().unwrap();
        assert_eq!(&application.header[field.value_range.clone()], "Pi");
        assert_eq!(field.value_range.start, "Application  ".len());
        assert_eq!(field.label_scope, InfoFieldScope::InstanceContext);
        assert_eq!(application.header_scope, None);
        assert_eq!(application.id, id.with("hosted-application"));
        assert!(application.children.is_empty());
        for group in &groups {
            assert_ne!(group.id, id);
            for row in &group.rows {
                let expected = match row.label.as_str() {
                    "Running version (code fingerprint)" | "Running extensions fingerprint" => {
                        InfoFieldScope::RunningInstance
                    }
                    "Runtime"
                    | "Running entry point"
                    | "Loaded extension roots"
                    | "Startup build receipt" => InfoFieldScope::InstanceContext,
                    _ => InfoFieldScope::Installation,
                };
                assert_eq!(row.scope, expected, "{}: {}", group.header, row.label);
            }
        }
        assert_eq!(application.rows[0].label, "Runtime");
        assert_eq!(application.rows[0].value, "Node.js");
        assert_eq!(
            application
                .rows
                .iter()
                .filter(|row| row.label == "Runtime")
                .count(),
            1
        );
        let mut closed = egui::collapsing_header::CollapsingState::load_with_default_open(
            &ctx,
            application.id,
            true,
        );
        closed.set_open(false);
        closed.store(&ctx);
        let collapsed =
            super::super::popups::hosted_metadata_sections(&ctx, id, &node, Some(&version));
        assert!(collapsed[0].rows.is_empty());
        assert_eq!(collapsed[0].id, application.id);

        let mut runtime_state = egui::collapsing_header::CollapsingState::load_with_default_open(
            &ctx,
            id.with("runtime"),
            true,
        );
        runtime_state.set_open(false);
        runtime_state.store(&ctx);
        let hidden =
            super::super::popups::hosted_metadata_sections(&ctx, id, &node, Some(&version));
        assert!(hidden[0].rows.is_empty());
        assert_eq!(hidden[0].id, application.id);
        closed.set_open(true);
        closed.store(&ctx);
        let reopened =
            super::super::popups::hosted_metadata_sections(&ctx, id, &node, Some(&version));
        assert!(!reopened[0].rows.is_empty());
        assert!(reopened[0].children.is_empty());
        let other = super::super::popups::hosted_metadata_sections(
            &ctx,
            egui::Id::new("another-window"),
            &node,
            Some(&version),
        );
        assert!(!other[0].rows.is_empty());
        assert!(
            super::super::popups::hosted_metadata_sections(
                &ctx,
                id,
                &hosted_process("fish", "/usr/bin/fish"),
                None
            )
            .is_empty()
        );
        let loading = super::super::popups::hosted_metadata_sections(
            &ctx,
            egui::Id::new("loading"),
            &node,
            None,
        );
        assert_eq!(loading[0].header.as_ref(), "Application  Loading...");
        assert!(loading[0].rows.is_empty());
        for sections in [&groups, &other, &loading] {
            assert!(
                sections
                    .iter()
                    .flat_map(|section| &section.rows)
                    .all(|row| row.label != "Identification")
            );
        }
    }

    #[test]
    fn hosted_metadata_headers_compare_application_and_runtime_independently() {
        use crate::windows::versions::{
            NodeApplication, PiBuildEvidence, PiBuildStatus, ProcessVersion,
        };
        let node = hosted_process("pi", "/usr/bin/node");
        let id = egui::Id::new("independent-hosted-freshness");
        for (status, application_current) in [
            (None, None),
            (Some(PiBuildStatus::Current), Some(true)),
            (Some(PiBuildStatus::RestartRequired), Some(false)),
            (Some(PiBuildStatus::InstallationUpdateRequired), Some(false)),
            (Some(PiBuildStatus::Unknown), None),
        ] {
            for runtime_current in [Some(true), Some(false), None] {
                for unavailable in [false, true] {
                    for open in [false, true] {
                        let ctx = egui::Context::default();
                        let version = ProcessVersion {
                            runtime_name: Some("Node.js"),
                            version: Some("v26.4.0".into()),
                            build_id: Some("runtime-build".into()),
                            application: Some(NodeApplication {
                                package: "@earendil-works/pi-coding-agent".into(),
                                installed_version: "0.84.2".into(),
                                entry_point: "/installed/pi/dist/cli.js".into(),
                                manifest: "/installed/pi/package.json".into(),
                                identification: "test fixture",
                            }),
                            application_build: status.map(|status| PiBuildEvidence {
                                status,
                                ..Default::default()
                            }),
                            running_latest_binary: runtime_current,
                            running_unavailable: unavailable.then_some("process changed"),
                            ..Default::default()
                        };
                        for key in ["hosted-application", "runtime"] {
                            let mut state =
                                egui::collapsing_header::CollapsingState::load_with_default_open(
                                    &ctx,
                                    id.with(key),
                                    true,
                                );
                            state.set_open(open);
                            state.store(&ctx);
                        }
                        let groups = super::super::popups::hosted_metadata_sections(
                            &ctx,
                            id,
                            &node,
                            Some(&version),
                        );
                        assert_eq!(groups.len(), 1);
                        let application = &groups[0];
                        assert!(application.children.is_empty());
                        assert_eq!(application.header.as_ref(), "Application  Pi");
                        let field = application.field_header.as_ref().unwrap();
                        assert_eq!(&application.header[field.value_range.clone()], "Pi");
                        assert_eq!(field.label_scope, InfoFieldScope::InstanceContext);
                        assert_eq!(
                            application.binary_is_current,
                            if unavailable {
                                None
                            } else {
                                application_current
                            },
                        );
                        let runtime_rows = super::super::popups::process_version_rows(
                            "Runtime",
                            Some(&version),
                            false,
                        );
                        assert_eq!(
                            runtime_rows
                                .iter()
                                .find(|row| row.label == "Executable Version (ELF build ID)")
                                .unwrap()
                                .binary_is_current,
                            if unavailable { None } else { runtime_current },
                        );
                        assert_eq!(application.rows.is_empty(), !open);
                        assert!(
                            !runtime_rows.is_empty(),
                            "Application collapse does not hide runtime fields"
                        );
                    }
                }
            }
        }
        let loading = super::super::popups::hosted_metadata_sections(
            &egui::Context::default(),
            id,
            &node,
            None,
        );
        assert!(
            loading
                .iter()
                .all(|section| section.binary_is_current.is_none())
        );
    }

    #[test]
    fn python_script_sections_preserve_filenames_and_omit_unproven_application_fields() {
        use crate::windows::versions::{ProcessVersion, ScriptApplication};
        let window = test_window_info("viewer - Terminal");
        let mut node = hosted_process("python3", "/usr/bin/python3");
        node.script_name = Some("serve_viewer.py".into());
        let version = ProcessVersion {
            runtime_name: Some("Python"),
            script_application: Some(ScriptApplication {
                name: "serve_viewer".into(),
                target: "serve_viewer.py".into(),
                entry_point: Some("/work/serve_viewer.py".into()),
                descriptor: None,
                kind: "Python script",
                identification: "Process file argument",
            }),
            version: Some("Python 3.14.0".into()),
            package: Some("python 3.14.0-1".into()),
            running_latest_binary: Some(true),
            ..Default::default()
        };
        assert!(
            super::super::popups::process_info_rows(&window, &node, Vec::new())
                .iter()
                .all(|row| row.label != "Script name")
        );
        let groups = super::super::popups::hosted_metadata_sections(
            &egui::Context::default(),
            egui::Id::new("python-script"),
            &node,
            Some(&version),
        );
        assert_eq!(groups.len(), 1);
        let script = &groups[0];
        assert_eq!(script.header.as_ref(), "Script  serve_viewer.py");
        assert_eq!(script.header_scope, None);
        let field = script.field_header.as_ref().unwrap();
        assert_eq!(field.label_scope, InfoFieldScope::InstanceContext);
        assert_eq!(&script.header[field.value_range.clone()], "serve_viewer.py");
        assert_eq!(script.binary_is_current, None);
        assert!(script.children.is_empty());
        assert_eq!(
            script
                .rows
                .iter()
                .map(|row| (row.label.as_str(), row.value.as_str()))
                .collect::<Vec<_>>(),
            [
                ("Interpreter", "Python"),
                ("Script path", "/work/serve_viewer.py"),
                ("Launch target", "serve_viewer.py"),
                ("Application languages (on disk)", "Unknown"),
            ]
        );
        assert!(
            script
                .rows
                .iter()
                .take(3)
                .all(|row| row.scope == InfoFieldScope::InstanceContext)
        );
        assert!(
            script
                .rows
                .iter()
                .skip(3)
                .all(|row| row.scope == InfoFieldScope::Installation)
        );
    }

    #[test]
    fn python_module_sections_do_not_invent_script_paths_or_filename_extensions() {
        use crate::windows::versions::{ProcessVersion, ScriptApplication};
        let node = hosted_process("python3", "/usr/bin/python3");
        let mut version = ProcessVersion {
            runtime_name: Some("Python"),
            script_application: Some(ScriptApplication {
                name: "viewer.server".into(),
                target: "viewer.server".into(),
                entry_point: None,
                descriptor: None,
                kind: "Python module",
                identification: "Process module argument",
            }),
            ..Default::default()
        };
        let ctx = egui::Context::default();
        let id = egui::Id::new("python-module");
        let sections =
            super::super::popups::hosted_metadata_sections(&ctx, id, &node, Some(&version));
        assert_eq!(sections.len(), 1);
        assert_eq!(sections[0].header.as_ref(), "Module name: viewer.server");
        assert_eq!(
            sections[0].header_scope,
            Some(InfoFieldScope::InstanceContext)
        );
        assert_eq!(
            sections[0]
                .rows
                .iter()
                .map(|row| row.label.as_str())
                .collect::<Vec<_>>(),
            ["Interpreter", "Application languages (on disk)"]
        );
        assert_eq!(sections[0].rows[0].label, "Interpreter");
        assert_eq!(sections[0].rows[0].value, "Python");
        version.script_application = None;
        assert!(
            super::super::popups::hosted_metadata_sections(&ctx, id, &node, Some(&version))
                .is_empty()
        );
        assert!(
            super::super::popups::process_version_rows("Runtime", Some(&version), false)
                .iter()
                .any(|row| row.label == "Executable Version (ELF build ID)")
        );
    }

    #[test]
    fn python_script_desktop_fields_require_a_real_script_entry_not_the_runtime_entry() {
        use crate::windows::versions::{ApplicationLaunch, ProcessVersion, ScriptApplication};
        let node = hosted_process("python3", "/usr/bin/python3");
        let entry = AppInfo {
            name: "Viewer".into(),
            exec: "python3 /work/serve_viewer.py".into(),
            icon_path: None,
            desktop_file_path: "/apps/viewer.desktop".into(),
            comment: Some("Open the viewer".into()),
            is_settings_module: false,
        };
        let mut version = ProcessVersion {
            runtime_name: Some("Python"),
            script_application: Some(ScriptApplication {
                name: "serve_viewer".into(),
                target: "/work/serve_viewer.py".into(),
                entry_point: Some("/work/serve_viewer.py".into()),
                descriptor: None,
                kind: "Python script",
                identification: "Process file argument",
            }),
            launch: Some(ApplicationLaunch {
                desktop_entry: Some(entry.clone()),
                desktop_exists: Some(true),
                ..Default::default()
            }),
            ..Default::default()
        };
        let ctx = egui::Context::default();
        let id = egui::Id::new("python-desktop");
        let without =
            super::super::popups::hosted_metadata_sections(&ctx, id, &node, Some(&version));
        assert_eq!(
            without[0]
                .rows
                .iter()
                .map(|row| row.label.as_str())
                .collect::<Vec<_>>(),
            [
                "Interpreter",
                "Script path",
                "Application languages (on disk)",
            ],
            "A single script path does not need a duplicate launch chain or target"
        );
        assert!(without[0].rows.iter().all(|row| !matches!(
            row.label.as_str(),
            "Desktop file" | "Name" | "Comment" | "Icon path"
        )));
        version.application_launch = Some(ApplicationLaunch {
            desktop_entry: Some(entry),
            desktop_exists: Some(false),
            ..Default::default()
        });
        let with = super::super::popups::hosted_metadata_sections(&ctx, id, &node, Some(&version));
        assert!(with[0].rows.iter().any(|row| row.label == "Desktop file"
            && row.value.contains("/apps/viewer.desktop")
            && row.value.contains("missing")));
        assert!(
            with[0]
                .rows
                .iter()
                .any(|row| row.label == "Name" && row.value == "Viewer")
        );
    }

    #[test]
    fn python_and_java_application_groups_never_borrow_runtime_versions_or_packages() {
        use crate::windows::versions::{ProcessVersion, ScriptApplication};
        let ctx = egui::Context::default();
        for (runtime, executable, name, entry, kind) in [
            (
                "Python",
                "/usr/bin/python3",
                "whisper_service",
                "/work/whisper_service.py",
                "Python script",
            ),
            (
                "Java",
                "/usr/bin/java",
                "viewer",
                "/work/viewer.jar",
                "Java archive",
            ),
        ] {
            let node = hosted_process(name, executable);
            let version = ProcessVersion {
                runtime_name: Some(runtime),
                version: Some("runtime 99".into()),
                package: Some("runtime-package 99".into()),
                script_application: Some(ScriptApplication {
                    name: name.into(),
                    entry_point: Some(entry.into()),
                    descriptor: None,
                    target: entry.into(),
                    kind,
                    identification: "Process file argument",
                }),
                ..Default::default()
            };
            let groups = super::super::popups::hosted_metadata_sections(
                &ctx,
                egui::Id::new(runtime),
                &node,
                Some(&version),
            );
            assert_eq!(groups.len(), 1);
            let application = &groups[0];
            assert!(application.children.is_empty());
            assert!(
                groups
                    .iter()
                    .flat_map(|section| &section.rows)
                    .all(|row| row.label != "Identification")
            );
            assert_eq!(
                application.header.as_ref(),
                if runtime == "Python" {
                    format!(
                        "Script  {}",
                        Path::new(entry).file_name().unwrap().to_str().unwrap()
                    )
                } else {
                    format!("Application  {name}")
                }
            );
            let path_field = if runtime == "Python" {
                "Script path"
            } else {
                "Launch target"
            };
            assert_eq!(
                application
                    .rows
                    .iter()
                    .find(|row| row.label == path_field)
                    .unwrap()
                    .scope,
                InfoFieldScope::InstanceContext
            );
            assert_eq!(
                application
                    .rows
                    .iter()
                    .find(|row| row.label == "Package")
                    .map(|row| row.value.as_str()),
                None
            );
            assert!(
                groups
                    .iter()
                    .flat_map(|section| &section.rows)
                    .all(|row| { row.label != "Executable path (on disk)" })
            );
            assert!(
                application
                    .rows
                    .iter()
                    .any(|row| row.label == path_field && row.value == entry)
            );
            assert!(
                application
                    .rows
                    .iter()
                    .all(|row| !row.value.contains("runtime 99")
                        && !row.value.contains("runtime-package"))
            );
            assert!(
                super::super::popups::process_version_rows("Runtime", Some(&version), false)
                    .iter()
                    .any(|row| row.label == "Executable Version (ELF build ID)"
                        && row.value == "runtime 99 (Unavailable)")
            );
            if runtime == "Python" {
                assert_eq!(application.rows.len(), 3);
                assert!(
                    application
                        .rows
                        .iter()
                        .all(|row| row.label != "Running version")
                );
                continue;
            }
            assert!(
                application
                    .rows
                    .iter()
                    .any(|row| row.label == "Running version" && row.value.starts_with("Unknown"))
            );
            assert_eq!(
                application
                    .rows
                    .iter()
                    .take(9)
                    .map(|row| row.label.as_str())
                    .collect::<Vec<_>>(),
                [
                    "Runtime",
                    "Kind",
                    "Launch target",
                    "Running version",
                    "Build status",
                    "Capabilities",
                    "Description",
                    "Application languages (on disk)",
                    "Installed version",
                ]
            );
        }
    }

    #[test]
    fn pi_startup_build_evidence_is_separate_from_node_and_never_inferred_from_package_version() {
        use crate::windows::versions::{
            NodeApplication, PiBuildEvidence, PiBuildStatus, ProcessVersion,
        };
        let mut version = ProcessVersion {
            runtime_name: Some("Node.js"),
            application: Some(NodeApplication {
                package: "@earendil-works/pi-coding-agent".into(),
                installed_version: "0.85.0".into(),
                entry_point: "/new/pi/dist/cli.js".into(),
                manifest: "/new/pi/package.json".into(),
                identification: "Installed package, not a running identity",
            }),
            version: Some("v26.4.0".into()),
            running_latest_binary: Some(true),
            build_id: Some("node-elf-identity".into()),
            ..Default::default()
        };
        let rows =
            super::super::popups::application_version_rows("Application", Some(&version), false);
        let row = |rows: Vec<crate::models::InfoPopupRow>, name: &str| {
            rows.into_iter().find(|row| row.label == name).unwrap()
        };
        assert!(!rows.iter().any(|row| row.label == "Build status"));
        let fingerprint = row(rows.clone(), "Running extensions fingerprint");
        assert_eq!(fingerprint.value, "Unknown");
        assert_eq!(fingerprint.binary_is_current, None);
        let running = row(rows.clone(), "Running version (code fingerprint)");
        assert!(running.value.starts_with("Unknown"));
        assert!(running.value.ends_with(" (Unknown)"));
        assert_eq!(running.binary_is_current, None);
        assert_eq!(
            row(rows, "Installed version (code fingerprint)").value,
            "0.85.0 (Unknown)"
        );
        for (status, color) in [
            (PiBuildStatus::Current, Some(true)),
            (PiBuildStatus::RestartRequired, Some(false)),
            (PiBuildStatus::InstallationUpdateRequired, Some(false)),
            (PiBuildStatus::Unknown, None),
        ] {
            version.application_build = Some(PiBuildEvidence {
                status,
                reason: "Synthetic explicit startup evidence".into(),
                running_version: Some("0.84.2".into()),
                running_entry: Some("/old/pi/dist/cli.js".into()),
                running_sdk: Some("a".repeat(64)),
                latest_sdk: Some(
                    if status == PiBuildStatus::Current {
                        "a"
                    } else {
                        "b"
                    }
                    .repeat(64),
                ),
                running_extensions: Some("c".repeat(64)),
                latest_extensions: Some(
                    if status == PiBuildStatus::Current {
                        "c"
                    } else {
                        "d"
                    }
                    .repeat(64),
                ),
                scope: Some("Pi SDK and loaded extensions".into()),
                record_path: Some("/run/user/1000/pi/processes/42-99.json".into()),
                ..Default::default()
            });
            let rows = super::super::popups::application_version_rows(
                "Application",
                Some(&version),
                false,
            );
            assert!(!rows.iter().any(|row| row.label == "Build status"));
            assert!(rows.iter().all(|row| !row.separator_before));
            let labels: Vec<_> = rows.iter().map(|row| row.label.as_str()).collect();
            assert_eq!(labels.iter().collect::<HashSet<_>>().len(), labels.len());
            assert_eq!(
                &labels[..6],
                [
                    "Runtime",
                    "Running version (code fingerprint)",
                    "Running entry point",
                    "Running extensions fingerprint",
                    "Loaded extension roots",
                    "Startup build receipt",
                ]
            );
            for installed in [
                "Package",
                "Installed version (code fingerprint)",
                "Latest extensions fingerprint",
                "Installed package manifest",
                "Installed build manifest",
                "Capabilities",
                "Description",
            ] {
                assert!(
                    labels.iter().position(|label| *label == installed).unwrap() >= 6,
                    "{installed}"
                );
            }
            for fingerprint in &rows {
                let expected = if matches!(
                    fingerprint.label.as_str(),
                    "Running version (code fingerprint)" | "Running extensions fingerprint"
                ) {
                    color
                } else {
                    None
                };
                assert_eq!(
                    fingerprint.binary_is_current, expected,
                    "{}",
                    fingerprint.label
                );
            }
            assert_eq!(
                row(rows.clone(), "Running version (code fingerprint)").value,
                format!("0.84.2 ({})", "a".repeat(64))
            );
            assert_eq!(
                row(rows.clone(), "Installed version (code fingerprint)").value,
                format!(
                    "0.85.0 ({})",
                    match status {
                        PiBuildStatus::Current => "a".repeat(64),
                        PiBuildStatus::Unknown => "Unknown".into(),
                        _ => "b".repeat(64),
                    }
                )
            );
            assert_eq!(
                row(rows.clone(), "Running entry point").value,
                "/old/pi/dist/cli.js"
            );
            assert!(
                !rows
                    .iter()
                    .any(|row| row.label == "Executable path (on disk)")
            );
            assert_eq!(
                row(rows.clone(), "Installed package manifest").value,
                "/new/pi/package.json"
            );
            for removed in [
                "Running version",
                "Installed version",
                "Running code fingerprint",
                "Latest installed code fingerprint",
            ] {
                assert!(!rows.iter().any(|row| row.label == removed), "{removed}");
            }
            assert_eq!(
                row(rows.clone(), "Latest extensions fingerprint").value,
                if status == PiBuildStatus::Current {
                    "c"
                } else {
                    "d"
                }
                .repeat(64)
            );
            assert_eq!(
                row(
                    super::super::popups::process_version_rows("Runtime", Some(&version), false),
                    "Executable Version (ELF build ID)"
                )
                .value,
                "v26.4.0 (node-elf-identity)"
            );
            assert_eq!(
                row(
                    super::super::popups::process_version_rows("Runtime", Some(&version), false),
                    "Executable Version (ELF build ID)"
                )
                .binary_is_current,
                Some(true)
            );
        }
    }

    #[test]
    fn pi_fingerprints_compare_each_running_component_without_colouring_installed_hashes() {
        use crate::windows::versions::{
            NodeApplication, PiBuildEvidence, PiBuildStatus, ProcessVersion,
        };
        for (status, same_code, same_extensions) in [
            (PiBuildStatus::Current, true, true),
            (PiBuildStatus::RestartRequired, true, false),
            (PiBuildStatus::RestartRequired, false, true),
            (PiBuildStatus::RestartRequired, false, false),
            (PiBuildStatus::InstallationUpdateRequired, true, true),
            (PiBuildStatus::Unknown, true, true),
        ] {
            let version = ProcessVersion {
                runtime_name: Some("Node.js"),
                application: Some(NodeApplication {
                    package: "@earendil-works/pi-coding-agent".into(),
                    installed_version: "0.84.2".into(),
                    entry_point: "/pi/dist/cli.js".into(),
                    manifest: "/pi/package.json".into(),
                    identification: "Test fixture",
                }),
                application_build: Some(PiBuildEvidence {
                    status,
                    running_sdk: Some("a".repeat(64)),
                    latest_sdk: Some(if same_code { "A" } else { "b" }.repeat(64)),
                    running_extensions: Some("c".repeat(64)),
                    latest_extensions: Some(if same_extensions { "c" } else { "d" }.repeat(64)),
                    patches: Some("verified".into()),
                    checked_at_ms: Some(1794184262526),
                    check_age_seconds: Some(28),
                    reason: "A different extension does not make the running SDK outdated".into(),
                    scope: Some("Compiled SDK and extensions".into()),
                    ..Default::default()
                }),
                ..Default::default()
            };
            let rows = super::super::popups::application_version_rows(
                "Application",
                Some(&version),
                false,
            );
            for (label, same) in [
                ("Running version (code fingerprint)", same_code),
                ("Running extensions fingerprint", same_extensions),
            ] {
                let row = rows.iter().find(|row| row.label == label).unwrap();
                assert_eq!(
                    row.binary_is_current,
                    (status != PiBuildStatus::Unknown).then_some(same),
                    "{label}, {status:?}"
                );
            }
            for label in [
                "Installed version (code fingerprint)",
                "Latest extensions fingerprint",
            ] {
                assert_eq!(
                    rows.iter()
                        .find(|row| row.label == label)
                        .unwrap()
                        .binary_is_current,
                    None,
                    "{label}"
                );
            }
            for removed in [
                "Installed patch verification",
                "Build comparison checked",
                "Build comparison reason",
                "Fingerprint coverage",
            ] {
                assert!(!rows.iter().any(|row| row.label == removed), "{removed}");
            }
        }
    }

    #[test]
    fn pi_missing_fingerprints_are_neutral_even_with_a_known_build_status() {
        use crate::windows::versions::{
            NodeApplication, PiBuildEvidence, PiBuildStatus, ProcessVersion,
        };
        for status in [
            PiBuildStatus::Current,
            PiBuildStatus::RestartRequired,
            PiBuildStatus::InstallationUpdateRequired,
            PiBuildStatus::Unknown,
        ] {
            for fingerprint in [
                None,
                Some(String::new()),
                Some("   ".into()),
                Some("not-a-hash".into()),
                Some("g".repeat(64)),
                Some("a".repeat(63)),
            ] {
                for missing_latest in [false, true] {
                    let version = ProcessVersion {
                        runtime_name: Some("Node.js"),
                        application: Some(NodeApplication {
                            package: "@earendil-works/pi-coding-agent".into(),
                            installed_version: "0.85.0".into(),
                            entry_point: "/pi/dist/cli.js".into(),
                            manifest: "/pi/package.json".into(),
                            identification: "Test fixture",
                        }),
                        application_build: Some(PiBuildEvidence {
                            status,
                            running_sdk: if missing_latest {
                                Some("a".repeat(64))
                            } else {
                                fingerprint.clone()
                            },
                            latest_sdk: if missing_latest {
                                fingerprint.clone()
                            } else {
                                Some("a".repeat(64))
                            },
                            running_extensions: if missing_latest {
                                Some("b".repeat(64))
                            } else {
                                fingerprint.clone()
                            },
                            latest_extensions: if missing_latest {
                                fingerprint.clone()
                            } else {
                                Some("b".repeat(64))
                            },
                            ..Default::default()
                        }),
                        ..Default::default()
                    };
                    let rows = super::super::popups::application_version_rows(
                        "Application",
                        Some(&version),
                        false,
                    );
                    for label in [
                        "Running version (code fingerprint)",
                        "Running extensions fingerprint",
                    ] {
                        let row = rows.iter().find(|row| row.label == label).unwrap();
                        assert_eq!(row.binary_is_current, None, "{label}, {status:?}");
                    }
                    let running = rows
                        .iter()
                        .find(|row| row.label == "Running version (code fingerprint)")
                        .unwrap();
                    assert!(
                        running.value.ends_with(&format!(
                            " ({})",
                            if missing_latest {
                                "a".repeat(64)
                            } else {
                                "Unknown".into()
                            }
                        )),
                        "{}",
                        running.value
                    );
                    let installed = rows
                        .iter()
                        .find(|row| row.label == "Installed version (code fingerprint)")
                        .unwrap();
                    assert_eq!(installed.binary_is_current, None);
                    assert_eq!(
                        installed.value,
                        format!(
                            "0.85.0 ({})",
                            if !missing_latest && status != PiBuildStatus::Unknown {
                                "a".repeat(64)
                            } else {
                                "Unknown".into()
                            }
                        )
                    );
                }
            }
        }
    }

    #[test]
    fn window_owner_section_contains_only_window_metadata_and_its_own_version() {
        let mut window = test_window_info("codex - ~/Dev/applicationlauncher - Terminal");
        window.process_chain.push(ProcessChainEntry {
            pid: 4321,
            name: "codex".into(),
            exe_path: Some(PathBuf::from("/usr/bin/codex")),
        });
        let version_rows = |role: &str| {
            super::super::popups::process_version_rows(
                role,
                Some(&crate::windows::versions::ProcessVersion {
                    version: Some("running version".into()),
                    latest_version: Some("latest version".into()),
                    latest_build_id: Some("latest-elf-id".into()),
                    running_latest_binary: Some(false),
                    uncompiled_changes: Some("Yes".into()),
                    installation: Some("[FRK] Fork (User-managed)".into()),
                    package_target: Some(crate::windows::versions::PackageTarget {
                        name: "xfce4-terminal".into(),
                        inferred: true,
                    }),
                    ..Default::default()
                }),
                false,
            )
        };

        for in_tmux in [false, true] {
            window.tmux_pane = in_tmux.then(|| applicationlauncher::tracker::LiveTmuxPane {
                client_pid: 123,
                session: applicationlauncher::tracker::TmuxSession {
                    socket_path: "/tmp/test-tmux.sock".into(),
                    session_name: "test-session".into(),
                    ..Default::default()
                },
                pane_id: "%0".into(),
                pane_pid: 4320,
                process_pid: 4321,
                process_name: "codex".into(),
                cwd: window.cwd_path.clone().unwrap(),
                title: "working".into(),
            });
            let rows = super::super::popups::window_info_rows(&window, version_rows("Application"));
            let labels = vec![
                "Applicationlauncher title",
                "Raw window title",
                "Application key",
                "Class",
                "Window ID",
                "Geometry",
                "Minimized",
                "Last activated",
                "Activation sequence",
                "Executable Version (ELF build ID)",
                "Type",
                "Capabilities",
                "Description",
                "Application languages (source checkout)",
                "Build system (source checkout)",
                "Uncompiled changes",
                "Latest version on disk (ELF build ID)",
                "Latest version (Pacman/AUR)",
                "Launch chain",
            ];
            assert_eq!(
                rows.iter()
                    .map(|row| row.label.as_str())
                    .collect::<Vec<_>>(),
                labels
            );
            assert_eq!(
                rows.iter()
                    .filter(|row| row.separator_before)
                    .map(|row| row.label.as_str())
                    .collect::<Vec<_>>(),
                Vec::<&str>::new()
            );
            let value = |label: &str| {
                rows.iter()
                    .find(|row| row.label == label)
                    .unwrap()
                    .value
                    .as_str()
            };
            assert_eq!(value("Geometry"), "x=0, y=0, width=800, height=600");
            assert_eq!(
                value("Executable Version (ELF build ID)"),
                "running version (Unavailable)"
            );
            assert_eq!(
                value("Latest version on disk (ELF build ID)"),
                "latest version (latest-elf-id)"
            );
            assert_eq!(value("Uncompiled changes"), "Yes");
            assert_eq!(value("Type"), "FRK");
        }
    }

    #[test]
    fn process_sections_use_their_own_metadata_and_keep_tmux_fields_under_tmux() {
        let mut window = test_window_info("tmux: work - pi - ~/work - Terminal");
        window.active_process = Some("pi".into());
        window.command_line = Some("pi".into());
        window.command_summary = Some("pi".into());
        window.process_chain.push(ProcessChainEntry {
            pid: 7,
            name: "pi".into(),
            exe_path: Some("/usr/bin/node".into()),
        });
        window.tmux_pane = Some(applicationlauncher::tracker::LiveTmuxPane {
            client_pid: 5,
            session: applicationlauncher::tracker::TmuxSession {
                server_pid: 20,
                session_name: "work".into(),
                socket_path: "/tmp/test-tmux.sock".into(),
                ..Default::default()
            },
            pane_id: "%1".into(),
            pane_pid: 6,
            process_pid: 7,
            process_name: "pi".into(),
            cwd: window.cwd_path.clone().unwrap(),
            title: "Pi task".into(),
        });
        for (pid, name, executable) in [
            (5, "tmux", "/usr/bin/tmux"),
            (20, "tmux", "/usr/bin/tmux"),
            (6, "fish", "/usr/bin/fish"),
            (8, "bash", "/usr/bin/bash"),
            (7, "pi", "/usr/bin/node"),
        ] {
            let active = pid == 7;
            let cwd = if active {
                window.cwd_path.clone()
            } else {
                Some(PathBuf::from(format!("/own-directory/{name}")))
            };
            let node = ProcessInfoNode {
                identity: ProcessIdentity {
                    pid,
                    start_ticks: pid as u64,
                },
                parent_pid: 4,
                depth: 0,
                name: name.into(),
                script_name: None,
                header: name.into(),
                executable: Some(executable.into()),
                executable_error: None,
                executable_identity: None,
                cwd: cwd.clone(),
                cwd_error: None,
                raw_argv0: None,
                command_line: Some(name.into()),
            };
            let rows = super::super::popups::process_info_rows(
                &window,
                &node,
                super::super::popups::process_version_rows("Application", None, true),
            );
            assert_eq!(
                rows.iter()
                    .take(8)
                    .map(|row| row.label.as_str())
                    .collect::<Vec<_>>(),
                [
                    "Process name",
                    "PID",
                    "Running executable image original path",
                    "Executable Version (ELF build ID)",
                    "Command line",
                    "Working directory",
                    "Parent PID",
                    "Process start (ticks since boot)",
                ],
                "process identity order for {name} (pid {pid})"
            );
            let position = |label: &str| rows.iter().position(|row| row.label == label).unwrap();
            assert!(
                position("Running executable image original path")
                    < position("Executable Version (ELF build ID)")
            );
            assert!(
                position("Executable Version (ELF build ID)")
                    < position("Latest version on disk (ELF build ID)")
            );
            assert!(!rows.iter().any(|row| row.label == "Process desktop file"));
            if pid == 5 {
                assert!(
                    !rows.iter().any(|row| row.label.starts_with("Tmux ")),
                    "Client context belongs in its Session dropdown, not the main process rows"
                );
            }
            if pid == 20 {
                for client_only in [
                    "Tmux session",
                    "Tmux client PID",
                    "Tmux active pane",
                    "Tmux pane title",
                    "Tmux pane PID",
                    "Tmux pane directory",
                ] {
                    assert!(
                        !rows.iter().any(|row| row.label == client_only),
                        "Client-only field {client_only} leaked into the server"
                    );
                }
                assert!(
                    rows.iter()
                        .any(|row| row.label == "Tmux role" && row.value == "Server")
                );
            }
            let value = |label: &str| {
                rows.iter()
                    .find(|row| row.label == label)
                    .unwrap()
                    .value
                    .clone()
            };
            assert_eq!(value("Process name"), name);
            assert_eq!(value("PID"), pid.to_string());
            assert_eq!(value("Running executable image original path"), executable);
            assert_eq!(
                value("Working directory"),
                display_path(cwd.as_deref().unwrap())
            );
            assert!(!rows.iter().any(|row| row.label.starts_with("Window ")
                || row.label == "Geometry"
                || row.label == "Applicationlauncher title"));
            assert!(!rows.iter().any(|row| row.label == "Tmux session"));
        }
    }

    #[test]
    fn info_process_tree_targets_ignore_spinner_titles_but_track_process_changes() {
        let mut window = test_window_info("codex - project - Terminal");
        window.process_chain.push(ProcessChainEntry {
            pid: 4321,
            name: "codex".into(),
            exe_path: Some(PathBuf::from("/usr/bin/codex")),
        });
        let target = WindowProcessTreeTarget::for_window(&window);
        window.title = "codex - \u{280b} project - Terminal".into();
        window.raw_title = "[ ! ] Action Required - project - Terminal".into();
        window.activation_sequence += 1;
        assert_eq!(WindowProcessTreeTarget::for_window(&window), target);
        window.process_chain[0].pid += 1;
        assert_ne!(WindowProcessTreeTarget::for_window(&window), target);
        window.process_chain[0].pid -= 1;
        window.pid = Some(5678);
        assert_ne!(WindowProcessTreeTarget::for_window(&window), target);
    }

    fn test_kwin_payload(title: &str, demands_attention: bool) -> KWinWindowPayload {
        KWinWindowPayload {
            id: "test-window".to_string(),
            title: title.to_string(),
            class: "xfce4-terminal".to_string(),
            pid: 1234,
            desktop_file_name: "xfce4-terminal.desktop".to_string(),
            x: 0,
            y: 0,
            width: 800,
            height: 600,
            minimized: true,
            demands_attention,
            skip_taskbar: false,
            skip_switcher: false,
            last_activated_at_ms: Some(0),
            activation_sequence: 1,
        }
    }

    #[test]
    fn window_feed_reset_discards_stale_pre_snapshot_windows() {
        let mut stale = test_kwin_payload("<EMPTY> — CopyQ", false);
        stale.id = "stale-copyq".to_string();
        let mut current = test_kwin_payload("first title", false);
        current.id = "current-copyq".to_string();
        let mut updated = current.clone();
        updated.title = "http://127.0.0.1/word/angstrom — CopyQ".to_string();

        let events = coalesce_window_feed_events(vec![
            WindowFeedEvent::Upsert(stale),
            WindowFeedEvent::Reset,
            WindowFeedEvent::Upsert(current),
            WindowFeedEvent::Upsert(updated.clone()),
        ]);

        assert_eq!(events.len(), 2);
        assert!(matches!(events.first(), Some(WindowFeedEvent::Reset)));
        assert!(matches!(
            events.get(1),
            Some(WindowFeedEvent::Upsert(payload))
                if payload.id == updated.id && payload.title == updated.title
        ));
    }

    #[test]
    fn window_feed_coalesces_to_the_latest_full_snapshot() {
        let mut first = test_kwin_payload("first", false);
        first.id = "first".into();
        let mut latest = test_kwin_payload("latest", false);
        latest.id = "latest".into();

        let events = coalesce_window_feed_events(vec![
            WindowFeedEvent::Snapshot(vec![first]),
            WindowFeedEvent::Snapshot(vec![latest.clone()]),
        ]);

        assert_eq!(events.len(), 2);
        assert!(matches!(events.first(), Some(WindowFeedEvent::Reset)));
        assert!(matches!(
            events.get(1),
            Some(WindowFeedEvent::Upsert(payload))
                if payload.id == latest.id && payload.title == latest.title
        ));
    }

    #[test]
    fn occupied_window_feed_inbox_keeps_only_latest_delta_without_another_wakeup() {
        let first = test_kwin_payload("first", false);
        let mut first_latest = first.clone();
        first_latest.title = "first latest".into();
        let mut second = test_kwin_payload("second", false);
        second.id = "second".into();
        let mut pending = None;

        assert!(queue_window_feed_update(
            &mut pending,
            vec![WindowFeedEvent::Upsert(first)],
        ));
        assert!(!queue_window_feed_update(
            &mut pending,
            vec![WindowFeedEvent::Upsert(first_latest.clone())],
        ));
        assert!(!queue_window_feed_update(
            &mut pending,
            vec![WindowFeedEvent::Upsert(second.clone())],
        ));
        assert!(matches!(
            pending.as_deref(),
            Some([
                WindowFeedEvent::Upsert(first_payload),
                WindowFeedEvent::Upsert(second_payload),
            ]) if first_payload == &first_latest && second_payload == &second
        ));
    }

    #[test]
    fn process_tree_refresh_is_non_reentrant_and_respects_cache_age() {
        let now = Instant::now();

        assert!(super::super::feed::process_tree_cache_refresh_due(
            None, false, now,
        ));
        assert!(!super::super::feed::process_tree_cache_refresh_due(
            None, true, now,
        ));
        assert!(!super::super::feed::process_tree_cache_refresh_due(
            Some(now),
            false,
            now + Duration::from_millis(499),
        ));
        assert!(super::super::feed::process_tree_cache_refresh_due(
            Some(now),
            false,
            now + Duration::from_millis(500),
        ));
    }

    #[test]
    fn tracker_snapshots_become_incremental_window_events() {
        let mut spinner = test_kwin_payload("codex - ⠇ project - Terminal", false);
        spinner.id = "spinner".into();
        let mut removed = test_kwin_payload("removed", false);
        removed.id = "removed".into();

        let (initial_events, previous) =
            window_feed_events_from_snapshot(None, vec![spinner.clone(), removed]);
        assert!(matches!(
            initial_events.as_slice(),
            [WindowFeedEvent::Snapshot(payloads)] if payloads.len() == 2
        ));

        spinner.title = "codex - ⠧ project - Terminal".into();
        let (events, current) =
            window_feed_events_from_snapshot(Some(&previous), vec![spinner.clone()]);

        assert_eq!(events.len(), 2);
        assert!(matches!(
            events.first(),
            Some(WindowFeedEvent::Upsert(payload)) if payload == &spinner
        ));
        assert!(matches!(
            events.get(1),
            Some(WindowFeedEvent::Remove(id)) if id == "removed"
        ));
        assert_eq!(current.len(), 1);
    }

    fn terminal_record(
        tab_uuid: &str,
        window_uuid: &str,
        title: &str,
        pty: &str,
    ) -> TerminalDbusRecord {
        TerminalDbusRecord {
            terminal_pid: 0,
            window_uuid: window_uuid.to_string(),
            tab_uuid: tab_uuid.to_string(),
            active: true,
            window_title: title.to_string(),
            working_directory: "/home/lewis/Dev/applicationlauncher".to_string(),
            child_pid: 0,
            foreground_pid: 0,
            foreground_pgid: 0,
            pty: pty.to_string(),
        }
    }

    #[test]
    fn terminal_tab_matching_prefers_unique_pty_over_duplicate_titles() {
        let identity = TerminalWindowIdentity {
            normalized_title: normalize_window_sort_title("⠇ xfce4-terminal - Terminal"),
            cwd: Some(PathBuf::from("/home/lewis/Dev/applicationlauncher")),
            ptys: HashSet::from(["/dev/pts/23".to_string()]),
            ..Default::default()
        };
        let records = vec![
            terminal_record(
                "tab-a",
                "window-a",
                "⠋ xfce4-terminal - Terminal",
                "/dev/pts/22",
            ),
            terminal_record(
                "tab-b",
                "window-b",
                "⠴ xfce4-terminal - Terminal",
                "/dev/pts/23",
            ),
        ];

        assert_eq!(select_terminal_tab(&identity, &records).unwrap(), "tab-b");
    }

    #[test]
    fn terminal_tab_matching_allows_a_unique_raw_window_title() {
        let identity = TerminalWindowIdentity {
            normalized_title: normalize_window_sort_title("codex - project - Terminal"),
            ..Default::default()
        };
        let records = vec![
            terminal_record("tab-a", "window-a", "fish - ~ - Terminal", "/dev/pts/22"),
            terminal_record(
                "tab-b",
                "window-b",
                "codex - project - Terminal",
                "/dev/pts/23",
            ),
        ];

        assert_eq!(select_terminal_tab(&identity, &records).unwrap(), "tab-b");
    }

    #[test]
    fn terminal_tab_matching_rejects_ambiguous_titles_without_process_identity() {
        let identity = TerminalWindowIdentity {
            normalized_title: normalize_window_sort_title("fish - ~ - Terminal"),
            ..Default::default()
        };
        let records = vec![
            terminal_record("tab-a", "window-a", "fish - ~ - Terminal", "/dev/pts/22"),
            terminal_record("tab-b", "window-b", "fish - ~ - Terminal", "/dev/pts/23"),
        ];

        assert!(select_terminal_tab(&identity, &records).is_err());
    }

    #[test]
    fn terminal_metadata_matches_a_unique_raw_window_title() {
        let mut fish = terminal_record("tab-fish", "window-fish", "~ - Terminal", "/dev/pts/19");
        fish.terminal_pid = 10;
        fish.child_pid = 4152349;
        fish.foreground_pid = 4152349;
        let mut chatgpt = terminal_record(
            "tab-chatgpt",
            "window-chatgpt",
            "npm run build - Terminal",
            "/dev/pts/17",
        );
        chatgpt.terminal_pid = 10;
        chatgpt.child_pid = 4096357;
        chatgpt.foreground_pid = 4097817;
        let records = vec![fish, chatgpt];

        let matched = terminal_record_for_window_title(10, "~ - Terminal", &records).unwrap();
        assert_eq!(matched.tab_uuid, "tab-fish");
        assert_eq!(matched.foreground_pid, 4152349);
    }

    #[test]
    fn terminal_metadata_matches_blank_dynamic_title_spacing_variants() {
        let mut nvtop = terminal_record("tab-nvtop", "window-nvtop", " - Terminal", "/dev/pts/31");
        nvtop.terminal_pid = 10;
        nvtop.child_pid = 2816861;
        nvtop.foreground_pid = 2816861;

        assert_eq!(
            normalize_window_sort_title("- Terminal"),
            normalize_window_sort_title(&nvtop.window_title)
        );
        let records = [nvtop];
        let matched = terminal_record_for_window_title(10, "- Terminal", &records).unwrap();
        assert_eq!(matched.tab_uuid, "tab-nvtop");
        assert_eq!(matched.foreground_pid, 2816861);
        assert_eq!(
            terminal_display_title(
                "- Terminal",
                "nvtop",
                Some("nvtop"),
                Some("~/Dev/applicationlauncher"),
                None,
            ),
            "nvtop - ~/Dev/applicationlauncher - Terminal"
        );
    }

    #[test]
    fn terminal_metadata_does_not_guess_between_duplicate_titles() {
        let mut first = terminal_record("tab-a", "window-a", "~ - Terminal", "/dev/pts/19");
        first.terminal_pid = 10;
        first.child_pid = 100;
        let mut second = terminal_record("tab-b", "window-b", "~ - Terminal", "/dev/pts/20");
        second.terminal_pid = 10;
        second.child_pid = 200;

        assert!(terminal_record_for_window(10, "~ - Terminal", &[first, second]).is_none());
    }

    #[test]
    fn terminal_metadata_uses_server_pid_for_duplicate_generic_titles() {
        let mut htop = terminal_record("tab-htop", "window-htop", "Terminal", "/dev/pts/19");
        htop.terminal_pid = 10;
        htop.child_pid = 100;
        let mut nvtop = terminal_record("tab-nvtop", "window-nvtop", "Terminal", "/dev/pts/20");
        nvtop.terminal_pid = 20;
        nvtop.child_pid = 200;
        let records = [htop, nvtop];

        // A replacement may appear before the D-Bus cache includes it.
        // Its predecessor's identical caption cannot identify the new client.
        assert!(terminal_record_for_window(20, "Terminal", &records[..1]).is_none());
        assert!(terminal_record_for_window_title(20, "Terminal", &records[..1]).is_none());
        assert_eq!(
            terminal_record_for_window(20, "Terminal", &records)
                .map(|record| record.tab_uuid.as_str()),
            Some("tab-nvtop")
        );
    }

    #[test]
    fn terminal_metadata_identifies_its_own_shared_server_process() {
        let mut record = terminal_record("tab-a", "window-a", "~ - Terminal", "/dev/pts/19");
        record.child_pid = 100;
        record.foreground_pid = 101;
        let parents = HashMap::from([(101, 100), (100, 10), (10, 1)]);

        assert!(terminal_server_has_dbus_records(
            10,
            &[record.clone()],
            &parents
        ));
        assert!(!terminal_server_has_dbus_records(20, &[record], &parents));
    }

    #[test]
    #[ignore = "requires the patched XFCE4 Terminal D-Bus service"]
    fn live_terminal_dbus_schema_deserializes() {
        let connection = zbus::blocking::Connection::session().unwrap();
        let proxy = zbus::blocking::Proxy::new(
            &connection,
            TERMINAL_DBUS_SERVICE,
            TERMINAL_DBUS_PATH,
            TERMINAL_DBUS_INTERFACE,
        )
        .unwrap();
        let raw_records: Vec<HashMap<String, zbus::zvariant::OwnedValue>> =
            proxy.call("ListTerminals", &()).unwrap();
        let records = parse_terminal_dbus_records(raw_records);

        assert!(!records.is_empty());
        assert!(records.iter().all(|record| !record.tab_uuid.is_empty()));
        assert!(records.iter().all(|record| !record.pty.is_empty()));
    }

    #[test]
    #[ignore = "requires a live KWin session and kdotool"]
    fn live_fast_window_snapshot_reports_discovered_windows() {
        let kdotool = get_kdotool_path();
        let probe = Command::new(&kdotool)
            .args(["search", "--title", ""])
            .output()
            .expect("kdotool search should execute");
        eprintln!(
            "kdotool={} status={} ids={} stderr={}",
            kdotool.display(),
            probe.status,
            String::from_utf8_lossy(&probe.stdout).lines().count(),
            String::from_utf8_lossy(&probe.stderr).trim()
        );
        let windows = get_open_windows_fast(&kdotool, "breeze-dark")
            .expect("the live KWin window snapshot should be available");

        eprintln!("discovered {} application windows", windows.len());
        for window in &windows {
            eprintln!(
                "{}\t{}\t{}\tactive={:?}\texe={:?}\ticon={:?}",
                window.id,
                window.class,
                window.raw_title,
                window.active_process,
                window.exe_path,
                window.icon_path
            );
        }
        assert!(!windows.is_empty());
    }

    #[test]
    #[ignore = "requires a live Tor Browser window, KWin, and kdotool"]
    fn live_tor_browser_window_uses_tor_icon() {
        let kdotool = get_kdotool_path();
        let windows = get_open_windows_fast(&kdotool, "breeze-dark").unwrap();
        let tor_window = windows
            .iter()
            .find(|window| is_tor_browser_identity(&window.class))
            .expect("a live Tor Browser window should be open");
        let icon = tor_window
            .icon_path
            .as_ref()
            .expect("the Tor Browser window should resolve a dedicated icon");
        let icon_name = icon.to_string_lossy().to_lowercase();

        assert!(icon_name.contains("tor"));
        assert!(!icon_name.contains("firefox"));
    }

    #[test]
    #[ignore = "requires a live idle XFCE4 Terminal window, KWin, and the patched D-Bus API"]
    fn live_idle_terminal_does_not_inherit_electron_process() {
        let kdotool = get_kdotool_path();
        let windows = get_open_windows_fast(&kdotool, "breeze-dark").unwrap();
        let idle_terminals = windows
            .iter()
            .filter(|window| {
                is_terminal_class(&window.class.to_lowercase())
                    && normalize_window_sort_title(&window.raw_title)
                        == normalize_window_sort_title("~ - Terminal")
            })
            .collect::<Vec<_>>();

        assert!(!idle_terminals.is_empty());
        assert!(idle_terminals.iter().all(|window| {
            window.active_process.as_deref() != Some("electron")
                && !window
                    .command_line
                    .as_deref()
                    .is_some_and(|command| command.contains("electron"))
        }));
    }

    #[test]
    #[ignore = "read-only foreground probe; requires APPLICATIONLAUNCHER_TEST_TERMINAL_PID and APPLICATIONLAUNCHER_TEST_TERMINAL_PROGRAM"]
    fn live_terminal_dbus_foreground_program_and_title() {
        let pid = std::env::var("APPLICATIONLAUNCHER_TEST_TERMINAL_PID")
            .unwrap()
            .parse::<i32>()
            .unwrap();
        let expected = std::env::var("APPLICATIONLAUNCHER_TEST_TERMINAL_PROGRAM").unwrap();
        let records = fetch_terminal_dbus_records().unwrap();
        let record = records
            .iter()
            .find(|record| record.active && record.terminal_pid == pid as u32)
            .expect("the selected terminal must have active D-Bus metadata");
        let (children, names, parents) = get_process_tree();
        let window = build_window_info(
            "read-only-terminal-probe".into(),
            record.window_title.clone(),
            "xfce4-terminal".into(),
            Some("xfce4-terminal.desktop".into()),
            Some(pid),
            None,
            None,
            "breeze-dark",
            &mut HashMap::new(),
            &children,
            &names,
            &parents,
            &records,
        )
        .unwrap();
        eprintln!(
            "active={:?} process_pid={:?} title={}",
            window.active_process,
            window.process_chain.first().map(|process| process.pid),
            window.title
        );
        assert_eq!(window.active_process.as_deref(), Some(expected.as_str()));
        assert_eq!(window.process_chain.first().unwrap().name, expected);
        assert!(window.title.starts_with(&format!("{expected} - ")));
    }

    #[test]
    fn reconciliation_adds_missing_windows_without_dropping_feed_state() {
        let mut existing = test_window_info("old title");
        existing.id = "existing".to_string();
        existing.demands_attention = true;
        existing.icon_path = Some(PathBuf::from("/tmp/existing.svg"));
        existing.last_activated_at_ms = Some(123_456);
        existing.activation_sequence = 42;
        let mut feed_only = test_window_info("feed only");
        feed_only.id = "feed-only".to_string();
        let mut spinner = test_window_info("codex - ⠇ applicationlauncher - Terminal");
        spinner.id = "spinner".to_string();
        let mut current = vec![existing.clone(), feed_only, spinner.clone()];

        let mut refreshed = test_window_info("new title");
        refreshed.id = "existing".to_string();
        refreshed.desktop_file_name = None;
        refreshed.geometry = None;
        refreshed.minimized = None;
        refreshed.icon_path = None;
        refreshed.last_activated_at_ms = None;
        refreshed.activation_sequence = 0;
        let mut newly_discovered = test_window_info("new window");
        newly_discovered.id = "new".to_string();
        let mut refreshed_spinner = spinner;
        refreshed_spinner.title = "codex - ⠧ applicationlauncher - Terminal".to_string();
        refreshed_spinner.raw_title = refreshed_spinner.title.clone();

        let (changed, search_changed, cache_updates) = merge_reconciled_windows(
            &mut current,
            vec![refreshed, newly_discovered, refreshed_spinner],
        );

        assert!(changed);
        assert!(search_changed);
        assert_eq!(cache_updates.len(), 1);
        assert_eq!(current.len(), 4);
        assert_eq!(cache_updates[0].0.id, "spinner");
        let merged = current
            .iter()
            .find(|window| window.id == "existing")
            .unwrap();
        assert_eq!(merged.title, "new title");
        assert_eq!(merged.desktop_file_name, existing.desktop_file_name);
        assert_eq!(merged.geometry, existing.geometry);
        assert_eq!(merged.minimized, existing.minimized);
        assert_eq!(merged.icon_path, existing.icon_path);
        assert!(merged.demands_attention);
        assert_eq!(merged.last_activated_at_ms, existing.last_activated_at_ms);
        assert_eq!(merged.activation_sequence, existing.activation_sequence);
        assert!(current.iter().any(|window| window.id == "feed-only"));
        assert!(current.iter().any(|window| window.id == "new"));
    }

    #[test]
    fn failed_terminal_metadata_refresh_waits_for_its_retry_deadline() {
        let now = Instant::now();
        let deadline = now + Duration::from_secs(5);

        assert!(!super::super::feed::terminal_metadata_refresh_due(
            false,
            true,
            Some(deadline),
            now,
        ));
        assert!(!super::super::feed::terminal_metadata_refresh_due(
            true,
            true,
            Some(deadline),
            deadline,
        ));
        assert!(super::super::feed::terminal_metadata_refresh_due(
            false,
            true,
            Some(deadline),
            deadline,
        ));
    }

    #[test]
    fn icon_cache_separates_terminal_children_from_standalone_apps() {
        let terminal_child = window_icon_cache_key(
            "xfce4-terminal",
            Some("xfce4-terminal"),
            Some("electron"),
            Some(Path::new("/usr/bin/xfce4-terminal")),
        );
        let standalone_app = window_icon_cache_key(
            "electron",
            None,
            None,
            Some(Path::new(
                "/home/lewis/Dev/chatgpt/node_modules/electron/dist/electron",
            )),
        );

        assert_ne!(terminal_child, standalone_app);
        let mut cache = HashMap::new();
        cache.insert(
            terminal_child,
            Some(PathBuf::from("/usr/share/icons/xfce4-terminal.svg")),
        );
        assert!(!cache.contains_key(&standalone_app));
    }

    #[test]
    fn non_terminal_window_does_not_use_terminal_executable_fallback() {
        assert_eq!(
            resolve_window_icon(
                "breeze-dark",
                "application-with-no-installed-icon",
                None,
                None,
                Some(Path::new("/usr/bin/xfce4-terminal")),
            ),
            None
        );
    }

    #[test]
    fn tor_browser_never_uses_firefox_icon_fallback() {
        let icon = resolve_window_icon(
            "breeze-dark",
            "Tor Browser",
            None,
            None,
            Some(Path::new("/opt/tor-browser/Browser/firefox.real")),
        );

        assert!(
            icon.as_ref()
                .is_none_or(|path| { !path.to_string_lossy().to_lowercase().contains("firefox") })
        );
    }

    #[test]
    fn spinner_and_geometry_updates_do_not_invalidate_window_search() {
        let old = test_window_info("codex - ⠇ applicationlauncher - Terminal");
        let mut new = test_window_info("codex - ⠧ applicationlauncher - Terminal");
        new.geometry = Some((100, 80, 1200, 900));
        new.minimized = Some(true);
        new.demands_attention = true;

        assert!(window_search_metadata_equal(&old, &new));
    }

    #[test]
    fn attention_animation_does_not_change_window_order_or_search_metadata() {
        let old = test_window_info("codex - [ . ] Action Required - ~/Dev/sites/dictai - Terminal");
        let new = test_window_info("codex - [ ! ] Action Required - ~/Dev/sites/dictai - Terminal");

        assert_eq!(window_sort_title_key(&old), window_sort_title_key(&new));
        assert!(window_search_metadata_equal(&old, &new));
    }

    #[test]
    fn duplicate_group_ignores_spinner_and_attention_variants() {
        let plain = test_window_info("codex - ~/Dev/iris - Terminal");
        let mut spinner = test_window_info("codex - ⠴ ~/Dev/iris - Terminal");
        spinner.id = "spinner".to_string();
        let mut attention =
            test_window_info("codex - [ ! ] Action Required - ~/Dev/iris - Terminal");
        attention.id = "attention".to_string();

        assert_eq!(
            duplicate_window_group_key(&plain),
            duplicate_window_group_key(&spinner)
        );
        assert_eq!(
            duplicate_window_group_key(&plain),
            duplicate_window_group_key(&attention)
        );
    }

    #[test]
    fn searched_windows_use_activation_order_only_when_enabled() {
        let mut older = test_window_info("recentneedle");
        older.id = "older".into();
        older.last_activated_at_ms = Some(100);
        let mut newer = test_window_info("recentneedle project");
        newer.id = "newer".into();
        newer.last_activated_at_ms = Some(200);
        let mut unknown = older.clone();
        unknown.id = "unknown".into();
        unknown.last_activated_at_ms = None;
        let mut unrelated = test_window_info("zzzzzzzzzzzz");
        unrelated.id = "unrelated".into();
        unrelated.last_activated_at_ms = Some(999);
        let windows = vec![unknown, newer, unrelated, older];
        let documents: Vec<_> = windows.iter().map(window_search_document).collect();
        for query in ["recentneedle", "recentnedle"] {
            let (base, typo) = search_queries(query).unwrap();
            let fuzzy =
                ranked_window_matches(&windows, &documents, &base, &typo, None, false, |_| true);
            let recent =
                ranked_window_matches(&windows, &documents, &base, &typo, None, true, |_| true);
            assert_eq!(fuzzy[0].window.id, "older", "{query}");
            assert_eq!(
                recent
                    .iter()
                    .map(|item| item.window.id.as_str())
                    .collect::<Vec<_>>(),
                ["newer", "older", "unknown"],
                "{query}"
            );
            assert_eq!(fuzzy.len(), recent.len());
            for item in &recent {
                let original = fuzzy
                    .iter()
                    .find(|original| original.window.id == item.window.id)
                    .unwrap();
                assert_eq!(item.display_title, original.display_title);
                assert_eq!(item.highlight_segments, original.highlight_segments);
                assert_eq!(item.title_is_typo, original.title_is_typo);
                assert!(
                    !item.highlight_segments.is_empty(),
                    "{query}: {}",
                    item.window.id
                );
            }
        }
    }

    #[test]
    fn search_cache_key_tracks_the_window_ordering_toggle() {
        let key = |recent| {
            filtered_search_cache_key(LauncherMode::Windows, "codex", true, recent, 1, 2, 3)
        };
        assert_eq!(key(false), key(false));
        assert_ne!(key(false), key(true));
        assert_ne!(key(true), key(false));
    }

    #[test]
    fn cached_recent_search_reorders_all_row_data_without_reranking() {
        let windows: Vec<_> = [
            ("newest", Some(300)),
            ("oldest", Some(100)),
            ("unknown", None),
            ("middle", Some(200)),
        ]
        .into_iter()
        .map(|(id, timestamp)| {
            let mut window = test_window_info(id);
            window.id = id.into();
            window.last_activated_at_ms = timestamp;
            window
        })
        .collect();
        let titles = windows
            .iter()
            .map(|window| format!("highlighted {}", window.id))
            .collect();
        let highlights = (0..windows.len())
            .map(|index| vec![(index, index + 1, true)])
            .collect();
        let typos = (0..windows.len()).map(|index| index % 2 == 0).collect();
        let mut results = FilteredSearchResults {
            apps: Arc::new(Vec::new()),
            windows: Arc::new(windows),
            app_display_titles: Arc::new(Vec::new()),
            window_display_titles: Arc::new(titles),
            app_highlight_segments: Arc::new(Vec::new()),
            app_name_highlight_segments: Arc::new(Vec::new()),
            window_highlight_segments: Arc::new(highlights),
            app_title_is_typos: Arc::new(Vec::new()),
            window_title_is_typos: Arc::new(typos),
        };
        let previous = results.clone();
        assert!(helpers::sort_cached_windows_by_last_activation(
            &mut results
        ));
        assert_eq!(
            results
                .windows
                .iter()
                .map(|window| window.id.as_str())
                .collect::<Vec<_>>(),
            ["newest", "middle", "oldest", "unknown"]
        );
        Arc::make_mut(&mut results.windows)[2].last_activated_at_ms = Some(400);
        assert!(helpers::sort_cached_windows_by_last_activation(
            &mut results
        ));
        assert_eq!(
            results
                .windows
                .iter()
                .map(|window| window.id.as_str())
                .collect::<Vec<_>>(),
            ["oldest", "newest", "middle", "unknown"]
        );
        for (index, window) in results.windows.iter().enumerate() {
            let old_index = previous
                .windows
                .iter()
                .position(|old| old.id == window.id)
                .unwrap();
            assert_eq!(
                results.window_display_titles[index],
                previous.window_display_titles[old_index]
            );
            assert_eq!(
                results.window_highlight_segments[index],
                previous.window_highlight_segments[old_index]
            );
            assert_eq!(
                results.window_title_is_typos[index],
                previous.window_title_is_typos[old_index]
            );
        }
        assert_eq!(previous.windows[1].last_activated_at_ms, Some(100));
        assert!(Arc::ptr_eq(&results.apps, &previous.apps));
        let ordered = results.clone();
        assert!(helpers::sort_cached_windows_by_last_activation(
            &mut results
        ));
        assert!(Arc::ptr_eq(&results.windows, &ordered.windows));
        assert!(Arc::ptr_eq(
            &results.window_display_titles,
            &ordered.window_display_titles
        ));
        assert!(Arc::ptr_eq(
            &results.window_highlight_segments,
            &ordered.window_highlight_segments
        ));
        assert!(Arc::ptr_eq(
            &results.window_title_is_typos,
            &ordered.window_title_is_typos
        ));
        Arc::make_mut(&mut results.window_display_titles).pop();
        assert!(!helpers::sort_cached_windows_by_last_activation(
            &mut results
        ));
        assert!(Arc::ptr_eq(&results.windows, &ordered.windows));
    }

    #[test]
    fn last_activation_order_puts_newest_windows_first() {
        let mut older = test_window_info("older");
        older.last_activated_at_ms = Some(100);
        older.activation_sequence = 2;
        let mut newer = test_window_info("newer");
        newer.last_activated_at_ms = Some(200);
        newer.activation_sequence = 1;
        let mut unknown = test_window_info("unknown");
        unknown.last_activated_at_ms = None;
        unknown.activation_sequence = 0;

        assert_eq!(
            compare_windows_by_last_activation(&newer, &older),
            std::cmp::Ordering::Less
        );
        assert_eq!(
            compare_windows_by_last_activation(&newer, &unknown),
            std::cmp::Ordering::Less
        );
        let mut tied = newer.clone();
        tied.activation_sequence += 1;
        assert!(window_last_activation_sort_key(&tied) < window_last_activation_sort_key(&newer));
        tied.activation_sequence = newer.activation_sequence;
        tied.title = "alpha".into();
        assert!(window_last_activation_sort_key(&tied) < window_last_activation_sort_key(&newer));
        tied.title = newer.title.clone();
        newer.id = "b".into();
        tied.id = "a".into();
        assert!(window_last_activation_sort_key(&tied) < window_last_activation_sort_key(&newer));
    }

    #[test]
    fn cached_attention_animation_updates_without_reranking() {
        let old = "codex - [ . ] Action Required - ~/Dev/sites/dictai - Terminal";
        let new = "codex - [ ! ] Action Required - ~/Dev/sites/dictai - Terminal";
        let mut display_title = format!("{old} | codex | ~/Dev/sites/dictai");

        refresh_cached_transient_title(&mut display_title, old, new);

        assert_eq!(display_title, format!("{new} | codex | ~/Dev/sites/dictai"));
    }

    #[test]
    fn cached_spinner_transition_updates_without_reranking() {
        let old = "codex - ~/Dev/iris - Terminal";
        let new = "codex - ⠴ ~/Dev/iris - Terminal";
        let mut display_title = format!("{old} | codex | ~/Dev/iris");

        refresh_cached_transient_title(&mut display_title, old, new);

        assert_eq!(display_title, format!("{new} | codex | ~/Dev/iris"));
    }

    #[test]
    fn searchable_window_changes_still_invalidate_search() {
        let old = test_window_info("codex - ⠇ applicationlauncher - Terminal");
        let renamed = test_window_info("codex - ⠧ fuzzy-rank - Terminal");
        let mut changed_process = old.clone();
        changed_process.active_process = Some("htop".to_string());

        assert!(!window_search_metadata_equal(&old, &renamed));
        assert!(!window_search_metadata_equal(&old, &changed_process));
    }

    #[test]
    fn repeated_window_changes_do_not_extend_search_refresh_deadline() {
        let now = Instant::now();
        let first_deadline = window_search_refresh_deadline(None, now);
        let later_event = now + Duration::from_millis(50);

        assert_eq!(
            first_deadline,
            now + Duration::from_millis(WINDOW_SEARCH_REFRESH_INTERVAL_MS)
        );
        assert_eq!(
            window_search_refresh_deadline(Some(first_deadline), later_event),
            first_deadline
        );
    }

    #[test]
    fn unicode_window_title_is_safe_in_typo_visibility_check() {
        let title = "videos — pcmanfm | pcmanfm | /usr/bin/pcmanfm | ~";

        assert!(!visible_title_has_typo_match(title, "mp"));
    }

    #[test]
    fn row_height_can_be_configured_below_thirty_when_content_fits() {
        assert_eq!(
            effective_list_row_height(18.0, 14.0, 2.0, 8.0, 0.0, false),
            18.0
        );
        assert_eq!(
            effective_list_row_height(12.0, 14.0, 4.0, 8.0, 0.0, false),
            18.0
        );
    }

    #[test]
    fn selection_accent_scales_with_compact_rows() {
        let compact = selected_row_accent_size(12.0);
        assert!(compact.x < 3.0);
        assert!(compact.y < 12.0);
        assert_eq!(selected_row_accent_size(52.0), egui::vec2(3.0, 28.0));
    }

    #[test]
    fn codex_code_mode_uses_codex_terminal_title() {
        assert_eq!(terminal_primary_title("codex-code-mode", None), "codex");
        assert_eq!(terminal_primary_title("codex", None), "codex");
    }

    #[test]
    fn canonical_tmux_codex_titles_cover_legacy_tasks_activity_and_real_directories() {
        for (raw, expected) in [
            (
                "Check ChatGPT link access | diet",
                "~/tasks/diet - Check ChatGPT link access",
            ),
            ("codex repair | diet", "~/tasks/diet - codex repair"),
            (
                "codex - ~/tasks/diet - Check ChatGPT link access",
                "~/tasks/diet - Check ChatGPT link access",
            ),
            (
                "codex \u{280b} ~/tasks/diet - Check ChatGPT link access",
                "\u{280b} ~/tasks/diet - Check ChatGPT link access",
            ),
            (
                "[ ! ] Action Required - codex - ~/tasks/diet - Check ChatGPT link access",
                "[ ! ] Action Required ~/tasks/diet - Check ChatGPT link access",
            ),
            ("codex - ~", "~/tasks/diet"),
            (
                "\u{280b} Check ChatGPT link access | diet",
                "\u{280b} ~/tasks/diet - Check ChatGPT link access",
            ),
            (
                "[ ! ] Action Required | Check ChatGPT link access | diet",
                "[ ! ] Action Required ~/tasks/diet - Check ChatGPT link access",
            ),
            (
                "codex | ~/truncated/cwd... | Task | literal",
                "~/tasks/diet - Task - literal",
            ),
            (
                "codex \u{280b} ~/truncated/cwd... | Task | literal",
                "\u{280b} ~/tasks/diet - Task - literal",
            ),
            ("Task | literal | diet", "~/tasks/diet - Task - literal"),
            ("diet | diet", "~/tasks/diet - diet"),
            ("diet", "~/tasks/diet"),
            ("\u{280b} diet", "\u{280b} ~/tasks/diet"),
        ] {
            assert_eq!(
                tmux_codex_display_title(raw, "~/tasks/diet"),
                format!("codex: {expected} - Terminal")
            );
        }
        assert_eq!(
            tmux_codex_display_title("Task | old-project", "~/new folder"),
            "codex: ~/new folder - Task - Terminal"
        );
    }

    #[test]
    fn configured_codex_and_tmux_titles_preserve_the_actual_desktop_field_order() {
        for dynamic_title in [
            "codex - ~/tasks/diet - Check ChatGPT link access",
            "codex \u{280b} ~/tasks/diet - Check ChatGPT link access",
            "[ ! ] Action Required - codex - ~/tasks/diet - Check ChatGPT link access",
            "codex - ~",
            "codex | ~/tasks/diet | Check ChatGPT link access",
            "codex \u{280b} ~/tasks/diet | Check ChatGPT link access",
            "[ ! ] Action Required | codex | ~/tasks/diet | Check ChatGPT link access",
        ] {
            let expected = format!("{dynamic_title} - Terminal");
            for raw_title in [
                dynamic_title.to_string(),
                expected.clone(),
                format!("Terminal - {dynamic_title}"),
            ] {
                assert_eq!(
                    terminal_display_title(
                        &raw_title,
                        "codex",
                        Some("codex resume --last"),
                        Some("~/tasks/diet"),
                        None,
                    ),
                    expected
                );
            }
            let tmux_title = format!("tmux: diet - {expected}");
            assert_eq!(
                terminal_display_title(
                    &tmux_title,
                    "tmux: client",
                    Some("tmux new-session -A -s diet"),
                    Some("~"),
                    None,
                ),
                tmux_title
            );
        }
        assert_eq!(
            terminal_display_title(
                "codex - Terminal",
                "codex",
                None,
                Some("~/tasks/diet"),
                None
            ),
            "codex - ~/tasks/diet - Terminal"
        );
    }

    #[test]
    fn configured_terminal_titles_preserve_strikethrough_without_duplicate_markers() {
        for mark in ['\u{0335}', '\u{0336}'] {
            let strike = |text: &str| {
                text.chars()
                    .flat_map(|character| [character, mark])
                    .collect::<String>()
            };
            let marker = strike("Terminal");
            for program in ["codex".to_string(), strike("codex")] {
                for separator in [" - ", " | "] {
                    for dynamic_title in [
                        format!(
                            "{program}{separator}~/tasks/computersimulation{separator}Visualize Linux app startup"
                        ),
                        format!(
                            "{program} \u{280b} ~/tasks/computersimulation{separator}Visualize Linux app startup"
                        ),
                        format!(
                            "[ ! ] Action Required{separator}{program}{separator}~/tasks/computersimulation{separator}Visualize Linux app startup"
                        ),
                    ] {
                        let expected = format!("{dynamic_title} - {marker}");
                        for raw_title in [
                            format!("{dynamic_title}{separator}{marker}"),
                            format!("{marker}{separator}{dynamic_title}"),
                        ] {
                            assert_eq!(
                                terminal_display_title(
                                    &raw_title,
                                    "codex",
                                    Some("codex resume --last"),
                                    Some("~/tasks/computersimulation"),
                                    None,
                                ),
                                expected,
                                "raw title: {raw_title:?}"
                            );
                        }
                        let tmux_title = format!("tmux: simulation - {expected}");
                        assert_eq!(
                            terminal_display_title(
                                &tmux_title,
                                "tmux: client",
                                None,
                                Some("~"),
                                None,
                            ),
                            tmux_title
                        );
                    }
                }
            }
        }
    }

    #[test]
    fn pi_title_alias_preserves_strikethrough_on_the_ascii_program_name() {
        for mark in ['\u{0335}', '\u{0336}'] {
            let strike = |text: &str| text.chars().flat_map(|ch| [ch, mark]).collect::<String>();
            let program = strike("pi");
            let terminal = strike("Terminal");
            for alias in [strike("\u{03c0}"), program.clone()] {
                for separator in [" - ", " — ", " – ", " : ", " | "] {
                    for raw in [
                        format!("{alias}{separator}alex{separator}{terminal}"),
                        format!("{terminal}{separator}{alias}{separator}alex"),
                    ] {
                        for process in ["pi", "node"] {
                            let title = terminal_display_title(
                                &raw,
                                process,
                                Some("pi"),
                                Some("~/tasks/alex"),
                                None,
                            );
                            assert_eq!(
                                title,
                                format!("{program}{separator}~/tasks/alex{separator}{terminal}")
                            );
                            assert!(!title.contains('\u{03c0}'));
                            let job = highlighted_title_job_from_segments(&title, 14.0, &[]);
                            assert!(job.text.starts_with("pi"));
                            assert!(
                                job.sections
                                    .iter()
                                    .filter(|section| section.byte_range.start < 2)
                                    .all(|section| section.format.strikethrough.width > 0.0)
                            );
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn pi_titles_with_full_paths_do_not_reinsert_the_original_program_marker() {
        for mark in ['\u{0335}', '\u{0336}'] {
            let strike = |text: &str| text.chars().flat_map(|ch| [ch, mark]).collect::<String>();
            let program = strike("pi");
            for directory in ["alex", "emma"] {
                let cwd = format!("~/tasks/{directory}");
                for terminal in ["Terminal".to_string(), strike("Terminal")] {
                    for path in [cwd.clone(), format!("/home/lewis/tasks/{directory}")] {
                        for spinner in ["", "\u{280b} "] {
                            for alias in [strike("\u{03c0}"), program.clone()] {
                                for separator in [" - ", " — ", " – ", " : ", " | "] {
                                    let raw = format!(
                                        "{alias}{separator}{spinner}{path}{separator}{terminal}"
                                    );
                                    for process in ["pi", "node"] {
                                        let title = terminal_display_title(
                                            &raw,
                                            process,
                                            Some("pi"),
                                            Some(&cwd),
                                            None,
                                        );
                                        assert_eq!(
                                            title,
                                            format!(
                                                "{program}{separator}{spinner}{cwd}{separator}{terminal}"
                                            ),
                                            "raw title: {raw:?}"
                                        );
                                        assert!(!title.contains('\u{03c0}'));
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn segmented_terminal_paths_preserve_tasks_and_spinners_without_duplication() {
        for process in ["fish", "htop", "nvtop", "pi"] {
            for path in ["~/old", "/old", "~/tasks/current"] {
                let raw = format!("{process} - \u{280b} {path} - current task - Terminal");
                assert_eq!(
                    terminal_display_title(
                        &raw,
                        process,
                        Some(process),
                        Some("~/tasks/current"),
                        None,
                    ),
                    format!("{process} - \u{280b} ~/tasks/current - current task - Terminal")
                );
            }
        }
        assert_eq!(
            terminal_display_title(
                "[lewis] /old - Terminal",
                "fish",
                Some("fish"),
                Some("~/tasks/current"),
                None,
            ),
            "fish - [lewis] ~/tasks/current - Terminal"
        );
    }

    #[test]
    fn pi_title_alias_keeps_spinner_attention_and_unstyled_program_names() {
        for alias in ["\u{03c0}", "pi"] {
            assert_eq!(
                terminal_display_title(
                    &format!("{alias} - alex - Terminal"),
                    "pi",
                    Some("pi"),
                    Some("~/tasks/alex"),
                    None
                ),
                "pi - ~/tasks/alex - Terminal",
            );
        }
        let program = "p\u{0336}i\u{0336}";
        assert_eq!(
            terminal_display_title(
                "\u{03c0}\u{0336} - \u{280b} alex - Terminal",
                "pi",
                Some("pi"),
                Some("~/tasks/alex"),
                None
            ),
            format!("{program} - \u{280b} ~/tasks/alex - Terminal"),
        );
        assert_eq!(
            terminal_display_title(
                "\u{03c0}\u{0336} - [ ! ] Action Required - alex - Terminal",
                "pi",
                Some("pi"),
                Some("~/tasks/alex"),
                None
            ),
            format!("{program} - [ ! ] Action Required - ~/tasks/alex - Terminal"),
        );
        assert_eq!(
            terminal_display_title(
                "[ ! ] Action Required - \u{03c0}\u{0336} - alex - Terminal",
                "pi",
                Some("pi"),
                Some("~/tasks/alex"),
                None,
            ),
            format!("{program} - [ ! ] Action Required - ~/tasks/alex - Terminal"),
        );
    }

    #[test]
    fn shell_and_ssh_terminal_titles_preserve_struck_terminal_markers() {
        let marker = "T\u{0336}e\u{0336}r\u{0336}m\u{0336}i\u{0336}n\u{0336}a\u{0336}l\u{0336}";
        for separator in [" - ", " — ", " – ", " : ", " | "] {
            for raw_title in [
                format!("~{separator}{marker}"),
                format!("{marker}{separator}~"),
            ] {
                assert_eq!(
                    terminal_display_title(&raw_title, "fish", Some("fish"), Some("~"), None),
                    format!("fish{separator}~{separator}{marker}")
                );
            }
            assert_eq!(
                terminal_display_title(
                    &format!("[lewis] /remote/path{separator}{marker}"),
                    "ssh",
                    None,
                    Some("~"),
                    Some("fish"),
                ),
                format!("ssh - [lewis] fish - /remote/path - {marker}")
            );
        }
    }

    #[test]
    fn fish_home_directory_keeps_tilde_in_terminal_title() {
        assert_eq!(
            terminal_display_title("~ - Terminal", "fish", Some("fish"), Some("~"), None),
            "fish - ~ - Terminal"
        );
    }

    #[test]
    fn fish_command_directory_titles_do_not_repeat_the_command_or_split_directory_names() {
        let struck_terminal =
            "T\u{0336}e\u{0336}r\u{0336}m\u{0336}i\u{0336}n\u{0336}a\u{0336}l\u{0336}";
        for process in ["fish", "htop", "nvtop"] {
            for path in [
                "~",
                "~/repos/xfce4-terminal",
                "/tmp/directory with spaces",
                "~/directory - with | separators",
                "~/\u{65e5}\u{672c}\u{8a9e}",
            ] {
                for marker in ["Terminal", struck_terminal] {
                    for separator in [" - ", " | "] {
                        for raw in [
                            format!("{process} {path}{separator}{marker}"),
                            format!("{marker}{separator}{process} {path}"),
                        ] {
                            for cwd in [None, Some(path)] {
                                assert_eq!(
                                    terminal_display_title(&raw, process, Some(process), cwd, None),
                                    format!("{process}{separator}{path}{separator}{marker}"),
                                    "{raw}, {cwd:?}"
                                );
                            }
                        }
                    }
                }
                assert_eq!(
                    terminal_display_title(
                        &format!("{process} {path}"),
                        process,
                        Some(process),
                        Some(path),
                        None
                    ),
                    format!("{process} - {path} - Terminal")
                );
            }
        }
    }

    #[test]
    fn fish_command_directory_titles_use_full_process_cwd_and_preserve_style_and_parents() {
        for process in ["fish", "htop"] {
            for raw_path in [
                "~/r/x/xfce4-terminal",
                "~/directory with spaces",
                "~/directory - with separators",
            ] {
                assert_eq!(
                    terminal_display_title(
                        &format!("{process} {raw_path} - Terminal"),
                        process,
                        Some(process),
                        Some("~/repos/xfce4-terminal"),
                        None
                    ),
                    format!("{process} - ~/repos/xfce4-terminal - Terminal")
                );
            }
        }
        assert_eq!(
            terminal_display_title(
                "fish ~/r/x/xfce4-terminal - Terminal",
                "fish",
                Some("fish"),
                Some("~/repos/xfce4-terminal"),
                Some("codex")
            ),
            "codex - fish - ~/repos/xfce4-terminal - Terminal"
        );
        assert_eq!(
            terminal_display_title(
                "f\u{0336}i\u{0336}s\u{0336}h\u{0336} ~/old - Terminal",
                "fish",
                Some("fish"),
                Some("~/repos/xfce4-terminal"),
                None
            ),
            "f\u{0336}i\u{0336}s\u{0336}h\u{0336} - ~/repos/xfce4-terminal - Terminal"
        );
        assert_eq!(
            terminal_display_title(
                "fish \u{280b} ~/old - Terminal",
                "fish",
                Some("fish"),
                Some("~/repos/xfce4-terminal"),
                None
            ),
            "fish - \u{280b} ~/repos/xfce4-terminal - Terminal"
        );
    }

    #[test]
    fn fish_command_directory_handling_does_not_consume_existing_agent_task_fields() {
        for process in ["pi", "codex"] {
            assert_eq!(
                terminal_display_title(
                    &format!("{process} ~/tasks/current - current task - Terminal"),
                    process,
                    Some(process),
                    Some("~/tasks/current"),
                    None
                ),
                format!("{process} - ~/tasks/current - current task - Terminal")
            );
        }
    }

    #[test]
    fn ssh_fish_command_directory_titles_do_not_repeat_remote_shell_or_use_local_cwd() {
        for parent in [None, Some("fish"), Some("bash")] {
            for path in [
                "~",
                "~/remote/directory with spaces",
                "/remote/directory - with separators",
            ] {
                let raw = format!("[remotehost] fish {path} - Terminal");
                assert_eq!(
                    terminal_display_title(
                        &raw,
                        "ssh",
                        Some("ssh remotehost"),
                        Some("~/local/path"),
                        parent
                    ),
                    format!("ssh - [remotehost] fish - {path} - Terminal")
                );
            }
        }
    }

    #[test]
    fn nested_shell_does_not_hide_foreground_codex_process() {
        let ppid_to_children =
            HashMap::from([(1, vec![2]), (2, vec![3]), (3, vec![4]), (4, vec![5])]);
        let pid_to_name = HashMap::from([
            (2, "fish".to_string()),
            (3, "fish".to_string()),
            (4, "codex".to_string()),
            (5, "plasma-browser-".to_string()),
        ]);
        let stats = HashMap::from([
            (
                2,
                ProcessStat {
                    pid: 2,
                    name: "fish".to_string(),
                    exited: false,
                    ppid: 1,
                    process_group: 2,
                    session: 2,
                    tty: 10,
                    foreground_process_group: 4,
                },
            ),
            (
                3,
                ProcessStat {
                    pid: 3,
                    name: "fish".to_string(),
                    exited: false,
                    ppid: 2,
                    process_group: 3,
                    session: 2,
                    tty: 10,
                    foreground_process_group: 4,
                },
            ),
            (
                4,
                ProcessStat {
                    pid: 4,
                    name: "codex".to_string(),
                    exited: false,
                    ppid: 3,
                    process_group: 4,
                    session: 2,
                    tty: 10,
                    foreground_process_group: 4,
                },
            ),
            (
                5,
                ProcessStat {
                    pid: 5,
                    name: "plasma-browser-".to_string(),
                    exited: false,
                    ppid: 4,
                    process_group: 5,
                    session: 5,
                    tty: 11,
                    foreground_process_group: 5,
                },
            ),
        ]);

        assert_eq!(
            find_terminal_leaf_with_stat_reader(1, &ppid_to_children, &pid_to_name, |pid| stats
                .get(&pid)
                .cloned(),),
            Some((4, "codex".to_string()))
        );
        assert_eq!(
            find_terminal_leaf_with_stat_reader(2, &ppid_to_children, &pid_to_name, |pid| stats
                .get(&pid)
                .cloned(),),
            Some((4, "codex".to_string()))
        );
    }

    #[test]
    fn spinner_is_not_duplicated_on_terminal_cwd_segment() {
        assert_eq!(
            terminal_display_title(
                "⠋ dictai - ⠋ ~ - Terminal",
                "codex",
                Some("codex resume --last"),
                Some("~"),
                None,
            ),
            "codex - ⠋ dictai - ~ - Terminal"
        );
    }

    #[test]
    fn spinner_on_cwd_basename_is_merged_into_full_cwd() {
        assert_eq!(
            terminal_display_title(
                "⠸ dictai - Terminal",
                "codex",
                Some("codex resume --last"),
                Some("~/Dev/sites/dictai"),
                None,
            ),
            "codex - ⠸ ~/Dev/sites/dictai - Terminal"
        );
    }

    #[test]
    fn action_required_status_is_not_duplicated_when_adding_cwd() {
        assert_eq!(
            terminal_display_title(
                "[ . ] Action Required | dictionary-extension - Terminal",
                "codex",
                Some("codex resume --last"),
                Some("~"),
                None,
            ),
            "codex - [ . ] Action Required - dictionary-extension - ~ - Terminal"
        );
    }

    #[test]
    fn codex_child_process_keeps_codex_in_terminal_title() {
        let process_chain = vec![
            ProcessChainEntry {
                pid: 20,
                name: "curl".to_string(),
                exe_path: None,
            },
            ProcessChainEntry {
                pid: 19,
                name: "codex-code-mode".to_string(),
                exe_path: None,
            },
        ];

        let parent_program = terminal_parent_program("curl", &process_chain);
        assert_eq!(parent_program, Some("codex"));
        assert_eq!(
            terminal_display_title(
                "codex - ~/Dev/applicationlauncher - Terminal",
                "curl",
                Some("curl https://example.com"),
                Some("~/Dev/applicationlauncher"),
                parent_program,
            ),
            "codex - curl - ~/Dev/applicationlauncher - Terminal"
        );
    }

    #[test]
    fn ssh_terminal_title_keeps_remote_shell_and_path() {
        let process_chain = vec![
            ProcessChainEntry {
                pid: 20,
                name: "ssh".to_string(),
                exe_path: Some(PathBuf::from("/usr/bin/ssh")),
            },
            ProcessChainEntry {
                pid: 19,
                name: "fish".to_string(),
                exe_path: Some(PathBuf::from("/usr/bin/fish")),
            },
        ];
        let parent_program = terminal_parent_program("ssh", &process_chain);

        assert_eq!(parent_program, Some("fish"));
        assert_eq!(
            terminal_display_title(
                "[lewis] /m/l/w/Program Files - Terminal",
                "ssh",
                Some("ssh lewis@192.168.50.30"),
                Some("~"),
                parent_program,
            ),
            "ssh - [lewis] fish - /m/l/w/Program Files - Terminal"
        );
    }

    #[test]
    fn terminal_leaf_filter_rejects_detached_browser_helpers() {
        let shell = parse_proc_stat("100 (fish) S 10 100 100 34840 200").unwrap();
        let codex = parse_proc_stat("200 (codex) S 100 200 100 34840 200").unwrap();
        let curl = parse_proc_stat("201 (curl) S 200 200 100 34840 200").unwrap();
        let browser = parse_proc_stat("300 (plasma-browser-) S 200 300 300 34841 300").unwrap();

        assert!(is_terminal_foreground_process(&codex, &shell));
        assert!(is_terminal_foreground_process(&curl, &shell));
        assert!(!is_terminal_foreground_process(&browser, &shell));
    }

    #[test]
    fn typo_highlight_for_mpv_has_visible_yellow_word() {
        let title = "what is the generic term for a movie and an episode - Google Search";
        let segments = title_highlight_segments(title, "mpv");

        assert!(
            segments
                .iter()
                .any(|(start, end, is_red)| !*is_red && &title[*start..*end] == "movie"),
            "expected mpv typo match to visibly highlight movie, got {segments:?}"
        );
    }

    #[test]
    fn focus_text_around_typo_match_does_not_panic() {
        let title = "python3 whisper_service.py faster-whisper | /home/lewis/Dev/assistant/.venv/bin/python3 whisper_service.py";
        let focused = focus_text_around_match(title, "whipser", None, None, 40);

        assert!(focused.contains("whisper"));
    }

    #[test]
    fn focused_title_uses_ranked_visible_match_for_mpv_gimp_match() {
        let title = "colour 8-bit non-linear integer, sRGB IEC61966-2.1, 1 layer, 3840x2160, imported image metadata for a screenshot edited in GIMP";
        let fields = [SearchField {
            priority: 0,
            value: "gimp",
        }];
        let candidate = MetadataCandidate {
            key: "gimp",
            fields: &fields,
            score: 0.0,
        };
        let rank = MetadataQuery::new("mpv")
            .unwrap()
            .with_typo_fallback(true)
            .search_rank(candidate)
            .unwrap();
        let focused = focus_text_around_match(title, "mpv", Some("gimp"), Some(&rank), 70);

        assert!(
            focused.to_lowercase().contains("gimp"),
            "expected focused title to include GIMP match, got {focused}"
        );
        let segments =
            title_highlight_segments_with_ranked_field(&focused, "mpv", Some("gimp"), Some(&rank));
        assert!(
            segments.iter().any(|(start, end, is_red)| !*is_red
                && focused[*start..*end].eq_ignore_ascii_case("gimp")),
            "expected focused title to visibly highlight GIMP, got {focused}"
        );
        assert!(
            segments
                .iter()
                .all(|(start, end, _)| end.saturating_sub(*start) < focused.len()),
            "should not highlight the whole focused title: {segments:?}"
        );
    }

    #[test]
    fn strikethrough_titles_match_plain_queries_and_keep_original_highlight_offsets() {
        for mark in ['\u{0335}', '\u{0336}'] {
            let struck: String = "codex".chars().flat_map(|ch| [ch, mark]).collect();
            let title = format!(
                "\u{2807} \u{3bb} {struck} ~/tasks/usbtree - Build USB speed diagnostic CLI - Terminal"
            );
            assert_eq!(search_projection(&struck), "codex");
            let values = vec![(0, title.clone())];
            let document =
                crate::search::PreparedSearchDocument::new("fixture".into(), values.clone());
            let (base, typo) = search_queries("codex").unwrap();
            assert!(base.search_rank_prepared(document.candidate(0.0)).is_some());
            assert_eq!(
                title_match_ranges(&title, "codex")
                    .iter()
                    .map(|(start, end)| &title[*start..*end])
                    .collect::<Vec<_>>(),
                [struck.as_str()]
            );
            let (_, display, segments, is_typo) =
                compute_display_title_and_highlights(&title, &values, &base, &typo, 512)
                    .expect("a plain query must match the decorated title itself");
            assert!(!is_typo);
            assert!(
                segments
                    .iter()
                    .any(|(start, end, exact)| *exact && display[*start..*end] == struck)
            );
            let job = highlighted_title_job_from_segments(&display, 14.0, &segments);
            assert_eq!(job.text, title.replace(mark, ""));
            assert!(
                job.sections
                    .iter()
                    .any(|section| &job.text[section.byte_range.clone()] == "codex"
                        && section.format.strikethrough.width > 0.0
                        && section.format.color == egui::Color32::from_rgb(235, 90, 90))
            );

            let (base, typo) = search_queries("usbtree").unwrap();
            let (_, display, segments, _) =
                compute_display_title_and_highlights(&title, &values, &base, &typo, 512).unwrap();
            assert!(
                segments
                    .iter()
                    .any(|(start, end, exact)| *exact && &display[*start..*end] == "usbtree")
            );
        }
    }

    #[test]
    fn strikethrough_title_typo_matches_remain_yellow() {
        let title = "c\u{0336}o\u{0336}d\u{0336}e\u{0336}x\u{0336} - Terminal";
        let values = vec![(0, title.into())];
        let (base, typo) = search_queries("codxe").unwrap();
        let (_, display, segments, is_typo) =
            compute_display_title_and_highlights(title, &values, &base, &typo, 512)
                .expect("typo fallback should see the undecorated program name");
        assert!(is_typo);
        let job = highlighted_title_job_from_segments(&display, 14.0, &segments);
        assert!(
            job.sections
                .iter()
                .any(|section| &job.text[section.byte_range.clone()] == "codex"
                    && section.format.strikethrough.width > 0.0
                    && section.format.color == egui::Color32::from_rgb(235, 196, 72))
        );
    }

    #[test]
    fn strikethrough_title_rendering_preserves_partial_colors_without_box_glyphs() {
        let struck = "c\u{0336}o\u{0336}d\u{0336}e\u{0336}x\u{0336}";
        let title = format!("\u{0336}prefix {struck} - \u{2807} ~/tasks/usbtree");
        let start = title.find('c').unwrap();
        let second = start + "c\u{0336}".len();
        let fourth = second + "o\u{0336}d\u{0336}".len();
        for segments in [
            vec![],
            vec![(start, start + 1, true), (second, fourth, false)],
        ] {
            let job = highlighted_title_job_from_segments(&title, 14.0, &segments);
            assert_eq!(job.text, "prefix codex - \u{2807} ~/tasks/usbtree");
            let strokes = job
                .sections
                .iter()
                .filter(|section| section.format.strikethrough.width > 0.0)
                .map(|section| (&job.text[section.byte_range.clone()], section.format.color))
                .collect::<Vec<_>>();
            if segments.is_empty() {
                assert_eq!(strokes, [("codex", egui::Color32::WHITE)]);
                assert_eq!(
                    job.sections.len(),
                    3,
                    "equal formatting must coalesce, not create a section per letter"
                );
            } else {
                assert_eq!(
                    strokes,
                    [
                        ("c", egui::Color32::from_rgb(235, 90, 90)),
                        ("od", egui::Color32::from_rgb(235, 196, 72)),
                        ("ex", egui::Color32::WHITE),
                    ]
                );
            }
            let ctx = egui::Context::default();
            let output = ctx.run(egui::RawInput::default(), |ctx| {
                egui::CentralPanel::default().show(ctx, |ui| {
                    ui.label(job.clone());
                });
            });
            assert!(output.shapes.iter().any(|shape| matches!(&shape.shape,
                egui::Shape::Text(text) if text.galley.job.text == job.text)));
        }
    }

    #[test]
    fn history_titles_render_strikethrough_without_boxes_and_keep_popup_styling() {
        for mark in ['\u{0335}', '\u{0336}'] {
            let decorated: String = "Terminal"
                .chars()
                .flat_map(|character| [character, mark])
                .collect();
            let title = format!("codex - \u{2807} ~/tasks/film - {decorated}");
            let original = title.clone();
            let ctx = egui::Context::default();
            let font = egui::FontId::monospace(17.0);
            let color = egui::Color32::from_rgb(200, 180, 150);
            ctx.style_mut(|style| {
                style.override_font_id = Some(font.clone());
                style.visuals.override_text_color = Some(color);
            });
            let output = ctx.run(egui::RawInput::default(), |ctx| {
                egui::CentralPanel::default().show(ctx, |ui| {
                    helpers::history_title_label(ui, &title);
                });
            });
            let job = output
                .shapes
                .iter()
                .find_map(|shape| match &shape.shape {
                    egui::Shape::Text(text) => Some(&text.galley.job),
                    _ => None,
                })
                .expect("the history title must be painted");
            assert_eq!(job.text, "codex - \u{2807} ~/tasks/film - Terminal");
            let struck = job
                .sections
                .iter()
                .filter(|section| section.format.strikethrough.width > 0.0)
                .map(|section| &job.text[section.byte_range.clone()])
                .collect::<Vec<_>>();
            assert_eq!(struck, ["Terminal"]);
            assert!(
                job.sections
                    .iter()
                    .all(|section| section.format.font_id == font && section.format.color == color)
            );
            assert_eq!(
                title, original,
                "rendering must not rewrite the stored title"
            );
        }
    }

    #[test]
    fn history_titles_without_strikethrough_keep_their_original_text() {
        for title in [
            "~ - Terminal",
            "\u{2807} codex - ~/tasks/film - Terminal",
            "Caf\u{00e9} - e\u{0301} - Mousepad",
        ] {
            let ctx = egui::Context::default();
            let output = ctx.run(egui::RawInput::default(), |ctx| {
                egui::CentralPanel::default().show(ctx, |ui| {
                    helpers::history_title_label(ui, title);
                });
            });
            assert!(output.shapes.iter().any(|shape| matches!(&shape.shape,
                egui::Shape::Text(text) if text.galley.job.text == title
                    && text.galley.job.sections.iter().all(|section| section.format.strikethrough.width == 0.0)
            )));
        }
    }

    #[test]
    fn highlighted_title_job_ignores_invalid_ranges() {
        let title = "movie";
        let segments = [(0, title.len() + 10, false), (1, 3, false)];

        highlighted_title_job_from_segments(title, 12.0, &segments);
    }

    #[test]
    fn titleless_application_clients_are_not_listed_as_windows() {
        let mut icon_cache = HashMap::new();
        let ppid_to_children = HashMap::new();
        let pid_to_name = HashMap::new();
        let pid_to_ppid = HashMap::new();
        let window = build_window_info(
            "mousepad-internal-client".to_string(),
            String::new(),
            "Org.xfce.mousepad".to_string(),
            Some("org.xfce.mousepad".to_string()),
            None,
            None,
            Some(false),
            "breeze-dark",
            &mut icon_cache,
            &ppid_to_children,
            &pid_to_name,
            &pid_to_ppid,
            &[],
        );

        assert!(window.is_none());
    }

    #[test]
    fn compact_unregistered_chromium_extension_surfaces_are_not_listed() {
        let mut icon_cache = HashMap::new();
        let window = build_window_info(
            "extension-popup".to_string(),
            "transparency".to_string(),
            "chrome-aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa-Default".to_string(),
            Some("chrome-aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa-Default".to_string()),
            Some(1234),
            Some((0, 0, 150, 478)),
            Some(false),
            "breeze-dark",
            &mut icon_cache,
            &HashMap::new(),
            &HashMap::new(),
            &HashMap::new(),
            &[],
        );

        assert!(window.is_none());
    }

    #[test]
    fn test_compute_display_title_and_highlights_typo() {
        let base_query = MetadataQuery::new("fiom").unwrap();
        let typo_query = MetadataQuery::new("fiom").unwrap().with_typo_fallback(true);
        let search_values = vec![(0, "fish".to_string())];
        let (_rank, display_title, highlights, title_is_typo) =
            compute_display_title_and_highlights(
                "fish",
                &search_values,
                &base_query,
                &typo_query,
                70,
            )
            .unwrap();
        println!("display_title: {}", display_title);
        println!("highlights: {:?}", highlights);
        println!("title_is_typo: {}", title_is_typo);
        assert_eq!(display_title, "fish");
        assert_eq!(highlights, vec![(0, 4, false)]);
        assert!(title_is_typo);
    }

    #[test]
    fn settings_sanitize_nonfinite_and_out_of_range_values() {
        let settings = LauncherSettings {
            ui_scale: f32::NAN,
            win_row_height: 1_000.0,
            app_scroll_sensitivity: f32::NEG_INFINITY,
            info_scroll_sensitivity: f32::NAN,
            ..LauncherSettings::default()
        }
        .sanitized();

        assert_eq!(settings.ui_scale, LauncherSettings::default().ui_scale);
        assert_eq!(settings.win_row_height, 100.0);
        assert_eq!(
            settings.info_scroll_sensitivity,
            LauncherSettings::default().info_scroll_sensitivity
        );
        assert_eq!(
            settings.app_scroll_sensitivity,
            LauncherSettings::default().app_scroll_sensitivity
        );
    }

    #[test]
    fn search_projection_keeps_unicode_ranges_safe() {
        let projected = search_projection("GIMP — İmage");
        assert_eq!(projected.len(), "GIMP — İmage".chars().count());
        assert_eq!(projected, "gimp -  mage");
        assert!(search_queries("mpv").is_some());
    }

    #[test]
    fn searching_pi_finds_native_terminal_captions_without_a_pane_overlay() {
        let windows: Vec<_> = [
            (
                "girls",
                "xfce4-terminal",
                "tmux: girls - \u{03c0}\u{0336} - ~/tasks/girls - Terminal",
            ),
            (
                "direct",
                "xfce4-terminal",
                "Terminal - \u{03c0} - ~/tasks/chat",
            ),
            ("math", "firefox", "\u{03c0} - Geometry"),
            ("fish", "xfce4-terminal", "fish - \u{03c0} - Terminal"),
        ]
        .into_iter()
        .map(|(id, class, title)| {
            let mut window = test_window_info(title);
            window.id = id.into();
            window.class = class.into();
            window.active_process = Some("bash".into());
            window.cwd_path = None;
            window.command_line = None;
            window.command_summary = None;
            window
        })
        .collect();
        let documents: Vec<_> = windows.iter().map(window_search_document).collect();
        let (base, typo) = search_queries("pi").unwrap();
        let matches =
            ranked_window_matches(&windows, &documents, &base, &typo, None, false, |_| true);
        assert_eq!(matches.len(), 2);
        for item in &matches {
            assert!(matches!(item.window.id.as_str(), "girls" | "direct"));
            assert!(
                item.highlight_segments.iter().any(|&(start, end, exact)| {
                    exact && &item.display_title[start..end] == "pi"
                })
            );
        }
    }

    #[test]
    fn punctuation_only_search_queries_match_literal_symbols_without_fuzzy_fallback() {
        for symbol in ["~", "/", "::", "++", "[!]", ".", "_"] {
            let (base, typo) = search_queries(&format!(" {symbol} ")).unwrap();
            let value = format!("tool {symbol} project");
            let document = crate::search::PreparedSearchDocument::new(
                "literal".into(),
                vec![(0, value.clone())],
            );
            assert_eq!(
                base.search_rank_prepared(document.candidate(0.0)),
                typo.search_rank_prepared(document.candidate(0.0))
            );
            let (_, display, highlights, is_typo) =
                compute_display_title_and_highlights(&value, &document.values, &base, &typo, 512)
                    .unwrap();
            assert_eq!(display, value);
            assert_eq!(highlights, vec![(5, 5 + symbol.len(), true)], "{symbol}");
            assert!(!is_typo);
            let unrelated = crate::search::PreparedSearchDocument::new(
                "unrelated".into(),
                vec![(0, "no punctuation here".into())],
            );
            assert!(
                base.search_rank_prepared(unrelated.candidate(0.0))
                    .is_none()
            );
            assert!(
                typo.search_rank_prepared(unrelated.candidate(0.0))
                    .is_none()
            );
        }
        for empty in ["", " ", "\t\n", "\u{0336}"] {
            assert!(search_queries(empty).is_none());
        }
    }

    #[test]
    fn punctuation_only_window_search_preserves_recent_order_and_excludes_nonmatching_windows() {
        let windows: Vec<_> = [
            ("older", "fish - ~/work - Terminal", 100),
            ("unrelated", "Editor", 300),
            ("newer", "fish - ~/longer-project - Terminal", 200),
        ]
        .into_iter()
        .map(|(id, title, activated)| {
            let mut window = test_window_info(title);
            window.id = id.into();
            window.cwd_path = Some("/tmp/fixture".into());
            window.last_activated_at_ms = Some(activated);
            window
        })
        .collect();
        let documents: Vec<_> = windows.iter().map(window_search_document).collect();
        let (base, typo) = search_queries("~").unwrap();
        for recent in [false, true] {
            let matches =
                ranked_window_matches(&windows, &documents, &base, &typo, None, recent, |_| true);
            assert_eq!(matches.len(), 2);
            assert!(
                matches
                    .iter()
                    .all(|item| item.window.id != "unrelated" && !item.title_is_typo)
            );
            for item in &matches {
                assert!(!item.highlight_segments.is_empty());
                assert!(
                    item.highlight_segments
                        .iter()
                        .all(|(start, end, exact)| *exact
                            && &item.display_title[*start..*end] == "~")
                );
            }
            if recent {
                assert_eq!(
                    matches
                        .iter()
                        .map(|item| item.window.id.as_str())
                        .collect::<Vec<_>>(),
                    ["newer", "older"]
                );
            }
        }
    }

    #[test]
    fn punctuation_only_application_search_keeps_symbol_only_names_and_settings_filtering() {
        let apps: Vec<_> = [
            ("~", "home", false),
            ("Plain", "plain", false),
            ("Settings~", "settings", true),
        ]
        .into_iter()
        .map(|(name, stem, settings)| AppInfo {
            name: name.into(),
            exec: format!("/opt/{stem}"),
            desktop_file_path: format!("/fixture/{stem}.desktop").into(),
            comment: None,
            icon_path: None,
            is_settings_module: settings,
        })
        .collect();
        let documents: Vec<_> = apps.iter().map(app_search_document).collect();
        let pinned = vec![apps[0].desktop_file_path.clone()];
        let (base, typo) = search_queries("~").unwrap();
        for show_settings in [false, true] {
            let matches = ranked_app_matches(
                &apps,
                &documents,
                &pinned,
                show_settings,
                &base,
                &typo,
                None,
            );
            assert_eq!(matches.len(), if show_settings { 2 } else { 1 });
            assert_eq!(matches[0].app.name, "~");
            assert!(matches[0].is_pinned);
            assert!(
                matches
                    .iter()
                    .all(|item| item.app.name != "Plain" && !item.title_is_typo)
            );
            assert!(matches[0].highlight_segments.iter().any(
                |(start, end, exact)| *exact && &matches[0].display_title[*start..*end] == "~"
            ));
        }
    }

    #[test]
    fn punctuation_only_highlights_keep_unicode_strikes_repeated_matches_and_crop_focus() {
        let title = "🙂 c\u{0336}o\u{0336}d\u{0336}e\u{0336}x\u{0336} - ~\u{0336}/work - ~/other - Terminal";
        let values = vec![(0, title.into())];
        let (base, typo) = search_queries("~").unwrap();
        let (_, display, segments, is_typo) =
            compute_display_title_and_highlights(title, &values, &base, &typo, 512).unwrap();
        assert_eq!(display, title);
        assert!(!is_typo);
        assert_eq!(segments.len(), 2);
        assert_eq!(&display[segments[0].0..segments[0].1], "~\u{0336}");
        assert_eq!(&display[segments[1].0..segments[1].1], "~");
        assert!(segments.iter().all(|(_, _, exact)| *exact));
        let title = format!("{} :: exact symbol", "long leading text ".repeat(20));
        let (base, typo) = search_queries("::").unwrap();
        let (_, display, segments, is_typo) =
            compute_display_title_and_highlights(&title, &[(0, title.clone())], &base, &typo, 40)
                .unwrap();
        assert!(display.starts_with("..."));
        assert!(!is_typo);
        assert!(
            segments
                .iter()
                .any(|(start, end, exact)| *exact && &display[*start..*end] == "::")
        );
        assert_eq!(
            title_highlight_segments("tool ~ and ~", "~"),
            vec![(5, 6, true), (11, 12, true)]
        );
        assert_eq!(
            fuzzy_rank_visible_match_ranges("tool~and~more", "~"),
            vec![(4, 5), (8, 9)]
        );
    }
}
