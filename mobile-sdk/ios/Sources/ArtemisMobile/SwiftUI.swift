#if canImport(SwiftUI) && canImport(UIKit)
import SwiftUI

@available(iOS 13.0, *)
public extension View {
    /// Names this SwiftUI screen on the Mobile page (UIKit screens are named for you).
    func artemisView(_ name: String) -> some View {
        onAppear { ArtemisMobile.startView(name) }
    }
}
#endif
