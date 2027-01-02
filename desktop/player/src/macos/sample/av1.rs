//! Airhand's AV1 Main stream uses the low-overhead OBU format. CoreMedia
//! expects the sequence header both in av1C and in the keyframe sample.

use super::Sample;

pub(super) fn parse(sample: &mut Sample, mut data: &[u8], size: (u32, u32)) -> Option<()> {
    while !data.is_empty() {
        let header = data[0];
        if header & 0x81 != 0 {
            return None;
        }
        let mut pos = 1;
        if header & 4 != 0 {
            if data.get(pos)? & 7 != 0 {
                return None;
            }
            pos += 1;
        }
        let end = if header & 2 == 0 {
            data.len() // Last OBU ends at the packet boundary.
        } else {
            let mut len = 0u64;
            for shift in (0..56).step_by(7) {
                let byte = *data.get(pos)?;
                pos += 1;
                len |= u64::from(byte & 127) << shift;
                if byte & 128 == 0 {
                    break;
                }
                if shift == 49 {
                    return None;
                }
            }
            pos.checked_add(usize::try_from(len).ok()?)?
        };
        let obu = data.get(..end)?;
        let payload = obu.get(pos..)?;
        data = &data[end..];
        match (header >> 3) & 15 {
            1 => {
                if obu.len() > u16::MAX as usize || !sample.parameters[0].is_empty() {
                    return None;
                }
                sample.parameters[0].extend_from_slice(&config(payload, size)?);
                sample.parameters[0].extend_from_slice(obu);
            }
            2 if payload.is_empty() => continue, // Strip temporal delimiters.
            2 => return None,
            3 | 6 if !payload.is_empty() => sample.has_picture = true, // FRAME_HEADER or FRAME
            3 | 6 => return None,
            _ => (),
        }
        sample.bytes.extend_from_slice(obu);
    }
    (sample.has_picture || !sample.parameters[0].is_empty()).then_some(())
}

// AV1 sequence_header_obu, through color_config. Unlike SPS-derived formats,
// CMVideoFormatDescriptionCreate takes our dimensions verbatim, so check the
// actual coded bounds before giving a network-provided sequence to VT.
fn config(data: &[u8], (width, height): (u32, u32)) -> Option<[u8; 4]> {
    let mut pos = 0;
    let mut bits = |n: u32| -> Option<u32> {
        let mut value = 0;
        for _ in 0..n {
            let b = *data.get(pos / 8)?;
            value = (value << 1) | u32::from((b >> (7 - pos % 8)) & 1);
            pos += 1;
        }
        Some(value)
    };
    if bits(3)? != 0 {
        return None; // Main profile only
    }
    bits(1)?; // still_picture
    let reduced = bits(1)? != 0;
    let mut level = 0;
    let mut tier = 0;
    if reduced {
        level = bits(5)?;
    } else {
        let mut delay_bits = 0;
        if bits(1)? != 0 {
            bits(32)?; // num_units_in_display_tick
            bits(32)?; // time_scale
            if bits(1)? != 0 {
                let mut zeros = 0; // uvlc(num_ticks_per_picture_minus_1)
                while zeros < 32 && bits(1)? == 0 {
                    zeros += 1;
                }
                if zeros < 32 {
                    bits(zeros)?;
                }
            }
            if bits(1)? != 0 {
                delay_bits = bits(5)? + 1;
                bits(32)?;
                bits(10)?;
            }
        }
        let initial_delay = bits(1)? != 0;
        for i in 0..=bits(5)? {
            bits(12)?; // operating_point_idc
            let l = bits(5)?;
            let t = if l > 7 { bits(1)? } else { 0 };
            if i == 0 {
                (level, tier) = (l, t);
            }
            if delay_bits != 0 && bits(1)? != 0 {
                bits(delay_bits)?;
                bits(delay_bits)?;
                bits(1)?;
            }
            if initial_delay && bits(1)? != 0 {
                bits(4)?;
            }
        }
    }
    let w_bits = bits(4)? + 1;
    let h_bits = bits(4)? + 1;
    if !(width..=width + 64).contains(&(bits(w_bits)? + 1))
        || !(height..=height + 64).contains(&(bits(h_bits)? + 1))
    {
        return None;
    }
    if !reduced && bits(1)? != 0 {
        bits(7)?; // frame IDs
    }
    bits(3)?; // superblock size, filter_intra, intra_edge_filter
    if !reduced {
        bits(4)?; // inter prediction tools
        let order_hint = bits(1)? != 0;
        if order_hint {
            bits(2)?;
        }
        let screen_tools = bits(1)? != 0 || bits(1)? != 0;
        if screen_tools && bits(1)? == 0 {
            bits(1)?; // force_integer_mv
        }
        if order_hint {
            bits(3)?;
        }
    }
    bits(3)?; // superres, cdef, restoration
    if bits(2)? != 0 {
        return None; // high_bitdepth or mono_chrome
    }
    if bits(1)? != 0 && bits(24)? == 0x010d00 {
        return None; // identity RGB, not 4:2:0
    }
    bits(1)?; // color_range
    let chroma_position = bits(2)? as u8;
    bits(2)?; // separate_uv_delta_q, film_grain_params_present
    Some([
        0x81,
        level as u8,
        (tier as u8) << 7 | 0x0c | chroma_position,
        0,
    ])
}

#[cfg(test)]
mod tests {
    use super::*;

    // libaom, 64x64, 8-bit 4:2:0. OBU_TEMPORAL_DELIMITER + OBU_SEQUENCE_HEADER.
    const HEADER: &[u8] = &[
        0x12, 0, 0x0a, 10, 0, 0, 0, 2, 0xaf, 0xff, 0x9b, 0x5f, 0x20, 8,
    ];

    #[test]
    fn sequence_header_builds_av1c_and_stays_in_sample() {
        let mut s = Sample::default();
        parse(&mut s, HEADER, (64, 64)).unwrap();
        assert!(!s.has_picture);
        assert_eq!(&s.parameters[0][..4], &[0x81, 0, 0x0c, 0]);
        assert_eq!(&s.parameters[0][4..], &HEADER[2..]);
        let frame = [0x36, 0, 0x82, 0, 7, 7]; // extension + two-byte LEB128
        let key = [HEADER, &frame].concat();
        let mut s = Sample::default();
        parse(&mut s, &key, (64, 64)).unwrap();
        assert_eq!(s.bytes, &key[2..]);
        assert!(s.has_picture);
    }

    #[test]
    fn invalid_obus_and_coded_size_mismatches_fail_closed() {
        for data in [
            &[][..],
            &[0x0a, 8, 1],
            &[0x0a, 1, 0],
            &[0x32, 0x80],
            &[0x32, 0xff, 0xff, 0xff, 0x7f],
            &[0x32, 128, 128, 128, 128, 128, 128, 128, 128, 0],
            &[0x36],
            &[0x12, 0],
        ] {
            assert!(parse(&mut Sample::default(), data, (64, 64)).is_none());
        }
        assert!(parse(&mut Sample::default(), HEADER, (65, 64)).is_none());
        let mut high = HEADER.to_vec();
        high[4] |= 0x20;
        assert!(parse(&mut Sample::default(), &high, (64, 64)).is_none());
    }
}
