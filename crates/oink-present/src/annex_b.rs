//! VideoToolbox takes the format's parameter sets separately from each sample.

#[derive(Debug)]
pub(super) struct AccessUnit<'a> {
    pub(super) sps: Option<&'a [u8]>,
    pub(super) pps: Option<&'a [u8]>,
    pub(super) sample: Vec<u8>,
}

/// Replace Annex B start codes with four-byte big-endian lengths. Keep the
/// NAL headers and emulation prevention bytes intact, including in SPS/PPS.
pub(super) fn convert(data: &[u8]) -> Option<AccessUnit<'_>> {
    let first = data.iter().position(|&byte| byte != 0)?;
    if first < 2 || data[first] != 1 {
        return None;
    }
    let mut rest = &data[first + 1..];
    let mut unit = AccessUnit {
        sps: None,
        pps: None,
        sample: Vec::with_capacity(data.len()),
    };
    let mut has_slice = false;
    loop {
        // A four-byte start code has one extra zero before its 00 00 01.
        // Discard that byte along with any Annex B padding after the NAL.
        let next = rest.windows(3).position(|bytes| bytes == [0, 0, 1]);
        let nal = &rest[..next.unwrap_or(rest.len())];
        let nal = &nal[..=nal.iter().rposition(|&byte| byte != 0)?];
        if nal.len() < 2 || nal[0] & 0x80 != 0 {
            return None;
        }
        match nal[0] & 0x1f {
            0 | 24.. => return None,
            // A sequence parameter set starts with profile, flags and level
            // before its first variable-length field.
            7 if nal.len() < 5 => return None,
            7 => unit.sps = Some(nal),
            8 => unit.pps = Some(nal),
            kind => {
                has_slice |= matches!(kind, 1..=5);
                let length = u32::try_from(nal.len()).ok()?;
                unit.sample.extend_from_slice(&length.to_be_bytes());
                unit.sample.extend_from_slice(nal);
            }
        }
        let Some(index) = next else { break };
        rest = &rest[index + 3..];
    }
    has_slice.then_some(unit)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_fixture_keeps_each_picture_and_separates_the_keyframes_parameter_sets() {
        let fixture = include_bytes!("../../oink-video/tests/fixtures/extended-display-640x360.h264");
        let mut starts: Vec<_> = fixture
            .windows(5)
            .enumerate()
            .filter_map(|(i, bytes)| (bytes == [0, 0, 0, 1, 9]).then_some(i))
            .collect();
        assert_eq!(starts.len(), 60);
        starts.push(fixture.len());
        for (i, pair) in starts.windows(2).enumerate() {
            let frame = &fixture[pair[0]..pair[1]];
            let unit = convert(frame).unwrap();
            let mut sample = unit.sample.as_slice();
            let mut remaining = frame;
            // The fixture has an access unit delimiter, then (on the first
            // frame only) SPS, PPS and SEI, then a single slice.
            let kinds: &[u8] = if i == 0 { &[9, 7, 8, 6, 5] } else { &[9, 1] };
            for &kind in kinds {
                let nal = match kind {
                    7 => unit.sps.unwrap(),
                    8 => unit.pps.unwrap(),
                    _ => {
                        let (length, rest) = sample.split_at(4);
                        let length = u32::from_be_bytes(length.try_into().unwrap()) as usize;
                        let (nal, rest) = rest.split_at(length);
                        sample = rest;
                        nal
                    }
                };
                assert_eq!(nal[0] & 0x1f, kind);
                remaining = remaining
                    .strip_prefix(&[0, 0, 0, 1])
                    .unwrap()
                    .strip_prefix(nal)
                    .unwrap();
            }
            assert!(remaining.is_empty() && sample.is_empty());
            assert_eq!(unit.sps.is_some(), i == 0);
            assert_eq!(unit.pps.is_some(), i == 0);
        }
    }

    #[test]
    fn mixed_start_codes_padding_and_escaped_bytes_between_slices() {
        let data = [
            0, 0, 0, 0, 1, 0x41, 0, 0, 3, 1, 0, 0, 1, 0x41, 2, 0, 0, 0, 1, 0x41, 3, 0, 0,
        ];
        let unit = convert(&data).unwrap();
        assert_eq!(
            unit.sample,
            [0, 0, 0, 5, 0x41, 0, 0, 3, 1, 0, 0, 0, 2, 0x41, 2, 0, 0, 0, 2, 0x41, 3]
        );
    }

    #[test]
    fn rejects_missing_slices_damaged_headers_and_empty_units() {
        for data in [
            &[][..],
            &[0, 0, 0],
            &[0, 1, 0x41, 1],
            &[2, 0, 0, 1, 0x41, 1],
            &[0, 0, 1, 0x09, 0xf0, 0, 0, 1, 0x06, 1],
            &[0, 0, 1, 0x65],
            &[0, 0, 1, 0xc1, 1],
            &[0, 0, 1, 0x67, 0x42, 0xc0, 0x1f, 0, 0, 1, 0x65, 1],
            &[0, 0, 1, 0x41, 1, 0, 0, 1],
            &[0, 0, 1, 0, 0, 1, 0x41, 1],
            &[0, 0, 1, 0x41, 1, 0, 0, 1, 0x7c, 1],
        ] {
            assert!(convert(data).is_none(), "{data:?}");
        }
    }
}
