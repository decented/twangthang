package org.decented.twangthang;

import android.app.NativeActivity;
import android.content.Intent;
import android.os.Bundle;
import dev.forgesworn.release.Updater;
import java.io.File;

/**
 * NativeActivity that keeps the newest intent. Stock NativeActivity drops
 * onNewIntent, so a link opened while the game runs (singleTask) would leave
 * getIntent() on the launch intent. The native side reads getIntent() over JNI
 * (app/src/platform/android.rs) and consumes the link with setData(null).
 *
 * It also hands itself to BtBridge (Bluetooth games need an Activity to ask
 * for permissions) and forwards the permission answer. It hands itself to the
 * release kit's {@link Updater} too (in-app updates and the More games installs need an
 * Activity to show Android's install prompt) and tells it when the game comes back.
 */
public class TwangActivity extends NativeActivity {
    @Override
    protected void onCreate(Bundle savedInstanceState) {
        BtBridge.attach(this);
        Updater.attach(this);
        dropOldUpdaterCache();
        super.onCreate(savedInstanceState);
    }

    /**
     * Before the release kit, the updater downloaded into cacheDir/updates (an APK is ~10 MB).
     * The kit uses its own directory and never looks there, so clear what an update made by
     * the old updater may have left behind.
     */
    private void dropOldUpdaterCache() {
        try {
            File dir = new File(getCacheDir(), "updates");
            File[] old = dir.listFiles();
            if (old != null) {
                for (File f : old) {
                    f.delete();
                }
            }
            dir.delete();
        } catch (Throwable t) {
            // Only disk space is at stake; never let this stop the game starting.
        }
    }

    @Override
    protected void onResume() {
        super.onResume();
        Updater.onResume();
    }

    @Override
    protected void onNewIntent(Intent intent) {
        super.onNewIntent(intent);
        setIntent(intent);
    }

    @Override
    public void onRequestPermissionsResult(int requestCode, String[] permissions, int[] grantResults) {
        super.onRequestPermissionsResult(requestCode, permissions, grantResults);
        BtBridge.onPermissionsResult(this, requestCode, permissions, grantResults);
    }
}
