//! Both the H.264 MFT output and MF_MT_MPEG_SEQUENCE_HEADER are Annex B.
//! An encoder can put the parameter sets inline, in the media type, or both.
use crate::capture::MAX_ACCESS_UNIT;
use anyhow::{Context, Result, ensure};

const START: &[u8] = &[0, 0, 0, 1];

#[derive(Default)]
pub(super) struct Headers {
    sps: Vec<u8>,
    pps: Vec<u8>,
}

/// Every outgoing IDR begins with its SPS. Delta frames require no scan.
pub(crate) fn sps_level(data: &[u8]) -> Option<u8> {
    let nal = data.strip_prefix(START)?;
    (nal.len() >= 4 && nal[0] & 31 == 7).then(|| nal[3])
}

fn units<'a>(mut data: &'a [u8], mut visit: impl FnMut(u8, &'a [u8]) -> Result<()>) -> Result<()> {
    let first = data.iter().position(|b| *b != 0).context("missing H.264 start code")?;
    ensure!(
        first >= 2 && data[first] == 1,
        "expected Annex B from the H.264 encoder"
    );
    data = &data[first + 1..];
    loop {
        let next = data.windows(3).position(|prefix| prefix == [0, 0, 1]);
        let nal = &data[..next.unwrap_or(data.len())];
        // A four-byte start code contributes a leading zero before 00 00 01.
        let end = nal
            .iter()
            .rposition(|byte| *byte != 0)
            .context("empty H.264 NAL unit")?;
        let kind = nal[0] & 31;
        ensure!(
            end > 0 && nal[0] & 0x80 == 0 && (1..=23).contains(&kind),
            "invalid H.264 NAL unit"
        );
        visit(kind, &nal[..=end])?;
        let Some(offset) = next else { return Ok(()) };
        data = &data[offset + 3..];
    }
}

impl Headers {
    fn remember(&mut self, kind: u8, nal: &[u8]) -> Result<()> {
        ensure!(nal.len() <= 65536, "oversized H.264 parameter set");
        if kind == 7 {
            ensure!(nal.len() >= 5, "truncated H.264 SPS");
            // Match the VideoToolbox sender's RFC 6184 constrained-baseline check.
            ensure!(
                nal[1] == 66 && (nal[2] & 0x4f) == 0x40 && (1..=52).contains(&nal[3]),
                "unexpected H.264 profile={}, constraints={}, level={}",
                nal[1],
                nal[2],
                nal[3]
            );
            if self.sps != nal {
                tracing::info!(
                    profile = nal[1],
                    constraints = nal[2],
                    level = nal[3],
                    "verified H.264 encoder output"
                );
                self.sps = nal.to_vec();
            }
        } else if kind == 8 {
            self.pps = nal.to_vec();
        }
        Ok(())
    }

    pub(super) fn sequence_header(&mut self, data: &[u8]) -> Result<()> {
        units(data, |kind, nal| self.remember(kind, nal))
    }

    pub(super) fn access_unit(&mut self, data: &[u8], require_idr: bool) -> Result<Vec<u8>> {
        ensure!(data.len() <= MAX_ACCESS_UNIT, "oversized H.264 output sample");
        let mut slices = Vec::new();
        let mut picture = None;
        units(data, |kind, nal| {
            match kind {
                7 | 8 => self.remember(kind, nal)?,
                // Each sample is already one access unit. Its delimiter must
                // not precede the SPS the RTP receiver uses to start a chain.
                9 => ensure!(picture.is_none(), "multiple pictures in one H.264 sample"),
                _ => {
                    if (1..=5).contains(&kind) {
                        ensure!(
                            picture.is_none_or(|was_idr| was_idr == (kind == 5)),
                            "mixed H.264 slices"
                        );
                        picture = Some(kind == 5);
                    }
                    slices.push(nal);
                }
            }
            Ok(())
        })?;
        let idr = picture.context("H.264 sample contains no picture")?;
        ensure!(!require_idr || idr, "H.264 encoder did not produce the requested IDR");
        let mut out = Vec::with_capacity(data.len() + 64);
        if idr {
            ensure!(!self.sps.is_empty() && !self.pps.is_empty(), "IDR missing SPS or PPS");
            for nal in [&self.sps, &self.pps] {
                out.extend_from_slice(START);
                out.extend_from_slice(nal);
            }
        }
        for nal in slices {
            ensure!(
                out.len() + START.len() + nal.len() <= MAX_ACCESS_UNIT,
                "oversized H.264 access unit"
            );
            out.extend_from_slice(START);
            out.extend_from_slice(nal);
        }
        Ok(out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const PARAMS: &[u8] = &[0, 0, 0, 1, 0x67, 66, 192, 31, 0x80, 0, 0, 0, 1, 0x68, 0xab];
    const IDR: &[u8] = &[0, 0, 1, 0x65, 0x80];
    const DELTA: &[u8] = &[0, 0, 1, 0x41, 0xff];

    #[test]
    fn parameter_sets_survive_repeated_keyframe_requests_and_never_duplicate() {
        let mut headers = Headers::default();
        headers.sequence_header(PARAMS).unwrap();
        let expected = [PARAMS, START, &[0x65, 0x80]].concat();
        let inline = [&[0, 0, 1, 9, 0x10][..], PARAMS, IDR].concat();
        assert_eq!(headers.access_unit(&inline, true).unwrap(), expected);
        assert_eq!(sps_level(&expected), Some(31));
        let delta = headers.access_unit(DELTA, false).unwrap();
        assert_eq!(delta, [0, 0, 0, 1, 0x41, 0xff]);
        assert_eq!(sps_level(&delta), None);
        assert_eq!(headers.access_unit(IDR, true).unwrap(), expected);
    }

    #[test]
    fn all_slices_and_escaped_bytes_of_a_single_picture_survive() {
        let mut headers = Headers::default();
        let sample = [PARAMS, IDR, &[0, 0, 1, 0x65, 0, 0, 3, 1, 7]].concat();
        let expected = [PARAMS, START, &[0x65, 0x80], START, &[0x65, 0, 0, 3, 1, 7]].concat();
        assert_eq!(headers.access_unit(&sample, true).unwrap(), expected);
    }

    #[test]
    fn headers_and_actual_output_must_both_obey_the_negotiated_profile() {
        for (index, value) in [(5, 100), (6, 128), (6, 193), (7, 53)] {
            let mut wrong = PARAMS.to_vec();
            wrong[index] = value;
            let mut headers = Headers::default();
            assert!(headers.sequence_header(&wrong).is_err());
            headers.sequence_header(PARAMS).unwrap();
            assert!(headers.access_unit(&[wrong.as_slice(), IDR].concat(), true).is_err());
        }
        for bad in [
            IDR,
            DELTA,
            PARAMS,
            &[0, 0, 1, 0x65],
            &[0, 0, 0, 1],
            &[0, 0, 0, 2, 0x65, 1],
        ] {
            assert!(Headers::default().access_unit(bad, true).is_err());
        }
    }
}
