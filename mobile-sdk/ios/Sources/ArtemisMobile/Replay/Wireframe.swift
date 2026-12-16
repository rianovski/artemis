import Foundation

/// One thing on screen, as the player draws it: the same format as the Android SDK.
/// Coordinates are window pixels; the segment's viewport carries the scale.
/// Types: `shape`, `text`, `input`, `image` (`img` names a resource sent once per
/// session), `placeholder` (something not recorded).
struct Wireframe: Equatable {
    var id: Int64
    var type: String
    var x: Int, y: Int, w: Int, h: Int
    var bg: UInt32? = nil
    var border: UInt32? = nil
    var borderWidth = 0
    var radius = 0
    var text: String? = nil
    var textColor: UInt32? = nil
    var textSize = 0
    var align = ""
    var image: String? = nil
    var label: String? = nil
    var checked: Bool? = nil
    var clip: [Int]? = nil

    func json() -> [String: Any] {
        var o: [String: Any] = ["id": id, "t": type, "x": x, "y": y, "w": w, "h": h]
        if let bg = bg { o["bg"] = Wireframe.color(bg) }
        if let b = border { o["bc"] = Wireframe.color(b); o["bw"] = borderWidth }
        if radius > 0 { o["r"] = radius }
        if let t = text { o["tx"] = t }
        if let c = textColor { o["tc"] = Wireframe.color(c) }
        if textSize > 0 { o["ts"] = textSize }
        if !align.isEmpty { o["ta"] = align }
        if let i = image { o["img"] = i }
        if let l = label { o["lbl"] = l }
        if let c = checked { o["ck"] = c }
        if let c = clip, c.count == 4 { o["clip"] = c }
        return o
    }

    /// `#rrggbbaa` from 0xAARRGGBB, as CSS reads it.
    static func color(_ c: UInt32) -> String {
        String(format: "#%02x%02x%02x%02x", (c >> 16) & 0xff, (c >> 8) & 0xff, c & 0xff, (c >> 24) & 0xff)
    }
}

/// What changed between two captures of the same screen.
struct Diff {
    let added: [Wireframe]
    let updated: [Wireframe]
    let removed: [Int64]
    let order: [Int64]?
    var empty: Bool { added.isEmpty && updated.isEmpty && removed.isEmpty && order == nil }

    static func of(_ before: [Wireframe], _ after: [Wireframe]) -> Diff {
        let old = Dictionary(before.map { ($0.id, $0) }, uniquingKeysWith: { a, _ in a })
        let now = Set(after.map { $0.id })
        let added = after.filter { old[$0.id] == nil }
        let updated = after.filter { w in old[w.id].map { $0 != w } ?? false }
        let removed = before.filter { !now.contains($0.id) }.map { $0.id }
        // Paint order matters (what is drawn on top): sent when it moved or something
        // new came in, so the new one lands in its place.
        let kept = after.filter { old[$0.id] != nil }.map { $0.id }
        let oldKept = before.filter { now.contains($0.id) }.map { $0.id }
        let order = kept != oldKept || !added.isEmpty ? after.map { $0.id } : nil
        return Diff(added: added, updated: updated, removed: removed, order: order)
    }
}
