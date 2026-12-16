#if canImport(UIKit)
import CommonCrypto
import UIKit

/// Turns the key window's views into wireframes: boxes with their colours, borders
/// and corners, text (masked by the privacy setting), inputs (always masked unless
/// the app chose otherwise), small images as resources, and placeholders for what is
/// never recorded (large images, web views, maps, hidden views).
final class Capturer {
    var privacy: ReplayPrivacy
    private(set) var newResources: [String: Data] = [:]
    private var sentResources = Set<String>()
    private var imageHashes = NSMapTable<UIImage, NSString>.weakToStrongObjects()
    private static let maxFrames = 2000

    init(privacy: ReplayPrivacy) { self.privacy = privacy }

    func resourcesSent(_ hashes: [String]) {
        for h in hashes { newResources.removeValue(forKey: h); sentResources.insert(h) }
    }

    func resetSession() { sentResources.removeAll(); newResources.removeAll() }

    func capture(_ window: UIWindow) -> [Wireframe] {
        var out: [Wireframe] = []
        let scale = window.screen.scale
        walk(window, in: window, scale: scale, clip: window.bounds, hiddenAbove: false, out: &out)
        return out
    }

    /// A point value as whole pixels. A view in the middle of an animation or
    /// layout can report NaN or infinity, and `Int(_:)` of either traps.
    static func pixels(_ value: CGFloat, _ scale: CGFloat) -> Int {
        let v = (value * scale).rounded()
        guard v.isFinite else { return 0 }
        return Int(max(-1_000_000, min(1_000_000, v)))
    }

    static func finite(_ r: CGRect) -> Bool {
        r.origin.x.isFinite && r.origin.y.isFinite && r.size.width.isFinite && r.size.height.isFinite
    }

    private func walk(_ v: UIView, in window: UIWindow, scale: CGFloat, clip: CGRect, hiddenAbove: Bool, out: inout [Wireframe]) {
        if out.count >= Capturer.maxFrames || v.isHidden || v.alpha < 0.01 { return }
        let rect = v.convert(v.bounds, to: window)
        guard Capturer.finite(rect) else { return }
        let visible = rect.intersection(clip)
        if visible.isNull || visible.isEmpty || !Capturer.finite(visible) { return }
        let hidden = hiddenAbove || ArtemisMobile.isHidden(v)
        let id = Int64(ObjectIdentifier(v).hashValue & 0x7fff_ffff_ffff)
        func px(_ r: CGRect) -> (Int, Int, Int, Int) {
            (Capturer.pixels(r.minX, scale), Capturer.pixels(r.minY, scale), Capturer.pixels(r.width, scale), Capturer.pixels(r.height, scale))
        }
        let (x, y, w, h) = px(rect)
        var frame = Wireframe(id: id, type: "shape", x: x, y: y, w: w, h: h)
        if visible != rect { let c = px(visible); frame.clip = [c.0, c.1, c.2, c.3] }
        frame.bg = argb(v.backgroundColor, v)
        if v.layer.borderWidth > 0, let bc = v.layer.borderColor {
            frame.border = argb(UIColor(cgColor: bc), v)
            frame.borderWidth = Capturer.pixels(v.layer.borderWidth, scale)
        }
        frame.radius = Capturer.pixels(v.layer.cornerRadius, scale)

        if hidden {
            frame.type = "placeholder"; frame.label = "Hidden"
            out.append(frame); return
        }
        if let opaque = Capturer.opaqueKind(v) {
            frame.type = "placeholder"; frame.label = opaque
            out.append(frame); return
        }
        switch v {
        case let label as UILabel:
            frame.type = "text"
            frame.text = privacy.text(label.text, field: .staticText, hidden: false)
            frame.textColor = argb(label.textColor, v)
            frame.textSize = Capturer.pixels(label.font.pointSize, scale)
            frame.align = Capturer.align(label.textAlignment)
        case let field as UITextField:
            frame.type = "input"
            let typed = field.text ?? ""
            frame.text = typed.isEmpty ? privacy.text(field.placeholder, field: .staticText, hidden: false)
                : privacy.text(typed, field: Capturer.fieldKind(field), hidden: false)
            frame.textColor = argb(field.textColor, v)
            frame.textSize = Capturer.pixels(field.font?.pointSize ?? 17, scale)
            frame.align = Capturer.align(field.textAlignment)
        case let tv as UITextView:
            frame.type = tv.isEditable ? "input" : "text"
            frame.text = privacy.text(tv.text, field: tv.isEditable ? (tv.isSecureTextEntry ? .password : .input) : .staticText, hidden: false)
            frame.textColor = argb(tv.textColor, v)
            frame.textSize = Capturer.pixels(tv.font?.pointSize ?? 17, scale)
        case let sw as UISwitch:
            frame.checked = sw.isOn
            frame.bg = argb(sw.isOn ? (sw.onTintColor ?? .systemGreen) : .systemGray4, v)
            frame.radius = h / 2
        case let iv as UIImageView:
            if let img = iv.image {
                if privacy.keepImage(width: Double(rect.width), height: Double(rect.height)), let hash = resource(img) {
                    frame.type = "image"; frame.image = hash
                } else {
                    frame.type = "placeholder"; frame.label = "Image"
                }
            }
        default:
            if ReactNativeViews.present {
                if let border = ReactNativeViews.border(of: v) {
                    frame.border = argb(border.color, v)
                    frame.borderWidth = Capturer.pixels(border.width, scale)
                    frame.radius = Capturer.pixels(border.radius, scale)
                }
                if let text = ReactNativeViews.text(of: v) {
                    frame.type = "text"
                    frame.text = privacy.text(text.string, field: .staticText, hidden: false)
                    frame.textColor = argb(text.color, v)
                    frame.textSize = Capturer.pixels(text.pointSize, scale)
                    frame.align = Capturer.align(text.alignment)
                }
            }
        }
        let drawn = frame.type != "shape" || frame.bg != nil || frame.border != nil
        if drawn { out.append(frame) }
        // Text fields draw their own text: their private subviews would only repeat it.
        if v is UITextField || v is UISwitch { return }
        let childClip = v.clipsToBounds ? visible : clip
        for sub in v.subviews { walk(sub, in: window, scale: scale, clip: childClip, hiddenAbove: hidden, out: &out) }
    }

    /// Views whose content is never recorded.
    static func opaqueKind(_ v: UIView) -> String? {
        let name = NSStringFromClass(type(of: v))
        if name.contains("WKWebView") { return "Web view" }
        if name.hasPrefix("MKMapView") { return "Map" }
        if name.contains("AVPlayer") || name.contains("PreviewView") || name.contains("CameraView") { return "Video" }
        return nil
    }

    static func fieldKind(_ f: UITextField) -> ReplayPrivacy.Field {
        if f.isSecureTextEntry { return .password }
        let sensitive: [UITextContentType?] = [.password, .newPassword, .oneTimeCode, .emailAddress, .telephoneNumber, .creditCardNumber, .username]
        if sensitive.contains(f.textContentType) { return .sensitiveInput }
        if [.emailAddress, .phonePad, .numberPad].contains(f.keyboardType) { return .sensitiveInput }
        return .input
    }

    static func align(_ a: NSTextAlignment) -> String {
        switch a { case .center: return "center"; case .right: return "right"; default: return "" }
    }

    private func argb(_ c: UIColor?, _ v: UIView) -> UInt32? {
        guard let c = c?.resolvedColor(with: v.traitCollection) else { return nil }
        var r: CGFloat = 0, g: CGFloat = 0, b: CGFloat = 0, a: CGFloat = 0
        guard c.getRed(&r, green: &g, blue: &b, alpha: &a) else { return nil }
        a *= v.alpha
        if a < 0.01 { return nil }
        func byte(_ f: CGFloat) -> UInt32 { UInt32(max(0, min(255, (f * 255).rounded()))) }
        return byte(a) << 24 | byte(r) << 16 | byte(g) << 8 | byte(b)
    }

    /// A small image as a PNG resource, named by its hash and sent once per session.
    private func resource(_ img: UIImage) -> String? {
        if let known = imageHashes.object(forKey: img) { return known as String }
        let side: CGFloat = 48
        let size = img.size
        guard size.width > 0, size.height > 0 else { return nil }
        let k = min(1, side / max(size.width, size.height))
        let target = CGSize(width: max(1, size.width * k), height: max(1, size.height * k))
        let fmt = UIGraphicsImageRendererFormat()
        fmt.scale = 2
        let png = UIGraphicsImageRenderer(size: target, format: fmt).pngData { _ in img.draw(in: CGRect(origin: .zero, size: target)) }
        var digest = [UInt8](repeating: 0, count: Int(CC_SHA256_DIGEST_LENGTH))
        png.withUnsafeBytes { _ = CC_SHA256($0.baseAddress, CC_LONG(png.count), &digest) }
        let hash = digest.prefix(16).map { String(format: "%02x", $0) }.joined()
        imageHashes.setObject(hash as NSString, forKey: img)
        if !sentResources.contains(hash) { newResources[hash] = png }
        return hash
    }
}
#endif
