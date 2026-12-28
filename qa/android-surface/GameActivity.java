package org.mauri.engine;

import android.app.Activity;
import android.os.Bundle;
import android.os.Debug;
import android.system.ErrnoException;
import android.system.Os;
import android.util.Log;
import android.view.Surface;
import android.view.SurfaceHolder;
import android.view.SurfaceView;
import android.widget.FrameLayout;
import java.io.File;
import java.util.Arrays;

public final class GameActivity extends Activity {
    static { System.loadLibrary("player"); }
    private static native boolean frame(Surface surface, boolean lowPower, boolean destroy);
    private static final int CYCLES = 32, WARMUP = 6, GROUP = 100, GROUPS = 6;
    private int[] channels = new int[CYCLES];
    private int[] descriptors = new int[CYCLES];
    private long[] heap;
    private FrameLayout root;
    private int count;

    @Override protected void onCreate(Bundle state) {
        super.onCreate(state);
        if (getIntent().getBooleanExtra("memory", false)) {
            heap = new long[WARMUP + GROUP * GROUPS];
            channels = new int[heap.length];
            descriptors = new int[heap.length];
        }
        root = new FrameLayout(this);
        setContentView(root);
        root.post(this::attach);
    }

    private void attach() {
        SurfaceView view = new SurfaceView(this);
        view.getHolder().addCallback(new SurfaceHolder.Callback() {
            @Override public void surfaceCreated(SurfaceHolder holder) {
                view.post(() -> {
                    boolean destroy = count == 15 && getIntent().getBooleanExtra("loss", false);
                    if (!frame(holder.getSurface(), count % 2 == 0, destroy)) {
                        throw new AssertionError("Surface draw failed at " + count);
                    }
                    if (destroy) Log.i("SurfaceTest", "destroyed step=" + count);
                    view.postOnAnimation(() -> {
                        root.removeView(view);
                        root.postOnAnimation(GameActivity.this::measure);
                    });
                });
            }
            @Override public void surfaceChanged(SurfaceHolder h, int f, int w, int y) {}
            @Override public void surfaceDestroyed(SurfaceHolder holder) {}
        });
        root.addView(view, new FrameLayout.LayoutParams(320, 320));
    }

    private void measure() {
        File[] files = new File("/proc/self/fd").listFiles();
        if (files == null || files.length == 0) throw new AssertionError("Missing FD counts");
        descriptors[count] = files.length;
        for (File file : files) {
            try {
                if (Os.readlink(file.getPath()).startsWith("/dev/goldfish_pipe")) channels[count]++;
            } catch (ErrnoException closed) {
                // A descriptor can disappear between listFiles and readlink.
            }
        }
        if (heap != null) heap[count] = Debug.getNativeHeapAllocatedSize();
        Log.i("SurfaceTest", "step=" + count + " pipes=" + channels[count] + " fds=" + files.length
                + (heap == null ? "" : " native=" + heap[count]));
        if (++count < descriptors.length) {
            attach();
        } else {
            check("pipes", channels);
            check("fds", descriptors);
            if (heap != null) checkHeap(heap);
            Log.i("SurfaceTest", "PASS cycles=" + count);
        }
    }

    private static void checkHeap(long[] heap) {
        long[] medians = new long[GROUPS];
        int increases = 0;
        for (int g = 0; g < GROUPS; g++) {
            int start = WARMUP + g * GROUP;
            long[] sorted = Arrays.copyOfRange(heap, start, start + GROUP);
            Arrays.sort(sorted);
            medians[g] = (sorted[GROUP / 2 - 1] + sorted[GROUP / 2]) / 2;
            if (g > 0 && medians[g] > medians[g - 1]) increases++;
        }
        String report = "native medians=" + Arrays.toString(medians);
        Log.i("SurfaceTest", report);
        if (increases >= 4 && medians[GROUPS - 1] - medians[0] > 2L * 1024 * 1024) {
            throw new AssertionError(report + " grew");
        }
    }

    private static int median(int[] counts, int start) {
        int[] sorted = Arrays.copyOfRange(counts, start, start + 9);
        Arrays.sort(sorted);
        return sorted[4];
    }

    private static void check(String name, int[] samples) {
        // Ignore the first five surfaces. Allow a single initialization jump.
        int first = median(samples, 5), middle = median(samples, 14), last = median(samples, 23);
        if (middle - first >= 3 && last - middle >= 3) {
            throw new AssertionError(name + " grew " + first + " -> " + middle + " -> " + last);
        }
    }
}
