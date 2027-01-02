#![forbid(unsafe_code)]
//! Linux 硬件视频编码（基于系统 GStreamer：Intel / AMD VA-API 与 NVIDIA NVENC），支持 H.264 / HEVC / AV1。
//!
//! * 使用系统已安装的 GStreamer（`gstreamer1.0-plugins-bad` 里的 `va` 和 `nvcodec` 插件，本包已依赖它），
//!   不维护 FFmpeg ABI 偏移表，运行时缺少硬件编码插件或驱动时安静回退到 OpenH264；
//! * **NVENC**（`nvcudah264enc` / `nvcudah265enc` / GStreamer 1.26+ `nvav1enc`）：
//!   运行时只改 `bitrate` / `max-bitrate`，不触发 IDR 即可在当帧生效；`vbv-buffer-size` 改动会让编码器整个重新初始化
//!   （出 IDR），所以只在码率持续偏离到 VBV 差出一倍以上时才按新码率重设（滞回，见 [`NVENC_VBV_RULE`]）；
//! * **VA-API**（`va` 插件的 `vah264enc` / `vah265enc` / `vaav1enc` 及多卡/低功耗变体）：
//!   `b-frames=0`、`ref-frames=1`、AV1 关闭未来参考（`hierarchical-level=1`、`gf-group-size=1`）；
//!   改码率会重启 GOP（产生关键帧），因此仅对 VA-API 保留码率滞回，防止拥塞时 IDR 震荡；
//!   HRD 缓冲（`cpb-size`）跟着码率一起设成 GStreamer 允许的最小值（见 [`vaapi_cpb_kbits`]）；
//! * **双显卡自动选择**（`hw_encoder = "auto"`）：优先选正在驱动已连接显示器的那一侧显卡；
//!   驱动显示器的 VA-API 显卡已提供硬编能力时不再探测次选 NVENC。所有探测均按需延迟执行并缓存结果。

use std::collections::{BTreeSet, HashSet};
use std::os::unix::fs::{FileTypeExt as _, MetadataExt as _};
use std::path::{Path, PathBuf};
use std::str::FromStr as _;
use std::sync::{Mutex, OnceLock, mpsc};
use std::time::{Duration, Instant};

use airhand_proto::session::{Codec, EncoderInfo};
use anyhow::{Context, Result, anyhow, bail};
use gst::glib;
use gst::prelude::*;
use gstreamer as gst;
use gstreamer_app as gst_app;
use gstreamer_video as gst_video;
use tracing::{debug, info, warn};
use yuvutils_rs::{YuvBiPlanarImageMut, YuvConversionMode, YuvRange, YuvStandardMatrix};

use super::{EncodedFrame, VideoEncoder, annexb_nal_types, av1};
use crate::config::{self, HwEncoderPref};

/// PCI vendor IDs
const PCI_VENDOR_NVIDIA: &str = "0x10de";
const PCI_VENDOR_INTEL: &str = "0x8086";
const PCI_VENDOR_AMD: &str = "0x1002";

/// Linux DRM 字符设备主设备号（`Documentation/admin-guide/devices.txt`）
const DRM_MAJOR: u64 = 226;

/// 滞回的保持时间：目标持续偏离（下降 2 秒、上升 6 秒）才下发，避免拥塞时 IDR 震荡
const BITRATE_DROP_HOLD: Duration = Duration::from_secs(2);
const BITRATE_RAISE_HOLD: Duration = Duration::from_secs(6);
/// 下发失败后的退避窗口
const BITRATE_RETRY_BACKOFF: Duration = Duration::from_secs(5);

/// VA-API 码率：下降 ≥ 1.25×、上升 ≥ 1.3× 才计时；反正要出关键帧时有变化就顺带下发
const VA_BITRATE_RULE: HysteresisRule = HysteresisRule {
    drop_permille: 1_250,
    raise_permille: 1_300,
    piggyback_permille: 1_000,
};

/// NVENC VBV：按当前码率算出的大小和正在用的差出一倍才计时（VBV 偏大，拥塞时单帧能冲得很大；
/// 偏小，码率升上去之后每帧都被压在 VBV 以内）；反正要出关键帧时差出 1.5 倍就顺带重设
const NVENC_VBV_RULE: HysteresisRule = HysteresisRule {
    drop_permille: 2_000,
    raise_permille: 2_000,
    piggyback_permille: 1_500,
};

/// 硬件编码分辨率边界（必须为偶数；探测使用 256×256 以高于各硬件编码器最小宽/高）
const MIN_DIM: u32 = 64;
const MAX_DIM: u32 = 8192;
const PROBE_DIM: u32 = 256;

/// 拉取编码结果的超时：首帧允许硬件会话初始化，稳态帧快速失败以触发回退
const FIRST_FRAME_TIMEOUT: Duration = Duration::from_millis(2_500);
const STEADY_FRAME_TIMEOUT: Duration = Duration::from_millis(500);
/// Drop 时关闭管线的超时，防止驱动卡死拖住采集/编码线程。超时的 factory 在本进程里不再使用，
/// 所以不能太紧：机器忙的时候销毁 CUDA 上下文 / VA 上下文也可能要几百毫秒
const TEARDOWN_TIMEOUT: Duration = Duration::from_secs(3);

/// AV1 2 字节 Temporal Delimiter OBU（`obu_type=2`, `has_size=1`, `size=0`）
const AV1_TEMPORAL_DELIMITER: [u8; 2] = [0x12, 0x00];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Backend {
    Vaapi,
    Nvenc,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum DisplayOwner {
    Vaapi,
    Nvidia,
    Unknown,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum BitrateDir {
    Drop,
    Raise,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct RenderNode {
    path: String,
    vendor_label: String,
    has_display: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct Candidate {
    backend: Backend,
    codec: Codec,
    factory: String,
    device_path: Option<String>,
    label: String,
    low_power: bool,
}

#[derive(Debug, Default)]
struct ProbeCache {
    h264: Vec<Candidate>,
    h265: Vec<Candidate>,
    av1: Vec<Candidate>,
}

impl ProbeCache {
    fn candidates(&self, codec: Codec) -> &[Candidate] {
        match codec {
            Codec::H264 => &self.h264,
            Codec::H265 => &self.h265,
            Codec::AV1 => &self.av1,
            Codec::AV1High | Codec::Riv | Codec::Unknown(_) => &[],
        }
    }

    fn candidates_mut(&mut self, codec: Codec) -> Option<&mut Vec<Candidate>> {
        match codec {
            Codec::H264 => Some(&mut self.h264),
            Codec::H265 => Some(&mut self.h265),
            Codec::AV1 => Some(&mut self.av1),
            Codec::AV1High | Codec::Riv | Codec::Unknown(_) => None,
        }
    }

    fn has(&self, codec: Codec) -> bool {
        !self.candidates(codec).is_empty()
    }

    fn any_hw(&self) -> bool {
        !self.h264.is_empty() || !self.h265.is_empty() || !self.av1.is_empty()
    }
}

/// 关闭时卡死的 factory，不再在同一进程里反复打开。
fn broken_factories() -> &'static Mutex<HashSet<String>> {
    static BROKEN: OnceLock<Mutex<HashSet<String>>> = OnceLock::new();
    BROKEN.get_or_init(|| Mutex::new(HashSet::new()))
}

fn mark_factory_broken(factory: &str) {
    if let Ok(mut set) = broken_factories().lock() {
        set.insert(factory.to_string());
    }
}

fn is_factory_broken(factory: &str) -> bool {
    broken_factories()
        .lock()
        .is_ok_and(|set| set.contains(factory))
}

/// 检查编码器 factory 的静态 sink pad 模板 caps 是否支持 `(w, h)`，避免对明确超限的分辨率做无效打开。
fn factory_supports_size(factory_name: &str, w: u32, h: u32) -> bool {
    let Some(factory) = gst::ElementFactory::find(factory_name) else {
        return false;
    };
    let probe_caps = gst::Caps::builder("video/x-raw")
        .field("width", w as i32)
        .field("height", h as i32)
        .build();
    let mut saw_sink_caps = false;
    for tpl in factory.static_pad_templates() {
        if tpl.direction() != gst::PadDirection::Sink {
            continue;
        }
        saw_sink_caps = true;
        if tpl.caps().can_intersect(&probe_caps) {
            return true;
        }
    }
    !saw_sink_caps
}

// ───────────────────────────── GStreamer 初始化与安全属性工具 ─────────────────────────────

/// 按需初始化 GStreamer（进程内一次，线程安全；与播放器共用，不调用 `gst_deinit`）。
fn ensure_gst() -> Result<()> {
    static INIT: OnceLock<std::result::Result<(), String>> = OnceLock::new();
    match INIT.get_or_init(|| gst::init().map_err(|e| e.to_string())) {
        Ok(()) => Ok(()),
        Err(msg) => bail!("GStreamer initialization failed: {msg}"),
    }
}

fn is_writable_at_runtime(pspec: &glib::ParamSpec) -> bool {
    let flags = pspec.flags();
    flags.contains(glib::ParamFlags::WRITABLE) && !flags.contains(glib::ParamFlags::CONSTRUCT_ONLY)
}

/// 安全地通过字符串反序列化设置属性，永不 panic（适配 GStreamer 1.22 / 1.24 / 1.26 及不同驱动枚举差异）。
///
/// 返回 `Ok(true)` 表示已设置，`Ok(false)` 表示该元素没有此属性或不可写，`Err` 表示属性值/枚举不被接受。
fn try_set_str(el: &gst::Element, name: &str, raw: &str) -> Result<bool> {
    let Some(pspec) = el.find_property(name) else {
        return Ok(false);
    };
    if !is_writable_at_runtime(&pspec) {
        return Ok(false);
    }
    let value = glib::Value::deserialize_with_pspec(raw, &pspec)
        .map_err(|e| anyhow!("invalid value {raw:?} for property {name}: {e}"))?;
    el.set_property_from_value(name, &value);
    Ok(true)
}

/// 安全地设置无符号整数属性（自动按属性 `[min, max]` 裁剪，永不 panic）。
fn try_set_u32(el: &gst::Element, name: &str, val: u32) -> Option<u32> {
    let pspec = el.find_property(name)?;
    if !is_writable_at_runtime(&pspec) {
        return None;
    }
    if let Some(spec) = pspec.downcast_ref::<glib::ParamSpecUInt>() {
        let clamped = val.clamp(spec.minimum(), spec.maximum());
        el.set_property_from_value(name, &clamped.to_value());
        return Some(clamped);
    }
    if let Some(spec) = pspec.downcast_ref::<glib::ParamSpecInt>() {
        let lo = spec.minimum().max(0) as u32;
        let hi = spec.maximum().max(0) as u32;
        let clamped = val.clamp(lo, hi);
        el.set_property_from_value(name, &(clamped as i32).to_value());
        return Some(clamped);
    }
    if let Some(spec) = pspec.downcast_ref::<glib::ParamSpecUInt64>() {
        let clamped = u64::from(val).clamp(spec.minimum(), spec.maximum());
        el.set_property_from_value(name, &clamped.to_value());
        return Some(clamped.min(u64::from(u32::MAX)) as u32);
    }
    None
}

/// 安全地设置有符号整数属性（如 `gop-size = -1`，自动按属性 `[min, max]` 裁剪，永不 panic）。
fn try_set_i32(el: &gst::Element, name: &str, val: i32) -> Option<i32> {
    let pspec = el.find_property(name)?;
    if !is_writable_at_runtime(&pspec) {
        return None;
    }
    if let Some(spec) = pspec.downcast_ref::<glib::ParamSpecInt>() {
        let clamped = val.clamp(spec.minimum(), spec.maximum());
        el.set_property_from_value(name, &clamped.to_value());
        return Some(clamped);
    }
    if let Some(spec) = pspec.downcast_ref::<glib::ParamSpecUInt>() {
        let target = val.max(0) as u32;
        let clamped = target.clamp(spec.minimum(), spec.maximum());
        el.set_property_from_value(name, &clamped.to_value());
        return i32::try_from(clamped).ok();
    }
    None
}

/// 安全地设置布尔属性（永不 panic）。
fn try_set_bool(el: &gst::Element, name: &str, val: bool) -> bool {
    let Some(pspec) = el.find_property(name) else {
        return false;
    };
    if !is_writable_at_runtime(&pspec) || pspec.value_type() != glib::Type::BOOL {
        return false;
    }
    el.set_property_from_value(name, &val.to_value());
    true
}

/// 判断属性是否允许在 `PLAYING` 状态下修改（例如 `vah264enc` 允许，GStreamer 1.24.2 `vaav1enc` 不允许）。
fn is_mutable_playing(el: &gst::Element, name: &str) -> bool {
    el.find_property(name)
        .is_some_and(|p| p.flags().contains(gst::PARAM_FLAG_MUTABLE_PLAYING))
}

/// 读取只读字符串属性（用于 NULL 状态下查询 VA 元素的 `device-path`）。
fn read_str_prop(el: &gst::Element, name: &str) -> Option<String> {
    let pspec = el.find_property(name)?;
    if pspec.value_type() != glib::Type::STRING {
        return None;
    }
    el.property_value(name).get::<Option<String>>().ok()?
}

// ───────────────────────────── 设备选择与显示归属 ─────────────────────────────

/// 纯函数：根据用户偏好与当前显示归属决定硬件后端尝试顺序。
pub(crate) fn backend_order(pref: HwEncoderPref, owner: DisplayOwner) -> Vec<Backend> {
    match pref {
        HwEncoderPref::Software => Vec::new(),
        HwEncoderPref::Vaapi => vec![Backend::Vaapi],
        HwEncoderPref::Nvenc => vec![Backend::Nvenc],
        HwEncoderPref::Auto => match owner {
            DisplayOwner::Nvidia => vec![Backend::Nvenc, Backend::Vaapi],
            DisplayOwner::Vaapi | DisplayOwner::Unknown => vec![Backend::Vaapi, Backend::Nvenc],
        },
    }
}

fn effective_pref() -> HwEncoderPref {
    if let Ok(raw) = std::env::var("AIRHAND_HW_ENCODER") {
        let trimmed = raw.trim();
        if !trimmed.is_empty() {
            if let Some(p) = HwEncoderPref::parse(trimmed) {
                return p;
            }
            warn!(
                value = trimmed,
                "ignoring unknown AIRHAND_HW_ENCODER value (expected auto/vaapi/nvenc/software)"
            );
        }
    }
    config::settings().hw_encoder
}

fn effective_vaapi_device() -> Option<String> {
    if let Ok(raw) = std::env::var("AIRHAND_VAAPI_DEVICE") {
        let trimmed = raw.trim();
        if !trimmed.is_empty() {
            return Some(trimmed.to_string());
        }
    }
    config::settings().vaapi_device.clone()
}

fn read_trimmed(path: &Path) -> Option<String> {
    std::fs::read_to_string(path)
        .ok()
        .map(|s| s.trim().to_ascii_lowercase())
}

fn vendor_label(vendor_hex: Option<&str>, sysfs_dir: &Path) -> String {
    match vendor_hex {
        Some(PCI_VENDOR_INTEL) => "Intel".into(),
        Some(PCI_VENDOR_AMD) => "AMD".into(),
        Some(PCI_VENDOR_NVIDIA) => "NVIDIA".into(),
        _ => std::fs::read_link(sysfs_dir.join("device/driver"))
            .ok()
            .and_then(|p| p.file_name().map(|n| n.to_string_lossy().into_owned()))
            .unwrap_or_else(|| "VA-API".into()),
    }
}

/// 找出当前所有状态为 `connected` 的 DRM 显卡的 PCI 设备真实路径及其 vendor。
fn connected_drm_cards() -> Vec<(PathBuf, Option<String>)> {
    let Ok(entries) = std::fs::read_dir("/sys/class/drm") else {
        return Vec::new();
    };
    let mut connected_cards = BTreeSet::<String>::new();
    for entry in entries.flatten() {
        let name = entry.file_name();
        let name = name.to_string_lossy();
        if let Some((card, _)) = name.split_once('-')
            && card.starts_with("card")
            && read_trimmed(&entry.path().join("status")).as_deref() == Some("connected")
        {
            connected_cards.insert(card.to_string());
        }
    }
    let mut out = Vec::new();
    for card in connected_cards {
        let dev_link = Path::new("/sys/class/drm").join(&card).join("device");
        let Ok(canon) = std::fs::canonicalize(&dev_link) else {
            continue;
        };
        let vendor = read_trimmed(&dev_link.join("vendor"));
        out.push((canon, vendor));
    }
    out
}

/// 通过 DRM sysfs 与 X11 RandR 判断当前已连接显示器归属哪一侧显卡（进程内缓存一次）。
fn display_owner() -> DisplayOwner {
    static OWNER: OnceLock<DisplayOwner> = OnceLock::new();
    *OWNER.get_or_init(detect_display_owner)
}

fn detect_display_owner() -> DisplayOwner {
    let cards = connected_drm_cards();
    if !cards.is_empty() {
        let any_non_nv = cards
            .iter()
            .any(|(_, v)| v.as_deref() != Some(PCI_VENDOR_NVIDIA));
        if any_non_nv {
            return DisplayOwner::Vaapi;
        }
        return DisplayOwner::Nvidia;
    }
    if let Some(owner) = detect_display_owner_x11() {
        return owner;
    }
    DisplayOwner::Unknown
}

fn detect_display_owner_x11() -> Option<DisplayOwner> {
    use x11rb::protocol::randr::{Connection, ConnectionExt as _};
    let x = crate::runtime::x11::X11::connect().ok()?;
    if !x.has_extension(x11rb::protocol::randr::X11_EXTENSION_NAME) {
        return None;
    }
    let ver = x.conn.randr_query_version(1, 4).ok()?.reply().ok()?;
    if (ver.major_version, ver.minor_version) < (1, 4) {
        return None;
    }
    let providers = x.conn.randr_get_providers(x.root()).ok()?.reply().ok()?;
    let mut has_nvidia = false;
    let mut has_other = false;
    for provider in providers.providers {
        if let Ok(cookie) = x
            .conn
            .randr_get_provider_info(provider, providers.timestamp)
            && let Ok(info) = cookie.reply()
        {
            let has_active_output = info.outputs.iter().any(|&out| {
                x.conn
                    .randr_get_output_info(out, providers.timestamp)
                    .ok()
                    .and_then(|c| c.reply().ok())
                    .is_some_and(|oi| oi.crtc != 0 || oi.connection == Connection::CONNECTED)
            });
            if !has_active_output {
                continue;
            }
            let name = String::from_utf8_lossy(&info.name).to_ascii_lowercase();
            if name.contains("nvidia") {
                has_nvidia = true;
            } else if !name.is_empty() {
                has_other = true;
            }
        }
    }
    if has_nvidia && !has_other {
        Some(DisplayOwner::Nvidia)
    } else if has_other {
        Some(DisplayOwner::Vaapi)
    } else {
        None
    }
}

/// 在 `auto` 模式下检查本机是否存在 NVIDIA GPU（兼容 PCI sysfs、容器 `/dev/nvidiactl` 与 WSL2 `/dev/dxg`）。
///
/// 当用户显式配置 `hw_encoder = "nvenc"` 时**不**调用此检查，确保容器与 WSL2 始终探测全部 NVENC 格式。
fn has_nvidia_hint() -> bool {
    if Path::new("/dev/nvidiactl").exists() || Path::new("/dev/dxg").exists() {
        return true;
    }
    let Ok(entries) = std::fs::read_dir("/sys/bus/pci/devices") else {
        return true;
    };
    entries
        .flatten()
        .any(|e| read_trimmed(&e.path().join("vendor")).as_deref() == Some(PCI_VENDOR_NVIDIA))
}

/// 校验用户指定的 VA-API 设备路径：必须解析到 `/dev/dri/renderD<数字>` DRM 字符设备（主设备号 226）且非 NVIDIA 节点。
fn validate_vaapi_device(raw: &str) -> Result<(String, String)> {
    let canon =
        std::fs::canonicalize(raw).with_context(|| format!("invalid vaapi_device path {raw:?}"))?;
    let parent = canon.parent().and_then(Path::to_str);
    let name = canon.file_name().and_then(|n| n.to_str()).unwrap_or("");
    let suffix = name.strip_prefix("renderD").unwrap_or("");
    if parent != Some("/dev/dri")
        || suffix.is_empty()
        || !suffix.bytes().all(|b| b.is_ascii_digit())
    {
        bail!("vaapi_device must point to a /dev/dri/renderD<N> node, got {canon:?}");
    }
    let meta =
        std::fs::metadata(&canon).with_context(|| format!("cannot stat vaapi_device {canon:?}"))?;
    if !meta.file_type().is_char_device() {
        bail!("vaapi_device is not a character device: {canon:?}");
    }
    let major = libc::major(meta.rdev()) as u64;
    if major != DRM_MAJOR {
        bail!("vaapi_device {canon:?} has unexpected major number {major} (expected {DRM_MAJOR})");
    }
    let sysfs = Path::new("/sys/class/drm").join(name);
    let vendor = read_trimmed(&sysfs.join("device/vendor"));
    if vendor.as_deref() == Some(PCI_VENDOR_NVIDIA) {
        bail!(
            "refusing NVIDIA render node {canon:?} for VA-API; use hw_encoder = \"nvenc\" instead"
        );
    }
    Ok((
        canon.to_string_lossy().into_owned(),
        vendor_label(vendor.as_deref(), &sysfs),
    ))
}

/// 枚举适合 VA-API 编码的 DRM render 节点（跳过 NVIDIA，按显示归属和设备路径排序）。
fn discover_vaapi_nodes(device_override: Option<&str>) -> Vec<RenderNode> {
    if let Some(path) = device_override {
        match validate_vaapi_device(path) {
            Ok((canon, vendor_label)) => {
                return vec![RenderNode {
                    path: canon,
                    vendor_label,
                    has_display: true,
                }];
            }
            Err(e) => {
                warn!(path, "ignoring invalid vaapi_device override: {e:#}");
                return Vec::new();
            }
        }
    }

    let connected = connected_drm_cards();
    let mut nodes = Vec::new();
    if let Ok(entries) = std::fs::read_dir("/sys/class/drm") {
        for entry in entries.flatten() {
            let name = entry.file_name();
            let name = name.to_string_lossy();
            let Some(suffix) = name.strip_prefix("renderD") else {
                continue;
            };
            if suffix.is_empty() || !suffix.bytes().all(|b| b.is_ascii_digit()) {
                continue;
            }
            let sysfs = entry.path();
            let vendor = read_trimmed(&sysfs.join("device/vendor"));
            if vendor.as_deref() == Some(PCI_VENDOR_NVIDIA) {
                debug!(node = %name, "skipping NVIDIA DRM render node for VA-API");
                continue;
            }
            let dev_path = format!("/dev/dri/{name}");
            if !Path::new(&dev_path).exists() {
                continue;
            }
            let canon = std::fs::canonicalize(sysfs.join("device")).ok();
            let has_display = canon
                .as_ref()
                .is_some_and(|c| connected.iter().any(|(cc, _)| cc == c));
            nodes.push(RenderNode {
                path: dev_path,
                vendor_label: vendor_label(vendor.as_deref(), &sysfs),
                has_display,
            });
        }
    } else if let Ok(entries) = std::fs::read_dir("/dev/dri") {
        // 容器场景下 `/sys/class/drm` 可能未挂载：直接扫描 `/dev/dri/renderD*`
        for entry in entries.flatten() {
            let name = entry.file_name();
            let name = name.to_string_lossy();
            if name.starts_with("renderD")
                && let Ok((canon, vendor_label)) =
                    validate_vaapi_device(&format!("/dev/dri/{name}"))
            {
                nodes.push(RenderNode {
                    path: canon,
                    vendor_label,
                    has_display: false,
                });
            }
        }
    }
    nodes.sort_by(|a, b| b.has_display.cmp(&a.has_display).then(a.path.cmp(&b.path)));
    nodes
}

fn codec_label(codec: Codec) -> &'static str {
    match codec {
        Codec::H264 | Codec::Riv | Codec::Unknown(_) => "H.264",
        Codec::H265 => "HEVC",
        Codec::AV1 | Codec::AV1High => "AV1",
    }
}

fn codec_media_type(codec: Codec) -> Option<&'static str> {
    match codec {
        Codec::H264 => Some("video/x-h264"),
        Codec::H265 => Some("video/x-h265"),
        Codec::AV1 => Some("video/x-av1"),
        Codec::AV1High | Codec::Riv | Codec::Unknown(_) => None,
    }
}

fn canonicalize_or_keep(path: String) -> String {
    std::fs::canonicalize(&path)
        .map(|c| c.to_string_lossy().into_owned())
        .unwrap_or(path)
}

/// 从 GStreamer `va` 元素的动态枚举类型名中提取渲染节点路径（如 `GstVaEncoderRateControl_H264_renderD128`），
/// 在 GStreamer 1.22（Debian 12）下 `device-path` 于 `NULL` 状态返回 `NULL` 时可零开销解析。
pub(crate) fn parse_va_rate_control_type_node(type_name: &str) -> Option<String> {
    let (_, suffix) = type_name.rsplit_once("_renderD")?;
    if suffix.is_empty() || !suffix.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    Some(format!("/dev/dri/renderD{suffix}"))
}

/// 解析 GStreamer `va` 编码器元素对应的 `/dev/dri/renderD<N>` 路径（兼容 1.22 与 1.24+）。
fn resolve_va_device_path(el: &gst::Element, factory_name: &str) -> Option<String> {
    // 1. GStreamer 1.24+：NULL 状态下即可直接读到 `device-path`
    if let Some(p) = read_str_prop(el, "device-path").filter(|s| !s.is_empty()) {
        return Some(canonicalize_or_keep(p));
    }
    // 2. GStreamer 1.22（Debian 12）：无需打开设备，先从动态 `rate-control` 枚举名提取 `_renderD<N>`
    if let Some(p) = el
        .find_property("rate-control")
        .and_then(|pspec| parse_va_rate_control_type_node(pspec.value_type().name()))
    {
        return Some(canonicalize_or_keep(p));
    }
    // 3. 多卡后缀工厂名（如 `varenderD129h264enc`）
    if let Some(p) = parse_va_factory_node(factory_name) {
        return Some(canonicalize_or_keep(p));
    }
    // 4. 兜底：短暂切到 READY 打开 display 读取 `device-path`，随后立刻退回 NULL
    if el.set_state(gst::State::Ready).is_ok() {
        let path = read_str_prop(el, "device-path")
            .filter(|s| !s.is_empty())
            .map(canonicalize_or_keep);
        let _ = el.set_state(gst::State::Null);
        return path;
    }
    None
}

/// 从 GStreamer `va` 插件中枚举匹配目标 `codec` 与已发现 DRM 节点的候选工厂（包含低功耗 `*lpenc` 变体）。
fn discover_va_candidates(codec: Codec, nodes: &[RenderNode]) -> Vec<Candidate> {
    let Some(media_type) = codec_media_type(codec) else {
        return Vec::new();
    };
    if nodes.is_empty() {
        return Vec::new();
    }
    let factories = gst::ElementFactory::factories_with_type(
        gst::ElementFactoryType::ENCODER | gst::ElementFactoryType::MEDIA_VIDEO,
        gst::Rank::NONE,
    );

    // 收集所有属于 `va` 插件（排除旧版 `vaapi` 插件）且输出格式匹配的 factory 及对应设备路径
    let mut discovered: Vec<(String, Option<String>, bool)> = Vec::new();
    for factory in factories {
        if factory.plugin_name().as_deref() != Some("va") {
            continue;
        }
        let matches_codec = factory.static_pad_templates().iter().any(|tpl| {
            tpl.direction() == gst::PadDirection::Src
                && tpl.caps().iter().any(|s| s.name().as_str() == media_type)
        });
        if !matches_codec {
            continue;
        }
        let name = factory.name().to_string();
        let low_power = name.ends_with("lpenc");
        let dev_path = factory
            .create()
            .build()
            .ok()
            .and_then(|el| resolve_va_device_path(&el, &name));
        discovered.push((name, dev_path, low_power));
    }

    let mut out = Vec::new();
    for node in nodes {
        let mut matched: Vec<(String, bool)> = discovered
            .iter()
            .filter(|(fname, dpath, _)| match dpath {
                Some(p) => p == &node.path,
                None => parse_va_factory_node(fname).is_some_and(|n| n == node.path),
            })
            .map(|(fname, _, lp)| (fname.clone(), *lp))
            .collect();
        // 普通入口优先于低功耗入口，同级按名称排序
        matched.sort_by(|a, b| a.1.cmp(&b.1).then(a.0.cmp(&b.0)));
        for (factory, low_power) in matched {
            out.push(Candidate {
                backend: Backend::Vaapi,
                codec,
                factory,
                device_path: Some(node.path.clone()),
                label: format!("VA-API {} ({})", codec_label(codec), node.vendor_label),
                low_power,
            });
        }
    }
    out
}

/// 兜底解析形如 `varenderD129h264enc` / `varenderD129h265lpenc` 的 factory 名称对应的设备路径。
pub(crate) fn parse_va_factory_node(factory_name: &str) -> Option<String> {
    let rest = factory_name.strip_prefix("varenderD")?;
    let digits: String = rest.chars().take_while(|c| c.is_ascii_digit()).collect();
    if digits.is_empty() {
        return None;
    }
    Some(format!("/dev/dri/renderD{digits}"))
}

/// 为 NVENC 枚举目标 `codec` 的现代 `GstNvEncoder` 候选工厂（跳过 1.22/1.24 的旧版 `GstNvBaseEnc`）。
fn discover_nvenc_candidates(codec: Codec) -> Vec<Candidate> {
    let names: &[&str] = match codec {
        Codec::H264 => &["nvcudah264enc", "nvh264enc"],
        Codec::H265 => &["nvcudah265enc", "nvh265enc"],
        // GStreamer 1.26 的 CUDA 模式 AV1 编码器就叫 `nvav1enc`（没有 `nvcudaav1enc`）
        Codec::AV1 => &["nvav1enc"],
        Codec::AV1High | Codec::Riv | Codec::Unknown(_) => return Vec::new(),
    };
    let mut out = Vec::new();
    for &name in names {
        let Some(factory) = gst::ElementFactory::find(name) else {
            continue;
        };
        // 旧版 `nvh264enc`/`nvh265enc`（GstNvBaseEnc）没有 `zero-reorder-delay` 也不支持无 IDR 软重配；
        // 1.26+ 统一后的 `nv*enc` 与 1.22+ `nvcuda*enc` 均基于 `GstNvEncoder`。
        if (name == "nvh264enc" || name == "nvh265enc")
            && factory.create().build().ok().is_none_or(|el| {
                el.find_property("zero-reorder-delay").is_none()
                    && el.find_property("tune").is_none()
            })
        {
            continue;
        }
        out.push(Candidate {
            backend: Backend::Nvenc,
            codec,
            factory: name.to_string(),
            device_path: None,
            label: format!("NVENC {}", codec_label(codec)),
            low_power: false,
        });
    }
    out
}

/// 纯探测逻辑（可注入自定义枚举与打开函数以便无硬件单元测试）。
fn probe_with(
    pref: HwEncoderPref,
    owner: DisplayOwner,
    allow_nvenc_in_auto: bool,
    mut discover: impl FnMut(Backend, Codec) -> Vec<Candidate>,
    mut try_candidate: impl FnMut(&Candidate) -> bool,
) -> ProbeCache {
    let mut cache = ProbeCache::default();
    let order = backend_order(pref, owner);
    if order.is_empty() {
        return cache;
    }

    for (idx, backend) in order.iter().copied().enumerate() {
        if backend == Backend::Nvenc && pref == HwEncoderPref::Auto {
            // 双显卡自动模式：驱动显示器的 VA-API 核显已有硬编能力时，不再探测次选 NVENC
            if idx > 0 && cache.any_hw() {
                debug!(
                    "primary VA-API backend already provides hardware encoding; skipping secondary NVENC probe"
                );
                break;
            }
            if !allow_nvenc_in_auto {
                debug!("no NVIDIA device hint detected in auto mode; skipping NVENC probe");
                continue;
            }
        }

        for codec in [Codec::H264, Codec::H265, Codec::AV1] {
            let candidates = discover(backend, codec);
            for cand in candidates {
                if try_candidate(&cand) {
                    info!(
                        factory = %cand.factory,
                        label = %cand.label,
                        device = ?cand.device_path,
                        ?codec,
                        "Linux hardware encoder available"
                    );
                    if let Some(slot) = cache.candidates_mut(codec) {
                        slot.push(cand);
                    }
                    // 保留所有通过冒烟测试的候选（例如普通入口与低功耗入口、多张 VA 节点），
                    // 便于实际分辨率协商或并发受限时按顺序回退
                }
            }
        }
    }
    cache
}

fn probe_cache() -> &'static ProbeCache {
    static CACHE: OnceLock<ProbeCache> = OnceLock::new();
    CACHE.get_or_init(|| {
        let pref = effective_pref();
        if pref == HwEncoderPref::Software {
            info!("Linux hardware encoding disabled by configuration");
            return ProbeCache::default();
        }
        if let Err(e) = ensure_gst() {
            warn!("GStreamer unavailable, using software encoding: {e:#}");
            return ProbeCache::default();
        }
        let owner = display_owner();
        let device_override = effective_vaapi_device();
        let va_nodes = discover_vaapi_nodes(device_override.as_deref());
        let allow_nvenc_in_auto = has_nvidia_hint();
        info!(
            ?pref,
            ?owner,
            va_nodes = va_nodes.len(),
            allow_nvenc_in_auto,
            "probing Linux GStreamer hardware encoders"
        );
        probe_with(
            pref,
            owner,
            allow_nvenc_in_auto,
            |backend, codec| match backend {
                Backend::Vaapi => discover_va_candidates(codec, &va_nodes),
                Backend::Nvenc => discover_nvenc_candidates(codec),
            },
            |cand| {
                if is_factory_broken(&cand.factory) {
                    return false;
                }
                // 先关掉（这条语句结束时释放）再看：关闭时卡住的 factory 已经被拉黑，
                // `new()` 不会再用它，就不能报告成可用的格式
                let opened =
                    LinuxHwEncoder::open_candidate(cand, PROBE_DIM, PROBE_DIM, 30, 2_000).is_ok();
                opened && !is_factory_broken(&cand.factory)
            },
        )
    })
}

pub fn has_hardware(codec: Codec) -> bool {
    probe_cache().has(codec)
}

// ───────────────────────────── 码流检查与打包 ─────────────────────────────

/// AV1 OBU 码流中是否包含完整且合法的 Sequence Header OBU（`obu_type == 1`）。
#[cfg(test)]
pub(crate) fn av1_has_sequence_header(data: &[u8]) -> bool {
    let mut i = 0usize;
    while i < data.len() {
        let Some((obu_type, size, next)) = av1::parse_obu(data, i) else {
            return false;
        };
        if obu_type == 1 && size > 0 {
            return true;
        }
        i = next;
    }
    false
}

/// 确保 AV1 帧以合法的 Temporal Delimiter OBU（`obu_type == 2`, `size == 0`）开头，
/// 兼容带多字节 LEB128 零长度编码的硬件编码器，不重复插入 TD OBU（已经有的话原样返回，不复制）。
pub(crate) fn ensure_av1_temporal_delimiter(data: Vec<u8>) -> Vec<u8> {
    if let Some((2, 0, _)) = av1::parse_obu(&data, 0) {
        return data;
    }
    let mut out = Vec::with_capacity(AV1_TEMPORAL_DELIMITER.len() + data.len());
    out.extend_from_slice(&AV1_TEMPORAL_DELIMITER);
    out.extend_from_slice(&data);
    out
}

/// 纯码流关键帧判断（不信任 `GstBufferFlags::DELTA_UNIT`，因 `vah265enc` / `vaav1enc` 在关键帧上也会保留该标志）。
///
/// 只有同时包含随机访问点（IDR / IRAP / Sequence Header + 编码帧）与完整带内参数集时才返回 `true`，
/// 确保 `pipeline.rs` 标记为关键帧的访问单元可以作为独立解码恢复点。
pub(crate) fn is_sync_keyframe_with_headers(codec: Codec, data: &[u8]) -> bool {
    match codec {
        Codec::H264 => {
            let (mut idr, mut sps, mut pps) = (false, false, false);
            for t in annexb_nal_types(data, false) {
                idr |= t == 5;
                sps |= t == 7;
                pps |= t == 8;
            }
            idr && sps && pps
        }
        Codec::H265 => {
            let (mut irap, mut vps, mut sps, mut pps) = (false, false, false, false);
            for t in annexb_nal_types(data, true) {
                irap |= (16..=21).contains(&t);
                vps |= t == 32;
                sps |= t == 33;
                pps |= t == 34;
            }
            irap && vps && sps && pps
        }
        Codec::AV1 | Codec::AV1High => av1::is_keyframe(data),
        Codec::Riv | Codec::Unknown(_) => false,
    }
}

// ───────────────────────────── 码率计算与滞回状态机 ─────────────────────────────

/// NVENC 的 VBV 缓冲区大小（kbit）：约 4 帧的数据量。改动它会让 NVENC 整个重新初始化（出 IDR），
/// 所以只在初始化时设，之后码率持续偏离一倍以上才重设（见 [`NVENC_VBV_RULE`]）。
pub(crate) fn nvenc_vbv_kbits(kbps: u32, fps: u8) -> u32 {
    let base = kbps.max(8_000);
    (base.saturating_mul(4) / u32::from(fps.max(1))).clamp(512, 8_192)
}

/// VA-API 的 GStreamer `bitrate` 属性就是目标平均码率（kbps）：VBR 模式下 `GstVaBaseEnc` 内部会按
/// `target-percentage` 自动推算峰值码率（67% 对应约 1.5× 峰值），因此直接传入 `kbps` 即可。
pub(crate) fn vaapi_bitrate_prop(kbps: u32) -> u32 {
    kbps.max(100)
}

/// VA-API VBR 的 `target-percentage`：峰值码率是目标的 100/67 ≈ 1.5 倍，和 Media Foundation、VideoToolbox、NVENC 一样
const VA_TARGET_PERCENTAGE: u32 = 67;
/// GStreamer `va` 编码器 `target-percentage` 的默认值（没法设置时按它算峰值码率）
const VA_DEFAULT_TARGET_PERCENTAGE: u32 = 66;

/// VA-API 的 HRD 缓冲（`cpb-size`，kbit）。
///
/// GStreamer 不设时取 2 秒的峰值码率（`_calculate_bitrate_hrd`），约是目标码率 3 秒的数据，单帧（强制 IDR、
/// 场景切换、每 1024 帧的周期 IDR）几乎不受约束；它还会把算出来的值写回 `cpb-size`，之后降码率重新配置时
/// 沿用旧值（20 → 5 Mbps 后约是新码率 12 秒的数据）。所以每次设码率都一起设它，取 GStreamer 允许的最小值：
/// 峰值码率的一半（再小会被丢掉、换回 2 秒）。峰值码率按 GStreamer 的算法（向下取整）：
/// VBR 是 `bitrate * 100 / target-percentage`，CBR（`target_percentage = 100`）就是 `bitrate`。
pub(crate) fn vaapi_cpb_kbits(bitrate: u32, target_percentage: u32) -> u32 {
    let peak = u64::from(bitrate) * 100 / u64::from(target_percentage.clamp(1, 100));
    u32::try_from(peak.div_ceil(2)).unwrap_or(u32::MAX)
}

/// 滞回规则：目标和当前值之比（千分比）到多少才开始计时；反正要出关键帧时，到多少就顺带下发
/// （1000：有变化就下发）。
#[derive(Debug, Clone, Copy)]
struct HysteresisRule {
    drop_permille: u64,
    raise_permille: u64,
    piggyback_permille: u64,
}

/// `hi / lo` 至少是 `permille / 1000`
fn ratio_at_least(hi: u32, lo: u32, permille: u64) -> bool {
    u64::from(hi) * 1000 >= u64::from(lo) * permille
}

/// 下发一次就要出关键帧的参数（VA-API 的码率、NVENC 的 VBV）用的滞回状态机：目标持续偏离当前值一段时间
/// （下降 [`BITRATE_DROP_HOLD`]、上升 [`BITRATE_RAISE_HOLD`]）才下发，避免拥塞时 IDR 震荡。
/// 时钟由调用方传入，方便无硬件单元测试。
#[derive(Debug)]
struct Hysteresis {
    rule: HysteresisRule,
    active: u32,
    target: u32,
    pending: Option<(Instant, BitrateDir)>,
    fail_until: Option<Instant>,
}

impl Hysteresis {
    fn new(rule: HysteresisRule, value: u32) -> Self {
        Self {
            rule,
            active: value,
            target: value,
            pending: None,
            fail_until: None,
        }
    }

    fn set_target(&mut self, value: u32, now: Instant) {
        self.target = value;
        let dir =
            if value < self.active && ratio_at_least(self.active, value, self.rule.drop_permille) {
                Some(BitrateDir::Drop)
            } else if value > self.active
                && ratio_at_least(value, self.active, self.rule.raise_permille)
            {
                Some(BitrateDir::Raise)
            } else {
                None
            };
        match dir {
            Some(d) => match self.pending {
                Some((_, cur)) if cur == d => {}
                _ => self.pending = Some((now, d)),
            },
            None => self.pending = None,
        }
    }

    fn should_apply(&self, force_key: bool, now: Instant) -> Option<u32> {
        if self.target == self.active {
            return None;
        }
        if self.fail_until.is_some_and(|until| now < until) {
            return None;
        }
        let (hi, lo) = (self.target.max(self.active), self.target.min(self.active));
        let piggyback = force_key && ratio_at_least(hi, lo, self.rule.piggyback_permille);
        let sustained = self.pending.is_some_and(|(since, dir)| {
            let hold = match dir {
                BitrateDir::Drop => BITRATE_DROP_HOLD,
                BitrateDir::Raise => BITRATE_RAISE_HOLD,
            };
            now.saturating_duration_since(since) >= hold
        });
        (piggyback || sustained).then_some(self.target)
    }

    fn mark_applied(&mut self, value: u32) {
        self.active = value;
        self.pending = None;
        self.fail_until = None;
    }

    fn mark_failed(&mut self, now: Instant) {
        self.pending = None;
        self.fail_until = Some(now + BITRATE_RETRY_BACKOFF);
    }
}

// ───────────────────────────── NV12 转换（遵守 GStreamer 4 字节行对齐） ─────────────────────────────

fn validate_dimensions(w: u32, h: u32) -> Result<()> {
    if !(MIN_DIM..=MAX_DIM).contains(&w)
        || !(MIN_DIM..=MAX_DIM).contains(&h)
        || !w.is_multiple_of(2)
        || !h.is_multiple_of(2)
    {
        bail!(
            "unsupported hardware encode dimensions {w}x{h} (must be even {MIN_DIM}..={MAX_DIM})"
        );
    }
    Ok(())
}

/// 构造标准 BT.709 有限范围 NV12 的 `GstVideoInfo`（行步长自动按 GStreamer 规则 4 字节对齐）。
fn build_nv12_video_info(w: u32, h: u32, fps: u8) -> Result<gst_video::VideoInfo> {
    let colorimetry = gst_video::VideoColorimetry::from_str("bt709")
        .map_err(|_| anyhow!("invalid bt709 colorimetry"))?;
    gst_video::VideoInfo::builder(gst_video::VideoFormat::Nv12, w, h)
        .fps(gst::Fraction::new(i32::from(fps.max(1)), 1))
        .colorimetry(&colorimetry)
        .build()
        .map_err(|e| anyhow!("failed to build NV12 VideoInfo for {w}x{h}: {e}"))
}

/// 将紧密排列的 BGRA 写入遵循 `video_info` 偏移与步长的 NV12 缓冲。
///
/// GStreamer 对 `video/x-raw,format=NV12` 默认采用 4 字节行对齐（例如 `1366` → 步长 `1368`、`1590` → `1592`），
/// 而 `yuvutils_rs` 0.8 要求 UV 平面紧密排列；因此在 `uv_stride != uv_row` 时借用 `uv_scratch` 按行写入，
/// 在 `w % 4 == 0` 的常见分辨率上零额外拷贝直接写入目标缓冲。
fn write_bgra_to_nv12_slice(
    video_info: &gst_video::VideoInfo,
    dst: &mut [u8],
    bgra: &[u8],
    uv_scratch: &mut Vec<u8>,
) -> Result<()> {
    let w = video_info.width();
    let h = video_info.height();
    let expected = (w as usize)
        .checked_mul(h as usize)
        .and_then(|n| n.checked_mul(4))
        .ok_or_else(|| anyhow!("BGRA buffer size overflow"))?;
    if bgra.len() < expected {
        bail!("BGRA buffer too small: {} < {expected}", bgra.len());
    }
    let min_size = video_info.size();
    if dst.len() < min_size {
        bail!(
            "NV12 destination buffer too small: {} < {min_size}",
            dst.len()
        );
    }
    let y_stride = usize::try_from(video_info.stride()[0])
        .map_err(|_| anyhow!("invalid negative Y stride"))?;
    let uv_stride = usize::try_from(video_info.stride()[1])
        .map_err(|_| anyhow!("invalid negative UV stride"))?;
    let uv_offset = video_info.offset()[1];
    let y_stride_u32 = u32::try_from(y_stride).map_err(|_| anyhow!("Y stride overflow"))?;
    let uv_row = (w as usize).div_ceil(2) * 2;
    let uv_row_u32 = u32::try_from(uv_row).map_err(|_| anyhow!("UV row overflow"))?;
    let uv_h = (h as usize).div_ceil(2);
    let y_len = y_stride * (h as usize);
    let uv_need = uv_stride * uv_h;
    if uv_offset < y_len || uv_offset.saturating_add(uv_need) > dst.len() {
        bail!("NV12 VideoInfo plane layout out of bounds");
    }

    let (y_part, uv_part) = dst.split_at_mut(uv_offset);
    let y_plane = &mut y_part[..y_len];
    if uv_stride == uv_row {
        let mut img = YuvBiPlanarImageMut {
            y_plane: yuvutils_rs::BufferStoreMut::Borrowed(y_plane),
            y_stride: y_stride_u32,
            uv_plane: yuvutils_rs::BufferStoreMut::Borrowed(&mut uv_part[..uv_row * uv_h]),
            uv_stride: uv_row_u32,
            width: w,
            height: h,
        };
        yuvutils_rs::bgra_to_yuv_nv12(
            &mut img,
            &bgra[..expected],
            w * 4,
            YuvRange::Limited,
            YuvStandardMatrix::Bt709,
            YuvConversionMode::Balanced,
        )
        .map_err(|e| anyhow!("color conversion failed: {e:?}"))?;
    } else {
        uv_scratch.resize(uv_row * uv_h, 128);
        let mut img = YuvBiPlanarImageMut {
            y_plane: yuvutils_rs::BufferStoreMut::Borrowed(y_plane),
            y_stride: y_stride_u32,
            uv_plane: yuvutils_rs::BufferStoreMut::Borrowed(uv_scratch.as_mut_slice()),
            uv_stride: uv_row_u32,
            width: w,
            height: h,
        };
        yuvutils_rs::bgra_to_yuv_nv12(
            &mut img,
            &bgra[..expected],
            w * 4,
            YuvRange::Limited,
            YuvStandardMatrix::Bt709,
            YuvConversionMode::Balanced,
        )
        .map_err(|e| anyhow!("color conversion failed: {e:?}"))?;
        for (dst_row, src_row) in uv_part[..uv_need]
            .chunks_mut(uv_stride)
            .zip(uv_scratch.chunks(uv_row))
            .take(uv_h)
        {
            dst_row[..uv_row].copy_from_slice(src_row);
        }
    }
    Ok(())
}

// ───────────────────────────── 管线构建与安全回收 ─────────────────────────────

/// 封装 GStreamer 管线与缓冲池，确保任意错误路径与 Drop 均将管线切回 `State::Null`（带超时防驱动卡死）。
struct PipelineGuard {
    pipeline: Option<gst::Pipeline>,
    src: gst_app::AppSrc,
    pool: gst::BufferPool,
    factory: String,
}

impl PipelineGuard {
    fn pipeline(&self) -> &gst::Pipeline {
        self.pipeline.as_ref().expect("pipeline still alive")
    }
}

impl Drop for PipelineGuard {
    fn drop(&mut self) {
        let Some(pipeline) = self.pipeline.take() else {
            return;
        };
        let src = self.src.clone();
        let pool = self.pool.clone();
        let factory = self.factory.clone();
        let (tx, rx) = mpsc::channel();
        // 将可能阻塞的 pool 停用、FlushStart 与 set_state(Null) 全部放进带超时的清理线程，避免卡住编码线程
        let spawn = std::thread::Builder::new()
            .name("airhand-gst-teardown".into())
            .spawn(move || {
                let _ = pool.set_active(false);
                let _ = src.send_event(gst::event::FlushStart::new());
                let _ = pipeline.set_state(gst::State::Null);
                let _ = tx.send(());
            });
        match spawn {
            Ok(_) => {
                if rx.recv_timeout(TEARDOWN_TIMEOUT).is_err() {
                    warn!(
                        factory = %factory,
                        "GStreamer pipeline teardown timed out; blacklisting factory for this process"
                    );
                    mark_factory_broken(&factory);
                }
            }
            Err(e) => {
                warn!(
                    factory = %factory,
                    "failed to spawn GStreamer teardown thread ({e}); blacklisting factory"
                );
                mark_factory_broken(&factory);
            }
        }
    }
}

/// 构造编码器输出 caps 候选列表（显式固定 `byte-stream`/`obu-stream` 与主流 profile，必要时降级）。
fn output_caps_candidates(codec: Codec) -> Vec<gst::Caps> {
    match codec {
        Codec::H264 => vec![
            gst::Caps::builder("video/x-h264")
                .field("stream-format", "byte-stream")
                .field("alignment", "au")
                .field("profile", "high")
                .build(),
            gst::Caps::builder("video/x-h264")
                .field("stream-format", "byte-stream")
                .field("alignment", "au")
                .field("profile", "main")
                .build(),
            gst::Caps::builder("video/x-h264")
                .field("stream-format", "byte-stream")
                .field("alignment", "au")
                .build(),
        ],
        Codec::H265 => vec![
            gst::Caps::builder("video/x-h265")
                .field("stream-format", "byte-stream")
                .field("alignment", "au")
                .field("profile", "main")
                .build(),
            gst::Caps::builder("video/x-h265")
                .field("stream-format", "byte-stream")
                .field("alignment", "au")
                .build(),
        ],
        Codec::AV1 => vec![
            // 注意：不强制 `alignment=au`/`tu`：`vaav1enc` 仅声明 `alignment=frame`，而 `nvav1enc` 可能用 `tu`/`frame`
            gst::Caps::builder("video/x-av1")
                .field("stream-format", "obu-stream")
                .field("profile", "main")
                .build(),
            gst::Caps::builder("video/x-av1")
                .field("stream-format", "obu-stream")
                .build(),
        ],
        Codec::AV1High | Codec::Riv | Codec::Unknown(_) => Vec::new(),
    }
}

/// 配置 NVENC 编码器，返回设置的 `vbv-buffer-size`（kbit；`None`：驱动不支持自定义 VBV，没有这个属性）。
fn configure_nvenc(enc: &gst::Element, codec: Codec, fps: u8, kbps: u32) -> Option<u32> {
    let kbps = kbps.max(100);
    // GStreamer 1.24+ 支持 `preset=p4` + `tune=ultra-low-latency`；Debian 12 (1.22) 无 `tune`，使用旧式低延迟 preset
    if enc.find_property("tune").is_some() {
        let _ = try_set_str(enc, "preset", "p4");
        let _ = try_set_str(enc, "tune", "ultra-low-latency");
    } else if try_set_str(enc, "preset", "low-latency-hq").unwrap_or(false) {
        // ok
    } else {
        let _ = try_set_str(enc, "preset", "low-latency");
    }
    if !try_set_str(enc, "rate-control", "vbr").unwrap_or(false) {
        let _ = try_set_str(enc, "rc-mode", "vbr");
    }
    let _ = try_set_i32(enc, "gop-size", -1);
    if try_set_u32(enc, "b-frames", 0).is_none() {
        let _ = try_set_u32(enc, "bframes", 0);
    }
    if !try_set_bool(enc, "zero-reorder-delay", true) {
        let _ = try_set_bool(enc, "zerolatency", true);
    }
    if codec != Codec::AV1 {
        let _ = try_set_bool(enc, "repeat-sequence-header", true);
        let _ = try_set_bool(enc, "aud", false);
    }
    // VBV 大小（kbit）平时不改，`bitrate`/`max-bitrate` 走软重配、不产生 IDR（见 [`NVENC_VBV_RULE`]）
    let vbv = try_set_u32(enc, "vbv-buffer-size", nvenc_vbv_kbits(kbps, fps));
    let max_kbps = kbps.saturating_mul(3) / 2;
    let _ = try_set_u32(enc, "max-bitrate", max_kbps);
    let _ = try_set_u32(enc, "bitrate", kbps);
    vbv
}

/// 配置 VA-API 编码器，返回峰值码率用的 `target-percentage`（CBR 为 100，见 [`vaapi_cpb_kbits`]）。
fn configure_vaapi(enc: &gst::Element, codec: Codec, kbps: u32) -> Result<u32> {
    let kbps = kbps.max(100);
    if enc.find_property("b-frames").is_some() && try_set_u32(enc, "b-frames", 0).is_none() {
        bail!("failed to set b-frames=0 on VA-API encoder");
    }
    // Intel iHD 24.1.0 上 `vah264enc` 默认 `ref-frames=3` 会触发 `vaEndPicture` 内部错误；`ref-frames=1` 稳定且低延迟
    let _ = try_set_u32(enc, "ref-frames", 1);
    if codec != Codec::AV1 {
        let _ = try_set_bool(enc, "aud", false);
    } else {
        // `vaav1enc` 默认 `hierarchical-level=6, gf-group-size=32` 会缓存多帧破坏一进一出
        if try_set_u32(enc, "hierarchical-level", 1) != Some(1) {
            bail!("vaav1enc failed to set hierarchical-level=1 for 1-in-1-out");
        }
        if try_set_u32(enc, "gf-group-size", 1) != Some(1) {
            bail!("vaav1enc failed to set gf-group-size=1 for 1-in-1-out");
        }
    }
    let _ = try_set_u32(enc, "key-int-max", 1024);
    let _ = try_set_u32(enc, "target-usage", 4);

    // 不知道用的是哪种码率控制时，峰值码率按 GStreamer 默认的 target-percentage 算（偏大，缓冲不会低于下限）
    let mut target_percentage = VA_DEFAULT_TARGET_PERCENTAGE;
    if enc.find_property("rate-control").is_some() {
        if try_set_str(enc, "rate-control", "vbr").unwrap_or(false) {
            target_percentage = try_set_u32(enc, "target-percentage", VA_TARGET_PERCENTAGE)
                .unwrap_or(VA_DEFAULT_TARGET_PERCENTAGE);
        } else if try_set_str(enc, "rate-control", "cbr").unwrap_or(false) {
            target_percentage = 100;
        } else {
            bail!("VA-API encoder exposes neither VBR nor CBR rate control");
        }
    }
    let bitrate = vaapi_bitrate_prop(kbps);
    let _ = try_set_u32(enc, "bitrate", bitrate);
    let _ = try_set_u32(enc, "cpb-size", vaapi_cpb_kbits(bitrate, target_percentage));
    Ok(target_percentage)
}

fn create_buffer_pool(video_info: &gst_video::VideoInfo) -> Result<gst::BufferPool> {
    let pool = gst::BufferPool::new();
    let mut cfg = pool.config();
    let caps = video_info
        .to_caps()
        .map_err(|e| anyhow!("failed to create caps for buffer pool: {e}"))?;
    let size = u32::try_from(video_info.size()).map_err(|_| anyhow!("NV12 frame size overflow"))?;
    // 预分配 2 帧实现零缺页复用；max_buffers = 0 配合 DONTWAIT 确保永不在编码线程上死等缓冲池
    cfg.set_params(Some(&caps), size, 2, 0);
    pool.set_config(cfg)
        .map_err(|e| anyhow!("failed to configure GStreamer buffer pool: {e}"))?;
    pool.set_active(true)
        .map_err(|e| anyhow!("failed to activate GStreamer buffer pool: {e}"))?;
    Ok(pool)
}

fn pop_bus_error(pipeline: &gst::Pipeline) -> Option<String> {
    let bus = pipeline.bus()?;
    let mut err_msg = None;
    while let Some(msg) = bus.pop() {
        if let gst::MessageView::Error(e) = msg.view() {
            err_msg = Some(format!("{} ({:?})", e.error(), e.debug()));
        }
    }
    err_msg
}

enum Mode {
    Nvenc {
        active_kbps: u32,
        fps: u8,
        /// `vbv-buffer-size`（kbit）的滞回；`None`：驱动不支持自定义 VBV，不重设
        vbv: Option<Hysteresis>,
    },
    Vaapi {
        bitrate_mutable_playing: bool,
        /// 峰值码率用的 `target-percentage`（见 [`vaapi_cpb_kbits`]）
        target_percentage: u32,
        /// `bitrate`（kbps）的滞回
        rate: Hysteresis,
    },
}

pub struct LinuxHwEncoder {
    guard: PipelineGuard,
    src: gst_app::AppSrc,
    sink: gst_app::AppSink,
    enc: gst::Element,
    video_info: gst_video::VideoInfo,
    mode: Mode,
    info: EncoderInfo,
    frame_ns: u64,
    pts_idx: u64,
    /// `smoke_test()` 消耗了首帧后，保证调用方第一帧始终输出带完整参数集的关键帧
    need_initial_key: bool,
    uv_scratch: Vec<u8>,
}

impl LinuxHwEncoder {
    /// 按已缓存的探测结果创建硬件编码器；无硬件支持或分辨率超出静态模板范围时立刻失败，不重复探测。
    pub fn new(codec: Codec, w: u32, h: u32, fps: u8, kbps: u32) -> Result<Self> {
        validate_dimensions(w, h)?;
        let candidates = probe_cache().candidates(codec);
        if candidates.is_empty() {
            bail!("no Linux hardware encoder available for {codec:?}");
        }
        let mut last_err = anyhow!("no Linux hardware encoder accepted {codec:?} at {w}x{h}");
        let mut tried_any = false;
        for cand in candidates {
            if is_factory_broken(&cand.factory) || !factory_supports_size(&cand.factory, w, h) {
                continue;
            }
            tried_any = true;
            match Self::open_candidate(cand, w, h, fps, kbps) {
                Ok(enc) => return Ok(enc),
                Err(e) => {
                    debug!(
                        factory = %cand.factory,
                        ?codec,
                        w,
                        h,
                        "Linux hardware encoder open failed: {e:#}"
                    );
                    last_err = e;
                }
            }
        }
        if !tried_any {
            bail!("no Linux hardware encoder factory supports {codec:?} at {w}x{h}");
        }
        Err(last_err)
    }

    #[cfg(test)]
    pub(crate) fn new_vaapi(
        codec: Codec,
        w: u32,
        h: u32,
        fps: u8,
        kbps: u32,
        device_override: Option<&str>,
    ) -> Result<Self> {
        validate_dimensions(w, h)?;
        ensure_gst()?;
        let nodes = discover_vaapi_nodes(device_override);
        let candidates = discover_va_candidates(codec, &nodes);
        if candidates.is_empty() {
            bail!("no VA-API GStreamer encoder factory found for {codec:?}");
        }
        let mut last_err = anyhow!("no VA-API candidate succeeded for {codec:?}");
        for cand in &candidates {
            match Self::open_candidate(cand, w, h, fps, kbps) {
                Ok(enc) => return Ok(enc),
                Err(e) => last_err = e,
            }
        }
        Err(last_err)
    }

    #[cfg(test)]
    pub(crate) fn new_nvenc(codec: Codec, w: u32, h: u32, fps: u8, kbps: u32) -> Result<Self> {
        validate_dimensions(w, h)?;
        ensure_gst()?;
        let candidates = discover_nvenc_candidates(codec);
        if candidates.is_empty() {
            bail!("no NVENC GStreamer encoder factory found for {codec:?}");
        }
        let mut last_err = anyhow!("no NVENC candidate succeeded for {codec:?}");
        for cand in &candidates {
            match Self::open_candidate(cand, w, h, fps, kbps) {
                Ok(enc) => return Ok(enc),
                Err(e) => last_err = e,
            }
        }
        Err(last_err)
    }

    fn open_candidate(cand: &Candidate, w: u32, h: u32, fps: u8, kbps: u32) -> Result<Self> {
        let caps_list = output_caps_candidates(cand.codec);
        if caps_list.is_empty() {
            bail!("unsupported codec {:?}", cand.codec);
        }
        let mut last_err = anyhow!("failed to open {}", cand.factory);
        for out_caps in caps_list {
            match Self::open_with_caps(cand, w, h, fps, kbps, &out_caps) {
                Ok(enc) => return Ok(enc),
                Err(e) => {
                    debug!(
                        factory = %cand.factory,
                        caps = %out_caps,
                        "GStreamer encoder attempt failed: {e:#}"
                    );
                    last_err = e;
                }
            }
        }
        Err(last_err)
    }

    fn open_with_caps(
        cand: &Candidate,
        w: u32,
        h: u32,
        fps: u8,
        kbps: u32,
        out_caps: &gst::Caps,
    ) -> Result<Self> {
        let fps = fps.max(1);
        let kbps = kbps.max(100);
        let video_info = build_nv12_video_info(w, h, fps)?;
        let in_caps = video_info
            .to_caps()
            .map_err(|e| anyhow!("failed to build input caps: {e}"))?;

        let src = gst_app::AppSrc::builder()
            .caps(&in_caps)
            .format(gst::Format::Time)
            .is_live(true)
            .block(false)
            .max_buffers(2)
            .build();
        src.set_property("emit-signals", false);

        let enc = gst::ElementFactory::make(&cand.factory)
            .build()
            .with_context(|| format!("failed to instantiate GStreamer element {}", cand.factory))?;

        let mode = match cand.backend {
            Backend::Nvenc => {
                let vbv = configure_nvenc(&enc, cand.codec, fps, kbps);
                Mode::Nvenc {
                    active_kbps: kbps,
                    fps,
                    vbv: vbv.map(|kbits| Hysteresis::new(NVENC_VBV_RULE, kbits)),
                }
            }
            Backend::Vaapi => {
                let target_percentage = configure_vaapi(&enc, cand.codec, kbps)?;
                let bitrate_mutable_playing = is_mutable_playing(&enc, "bitrate");
                Mode::Vaapi {
                    bitrate_mutable_playing,
                    target_percentage,
                    rate: Hysteresis::new(VA_BITRATE_RULE, vaapi_bitrate_prop(kbps)),
                }
            }
        };

        let capsfilter = gst::ElementFactory::make("capsfilter")
            .property("caps", out_caps)
            .build()
            .context("failed to instantiate capsfilter")?;

        let sink = gst_app::AppSink::builder()
            .sync(false)
            .async_(false)
            .enable_last_sample(false)
            .qos(false)
            .drop(false)
            .max_buffers(4)
            .build();
        sink.set_property("emit-signals", false);

        let pipeline = gst::Pipeline::new();
        pipeline
            .add_many([src.upcast_ref(), &enc, &capsfilter, sink.upcast_ref()])
            .context("failed to add elements to GStreamer pipeline")?;
        gst::Element::link_many([src.upcast_ref(), &enc, &capsfilter, sink.upcast_ref()])
            .with_context(|| format!("failed to link pipeline for {}", cand.factory))?;

        let pool = create_buffer_pool(&video_info)?;
        let guard = PipelineGuard {
            pipeline: Some(pipeline),
            src: src.clone(),
            pool,
            factory: cand.factory.clone(),
        };

        guard
            .pipeline()
            .set_state(gst::State::Playing)
            .map_err(|e| {
                let detail = pop_bus_error(guard.pipeline()).unwrap_or_default();
                anyhow!(
                    "failed to start GStreamer pipeline {}: {e:?} {detail}",
                    cand.factory
                )
            })?;

        let mut encoder = Self {
            guard,
            src,
            sink,
            enc,
            video_info,
            mode,
            info: EncoderInfo {
                codec: cand.codec,
                name: cand.label.clone(),
                hardware: true,
                width: w,
                height: h,
                stream: 0,
            },
            frame_ns: 1_000_000_000 / u64::from(fps),
            pts_idx: 0,
            need_initial_key: true,
            uv_scratch: Vec::new(),
        };
        encoder
            .smoke_test()
            .with_context(|| format!("{} smoke test", cand.factory))?;
        Ok(encoder)
    }

    /// 冒烟测试：编码一帧全黑关键帧并校验输出带完整参数集 / Sequence Header。
    fn smoke_test(&mut self) -> Result<()> {
        let len = (self.info.width as usize)
            .checked_mul(self.info.height as usize)
            .and_then(|n| n.checked_mul(4))
            .ok_or_else(|| anyhow!("frame size overflow"))?;
        let black = vec![0u8; len];
        let frame = self
            .encode_frame(&black, false, true, FIRST_FRAME_TIMEOUT)?
            .ok_or_else(|| anyhow!("encoder produced no output for smoke test frame"))?;
        if frame.data.is_empty() || !frame.key {
            bail!(
                "encoder smoke test frame was not a valid keyframe with headers for {:?}",
                self.info.codec
            );
        }
        self.need_initial_key = true;
        Ok(())
    }

    /// 在 NVENC 上直接更新 `bitrate` / `max-bitrate`（保持 `vbv-buffer-size` 不变，无 IDR）；
    /// VBV 按新码率该有的大小只记进滞回，持续偏离时才在 [`VideoEncoder::encode`] 里重设。
    fn apply_nvenc_bitrate(&mut self, kbps: u32, now: Instant) {
        let Mode::Nvenc {
            active_kbps,
            fps,
            vbv,
        } = &mut self.mode
        else {
            return;
        };
        let kbps = kbps.max(100);
        if kbps == *active_kbps {
            return;
        }
        let max_kbps = kbps.saturating_mul(3) / 2;
        if kbps > *active_kbps {
            // 升码率时先升上限再升目标，避免短暂出现 bitrate > max-bitrate
            let _ = try_set_u32(&self.enc, "max-bitrate", max_kbps);
            let _ = try_set_u32(&self.enc, "bitrate", kbps);
        } else {
            let _ = try_set_u32(&self.enc, "bitrate", kbps);
            let _ = try_set_u32(&self.enc, "max-bitrate", max_kbps);
        }
        *active_kbps = kbps;
        if let Some(vbv) = vbv {
            vbv.set_target(nvenc_vbv_kbits(kbps, *fps), now);
        }
    }

    /// NVENC 的码率持续偏离 VBV 一倍以上（或者反正要出关键帧、偏离 1.5 倍以上）时按现在的码率重设 VBV。
    /// 编码器会在这一帧整个重新初始化，输出带参数集的 IDR（由码流判断，见 [`is_sync_keyframe_with_headers`]）。
    fn resize_nvenc_vbv(&mut self, force_key: bool, now: Instant) {
        let Mode::Nvenc { vbv: Some(vbv), .. } = &mut self.mode else {
            return;
        };
        let Some(kbits) = vbv.should_apply(force_key, now) else {
            return;
        };
        if try_set_u32(&self.enc, "vbv-buffer-size", kbits).is_some() {
            vbv.mark_applied(kbits);
            debug!(encoder = %self.info.name, kbits, "resized the NVENC VBV");
        } else {
            vbv.mark_failed(now);
        }
    }

    /// 在 VA-API 上应用新的码率，返回是否已因此重启 GOP（重启后下一帧必然是 IDR，无需再发 flush）。
    fn apply_vaapi_bitrate(&mut self, kbps: u32) -> Result<bool> {
        let Mode::Vaapi {
            bitrate_mutable_playing,
            target_percentage,
            ..
        } = self.mode
        else {
            return Ok(false);
        };
        let rate = vaapi_bitrate_prop(kbps);
        let cpb = vaapi_cpb_kbits(rate, target_percentage);
        if bitrate_mutable_playing {
            if try_set_u32(&self.enc, "bitrate", rate).is_none() {
                bail!("failed to set VA-API bitrate property");
            }
            // `cpb-size` 本身不触发重新配置，只记下来：上面改 `bitrate` 触发的那次重新配置一起生效
            let _ = try_set_u32(&self.enc, "cpb-size", cpb);
            // `vah264enc`/`vah265enc` 更改 bitrate 后会自动重启 GOP 并输出带参数集的 IDR
            Ok(true)
        } else {
            // GStreamer 1.24.2 `vaav1enc` 的 `bitrate` 不可在 PLAYING 状态修改：切到 READY 修改再恢复
            let pipeline = self.guard.pipeline();
            pipeline
                .set_state(gst::State::Ready)
                .map_err(|e| anyhow!("VA-API Ready transition failed: {e:?}"))?;
            let set_ok = try_set_u32(&self.enc, "bitrate", rate).is_some();
            let _ = try_set_u32(&self.enc, "cpb-size", cpb);
            pipeline.set_state(gst::State::Playing).map_err(|e| {
                let detail = pop_bus_error(pipeline).unwrap_or_default();
                anyhow!("VA-API Playing restore failed: {e:?} {detail}")
            })?;
            if !set_ok {
                bail!("failed to set VA-API bitrate in Ready state");
            }
            Ok(true)
        }
    }

    /// 请求强制关键帧：NVENC 走 `UpstreamForceKeyUnitEvent`；VA-API 走 `FlushStart` + `FlushStop(false)`
    /// 以规避 GStreamer 1.24.2 `vah264enc` 无 SPS 非 IDR 及 `vah265enc` 后续帧挂起问题。
    fn trigger_force_key(&self) -> Result<()> {
        match self.mode {
            Mode::Nvenc { .. } => {
                let ev = gst_video::UpstreamForceKeyUnitEvent::builder()
                    .all_headers(true)
                    .build();
                if !self.sink.send_event(ev) {
                    bail!("NVENC rejected UpstreamForceKeyUnitEvent");
                }
            }
            Mode::Vaapi { .. } => {
                if !self.src.send_event(gst::event::FlushStart::new()) {
                    bail!("VA-API appsrc rejected FlushStart");
                }
                if !self.src.send_event(gst::event::FlushStop::new(false)) {
                    bail!("VA-API appsrc rejected FlushStop");
                }
            }
        }
        Ok(())
    }

    fn acquire_nv12_buffer(&mut self, bgra: &[u8]) -> Result<gst::Buffer> {
        let params =
            gst::BufferPoolAcquireParams::with_flags(gst::BufferPoolAcquireFlags::DONTWAIT);
        let mut buf = self
            .guard
            .pool
            .acquire_buffer(Some(&params))
            .map_err(|e| anyhow!("failed to acquire NV12 buffer from pool: {e:?}"))?;
        {
            let buf_mut = buf
                .get_mut()
                .ok_or_else(|| anyhow!("acquired pool buffer is unexpectedly shared"))?;
            let mut map = buf_mut
                .map_writable()
                .map_err(|e| anyhow!("failed to map NV12 buffer writable: {e}"))?;
            write_bgra_to_nv12_slice(
                &self.video_info,
                map.as_mut_slice(),
                bgra,
                &mut self.uv_scratch,
            )?;
        }
        let pts = gst::ClockTime::from_nseconds(self.pts_idx.saturating_mul(self.frame_ns));
        let dur = gst::ClockTime::from_nseconds(self.frame_ns);
        self.pts_idx = self.pts_idx.saturating_add(1);
        {
            let buf_mut = buf.get_mut().unwrap();
            buf_mut.set_pts(pts);
            buf_mut.set_duration(dur);
        }
        Ok(buf)
    }

    fn encode_frame(
        &mut self,
        bgra: &[u8],
        send_force_key: bool,
        require_key: bool,
        timeout: Duration,
    ) -> Result<Option<EncodedFrame>> {
        if send_force_key {
            self.trigger_force_key()?;
        }
        let buf = self.acquire_nv12_buffer(bgra)?;
        let pushed_pts = buf.pts();
        self.src.push_buffer(buf).map_err(|e| {
            let detail = pop_bus_error(self.guard.pipeline()).unwrap_or_default();
            anyhow!("appsrc push_buffer failed: {e:?} {detail}")
        })?;

        let sample = self
            .sink
            .try_pull_sample(gst::ClockTime::from_nseconds(timeout.as_nanos() as u64))
            .ok_or_else(|| {
                let detail = pop_bus_error(self.guard.pipeline())
                    .unwrap_or_else(|| "timed out waiting for encoded sample".into());
                anyhow!("hardware encoder produced no output: {detail}")
            })?;

        let out_buf = sample
            .buffer()
            .ok_or_else(|| anyhow!("appsink sample missing buffer"))?;
        if let (Some(expected), Some(got)) = (pushed_pts, out_buf.pts())
            && expected != got
        {
            debug!(
                factory = %self.guard.factory,
                expected_ns = expected.nseconds(),
                got_ns = got.nseconds(),
                "encoded sample PTS differed from pushed PTS"
            );
        }
        let map = out_buf
            .map_readable()
            .map_err(|e| anyhow!("failed to map encoded output buffer: {e}"))?;
        let mut combined = map.as_slice().to_vec();
        drop(map);

        // 排空同帧可能产生的多余片段，保持严格一进一出
        while let Some(extra) = self.sink.try_pull_sample(gst::ClockTime::ZERO) {
            if let Some(eb) = extra.buffer()
                && let Ok(emap) = eb.map_readable()
            {
                combined.extend_from_slice(emap.as_slice());
            }
        }
        if let Some(bus_err) = pop_bus_error(self.guard.pipeline()) {
            bail!("GStreamer bus error: {bus_err}");
        }
        if combined.is_empty() {
            bail!("hardware encoder produced an empty frame");
        }
        let data = if self.info.codec == Codec::AV1 {
            ensure_av1_temporal_delimiter(combined)
        } else {
            combined
        };
        let key = is_sync_keyframe_with_headers(self.info.codec, &data);
        if require_key && !key {
            self.need_initial_key = true;
            bail!(
                "forced keyframe on {} did not contain sync frame and in-band headers",
                self.guard.factory
            );
        }
        Ok(Some(EncodedFrame {
            data,
            key,
            ltr: None,
        }))
    }
}

impl VideoEncoder for LinuxHwEncoder {
    fn info(&self) -> &EncoderInfo {
        &self.info
    }

    fn set_bitrate(&mut self, kbps: u32) {
        let now = Instant::now();
        match &mut self.mode {
            Mode::Nvenc { .. } => self.apply_nvenc_bitrate(kbps, now),
            Mode::Vaapi { rate, .. } => rate.set_target(vaapi_bitrate_prop(kbps), now),
        }
    }

    fn encode(&mut self, bgra: &[u8], mut force_key: bool) -> Result<Option<EncodedFrame>> {
        if self.need_initial_key {
            force_key = true;
            self.need_initial_key = false;
        }

        let now = Instant::now();
        self.resize_nvenc_vbv(force_key, now);
        let mut gop_restarted_by_bitrate = false;
        let va_apply = match &self.mode {
            Mode::Vaapi { rate, .. } => rate.should_apply(force_key, now),
            Mode::Nvenc { .. } => None,
        };
        if let Some(target_kbps) = va_apply {
            match self.apply_vaapi_bitrate(target_kbps) {
                Ok(restarted) => {
                    gop_restarted_by_bitrate = restarted;
                    if let Mode::Vaapi { rate, .. } = &mut self.mode {
                        rate.mark_applied(target_kbps);
                    }
                    debug!(
                        encoder = %self.info.name,
                        kbps = target_kbps,
                        "applied VA-API bitrate update"
                    );
                }
                Err(e) => {
                    warn!(
                        encoder = %self.info.name,
                        kbps = target_kbps,
                        "VA-API bitrate update failed, backing off retry: {e:#}"
                    );
                    if let Mode::Vaapi { rate, .. } = &mut self.mode {
                        rate.mark_failed(now);
                    }
                }
            }
        }

        // 若 VA-API 刚刚因调码率重启了 GOP，则跳过重复 flush，但仍保留 `require_key = force_key` 的输出校验
        let send_force_key = force_key && !gop_restarted_by_bitrate;
        self.encode_frame(bgra, send_force_key, force_key, STEADY_FRAME_TIMEOUT)
    }
}

#[cfg(test)]
mod tests;
