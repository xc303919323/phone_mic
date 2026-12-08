package cn.local.phonemic;

import android.Manifest;
import android.app.Activity;
import android.content.ComponentName;
import android.content.Context;
import android.content.Intent;
import android.content.ServiceConnection;
import android.content.pm.PackageManager;
import android.content.res.ColorStateList;
import android.graphics.Color;
import android.graphics.Insets;
import android.graphics.Typeface;
import android.graphics.drawable.GradientDrawable;
import android.graphics.drawable.RippleDrawable;
import android.os.Build;
import android.os.Bundle;
import android.os.IBinder;
import android.view.Gravity;
import android.view.View;
import android.view.WindowInsets;
import android.widget.Button;
import android.widget.ImageView;
import android.widget.LinearLayout;
import android.widget.PopupMenu;
import android.widget.ProgressBar;
import android.widget.ScrollView;
import android.widget.TextView;

import java.util.ArrayList;

public final class BleActivity extends Activity {
    private static final int BACKGROUND = 0xfff3f6fb;
    private static final int SURFACE = Color.WHITE;
    private static final int TEXT = 0xff172341;
    private static final int MUTED = 0xff52607a;
    private static final int ACCENT = 0xff2862db;
    private static final int SOFT_ACCENT = 0xffeaf0fe;
    private static final int BORDER = 0xffe3e9f4;

    private PhoneMicService service;
    private boolean bound;
    private PhoneMicService.State state = new PhoneMicService.State(
            PhoneMicService.Phase.IDLE, R.string.idle_hint, null);
    private TextView badge;
    private TextView headline;
    private TextView description;
    private LinearLayout meters;
    private Meter soundMeter;
    private Meter sampleRateMeter;
    private LinearLayout codePanel;
    private TextView code;
    private Button mainAction;
    private Button stopAction;
    private LinearLayout cameraPanel;
    private LinearLayout cameraActions;
    private TextView cameraStatus;
    private Button cameraAction;
    private Button cameraSwitch;
    private int lenses;
    private boolean cameraFront;
    private boolean cameraSwitching;
    private CameraFeed camera;
    private final PhoneMicService.Listener listener = new PhoneMicService.Listener() {
        @Override public void onState(PhoneMicService.State current) { render(current); }

        @Override public void onMeter(int peak, int rate) { renderMeter(peak, rate); }
    };
    private final ServiceConnection connection = new ServiceConnection() {
        @Override public void onServiceConnected(ComponentName name, IBinder binder) {
            service = ((PhoneMicService.LocalBinder) binder).service();
            service.setCameraControl(new PhoneMicService.CameraControl() {
                @Override public boolean select(boolean front) {
                    return selectLens(front);
                }

                @Override public boolean requestDirectWifiPermission() {
                    if (isFinishing() || Build.VERSION.SDK_INT < 31) return false;
                    String[] permissions = Build.VERSION.SDK_INT >= 33
                            ? new String[]{DirectWifi.permission()}
                            : new String[]{Manifest.permission.ACCESS_FINE_LOCATION, Manifest.permission.ACCESS_COARSE_LOCATION};
                    requestPermissions(permissions, 3);
                    return true;
                }

                @Override public void onCameraRouteChanged() {
                    updateCameraRoute();
                }
            });
            service.observe(listener);
            updateCameraRoute();
        }

        @Override public void onServiceDisconnected(ComponentName name) {
            service = null;
            render(new PhoneMicService.State(PhoneMicService.Phase.IDLE, R.string.service_closed, null));
        }
    };

    @Override
    protected void attachBaseContext(Context base) {
        super.attachBaseContext(Languages.apply(base));
    }

    @Override
    protected void onCreate(Bundle savedState) {
        super.onCreate(savedState);

        ScrollView root = new ScrollView(this);
        root.setFillViewport(true);
        root.setBackgroundColor(BACKGROUND);
        root.setVerticalScrollBarEnabled(false);
        if (Build.VERSION.SDK_INT >= 30) {
            getWindow().setDecorFitsSystemWindows(false);
            root.setOnApplyWindowInsetsListener((view, insets) -> {
                Insets bars = insets.getInsets(WindowInsets.Type.systemBars() | WindowInsets.Type.displayCutout());
                view.setPadding(bars.left, bars.top, bars.right, bars.bottom);
                return insets;
            });
        }

        LinearLayout page = column();
        page.setPadding(dp(24), dp(26), dp(24), dp(24));
        root.addView(page);

        LinearLayout header = new LinearLayout(this);
        header.setGravity(Gravity.CENTER_VERTICAL);
        ImageView icon = new ImageView(this);
        icon.setImageDrawable(getApplicationInfo().loadIcon(getPackageManager()));
        header.addView(icon, new LinearLayout.LayoutParams(dp(48), dp(48)));
        LinearLayout brand = column();
        brand.setPadding(dp(12), 0, 0, 0);
        brand.addView(text("PhoneMic", 23, TEXT, true));
        brand.addView(text(getString(R.string.brand_description), 13, MUTED, false));
        header.addView(brand, new LinearLayout.LayoutParams(0, -2, 1f));
        Button language = button(false);
        language.setText(R.string.language);
        language.setOnClickListener(view -> chooseLanguage(language));
        header.addView(language, new LinearLayout.LayoutParams(-2, dp(40)));
        page.addView(header);

        LinearLayout card = column();
        card.setPadding(dp(20), dp(20), dp(20), dp(20));
        card.setBackground(shape(SURFACE, 20, BORDER));
        LinearLayout.LayoutParams cardLayout = new LinearLayout.LayoutParams(-1, -2);
        cardLayout.topMargin = dp(26);
        page.addView(card, cardLayout);

        badge = text(getString(R.string.not_connected), 12, ACCENT, true);
        badge.setPadding(dp(10), dp(5), dp(10), dp(5));
        badge.setBackground(shape(SOFT_ACCENT, 20, 0));
        card.addView(badge, new LinearLayout.LayoutParams(-2, -2));

        headline = text(getString(R.string.connect_pc), 28, TEXT, true);
        addWithTop(card, headline, 13);
        description = text("", 15, MUTED, false);
        description.setLineSpacing(dp(3), 1);
        addWithTop(card, description, 8);

        meters = column();
        soundMeter = new Meter(meters, R.string.sound_level);
        sampleRateMeter = new Meter(meters, R.string.sample_rate);
        addWithTop(card, meters, 16);

        codePanel = column();
        codePanel.setPadding(dp(14), dp(12), dp(14), dp(13));
        codePanel.setBackground(shape(SOFT_ACCENT, 13, 0));
        codePanel.addView(text(getString(R.string.pairing_code), 12, ACCENT, true));
        code = text("", 34, TEXT, true);
        code.setTypeface(Typeface.MONOSPACE, Typeface.BOLD);
        code.setLetterSpacing(0.11f);
        codePanel.addView(code);
        addWithTop(card, codePanel, 18);

        LinearLayout controls = new LinearLayout(this);
        mainAction = button(true);
        mainAction.setOnClickListener(view -> {
            switch (state.phase) {
                case IDLE: requestStart(); break;
                case LIVE: send(PhoneMicService.PAUSE); break;
                case PAUSED: send(PhoneMicService.RESUME); break;
                default: send(PhoneMicService.STOP); break;
            }
        });
        controls.addView(mainAction, new LinearLayout.LayoutParams(0, dp(48), 1));
        stopAction = button(false);
        stopAction.setText(getString(R.string.stop));
        stopAction.setOnClickListener(view -> send(PhoneMicService.STOP));
        LinearLayout.LayoutParams stopLayout = new LinearLayout.LayoutParams(dp(92), dp(48));
        stopLayout.leftMargin = dp(10);
        controls.addView(stopAction, stopLayout);
        addWithTop(card, controls, 20);

        cameraPanel = column();
        cameraPanel.setPadding(dp(20), dp(16), dp(20), dp(16));
        cameraPanel.setBackground(shape(SURFACE, 20, BORDER));
        cameraPanel.addView(text(getString(R.string.camera), 20, TEXT, true));
        lenses = CameraFeed.lenses(this);
        cameraFront = (lenses & CameraFeed.FRONT) != 0;
        cameraStatus = text(getString(R.string.camera_hint), 14, MUTED, false);
        addWithTop(cameraPanel, cameraStatus, 6);
        cameraAction = button(false);
        cameraAction.setText(getString(R.string.camera_open));
        cameraAction.setMinHeight(dp(44));
        cameraAction.setOnClickListener(view -> {
            if (camera != null) stopCamera();
            else if (service == null || !service.cameraWifiReady()) updateCameraRoute();
            else if (checkSelfPermission(Manifest.permission.CAMERA) != PackageManager.PERMISSION_GRANTED) {
                requestPermissions(new String[]{Manifest.permission.CAMERA}, 2);
            } else startCamera();
        });
        cameraSwitch = button(false);
        cameraSwitch.setMinHeight(dp(44));
        cameraSwitch.setOnClickListener(view -> selectLens(!cameraFront));
        cameraSwitch.setVisibility(View.GONE);
        cameraActions = new LinearLayout(this);
        cameraActions.addView(cameraAction, new LinearLayout.LayoutParams(0, dp(44), 1f));
        LinearLayout.LayoutParams lensLayout = new LinearLayout.LayoutParams(0, dp(44), 1f);
        lensLayout.leftMargin = dp(10);
        cameraActions.addView(cameraSwitch, lensLayout);
        addWithTop(cameraPanel, cameraActions, 12);
        addWithTop(page, cameraPanel, 12);
        setContentView(root);
        render(state);
    }

    private void chooseLanguage(View anchor) {
        PopupMenu menu = new PopupMenu(this, anchor);
        String selected = Languages.preference(this);
        menu.getMenu().add(1, 1, 0, R.string.system_language).setChecked(Languages.SYSTEM.equals(selected));
        menu.getMenu().add(1, 2, 1, "简体中文").setChecked(Languages.CHINESE.equals(selected));
        menu.getMenu().add(1, 3, 2, "English").setChecked(Languages.ENGLISH.equals(selected));
        menu.getMenu().setGroupCheckable(1, true, true);
        menu.setOnMenuItemClickListener(item -> {
            String choice = item.getItemId() == 2 ? Languages.CHINESE
                    : item.getItemId() == 3 ? Languages.ENGLISH : Languages.SYSTEM;
            Languages.choose(this, choice);
            return true;
        });
        menu.show();
    }

    @Override
    protected void onStart() {
        super.onStart();
        bound = bindService(new Intent(this, PhoneMicService.class), connection, BIND_AUTO_CREATE);
    }

    @Override
    protected void onStop() {
        if (camera != null) stopCamera();
        if (service != null) {
            service.setCameraControl(null);
            service.removeListener(listener);
        }
        service = null;
        if (bound) unbindService(connection);
        bound = false;
        super.onStop();
    }

    private void render(PhoneMicService.State current) {
        state = current;
        boolean activeClient = current.phase == PhoneMicService.Phase.LIVE
                || current.phase == PhoneMicService.Phase.PAUSED;
        if (!activeClient) stopCamera();
        updateCameraRoute();
        stopAction.setVisibility(activeClient ? View.VISIBLE : View.GONE);
        codePanel.setVisibility(current.code == null ? View.GONE : View.VISIBLE);
        code.setText(current.code);
        meters.setVisibility(current.phase == PhoneMicService.Phase.LIVE ? View.VISIBLE : View.GONE);
        description.setVisibility(current.message == R.string.live_hint ? View.GONE : View.VISIBLE);
        description.setText(getString(current.message, current.args));
        switch (current.phase) {
            case LIVE:
                badge.setText(getString(R.string.sending));
                headline.setText(getString(R.string.mic_live));
                mainAction.setText(getString(R.string.pause_mic));
                break;
            case PAUSED:
                badge.setText("已暂停");
                headline.setText(getString(R.string.mic_paused));
                mainAction.setText(getString(R.string.resume_mic));
                break;
            case CONNECTING:
            case WAITING:
                badge.setText(current.phase == PhoneMicService.Phase.CONNECTING ? getString(R.string.connecting) : getString(R.string.waiting_connection));
                headline.setText(getString(R.string.connect_pc));
                mainAction.setText(getString(R.string.broadcast_stop));
                break;
            default:
                badge.setText(getString(R.string.not_connected));
                headline.setText(getString(R.string.connect_pc));
                mainAction.setText(getString(R.string.broadcast_start));
                break;
        }
    }

    private void renderMeter(int peak, int rate) {
        if (state.phase != PhoneMicService.Phase.LIVE) return;
        double db = peak == 0 ? -60 : 20 * Math.log10(peak / 32768.0);
        soundMeter.set(peak == 0 ? getString(R.string.no_sound)
                : getString(R.string.sound_level_value, Math.round(db)), (db + 60) / 60);
        sampleRateMeter.set(getString(R.string.sample_rate_value, rate), rate / (double) BleCodec.CAPTURE_RATE);
    }

    private void requestStart() {
        ArrayList<String> permissions = new ArrayList<>();
        permissions.add(Manifest.permission.RECORD_AUDIO);
        if (Build.VERSION.SDK_INT >= 31) {
            permissions.add(Manifest.permission.BLUETOOTH_CONNECT);
            permissions.add(Manifest.permission.BLUETOOTH_ADVERTISE);
        }
        if (Build.VERSION.SDK_INT >= 33) permissions.add(Manifest.permission.POST_NOTIFICATIONS);
        permissions.removeIf(permission -> checkSelfPermission(permission) == PackageManager.PERMISSION_GRANTED);
        if (permissions.isEmpty()) begin();
        else requestPermissions(permissions.toArray(new String[0]), 1);
    }

    @Override
    public void onRequestPermissionsResult(int request, String[] permissions, int[] results) {
        super.onRequestPermissionsResult(request, permissions, results);
        if (request == 3) {
            if (service != null) service.directPermissionResult();
            return;
        }
        if (request == 2) {
            if (results.length > 0 && results[0] == PackageManager.PERMISSION_GRANTED) startCamera();
            else cameraStatus.setText(getString(R.string.camera_permissions));
            return;
        }
        if (request != 1 || results.length == 0) return;
        for (int index = 0; index < results.length; index++) {
            if (results[index] != PackageManager.PERMISSION_GRANTED
                    && !Manifest.permission.POST_NOTIFICATIONS.equals(permissions[index])) {
                description.setText(getString(R.string.permissions_required));
                return;
            }
        }
        begin();
    }

    private void begin() {
        try {
            startForegroundService(new Intent(this, PhoneMicService.class).setAction(PhoneMicService.START));
        } catch (RuntimeException error) {
            android.util.Log.w("PhoneMic", "Cannot start PhoneMic service", error);
            description.setText(getString(R.string.mic_permission_retry));
        }
    }

    private void send(String action) {
        startService(new Intent(this, PhoneMicService.class).setAction(action));
    }

    @SuppressWarnings("deprecation")
    private void startCamera() {
        PhoneMicService connected = service;
        if (connected == null || camera != null || cameraPanel.getVisibility() != View.VISIBLE) return;
        if (!connected.cameraWifiReady()) {
            updateCameraRoute();
            return;
        }
        cameraSwitching = true;
        cameraStatus.setText(getString(R.string.camera_opening));
        cameraAction.setText(getString(R.string.camera_close));
        camera = new CameraFeed(this, getWindowManager().getDefaultDisplay(), cameraFront,
                connected::cameraWifiReady, new CameraFeed.Observer() {
            @Override public void ready(CameraFeed source, boolean front) {
                runOnUiThread(() -> {
                    if (camera != source || service != connected) return;
                    if (!connected.hasCameraWifi()) {
                        updateCameraRoute();
                        return;
                    }
                    cameraFront = front;
                    cameraSwitching = false;
                    cameraSwitch.setText(front ? R.string.camera_switch_rear : R.string.camera_switch_front);
                    cameraSwitch.setVisibility(lenses == (CameraFeed.FRONT | CameraFeed.REAR) ? View.VISIBLE : View.GONE);
                    connected.cameraReady(front, lenses);
                    updateCameraRoute();
                });
            }

            @Override public void frame(CameraFeed source, byte[] picture) {
                runOnUiThread(() -> {
                    if (camera == source && service == connected && !cameraSwitching) {
                        connected.cameraFrame(picture);
                    }
                });
            }

            @Override public void failed(CameraFeed source, int message) {
                runOnUiThread(() -> {
                    if (camera != source) return;
                    stopCamera();
                    cameraStatus.setText(message);
                });
            }
        });
    }

    private boolean selectLens(boolean front) {
        if (camera == null || service == null || !service.cameraWifiReady() || cameraSwitching
                || (lenses & (front ? CameraFeed.FRONT : CameraFeed.REAR)) == 0) {
            return false;
        }
        if (cameraFront == front) return true;
        cameraSwitching = true;
        cameraSwitch.setEnabled(false);
        cameraStatus.setText(getString(R.string.camera_switching));
        if (service != null) service.cameraSwitching();
        camera.select(front);
        return true;
    }

    private void stopCamera() {
        CameraFeed previous = camera;
        camera = null;
        if (service != null) service.cameraClosed();
        if (previous == null) return;
        previous.close();
        cameraSwitching = false;
        cameraSwitch.setVisibility(View.GONE);
        cameraAction.setText(getString(R.string.camera_open));
        cameraStatus.setText(getString(R.string.camera_hint));
    }

    private void updateCameraRoute() {
        if (cameraStatus == null) return;
        if (camera != null && (service == null || !service.hasCameraWifi())) stopCamera();
        boolean paired = state.phase == PhoneMicService.Phase.LIVE || state.phase == PhoneMicService.Phase.PAUSED;
        boolean ready = paired && service != null && service.cameraWifiReady();
        boolean controls = ready || camera != null;
        boolean awaitingPair = state.phase == PhoneMicService.Phase.IDLE || state.phase == PhoneMicService.Phase.WAITING;
        cameraPanel.setVisibility(lenses != 0 && (controls || awaitingPair) ? View.VISIBLE : View.GONE);
        cameraActions.setVisibility(controls ? View.VISIBLE : View.GONE);
        cameraSwitch.setEnabled(ready && !cameraSwitching);
        if (awaitingPair) {
            cameraStatus.setText(R.string.camera_connect_first);
        } else if (!ready) {
            cameraStatus.setText(R.string.camera_route_connecting);
        } else if (camera == null) {
            cameraStatus.setText(R.string.camera_hint);
        } else if (!cameraSwitching) {
            cameraStatus.setText(cameraFront ? R.string.camera_front : R.string.camera_rear);
        }
    }

    private int dp(int value) {
        return Math.round(value * getResources().getDisplayMetrics().density);
    }

    private final class Meter {
        private final TextView value;
        private final ProgressBar progress;

        Meter(LinearLayout parent, int label) {
            LinearLayout row = new LinearLayout(BleActivity.this);
            row.addView(text(getString(label), 14, TEXT, true), new LinearLayout.LayoutParams(0, -2, 1));
            value = text("", 13, MUTED, false);
            row.addView(value);
            addWithTop(parent, row, 9);

            progress = new ProgressBar(BleActivity.this, null, android.R.attr.progressBarStyleHorizontal);
            progress.setMax(1000);
            progress.setProgressTintList(ColorStateList.valueOf(ACCENT));
            progress.setProgressBackgroundTintList(ColorStateList.valueOf(SOFT_ACCENT));
            progress.setContentDescription(getString(label));
            LinearLayout.LayoutParams layout = new LinearLayout.LayoutParams(-1, dp(8));
            layout.topMargin = dp(6);
            parent.addView(progress, layout);
        }

        void set(String label, double fraction) {
            if (!label.contentEquals(value.getText())) value.setText(label);
            int position = (int) Math.round(1000 * Math.max(0, Math.min(1, fraction)));
            if (progress.getProgress() != position) progress.setProgress(position, true);
        }
    }

    private LinearLayout column() {
        LinearLayout view = new LinearLayout(this);
        view.setOrientation(LinearLayout.VERTICAL);
        return view;
    }

    private void addWithTop(LinearLayout parent, View child, int top) {
        LinearLayout.LayoutParams params = new LinearLayout.LayoutParams(-1, -2);
        params.topMargin = dp(top);
        parent.addView(child, params);
    }

    private TextView text(String label, int size, int color, boolean bold) {
        TextView view = new TextView(this);
        view.setText(label);
        view.setTextSize(size);
        view.setTextColor(color);
        if (bold) view.setTypeface(Typeface.DEFAULT, Typeface.BOLD);
        view.setIncludeFontPadding(false);
        return view;
    }

    private GradientDrawable shape(int color, int radius, int stroke) {
        GradientDrawable shape = new GradientDrawable();
        shape.setColor(color);
        shape.setCornerRadius(dp(radius));
        if (stroke != 0) shape.setStroke(dp(1), stroke);
        return shape;
    }

    private Button button(boolean primary) {
        Button view = new Button(this);
        view.setAllCaps(false);
        view.setTextSize(15);
        view.setTextColor(primary ? Color.WHITE : ACCENT);
        view.setTypeface(Typeface.DEFAULT, Typeface.BOLD);
        view.setStateListAnimator(null);
        view.setPadding(0, 0, 0, 0);
        view.setBackground(new RippleDrawable(ColorStateList.valueOf(primary ? 0x33ffffff : 0x202862db),
                shape(primary ? ACCENT : SOFT_ACCENT, 12, 0), null));
        return view;
    }
}
