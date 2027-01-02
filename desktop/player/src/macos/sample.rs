//! Airhand access units -> CoreMedia samples. Only compressed bytes are copied.

mod av1;

use airhand_proto::session::Codec;

#[derive(Default)]
pub(super) struct Sample {
    // H.264 SPS/PPS, HEVC VPS/SPS/PPS, or an AV1CodecConfigurationRecord.
    pub parameters: [Vec<u8>; 3],
    pub bytes: Vec<u8>,
    pub has_picture: bool,
}

pub(super) fn parse(codec: Codec, data: &[u8], size: (u32, u32)) -> Option<Sample> {
    let mut sample = Sample {
        bytes: Vec::with_capacity(data.len()),
        ..Default::default()
    };
    let hevc = match codec {
        Codec::H264 => false,
        Codec::H265 => true,
        Codec::AV1 => {
            av1::parse(&mut sample, data, size)?;
            return Some(sample);
        }
        _ => return None,
    };
    let mut start = None;
    for i in 2..data.len() {
        if data[i] == 1 && data[i - 2..i] == [0, 0] {
            if let Some(s) = start {
                sample.nal(&data[s..i - 2], hevc)?;
            } else if data[..i - 2].iter().any(|&b| b != 0) {
                return None;
            }
            start = Some(i + 1);
        }
    }
    sample.nal(&data[start?..], hevc)?;
    Some(sample)
}

impl Sample {
    fn nal(&mut self, mut bytes: &[u8], hevc: bool) -> Option<()> {
        // Strip trailing_zero_8bits and the optional zero_byte of the next start code.
        while bytes.last() == Some(&0) {
            bytes = &bytes[..bytes.len() - 1];
        }
        let header = *bytes.first()?;
        if header & 0x80 != 0 {
            return None;
        }
        let (kind, first_set, delimiter) = if hevc {
            if bytes.get(1)? & 7 == 0 {
                return None; // nuh_temporal_id_plus1
            }
            ((header >> 1) & 63, 32, 35)
        } else {
            if header & 31 == 0 {
                return None;
            }
            (header & 31, 7, 9)
        };
        if (first_set..delimiter).contains(&kind) {
            // Airhand sends a single set of each kind, in any order.
            let slot = &mut self.parameters[(kind - first_set) as usize];
            if bytes.len() > u16::MAX as usize || (!slot.is_empty() && slot != bytes) {
                return None;
            }
            if slot.is_empty() {
                slot.extend_from_slice(bytes);
            }
        } else if kind != delimiter {
            self.has_picture |= if hevc { kind <= 31 } else { kind <= 5 };
            let len = u32::try_from(bytes.len()).ok()?;
            self.bytes.extend_from_slice(&len.to_be_bytes());
            self.bytes.extend_from_slice(bytes);
        }
        Some(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mixed_start_codes_and_embedded_escape_bytes() {
        let input = [
            0, 0, 0, 1, 9, 1, 0, 0, 1, 0x68, 2, 0, 0, 0, 1, 0x67, 3, 0, 0, 1, 6, 4, 0, 0, 1, 0x65,
            0, 0, 3, 1, 0, 0,
        ];
        let s = parse(Codec::H264, &input, (64, 64)).unwrap();
        assert_eq!(s.parameters, [vec![0x67, 3], vec![0x68, 2], vec![]]);
        assert_eq!(s.bytes, [0, 0, 0, 2, 6, 4, 0, 0, 0, 5, 0x65, 0, 0, 3, 1]);
        assert!(s.has_picture);
    }

    #[test]
    fn hevc_orders_parameter_sets_and_keeps_vcl_and_sei() {
        let input = [
            0, 0, 1, 68, 1, 0, 0, 0, 1, 64, 1, 0, 0, 1, 66, 1, 0, 0, 1, 70, 1, 0, 0, 1, 78, 1, 0,
            0, 0, 1, 38, 1, 0, 0, 3, 1,
        ];
        let s = parse(Codec::H265, &input, (64, 64)).unwrap();
        assert_eq!(s.parameters, [vec![64, 1], vec![66, 1], vec![68, 1]]);
        assert_eq!(s.bytes, [0, 0, 0, 2, 78, 1, 0, 0, 0, 6, 38, 1, 0, 0, 3, 1]);
        assert!(s.has_picture);
        let delta = parse(Codec::H265, &[0, 0, 1, 0, 1, 2], (64, 64)).unwrap();
        assert!(delta.has_picture);
    }

    #[test]
    fn parameters_and_picture_can_arrive_separately() {
        let headers = parse(Codec::H264, &[0, 0, 1, 0x67, 1, 0, 0, 1, 0x68, 2], (64, 64)).unwrap();
        assert!(!headers.has_picture);
        let delta = parse(Codec::H264, &[0, 0, 1, 0x41, 1], (64, 64)).unwrap();
        assert!(delta.parameters.iter().all(Vec::is_empty));
        assert!(delta.has_picture);
    }

    #[test]
    fn rejects_malformed_access_units() {
        for input in [
            &[][..],
            &[0, 0, 1],
            &[0, 0, 1, 0x80],
            &[1, 0, 0, 1, 0x65],
            &[0, 0, 1, 0, 0, 1, 0x65],
            &[0, 0, 1, 0x67, 1, 0, 0, 1, 0x67, 2],
        ] {
            assert!(parse(Codec::H264, input, (64, 64)).is_none());
        }
        assert!(parse(Codec::H265, &[0, 0, 1, 64], (64, 64)).is_none());
        assert!(parse(Codec::H265, &[0, 0, 1, 66, 8], (64, 64)).is_none());
        assert!(parse(Codec::AV1High, &[0x32, 1, 1], (64, 64)).is_none());
    }
}
