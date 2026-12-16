import Foundation

/// What the replay keeps of text and images. Pure, unit-tested.
struct ReplayPrivacy {
    enum Field { case staticText, input, sensitiveInput, password }

    let text: TextPrivacy
    let image: ImagePrivacy

    func text(_ value: String?, field: Field, hidden: Bool) -> String? {
        guard let value = value else { return nil }
        if hidden { return Redact.mask(value) }
        let masked: Bool
        switch field {
        case .password, .sensitiveInput: masked = true
        case .input: masked = text != .maskSensitiveInputs
        case .staticText: masked = text == .maskAll
        }
        // Kept text still loses emails, phone numbers, tokens and long numbers.
        return masked ? Redact.mask(value) : Redact.text(value, max: 512)
    }

    /// Whether an image of this size (points) is recorded or left a placeholder.
    func keepImage(width: Double, height: Double) -> Bool {
        switch image {
        case .maskAll: return false
        case .maskNone: return true
        case .maskLargeOnly: return width <= 100 && height <= 100
        }
    }
}
