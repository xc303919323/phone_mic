package cn.local.phonemic;

import android.content.Context;
import android.net.ConnectivityManager;
import android.net.LinkAddress;
import android.net.LinkProperties;
import android.net.Network;
import android.net.NetworkCapabilities;
import android.net.RouteInfo;
import android.os.SystemClock;

import java.io.BufferedInputStream;
import java.io.BufferedOutputStream;
import java.io.DataInputStream;
import java.io.DataOutputStream;
import java.io.IOException;
import java.net.InetAddress;
import java.net.InetSocketAddress;
import java.net.Socket;
import java.nio.ByteBuffer;
import java.security.GeneralSecurityException;
import java.security.SecureRandom;
import java.util.Arrays;
import java.util.List;
import javax.crypto.Cipher;
import javax.crypto.spec.GCMParameterSpec;
import javax.crypto.spec.SecretKeySpec;

/** Sends the current camera frame to the paired desktop on the local network. */
final class LanPreview implements AutoCloseable {
    static final int MAX_FRAME_BYTES = 512 * 1024;
    private final SecretKeySpec key;
    private final List<InetSocketAddress> addresses;
    private final ConnectivityManager networks;
    private final Network directNetwork;
    private final Runnable routeChanged;
    private final Object pending = new Object();
    private final Thread worker;
    private byte[] next;
    private boolean cleared;
    private volatile boolean closed;
    private volatile boolean ready;
    private volatile Socket socket;

    LanPreview(Context context, byte[] key, List<InetSocketAddress> addresses, Network directNetwork, Runnable routeChanged) {
        this.key = new SecretKeySpec(key, "AES");
        this.addresses = addresses;
        networks = context.getSystemService(ConnectivityManager.class);
        this.directNetwork = directNetwork;
        this.routeChanged = routeChanged;
        worker = new Thread(this::run, "PhoneMic LAN camera");
        worker.start();
    }

    boolean ready() {
        return ready && !closed;
    }

    private void setReady(boolean value) {
        if (ready == value) return;
        ready = value;
        routeChanged.run();
    }

    void frame(byte[] jpeg) {
        if (!ready() || jpeg.length > MAX_FRAME_BYTES) return;
        synchronized (pending) {
            next = jpeg;
            pending.notifyAll();
        }
    }

    void clear() {
        synchronized (pending) {
            next = null;
            cleared = true;
            pending.notifyAll();
        }
    }

    @SuppressWarnings("deprecation")
    private Network wifiFor(InetSocketAddress address) {
        if (networks == null) return null;
        for (Network network : networks.getAllNetworks()) {
            NetworkCapabilities capabilities = networks.getNetworkCapabilities(network);
            if (capabilities == null || !capabilities.hasTransport(NetworkCapabilities.TRANSPORT_WIFI)) continue;
            LinkProperties link = networks.getLinkProperties(network);
            if (link == null) continue;
            for (RouteInfo route : link.getRoutes()) {
                if (route.getDestination().getPrefixLength() > 0
                        && route.getDestination().contains(address.getAddress())) return network;
            }
        }
        return null;
    }

    @SuppressWarnings("deprecation")
    private boolean usesNonWifiNetwork(InetAddress source) {
        if (networks == null) return false;
        for (Network network : networks.getAllNetworks()) {
            NetworkCapabilities capabilities = networks.getNetworkCapabilities(network);
            if (capabilities == null || capabilities.hasTransport(NetworkCapabilities.TRANSPORT_WIFI)) continue;
            LinkProperties link = networks.getLinkProperties(network);
            if (link == null) continue;
            for (LinkAddress address : link.getLinkAddresses()) {
                if (address.getAddress().equals(source)) return true;
            }
        }
        return false;
    }

    private void run() {
        while (!closed) {
            for (InetSocketAddress address : addresses) {
                if (closed) return;
                try (Socket connection = new Socket()) {
                    socket = connection;
                    if (closed) return;
                    Network wifi = directNetwork == null ? wifiFor(address) : directNetwork;
                    if (wifi != null) wifi.bindSocket(connection);
                    connection.connect(address, 850);
                    // The phone's hotspot may not appear as an upstream Network.
                    if (wifi == null && usesNonWifiNetwork(connection.getLocalAddress())) continue;
                    connection.setSoTimeout(2000);
                    connection.setTcpNoDelay(true);
                    transfer(connection);
                } catch (IOException | GeneralSecurityException error) {
                    android.util.Log.d("PhoneMic", "LAN camera connection ended");
                } finally {
                    setReady(false);
                    synchronized (pending) {
                        next = null;
                        cleared = false;
                    }
                    socket = null;
                }
            }
            synchronized (pending) {
                if (!closed) awaitFrame(1600);
            }
        }
    }

    private void transfer(Socket connection) throws IOException, GeneralSecurityException {
        DataInputStream input = new DataInputStream(new BufferedInputStream(connection.getInputStream()));
        DataOutputStream output = new DataOutputStream(new BufferedOutputStream(connection.getOutputStream()));
        byte[] prefix = new byte[8];
        new SecureRandom().nextBytes(prefix);
        output.write(new byte[]{'P', 'M', 'V', '1'});
        output.write(prefix);
        writeRecord(output, prefix, 0, new byte[]{0});
        readAck(input, prefix, -1);
        setReady(true);
        long heartbeat = SystemClock.elapsedRealtime();
        for (int sequence = 1; sequence < Integer.MAX_VALUE && !closed;) {
            byte[] jpeg = null;
            boolean clear;
            synchronized (pending) {
                long remaining = 1000 - (SystemClock.elapsedRealtime() - heartbeat);
                if (next == null && !cleared && remaining > 0 && !closed) {
                    awaitFrame(remaining);
                    continue;
                }
                clear = cleared;
                if (clear) {
                    cleared = false;
                } else {
                    jpeg = next;
                    next = null;
                }
            }
            if (closed) return;
            byte[] record = new byte[jpeg == null ? 1 : 1 + jpeg.length];
            if (jpeg != null) {
                record[0] = 1;
                System.arraycopy(jpeg, 0, record, 1, jpeg.length);
            } else if (clear) {
                record[0] = 2;
            }
            writeRecord(output, prefix, sequence, record);
            readAck(input, prefix, sequence | Integer.MIN_VALUE);
            sequence++;
            heartbeat = SystemClock.elapsedRealtime();
        }
    }

    private void awaitFrame(long time) {
        try {
            pending.wait(time);
        } catch (InterruptedException interrupted) {
            Thread.currentThread().interrupt();
            closed = true;
        }
    }

    private Cipher cipher(int mode, byte[] prefix, int sequence) throws GeneralSecurityException {
        byte[] nonce = ByteBuffer.allocate(12).put(prefix).putInt(sequence).array();
        Cipher cipher = Cipher.getInstance("AES/GCM/NoPadding");
        cipher.init(mode, key, new GCMParameterSpec(128, nonce));
        return cipher;
    }

    private void writeRecord(DataOutputStream output, byte[] prefix, int sequence, byte[] record)
            throws GeneralSecurityException, IOException {
        byte[] encrypted = cipher(Cipher.ENCRYPT_MODE, prefix, sequence).doFinal(record);
        output.writeInt(encrypted.length);
        output.write(encrypted);
        output.flush();
    }

    private void readAck(DataInputStream input, byte[] prefix, int sequence)
            throws GeneralSecurityException, IOException {
        if (input.readInt() != 17) throw new IOException("Invalid camera acknowledgement");
        byte[] encrypted = new byte[17];
        input.readFully(encrypted);
        byte[] ack = cipher(Cipher.DECRYPT_MODE, prefix, sequence).doFinal(encrypted);
        if (!Arrays.equals(ack, new byte[]{0})) throw new IOException("Invalid camera acknowledgement");
    }

    @Override
    public void close() {
        closed = true;
        synchronized (pending) {
            pending.notifyAll();
        }
        Socket connection = socket;
        if (connection != null) {
            try { connection.close(); } catch (IOException ignored) {}
        }
    }
}
