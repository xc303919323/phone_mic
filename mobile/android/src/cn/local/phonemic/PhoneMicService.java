package cn.local.phonemic;

import android.app.Notification;
import android.app.NotificationChannel;
import android.app.NotificationManager;
import android.app.PendingIntent;
import android.app.Service;
import android.content.Intent;
import android.content.pm.ServiceInfo;
import android.os.Binder;
import android.os.IBinder;
import android.bluetooth.BluetoothAdapter;
import android.bluetooth.BluetoothDevice;
import android.bluetooth.BluetoothGatt;
import android.bluetooth.BluetoothGattCharacteristic;
import android.bluetooth.BluetoothGattDescriptor;
import android.bluetooth.BluetoothGattServer;
import android.bluetooth.BluetoothGattServerCallback;
import android.bluetooth.BluetoothGattService;
import android.bluetooth.BluetoothManager;
import android.bluetooth.BluetoothProfile;
import android.bluetooth.le.AdvertiseCallback;
import android.bluetooth.le.AdvertiseData;
import android.bluetooth.le.AdvertiseSettings;
import android.bluetooth.le.BluetoothLeAdvertiser;
import android.media.AudioDeviceInfo;
import android.media.AudioFormat;
import android.media.AudioManager;
import android.media.AudioRecord;
import android.media.AudioRecordingConfiguration;
import android.media.MediaRecorder;
import android.net.Network;
import android.os.Build;
import android.os.Handler;
import android.os.Looper;
import android.os.PowerManager;
import android.os.SystemClock;

import java.nio.charset.StandardCharsets;
import java.net.Inet4Address;
import java.net.InetAddress;
import java.net.InetSocketAddress;
import java.net.UnknownHostException;
import java.security.SecureRandom;
import java.util.ArrayDeque;
import java.util.ArrayList;
import java.util.Arrays;
import java.util.Collections;
import java.util.HashMap;
import java.util.HashSet;
import java.util.Locale;
import java.util.Set;
import java.util.UUID;

public final class PhoneMicService extends Service {
    private static final UUID SERVICE = UUID.fromString("a0cfd51b-7dd3-4d6d-8b96-bd2dad3cb45e");
    private static final UUID AUDIO = UUID.fromString("a0cfd51b-7dd3-4d6d-8b96-bd2dad3cb45f");
    private static final UUID CONTROL = UUID.fromString("a0cfd51b-7dd3-4d6d-8b96-bd2dad3cb460");
    private static final UUID CCC = UUID.fromString("00002902-0000-1000-8000-00805f9b34fb");
    private static final byte[] PROBE = {'P', 'M', '5', '!', (byte) 0xff, 1};
    private static final byte[] TEST = {'P', 'M', '5', '?', (byte) 0xff};
    private static final int[] PROBE_SIZES = {512, 244, 182, 96, 20};

    private static final byte[] LIVE = "PM5LIVE".getBytes(StandardCharsets.US_ASCII);
    private static final byte[] PAUSED = "PM5PAUSE".getBytes(StandardCharsets.US_ASCII);
    private static final byte[] RESET = "PM5RESET".getBytes(StandardCharsets.US_ASCII);
    private static final byte[] VIDEO_HEADER = {'P', 'M', 'V', '!', (byte) 0xff};
    private static final byte[] VIDEO_OFF = "PMVOFF".getBytes(StandardCharsets.US_ASCII);
    private static final byte[] VIDEO_SWITCH = "PMVSW".getBytes(StandardCharsets.US_ASCII);
    private static final String CHANNEL = "phonemic_capture";
    private static final int NOTIFICATION_ID = 1;
    static final String START = "cn.local.phonemic.START";
    static final String STOP = "cn.local.phonemic.STOP";
    static final String PAUSE = "cn.local.phonemic.PAUSE";
    static final String RESUME = "cn.local.phonemic.RESUME";

    enum Phase { IDLE, WAITING, CONNECTING, LIVE, PAUSED }

    static final class State {
        final Phase phase;
        final int message;
        final Object[] args;
        final String code;

        State(Phase phase, int message, String code, Object... args) {
            this.phase = phase;
            this.message = message;
            this.args = args;
            this.code = code;
        }
    }

    interface Listener {
        void onState(State current);
    }

    interface CameraControl {
        boolean select(boolean front);
        boolean requestDirectWifiPermission();
    }

    final class LocalBinder extends Binder {
        PhoneMicService service() {
            return PhoneMicService.this;
        }
    }

    private final Handler main = new Handler(Looper.getMainLooper());
    private final Set<Listener> listeners = new HashSet<>();
    private final LocalBinder binder = new LocalBinder();
    private State state = new State(Phase.IDLE, R.string.service_idle, null);
    private NotificationManager notifications;
    private boolean foreground;
    private volatile Session session;
    private CameraControl cameraControl;

    @Override
    public void onCreate() {
        super.onCreate();
        notifications = getSystemService(NotificationManager.class);
        notifications.createNotificationChannel(new NotificationChannel(
                CHANNEL, Languages.resources(this).getString(R.string.mic_channel), NotificationManager.IMPORTANCE_LOW));
    }

    @Override
    public IBinder onBind(Intent ignored) {
        return binder;
    }

    void observe(Listener listener) {
        listeners.add(listener);
        listener.onState(state);
    }

    void removeListener(Listener listener) {
        listeners.remove(listener);
    }

    void setCameraControl(CameraControl control) {
        cameraControl = control;
    }

    int cameraBandwidth() {
        Session current = session;
        if (current == null) return 0;
        if (current.cameraOverWifi()) return CameraFeed.WIFI;
        return current.videoPicture == null ? current.effectiveVideoBudget() : 0;
    }

    void cameraFrame(byte[] picture, boolean wifi) {
        if (session != null) session.videoFrame(picture, wifi);
    }

    void cameraReady(boolean front, int lenses) {
        Session current = session;
        if (current != null && current.client != null) {
            current.cameraRunning = true;
            current.videoState = new byte[]{'P', 'M', 'V', ':', (byte) (front ? 'F' : 'R'), ':',
                    (byte) ('0' + lenses)};
            current.pump();
        }
    }

    void cameraClosed() {
        if (session != null) {
            session.cameraRunning = false;
            session.closeDirect();
            session.clearVideo(VIDEO_OFF);
        }
    }

    void cameraSwitching() {
        if (session != null) session.clearVideo(VIDEO_SWITCH);
    }

    void directPermissionResult() {
        Session current = session;
        if (current == null || current.directSSID == null) return;
        if (DirectWifi.allowed(this)) current.joinDirect();
        else current.directFailed();
    }

    @Override
    public int onStartCommand(Intent intent, int flags, int startId) {
        String action = intent == null ? STOP : intent.getAction();
        if (START.equals(action)) begin();
        else if (STOP.equals(action)) stop(R.string.mic_stopped);
        else if (session != null && PAUSE.equals(action)) session.pauseCapture();
        else if (session != null && RESUME.equals(action)) session.resumeCapture();
        return START_NOT_STICKY;
    }

    private void begin() {
        if (session != null) return;
        publish(Phase.WAITING, R.string.broadcast_starting, null);
        try {
            if (Build.VERSION.SDK_INT >= 29) {
                startForeground(NOTIFICATION_ID, notification(), ServiceInfo.FOREGROUND_SERVICE_TYPE_MICROPHONE);
            } else {
                startForeground(NOTIFICATION_ID, notification());
            }
            foreground = true;
            BluetoothManager manager = getSystemService(BluetoothManager.class);
            BluetoothAdapter adapter = manager == null ? null : manager.getAdapter();
            BluetoothLeAdvertiser advertiser = adapter == null ? null : adapter.getBluetoothLeAdvertiser();
            if (advertiser == null) {
                stop(R.string.bluetooth_required);
                return;
            }
            session = new Session(advertiser);
            session.open(manager);
        } catch (RuntimeException error) {
            android.util.Log.w("PhoneMic", "Unable to start the microphone service", error);
            stop(R.string.mic_service_failed);
        }
    }

    private void publish(Phase phase, int message, String code, Object... args) {
        Phase previous = state.phase;
        state = new State(phase, message, code, args);
        for (Listener listener : new ArrayList<>(listeners)) listener.onState(state);
        if (foreground && previous != phase) notifications.notify(NOTIFICATION_ID, notification());
    }

    private Notification notification() {
        int message;
        android.content.res.Resources strings = Languages.resources(this);
        switch (state.phase) {
            case LIVE: message = R.string.notify_live; break;
            case PAUSED: message = R.string.mic_paused_keep; break;
            default: message = R.string.notify_waiting; break;
        }
        PendingIntent open = PendingIntent.getActivity(this, 0, new Intent(this, BleActivity.class),
                PendingIntent.FLAG_IMMUTABLE | PendingIntent.FLAG_UPDATE_CURRENT);
        Notification.Builder builder = new Notification.Builder(this, CHANNEL)
                .setSmallIcon(android.R.drawable.ic_btn_speak_now)
                .setContentTitle("PhoneMic")
                .setContentText(strings.getString(message))
                .setContentIntent(open)
                .setCategory(Notification.CATEGORY_SERVICE)
                .setOnlyAlertOnce(true)
                .setOngoing(true);
        if (state.phase == Phase.LIVE) {
            builder.addAction(new Notification.Action.Builder(null, strings.getString(R.string.pause), action(PAUSE)).build());
        } else if (state.phase == Phase.PAUSED) {
            builder.addAction(new Notification.Action.Builder(null, strings.getString(R.string.resume), action(RESUME)).build());
        }
        return builder.addAction(new Notification.Action.Builder(null, strings.getString(R.string.stop), action(STOP)).build()).build();
    }

    private PendingIntent action(String action) {
        return PendingIntent.getService(this, 0, new Intent(this, PhoneMicService.class).setAction(action),
                PendingIntent.FLAG_IMMUTABLE | PendingIntent.FLAG_UPDATE_CURRENT);
    }

    private void stop(int message, Object... args) {
        closeSession();
        publish(Phase.IDLE, message, null, args);
        stopSelf();
    }

    private void closeSession() {
        Session previous = session;
        session = null;
        if (previous != null) previous.close();
        if (foreground) {
            foreground = false;
            stopForeground(STOP_FOREGROUND_REMOVE);
        }
    }

    @Override
    public void onDestroy() {
        closeSession();
        super.onDestroy();
    }

    private final class Session extends BluetoothGattServerCallback {
        private final BluetoothLeAdvertiser advertiser;
        private final String code = String.format(Locale.ROOT, "%06d", new SecureRandom().nextInt(1_000_000));
        private final ArrayDeque<byte[]> packets = new ArrayDeque<>();
        private final Set<BluetoothDevice> subscribed = new HashSet<>();
        private final HashMap<BluetoothDevice, Integer> mtuPayloads = new HashMap<>();
        private BluetoothGattServer server;
        private BluetoothGattCharacteristic audio;
        private BluetoothDevice client;
        private volatile AudioRecord microphone;
        private PowerManager.WakeLock wakeLock;
        private boolean wantsAudio;
        private long lastContact;
        private boolean sending;
        private boolean sendingAudio;
        private int generation;
        private int testedPayload;
        private int payload;
        private byte[] testPacket;
        private int testRemaining;
        private int submittedPackets;
        private int rejected;
        private boolean audioConfigured;
        private volatile int audioRate;
        private byte[] pendingState;
        private final ArrayList<InetSocketAddress> videoAddresses = new ArrayList<>();
        private byte[] videoKey;
        private volatile LanPreview lanVideo;
        private volatile char videoSource = 'A';
        private volatile int videoBudget;
        private volatile int pausedVideoBudget;
        private volatile byte[] videoPicture;
        private int videoOffset;
        private int videoId;
        private long nextFragmentAt;
        private boolean videoWakeScheduled;
        private byte[] videoState;
        private boolean cameraRunning;
        private final DirectWifi direct = new DirectWifi(PhoneMicService.this, main);
        private final DirectFragments directOffer = new DirectFragments();
        private final DirectFragments directStream = new DirectFragments();
        private int directToken = -1;
        private String directSSID;
        private String directPassword;
        private Network directNetwork;
        private Inet4Address directHost;
        private byte[] directNotice;
        private volatile LanPreview directVideo;

        private final AdvertiseCallback advertising = new AdvertiseCallback() {
            @Override
            public void onStartSuccess(AdvertiseSettings actual) {
                if (session == Session.this && client == null) showCode();
            }

            @Override
            public void onStartFailure(int error) {
                if (session == Session.this) stop(R.string.ble_advertise_failed, error);
            }
        };

        Session(BluetoothLeAdvertiser advertiser) {
            this.advertiser = advertiser;
        }

        void open(BluetoothManager manager) {
            server = manager.openGattServer(PhoneMicService.this, this);
            if (server == null) {
                stop(R.string.ble_service_failed);
                return;
            }
            BluetoothGattService service = new BluetoothGattService(SERVICE, BluetoothGattService.SERVICE_TYPE_PRIMARY);
            audio = new BluetoothGattCharacteristic(AUDIO, BluetoothGattCharacteristic.PROPERTY_NOTIFY, 0);
            audio.addDescriptor(new BluetoothGattDescriptor(CCC,
                    BluetoothGattDescriptor.PERMISSION_READ | BluetoothGattDescriptor.PERMISSION_WRITE_ENCRYPTED));
            service.addCharacteristic(audio);
            service.addCharacteristic(new BluetoothGattCharacteristic(CONTROL, BluetoothGattCharacteristic.PROPERTY_WRITE,
                    BluetoothGattCharacteristic.PERMISSION_WRITE_ENCRYPTED));
            if (!server.addService(service)) stop(R.string.ble_publish_failed);
        }

        @Override
        public void onServiceAdded(int result, BluetoothGattService service) {
            main.post(() -> {
                if (session != this) return;
                if (result != BluetoothGatt.GATT_SUCCESS) {
                    stop(R.string.ble_registration_failed, result);
                    return;
                }
                advertiser.startAdvertising(
                        new AdvertiseSettings.Builder().setConnectable(true)
                                .setAdvertiseMode(AdvertiseSettings.ADVERTISE_MODE_LOW_LATENCY).build(),
                        new AdvertiseData.Builder().addServiceUuid(new android.os.ParcelUuid(SERVICE)).build(),
                        advertising);
            });
        }

        @Override
        public void onConnectionStateChange(BluetoothDevice device, int result, int state) {
            if (state != BluetoothProfile.STATE_DISCONNECTED) return;
            main.post(() -> {
                if (session != this) return;
                subscribed.remove(device);
                mtuPayloads.remove(device);
                if (device.equals(client)) finishClient();
            });
        }

        @Override
        public void onMtuChanged(BluetoothDevice device, int mtu) {
            main.post(() -> {
                if (session == this) mtuPayloads.put(device, Math.max(20, Math.min(512, mtu - 3)));
            });
        }

        @Override
        public void onDescriptorReadRequest(BluetoothDevice device, int id, int offset, BluetoothGattDescriptor descriptor) {
            main.post(() -> {
                if (session != this) return;
                byte[] value = subscribed.contains(device) ? BluetoothGattDescriptor.ENABLE_NOTIFICATION_VALUE
                        : BluetoothGattDescriptor.DISABLE_NOTIFICATION_VALUE;
                server.sendResponse(device, id, offset == 0 ? BluetoothGatt.GATT_SUCCESS
                        : BluetoothGatt.GATT_INVALID_OFFSET, offset, offset == 0 ? value : null);
            });
        }

        @Override
        public void onDescriptorWriteRequest(BluetoothDevice device, int id, BluetoothGattDescriptor descriptor,
                                             boolean prepared, boolean respond, int offset, byte[] value) {
            main.post(() -> {
                if (session != this) return;
                boolean enable = Arrays.equals(value, BluetoothGattDescriptor.ENABLE_NOTIFICATION_VALUE);
                boolean disable = Arrays.equals(value, BluetoothGattDescriptor.DISABLE_NOTIFICATION_VALUE);
                boolean valid = !prepared && offset == 0 && CCC.equals(descriptor.getUuid()) && (enable || disable);
                if (respond) server.sendResponse(device, id, valid ? BluetoothGatt.GATT_SUCCESS : BluetoothGatt.GATT_FAILURE, 0, null);
                if (!valid) return;
                if (enable) subscribed.add(device);
                else {
                    subscribed.remove(device);
                    if (device.equals(client)) finishClient();
                }
            });
        }

        @Override
        public void onCharacteristicWriteRequest(BluetoothDevice device, int id, BluetoothGattCharacteristic characteristic,
                                                 boolean prepared, boolean respond, int offset, byte[] bytes) {
            main.post(() -> {
                if (session != this) return;
                String value = new String(bytes, StandardCharsets.US_ASCII);
                boolean valid = !prepared && offset == 0 && CONTROL.equals(characteristic.getUuid());
                boolean fromClient = valid && device.equals(client);
                boolean configuring = fromClient && !audioConfigured;
                int size = configuring && payload == 0 ? selectedPayload(value) : 0;
                MediaSettings settings = fromClient ? MediaSettings.parse(value) : null;
                Startup startup = configuring && payload == 0 ? Startup.parse(value, testedPayload) : null;
                if (valid && (client == null || fromClient) && subscribed.contains(device) && value.equals("PM5:" + code)) {
                    if (fromClient) {
                        boolean inFlight = sending;
                        finishClient();
                        sending = inFlight;
                    }
                    client = device;
                    testedPayload = 0;
                    lastContact = SystemClock.elapsedRealtime();
                    if (respond) server.sendResponse(device, id, BluetoothGatt.GATT_SUCCESS, 0, null);
                    publish(Phase.CONNECTING, R.string.ble_measuring, null);
                    int attempt = ++generation;
                    main.postDelayed(() -> {
                        if (session == this && generation == attempt && !audioConfigured) finishClient();
                    }, 12000);
                    probe(attempt, mtuPayloads.getOrDefault(device, PROBE_SIZES[0]));
                } else if (startup != null) {
                    payload = startup.payload;
                    boolean success = beginCapture(new MediaSettings(startup.rate, 0, 0), startup.paused);
                    if (respond) server.sendResponse(device, id,
                            success ? BluetoothGatt.GATT_SUCCESS : BluetoothGatt.GATT_FAILURE, 0, null);
                    if (success) {
                        checkContact(generation);
                    } else {
                        finishClient();
                        publish(Phase.WAITING, R.string.mic_record_failed, code);
                    }
                } else if (size > 0) {
                    payload = size;
                    testPacket = Arrays.copyOf(TEST, size);
                    testRemaining = 13;
                    if (respond) server.sendResponse(device, id, BluetoothGatt.GATT_SUCCESS, 0, null);
                    publish(Phase.CONNECTING, R.string.ble_bandwidth, null);
                    pump();
                } else if (configuring && payload > 0 && settings != null) {
                    boolean success = beginCapture(settings, false);
                    if (respond) server.sendResponse(device, id,
                            success ? BluetoothGatt.GATT_SUCCESS : BluetoothGatt.GATT_FAILURE, 0, null);
                    if (!success) {
                        finishClient();
                        publish(Phase.WAITING, R.string.mic_record_failed, code);
                    }
                } else {
                    boolean accepted = fromClient && (control(value, settings) || videoControl(bytes, value));
                    if (accepted) lastContact = SystemClock.elapsedRealtime();
                    if (respond) server.sendResponse(device, id,
                            accepted ? BluetoothGatt.GATT_SUCCESS : BluetoothGatt.GATT_FAILURE, 0, null);
                    if (!accepted && client == null && subscribed.contains(device) && ++rejected >= 5) {
                        stop(R.string.pairing_code_rejected);
                    }
                }
            });
        }

        private boolean videoControl(byte[] bytes, String command) {
            if (!audioConfigured) return false;
            if (bytes.length == 20 && command.startsWith("VKEY")) {
                closeLan();
                videoKey = Arrays.copyOfRange(bytes, 4, 20);
                videoAddresses.clear();
                return true;
            }
            if (bytes.length == 10 && command.startsWith("VNET") && videoKey != null) {
                int port = (bytes[8] & 255) * 256 + (bytes[9] & 255);
                if (port == 0 || videoAddresses.size() >= 8) return false;
                try {
                    InetAddress address = InetAddress.getByAddress(Arrays.copyOfRange(bytes, 4, 8));
                    if (!address.isSiteLocalAddress() && !address.isLinkLocalAddress()) return false;
                    videoAddresses.add(new InetSocketAddress(address, port));
                    return true;
                } catch (UnknownHostException invalid) {
                    return false;
                }
            }
            if ("VDIAL".equals(command) && videoKey != null && !videoAddresses.isEmpty()) {
                closeLan();
                lanVideo = new LanPreview(PhoneMicService.this, videoKey, new ArrayList<>(videoAddresses));
                return true;
            }
            if ("VSEL:A".equals(command) || "VSEL:W".equals(command)
                    || "VSEL:D".equals(command) || "VSEL:B".equals(command)) {
                videoSource = command.charAt(5);
                videoPicture = null;
                LanPreview lan = lanVideo;
                if (lan != null) lan.clear();
                if (videoSource == 'W' || videoSource == 'B') closeDirect();
                LanPreview peer = directVideo;
                if (peer != null) peer.clear();
                nextFragmentAt = 0;
                return true;
            }
            if ("VLENS:F".equals(command) || "VLENS:R".equals(command)) {
                return cameraControl != null && cameraControl.select(command.endsWith("F"));
            }
            if (bytes.length == 6 && command.startsWith("DEND")) {
                if (directToken == DirectFragments.token(bytes)) closeDirect();
                return true;
            }
            if (cameraRunning && bytes.length > 8 && bytes.length <= 20
                    && (videoSource == 'A' || videoSource == 'D')) {
                if (command.startsWith("DTMP")) {
                    byte[] offer = directOffer.accept(bytes, 96);
                    if (offer != null) prepareDirect(DirectFragments.token(bytes), offer);
                    return true;
                }
                if (command.startsWith("DVID") && DirectFragments.token(bytes) == directToken
                        && directNetwork != null && directHost != null) {
                    byte[] stream = directStream.accept(bytes, 18);
                    if (stream != null && stream.length == 18) {
                        int port = (stream[0] & 255) * 256 + (stream[1] & 255);
                        if (port == 0) return false;
                        if (directVideo != null) directVideo.close();
                        directVideo = new LanPreview(PhoneMicService.this,
                                Arrays.copyOfRange(stream, 2, 18),
                                Collections.singletonList(new InetSocketAddress(directHost, port)),
                                directNetwork);
                    }
                    return true;
                }
            }
            return false;
        }

        private void prepareDirect(int token, byte[] offer) {
            closeDirect();
            directToken = token;
            int length = offer[0] & 255;
            if (length == 0 || length >= offer.length || !direct.supportsParallel()) {
                directFailed();
                return;
            }
            directSSID = new String(offer, 1, length, StandardCharsets.US_ASCII);
            directPassword = new String(offer, length + 1, offer.length - length - 1, StandardCharsets.US_ASCII);
            if (!directSSID.matches("DIRECT-PM-[0-9A-F]{8}") || !directPassword.matches("[0-9a-f]{32}")) {
                directFailed();
            } else if (DirectWifi.allowed(PhoneMicService.this)) {
                joinDirect();
            } else if (cameraControl == null || !cameraControl.requestDirectWifiPermission()) {
                directFailed();
            }
        }

        private void joinDirect() {
            int token = directToken;
            String ssid = directSSID;
            String password = directPassword;
            directSSID = null;
            directPassword = null;
            direct.join(ssid, password, new DirectWifi.Listener() {
                @Override public void ready(Network network, Inet4Address host) {
                    if (session != Session.this || directToken != token) return;
                    directNetwork = network;
                    directHost = host;
                    byte[] packet = {'P','M','D','R', (byte) token, (byte) (token >>> 8), 0, 0, 0, 0};
                    System.arraycopy(host.getAddress(), 0, packet, 6, 4);
                    directNotice = packet;
                    pump();
                }

                @Override public void unavailable() {
                    if (session == Session.this && directToken == token) directFailed();
                }
            });
        }

        private void directFailed() {
            int token = directToken;
            closeDirect();
            directNotice = new byte[]{'P','M','D','S', (byte) token, (byte) (token >>> 8)};
            pump();
        }

        private void closeDirect() {
            LanPreview previous = directVideo;
            directVideo = null;
            if (previous != null) previous.close();
            direct.close();
            directToken = -1;
            directNetwork = null;
            directHost = null;
            directSSID = null;
            directPassword = null;
            directNotice = null;
            directOffer.clear();
            directStream.clear();
        }

        private int effectiveVideoBudget() {
            return microphone == null ? pausedVideoBudget : videoBudget;
        }

        private boolean cameraOverWifi() {
            return cameraLan() != null;
        }

        private LanPreview cameraLan() {
            char preferred = videoSource;
            if (preferred == 'B' && effectiveVideoBudget() > 0) return null;
            LanPreview lan = lanVideo;
            if (preferred != 'D' && lan != null && lan.ready()) return lan;
            LanPreview peer = directVideo;
            return (preferred == 'A' || preferred == 'D') && peer != null && peer.ready() ? peer : null;
        }

        private void videoFrame(byte[] picture, boolean wifi) {
            LanPreview lan = cameraLan();
            if (!audioConfigured || wifi != (lan != null)) return;
            if (wifi) {
                if (lan != null) lan.frame(picture);
                videoPicture = null;
            } else if (effectiveVideoBudget() > 0 && videoPicture == null
                    && picture.length <= CameraFeed.MAX_BLE_FRAME_BYTES) {
                videoPicture = picture;
                videoOffset = 0;
                videoId++;
                pump();
            }
        }

        private void clearVideo(byte[] marker) {
            videoPicture = null;
            nextFragmentAt = 0;
            LanPreview lan = lanVideo;
            if (lan != null) lan.clear();
            LanPreview peer = directVideo;
            if (peer != null) peer.clear();
            videoState = marker;
            pump();
        }

        private void closeLan() {
            LanPreview previous = lanVideo;
            lanVideo = null;
            if (previous != null) previous.close();
        }

        private boolean control(String command, MediaSettings settings) {
            if ("STOP".equals(command)) {
                finishClient();
                return true;
            }
            if (!audioConfigured) return false;
            if (settings != null) {
                applySettings(settings);
                return true;
            }
            switch (command) {
                case "PAUSE": pauseCapture(); return true;
                case "RESUME": return resumeCapture();
                case "PING":
                    if (wantsAudio && microphone == null && resumeCapture(true)) return true;
                    queueState();
                    return true;
                case "MEASURE":
                    if (microphone == null || testRemaining != 0) return false;
                    testPacket = Arrays.copyOf(TEST, payload);
                    testRemaining = 8;
                    pump();
                    return true;
                default: return false;
            }
        }

        private void applySettings(MediaSettings settings) {
            AudioRecord input = microphone;
            audioRate = input == null ? settings.rate : Math.min(settings.rate, input.getSampleRate());
            videoBudget = settings.liveVideo;
            pausedVideoBudget = settings.pausedVideo;
            if (effectiveVideoBudget() == 0) videoPicture = null;
            if (audioConfigured) pump();
        }

        private void pauseCapture() {
            if (!audioConfigured) return;
            wantsAudio = false;
            stopCapture();
            publish(Phase.PAUSED, R.string.mic_paused_keep, null);
            queueState();
        }

        private boolean resumeCapture() {
            return resumeCapture(false);
        }

        private boolean resumeCapture(boolean recovering) {
            if (!audioConfigured) return false;
            if (microphone != null) {
                queueState();
                return true;
            }
            AudioRecord input = openMic();
            if (input == null) {
                publish(Phase.PAUSED, R.string.mic_resume_failed, null);
                return false;
            }
            startAudio(input, recovering);
            return true;
        }

        private void queueState() {
            if (pendingState != RESET || !wantsAudio) pendingState = wantsAudio ? LIVE : PAUSED;
            pump();
        }

        private int selectedPayload(String value) {
            if (!value.startsWith("TEST:") || value.length() > 8) return 0;
            try {
                int size = Integer.parseInt(value.substring(5));
                return size >= 20 && size <= testedPayload ? size : 0;
            } catch (NumberFormatException ignored) {
                return 0;
            }
        }

        private void probe(int attempt, int size) {
            if (session != this || generation != attempt || client == null || payload != 0) return;
            if (sending) {
                main.postDelayed(() -> probe(attempt, size), 40);
                return;
            }
            if (send(Arrays.copyOf(PROBE, size))) {
                testedPayload = Math.max(testedPayload, size);
            }
            for (int next : PROBE_SIZES) {
                if (next < size) {
                    main.postDelayed(() -> probe(attempt, next), 150);
                    return;
                }
            }
            main.postDelayed(() -> {
                if (testedPayload == 0) probe(attempt, size);
            }, 150);
        }

        private void checkContact(int attempt) {
            main.postDelayed(() -> {
                if (session != this || generation != attempt || client == null) return;
                if (SystemClock.elapsedRealtime() - lastContact < 45_000) {
                    checkContact(attempt);
                } else {
                    BluetoothDevice stale = client;
                    finishClient();
                    server.cancelConnection(stale);
                }
            }, 10_000);
        }

        private AudioRecord openMic() {
            for (int rate : new int[]{BleCodec.CAPTURE_RATE, 44_100, 16_000}) {
                AudioRecord input = openMic(rate);
                if (input != null) return input;
            }
            return null;
        }

        private AudioRecord openMic(int rate) {
            int minimum = AudioRecord.getMinBufferSize(rate, AudioFormat.CHANNEL_IN_MONO, AudioFormat.ENCODING_PCM_16BIT);
            if (minimum <= 0) return null;
            AudioRecord input = null;
            try {
                input = new AudioRecord(MediaRecorder.AudioSource.MIC, rate,
                        AudioFormat.CHANNEL_IN_MONO, AudioFormat.ENCODING_PCM_16BIT, Math.max(minimum, 2560));
                AudioManager manager = getSystemService(AudioManager.class);
                if (manager != null) {
                    for (AudioDeviceInfo device : manager.getDevices(AudioManager.GET_DEVICES_INPUTS)) {
                        if (device.getType() == AudioDeviceInfo.TYPE_BUILTIN_MIC && input.setPreferredDevice(device)) {
                            break;
                        }
                    }
                }
                input.startRecording();
                if (input.getRecordingState() == AudioRecord.RECORDSTATE_RECORDING) return input;
            } catch (RuntimeException error) {
                android.util.Log.w("PhoneMic", "Cannot start the phone microphone", error);
            }
            if (input != null) input.release();
            return null;
        }

        private boolean beginCapture(MediaSettings settings, boolean paused) {
            AudioRecord input = paused ? null : openMic();
            if (!paused && input == null) return false;
            PowerManager power = getSystemService(PowerManager.class);
            if (power != null && wakeLock == null) {
                wakeLock = power.newWakeLock(PowerManager.PARTIAL_WAKE_LOCK, "PhoneMic:session");
                wakeLock.acquire();
            }
            applySettings(settings);
            if (paused) {
                audioConfigured = true;
                pauseCapture();
            } else {
                startAudio(input, false);
            }
            return true;
        }

        private void startAudio(AudioRecord input, boolean recovering) {
            testRemaining = 0;
            testPacket = null;
            audioRate = Math.min(audioRate, input.getSampleRate());
            microphone = input;
            audioConfigured = true;
            wantsAudio = true;
            submittedPackets = 0;
            if (direct.supportsParallel()) directNotice = new byte[]{'P', 'M', 'D', 'C'};
            publish(Phase.LIVE, R.string.live_hint, null);
            pendingState = recovering ? RESET : LIVE;
            pump();
            int maximum = payload;
            new Thread(() -> capture(input, maximum), "PhoneMic BLE capture").start();
        }

        private void capture(AudioRecord input, int maximum) {
            BleCodec codec = new BleCodec(input.getSampleRate(), maximum, audioRate);
            short[] raw = new short[input.getSampleRate() / 50];
            int peak = 0;
            long lastReport = SystemClock.elapsedRealtime();
            try {
                while (microphone == input) {
                    int count = input.read(raw, 0, raw.length, AudioRecord.READ_BLOCKING);
                    if (count <= 0) break;
                    int requested = audioRate;
                    for (int i = 0; i < count; i++) {
                        short sample = raw[i];
                        peak = Math.max(peak, Math.abs((int) sample));
                        byte[] packet = codec.push(sample, requested);
                        if (packet == null) continue;
                        main.post(() -> {
                            if (microphone != input) return;
                            if (packets.size() == 4) packets.removeFirst();
                            packets.addLast(packet);
                            pump();
                        });
                    }
                    long now = SystemClock.elapsedRealtime();
                    if (now - lastReport >= 1000) {
                        int level = peak;
                        main.post(() -> updateCaptureStatus(input, level));
                        peak = 0;
                        lastReport = now;
                    }
                }
            } finally {
                main.post(() -> {
                    boolean recover = microphone == input && wantsAudio;
                    if (recover) stopCapture();
                    input.release();
                    if (recover) {
                        int attempt = generation;
                        main.postDelayed(() -> {
                            if (session == this && generation == attempt && wantsAudio && microphone == null) {
                                resumeCapture(true);
                            }
                        }, 300);
                    }
                });
            }
        }

        private void updateCaptureStatus(AudioRecord input, int peak) {
            if (input != microphone) return;
            if (Build.VERSION.SDK_INT >= 29) {
                AudioRecordingConfiguration configuration = input.getActiveRecordingConfiguration();
                if (configuration != null && configuration.isClientSilenced()) {
                    publish(Phase.LIVE, R.string.mic_system_muted, null);
                    return;
                }
            }
            if (peak == 0) {
                publish(Phase.LIVE, R.string.mic_silence, null, submittedPackets);
            } else {
                String level = String.format(Locale.ROOT, "%.0f dBFS", 20 * Math.log10(peak / 32768.0));
                publish(Phase.LIVE, R.string.mic_packet_count, null, level, submittedPackets);
            }
        }

        private void pump() {
            if (sending || client == null || session != this) return;
            if (pendingState != null) {
                if (send(pendingState)) pendingState = null;
                else main.postDelayed(this::pump, 35);
                return;
            }
            if (videoState != null) {
                if (send(videoState)) videoState = null;
                else main.postDelayed(this::pump, 35);
                return;
            }
            if (!audioConfigured && testRemaining > 0) {
                sendTestPacket();
                return;
            }
            if (directNotice != null) {
                if (send(directNotice)) directNotice = null;
                else main.postDelayed(this::pump, 35);
                return;
            }
            byte[] packet = microphone == null ? null : packets.peekFirst();
            if (packet != null) {
                sendingAudio = send(packet);
                if (sendingAudio) packets.removeFirst();
                else main.postDelayed(this::pump, 10);
            } else if (microphone != null && testRemaining > 0) {
                sendTestPacket();
            } else {
                videoFragment();
            }
        }

        private void sendTestPacket() {
            if (send(testPacket)) testRemaining--;
            else main.postDelayed(this::pump, 35);
        }

        private void videoFragment() {
            int budget = effectiveVideoBudget();
            if (videoPicture == null || budget == 0 || cameraOverWifi()) return;
            long wait = nextFragmentAt - SystemClock.elapsedRealtime();
            if (wait > 0) {
                if (!videoWakeScheduled) {
                    videoWakeScheduled = true;
                    main.postDelayed(() -> {
                        videoWakeScheduled = false;
                        pump();
                    }, wait);
                }
                return;
            }
            int count = Math.min(videoPicture.length - videoOffset, payload - 11);
            if (count <= 0) return;
            byte[] fragment = Arrays.copyOf(VIDEO_HEADER, 11 + count);
            fragment[5] = (byte) videoId;
            fragment[6] = (byte) (videoId >>> 8);
            fragment[7] = (byte) videoOffset;
            fragment[8] = (byte) (videoOffset >>> 8);
            fragment[9] = (byte) videoPicture.length;
            fragment[10] = (byte) (videoPicture.length >>> 8);
            System.arraycopy(videoPicture, videoOffset, fragment, 11, count);
            if (send(fragment)) {
                videoOffset += count;
                nextFragmentAt = SystemClock.elapsedRealtime() + fragment.length * 1000L / budget;
                if (videoOffset == videoPicture.length) videoPicture = null;
            } else {
                main.postDelayed(this::pump, 40);
            }
        }

        @SuppressWarnings("deprecation")
        private boolean send(byte[] packet) {
            if (Build.VERSION.SDK_INT >= 33) {
                sending = server.notifyCharacteristicChanged(client, audio, false, packet) == 0;
            } else {
                audio.setValue(packet);
                sending = server.notifyCharacteristicChanged(client, audio, false);
            }
            return sending;
        }

        @Override
        public void onNotificationSent(BluetoothDevice device, int result) {
            main.post(() -> {
                if (session != this || !device.equals(client)) return;
                sending = false;
                if (!sendingAudio) {
                    pump();
                    return;
                }
                sendingAudio = false;
                if (result == BluetoothGatt.GATT_SUCCESS) submittedPackets++;
                pump();
            });
        }

        private void finishClient() {
            wantsAudio = false;
            stopCapture();
            if (wakeLock != null) {
                if (wakeLock.isHeld()) wakeLock.release();
                wakeLock = null;
            }
            closeLan();
            closeDirect();
            cameraRunning = false;
            videoKey = null;
            videoAddresses.clear();
            videoBudget = 0;
            pausedVideoBudget = 0;
            videoSource = 'A';
            videoPicture = null;
            videoState = null;
            client = null;
            sending = false;
            sendingAudio = false;
            generation++;
            payload = 0;
            audioConfigured = false;
            pendingState = null;
            if (session == this) showCode();
        }

        private void stopCapture() {
            AudioRecord input = microphone;
            microphone = null;
            packets.clear();
            testRemaining = 0;
            testPacket = null;
            if (input != null) {
                try { input.stop(); } catch (IllegalStateException ignored) {}
            }
        }

        private void showCode() {
            publish(Phase.WAITING, R.string.pairing_hint, code);
        }

        void close() {
            finishClient();
            advertiser.stopAdvertising(advertising);
            if (server != null) server.close();
        }
    }

    private static final class Startup {
        final int payload;
        final int rate;
        final boolean paused;

        Startup(int payload, int rate, boolean paused) {
            this.payload = payload;
            this.rate = rate;
            this.paused = paused;
        }

        static Startup parse(String command, int maximum) {
            if (!command.startsWith("START:") || command.length() > 17) return null;
            String[] fields = command.substring(6).split(":", -1);
            if (fields.length != 3 || !("L".equals(fields[2]) || "P".equals(fields[2]))) return null;
            try {
                int payload = Integer.parseInt(fields[0]);
                int rate = Integer.parseInt(fields[1]);
                if (payload < 20 || payload > maximum || rate < BleCodec.MIN_RATE || rate > BleCodec.CAPTURE_RATE) return null;
                return new Startup(payload, rate, "P".equals(fields[2]));
            } catch (NumberFormatException invalid) {
                return null;
            }
        }
    }

    private static final class MediaSettings {
        final int rate;
        final int liveVideo;
        final int pausedVideo;

        MediaSettings(int rate, int liveVideo, int pausedVideo) {
            this.rate = rate;
            this.liveVideo = liveVideo;
            this.pausedVideo = pausedVideo;
        }

        static MediaSettings parse(String command) {
            if (!command.startsWith("FMT:") || command.length() > 19) return null;
            String[] fields = command.substring(4).split(":", -1);
            if (fields.length != 3) return null;
            try {
                int rate = Integer.parseInt(fields[0]);
                int live = Integer.parseInt(fields[1]);
                int paused = Integer.parseInt(fields[2]);
                if (rate < BleCodec.MIN_RATE || rate > BleCodec.CAPTURE_RATE
                        || live < 0 || paused < live || paused > 8000) return null;
                return new MediaSettings(rate, live, paused);
            } catch (NumberFormatException invalid) {
                return null;
            }
        }
    }

    private static final class DirectFragments {
        private byte[] bytes;
        private int received;
        private int token;

        static int token(byte[] packet) {
            return (packet[4] & 255) | ((packet[5] & 255) << 8);
        }

        byte[] accept(byte[] packet, int maximum) {
            int id = token(packet);
            int offset = packet[6] & 255;
            int length = packet[7] & 255;
            int count = packet.length - 8;
            if (length == 0 || length > maximum || offset + count > length) return null;
            if (offset == 0) {
                bytes = new byte[length];
                token = id;
                received = 0;
            }
            if (bytes == null || token != id || bytes.length != length || received != offset) return null;
            System.arraycopy(packet, 8, bytes, offset, count);
            received += count;
            if (received != length) return null;
            byte[] complete = bytes;
            clear();
            return complete;
        }

        void clear() {
            bytes = null;
            received = 0;
        }
    }
}
