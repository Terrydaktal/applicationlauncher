use super::*;

pub(crate) fn current_output_geometries() -> Vec<OutputGeometry> {
    let output = crate::process::output_with_timeout(
        {
            let mut command = Command::new("kscreen-doctor");
            command.arg("-j");
            command
        },
        Duration::from_secs(2),
    );
    let Ok(output) = output else {
        return Vec::new();
    };
    let Ok(document) = serde_json::from_slice::<serde_json::Value>(&output.stdout) else {
        return Vec::new();
    };
    parse_output_geometries(&document)
}

pub(super) fn parse_output_geometries(document: &serde_json::Value) -> Vec<OutputGeometry> {
    let mut outputs = document["outputs"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|output| output["enabled"].as_bool().unwrap_or(false))
        .filter_map(|output| {
            let scale = output["scale"].as_f64().unwrap_or(1.0).max(0.01);
            let width = (output["size"]["width"].as_f64()? / scale).round() as i32;
            let height = (output["size"]["height"].as_f64()? / scale).round() as i32;
            Some((
                output["priority"].as_i64().unwrap_or(i64::MAX),
                OutputGeometry {
                    name: output["name"].as_str()?.to_string(),
                    x: output["pos"]["x"].as_f64()?.round() as i32,
                    y: output["pos"]["y"].as_f64()?.round() as i32,
                    width,
                    height,
                    scale_milli: (scale * 1_000.0).round() as i32,
                },
            ))
        })
        .collect::<Vec<_>>();
    outputs.sort_by_key(|(priority, _)| *priority);
    outputs.into_iter().map(|(_, output)| output).collect()
}

fn saved_layout_geometry(wanted: &TrackedWindow) -> WindowGeometry {
    if wanted.maximized
        || wanted.maximized_horizontally
        || wanted.maximized_vertically
        || wanted.fullscreen
    {
        wanted.normal_geometry.unwrap_or(WindowGeometry {
            x: wanted.x,
            y: wanted.y,
            width: wanted.width,
            height: wanted.height,
        })
    } else {
        WindowGeometry {
            x: wanted.x,
            y: wanted.y,
            width: wanted.width,
            height: wanted.height,
        }
    }
}

pub(crate) fn layout_target(wanted: &TrackedWindow, outputs: &[OutputGeometry]) -> LayoutTarget {
    let saved_geometry = saved_layout_geometry(wanted);
    if !saved_geometry.is_valid() {
        return LayoutTarget {
            geometry: None,
            output_name: None,
            adjustment: Some("Saved geometry was unavailable".into()),
        };
    }
    if outputs.is_empty() {
        return LayoutTarget {
            geometry: Some(saved_geometry),
            output_name: (!wanted.output.is_empty()).then(|| wanted.output.clone()),
            adjustment: Some(
                "Current monitor topology was unavailable; used saved coordinates".into(),
            ),
        };
    }

    let target_output = outputs
        .iter()
        .find(|output| output.name == wanted.output)
        .or_else(|| {
            wanted.output_geometry.as_ref().and_then(|saved_output| {
                outputs.iter().max_by_key(|output| {
                    overlap_area(
                        WindowGeometry {
                            x: saved_output.x,
                            y: saved_output.y,
                            width: saved_output.width,
                            height: saved_output.height,
                        },
                        WindowGeometry {
                            x: output.x,
                            y: output.y,
                            width: output.width,
                            height: output.height,
                        },
                    )
                })
            })
        })
        .unwrap_or(&outputs[0]);

    let (geometry, adjusted) = if let Some(saved_output) = wanted
        .output_geometry
        .as_ref()
        .filter(|output| output.width > 0 && output.height > 0)
    {
        let geometry = WindowGeometry {
            x: map_axis(
                saved_geometry.x,
                saved_geometry.width,
                saved_output.x,
                saved_output.width,
                target_output.x,
                target_output.width,
            ),
            y: map_axis(
                saved_geometry.y,
                saved_geometry.height,
                saved_output.y,
                saved_output.height,
                target_output.y,
                target_output.height,
            ),
            width: saved_geometry.width.min(target_output.width).max(1),
            height: saved_geometry.height.min(target_output.height).max(1),
        };
        let adjusted = geometry != saved_geometry || saved_output.name != target_output.name;
        (geometry, adjusted)
    } else {
        let geometry = clamp_geometry(saved_geometry, target_output);
        (
            geometry,
            geometry != saved_geometry
                || (!wanted.output.is_empty() && wanted.output != target_output.name),
        )
    };
    LayoutTarget {
        geometry: Some(geometry),
        output_name: Some(target_output.name.clone()),
        adjustment: adjusted.then(|| {
            format!(
                "Translated saved geometry from {} to {} for the current monitor topology",
                wanted
                    .output_geometry
                    .as_ref()
                    .map(|output| output.name.as_str())
                    .unwrap_or(wanted.output.as_str()),
                target_output.name
            )
        }),
    }
}

fn map_axis(
    position: i32,
    size: i32,
    saved_origin: i32,
    saved_extent: i32,
    target_origin: i32,
    target_extent: i32,
) -> i32 {
    let target_size = size.min(target_extent).max(1);
    let saved_span = (saved_extent - size).max(0);
    let target_span = (target_extent - target_size).max(0);
    if saved_span == 0 {
        return target_origin;
    }
    let relative = (position - saved_origin).clamp(0, saved_span) as f64 / saved_span as f64;
    target_origin + (relative * target_span as f64).round() as i32
}

fn clamp_geometry(mut geometry: WindowGeometry, output: &OutputGeometry) -> WindowGeometry {
    geometry.width = geometry.width.min(output.width).max(1);
    geometry.height = geometry.height.min(output.height).max(1);
    geometry.x = geometry
        .x
        .clamp(output.x, output.x + output.width - geometry.width);
    geometry.y = geometry
        .y
        .clamp(output.y, output.y + output.height - geometry.height);
    geometry
}

fn overlap_area(left: WindowGeometry, right: WindowGeometry) -> i64 {
    let width = (left.x + left.width).min(right.x + right.width) - left.x.max(right.x);
    let height = (left.y + left.height).min(right.y + right.height) - left.y.max(right.y);
    i64::from(width.max(0)) * i64::from(height.max(0))
}

pub(crate) fn apply_layout_batch(
    layouts: &[(usize, Vec<Vec<String>>)],
    deadline: Instant,
) -> HashMap<usize, String> {
    let kdotool = crate::process::kdotool_path();
    run_layout_batch(
        layouts,
        |args| {
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::TimedOut,
                    "Restore layout deadline expired",
                ));
            }
            let mut command = Command::new(&kdotool);
            command.args(args);
            crate::process::status_with_timeout(command, remaining.min(Duration::from_secs(3)))
        },
        || {
            let remaining = deadline.saturating_duration_since(Instant::now());
            std::thread::sleep(remaining.min(Duration::from_millis(50)));
        },
    )
}

pub(super) fn run_layout_batch(
    layouts: &[(usize, Vec<Vec<String>>)],
    mut run: impl FnMut(&[String]) -> std::io::Result<ExitStatus>,
    mut wait_for_resize: impl FnMut(),
) -> HashMap<usize, String> {
    const MAX_WINDOWS_PER_SCRIPT: usize = 16;
    let mut errors = HashMap::new();
    for phase in 0..2 {
        let commands = layouts
            .iter()
            .filter(|(index, _)| !errors.contains_key(index))
            .filter_map(|(index, phases)| Some((*index, phases.get(phase)?.as_slice())))
            .collect::<Vec<_>>();
        if phase == 1 && !commands.is_empty() {
            // Let KWin settle all first-phase resizes before moving those windows.
            wait_for_resize();
        }
        for chunk in commands.chunks(MAX_WINDOWS_PER_SCRIPT) {
            run_layout_script(chunk, phase, &mut run, &mut errors);
        }
    }
    errors
}

fn run_layout_script(
    windows: &[(usize, &[String])],
    phase: usize,
    run: &mut impl FnMut(&[String]) -> std::io::Result<ExitStatus>,
    errors: &mut HashMap<usize, String>,
) {
    let args = windows
        .iter()
        .flat_map(|(_, args)| *args)
        .cloned()
        .collect::<Vec<_>>();
    let error = match run(&args) {
        Ok(status) if status.success() => return,
        Ok(_) if windows.len() > 1 => {
            // A vanished or rejected window must not prevent other windows from being placed.
            let (left, right) = windows.split_at(windows.len() / 2);
            run_layout_script(left, phase, run, errors);
            run_layout_script(right, phase, run, errors);
            return;
        }
        Ok(status) => format!("kdotool exited with {status}"),
        Err(error) => error.to_string(),
    };
    for (index, _) in windows {
        errors.insert(*index, format!("Layout phase {}: {error}", phase + 1));
    }
}

pub(crate) fn layout_command_batches(
    id: &str,
    wanted: &TrackedWindow,
    target: &LayoutTarget,
) -> Vec<Vec<String>> {
    let mut resize_args = Vec::new();
    if wanted.on_all_desktops {
        resize_args.extend(["set_desktop_for_window".into(), id.into(), "all".into()]);
    } else if wanted.desktop > 0 {
        resize_args.extend([
            "set_desktop_for_window".into(),
            id.into(),
            wanted.desktop.to_string(),
        ]);
    }

    let mut clear_state = vec!["windowstate".into()];
    if wanted.minimized {
        clear_state.extend(["--add".into(), "minimized".into()]);
    }
    for property in [
        "fullscreen",
        "maximized",
        "maximized_horz",
        "maximized_vert",
        "minimized",
        "above",
        "below",
        "shaded",
        "skip_taskbar",
        "skip_pager",
        "no_border",
    ] {
        if property == "minimized" && wanted.minimized {
            continue;
        }
        clear_state.extend(["--remove".into(), property.into()]);
    }
    resize_args.extend(state_args_with_window(clear_state, id));

    let mut pre_geometry_state = vec!["windowstate".into()];
    for (enabled, property) in [
        (wanted.keep_above, "above"),
        (wanted.keep_below, "below"),
        (wanted.skip_taskbar, "skip_taskbar"),
        (wanted.skip_pager, "skip_pager"),
        (wanted.no_border, "no_border"),
    ] {
        if enabled {
            pre_geometry_state.extend(["--add".into(), property.into()]);
        }
    }
    if pre_geometry_state.len() > 1 {
        resize_args.extend(state_args_with_window(pre_geometry_state, id));
    }

    if let Some(geometry) = target.geometry.filter(|geometry| geometry.is_valid()) {
        resize_args.extend([
            "windowsize".into(),
            id.into(),
            geometry.width.to_string(),
            geometry.height.to_string(),
        ]);
    }

    let mut move_and_state_args = Vec::new();
    if let Some(geometry) = target.geometry.filter(|geometry| geometry.is_valid()) {
        move_and_state_args.extend([
            "windowmove".into(),
            id.into(),
            geometry.x.to_string(),
            geometry.y.to_string(),
        ]);
    }

    let mut state_args = vec!["windowstate".into()];
    if wanted.fullscreen {
        state_args.extend(["--add".into(), "fullscreen".into()]);
    } else if wanted.maximized || wanted.maximized_horizontally || wanted.maximized_vertically {
        if wanted.maximized || wanted.maximized_horizontally {
            state_args.extend(["--add".into(), "maximized_horz".into()]);
        }
        if wanted.maximized || wanted.maximized_vertically {
            state_args.extend(["--add".into(), "maximized_vert".into()]);
        }
    }
    if wanted.minimized {
        state_args.extend(["--add".into(), "minimized".into()]);
    }
    if wanted.shaded {
        state_args.extend(["--add".into(), "shaded".into()]);
    }
    if state_args.len() > 1 {
        move_and_state_args.extend(state_args_with_window(state_args, id));
    }

    [resize_args, move_and_state_args]
        .into_iter()
        .filter(|args| !args.is_empty())
        .collect()
}

pub(crate) fn verify_layout(
    current: &TrackedWindow,
    wanted: &TrackedWindow,
    target: &LayoutTarget,
) -> Result<(), String> {
    let mut mismatches = Vec::new();
    if let Some(expected) = target.geometry {
        let restores_special_geometry = wanted.maximized
            || wanted.maximized_horizontally
            || wanted.maximized_vertically
            || wanted.fullscreen;
        let actual = if restores_special_geometry {
            current.normal_geometry
        } else {
            Some(WindowGeometry {
                x: current.x,
                y: current.y,
                width: current.width,
                height: current.height,
            })
        };
        match actual {
            Some(actual) if !geometry_near(expected, actual) => {
                let kind = if restores_special_geometry {
                    "normal geometry"
                } else {
                    "geometry"
                };
                mismatches.push(format!(
                    "{kind} expected {}x{}+{},{} but KWin reported {}x{}+{},{}",
                    expected.width,
                    expected.height,
                    expected.x,
                    expected.y,
                    actual.width,
                    actual.height,
                    actual.x,
                    actual.y
                ));
            }
            None => mismatches.push("normal geometry was unavailable after restore".into()),
            _ => {}
        }
    }
    if wanted.fullscreen != current.fullscreen {
        mismatches.push(format!("fullscreen expected {}", wanted.fullscreen));
    }
    if wanted.maximized != current.maximized {
        mismatches.push(format!("maximized expected {}", wanted.maximized));
    }
    if wanted.maximized_horizontally != current.maximized_horizontally && !wanted.maximized {
        mismatches.push(format!(
            "horizontal maximization expected {}",
            wanted.maximized_horizontally
        ));
    }
    if wanted.maximized_vertically != current.maximized_vertically && !wanted.maximized {
        mismatches.push(format!(
            "vertical maximization expected {}",
            wanted.maximized_vertically
        ));
    }
    if wanted.minimized != current.minimized {
        mismatches.push(format!("minimized expected {}", wanted.minimized));
    }
    if wanted.on_all_desktops != current.on_all_desktops {
        mismatches.push(format!(
            "all-desktops state expected {}",
            wanted.on_all_desktops
        ));
    } else if !wanted.on_all_desktops && wanted.desktop > 0 && wanted.desktop != current.desktop {
        mismatches.push(format!("desktop expected {}", wanted.desktop));
    }
    if let Some(expected_output) = target.output_name.as_deref()
        && current.output != expected_output
    {
        if current.output.is_empty() {
            mismatches.push(format!(
                "output expected {expected_output}, but KWin output metadata was unavailable"
            ));
        } else {
            mismatches.push(format!("output expected {expected_output}"));
        }
    }
    for (name, expected, actual) in [
        ("keep-above", wanted.keep_above, current.keep_above),
        ("keep-below", wanted.keep_below, current.keep_below),
        ("shaded", wanted.shaded, current.shaded),
        ("skip-taskbar", wanted.skip_taskbar, current.skip_taskbar),
        ("skip-pager", wanted.skip_pager, current.skip_pager),
        ("no-border", wanted.no_border, current.no_border),
    ] {
        if expected != actual {
            mismatches.push(format!("{name} expected {expected}"));
        }
    }
    if mismatches.is_empty() {
        Ok(())
    } else {
        Err(mismatches.join("; "))
    }
}

fn geometry_near(expected: WindowGeometry, actual: WindowGeometry) -> bool {
    (expected.x - actual.x).abs() <= GEOMETRY_TOLERANCE
        && (expected.y - actual.y).abs() <= GEOMETRY_TOLERANCE
        && (expected.width - actual.width).abs() <= GEOMETRY_TOLERANCE
        && (expected.height - actual.height).abs() <= GEOMETRY_TOLERANCE
}

pub(crate) fn restore_stacking(windows: &[(TrackedWindow, String)]) -> Result<(), String> {
    let args = stacking_args(windows);
    if args.is_empty() {
        return Ok(());
    }
    let mut command = Command::new(crate::process::kdotool_path());
    command.args(args);
    let status = crate::process::status_with_timeout(command, Duration::from_secs(3))
        .map_err(|err| err.to_string())?;
    status
        .success()
        .then_some(())
        .ok_or_else(|| format!("kdotool exited with {status}"))
}

pub(super) fn stacking_args(windows: &[(TrackedWindow, String)]) -> Vec<String> {
    let mut windows = windows.to_vec();
    windows.sort_by_key(|(window, _)| window.stacking_order);
    let mut args = Vec::new();
    for (_, id) in &windows {
        args.extend(["windowraise".to_string(), id.clone()]);
    }
    if let Some((_, id)) = windows.iter().find(|(window, _)| window.active) {
        args.extend(activation_args(id));
    }
    args
}

pub(super) fn activation_args(id: &str) -> Vec<String> {
    vec![
        "windowactivate".into(),
        id.into(),
        "windowraise".into(),
        id.into(),
    ]
}

fn state_args_with_window(mut args: Vec<String>, id: &str) -> Vec<String> {
    args.push(id.to_string());
    args
}
