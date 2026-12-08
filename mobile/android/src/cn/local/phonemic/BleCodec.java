package cn.local.phonemic;

final class BleCodec {
    static final int CAPTURE_RATE = 48_000;
    static final int MIN_RATE = 50;
    private static final int HEADER = 8;

    private static final int[] STEP = {
        7, 8, 9, 10, 11, 12, 13, 14, 16, 17, 19, 21, 23, 25, 28, 31, 34, 37, 41, 45, 50, 55, 60,
        66, 73, 80, 88, 97, 107, 118, 130, 143, 157, 173, 190, 209, 230, 253, 279, 307, 337, 371,
        408, 449, 494, 544, 598, 658, 724, 796, 876, 963, 1060, 1166, 1282, 1411, 1552, 1707,
        1878, 2066, 2272, 2499, 2749, 3024, 3327, 3660, 4026, 4428, 4871, 5358, 5894, 6484,
        7132, 7845, 8630, 9493, 10442, 11487, 12635, 13899, 15289, 16818, 18500, 20350, 22385,
        24623, 27086, 29794, 32767
    };
    private static final int[] INDEX = {-1, -1, -1, -1, 2, 4, 6, 8};
    private final int inputRate;
    private final int maximum;
    private final short[] samples;
    private int rate;
    private int frameSize;
    private int frameCount;
    private int phase;
    private int sum;
    private int count;
    private int index;
    private int sequence;

    BleCodec(int inputRate, int maximum, int initialRate) {
        this.inputRate = inputRate;
        this.maximum = maximum;
        samples = new short[(maximum - HEADER) * 2];
        selectRate(initialRate);
    }

    private void selectRate(int next) {
        rate = next;
        frameSize = Math.min(maximum - HEADER, next / 10) * 2;
    }

    byte[] push(short sample, int requestedRate) {
        sum += sample;
        count++;
        phase += rate;
        if (phase < inputRate) return null;
        phase -= inputRate;
        samples[frameCount++] = (short) (sum / count);
        sum = 0;
        count = 0;
        if (frameCount != frameSize) return null;
        byte[] packet = encode();
        frameCount = 0;
        if (rate != requestedRate) selectRate(requestedRate);
        return packet;
    }

    private byte[] encode() {
        int predictor = samples[0];
        byte[] packet = new byte[HEADER + frameSize / 2];
        packet[0] = 'A';
        packet[1] = (byte) rate;
        packet[2] = (byte) (rate >> 8);
        packet[3] = (byte) sequence;
        packet[4] = (byte) (sequence++ >> 8);
        packet[5] = (byte) predictor;
        packet[6] = (byte) (predictor >> 8);
        packet[7] = (byte) index;
        for (int i = 0; i < frameSize; i++) {
            int step = STEP[index];
            int difference = samples[i] - predictor;
            int code = difference < 0 ? 8 : 0;
            int magnitude = Math.abs(difference);
            int delta = step >> 3;
            if (magnitude >= step) {
                code |= 4;
                magnitude -= step;
                delta += step;
            }
            if (magnitude >= step / 2) {
                code |= 2;
                magnitude -= step / 2;
                delta += step / 2;
            }
            if (magnitude >= step / 4) {
                code |= 1;
                delta += step / 4;
            }
            predictor += (code & 8) != 0 ? -delta : delta;
            predictor = Math.max(-32768, Math.min(32767, predictor));
            index = Math.max(0, Math.min(88, index + INDEX[code & 7]));
            packet[HEADER + i / 2] |= (byte) (code << ((i & 1) * 4));
        }
        return packet;
    }
}
