pub const PCM_RATE: u32 = 48_000;
pub const MIN_RATE: u16 = 50;
pub const MAX_RATE: u16 = PCM_RATE as u16;
const HEADER: usize = 8;
const PACKET_TAG: u8 = b'A';
const MIN_PACKETS_PER_SECOND: usize = 5;
pub const MAX_PACKET: usize = 512;

pub fn packet_bytes(rate: u16, maximum: usize) -> usize {
    maximum.min(HEADER + usize::from(rate) / (2 * MIN_PACKETS_PER_SECOND))
}

pub fn frames_per_packet(rate: u16, maximum: usize) -> usize {
    2 * (packet_bytes(rate, maximum) - HEADER)
}

pub fn bytes_per_second(rate: u16, maximum: usize) -> f64 {
    f64::from(rate) * packet_bytes(rate, maximum) as f64 / frames_per_packet(rate, maximum) as f64
}

pub fn rate_for_budget(bytes_per_second: f64, maximum: usize) -> u16 {
    // Use full BLE packets at low link speeds, with a 200 ms limit on the
    // amount of audio held for a packet.
    let payload_budget = (bytes_per_second - (MIN_PACKETS_PER_SECOND * HEADER) as f64)
        .min(bytes_per_second * (maximum - HEADER) as f64 / maximum as f64);
    (2.0 * payload_budget)
        .floor()
        .clamp(f64::from(MIN_RATE), f64::from(MAX_RATE)) as u16
}

const STEP: [i32; 89] = [
    7, 8, 9, 10, 11, 12, 13, 14, 16, 17, 19, 21, 23, 25, 28, 31, 34, 37, 41, 45, 50, 55, 60, 66,
    73, 80, 88, 97, 107, 118, 130, 143, 157, 173, 190, 209, 230, 253, 279, 307, 337, 371, 408, 449,
    494, 544, 598, 658, 724, 796, 876, 963, 1060, 1166, 1282, 1411, 1552, 1707, 1878, 2066, 2272,
    2499, 2749, 3024, 3327, 3660, 4026, 4428, 4871, 5358, 5894, 6484, 7132, 7845, 8630, 9493,
    10442, 11487, 12635, 13899, 15289, 16818, 18500, 20350, 22385, 24623, 27086, 29794, 32767,
];
const INDEX: [i32; 8] = [-1, -1, -1, -1, 2, 4, 6, 8];

pub struct Packet<'a> {
    pub rate: u16,
    pub sequence: u16,
    predictor: i16,
    index: u8,
    data: &'a [u8],
}

impl<'a> Packet<'a> {
    pub fn parse(bytes: &'a [u8], maximum: usize) -> Option<Self> {
        if bytes.len() <= HEADER || bytes[0] != PACKET_TAG || bytes[7] > 88 {
            return None;
        }
        let rate = u16::from_le_bytes([bytes[1], bytes[2]]);
        if !(MIN_RATE..=MAX_RATE).contains(&rate) || bytes.len() != packet_bytes(rate, maximum) {
            return None;
        }
        Some(Self {
            rate,
            sequence: u16::from_le_bytes([bytes[3], bytes[4]]),
            predictor: i16::from_le_bytes([bytes[5], bytes[6]]),
            index: bytes[7],
            data: &bytes[HEADER..],
        })
    }

    pub fn frames(&self) -> usize {
        self.data.len() * 2
    }

    pub fn decode(&self, mut sample: impl FnMut(i16)) {
        let mut predictor = i32::from(self.predictor);
        let mut index = i32::from(self.index);
        for &byte in self.data {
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
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn independent_blocks_and_nibble_order() {
        let mut samples = Vec::new();
        let bytes = [
            PACKET_TAG, 0x70, 0x17, 0x34, 0x12, 0xe8, 0x03, 0, 0xf7, 0x00,
        ];
        let packet = Packet::parse(&bytes, bytes.len()).unwrap();
        packet.decode(|s| samples.push(s));
        assert_eq!(packet.sequence, 0x1234);
        assert_eq!(packet.rate, 6000);
        assert_eq!(samples, [1011, 981, 985, 988]);
        assert!(Packet::parse(&[PACKET_TAG, 0x70, 0x17, 0, 0, 0, 0, 89, 0], 9).is_none());
        assert!(Packet::parse(&[0; 5], 5).is_none());
    }

    #[test]
    fn decodes_phone_encoder_fixture() {
        // This packet is emitted by both the Java and Swift encoders for the same input.
        let bytes = [
            PACKET_TAG, 0x70, 0x17, 0, 0, 0, 0, 0, 0x70, 0xf7, 0x7f, 0x17, 0xff,
        ];
        let mut decoded = Vec::new();
        Packet::parse(&bytes, bytes.len())
            .unwrap()
            .decode(|sample| decoded.push(sample));
        assert_eq!(decoded, [0, 11, 41, -22, -158, 135, 766, 1037, -196, -2840]);
    }

    #[test]
    fn decodes_a_full_negotiated_audio_packet() {
        for rate in [MIN_RATE, 6000, 7427, 16_000, MAX_RATE] {
            for maximum in [20, 96, 182, 244, MAX_PACKET] {
                let mut bytes = vec![0; packet_bytes(rate, maximum)];
                bytes[0] = PACKET_TAG;
                bytes[1..3].copy_from_slice(&rate.to_le_bytes());
                let packet = Packet::parse(&bytes, maximum).unwrap();
                let mut frames = 0;
                packet.decode(|_| frames += 1);
                assert_eq!(frames, packet.frames());
                assert!(frames <= usize::from(rate) / MIN_PACKETS_PER_SECOND);
            }
        }
        assert!(Packet::parse(crate::PROBE, MAX_PACKET).is_none());
    }

    #[test]
    fn throughput_accounts_for_ble_headers() {
        assert!(rate_for_budget(bytes_per_second(6000, 244), 244).abs_diff(6000) <= 1);
        assert_eq!(rate_for_budget(5000.0, 20), 6000);
        assert_eq!(bytes_per_second(6000, 20), 5000.0);
        assert_eq!(packet_bytes(6000, 512), 512);
    }
}
