use eframe::egui::{self, Vec2, vec2};
use std::path::PathBuf;
use std::time::{Duration, Instant};

const RESIZE_DELAY: Duration = Duration::from_millis(150);

pub(crate) struct LauncherSize {
    pub(crate) logical: Vec2,
    path: Option<PathBuf>,
    save_after: Option<Instant>,
}

fn normal_size(size: Vec2) -> Option<Vec2> {
    let size = size.round();
    ((300.0..=8192.0).contains(&size.x) && (200.0..=8192.0).contains(&size.y)).then_some(size)
}

fn parse_size(text: &str) -> Option<Vec2> {
    let mut lines = text.lines();
    normal_size(vec2(
        lines.next()?.trim().parse().ok()?,
        lines.next()?.trim().parse().ok()?,
    ))
}

impl LauncherSize {
    pub(crate) fn load() -> Self {
        let path = std::env::var_os("HOME")
            .map(|home| PathBuf::from(home).join(".config/applicationlauncher/window_size.txt"));
        Self::from_path(path)
    }

    fn from_path(path: Option<PathBuf>) -> Self {
        let logical = path
            .as_ref()
            .and_then(|path| std::fs::read_to_string(path).ok())
            .and_then(|text| parse_size(&text))
            .unwrap_or(vec2(980.0, 560.0));
        Self {
            logical,
            path,
            save_after: None,
        }
    }

    pub(super) fn observe(&mut self, input: &egui::RawInput, zoom: f32, now: Instant) {
        let viewport = input.viewport();
        if viewport.minimized == Some(true)
            || viewport.maximized == Some(true)
            || viewport.fullscreen == Some(true)
        {
            return;
        }
        // Winit supplies points at the current zoom, before egui applies any pending zoom.
        if let Some(rect) = input.screen_rect
            && let Some(size) = normal_size(rect.size() * zoom)
            && size != self.logical
        {
            self.logical = size;
            self.save_after = Some(now + RESIZE_DELAY);
        }
    }

    pub(super) fn save_if_due(&mut self, now: Instant) -> Option<Duration> {
        let deadline = self.save_after?;
        if deadline > now {
            return Some(deadline - now);
        }
        self.save_pending();
        None
    }

    pub(super) fn save_pending(&mut self) {
        if self.save_after.take().is_some()
            && let Some(path) = &self.path
        {
            crate::settings::queue_write(
                path.clone(),
                format!("{}\n{}", self.logical.x, self.logical.y),
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn input(size: Vec2) -> egui::RawInput {
        egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, size)),
            ..Default::default()
        }
    }

    #[test]
    fn resize_saves_only_the_last_size_before_exit_and_flushes_an_immediate_close() {
        let nonce = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let path =
            std::env::temp_dir().join(format!("launcher-size-{}-{nonce}", std::process::id()));
        let mut size = LauncherSize::from_path(Some(path.clone()));
        let now = Instant::now();
        let later = now + RESIZE_DELAY / 2;
        size.observe(&input(vec2(940.0, 650.0)), 1.0, now);
        let last = input(vec2(1043.0, 766.0));
        size.observe(&last, 1.0, later);
        size.observe(&last, 1.0, now + RESIZE_DELAY);
        assert_eq!(size.save_if_due(now + RESIZE_DELAY), Some(RESIZE_DELAY / 2));
        assert!(!path.exists());
        assert_eq!(size.save_if_due(later + RESIZE_DELAY), None);
        crate::settings::flush_writes();
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "1043\n766");
        assert!(size.save_after.is_none());

        size.observe(&input(vec2(2000.0, 1200.0)), 1.25, later + RESIZE_DELAY);
        size.save_pending();
        crate::settings::flush_writes();
        let restored = LauncherSize::from_path(Some(path.clone()));
        std::fs::remove_file(path).unwrap();
        assert_eq!(restored.logical, vec2(2500.0, 1500.0));
    }

    #[test]
    fn zoom_and_non_normal_frames_do_not_change_saved_dimensions() {
        let mut size = LauncherSize::from_path(None);
        let now = Instant::now();
        size.observe(&input(size.logical / 1.3), 1.3, now);
        size.observe(&input(Vec2::ZERO), 1.0, now);
        size.observe(&egui::RawInput::default(), 1.0, now);
        for (minimized, maximized, fullscreen) in [
            (true, false, false),
            (false, true, false),
            (false, false, true),
        ] {
            let mut frame = input(vec2(1920.0, 1080.0));
            let viewport = frame.viewports.get_mut(&egui::ViewportId::ROOT).unwrap();
            viewport.minimized = Some(minimized);
            viewport.maximized = Some(maximized);
            viewport.fullscreen = Some(fullscreen);
            size.observe(&frame, 1.0, now);
        }
        assert!(size.save_after.is_none());
        assert_eq!(size.logical, vec2(980.0, 560.0));
    }
}
