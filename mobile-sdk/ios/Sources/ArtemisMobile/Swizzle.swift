#if canImport(UIKit)
import ObjectiveC
import UIKit

/// Swaps two instance methods once. Every hook calls the original through the
/// swapped name, so the app's own overrides still run first.
enum Swizzle {
    static func instance(_ cls: AnyClass, _ original: Selector, _ replacement: Selector) {
        guard let a = class_getInstanceMethod(cls, original), let b = class_getInstanceMethod(cls, replacement) else { return }
        if class_addMethod(cls, original, method_getImplementation(b), method_getTypeEncoding(b)) {
            class_replaceMethod(cls, replacement, method_getImplementation(a), method_getTypeEncoding(a))
        } else {
            method_exchangeImplementations(a, b)
        }
    }

    static func classMethod(_ cls: AnyClass, _ original: Selector, _ replacement: Selector) {
        guard let meta = object_getClass(cls) else { return }
        instance(meta, original, replacement)
    }
}
#endif
