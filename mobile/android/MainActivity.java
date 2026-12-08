package dev.iris.app;

import android.app.Activity;
import android.os.Bundle;
import android.webkit.WebSettings;
import android.webkit.WebView;
import android.webkit.WebViewClient;

import java.io.ByteArrayOutputStream;
import java.io.InputStream;

/**
 * The whole Android shell of an Iris app: one full-screen system WebView showing the
 * single-file web build (HTML + the Iris runtime as WebAssembly) packed in the APK.
 *
 * No libraries beyond the platform. The manifest requests no permissions, so the app
 * cannot reach the network or the file system; the page is handed over as a string and
 * every other navigation is refused.
 */
public class MainActivity extends Activity {
    private WebView view;

    @Override
    protected void onCreate(Bundle state) {
        super.onCreate(state);
        view = new WebView(this);
        WebSettings s = view.getSettings();
        s.setJavaScriptEnabled(true);
        s.setDomStorageEnabled(true);
        s.setAllowFileAccess(false);
        s.setAllowContentAccess(false);
        view.setWebViewClient(new WebViewClient() {
            @Override
            public boolean shouldOverrideUrlLoading(WebView v, String url) {
                return true; // the app is one page; nothing else may load
            }
        });
        // Newer Android draws apps behind the status and navigation bars: keep the page clear of them
        // (and of the on-screen keyboard). A WebView ignores its own padding, so pad a container.
        android.widget.FrameLayout root = new android.widget.FrameLayout(this);
        root.setBackgroundColor(0xFF121212);
        root.addView(view);
        root.setOnApplyWindowInsetsListener((v, insets) -> {
            if (android.os.Build.VERSION.SDK_INT >= 30) {
                android.graphics.Insets i = insets.getInsets(android.view.WindowInsets.Type.systemBars() | android.view.WindowInsets.Type.ime());
                v.setPadding(i.left, i.top, i.right, i.bottom);
            } else {
                v.setPadding(insets.getSystemWindowInsetLeft(), insets.getSystemWindowInsetTop(), insets.getSystemWindowInsetRight(), insets.getSystemWindowInsetBottom());
            }
            return insets;
        });
        setContentView(root);
        if (state != null) {
            view.restoreState(state);
        } else {
            view.loadDataWithBaseURL("https://app.invalid/", readAsset("app.html"), "text/html", "utf-8", null);
        }
    }

    @Override
    protected void onSaveInstanceState(Bundle out) {
        super.onSaveInstanceState(out);
        view.saveState(out);
    }

    private String readAsset(String name) {
        try (InputStream in = getAssets().open(name)) {
            ByteArrayOutputStream buf = new ByteArrayOutputStream();
            byte[] chunk = new byte[65536];
            int n;
            while ((n = in.read(chunk)) > 0) {
                buf.write(chunk, 0, n);
            }
            return buf.toString("UTF-8");
        } catch (Exception e) {
            return "<pre>cannot load the app: " + e + "</pre>";
        }
    }
}
