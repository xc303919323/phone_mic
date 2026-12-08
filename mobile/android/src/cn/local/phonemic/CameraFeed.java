package cn.local.phonemic;

import android.annotation.SuppressLint;
import android.content.Context;
import android.graphics.ImageFormat;
import android.graphics.Rect;
import android.graphics.YuvImage;
import android.hardware.camera2.CameraAccessException;
import android.hardware.camera2.CameraCaptureSession;
import android.hardware.camera2.CameraCharacteristics;
import android.hardware.camera2.CameraDevice;
import android.hardware.camera2.CameraManager;
import android.hardware.camera2.CaptureRequest;
import android.hardware.camera2.params.StreamConfigurationMap;
import android.media.Image;
import android.media.ImageReader;
import android.os.Handler;
import android.os.HandlerThread;
import android.os.SystemClock;
import android.util.Size;
import android.view.Display;
import android.view.Surface;

import java.io.ByteArrayOutputStream;
import java.nio.ByteBuffer;
import java.util.Arrays;
import java.util.Collections;
import java.util.Comparator;
import java.util.function.IntSupplier;

final class CameraFeed implements AutoCloseable {
    interface Observer {
        void ready(CameraFeed source, boolean front);
        void frame(CameraFeed source, byte[] picture, boolean wifi);
        void failed(CameraFeed source, int message);
    }

    static final int FRONT = 1;
    static final int REAR = 2;
    static final int WIFI = -1;
    static final int MAX_BLE_FRAME_BYTES = 32 * 1024;
    private static final int WIDTH = 1280;
    private static final int HEIGHT = 720;
    private static final int BLE_WIDTH = 640;
    private static final int BLE_HEIGHT = 360;
    private static final int[] WIFI_JPEG_QUALITIES = {80, 65};
    private static final int[] BLE_JPEG_QUALITIES = {55, 35, 22, 12};

    private final CameraManager manager;
    private final Display display;
    private final IntSupplier bandwidth;
    private final Observer observer;
    private final HandlerThread thread = new HandlerThread("PhoneMic camera");
    private final Handler handler;
    private final ByteArrayOutputStream encoded = new ByteArrayOutputStream(12 * 1024);
    private final byte[] nv21 = new byte[WIDTH * HEIGHT * 3 / 2];

    private volatile boolean closed;
    private CameraDevice device;
    private CameraCaptureSession capture;
    private ImageReader reader;
    private boolean opening;
    private boolean closing;
    private boolean wantsFront;
    private boolean front;
    private int sensorAngle;
    private int lastBandwidth;
    private long nextFrame;

    CameraFeed(Context context, Display display, boolean front, IntSupplier bandwidth, Observer observer) {
        manager = context.getSystemService(CameraManager.class);
        this.display = display;
        this.bandwidth = bandwidth;
        this.observer = observer;
        wantsFront = front;
        thread.start();
        handler = new Handler(thread.getLooper());
        handler.post(this::open);
    }

    static int lenses(Context context) {
        CameraManager manager = context.getSystemService(CameraManager.class);
        if (manager == null) return 0;
        try {
            int available = 0;
            for (String id : manager.getCameraIdList()) {
                Integer facing = manager.getCameraCharacteristics(id).get(CameraCharacteristics.LENS_FACING);
                if (Integer.valueOf(CameraCharacteristics.LENS_FACING_FRONT).equals(facing)) available |= FRONT;
                if (Integer.valueOf(CameraCharacteristics.LENS_FACING_BACK).equals(facing)) available |= REAR;
            }
            return available;
        } catch (CameraAccessException | RuntimeException unavailable) {
            return 0;
        }
    }

    void select(boolean front) {
        handler.post(() -> {
            if (closed || wantsFront == front) return;
            wantsFront = front;
            if (device != null) releaseDevice();
            else if (!opening) open();
        });
    }

    @SuppressLint("MissingPermission")
    private void open() {
        if (closed || opening || device != null || closing) return;
        try {
            boolean requestedFront = wantsFront;
            int requestedFacing = requestedFront ? CameraCharacteristics.LENS_FACING_FRONT
                    : CameraCharacteristics.LENS_FACING_BACK;
            for (String id : manager.getCameraIdList()) {
                CameraCharacteristics info = manager.getCameraCharacteristics(id);
                if (!Integer.valueOf(requestedFacing).equals(info.get(CameraCharacteristics.LENS_FACING))) continue;
                StreamConfigurationMap map = info.get(CameraCharacteristics.SCALER_STREAM_CONFIGURATION_MAP);
                Size[] sizes = map == null ? null : map.getOutputSizes(ImageFormat.YUV_420_888);
                if (sizes == null || sizes.length == 0) continue;
                Size size = Arrays.stream(sizes)
                        .min(Comparator.comparingLong(value -> captureCost(map, value))).get();
                Integer orientation = info.get(CameraCharacteristics.SENSOR_ORIENTATION);
                sensorAngle = orientation == null ? 0 : orientation;
                front = requestedFront;
                opening = true;
                manager.openCamera(id, new CameraDevice.StateCallback() {
                    @Override public void onOpened(CameraDevice camera) {
                        opening = false;
                        device = camera;
                        if (closed || wantsFront != requestedFront) releaseDevice();
                        else createSession(size);
                    }

                    @Override public void onDisconnected(CameraDevice camera) {
                        cameraUnavailable(camera, R.string.camera_ended);
                    }

                    @Override public void onError(CameraDevice camera, int error) {
                        cameraUnavailable(camera, R.string.camera_unavailable);
                    }

                    @Override public void onClosed(CameraDevice camera) {
                        if (device == camera) device = null;
                        closing = false;
                        if (closed) finish();
                        else open();
                    }
                }, handler);
                return;
            }
            fail(wantsFront ? R.string.camera_no_front : R.string.camera_no_rear);
        } catch (CameraAccessException | RuntimeException error) {
            opening = false;
            fail(R.string.camera_unavailable);
        }
    }

    private static long captureCost(StreamConfigurationMap map, Size size) {
        long pixels = (long) size.getWidth() * size.getHeight();
        long duration = map.getOutputMinFrameDuration(ImageFormat.YUV_420_888, size);
        int shortEdge = Math.min(size.getWidth(), size.getHeight());
        int longEdge = Math.max(size.getWidth(), size.getHeight());
        long ratePenalty = duration > 45_000_000 ? 5_000_000 : 0;
        long portraitPenalty = shortEdge < WIDTH ? 2_000_000 : 0;
        long belowHdPenalty = shortEdge < HEIGHT || longEdge < WIDTH ? 10_000_000 : 0;
        return belowHdPenalty + ratePenalty + portraitPenalty + Math.abs(pixels - 1920 * 1440L);
    }

    private void cameraUnavailable(CameraDevice camera, int message) {
        opening = false;
        device = camera;
        if (!closed && front == wantsFront) fail(message);
        else releaseDevice();
    }

    @SuppressWarnings("deprecation")
    private void createSession(Size size) {
        try {
            CameraDevice opened = device;
            reader = ImageReader.newInstance(size.getWidth(), size.getHeight(), ImageFormat.YUV_420_888, 3);
            reader.setOnImageAvailableListener(this::imageReady, handler);
            Surface surface = reader.getSurface();
            CaptureRequest.Builder request = opened.createCaptureRequest(CameraDevice.TEMPLATE_PREVIEW);
            request.addTarget(surface);
            opened.createCaptureSession(Collections.singletonList(surface), new CameraCaptureSession.StateCallback() {
                @Override public void onConfigured(CameraCaptureSession session) {
                    if (closed || closing || opened != device) {
                        session.close();
                        return;
                    }
                    try {
                        capture = session;
                        session.setRepeatingRequest(request.build(), null, handler);
                        nextFrame = 0;
                        observer.ready(CameraFeed.this, front);
                    } catch (CameraAccessException | IllegalStateException error) {
                        fail(R.string.camera_preview_failed);
                    }
                }

                @Override public void onConfigureFailed(CameraCaptureSession session) {
                    if (!closing && opened == device) fail(R.string.camera_preview_config);
                }
            }, handler);
        } catch (CameraAccessException | RuntimeException error) {
            fail(R.string.camera_preview_failed);
        }
    }

    private void imageReady(ImageReader source) {
        if (closed || source != reader) return;
        try (Image image = source.acquireLatestImage()) {
            if (image == null) return;
            int available = bandwidth.getAsInt();
            boolean wifi = available == WIFI;
            if (available == 0) return;
            long now = SystemClock.elapsedRealtime();
            int interval = wifi ? 41 : 500;
            if (available != lastBandwidth || now - nextFrame > interval) nextFrame = now;
            if (now < nextFrame) return;
            nextFrame += interval;
            lastBandwidth = available;
            int turns = ((sensorAngle / 90) + display.getRotation() * (front ? 1 : -1) + 4) % 4;
            int limit = wifi ? LanPreview.MAX_FRAME_BYTES : Math.min(MAX_BLE_FRAME_BYTES, available * 6);
            byte[] picture = jpegFrame(image, turns, wifi, limit);
            if (picture != null) observer.frame(this, picture, wifi);
        } catch (RuntimeException error) {
            if (!closed) fail(R.string.camera_frame_failed);
        }
    }

    private byte[] jpegFrame(Image image, int turns, boolean wifi, int limit) {
        int width = wifi ? WIDTH : BLE_WIDTH;
        int height = wifi ? HEIGHT : BLE_HEIGHT;
        Image.Plane[] planes = image.getPlanes();
        Rect crop = image.getCropRect();
        new Crop(crop, turns, width, height).sample(planes[0], nv21, 0, 1);
        Crop chroma = new Crop(half(crop), turns, width / 2, height / 2);
        chroma.sample(planes[2], nv21, width * height, 2);
        chroma.sample(planes[1], nv21, width * height + 1, 2);
        YuvImage landscape = new YuvImage(nv21, ImageFormat.NV21, width, height, null);
        Rect frame = new Rect(0, 0, width, height);
        for (int quality : wifi ? WIFI_JPEG_QUALITIES : BLE_JPEG_QUALITIES) {
            encoded.reset();
            if (!landscape.compressToJpeg(frame, quality, encoded)) return null;
            if (encoded.size() <= limit) return encoded.toByteArray();
        }
        return null;
    }

    private static Rect half(Rect rect) {
        return new Rect(rect.left / 2, rect.top / 2, rect.right / 2, rect.bottom / 2);
    }

    /** Samples a centered 16:9 crop in the upright view directly from strided YUV planes. */
    private static final class Crop {
        private final Rect sensor;
        private final int turns;
        private final int[] columns;
        private final int[] rows;

        Crop(Rect sensor, int turns, int width, int height) {
            this.sensor = sensor;
            this.turns = turns;
            boolean sideways = (turns & 1) != 0;
            int uprightWidth = sideways ? sensor.height() : sensor.width();
            int uprightHeight = sideways ? sensor.width() : sensor.height();
            double step = Math.min(uprightWidth / (double) width, uprightHeight / (double) height);
            columns = axis(uprightWidth, width, step);
            rows = axis(uprightHeight, height, step);
        }

        private static int[] axis(int extent, int size, double step) {
            int[] positions = new int[size];
            double first = (extent - (size - 1) * step) * 0.5;
            for (int index = 0; index < size; index++) positions[index] = (int) (first + index * step);
            return positions;
        }

        void sample(Image.Plane plane, byte[] output, int offset, int stride) {
            ByteBuffer buffer = plane.getBuffer();
            int start = buffer.position() + sensor.top * plane.getRowStride() + sensor.left * plane.getPixelStride();
            int row = plane.getRowStride();
            int pixel = plane.getPixelStride();
            int across;
            int down;
            switch (turns) {
                case 1: start += (sensor.height() - 1) * row; across = -row; down = pixel; break;
                case 2: start += (sensor.height() - 1) * row + (sensor.width() - 1) * pixel;
                        across = -pixel; down = -row; break;
                case 3: start += (sensor.width() - 1) * pixel; across = row; down = -pixel; break;
                default: across = pixel; down = row;
            }
            for (int y : rows) {
                int base = start + y * down;
                for (int x : columns) {
                    output[offset] = buffer.get(base + x * across);
                    offset += stride;
                }
            }
        }
    }

    private void fail(int message) {
        if (!closed) observer.failed(this, message);
        close();
    }

    private void releaseDevice() {
        if (capture != null) capture.close();
        capture = null;
        if (reader != null) reader.close();
        reader = null;
        if (device != null && !closing) {
            closing = true;
            device.close();
        }
        if (closed && !opening && device == null) finish();
    }

    private void finish() {
        thread.quitSafely();
    }

    @Override
    public void close() {
        if (closed) return;
        closed = true;
        handler.post(this::releaseDevice);
    }
}
