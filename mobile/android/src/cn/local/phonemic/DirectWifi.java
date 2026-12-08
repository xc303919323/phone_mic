package cn.local.phonemic;

import android.Manifest;
import android.annotation.SuppressLint;
import android.content.Context;
import android.content.pm.PackageManager;
import android.net.ConnectivityManager;
import android.net.LinkProperties;
import android.net.Network;
import android.net.NetworkCapabilities;
import android.net.NetworkRequest;
import android.net.RouteInfo;
import android.net.wifi.WifiManager;
import android.net.wifi.WifiNetworkSpecifier;
import android.os.Build;
import android.os.Handler;

import java.net.Inet4Address;
import java.net.InetAddress;

final class DirectWifi implements AutoCloseable {
    interface Listener {
        void ready(Network network, Inet4Address host);
        void unavailable();
    }

    private final WifiManager wifi;
    private final ConnectivityManager connectivity;
    private final Handler main;
    private ConnectivityManager.NetworkCallback active;
    private ConnectivityManager.NetworkCallback infrastructure;

    DirectWifi(Context context, Handler main) {
        wifi = context.getApplicationContext().getSystemService(WifiManager.class);
        connectivity = context.getSystemService(ConnectivityManager.class);
        this.main = main;
    }

    static String permission() {
        return Build.VERSION.SDK_INT >= 33
                ? Manifest.permission.NEARBY_WIFI_DEVICES : Manifest.permission.ACCESS_FINE_LOCATION;
    }

    static boolean allowed(Context context) {
        return context.checkSelfPermission(permission()) == PackageManager.PERMISSION_GRANTED;
    }

    boolean supportsParallel() {
        return Build.VERSION.SDK_INT >= 31 && wifi != null && connectivity != null
                && wifi.isStaConcurrencyForLocalOnlyConnectionsSupported();
    }

    @SuppressLint("MissingPermission")
    void join(String ssid, String password, Listener listener) {
        close();
        if (!supportsParallel() || !wifi.isWifiEnabled()) {
            listener.unavailable();
            return;
        }
        try {
            final Network original = infrastructureWifi();
            NetworkRequest request = new NetworkRequest.Builder()
                    .addTransportType(NetworkCapabilities.TRANSPORT_WIFI)
                    .removeCapability(NetworkCapabilities.NET_CAPABILITY_INTERNET)
                    .setNetworkSpecifier(new WifiNetworkSpecifier.Builder()
                            .setSsid(ssid)
                            .setWpa2Passphrase(password)
                            .build())
                    .build();
            ConnectivityManager.NetworkCallback peer = new ConnectivityManager.NetworkCallback() {
                private boolean reported;

                @Override public void onCapabilitiesChanged(Network network, NetworkCapabilities capabilities) {
                    if (network.equals(original) || capabilities.hasCapability(NetworkCapabilities.NET_CAPABILITY_INTERNET)) {
                        rejected();
                    }
                }

                @Override public void onLinkPropertiesChanged(Network network, LinkProperties links) {
                    if (active != this || reported) return;
                    if (network.equals(original) || network.equals(connectivity.getActiveNetwork())
                            || (original != null && connectivity.getNetworkCapabilities(original) == null)) {
                        rejected();
                        return;
                    }
                    Inet4Address host = hostAddress(links);
                    if (host != null) {
                        reported = true;
                        listener.ready(network, host);
                    }
                }

                @Override public void onUnavailable() {
                    rejected();
                }

                @Override public void onLost(Network network) {
                    rejected();
                }

                private void rejected() {
                    if (active != this) return;
                    close();
                    listener.unavailable();
                }
            };
            active = peer;
            if (original != null) {
                infrastructure = new ConnectivityManager.NetworkCallback() {
                    @Override public void onLost(Network network) {
                        if (active != peer || !network.equals(original)) return;
                        close();
                        listener.unavailable();
                    }
                };
                connectivity.registerNetworkCallback(new NetworkRequest.Builder()
                        .addTransportType(NetworkCapabilities.TRANSPORT_WIFI)
                        .addCapability(NetworkCapabilities.NET_CAPABILITY_INTERNET)
                        .build(), infrastructure, main);
            }
            connectivity.requestNetwork(request, peer, main, 45_000);
        } catch (RuntimeException unavailable) {
            close();
            listener.unavailable();
        }
    }

    @SuppressWarnings("deprecation")
    private Network infrastructureWifi() {
        for (Network network : connectivity.getAllNetworks()) {
            NetworkCapabilities capabilities = connectivity.getNetworkCapabilities(network);
            if (capabilities != null && capabilities.hasTransport(NetworkCapabilities.TRANSPORT_WIFI)
                    && !capabilities.hasTransport(NetworkCapabilities.TRANSPORT_VPN)
                    && capabilities.hasCapability(NetworkCapabilities.NET_CAPABILITY_INTERNET)) {
                return network;
            }
        }
        return null;
    }

    private static Inet4Address hostAddress(LinkProperties links) {
        Inet4Address server = links.getDhcpServerAddress();
        if (server != null && server.isSiteLocalAddress()) return server;
        for (RouteInfo route : links.getRoutes()) {
            InetAddress gateway = route.getGateway();
            if (route.isDefaultRoute() && gateway instanceof Inet4Address && gateway.isSiteLocalAddress()) {
                return (Inet4Address) gateway;
            }
        }
        return null;
    }

    @Override public void close() {
        ConnectivityManager.NetworkCallback previous = active;
        ConnectivityManager.NetworkCallback original = infrastructure;
        active = null;
        infrastructure = null;
        release(previous);
        release(original);
    }

    private void release(ConnectivityManager.NetworkCallback previous) {
        if (previous != null) {
            try {
                connectivity.unregisterNetworkCallback(previous);
            } catch (IllegalArgumentException alreadyReleased) {
                // The system releases a request as part of a timeout.
            }
        }
    }
}
