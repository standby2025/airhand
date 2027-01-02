use airhand_proto::media::VideoHeader;
use std::sync::Arc;

type DecodeFrame = Arc<dyn Fn(&VideoHeader, &[u8], &mut Vec<u8>) + Send + Sync>;

/// 编码器测试用的 RIV 无损层参考解码器。关键帧保留原会话头。
pub(super) fn riv_decoder() -> DecodeFrame {
    use riv_hybrid::{CanvasDecoder, HEADER, Session, Size};
    use std::io::ErrorKind;
    let decoder = std::sync::Mutex::new(None::<CanvasDecoder>);
    Arc::new(move |header, packet, out| {
        let (w, h) = (usize::from(header.width), usize::from(header.height));
        if w > 3840 || w * h > 3840 * 2160 {
            return;
        }
        let start = out.len();
        let result = Size::new(w, h).and_then(|size| {
            let mut decoder = decoder.lock().unwrap();
            if header.key {
                let prefix = packet.get(..HEADER).ok_or(ErrorKind::UnexpectedEof)?;
                let mut next = CanvasDecoder::new(Session::parse(prefix)?.video());
                out.extend_from_slice(prefix);
                next.decode_into(true, size, packet, out)?;
                *decoder = Some(next);
                Ok(())
            } else {
                decoder
                    .as_mut()
                    .ok_or(ErrorKind::InvalidData)?
                    .decode_into(false, size, packet, out)
            }
        });
        if let Err(err) = result {
            out.truncate(start);
            tracing::debug!(?err, "rejected RIV packet");
        }
    })
}
