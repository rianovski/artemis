import Foundation
import MachO

/// The app's own binaries (the executable and the frameworks in its bundle) as
/// a crash stack's last section, so the server can symbolicate it with the
/// build's dSYMs:
///
///     Binary Images:
///     0x0000000104a20000 ArtemisDemo <8F3E0C2A9B1D4E6F8A7B6C5D4E3F2A1B>
///
/// One line per image: load address, file name, UUID (32 hex digits with no
/// dashes, which `Redact` never touches). System libraries are left out: their
/// frames are already named. Images are read once at start, because they are
/// loaded before `main`, and the signal handler writes the text as it is.
enum BinaryImages {
    static let maxImages = 32

    static func section(bundlePath: String = Bundle.main.bundlePath) -> String {
        var lines: [String] = []
        let root = bundlePath.hasSuffix("/") ? bundlePath : bundlePath + "/"
        for i in 0..<_dyld_image_count() where lines.count < maxImages {
            guard let cName = _dyld_get_image_name(i), let header = _dyld_get_image_header(i) else { continue }
            let path = String(cString: cName)
            guard path.hasPrefix(root), let uuid = uuidOf(header) else { continue }
            let name = (path as NSString).lastPathComponent
            guard !name.contains(" ") else { continue }
            lines.append(line(address: UInt(bitPattern: header), name: name, uuid: uuid))
        }
        return lines.isEmpty ? "" : "Binary Images:\n" + lines.joined(separator: "\n") + "\n"
    }

    static func line(address: UInt, name: String, uuid: String) -> String {
        let hex = String(address, radix: 16)
        return "0x" + String(repeating: "0", count: max(0, 16 - hex.count)) + hex + " " + name + " <" + uuid + ">"
    }

    /// LC_UUID of a loaded 64-bit image, as 32 upper-case hex digits.
    static func uuidOf(_ header: UnsafePointer<mach_header>) -> String? {
        guard header.pointee.magic == MH_MAGIC_64 else { return nil }
        var cursor = UnsafeRawPointer(header).advanced(by: MemoryLayout<mach_header_64>.size)
        for _ in 0..<header.pointee.ncmds {
            let cmd = cursor.assumingMemoryBound(to: load_command.self).pointee
            if cmd.cmd == UInt32(LC_UUID) {
                let u = cursor.assumingMemoryBound(to: uuid_command.self).pointee.uuid
                let bytes = [u.0, u.1, u.2, u.3, u.4, u.5, u.6, u.7, u.8, u.9, u.10, u.11, u.12, u.13, u.14, u.15]
                return bytes.map { String(format: "%02X", $0) }.joined()
            }
            guard cmd.cmdsize > 0 else { return nil }
            cursor = cursor.advanced(by: Int(cmd.cmdsize))
        }
        return nil
    }
}
