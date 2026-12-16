import React
import React_RCTAppDelegate
import ReactAppDependencyProvider
import UIKit
import ArtemisRUMReactNative

class SceneDelegate: RCTDefaultReactNativeFactoryDelegate, UIWindowSceneDelegate {
  var window: UIWindow?
  var reactNativeFactory: RCTReactNativeFactory?
  private var framesTestStarted = false

  func scene(
    _ scene: UIScene,
    willConnectTo session: UISceneSession,
    options connectionOptions: UIScene.ConnectionOptions
  ) {
    guard let windowScene = scene as? UIWindowScene else {
      return
    }

    dependencyProvider = RCTAppDependencyProvider()
    reactNativeFactory = RCTReactNativeFactory(delegate: self)
    window = UIWindow(windowScene: windowScene)
    if ProcessInfo.processInfo.environment["ARTEMIS_RN_NATIVE_FRAMES"] == "1" {
      window?.rootViewController = UIViewController()
      window?.makeKeyAndVisible()
      return
    }
    
    #if DEBUG
    let devMenuConfiguration = RCTDevMenuConfiguration(
      devMenuEnabled: true,
      shakeGestureEnabled: true,
      keyboardShortcutsEnabled: true
    )
    reactNativeFactory?.devMenuConfiguration = devMenuConfiguration
    #endif
    
    reactNativeFactory?.startReactNative(
      withModuleName: "ArtemisRumRNFixture",
      in: window,
      initialProperties: (UIApplication.shared.delegate as? AppDelegate)?.collectorBackend.map { ["backendURL": $0] },
      connectionOptions: connectionOptions
    )

   
  }

  func sceneDidBecomeActive(_ scene: UIScene) {
    guard ProcessInfo.processInfo.environment["ARTEMIS_RN_NATIVE_FRAMES"] == "1", !framesTestStarted,
          let app = UIApplication.shared.delegate as? AppDelegate, let client = app.rum, let host = app.rumHost,
          let view = window?.rootViewController?.view else { return }
    framesTestStarted = true
    Task { @MainActor in
      func result(_ passed: Bool) {
        FileHandle.standardOutput.write(Data(("ARTEMIS_RN_NATIVE_FRAMES " + (passed ? "pass" : "fail") + "\n").utf8))
      }
      await client.setConsent(rum: false)
      guard host.sampleNativeFrames(view: view, label: "timing", samples: 2) == nil else { result(false); return }
      await client.setConsent(rum: true)
      guard host.sampleNativeFrames(view: view, label: "PRIVATE_SENTINEL", samples: 2) == nil,
            let sampler = host.sampleNativeFrames(view: view, label: "timing", samples: 2) else { result(false); return }
      for _ in 0..<100 {
        if await client.getStats().queuedItems == 1 { break }
        try? await Task.sleep(nanoseconds: 50_000_000)
      }
      sampler.stop()
      guard let inactive = host.sampleNativeFrames(view: view, label: "timing", samples: 2) else { result(false); return }
      NotificationCenter.default.post(name: UIScene.willDeactivateNotification, object: view.window?.windowScene)
      try? await Task.sleep(nanoseconds: 200_000_000)
      inactive.stop()
      guard await client.getStats().queuedItems == 1,
            let old = host.sampleNativeFrames(view: view, label: "timing", samples: 600) else { result(false); return }
      await client.resetAccount()
      try? await Task.sleep(nanoseconds: 200_000_000)
      old.stop()
      let empty = await client.getStats().queuedItems == 0
      await client.setConsent(rum: false)
      result(empty)
    }
  }

  func scene(_ scene: UIScene, openURLContexts URLContexts: Set<UIOpenURLContext>) {
    RCTLinkingManager.scene(scene, openURLContexts: URLContexts)
  }

  func scene(_ scene: UIScene, continue userActivity: NSUserActivity) {
    RCTLinkingManager.scene(scene, continue: userActivity)
  }

  override func bundleURL() -> URL? {
    #if DEBUG
    RCTBundleURLProvider.sharedSettings().jsBundleURL(forBundleRoot: "index")
    #else
    Bundle.main.url(forResource: "main", withExtension: "jsbundle")
    #endif
  }
}
