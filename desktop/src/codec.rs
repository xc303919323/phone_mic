pub const RATE: u32 = 16_000;
pub const HEADER: usize = 5;
pub const MAX_PACKET: usize = 512;

const STEP: [i32; 89] = [
    7, 8, 9, 10, 11, 12, 13, 14, 16, 17, 19, 21, 23, 25, 28, 31, 34, 37, 41, 45, 50, 55, 60, 66,
    73, 80, 88, 97, 107, 118, 130, 143, 157, 173, 190, 209, 230, 253, 279, 307, 337, 371, 408, 449,
    494, 544, 598, 658, 724, 796, 876, 963, 1060, 1166, 1282, 1411, 1552, 1707, 1878, 2066, 2272,
    2499, 2749, 3024, 3327, 3660, 4026, 4428, 4871, 5358, 5894, 6484, 7132, 7845, 8630, 9493,
    10442, 11487, 12635, 13899, 15289, 16818, 18500, 20350, 22385, 24623, 27086, 29794, 32767,
];
const INDEX: [i32; 8] = [-1, -1, -1, -1, 2, 4, 6, 8];

pub fn decode(packet: &[u8], mut sample: impl FnMut(i16)) -> Option<u16> {
    if !(HEADER + 1..=MAX_PACKET).contains(&packet.len()) || packet[4] > 88 {
        return None;
    }
    let sequence = u16::from_le_bytes([packet[0], packet[1]]);
    let mut predictor = i32::from(i16::from_le_bytes([packet[2], packet[3]]));
    let mut index = i32::from(packet[4]);

    for &byte in &packet[HEADER..] {
        for code in [byte & 15, byte >> 4] {
            let step = STEP[index as usize];
            let mut delta = step >> 3;
            if code & 4 != 0 {
                delta += step;
            }
            if code & 2 != 0 {
                delta += step >> 1;
            }
            if code & 1 != 0 {
                delta += step >> 2;
            }
            predictor = (predictor + if code & 8 != 0 { -delta } else { delta })
                .clamp(i16::MIN.into(), i16::MAX.into());
            index = (index + INDEX[usize::from(code & 7)]).clamp(0, 88);
            sample(predictor as i16);
        }
    }
    Some(sequence)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn independent_blocks_and_nibble_order() {
        let mut samples = Vec::new();
        let sequence = decode(&[0x34, 0x12, 0xe8, 0x03, 0, 0xf7, 0x00], |s| {
            samples.push(s)
        });
        assert_eq!(sequence, Some(0x1234));
        assert_eq!(samples, [1011, 981, 985, 988]);
        assert_eq!(decode(&[0, 0, 0, 0, 89, 0], |_| panic!()), None);
        assert_eq!(decode(&[0; 5], |_| panic!()), None);
    }

    #[test]
    fn decodes_phone_encoder_fixture() {
        // This packet is emitted by both the Java and Swift encoders for the same input.
        let packet = [0, 0, 0, 0, 0, 0x70, 0xf7, 0x7f, 0x17, 0xff];
        let mut decoded = Vec::new();
        assert_eq!(decode(&packet, |sample| decoded.push(sample)), Some(0));
        assert_eq!(decoded, [0, 11, 41, -22, -158, 135, 766, 1037, -196, -2840]);
    }

    #[test]
    fn decodes_a_full_negotiated_audio_packet() {
        let mut packet = [0; MAX_PACKET];
        let mut samples = 0;
        assert_eq!(decode(&packet, |_| samples += 1), Some(0));
        assert_eq!(samples, 1014);

        packet[..crate::PROBE.len()].copy_from_slice(crate::PROBE);
        assert_eq!(decode(&packet, |_| panic!("probe is not audio")), None);
    }
}
