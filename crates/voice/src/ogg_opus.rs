//! Decode a whole Ogg Opus file to 48 kHz PCM: Discord serves many soundboard
//! sounds this way, and rodio's decoders have no Opus. Ogg pages are parsed
//! here (no checksum check: the file comes over TLS from Discord's CDN) and
//! the packets go through the same libopus the calls use.

use opus2::{Channels, Decoder};

/// Longest sound RustCord decodes (Discord caps soundboard sounds at 5.2 s).
const MAX_SECONDS: usize = 30;

/// `(channels, interleaved 48 kHz f32 samples)`, or None if this isn't an
/// Ogg Opus file RustCord can play (one or two channels).
pub fn decode_ogg_opus(bytes: &[u8]) -> Option<(u16, Vec<f32>)> {
    let packets = ogg_packets(bytes)?;
    let mut it = packets.into_iter();
    let head = it.next()?;
    if head.len() < 19 || &head[..8] != b"OpusHead" {
        return None;
    }
    let channels = head[9];
    let pre_skip = u16::from_le_bytes([head[10], head[11]]) as usize;
    let gain_db = i16::from_le_bytes([head[16], head[17]]) as f32 / 256.0;
    let (layout, n) = match channels {
        1 => (Channels::Mono, 1usize),
        2 => (Channels::Stereo, 2usize),
        _ => return None,
    };
    // OpusTags.
    let tags = it.next()?;
    if !tags.starts_with(b"OpusTags") {
        return None;
    }
    let mut decoder = Decoder::new(48_000, layout).ok()?;
    let mut out = Vec::new();
    let mut buf = vec![0f32; 5760 * n];
    for packet in it {
        if packet.is_empty() {
            continue;
        }
        let frames = decoder.decode_float(&packet, &mut buf, false).ok()?;
        out.extend_from_slice(&buf[..frames * n]);
        if out.len() > MAX_SECONDS * 48_000 * n {
            break;
        }
    }
    let skip = (pre_skip * n).min(out.len());
    out.drain(..skip);
    if gain_db != 0.0 {
        let g = 10f32.powf(gain_db / 20.0);
        out.iter_mut().for_each(|s| *s *= g);
    }
    Some((channels as u16, out))
}

/// The packets of the first logical stream in an Ogg file.
fn ogg_packets(bytes: &[u8]) -> Option<Vec<Vec<u8>>> {
    let mut packets = Vec::new();
    let mut current = Vec::new();
    let mut pos = 0usize;
    let mut serial: Option<u32> = None;
    while pos + 27 <= bytes.len() {
        if &bytes[pos..pos + 4] != b"OggS" {
            return if packets.is_empty() { None } else { Some(packets) };
        }
        let page_serial = u32::from_le_bytes(bytes[pos + 14..pos + 18].try_into().ok()?);
        let segments = bytes[pos + 26] as usize;
        let table = pos + 27;
        let mut data = table + segments;
        if data > bytes.len() {
            break;
        }
        let ours = *serial.get_or_insert(page_serial) == page_serial;
        for i in 0..segments {
            let len = bytes[table + i] as usize;
            let end = (data + len).min(bytes.len());
            if ours {
                current.extend_from_slice(&bytes[data..end]);
                if len < 255 {
                    packets.push(std::mem::take(&mut current));
                }
            }
            data = end;
        }
        pos = data;
    }
    (!packets.is_empty()).then_some(packets)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// One Ogg page holding `packets` (each under 255 bytes).
    fn page(serial: u32, seq: u32, packets: &[&[u8]]) -> Vec<u8> {
        let mut p = b"OggS".to_vec();
        p.push(0);
        p.push(if seq == 0 { 2 } else { 0 });
        p.extend_from_slice(&0u64.to_le_bytes());
        p.extend_from_slice(&serial.to_le_bytes());
        p.extend_from_slice(&seq.to_le_bytes());
        p.extend_from_slice(&0u32.to_le_bytes());
        p.push(packets.len() as u8);
        for pk in packets {
            p.push(pk.len() as u8);
        }
        for pk in packets {
            p.extend_from_slice(pk);
        }
        p
    }

    #[test]
    fn decodes_an_encoded_ogg_opus_stream() {
        // 100 ms of a 440 Hz tone, encoded with the same libopus.
        let mut enc = opus2::Encoder::new(48_000, Channels::Mono, opus2::Application::Audio).unwrap();
        let mut head = b"OpusHead".to_vec();
        head.extend_from_slice(&[1, 1]);
        head.extend_from_slice(&312u16.to_le_bytes());
        head.extend_from_slice(&48_000u32.to_le_bytes());
        head.extend_from_slice(&0i16.to_le_bytes());
        head.push(0);
        let mut file = page(7, 0, &[&head]);
        file.extend(page(7, 1, &[b"OpusTags\0\0\0\0\0\0\0\0"]));
        let mut seq = 2;
        for f in 0..5 {
            let pcm: Vec<f32> = (0..960).map(|i| ((f * 960 + i) as f32 * 440.0 * std::f32::consts::TAU / 48_000.0).sin() * 0.5).collect();
            let mut packet = vec![0u8; 250];
            let n = enc.encode_float(&pcm, &mut packet).unwrap();
            packet.truncate(n);
            file.extend(page(7, seq, &[&packet]));
            seq += 1;
        }
        let (channels, pcm) = decode_ogg_opus(&file).expect("decodes");
        assert_eq!(channels, 1);
        assert_eq!(pcm.len(), 5 * 960 - 312);
        assert!(pcm.iter().any(|s| s.abs() > 0.2), "the tone survives");
        assert!(decode_ogg_opus(b"ID3\x03 not ogg").is_none());
    }
}
