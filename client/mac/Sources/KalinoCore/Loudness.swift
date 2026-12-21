import Foundation

/// How loud the microphone has been, piece by piece (each 0.1 s of 16-bit samples), for the menu bar to show the user
/// being heard: the last few, each from 0 (quieter than QUIET dB) to 1 (as loud as LOUD dB or more).
public final class Loudness: @unchecked Sendable {
    public static let shared = Loudness()
    static let quiet = -50.0, loud = -12.0           // dB of full scale
    public static let kept = 4
    private let lock = NSLock()
    private var last: [Double] = []

    public init() {}

    /// A piece of 16-bit little-endian samples heard.
    public func put(_ bytes: [UInt8]) {
        let n = bytes.count / 2
        guard n > 0 else {
            return
        }
        var sum = 0.0
        for i in 0..<n {
            let v = Double(Int16(bitPattern: UInt16(bytes[2 * i]) | UInt16(bytes[2 * i + 1]) << 8))
            sum += v * v
        }
        let db = 20 * log10(max(sqrt(sum / Double(n)), 1) / 32768)
        let level = min(1, max(0, (db - Loudness.quiet) / (Loudness.loud - Loudness.quiet)))
        lock.withLock {
            last = Array((last + [level]).suffix(Loudness.kept))
        }
    }

    /// The last `kept` pieces' loudness, the latest last (fewer at first).
    public var recent: [Double] {
        lock.withLock { last }
    }
}
