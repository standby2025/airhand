//! Session-local stream settings and local display scale.
use super::*;
use crate::video_quality::Preset;
use gpui_kit::base::{Slider, SliderIndicator, SliderThumb, SliderTrack};
use gpui_kit::component::{
    Disableable, Sizable,
    slider::{SliderEvent, SliderState, ValueMapping},
};

#[derive(Default)]
pub(in crate::remote) struct Editor {
    slider: Option<RateSlider>,
    preview: Option<u32>,
    // Only remember the four knobs a preset would overwrite. In particular,
    // going back to Custom cannot restore a failed codec or resume a stream.
    remembered: Option<[QualityEdit; 4]>,
    manual: bool,
}

#[derive(Clone, Copy)]
enum Choice {
    Set(QualityEdit),
    Custom,
}

impl Editor {
    pub(in crate::remote) fn cancel_drag(&mut self) {
        self.slider = None;
        self.preview = None;
    }

    pub(in crate::remote) fn adjusting(&self) -> bool {
        self.preview.is_some()
    }

    fn custom(&self, q: QualitySettings, auto: bool) -> bool {
        self.manual || !q.adaptive || !Preset::ALL.iter().any(|p| p.matches(q, auto))
    }

    fn select(
        &mut self,
        q: QualitySettings,
        auto: bool,
        choice: Choice,
        mut apply: impl FnMut(QualityEdit),
    ) {
        match choice {
            Choice::Set(edit @ QualityEdit::Preset(_)) => {
                if self.custom(q, auto) {
                    self.remembered = Some([
                        QualityEdit::Resolution(Resolution {
                            cap: q.max_short,
                            auto,
                        }),
                        QualityEdit::Fps(q.fps),
                        QualityEdit::Bitrate(q.bitrate_kbps),
                        QualityEdit::Adaptive(q.adaptive),
                    ]);
                }
                self.manual = false;
                apply(edit);
            }
            Choice::Custom => {
                if !self.custom(q, auto)
                    && let Some(saved) = self.remembered.take()
                {
                    for edit in saved {
                        apply(edit);
                    }
                }
                self.manual = true;
            }
            Choice::Set(edit) => apply(edit),
        }
    }
}

// Give low-bandwidth connections half the track, instead of squeezing
// 0.5–10 Mbps into the first few pixels. The slider's actual unit is Mbps.
const SPLIT: f32 = 0.55;

fn fraction(mbps: f32) -> f32 {
    if mbps <= 10. {
        SPLIT * (mbps - 0.5) / 9.5
    } else {
        SPLIT + (1. - SPLIT) * (mbps - 10.) / 90.
    }
}

fn pointer_rate(t: f32) -> f32 {
    if t <= SPLIT {
        0.5 + 9.5 * t / SPLIT
    } else {
        (10. + 90. * (t - SPLIT) / (1. - SPLIT)).round()
    }
}

fn kbps(mbps: f32) -> u32 {
    ((mbps * 1000.).round() as u32).clamp(500, 100_000)
}

struct RateSlider {
    state: Entity<SliderState>,
    focus: FocusHandle,
}

impl RateSlider {
    fn view(&self, label: &'static str, cx: &App) -> Div {
        let pos = relative(self.state.read(cx).percentage().end);
        let focus = self.focus.clone();
        let thumb = SliderThumb::new(&self.state)
            .absolute()
            .left(pos)
            .ml(px(-9.))
            .top(px(-6.5))
            .size(px(18.))
            .rounded_full()
            .bg(accent())
            .border(px(3.))
            .border_color(white())
            .shadow(vec![
                BoxShadow::new(px(0.), px(1.), rgba(0x152d5450).into()).blur_radius(px(3.)),
            ]);
        let indicator = SliderIndicator::new(&self.state)
            .relative()
            .w_full()
            .h(px(5.))
            .rounded_full()
            .bg(shade(TEXT).opacity(0.19))
            .child(
                div()
                    .absolute()
                    .left_0()
                    .h_full()
                    .w(pos)
                    .rounded_full()
                    .bg(accent().opacity(0.62)),
            )
            .child(thumb);
        // A thumb consumes mouse-down before the root slider can focus
        // itself. Capture on both track and thumb so arrow keys stay local.
        div()
            .flex_1()
            .min_w_0()
            .px_2()
            .cursor_pointer()
            .capture_any_mouse_down(move |_, w, cx| w.focus(&focus, cx))
            .child(
                Slider::new(&self.state)
                    .w_full()
                    .track_focus(&self.focus)
                    .accessibility_label(label)
                    .child(
                        SliderTrack::new(&self.state)
                            .flex()
                            .w_full()
                            .h(px(30.))
                            .items_center()
                            .child(indicator),
                    ),
            )
    }
}

fn rail() -> Div {
    row().min_w_0().flex_1().h(px(29.)).gap(px(2.))
}

fn option(
    id: impl Into<ElementId>,
    title: impl Into<SharedString>,
    active: bool,
    choice: Choice,
    cx: &Context<Remote>,
) -> Button {
    tools::button(id, active, cx)
        .xsmall()
        .label(title)
        .flex_1()
        .min_w_0()
        .px_0()
        .h_full()
        .on_click(cx.listener(move |this, _, w, cx| {
            this.choose_quality(choice, w, cx);
            w.focus(&this.focus, cx);
        }))
}

fn info(id: &'static str, hint: &'static str, cx: &Context<Remote>) -> Button {
    tools::help(
        Button::new(id)
            .ghost()
            .size(px(18.))
            .rounded(px(9.))
            .icon(icon("info", 12.).text_color(shade(MUTED)))
            .accessibility_label(hint)
            .on_click(cx.listener(move |this, _, _, cx| this.panel_help(hint, true, cx))),
        hint,
        cx,
    )
}

impl Remote {
    fn choose_quality(&mut self, choice: Choice, w: &Window, cx: &mut Context<Self>) {
        if self.sid().is_none() || self.dock.panel != Some(Panel::Quality) {
            return;
        }
        let before = self.stream_settings();
        let device = &mut self.launch.device;
        let auto = &mut device.connection.auto_resolution;
        self.dock
            .quality
            .select(self.settings, *auto, choice, |edit| {
                self.settings = change(self.settings, edit);
                // A fixed 1080p and Auto capped at 1080p can have identical wire
                // settings. Remember the choice even when no packet is needed.
                edit.select(device.quality.get_or_insert_default(), auto);
            });
        self.sync_stream_settings(before, w);
        cx.notify();
    }

    pub(in crate::remote) fn prepare_quality(
        &mut self,
        visible: bool,
        sid: u32,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let editor = &mut self.dock.quality;
        if !visible {
            editor.cancel_drag();
            return;
        }
        let value = video_quality::mbps(self.settings.bitrate_kbps);
        if let Some(slider) = &editor.slider {
            if !editor.adjusting() && slider.state.read(cx).value().end() != value {
                slider
                    .state
                    .update(cx, |s, cx| s.set_value(value, window, cx));
            }
            return;
        }
        let slider = cx.new(|_| {
            SliderState::new()
                .min(0.5)
                .max(100.)
                .step(0.1)
                .mapping(ValueMapping::custom(fraction, pointer_rate))
                .default_value(value)
        });
        cx.subscribe_in(
            &slider,
            window,
            move |this, source, event: &SliderEvent, w, cx| {
                if this.sid() != Some(sid)
                    || this
                        .dock
                        .quality
                        .slider
                        .as_ref()
                        .is_none_or(|s| &s.state != source)
                {
                    return;
                }
                match event {
                    SliderEvent::Change(value) => {
                        // Do not reconfigure a live encoder on every mouse move.
                        this.dock.quality.preview = Some(kbps(value.end()));
                        cx.notify();
                    }
                    SliderEvent::Release(value) => {
                        this.dock.quality.preview = None;
                        this.choose_quality(
                            Choice::Set(QualityEdit::Bitrate(kbps(value.end()))),
                            w,
                            cx,
                        );
                    }
                }
            },
        )
        .detach();
        editor.slider = Some(RateSlider {
            state: slider,
            focus: cx.focus_handle().tab_stop(true),
        });
    }

    pub(in crate::remote) fn quality_panel(&self, sid: u32, cx: &mut Context<Self>) -> Div {
        let editor = &self.dock.quality;
        let mut q = self.settings;
        if let Some(preview) = editor.preview {
            q.bitrate_kbps = preview;
        }
        let auto = self.launch.device.connection.auto_resolution;
        let custom = editor.custom(q, auto);
        let mut presets = capsule().w_full().h(px(35.));
        for (i, p) in Preset::ALL.into_iter().enumerate() {
            presets = presets.child(option(
                ("preset", i),
                p.title(),
                !custom && p.matches(q, auto),
                Choice::Set(QualityEdit::Preset(p)),
                cx,
            ));
        }
        presets = presets.child(option(
            "custom-quality",
            tr("自定义", "Custom"),
            custom,
            Choice::Custom,
            cx,
        ));

        let allow_auto = window_target(self.launch.mode, &self.screens.shown).is_some();
        let selected = Resolution {
            cap: q.max_short,
            auto: auto && allow_auto,
        };
        let mut resolution = rail();
        for (i, (value, title)) in selected.choices(q, allow_auto).enumerate() {
            let button = option(
                ("resolution", i),
                title,
                selected == value,
                Choice::Set(QualityEdit::Resolution(value)),
                cx,
            );
            resolution = resolution.child(if value.auto {
                tools::help(
                    button,
                    if self.launch.device.view_style == Some(ViewStyle::Native) {
                        tr(
                            "原始大小保留画质上限，不随窗口缩小。",
                            "Actual size keeps the quality cap, regardless of window size.",
                        )
                    } else {
                        tr(
                            "按窗口和画质上限调整，固定档位不随窗口变化。",
                            "Fits the window up to the quality cap. Fixed sizes ignore resizing.",
                        )
                    },
                    cx,
                )
            } else {
                button
            });
        }
        let cap = self.stream_settings().max_short;
        let resolution_label =
            setting_label(tr("分辨率", "Resolution")).when(selected.auto && cap > 0, |label| {
                label.child(
                    div()
                        .text_size(px(11.))
                        .text_color(shade(MUTED))
                        .child(format!("≤{cap}p")),
                )
            });
        let mut fps = rail();
        for n in video_quality::FRAME_RATES {
            fps = fps.child(option(
                ("fps", n as usize),
                n.to_string(),
                q.fps == n,
                Choice::Set(QualityEdit::Fps(n)),
                cx,
            ));
        }
        let rate = tr("码率上限", "Bitrate cap");
        let bitrate = setting_row()
            .child(setting_label(rate).child(info(
                "rate-help",
                tr(
                    "上限越高，动态画面越清晰，也会占用更多带宽。",
                    "Higher limits improve motion detail but use more bandwidth.",
                ),
                cx,
            )))
            .children(editor.slider.as_ref().map(|slider| slider.view(rate, cx)))
            .child(
                div()
                    .w(px(74.))
                    .flex_none()
                    .text_right()
                    .font_weight(FontWeight::MEDIUM)
                    .child(format!("{} Mbps", video_quality::mbps(q.bitrate_kbps))),
            );
        let adaptive = tr("自适应码率", "Adaptive bitrate");
        let adaptive = tools::help(
            tools::setting(cx, "adaptive-bitrate", adaptive, q.adaptive)
                .h(px(29.))
                .px_0(),
            tr(
                "网络拥塞时自动降低码率，恢复后逐步升至上限。",
                "Reduces bitrate on congestion and recovers up to the limit.",
            ),
            cx,
        )
        .on_click(cx.listener(move |this, _, w, cx| {
            if this.sid() != Some(sid) {
                return;
            }
            this.choose_quality(Choice::Set(QualityEdit::Adaptive(!q.adaptive)), w, cx);
            w.focus(&this.focus, cx);
        }));
        let mut codecs = rail();
        for (i, (codec, name)) in [
            (Codec::Riv, "RIV"),
            (Codec::AV1, "AV1"),
            (Codec::H265, "H.265"),
            (Codec::H264, "H.264"),
            (Codec::AV1High, tr("真彩 4:4:4", "AV1 4:4:4")),
        ]
        .into_iter()
        .enumerate()
        {
            let reason = if codec != Codec::H264 && !self.host_codecs.contains(&codec) {
                Some(tr("对方设备未提供此编码格式。", "Not offered by the host."))
            } else if !airhand_player::supported(codec) {
                Some(tr(
                    "本机暂不支持此格式的解码。",
                    "This device cannot decode this format.",
                ))
            } else {
                None
            };
            let button = option(
                name,
                name,
                q.codec == codec,
                Choice::Set(QualityEdit::Codec(codec)),
                cx,
            )
            .w_full()
            .when(reason.is_some(), |b| {
                b.disabled(true).opacity(0.48).cursor_not_allowed()
            });
            codecs = codecs.child(
                div()
                    .relative()
                    .flex_1()
                    .min_w_0()
                    .h_full()
                    .when(codec == Codec::AV1High, |v| v.flex_basis(px(24.)))
                    .child(button)
                    .when_some(reason, |v, hint| {
                        v.child(
                            div()
                                .id(("unavailable-codec", i))
                                .absolute()
                                .inset_0()
                                .cursor_not_allowed()
                                .on_hover(cx.listener(move |this, on: &bool, _, cx| {
                                    this.panel_help(hint, *on, cx)
                                }))
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    this.panel_help(hint, true, cx)
                                })),
                        )
                    }),
            );
        }
        column()
            .w_full()
            .flex_none()
            .gap(px(5.))
            .text_size(px(13.))
            .child(presets)
            .child(setting_row().child(resolution_label).child(resolution))
            .child(
                setting_row()
                    .child(setting_label(tr("帧率", "Frame rate")))
                    .child(fps),
            )
            .child(tools::divider())
            .child(bitrate)
            .child(adaptive)
            .child(
                setting_row()
                    .child(setting_label(tr("编码格式", "Codec")))
                    .child(codecs),
            )
            .child(tools::divider())
            .child(self.local_display(sid, cx))
    }
}

#[cfg(test)]
mod tests {
    use super::{
        Choice, Codec, Editor, Preset, QualityEdit, QualitySettings, change, fraction, kbps,
        pointer_rate,
    };

    #[test]
    fn bitrate_rail_covers_low_rates_and_all_presets() {
        let mut previous = 0;
        for step in 0..=1000 {
            let rate = kbps(pointer_rate(step as f32 / 1000.));
            assert!(rate >= previous);
            previous = rate;
        }
        for rate in [
            500, 1200, 4000, 8000, 9900, 10000, 13000, 16000, 30000, 100000,
        ] {
            let p = fraction(rate as f32 / 1000.);
            assert!((0.0..=1.).contains(&p));
            assert_eq!(kbps(pointer_rate(p)), rate);
        }
        assert_eq!(kbps(0.), 500);
        assert_eq!(kbps(120.), 100000);
        assert!(fraction(10.) > 0.5);
    }

    #[test]
    fn custom_restores_only_the_knobs_that_presets_replace() {
        let initial = QualitySettings {
            fps: 120,
            bitrate_kbps: 13_000,
            max_short: 0,
            adaptive: false,
            ..Default::default()
        };
        let mut editor = Editor::default();
        let mut auto = false;
        let mut saved = initial;
        assert!(editor.custom(initial, auto));
        let mut q = initial;
        for preset in [Preset::Hd, Preset::Balanced] {
            editor.select(q, auto, Choice::Set(QualityEdit::Preset(preset)), |e| {
                e.select(&mut saved, &mut auto);
                q = change(q, e)
            });
            assert!(auto && preset.matches(q, auto) && q.adaptive && !editor.custom(q, auto));
        }
        q.codec = Codec::Riv;
        q.riv_video_mask = 0;
        q.draw_cursor = true;
        q.video_paused = true;
        editor.select(q, auto, Choice::Custom, |e| {
            e.select(&mut saved, &mut auto);
            q = change(q, e)
        });
        assert!(!auto);
        assert_eq!(saved, initial);
        assert_eq!(
            q,
            QualitySettings {
                codec: Codec::Riv,
                draw_cursor: true,
                video_paused: true,
                ..initial
            }
        );
        assert!(editor.custom(q, auto));
    }

    #[test]
    fn manual_mode_and_drag_preview_do_not_commit_settings() {
        let mut editor = Editor::default();
        let q = QualitySettings::default();
        assert!(!editor.custom(q, true));
        assert!(editor.custom(q, false));
        assert!(editor.custom(
            QualitySettings {
                adaptive: false,
                ..q
            },
            true
        ));
        editor.select(q, true, Choice::Custom, |_| {
            panic!("no previous custom value")
        });
        assert!(editor.custom(q, true));
        editor.preview = Some(20_000);
        assert!(editor.adjusting());
        editor.cancel_drag();
        assert!(!editor.adjusting());
        assert!(editor.custom(q, true));
    }
}
