#if canImport(UIKit)
import ObjectiveC
import UIKit

/// What React Native draws in its own way, read back for the replay. The SDK does not
/// link React Native: every class is looked up by name, every private field is read
/// only after its type is checked, and an app without React Native finds none of them.
///
/// - Text: `RCTParagraphComponentView` (New Architecture) and `RCTTextView` (old one)
///   draw their text with TextKit, not a `UILabel`.
/// - Borders: a view whose border is visible and does not clip draws it as an image on
///   a private `_borderLayer`, and moves its corner radius to `_backgroundColorLayer`;
///   the view's own layer then reports neither.
enum ReactNativeViews {
    private static let paragraphClass: AnyClass? = NSClassFromString("RCTParagraphComponentView")
    private static let paperTextClass: AnyClass? = NSClassFromString("RCTTextView")
    private static let fabricViewClass: AnyClass? = NSClassFromString("RCTViewComponentView")

    /// Whether this app has React Native at all.
    static var present: Bool { fabricViewClass != nil || paperTextClass != nil }

    struct Text {
        let string: String
        let color: UIColor?
        let pointSize: CGFloat
        let alignment: NSTextAlignment
    }

    /// The text a React Native text view draws, with the first run's colour, size and alignment.
    static func text(of v: UIView) -> Text? {
        var attributed: NSAttributedString?
        if let c = paragraphClass, v.isKind(of: c), v.responds(to: NSSelectorFromString("attributedText")) {
            attributed = v.value(forKey: "attributedText") as? NSAttributedString
        } else if let c = paperTextClass, v.isKind(of: c) {
            attributed = objectIvar(v, "_textStorage") as? NSAttributedString
        }
        guard let a = attributed, a.length > 0 else { return nil }
        let attrs = a.attributes(at: 0, effectiveRange: nil)
        let font = attrs[.font] as? UIFont
        let paragraph = attrs[.paragraphStyle] as? NSParagraphStyle
        return Text(string: a.string, color: attrs[.foregroundColor] as? UIColor,
                    pointSize: font?.pointSize ?? 14, alignment: paragraph?.alignment ?? .natural)
    }

    struct Border {
        let color: UIColor
        let width: CGFloat
        let radius: CGFloat
    }

    /// A border React Native drew as an image: the top edge's colour and width, read
    /// from the image's stretchable middle column, and the radius of its background.
    static func border(of v: UIView) -> Border? {
        guard let c = fabricViewClass, v.isKind(of: c),
              let layer = objectIvar(v, "_borderLayer") as? CALayer,
              let contents = layer.contents, CFGetTypeID(contents as CFTypeRef) == CGImage.typeID else { return nil }
        let image = contents as! CGImage
        guard let edge = topEdge(image, column: layer.contentsCenter.minX) else { return nil }
        let scale = layer.contentsScale > 0 ? layer.contentsScale : UIScreen.main.scale
        let background = objectIvar(v, "_backgroundColorLayer") as? CALayer
        return Border(color: edge.color, width: CGFloat(edge.rows) / scale, radius: background?.cornerRadius ?? 0)
    }

    /// The colour of the first opaque pixel down the given column (0…1 of the width) and
    /// how many rows keep it. Border images are small (cap insets plus one pixel).
    static func topEdge(_ image: CGImage, column: CGFloat) -> (color: UIColor, rows: Int)? {
        let w = image.width, h = image.height
        guard w > 0, h > 0, w * h <= 512 * 512 else { return nil }
        var pixels = [UInt8](repeating: 0, count: w * h * 4)
        let drawn: Bool = pixels.withUnsafeMutableBytes { buf in
            guard let ctx = CGContext(data: buf.baseAddress, width: w, height: h, bitsPerComponent: 8, bytesPerRow: w * 4,
                                      space: CGColorSpaceCreateDeviceRGB(),
                                      bitmapInfo: CGImageAlphaInfo.premultipliedLast.rawValue) else { return false }
            ctx.draw(image, in: CGRect(x: 0, y: 0, width: w, height: h))
            return true
        }
        guard drawn else { return nil }
        let x = min(w - 1, max(0, Int((column * CGFloat(w)).rounded(.down))))
        func px(_ y: Int) -> (UInt8, UInt8, UInt8, UInt8) {
            let i = (y * w + x) * 4
            return (pixels[i], pixels[i + 1], pixels[i + 2], pixels[i + 3])
        }
        var y = 0
        while y < h && px(y).3 < 128 { y += 1 }
        guard y < h else { return nil }
        let first = px(y)
        var rows = 0
        while y + rows < h {
            let p = px(y + rows)
            if p.3 < 128 || abs(Int(p.0) - Int(first.0)) > 24 || abs(Int(p.1) - Int(first.1)) > 24 || abs(Int(p.2) - Int(first.2)) > 24 { break }
            rows += 1
        }
        let a = CGFloat(first.3) / 255
        // Premultiplied: undo it so the colour is the one the app set.
        func channel(_ v: UInt8) -> CGFloat { a > 0 ? min(1, CGFloat(v) / 255 / a) : 0 }
        return (UIColor(red: channel(first.0), green: channel(first.1), blue: channel(first.2), alpha: a), max(1, rows))
    }

    /// An object-typed instance variable, or nil when the class has no such field or it
    /// holds something other than an object (reading a non-object field would crash).
    static func objectIvar(_ object: AnyObject, _ name: String) -> Any? {
        guard let ivar = class_getInstanceVariable(type(of: object), name),
              let encoding = ivar_getTypeEncoding(ivar), encoding.pointee == UInt8(ascii: "@") else { return nil }
        return object_getIvar(object, ivar)
    }
}
#endif
