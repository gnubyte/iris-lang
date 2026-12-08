// The whole iOS shell of an Iris app: one full-screen system web view (WKWebView)
// showing the single-file web build packed in the app bundle as `app.html`.
// It mirrors mobile/android/MainActivity.java: no libraries beyond the platform, the
// page is handed over as a string, and every other navigation is refused.
//
// STATUS: written but NOT built or run. Building it needs a Mac with Xcode, which the
// machine Iris is developed on does not have. To try it: create an empty "App" project
// in Xcode, replace its Swift files with this one, add `app.html` (from
// `iris build <file> --target web`) to the target, and run.

import SwiftUI
import WebKit

@main
struct IrisApp: App {
    var body: some Scene {
        WindowGroup {
            IrisPage().ignoresSafeArea(.keyboard)
        }
    }
}

struct IrisPage: UIViewRepresentable {
    func makeCoordinator() -> Guard { Guard() }

    func makeUIView(context: Context) -> WKWebView {
        let view = WKWebView(frame: .zero, configuration: WKWebViewConfiguration())
        view.navigationDelegate = context.coordinator
        view.isOpaque = false
        if let url = Bundle.main.url(forResource: "app", withExtension: "html"),
           let html = try? String(contentsOf: url, encoding: .utf8) {
            view.loadHTMLString(html, baseURL: URL(string: "https://app.invalid/"))
        } else {
            view.loadHTMLString("<pre>app.html is missing from the bundle</pre>", baseURL: nil)
        }
        return view
    }

    func updateUIView(_ view: WKWebView, context: Context) {}

    final class Guard: NSObject, WKNavigationDelegate {
        private var loaded = false

        func webView(_ webView: WKWebView, decidePolicyFor action: WKNavigationAction,
                     decisionHandler: @escaping (WKNavigationActionPolicy) -> Void) {
            // Allow the first load (the bundled page); the app is one page, nothing else may load.
            if loaded {
                decisionHandler(.cancel)
            } else {
                loaded = true
                decisionHandler(.allow)
            }
        }
    }
}
