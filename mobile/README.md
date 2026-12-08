# Iris on phones

An Iris app (`init` / `update` / `view`) builds to one HTML file that carries the Iris
runtime as WebAssembly (`iris build app.iris --target web`). A phone app is that file
inside the platform's own web view, wrapped by a shell of about sixty lines. Nothing is
downloaded at run time and the shell links no libraries.

## Android — built and run

```powershell
iris build examples/todo.iris --target web -o dist/todo.html
mobile/android/build.ps1 -Html dist/todo.html -Label "Iris Todo" -Out dist/todo.apk
adb install -r dist/todo.apk
```

`build.ps1` uses only the Android SDK's own tools (`aapt2`, `javac`, `d8`, `zipalign`,
`apksigner`): no Gradle, no AndroidX, no packages from a registry.

Measured on 2026-11-21 with the todo example on an Android 17 (API 37) emulator:

* the APK is 713 KB and requests **no permissions** (it cannot reach the network);
* cold start to first frame is 1.0–1.8 s;
* typing a new item, adding it and ticking another all work (`android/screenshot.png`);
* the page stays clear of the status bar, navigation bar and on-screen keyboard.

Not done: a real device, a release signing setup, an app icon, `iris build --target android`
as a single command (today it is the two steps above), and access to phone features
(camera, files, notifications), which the shell deliberately does not expose yet.

## iOS — written, not built

`ios/IrisApp.swift` is the same shell for `WKWebView`. It has never been compiled: that
needs a Mac with Xcode. Treat it as a starting point, not as a working port.
