use std::path::{Path, PathBuf};
use std::sync::{Arc, mpsc};
use std::time::Duration;

use eframe::egui::{
    self, Color32, ColorImage, TextureHandle, TextureOptions,
    ecolor::linear_f32_from_gamma_u8,
    load::{LoadError, SizeHint, SizedTexture, TextureLoadResult, TextureLoader, TexturePoll},
};
use image::{ImageReader, Rgba, Rgba32FImage, RgbaImage, imageops::FilterType};

const MAX_TARGET_EDGE: u32 = 256;
const MAX_SOURCE_EDGE: u32 = 2048;
const MAX_CACHED_ICONS: usize = 512;

pub(super) fn install(ctx: &egui::Context) {
    if let Ok(loader) = RasterIconLoader::new() {
        ctx.add_texture_loader(Arc::new(loader));
    }
}

struct RasterIconLoader {
    jobs: mpsc::SyncSender<Job>,
    cache: egui::mutex::Mutex<Cache>,
}

struct Job {
    path: PathBuf,
    size: [u32; 2],
    reply: mpsc::Sender<Result<ColorImage, LoadError>>,
    context: egui::Context,
    viewport: egui::ViewportId,
}

#[derive(Default)]
struct Cache {
    entries: std::collections::HashMap<Key, Cached>,
    access: u64,
}

#[derive(Eq, Hash, PartialEq)]
struct Key {
    uri: String,
    size: [u32; 2],
    options: TextureOptions,
}

struct Cached {
    last_used: u64,
    entry: Entry,
}

enum Entry {
    Pending(mpsc::Receiver<Result<ColorImage, LoadError>>),
    Ready(TextureHandle, egui::Vec2),
    Failed(LoadError),
}

impl RasterIconLoader {
    fn new() -> std::io::Result<Self> {
        let (jobs, receiver) = mpsc::sync_channel::<Job>(128);
        std::thread::Builder::new()
            .name("raster-icons".into())
            .spawn(move || {
                while let Ok(job) = receiver.recv() {
                    if job.reply.send(read(&job.path, job.size)).is_ok() {
                        job.context.request_repaint_of(job.viewport);
                    }
                }
            })?;
        Ok(Self {
            jobs,
            cache: Default::default(),
        })
    }
}

impl TextureLoader for RasterIconLoader {
    fn id(&self) -> &str {
        egui::generate_loader_id!(RasterIconLoader)
    }

    fn load(
        &self,
        ctx: &egui::Context,
        uri: &str,
        options: TextureOptions,
        hint: SizeHint,
    ) -> TextureLoadResult {
        let path = uri
            .strip_prefix("file://")
            .map(Path::new)
            .ok_or(LoadError::NotSupported)?;
        let SizeHint::Size {
            width,
            height,
            maintain_aspect_ratio: true,
        } = hint
        else {
            return Err(LoadError::NotSupported);
        };
        let size = [width, height];
        if !size.into_iter().all(|v| (1..=MAX_TARGET_EDGE).contains(&v)) || !is_raster(path) {
            return Err(LoadError::NotSupported);
        }

        let mut cache = self.cache.lock();
        cache.access += 1;
        let access = cache.access;
        let cached = match cache.entries.entry(Key {
            uri: uri.into(),
            size,
            options,
        }) {
            std::collections::hash_map::Entry::Occupied(slot) => slot.into_mut(),
            std::collections::hash_map::Entry::Vacant(slot) => {
                let (reply, image) = mpsc::channel();
                match self.jobs.try_send(Job {
                    path: path.to_owned(),
                    size,
                    reply,
                    context: ctx.clone(),
                    viewport: ctx.viewport_id(),
                }) {
                    Ok(()) => slot.insert(Cached {
                        last_used: access,
                        entry: Entry::Pending(image),
                    }),
                    Err(mpsc::TrySendError::Full(_)) => {
                        ctx.request_repaint_after(Duration::from_millis(40));
                        return Ok(TexturePoll::Pending { size: None });
                    }
                    Err(mpsc::TrySendError::Disconnected(_)) => {
                        return Err(LoadError::NotSupported);
                    }
                }
            }
        };
        cached.last_used = access;
        if let Entry::Pending(image) = &cached.entry {
            cached.entry = match image.try_recv() {
                Ok(Ok(image)) => {
                    let original_size = image.source_size;
                    Entry::Ready(ctx.load_texture(uri, image, options), original_size)
                }
                Ok(Err(error)) => Entry::Failed(error),
                Err(mpsc::TryRecvError::Empty) => return Ok(TexturePoll::Pending { size: None }),
                Err(mpsc::TryRecvError::Disconnected) => Entry::Failed(LoadError::NotSupported),
            };
        }
        match &cached.entry {
            Entry::Ready(handle, size) => Ok(TexturePoll::Ready {
                texture: SizedTexture::new(handle.id(), *size),
            }),
            Entry::Failed(error) => Err(error.clone()),
            Entry::Pending(_) => unreachable!(),
        }
    }

    fn forget(&self, uri: &str) {
        self.cache.lock().entries.retain(|key, _| key.uri != uri);
    }

    fn forget_all(&self) {
        self.cache.lock().entries.clear();
    }

    fn end_pass(&self, _: u64) {
        let mut cache = self.cache.lock();
        if cache.entries.len() > MAX_CACHED_ICONS {
            let excess = cache.entries.len() - MAX_CACHED_ICONS;
            let mut uses: Vec<_> = cache
                .entries
                .values()
                .map(|entry| entry.last_used)
                .collect();
            let (_, cutoff, _) = uses.select_nth_unstable(excess);
            cache.entries.retain(|_, entry| entry.last_used >= *cutoff);
        }
    }

    fn byte_size(&self) -> usize {
        self.cache
            .lock()
            .entries
            .values()
            .map(|cached| match &cached.entry {
                Entry::Ready(handle, _) => handle.byte_size(),
                _ => 0,
            })
            .sum()
    }
}

fn is_raster(path: &Path) -> bool {
    path.extension()
        .and_then(|ext| ext.to_str())
        .is_some_and(|ext| {
            ["png", "jpeg", "jpg"]
                .iter()
                .any(|format| ext.eq_ignore_ascii_case(format))
        })
}

fn read(path: &Path, size: [u32; 2]) -> Result<ColorImage, LoadError> {
    let mut reader = ImageReader::open(path).map_err(|err| LoadError::Loading(err.to_string()))?;
    let mut limits = image::Limits::default();
    limits.max_image_width = Some(MAX_SOURCE_EDGE);
    limits.max_image_height = Some(MAX_SOURCE_EDGE);
    limits.max_alloc = Some(32 * 1024 * 1024);
    reader.limits(limits);
    match reader.decode() {
        Ok(image) => Ok(downsample(image.into_rgba8(), size)),
        Err(image::ImageError::Limits(_)) => Err(LoadError::NotSupported),
        Err(err) => Err(LoadError::Loading(err.to_string())),
    }
}

fn downsample(source: RgbaImage, [width, height]: [u32; 2]) -> ColorImage {
    let (w, h) = source.dimensions();
    let scale = (f64::from(width) / f64::from(w)).min(f64::from(height) / f64::from(h));
    if scale >= 1.0 {
        return ColorImage::from_rgba_unmultiplied([w as usize, h as usize], source.as_raw());
    }
    let scaled = |dimension| (f64::from(dimension) * scale).round().max(1.0) as u32;
    let (width, height) = (scaled(w), scaled(h));
    // Filter linear premultiplied color so transparent padding cannot bleed into the icon.
    let linear = Rgba32FImage::from_fn(w, h, |x, y| {
        let [r, g, b, a] = source[(x, y)].0;
        let a = f32::from(a) / 255.0;
        let premultiply = |c| linear_f32_from_gamma_u8(c) * a;
        Rgba([premultiply(r), premultiply(g), premultiply(b), a])
    });
    let filtered = image::imageops::resize(&linear, width, height, FilterType::Lanczos3);
    let pixels = filtered
        .pixels()
        .map(|px| {
            let [r, g, b, a] = px.0;
            if a > 0.0 {
                Color32::from(egui::Rgba::from_rgba_premultiplied(r, g, b, a))
            } else {
                Color32::TRANSPARENT
            }
        })
        .collect();
    let mut image = ColorImage::new([width as usize, height as usize], pixels);
    image.source_size = egui::vec2(w as f32, h as f32);
    image
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Instant;

    #[test]
    fn downsample_keeps_edge_coverage_without_transparent_color_bleed() {
        let source = RgbaImage::from_fn(256, 256, |x, y| {
            if x.abs_diff(127).pow(2) + y.abs_diff(127).pow(2) < 105_u32.pow(2) {
                Rgba([0, 140, 255, 255])
            } else {
                Rgba([255, 0, 0, 0])
            }
        });
        let small = downsample(source, [41, 41]);
        assert_eq!(small.size, [41, 41]);
        assert_eq!(small.source_size, egui::Vec2::splat(256.0));
        assert_eq!(small.pixels[0], Color32::TRANSPARENT);
        assert_eq!(small.pixels[20 * 41 + 20], Color32::from_rgb(0, 140, 255));
        assert!(
            small
                .pixels
                .iter()
                .any(|pixel| (32..224).contains(&pixel.a()))
        );
        assert!(small.pixels.iter().all(|pixel| pixel.r() == 0));
    }

    #[test]
    fn fits_aspect_ratio_and_keeps_native_pixels_when_no_reduction_is_needed() {
        let source = RgbaImage::from_pixel(256, 128, Rgba([250, 0, 0, 255]));
        assert_eq!(downsample(source.clone(), [41, 41]).size, [41, 21]);
        assert_eq!(downsample(source, [384, 192]).size, [256, 128]);
    }

    #[test]
    fn icon_widget_uses_one_texture_per_physical_size() {
        let path = std::env::temp_dir().join(format!(
            "applicationlauncher-raster-{}-{}.png",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        struct Fixture(PathBuf);
        impl Drop for Fixture {
            fn drop(&mut self) {
                let _ = std::fs::remove_file(&self.0);
            }
        }
        let file = Fixture(path);
        RgbaImage::from_pixel(256, 256, Rgba([0, 128, 255, 255]))
            .save(&file.0)
            .unwrap();
        assert_widget_uploads(&file.0);
    }

    fn assert_widget_uploads(path: &Path) {
        let ctx = egui::Context::default();
        egui_extras::install_image_loaders(&ctx);
        install(&ctx);
        let uri = format!("file://{}", path.display());
        let size = egui::Vec2::splat(41.0);
        let mut ids = Vec::new();
        for (dpi, edge) in [(1.0, 41), (2.0, 82), (1.0, 41)] {
            let deadline = Instant::now() + Duration::from_secs(3);
            loop {
                let mut input = egui::RawInput::default();
                input
                    .viewports
                    .get_mut(&egui::ViewportId::ROOT)
                    .unwrap()
                    .native_pixels_per_point = Some(dpi);
                let mut texture = None;
                let output = ctx.run(input, |ctx| {
                    let image = egui::Image::new(uri.as_str()).max_size(size);
                    if let TexturePoll::Ready { texture: ready } =
                        image.load_for_size(ctx, size).unwrap()
                    {
                        texture = Some(ready.id);
                    }
                });
                if let Some(id) = texture {
                    let uploads = output
                        .textures_delta
                        .set
                        .iter()
                        .filter(|(texture_id, _)| *texture_id == id);
                    if ids.len() < 2 {
                        assert_eq!(
                            uploads
                                .map(|(_, delta)| delta.image.size())
                                .collect::<Vec<_>>(),
                            [[edge, edge]]
                        );
                    } else {
                        assert_eq!(uploads.count(), 0);
                    }
                    ids.push(id);
                    break;
                }
                assert!(
                    Instant::now() < deadline,
                    "Timed out loading {uri} at {dpi}x scale"
                );
                std::thread::sleep(Duration::from_millis(5));
            }
        }
        assert_ne!(ids[0], ids[1]);
        assert_eq!(ids[0], ids[2]);
    }

    #[test]
    #[ignore = "requires an installed 256x256 raster icon specified by LAUNCHER_TEST_RASTER_ICON"]
    fn installed_raster_icon_uses_the_prefiltered_texture() {
        let path = std::env::var_os("LAUNCHER_TEST_RASTER_ICON").expect("installed icon path");
        assert_widget_uploads(Path::new(&path));
    }
}
