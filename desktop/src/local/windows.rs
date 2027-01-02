use std::{
    io::{Cursor, Read},
    path::Path,
};

use airhand_proto::files::MAX_CLIPBOARD_PNG;
use anyhow::ensure;
use base64::{Engine, engine::general_purpose::STANDARD};
use image::{DynamicImage, ImageDecoder, ImageEncoder, ImageFormat, ImageReader, Limits};

use super::*;
use privacy::Change;

#[derive(Default)]
pub(super) struct Display {
    gpus: Option<Vec<String>>,
    listing: bool,
    pub reading: bool,
    pub invalid_image: bool,
}

impl Local {
    fn list_gpus(&mut self, cx: &mut Context<Self>) {
        if self.display.listing {
            return;
        }
        self.display.listing = true;
        cx.spawn(async move |this, cx| {
            let names = tokio::task::spawn_blocking(airhand_host::management::virtual_display_gpus)
                .await
                .unwrap_or_default();
            let _ = this.update(cx, |this, cx| {
                this.display.gpus = Some(names);
                this.display.listing = false;
                cx.notify();
            });
        })
        .detach();
    }

    pub(crate) fn gpu(&mut self, cx: &mut Context<Self>) -> Option<Div> {
        // A disconnected service can leave an old GPU preference in the snapshot.
        if self.state.runtime != HostRuntime::Running {
            return None;
        }
        let current = self.state.virtual_display_gpu.clone()?;
        // Never probe DXGI on startup or on each status notification.
        if self.display.gpus.is_none() {
            self.list_gpus(cx);
        }
        let gpu_key = current.trim().to_lowercase();
        let names = self.display.gpus.as_deref().unwrap_or_default();
        let mut choices = row().flex_wrap();
        let mut matched = false;
        let entries = [
            ("", tr("自动选择", "Automatic")),
            ("default", tr("驱动默认", "Driver default")),
        ]
        .into_iter()
        .chain(names.iter().map(|name| (name.as_str(), name.as_str())));
        for (index, (gpu, label)) in entries.enumerate() {
            let active = gpu.trim().to_lowercase() == gpu_key;
            matched |= active;
            choices = choices.child(
                self.choice(
                    ("gpu", index),
                    label.to_owned(),
                    active,
                    Action::SetVirtualDisplayGpu {
                        gpu: gpu.to_owned(),
                    },
                    cx,
                )
                .when(self.display.listing, |b| b.disabled(true)),
            );
        }
        Some(section("cpu", tr("虚拟显示器渲染显卡", "Virtual display GPU"))
            .child(row().gap_4()
                .child(note(tr(
                    "自动选择时优先 AV1 硬件编码，其次 HEVC。下次启用虚拟显示器时生效，不影响物理显示器。",
                    "Automatic prefers AV1 hardware encoding, then HEVC. Applies when the virtual display next starts, without changing physical monitors.",
                )).flex_1())
                .child(Button::new("refresh-gpus").small().icon(icon("refresh-cw", 14.))
                    .label(tr("刷新", "Refresh")).loading(self.display.listing)
                    .disabled(self.display.listing || self.pending(Field::Gpu))
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.list_gpus(cx);
                        cx.notify();
                    }))))
            .child(choices)
            .when(!matched, |card| card.child(note(format!("{}  ·  {current}", tr("已选显卡", "Selected GPU")))))
            .when(!self.display.listing && names.is_empty(), |card| card.child(warning(tr(
                "未能列出显卡，请刷新重试。", "No GPUs were reported. Refresh to try again.",
            ))))
            .when(!matched && !names.is_empty(), |card| card.child(warning(tr(
                "未找到已选显卡，将使用驱动默认设置。", "The selected GPU wasn’t found. The driver will choose instead.",
            ))))
            .children(self.feedback(Field::Gpu, cx)))
    }

    pub(super) fn image_picker(&self, custom: bool, cx: &mut Context<Self>) -> Div {
        let busy = self.pending(Field::Privacy) || self.display.reading;
        column()
            .gap_1()
            .child(
                row()
                    .justify_between()
                    .flex_wrap()
                    .child(if custom {
                        tr("自定义图片", "Custom image")
                    } else {
                        tr("纯黑背景", "Black background")
                    })
                    .child(
                        row()
                            .child(
                                Button::new("privacy-image")
                                    .small()
                                    .icon(icon("image", 15.))
                                    .label(tr("选择图片…", "Choose image…"))
                                    .loading(self.display.reading)
                                    .disabled(busy)
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        this.pick_image(window, cx)
                                    })),
                            )
                            .when(custom, |r| {
                                r.child(
                                    self.button(
                                        "remove-privacy-image",
                                        tr("移除图片", "Remove image"),
                                        Action::SetPrivacySettings {
                                            change: Change::Image(None),
                                        },
                                        cx,
                                    )
                                    .small()
                                    .disabled(busy),
                                )
                            }),
                    ),
            )
            .when(self.display.invalid_image, |group| {
                group.child(
                    note(tr(
                        "无法载入图片，请选用不超过 32 MB 的 PNG、JPEG 或 WebP 图片。",
                        "Couldn’t load the image. Choose a PNG, JPEG or WebP up to 32 MB.",
                    ))
                    .text_color(cx.theme().danger),
                )
            })
    }

    fn pick_image(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.display.reading || self.pending(Field::Privacy) {
            return;
        }
        let original = self.state.privacy_settings;
        self.display.reading = true;
        self.display.invalid_image = false;
        cx.notify();
        let picker = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            prompt: Some(tr("选择防窥图片", "Choose privacy image").into()),
        });
        cx.spawn_in(window, async move |this, cx| {
            let result = match picker.await {
                Ok(Ok(Some(paths))) if !paths.is_empty() => {
                    tokio::task::spawn_blocking(move || load_image(&paths[0]))
                        .await
                        .ok()
                        .and_then(Result::ok)
                        .map(Some)
                }
                Ok(Ok(_)) => Some(None), // user cancelled
                _ => None,
            };
            let _ = this.update_in(cx, |this, window, cx| {
                this.display.reading = false;
                match result {
                    Some(Some(data)) if this.state.privacy_settings == original => {
                        this.request(
                            Action::SetPrivacySettings {
                                change: Change::Image(Some(data)),
                            },
                            window,
                            cx,
                        );
                    }
                    Some(Some(_)) => {
                        // Another session changed the policy while the picker was open.
                        this.progress.insert(Field::Privacy, Progress::TimedOut);
                    }
                    None => this.display.invalid_image = true,
                    Some(None) => {}
                }
                cx.notify();
            });
        })
        .detach();
    }
}

// Decode as the signed-in user. The service receives only a size-bounded,
// single-frame RGBA8 PNG, never a path or the original file's metadata.
fn load_image(path: &Path) -> anyhow::Result<String> {
    let meta = path.symlink_metadata()?;
    ensure!(meta.is_file() && meta.len() <= MAX_CLIPBOARD_PNG as u64);
    let mut bytes = Vec::with_capacity(meta.len() as usize);
    std::fs::File::open(path)?
        .take(MAX_CLIPBOARD_PNG as u64 + 1)
        .read_to_end(&mut bytes)?;
    sanitize(&bytes)
}

fn sanitize(bytes: &[u8]) -> anyhow::Result<String> {
    ensure!(bytes.len() <= MAX_CLIPBOARD_PNG);
    let format = image::guess_format(bytes)?;
    ensure!(matches!(
        format,
        ImageFormat::Png | ImageFormat::Jpeg | ImageFormat::WebP
    ));
    let mut reader = ImageReader::with_format(Cursor::new(bytes), format);
    let mut limits = Limits::default();
    limits.max_image_width = Some(16_384);
    limits.max_image_height = Some(16_384);
    limits.max_alloc = Some(192 << 20);
    reader.limits(limits.clone());
    let mut decoder = reader.into_decoder()?;
    let (w, h) = decoder.dimensions();
    let pixels = u64::from(w) * u64::from(h);
    ensure!((1..=48_000_000).contains(&pixels));
    limits.reserve(decoder.total_bytes())?;
    let orientation = decoder.orientation()?;
    let mut image = DynamicImage::from_decoder(decoder)?;
    let scale = (3840. / f64::from(w.max(h))).min((3840. * 2160. / pixels as f64).sqrt());
    if scale < 1. {
        let fit = |size: u32| ((f64::from(size) * scale) as u32).max(1);
        image = image.thumbnail_exact(fit(w), fit(h));
    }
    image.apply_orientation(orientation);
    let rgba = image.into_rgba8();
    let mut png = Vec::new();
    image::codecs::png::PngEncoder::new(&mut png).write_image(
        rgba.as_raw(),
        rgba.width(),
        rgba.height(),
        image::ExtendedColorType::Rgba8,
    )?;
    ensure!(png.len() <= MAX_CLIPBOARD_PNG);
    Ok(STANDARD.encode(png))
}

#[cfg(test)]
mod tests {
    use super::{Engine, STANDARD, sanitize};
    use image::{ExtendedColorType, ImageEncoder};

    #[test]
    fn selected_image_becomes_bounded_service_compatible_png() {
        assert!(sanitize(b"not an image").is_err());
        let mut bytes = vec![];
        image::codecs::png::PngEncoder::new(&mut bytes)
            .write_image(&vec![42; 4096 * 3], 4096, 1, ExtendedColorType::Rgb8)
            .unwrap();
        let png = STANDARD.decode(sanitize(&bytes).unwrap()).unwrap();
        let image = airhand_clipboard::clipboard::decode_png(&png).unwrap();
        assert_eq!((image.width, image.height), (3840, 1));
        assert_eq!(&image.bytes[..4], &[42, 42, 42, 255]);
    }
}
