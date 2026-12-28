package org.mauri.engine;

import android.app.Activity;
import android.content.res.Configuration;
import android.hardware.Sensor;
import android.hardware.SensorEvent;
import android.hardware.SensorEventListener;
import android.hardware.SensorManager;
import android.hardware.display.DisplayManager;
import android.os.Build;
import android.os.Bundle;
import android.util.Log;
import android.util.SparseArray;
import android.view.Choreographer;
import android.view.Display;
import android.view.MotionEvent;
import android.view.Surface;
import android.view.SurfaceHolder;
import android.view.SurfaceView;
import android.view.View;

/** Main-thread Android host for the native player. */
public class GameActivity extends Activity
        implements SurfaceHolder.Callback,
                Choreographer.FrameCallback,
                SensorEventListener,
                View.OnTouchListener,
                DisplayManager.DisplayListener {

    private static final String TAG = "GameHost";

    private static final int TOUCH_START = 0;
    private static final int TOUCH_MOVE = 1;
    private static final int TOUCH_END = 2;
    private static final int TOUCH_CANCEL = 3;

    private static final int DRAW_FAILED = -1;
    private static final int WANTS_FRAME = 1;
    private static final int WANTS_GRAVITY = 2;

    private static final long MAX_GAP_NANOS = 100_000_000L;

    private static boolean libraryLoaded;

    private SurfaceView view;
    private Surface surface;
    private Choreographer choreographer;
    private SensorManager sensors;
    private Sensor gravitySensor;
    private DisplayManager displays;

    private long host;
    private int width;
    private int height;
    private float scale = 1f;

    private boolean resumed;
    private boolean destroyed;
    private boolean failed;
    private boolean frameScheduled;
    private boolean gravityListening;
    private boolean gravityUnavailable;
    private boolean displayListening;

    private long lastFrameNanos;
    private boolean haveLastFrame;
    private long clockNanos;

    private int rotation = Surface.ROTATION_0;
    private final float[] deviceGravity = new float[3];
    private boolean haveGravity;

    private final SparseArray<float[]> touches = new SparseArray<>();

    private static native long open(Surface surface, String files);

    private static native int draw(long host, double seconds, int w, int h, float scale);

    private static native void touch(long host, int id, int phase, float x, float y);

    private static native void gravity(long host, float x, float y, float z);

    private static native void suspend(long host);

    private static native void close(long host);

    @Override
    protected void onCreate(Bundle savedInstanceState) {
        super.onCreate(savedInstanceState);
        if (!loadLibrary()) {
            failed = true;
            return;
        }
        choreographer = Choreographer.getInstance();
        sensors = (SensorManager) getSystemService(SENSOR_SERVICE);
        displays = (DisplayManager) getSystemService(DISPLAY_SERVICE);
        updateScale();

        view = new SurfaceView(this);
        view.getHolder().addCallback(this);
        view.setOnTouchListener(this);
        setContentView(view);
    }

    private static boolean loadLibrary() {
        if (libraryLoaded) {
            return true;
        }
        try {
            System.loadLibrary("player");
            libraryLoaded = true;
        } catch (LinkageError | SecurityException e) {
            Log.e(TAG, "Unable to load native library player", e);
        }
        return libraryLoaded;
    }

    @Override
    protected void onResume() {
        super.onResume();
        if (view == null || destroyed) {
            return;
        }
        resumed = true;
        haveLastFrame = false;
        updateScale();
        updateRotation();
        if (displays != null && !displayListening) {
            displays.registerDisplayListener(this, null);
            displayListening = true;
        }
        if (host == 0) {
            openHost();
        }
        requestFrame();
    }

    @Override
    protected void onPause() {
        pauseHost();
        super.onPause();
    }

    @Override
    protected void onDestroy() {
        pauseHost();
        closeHost();
        destroyed = true;
        surface = null;
        if (view != null) {
            view.getHolder().removeCallback(this);
            view.setOnTouchListener(null);
        }
        super.onDestroy();
    }

    @Override
    public void onConfigurationChanged(Configuration newConfig) {
        super.onConfigurationChanged(newConfig);
        if (view == null || destroyed) {
            return;
        }
        updateScale();
        refreshOrientation();
        requestFrame();
    }

    private void pauseHost() {
        if (!resumed) {
            return;
        }
        resumed = false;
        cancelFrame();
        stopGravity();
        if (displayListening) {
            displays.unregisterDisplayListener(this);
            displayListening = false;
        }
        haveLastFrame = false;
        if (host != 0) {
            cancelTouches();
            suspend(host);
        }
    }

    @Override
    public void surfaceCreated(SurfaceHolder holder) {
        if (destroyed) {
            return;
        }
        closeHost();
        surface = holder.getSurface();
        failed = false;
        width = 0;
        height = 0;
    }

    @Override
    public void surfaceChanged(SurfaceHolder holder, int format, int w, int h) {
        if (destroyed) {
            return;
        }
        Surface next = holder.getSurface();
        if (surface != next) {
            closeHost();
            surface = next;
        }
        width = w;
        height = h;
        updateScale();
        refreshOrientation();
        if (host == 0) {
            openHost();
        }
        requestFrame();
    }

    @Override
    public void surfaceDestroyed(SurfaceHolder holder) {
        closeHost();
        surface = null;
        width = 0;
        height = 0;
    }

    private void openHost() {
        if (host != 0 || !resumed || destroyed || failed || surface == null
                || !surface.isValid() || width <= 0 || height <= 0) {
            return;
        }
        try {
            host = open(surface, getFilesDir().getAbsolutePath());
        } catch (LinkageError | RuntimeException e) {
            Log.e(TAG, "Unable to open native host", e);
            host = 0;
        }
        if (host == 0) {
            Log.e(TAG, "Native host open failed");
            failed = true;
            return;
        }
        haveLastFrame = false;
        clockNanos = 0;
        touches.clear();
    }

    private void closeHost() {
        cancelFrame();
        stopGravity();
        touches.clear();
        haveLastFrame = false;
        if (host != 0) {
            long closing = host;
            host = 0;
            if (resumed) {
                suspend(closing);
            }
            close(closing);
        }
    }

    private boolean canDraw() {
        return resumed && !destroyed && host != 0 && width > 0 && height > 0;
    }

    private void requestFrame() {
        if (frameScheduled || !canDraw()) {
            return;
        }
        frameScheduled = true;
        choreographer.postFrameCallback(this);
    }

    private void cancelFrame() {
        if (frameScheduled) {
            choreographer.removeFrameCallback(this);
            frameScheduled = false;
        }
    }

    @Override
    public void doFrame(long frameTimeNanos) {
        frameScheduled = false;
        if (!canDraw()) {
            return;
        }
        if (haveLastFrame) {
            long gap = frameTimeNanos - lastFrameNanos;
            if (gap > 0) {
                clockNanos += Math.min(gap, MAX_GAP_NANOS);
            }
        }
        lastFrameNanos = frameTimeNanos;
        haveLastFrame = true;

        int result = draw(host, clockNanos / 1e9, width, height, scale);
        if (result == DRAW_FAILED || result < 0) {
            Log.e(TAG, "Native draw failed: " + result);
            failed = true;
            closeHost();
            return;
        }
        if ((result & WANTS_GRAVITY) != 0) {
            startGravity();
        } else {
            stopGravity();
        }
        if ((result & WANTS_FRAME) != 0) {
            requestFrame();
        }
    }

    @Override
    public boolean onTouch(View v, MotionEvent event) {
        if (!canDraw()) {
            return false;
        }
        int action = event.getActionMasked();
        switch (action) {
            case MotionEvent.ACTION_DOWN:
                cancelTouches();
                sendTouch(event, event.getActionIndex(), TOUCH_START);
                break;
            case MotionEvent.ACTION_POINTER_DOWN:
                sendTouch(event, event.getActionIndex(), TOUCH_START);
                break;
            case MotionEvent.ACTION_MOVE:
                for (int i = 0; i < event.getPointerCount(); i++) {
                    sendTouch(event, i, TOUCH_MOVE);
                }
                break;
            case MotionEvent.ACTION_UP:
            case MotionEvent.ACTION_POINTER_UP:
                boolean canceled = Build.VERSION.SDK_INT >= 33
                        && (event.getFlags() & MotionEvent.FLAG_CANCELED) != 0;
                sendTouch(event, event.getActionIndex(), canceled ? TOUCH_CANCEL : TOUCH_END);
                if (action == MotionEvent.ACTION_UP) {
                    cancelTouches();
                }
                break;
            case MotionEvent.ACTION_CANCEL:
                for (int i = 0; i < event.getPointerCount(); i++) {
                    sendTouch(event, i, TOUCH_CANCEL);
                }
                cancelTouches();
                break;
            default:
                return false;
        }
        requestFrame();
        return true;
    }

    private void sendTouch(MotionEvent event, int index, int phase) {
        int id = event.getPointerId(index);
        float[] point = touches.get(id);
        if (phase == TOUCH_START) {
            if (point != null) {
                touch(host, id, TOUCH_CANCEL, point[0], point[1]);
            } else {
                point = new float[2];
                touches.put(id, point);
            }
        } else if (point == null) {
            return;
        }
        int viewWidth = view.getWidth();
        int viewHeight = view.getHeight();
        float x = event.getX(index);
        float y = event.getY(index);
        if (viewWidth > 0 && viewHeight > 0) {
            x *= (float) width / viewWidth;
            y *= (float) height / viewHeight;
        }
        point[0] = x / scale;
        point[1] = y / scale;
        touch(host, id, phase, point[0], point[1]);
        if (phase == TOUCH_END || phase == TOUCH_CANCEL) {
            touches.remove(id);
        }
    }

    private void cancelTouches() {
        if (host != 0) {
            for (int i = 0; i < touches.size(); i++) {
                float[] point = touches.valueAt(i);
                touch(host, touches.keyAt(i), TOUCH_CANCEL, point[0], point[1]);
            }
        }
        touches.clear();
    }

    private void startGravity() {
        if (gravityListening || gravityUnavailable || !canDraw()) {
            return;
        }
        if (sensors != null && gravitySensor == null) {
            gravitySensor = sensors.getDefaultSensor(Sensor.TYPE_GRAVITY);
        }
        if (gravitySensor == null
                || !sensors.registerListener(this, gravitySensor, SensorManager.SENSOR_DELAY_GAME)) {
            Log.e(TAG, "Gravity sensor unavailable");
            gravityUnavailable = true;
            return;
        }
        gravityListening = true;
        updateRotation();
    }

    private void stopGravity() {
        if (gravityListening) {
            sensors.unregisterListener(this);
            gravityListening = false;
        }
        haveGravity = false;
    }

    @Override
    public void onSensorChanged(SensorEvent event) {
        if (!gravityListening || !canDraw() || event.values.length < 3) {
            return;
        }
        // Android reports the reaction to gravity; the player expects gravity itself.
        deviceGravity[0] = -event.values[0];
        deviceGravity[1] = -event.values[1];
        deviceGravity[2] = -event.values[2];
        haveGravity = true;
        updateRotation();
        publishGravity();
        requestFrame();
    }

    @Override
    public void onAccuracyChanged(Sensor sensor, int accuracy) {}

    private void publishGravity() {
        if (!gravityListening || !haveGravity || host == 0) {
            return;
        }
        float x = deviceGravity[0];
        float y = deviceGravity[1];
        float z = deviceGravity[2];
        float sx = x;
        float sy = y;
        switch (rotation) {
            case Surface.ROTATION_90:
                sx = -y;
                sy = x;
                break;
            case Surface.ROTATION_180:
                sx = -x;
                sy = -y;
                break;
            case Surface.ROTATION_270:
                sx = y;
                sy = -x;
                break;
            default:
                break;
        }
        float length = (float) Math.sqrt(sx * sx + sy * sy + z * z);
        if (Float.isNaN(length) || Float.isInfinite(length) || length < 1e-6f) {
            return;
        }
        gravity(host, sx / length, sy / length, z / length);
    }

    private void updateScale() {
        float density = getResources().getDisplayMetrics().density;
        scale = density > 0f && !Float.isInfinite(density) ? density : 1f;
    }

    private boolean updateRotation() {
        Display display = view != null ? view.getDisplay() : null;
        if (display == null) {
            return false;
        }
        int next = display.getRotation();
        if (next == rotation) {
            return false;
        }
        rotation = next;
        return true;
    }

    private void refreshOrientation() {
        if (updateRotation()) {
            publishGravity();
        }
    }

    @Override
    public void onDisplayAdded(int displayId) {}

    @Override
    public void onDisplayRemoved(int displayId) {}

    @Override
    public void onDisplayChanged(int displayId) {
        if (!resumed || view == null) {
            return;
        }
        Display display = view.getDisplay();
        if (display == null || display.getDisplayId() != displayId) {
            return;
        }
        updateScale();
        refreshOrientation();
        requestFrame();
    }
}
