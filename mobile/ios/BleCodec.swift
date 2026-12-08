import Foundation

struct BleCodec {
    static let captureRate = 48_000
    static let minRate = 50
    private static let header = 8
    private static let steps = [
        7, 8, 9, 10, 11, 12, 13, 14, 16, 17, 19, 21, 23, 25, 28, 31, 34, 37, 41, 45, 50, 55,
        60, 66, 73, 80, 88, 97, 107, 118, 130, 143, 157, 173, 190, 209, 230, 253, 279, 307, 337,
        371, 408, 449, 494, 544, 598, 658, 724, 796, 876, 963, 1060, 1166, 1282, 1411, 1552,
        1707, 1878, 2066, 2272, 2499, 2749, 3024, 3327, 3660, 4026, 4428, 4871, 5358, 5894,
        6484, 7132, 7845, 8630, 9493, 10442, 11487, 12635, 13899, 15289, 16818, 18500, 20350,
        22385, 24623, 27086, 29794, 32767
    ]
    private static let indices = [-1, -1, -1, -1, 2, 4, 6, 8]
    private let maximum: Int
    private var rate: Int
    private var frameSize: Int
    private var samples = [Int16]()
    private var phase = 0
    private var sum = 0
    private var count = 0
    private var index = 0
    private var sequence: UInt16 = 0

    init(maximum: Int, rate: Int) {
        self.maximum = maximum
        self.rate = rate
        frameSize = min(maximum - Self.header, rate / 10) * 2
        samples.reserveCapacity((maximum - Self.header) * 2)
    }

    mutating func push(_ sample: Int16, rate requested: Int) -> Data? {
        sum += Int(sample)
        count += 1
        phase += rate
        guard phase >= Self.captureRate else { return nil }
        phase -= Self.captureRate
        samples.append(Int16(sum / count))
        sum = 0
        count = 0
        guard samples.count == frameSize else { return nil }
        let packet = encode()
        samples.removeAll(keepingCapacity: true)
        if rate != requested {
            rate = requested
            frameSize = min(maximum - Self.header, rate / 10) * 2
        }
        return packet
    }

    private mutating func encode() -> Data {
        var predictor = Int(samples[0])
        var bytes = [UInt8](repeating: 0, count: Self.header + frameSize / 2)
        bytes[0] = 0x41
        bytes[1] = UInt8(truncatingIfNeeded: rate)
        bytes[2] = UInt8(rate >> 8)
        bytes[3] = UInt8(truncatingIfNeeded: sequence)
        bytes[4] = UInt8(sequence >> 8)
        bytes[5] = UInt8(truncatingIfNeeded: predictor)
        bytes[6] = UInt8(truncatingIfNeeded: predictor >> 8)
        bytes[7] = UInt8(index)
        sequence &+= 1

        for (i, sample) in samples.enumerated() {
            let step = Self.steps[index]
            let difference = Int(sample) - predictor
            var code = difference < 0 ? 8 : 0
            var magnitude = abs(difference)
            var delta = step >> 3
            if magnitude >= step {
                code |= 4
                delta += step
                magnitude -= step
            }
            if magnitude >= step >> 1 {
                code |= 2
                delta += step >> 1
                magnitude -= step >> 1
            }
            if magnitude >= step >> 2 {
                code |= 1
                delta += step >> 2
            }
            predictor = min(32767, max(-32768, predictor + ((code & 8) != 0 ? -delta : delta)))
            index = min(88, max(0, index + Self.indices[code & 7]))
            bytes[Self.header + i / 2] |= UInt8(code << ((i & 1) * 4))
        }
        return Data(bytes)
    }
}
