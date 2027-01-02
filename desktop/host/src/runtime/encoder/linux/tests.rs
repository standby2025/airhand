use super::*;

// ───────────────────────────── 无硬件单元测试（CI 中必跑，不跳过） ─────────────────────────────

#[test]
fn backend_order_rules() {
    assert_eq!(
        backend_order(HwEncoderPref::Auto, DisplayOwner::Vaapi),
        vec![Backend::Vaapi, Backend::Nvenc]
    );
    assert_eq!(
        backend_order(HwEncoderPref::Auto, DisplayOwner::Unknown),
        vec![Backend::Vaapi, Backend::Nvenc]
    );
    assert_eq!(
        backend_order(HwEncoderPref::Auto, DisplayOwner::Nvidia),
        vec![Backend::Nvenc, Backend::Vaapi]
    );
    assert_eq!(
        backend_order(HwEncoderPref::Vaapi, DisplayOwner::Nvidia),
        vec![Backend::Vaapi]
    );
    assert_eq!(
        backend_order(HwEncoderPref::Nvenc, DisplayOwner::Vaapi),
        vec![Backend::Nvenc]
    );
    assert!(backend_order(HwEncoderPref::Software, DisplayOwner::Vaapi).is_empty());
}

#[test]
fn parse_va_factory_node_names() {
    assert_eq!(
        parse_va_factory_node("varenderD129h264enc").as_deref(),
        Some("/dev/dri/renderD129")
    );
    assert_eq!(
        parse_va_factory_node("varenderD130h265lpenc").as_deref(),
        Some("/dev/dri/renderD130")
    );
    assert_eq!(parse_va_factory_node("vah264enc"), None);
    assert_eq!(parse_va_factory_node("varenderDh264enc"), None);

    // Debian 12 (GStreamer 1.22) 动态枚举名解析（无需打开设备即可识别主节点）
    assert_eq!(
        parse_va_rate_control_type_node("GstVaEncoderRateControl_H264_renderD128").as_deref(),
        Some("/dev/dri/renderD128")
    );
    assert_eq!(
        parse_va_rate_control_type_node("GstVaEncoderRateControl_H265_renderD129").as_deref(),
        Some("/dev/dri/renderD129")
    );
    assert_eq!(
        parse_va_rate_control_type_node("GstVaEncoderRateControl"),
        None
    );
}

#[test]
fn av1_obu_and_sync_keyframe_detection() {
    // H.264: IDR + SPS + PPS -> true; non-IDR I-slice + PPS only -> false
    let h264_idr = [
        0, 0, 0, 1, 0x67, 0x42, 0, 0, 0, 1, 0x68, 0xce, 0, 0, 0, 1, 0x65, 0x88,
    ];
    assert!(is_sync_keyframe_with_headers(Codec::H264, &h264_idr));
    let h264_pps_slice = [0, 0, 0, 1, 0x68, 0xce, 0, 0, 0, 1, 0x41, 0x9a];
    assert!(!is_sync_keyframe_with_headers(Codec::H264, &h264_pps_slice));
    let h264_idr_no_sps = [0, 0, 0, 1, 0x68, 0xce, 0, 0, 0, 1, 0x65, 0x88];
    assert!(!is_sync_keyframe_with_headers(
        Codec::H264,
        &h264_idr_no_sps
    ));

    // H.265: VPS(32) + SPS(33) + PPS(34) + IDR(19) -> true; PPS+non-IDR -> false
    let h265_idr = [
        0, 0, 0, 1, 0x40, 0x01, 0, 0, 0, 1, 0x42, 0x01, 0, 0, 0, 1, 0x44, 0x01, 0, 0, 0, 1, 0x26,
        0x01,
    ];
    assert!(is_sync_keyframe_with_headers(Codec::H265, &h265_idr));
    let h265_no_vps = [
        0, 0, 0, 1, 0x42, 0x01, 0, 0, 0, 1, 0x44, 0x01, 0, 0, 0, 1, 0x26, 0x01,
    ];
    assert!(!is_sync_keyframe_with_headers(Codec::H265, &h265_no_vps));

    // AV1: TD(2, len=0) + SeqHdr(1, len=2) + Frame(6, len=2) -> 合法关键帧
    // （序列头 0xaa：reduced_still_picture_header = 1，所有帧都是关键帧）
    let key_with_frame = [0x12, 0x00, 0x0a, 0x02, 0xaa, 0xbb, 0x32, 0x02, 0x11, 0x22];
    assert!(av1_has_sequence_header(&key_with_frame));
    assert!(is_sync_keyframe_with_headers(Codec::AV1, &key_with_frame));
    assert_eq!(
        ensure_av1_temporal_delimiter(key_with_frame.to_vec()),
        key_with_frame
    );

    // 普通序列头（0x00）：看帧头的 show_existing_frame 和 frame_type
    // Frame OBU：0x10 = KEY_FRAME；0x20 = INTER_FRAME；0x80 = show_existing_frame
    let key = [0x12, 0x00, 0x0a, 0x02, 0x00, 0x00, 0x32, 0x02, 0x10, 0x00];
    assert!(is_sync_keyframe_with_headers(Codec::AV1, &key));
    // Frame Header OBU（3）同样认
    let key_hdr = [0x12, 0x00, 0x0a, 0x02, 0x00, 0x00, 0x1a, 0x01, 0x10];
    assert!(is_sync_keyframe_with_headers(Codec::AV1, &key_hdr));
    // 每帧都重复序列头的帧间帧、显示已有帧不是关键帧
    let inter = [0x12, 0x00, 0x0a, 0x02, 0x00, 0x00, 0x32, 0x02, 0x20, 0x00];
    assert!(!is_sync_keyframe_with_headers(Codec::AV1, &inter));
    let shown = [0x12, 0x00, 0x0a, 0x02, 0x00, 0x00, 0x1a, 0x01, 0x80];
    assert!(!is_sync_keyframe_with_headers(Codec::AV1, &shown));
    // 帧在序列头之前
    let late_seq = [0x12, 0x00, 0x32, 0x02, 0x10, 0x00, 0x0a, 0x02, 0x00, 0x00];
    assert!(!is_sync_keyframe_with_headers(Codec::AV1, &late_seq));

    // 只有 TD + SeqHdr、没有编码帧的访问单元不应视为可独立解码的关键帧
    let hdr_only = [0x12, 0x00, 0x0a, 0x02, 0xaa, 0xbb];
    assert!(av1_has_sequence_header(&hdr_only));
    assert!(!is_sync_keyframe_with_headers(Codec::AV1, &hdr_only));

    // 缺少 TD 时补齐 0x12 0x00；已带多字节 LEB128 零长 TD 时不重复插入
    let no_td = [0x0a, 0x02, 0xaa, 0xbb, 0x32, 0x02, 0x11, 0x22];
    assert_eq!(
        ensure_av1_temporal_delimiter(no_td.to_vec()),
        key_with_frame
    );
    let padded_td = [0x12, 0x80, 0x00, 0x0a, 0x02, 0xaa, 0xbb];
    assert_eq!(ensure_av1_temporal_delimiter(padded_td.to_vec()), padded_td);

    let delta = [0x1a, 0x02, 0x01, 0x02];
    assert!(!av1_has_sequence_header(&delta));
    assert!(!is_sync_keyframe_with_headers(Codec::AV1, &delta));
    assert_eq!(
        ensure_av1_temporal_delimiter(delta.to_vec()),
        [0x12, 0x00, 0x1a, 0x02, 0x01, 0x02]
    );

    // 畸形 OBU 拒绝：forbidden bit、截断、空 Sequence Header
    assert!(!av1_has_sequence_header(&[0x8a, 0x02, 0xaa, 0xbb]));
    assert!(!av1_has_sequence_header(&[0x0a, 0x04, 0xaa]));
    assert!(!av1_has_sequence_header(&[0x0a, 0x00]));
}

#[test]
fn vaapi_device_and_dimension_validation() {
    assert!(validate_vaapi_device("/etc/passwd").is_err());
    assert!(validate_vaapi_device("127.0.0.1:0").is_err());
    assert!(validate_vaapi_device(":0").is_err());
    assert!(validate_vaapi_device("/dev/null").is_err());
    assert!(validate_dimensions(1280, 720).is_ok());
    assert!(validate_dimensions(0, 720).is_err());
    assert!(validate_dimensions(32, 32).is_err());
    assert!(validate_dimensions(1281, 720).is_err());
    assert!(validate_dimensions(10000, 720).is_err());
}

#[test]
fn bitrate_math_and_va_hysteresis_clock() {
    assert_eq!(nvenc_vbv_kbits(20_000, 60), 1_333);
    assert_eq!(nvenc_vbv_kbits(1_000, 60), 533); // 地板 8000 kbps 避免低码率起步时 VBV 过小
    assert_eq!(vaapi_bitrate_prop(6_000), 6_000);
    assert_eq!(vaapi_bitrate_prop(10), 100);

    // HRD 缓冲取 GStreamer 允许的最小值：峰值码率（向下取整）的一半，不能比 `max_bitrate / 2` 小
    for (kbps, pct) in [
        (20_000, 67),
        (5_000, 67),
        (6_001, 67),
        (101, 66),
        (5_000, 100),
    ] {
        let peak = kbps * 100 / pct;
        let cpb = vaapi_cpb_kbits(kbps, pct);
        assert!(
            cpb >= peak / 2 && cpb <= peak / 2 + 1,
            "{kbps} kbps / {pct}%: {cpb}"
        );
    }
    // 20 Mbps 时约 0.75 秒的目标码率，而不是默认的约 3 秒
    assert_eq!(vaapi_cpb_kbits(20_000, 67), 14_925);
    assert_eq!(vaapi_cpb_kbits(5_000, 100), 2_500);

    let t0 = Instant::now();
    let mut st = Hysteresis::new(VA_BITRATE_RULE, 8_000);
    // 小幅波动不计时、不触发
    st.set_target(7_000, t0);
    assert!(st.pending.is_none());
    assert_eq!(st.should_apply(false, t0 + Duration::from_secs(10)), None);
    // 强制关键帧时顺带下发最新码率
    assert_eq!(st.should_apply(true, t0), Some(7_000));

    // ≥1.25× 下降：未满 2s 不触发，满 2s 触发
    st.set_target(5_000, t0);
    assert_eq!(st.should_apply(false, t0 + Duration::from_secs(1)), None);
    assert_eq!(st.should_apply(false, t0 + BITRATE_DROP_HOLD), Some(5_000));
    st.mark_applied(5_000);

    // ≥1.3× 上升：未满 6s 不触发，满 6s 触发
    let t1 = t0 + Duration::from_secs(3);
    st.set_target(8_000, t1);
    assert_eq!(st.should_apply(false, t1 + Duration::from_secs(5)), None);
    assert_eq!(st.should_apply(false, t1 + BITRATE_RAISE_HOLD), Some(8_000));

    // 失败退避窗口内不重试
    st.mark_failed(t1);
    assert_eq!(st.should_apply(true, t1 + Duration::from_secs(1)), None);
    assert_eq!(
        st.should_apply(true, t1 + BITRATE_RETRY_BACKOFF),
        Some(8_000)
    );
}

#[test]
fn nvenc_vbv_follows_sustained_bitrate_changes() {
    let vbv = |kbps| nvenc_vbv_kbits(kbps, 60);
    let t0 = Instant::now();
    let mut st = Hysteresis::new(NVENC_VBV_RULE, vbv(20_000));

    // 20 → 14 Mbps：VBV 差不到一倍，不重设；反正要出关键帧时也差不到 1.5 倍
    st.set_target(vbv(14_000), t0);
    assert!(st.pending.is_none());
    assert_eq!(st.should_apply(false, t0 + Duration::from_secs(60)), None);
    assert_eq!(st.should_apply(true, t0), None);

    // 20 → 5 Mbps（VBV 1333 → 533 kbit）：持续 2 秒才重设；中途要出关键帧就顺带重设
    st.set_target(vbv(5_000), t0);
    assert_eq!(st.should_apply(false, t0 + Duration::from_secs(1)), None);
    assert_eq!(st.should_apply(true, t0), Some(533));
    assert_eq!(st.should_apply(false, t0 + BITRATE_DROP_HOLD), Some(533));
    st.mark_applied(533);

    // 回到 50 Mbps（VBV 3333 kbit，5 Mbps 时的 VBV 只有平均一帧的 64%）：持续 6 秒才重设
    let t1 = t0 + Duration::from_secs(3);
    st.set_target(vbv(50_000), t1);
    assert_eq!(st.should_apply(false, t1 + Duration::from_secs(5)), None);
    assert_eq!(st.should_apply(false, t1 + BITRATE_RAISE_HOLD), Some(3_333));

    // 低码率区间 VBV 有下限：1 → 8 Mbps 不动 VBV
    let mut low = Hysteresis::new(NVENC_VBV_RULE, vbv(1_000));
    low.set_target(vbv(8_000), t0);
    assert_eq!(low.should_apply(true, t0 + Duration::from_secs(60)), None);
}

#[test]
fn probe_policy_skips_secondary_nvenc_and_respects_explicit_nvenc() {
    let mk = |backend, codec, factory: &str| Candidate {
        backend,
        codec,
        factory: factory.into(),
        device_path: None,
        label: factory.into(),
        low_power: false,
    };

    // Auto + DisplayOwner::Vaapi 且 VA-API 可用（H.264/HEVC）：不探测 NVENC
    let mut nvenc_probed = false;
    let cache = probe_with(
        HwEncoderPref::Auto,
        DisplayOwner::Vaapi,
        true,
        |b, c| match (b, c) {
            (Backend::Vaapi, Codec::H264) => vec![mk(b, c, "vah264enc")],
            (Backend::Vaapi, Codec::H265) => vec![mk(b, c, "vah265enc")],
            (Backend::Nvenc, Codec::AV1) => vec![mk(b, c, "nvav1enc")],
            _ => Vec::new(),
        },
        |cand| {
            if cand.backend == Backend::Nvenc {
                nvenc_probed = true;
            }
            true
        },
    );
    assert!(
        !nvenc_probed,
        "secondary NVENC must not be probed when VA-API works"
    );
    assert!(cache.has(Codec::H264));
    assert!(cache.has(Codec::H265));
    assert!(!cache.has(Codec::AV1));

    // 显式 HwEncoderPref::Nvenc：即使 allow_nvenc_in_auto == false（如 WSL2/容器无 PCI sysfs），仍照常探测
    let cache_nv = probe_with(
        HwEncoderPref::Nvenc,
        DisplayOwner::Unknown,
        false,
        |b, c| match (b, c) {
            (Backend::Nvenc, Codec::H264) => vec![mk(b, c, "nvcudah264enc")],
            (Backend::Nvenc, Codec::H265) => vec![mk(b, c, "nvcudah265enc")],
            _ => Vec::new(),
        },
        |_| true,
    );
    assert!(cache_nv.has(Codec::H264));
    assert!(cache_nv.has(Codec::H265));
    assert!(!cache_nv.has(Codec::AV1));

    // Software 模式返回空缓存
    let cache_sw = probe_with(
        HwEncoderPref::Software,
        DisplayOwner::Nvidia,
        true,
        |b, c| vec![mk(b, c, "nvcudah264enc")],
        |_| true,
    );
    assert!(!cache_sw.any_hw());
}

/// 真实 GStreamer 无硬件管线测试：验证 `gst::init`、安全属性工具、缓冲池、4 字节对齐步长（1366 / 1590）及 flush 恢复。
#[test]
fn gst_nv12_stride_pool_and_identity_pipeline() {
    ensure_gst().expect("GStreamer must initialize in CI/dev environment");

    // 校验安全属性工具不会因缺失属性/非法枚举而 panic
    let id = gst::ElementFactory::make("identity")
        .build()
        .expect("GStreamer coreelements identity element must exist");
    assert!(!try_set_str(&id, "nonexistent-prop", "foo").unwrap());
    assert_eq!(try_set_u32(&id, "nonexistent-prop", 42), None);
    assert!(!try_set_bool(&id, "nonexistent-prop", true));
    assert!(try_set_bool(&id, "silent", true));

    // 校验非 4 字节对齐宽度（1366x768, 1590x994）与常规宽度（1280x720）经 BufferPool + identity 往返
    for (w, h, expected_stride) in [
        (1280u32, 720u32, 1280usize),
        (1366, 768, 1368),
        (1590, 994, 1592),
    ] {
        let vi = build_nv12_video_info(w, h, 30).unwrap();
        assert_eq!(vi.stride()[0] as usize, expected_stride);
        assert_eq!(vi.stride()[1] as usize, expected_stride);
        let caps = vi.to_caps().unwrap();

        let src = gst_app::AppSrc::builder()
            .caps(&caps)
            .format(gst::Format::Time)
            .is_live(true)
            .build();
        let ident = gst::ElementFactory::make("identity").build().unwrap();
        let sink = gst_app::AppSink::builder()
            .sync(false)
            .async_(false)
            .enable_last_sample(false)
            .build();
        let pipeline = gst::Pipeline::new();
        pipeline
            .add_many([src.upcast_ref(), &ident, sink.upcast_ref()])
            .unwrap();
        gst::Element::link_many([src.upcast_ref(), &ident, sink.upcast_ref()]).unwrap();
        let pool = create_buffer_pool(&vi).unwrap();
        let _guard = PipelineGuard {
            pipeline: Some(pipeline.clone()),
            src: src.clone(),
            pool: pool.clone(),
            factory: "identity".into(),
        };
        pipeline.set_state(gst::State::Playing).unwrap();

        let bgra = red_blue_frame(w, h);
        let mut uv_scratch = Vec::new();
        for i in 0..4u64 {
            if i == 2 {
                assert!(src.send_event(gst::event::FlushStart::new()));
                assert!(src.send_event(gst::event::FlushStop::new(false)));
            }
            let mut buf = pool.acquire_buffer(None).unwrap();
            let expected_pts = gst::ClockTime::from_mseconds(i * 33);
            {
                let bm = buf.get_mut().unwrap();
                let mut map = bm.map_writable().unwrap();
                write_bgra_to_nv12_slice(&vi, map.as_mut_slice(), &bgra, &mut uv_scratch).unwrap();
                drop(map);
                bm.set_pts(expected_pts);
                bm.set_duration(gst::ClockTime::from_mseconds(33));
            }
            src.push_buffer(buf).unwrap();
            let sample = sink
                .try_pull_sample(gst::ClockTime::from_seconds(2))
                .expect("identity sample");
            let out_buf = sample.buffer().unwrap();
            assert_eq!(out_buf.pts(), Some(expected_pts));
            let out = out_buf.map_readable().unwrap();
            assert_eq!(out.len(), vi.size());
            // 检查底部行的红色与蓝色色度在对齐步长下没有发生行错位
            let y_last = (h as usize - 1) * expected_stride;
            let red_y = out[y_last + (w as usize) / 4];
            let blue_y = out[y_last + (w as usize) * 3 / 4];
            assert!(
                red_y > 40 && red_y < 90,
                "{w}x{h} unexpected BT.709 red Y={red_y}"
            );
            assert!(
                blue_y > 16 && blue_y < 50,
                "{w}x{h} unexpected BT.709 blue Y={blue_y}"
            );
        }
    }
}

// ───────────────────────────── 实机硬件测试辅助与用例 ─────────────────────────────
//
// 实机测试默认不跑（`#[ignore]`，和仓库里其他依赖环境的测试一样），在有显卡的机器上这样跑：
//   AIRHAND_REQUIRE_HW_TEST=1 cargo test --lib runtime::encoder::linux -- --ignored --nocapture
// 设了 AIRHAND_REQUIRE_HW_TEST=1 时找不到硬件算失败，不跳过；解码校验要装 ffmpeg。

fn require_hw() -> bool {
    std::env::var("AIRHAND_REQUIRE_HW_TEST")
        .is_ok_and(|v| v == "1" || v.eq_ignore_ascii_case("true"))
}

fn pattern_frame(w: u32, h: u32, idx: u32) -> Vec<u8> {
    let mut px = vec![0u8; (w * h * 4) as usize];
    for y in 0..h {
        for x in 0..w {
            let i = ((y * w + x) * 4) as usize;
            px[i] = ((x + idx * 17) % 256) as u8;
            px[i + 1] = ((y + idx * 9) % 256) as u8;
            px[i + 2] = (((x / 16 + y / 16 + idx) % 2) * 255) as u8;
            px[i + 3] = 255;
        }
    }
    px
}

fn noisy_motion_frames(w: usize, h: usize, count: usize) -> Vec<Vec<u8>> {
    let mut seed: u64 = 0x9E37_79B9_7F4A_7C15;
    let mut out = Vec::with_capacity(count);
    for i in 0..count {
        let mut v = vec![0u8; w * h * 4];
        for y in 0..h {
            for x in 0..w {
                let gx = x + i * 8;
                let o = (y * w + x) * 4;
                v[o] = (gx & 0xff) as u8;
                v[o + 1] = ((y + i * 4) & 0xff) as u8;
                v[o + 2] = (((gx >> 2) + (y >> 2)) & 0xff) as u8;
                v[o + 3] = 255;
            }
        }
        let (bw, bh) = (w / 6, h / 6);
        let bx = (i * 37) % (w - bw);
        let by = (i * 23) % (h - bh);
        for y in by..by + bh {
            for x in bx..bx + bw {
                seed ^= seed << 13;
                seed ^= seed >> 7;
                seed ^= seed << 17;
                let o = (y * w + x) * 4;
                v[o..o + 3].copy_from_slice(&seed.to_le_bytes()[..3]);
            }
        }
        out.push(v);
    }
    out
}

fn red_blue_frame(w: u32, h: u32) -> Vec<u8> {
    let mut px = vec![0u8; (w * h * 4) as usize];
    for y in 0..h {
        for x in 0..w {
            let i = ((y * w + x) * 4) as usize;
            if x < w / 2 {
                px[i..i + 4].copy_from_slice(&[0, 0, 255, 255]);
            } else {
                px[i..i + 4].copy_from_slice(&[255, 0, 0, 255]);
            }
        }
    }
    px
}

fn ffmpeg_format(codec: Codec) -> &'static str {
    match codec {
        Codec::H265 => "hevc",
        Codec::AV1 | Codec::AV1High => "obu",
        Codec::H264 | Codec::Riv | Codec::Unknown(_) => "h264",
    }
}

fn ffmpeg_strict_decode_count(codec: Codec, stream: &[u8], tag: &str) -> Option<usize> {
    let path = std::env::temp_dir().join(format!(
        "airhand-linux-hw-{}-{tag}-{}.bin",
        std::process::id(),
        rand::random::<u32>()
    ));
    std::fs::write(&path, stream).unwrap();
    let out = std::process::Command::new("ffmpeg")
        .args([
            "-hide_banner",
            "-loglevel",
            "error",
            "-err_detect",
            "explode",
            "-f",
            ffmpeg_format(codec),
            "-i",
        ])
        .arg(&path)
        .args(["-f", "framemd5", "-"])
        .output();
    let _ = std::fs::remove_file(&path);
    let out = out.ok()?;
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(out.status.success(), "ffmpeg ({tag}): {stderr}");
    assert!(stderr.is_empty(), "ffmpeg stderr ({tag}): {stderr}");
    let stdout = String::from_utf8(out.stdout).unwrap();
    Some(stdout.lines().filter(|l| !l.starts_with('#')).count())
}

fn verify_red_blue_roundtrip(enc: &mut LinuxHwEncoder, tag: &str) {
    let (w, h) = (enc.info.width, enc.info.height);
    let src = red_blue_frame(w, h);
    let ef = enc
        .encode(&src, true)
        .unwrap()
        .expect("red/blue keyframe output");
    assert!(ef.key, "{tag}: expected keyframe with headers");

    let path = std::env::temp_dir().join(format!(
        "airhand-linux-color-{}-{tag}-{}.bin",
        std::process::id(),
        rand::random::<u32>()
    ));
    std::fs::write(&path, &ef.data).unwrap();
    let out = std::process::Command::new("ffmpeg")
        .args([
            "-hide_banner",
            "-loglevel",
            "error",
            "-f",
            ffmpeg_format(enc.info.codec),
            "-i",
        ])
        .arg(&path)
        .args(["-frames:v", "1", "-pix_fmt", "rgb24", "-f", "rawvideo", "-"])
        .output();
    let _ = std::fs::remove_file(&path);
    let Ok(out) = out else {
        return;
    };
    assert!(
        out.status.success(),
        "ffmpeg color decode ({tag}): {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let rgb = out.stdout;
    assert_eq!(rgb.len(), (w * h * 3) as usize);
    let px = |x: u32, y: u32| {
        let i = ((y * w + x) * 3) as usize;
        [rgb[i], rgb[i + 1], rgb[i + 2]]
    };
    let left = px(w / 4, h / 2);
    let right = px(w * 3 / 4, h / 2);
    assert!(
        left[0] > 220 && left[1] < 35 && left[2] < 35,
        "{tag}: left pixel should be red, got {left:?}"
    );
    assert!(
        right[0] < 35 && right[1] < 35 && right[2] > 220,
        "{tag}: right pixel should be blue, got {right:?}"
    );
}

fn exercise_encoder(mut enc: LinuxHwEncoder, tag: &str, frames: u32) {
    let (w, h) = (enc.info.width, enc.info.height);
    let codec = enc.info.codec;
    let mut stream = Vec::new();
    for i in 0..frames {
        let force_key = i == 0 || i == 10 || i == 25;
        if i == 10 {
            enc.set_bitrate(2_000);
        }
        let f = enc
            .encode(&pattern_frame(w, h, i), force_key)
            .unwrap()
            .expect("expected 1-in-1-out frame");
        assert!(!f.data.is_empty(), "{tag} frame {i} empty");
        if force_key {
            assert!(f.key, "{tag} frame {i} must be sync keyframe with headers");
        }
        stream.extend_from_slice(&f.data);
    }
    if let Some(n) = ffmpeg_strict_decode_count(codec, &stream, tag) {
        assert_eq!(n, frames as usize, "{tag}: decoded frame count mismatch");
    }
    verify_red_blue_roundtrip(&mut enc, tag);
}

/// 实机 VA-API 测试（H.264 / HEVC / AV1、≥30 帧防 iHD `ref-frames` 回归、非 4/16 对齐步长与色彩校验）。
#[test]
#[ignore = "needs a VA-API GPU (AIRHAND_REQUIRE_HW_TEST=1 cargo test -- --ignored)"]
fn vaapi_codecs_and_strides() {
    ensure_gst().unwrap();
    let nodes = discover_vaapi_nodes(None);
    if nodes.is_empty() {
        assert!(
            !require_hw(),
            "AIRHAND_REQUIRE_HW_TEST=1 but no VA-API render nodes found"
        );
        println!("No VA-API render nodes, skipping");
        return;
    }
    let mut ok_codecs = Vec::new();
    for codec in [Codec::H264, Codec::H265, Codec::AV1] {
        match LinuxHwEncoder::new_vaapi(codec, 1280, 720, 30, 6_000, None) {
            Ok(enc) => {
                println!("VA-API {codec:?}: {}", enc.info.name);
                exercise_encoder(enc, &format!("vaapi-{codec:?}-720p"), 35);
                ok_codecs.push(codec);
            }
            Err(e) => println!("VA-API {codec:?} unavailable: {e:#}"),
        }
    }
    if require_hw() {
        assert!(
            ok_codecs.contains(&Codec::H264),
            "AIRHAND_REQUIRE_HW_TEST=1 but VA-API H.264 failed"
        );
    }
    // 已可用的格式在非 4/16 对齐分辨率与 1440p 下必须全部通过（不再静默吞掉错误）
    for &codec in &ok_codecs {
        for (w, h) in [(1366u32, 768u32), (1590, 994), (1728, 1080)] {
            let enc = LinuxHwEncoder::new_vaapi(codec, w, h, 30, 8_000, None)
                .unwrap_or_else(|e| panic!("VA-API {codec:?} {w}x{h} failed: {e:#}"));
            exercise_encoder(enc, &format!("vaapi-{codec:?}-{w}x{h}"), 12);
        }
        if codec == Codec::AV1 {
            let enc = LinuxHwEncoder::new_vaapi(codec, 2560, 1440, 30, 8_000, None)
                .unwrap_or_else(|e| panic!("VA-API AV1 2560x1440 failed: {e:#}"));
            exercise_encoder(enc, "vaapi-AV1-2560x1440", 12);
        }
    }
}

/// 实机 NVENC 测试（H.264 / HEVC / 可选 AV1、非 4/16 对齐步长、无 IDR 软调码率、VBV 重设与色彩校验）。
#[test]
#[ignore = "needs an NVIDIA GPU (AIRHAND_REQUIRE_HW_TEST=1 cargo test -- --ignored)"]
fn nvenc_codecs_strides_and_zero_idr_bitrate_drop() {
    ensure_gst().unwrap();
    let mut ok_codecs = Vec::new();
    for codec in [Codec::H264, Codec::H265, Codec::AV1] {
        match LinuxHwEncoder::new_nvenc(codec, 1280, 720, 30, 6_000) {
            Ok(enc) => {
                println!("NVENC {codec:?}: {}", enc.info.name);
                exercise_encoder(enc, &format!("nvenc-{codec:?}-720p"), 35);
                ok_codecs.push(codec);
            }
            Err(e) => println!("NVENC {codec:?} unavailable: {e:#}"),
        }
    }
    if ok_codecs.is_empty() {
        assert!(
            !require_hw(),
            "AIRHAND_REQUIRE_HW_TEST=1 but no NVENC codec succeeded"
        );
        println!("No NVENC hardware encoder available, skipping");
        return;
    }
    for &codec in &ok_codecs {
        for (w, h) in [(1366u32, 768u32), (1590, 994), (1728, 1080)] {
            let enc = LinuxHwEncoder::new_nvenc(codec, w, h, 30, 8_000)
                .unwrap_or_else(|e| panic!("NVENC {codec:?} {w}x{h} failed: {e:#}"));
            exercise_encoder(enc, &format!("nvenc-{codec:?}-{w}x{h}"), 12);
        }
    }

    // 专门验证 NVENC 20 -> 5 Mbps 动态降码率：不产生任何额外 IDR，且码率立即下降
    let mut enc = LinuxHwEncoder::new_nvenc(Codec::H264, 1280, 720, 60, 20_000).unwrap();
    let frames = noisy_motion_frames(1280, 720, 16);
    let mut before_sizes = Vec::new();
    let mut after_sizes = Vec::new();
    let mut stream = Vec::new();
    for i in 0..120usize {
        if i == 60 {
            enc.set_bitrate(5_000);
        }
        // 这一段只看软调码率本身：VBV 的计时一直留在刚开始，不让它在循环里到期重设（重设见下面）
        if let Mode::Nvenc { vbv: Some(vbv), .. } = &mut enc.mode
            && let Some((_, dir)) = vbv.pending
        {
            vbv.pending = Some((Instant::now(), dir));
        }
        let ef = enc
            .encode(&frames[i % frames.len()], i == 0)
            .unwrap()
            .expect("1-in-1-out frame");
        if i == 0 {
            assert!(ef.key, "frame 0 must be keyframe");
        } else {
            assert!(
                !ef.key && !annexb_nal_types(&ef.data, false).any(|t| t == 5),
                "NVENC bitrate drop must not emit an IDR (unexpected IDR at frame {i})"
            );
        }
        if (20..60).contains(&i) {
            before_sizes.push(ef.data.len());
        } else if (65..120).contains(&i) {
            after_sizes.push(ef.data.len());
        }
        stream.extend_from_slice(&ef.data);
    }
    let avg_before = before_sizes.iter().sum::<usize>() as f64 / before_sizes.len() as f64;
    let avg_after = after_sizes.iter().sum::<usize>() as f64 / after_sizes.len() as f64;
    assert!(
        avg_after * 1.5 < avg_before,
        "expected NVENC bitrate drop to shrink P-frames immediately: before={avg_before:.0}B after={avg_after:.0}B"
    );

    // 降码率持续超过 2 秒：VBV 按 5 Mbps 重设（1333 → 533 kbit），编码器整个重新初始化，
    // 这一帧是带 SPS/PPS 的 IDR。驱动不支持自定义 VBV（没有这个属性）时不重设
    let resized = match &mut enc.mode {
        Mode::Nvenc { vbv: Some(vbv), .. } => {
            let (_, dir) = vbv.pending.expect("20 -> 5 Mbps should start the VBV hold");
            vbv.pending = Some((
                Instant::now() - BITRATE_DROP_HOLD - Duration::from_millis(50),
                dir,
            ));
            true
        }
        _ => false,
    };
    if resized {
        let ef = enc
            .encode(&frames[0], false)
            .unwrap()
            .expect("1-in-1-out frame");
        assert!(
            ef.key,
            "resizing the VBV should restart with an IDR and SPS/PPS"
        );
        assert_eq!(
            enc.enc.property::<u32>("vbv-buffer-size"),
            nvenc_vbv_kbits(5_000, 60)
        );
        stream.extend_from_slice(&ef.data);
    }
    if let Some(n) = ffmpeg_strict_decode_count(Codec::H264, &stream, "nvenc-bitrate-drop") {
        assert_eq!(n, 120 + usize::from(resized));
    }
}

/// 实机 VA-API 滞回、HRD 缓冲与 AV1 READY→PLAYING 码率切换验证。
#[test]
#[ignore = "needs a VA-API GPU (AIRHAND_REQUIRE_HW_TEST=1 cargo test -- --ignored)"]
fn vaapi_bitrate_hysteresis_and_av1_ready_cycle() {
    ensure_gst().unwrap();
    let Ok(mut enc) = LinuxHwEncoder::new_vaapi(Codec::H264, 640, 360, 30, 8_000, None) else {
        assert!(
            !require_hw(),
            "AIRHAND_REQUIRE_HW_TEST=1 but VA-API H.264 unavailable"
        );
        return;
    };
    let f0 = enc
        .encode(&pattern_frame(640, 360, 0), true)
        .unwrap()
        .unwrap();
    assert!(f0.key);
    // GStreamer 接受了设的 HRD 缓冲（太小的话会换回 2 秒的默认值，并写回 `cpb-size`）
    let Mode::Vaapi {
        target_percentage, ..
    } = enc.mode
    else {
        unreachable!()
    };
    if enc.enc.find_property("cpb-size").is_some() {
        assert_eq!(
            enc.enc.property::<u32>("cpb-size"),
            vaapi_cpb_kbits(8_000, target_percentage)
        );
    }

    // 小幅波动不发关键帧
    enc.set_bitrate(7_000);
    let f1 = enc
        .encode(&pattern_frame(640, 360, 1), false)
        .unwrap()
        .unwrap();
    assert!(!f1.key, "small dip must not emit an unsolicited keyframe");

    // 瞬时降码率未到 2s 不发关键帧
    enc.set_bitrate(5_000);
    let f2 = enc
        .encode(&pattern_frame(640, 360, 2), false)
        .unwrap()
        .unwrap();
    assert!(!f2.key, "transient drop must wait for hold window");

    // 模拟持续超过 2s：下发新码率并产生带参数集的 IDR
    if let Mode::Vaapi { rate, .. } = &mut enc.mode {
        rate.pending = Some((
            Instant::now() - BITRATE_DROP_HOLD - Duration::from_millis(50),
            BitrateDir::Drop,
        ));
    }
    let f3 = enc
        .encode(&pattern_frame(640, 360, 3), false)
        .unwrap()
        .unwrap();
    assert!(f3.key, "sustained >=1.25x drop should reconfigure with IDR");
    if let Mode::Vaapi { rate, .. } = &enc.mode {
        assert_eq!(rate.active, 5_000);
    }
    // 降码率之后 HRD 缓冲跟着变小，不沿用 8 Mbps 时的大小
    if enc.enc.find_property("cpb-size").is_some() {
        assert_eq!(
            enc.enc.property::<u32>("cpb-size"),
            vaapi_cpb_kbits(5_000, target_percentage)
        );
    }

    // 若支持 VA-API AV1，额外验证 READY→PLAYING 码率切换后仍能严格解码
    if let Ok(mut av1) = LinuxHwEncoder::new_vaapi(Codec::AV1, 640, 360, 30, 6_000, None) {
        let mut stream = Vec::new();
        for i in 0..8u32 {
            if i == 4 {
                av1.set_bitrate(2_000);
            }
            let ef = av1
                .encode(&pattern_frame(640, 360, i), i == 0 || i == 4)
                .unwrap()
                .unwrap();
            if i == 0 || i == 4 {
                assert!(ef.key, "AV1 frame {i} must be keyframe");
            }
            stream.extend_from_slice(&ef.data);
        }
        if let Some(n) = ffmpeg_strict_decode_count(Codec::AV1, &stream, "vaapi-av1-rate") {
            assert_eq!(n, 8);
        }
    }
}
