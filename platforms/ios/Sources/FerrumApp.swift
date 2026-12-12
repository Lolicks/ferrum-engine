// FerrumApp.swift — iOS app skeleton (stage 7).
//
// Owns the CAMetalLayer the Vulkan (MoltenVK) backend renders into and
// forwards app lifecycle + resize events to the Rust engine. The Rust
// entry points marked TODO are the game-side lifecycle shim described in
// ../README.md; they are intentionally not invented here.

import UIKit

final class FerrumViewController: UIViewController {
    private var metalLayer: CAMetalLayer?

    override func viewDidLoad() {
        super.viewDidLoad()
        let layer = CAMetalLayer()
        layer.frame = view.bounds
        layer.pixelFormat = .bgra8Unorm
        layer.framebufferOnly = true
        layer.contentsScale = view.traitCollection.displayScale
        view.layer.addSublayer(layer)
        metalLayer = layer
        // TODO(engine): ferrum_ios_attach_surface(layer, width, height)
    }

    override func viewDidLayoutSubviews() {
        super.viewDidLayoutSubviews()
        metalLayer?.frame = view.bounds
        // TODO(engine): ferrum_ios_resize(width, height) on size change
    }
}

@main
final class FerrumAppDelegate: UIResponder, UIApplicationDelegate {
    var window: UIWindow?

    func application(
        _ application: UIApplication,
        didFinishLaunchingWithOptions launchOptions: [UIApplication.LaunchOptionsKey: Any]?
    ) -> Bool {
        let window = UIWindow(frame: UIScreen.main.bounds)
        window.rootViewController = FerrumViewController()
        window.makeKeyAndVisible()
        self.window = window
        return true
    }
}
