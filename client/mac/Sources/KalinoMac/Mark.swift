#if os(macOS)
import AppKit
import KalinoCore

/// Kalino's mark, the mascot, as the menu bar shows it: a template image, which the bar gives its colour, the body
/// solid, its shadow under it faint, its eyes cut out of it; while the user is heard, with sound bars beside it that go
/// up and down with the user's voice (Loudness), in the bar's colour too.
/// The outlines are the mascot's own (Kalino's mark, drawn in an 800 by 404 box), each an SVG path's d.
enum Mark {
    static let box = CGSize(width: 800, height: 404)
    static let shadow = [
        """
        M89.48 382.89C131.67 398.03 183.04 388.03 222.15 366.67C240.2 356.81 256.56 343.91 272.06 330.48C278.8
        324.65 289.17 315.77 296.47 311.05C299.97 308.78 305.81 305.83 309.79 304.63C314.38 303.26 320.87 303.68
        325.28 303.77C219.55 153.42 143.49 276.47 89.48 382.89Z
        """,
        """
        M477.33 341.68C483.21 346.84 482.96 346.79 490.02 351.7C494.01 354.48 498.45 357.39 502.6 359.92C511.47
        365.33 519.45 369.29 529.1 373.11C548.67 380.86 568.51 383.63 589.44 381.19C624.8 377.07 659.83 360.42
        684.08 334.5C596.44 255.15 538.31 223.66 477.33 341.68Z
        """,
    ]
    static let body = """
        M13.9 304.08C13.9 267.68 45.66 238.71 79.87 238.71C109.74 238.71 121.51 262.38 140.76 262.38C161.65
        262.38 178.53 225.03 187.17 208.52C198.62 186.66 209.98 162.86 221.67 141.62C257.2 77.05 309.94 13.9
        390.07 13.9C480.01 13.9 521.81 95.34 552.99 166.73C564.38 192.82 594.07 265.79 626.62 265.79C649.03
        265.79 660.18 223.51 672.93 201.84C686.45 178.84 706.39 157.39 735.17 157.39C761.18 157.39 786.1 178.59
        786.1 205.86C786.1 239.13 755.74 244.97 733.84 270.95C720.64 286.63 698.4 323.88 684.08 334.5C675.49
        340.86 662.46 344.29 651.8 344.29C603.74 344.29 583.41 291.49 541.91 291.49C509.91 291.49 493.29 320.06
        477.33 341.68C462.72 361.48 444.32 378.2 418.16 378.2C377.85 378.2 349.27 332.57 325.28 303.77C309.96
        285.38 287.83 269.24 262.93 269.24C195.15 269.24 170.09 389.32 89.48 382.89C74.21 381.67 50.54 368.04
        39.41 357.2C23.93 342.13 13.9 326.22 13.9 304.08Z
        """
    static let eyes = [
        """
        M323.11 125.93C326.81 112.41 340.77 104.45 354.29 108.16C367.81 111.86 375.77 125.83 372.06
        139.34L355.39 200.17C351.69 213.69 337.72 221.64 324.2 217.94C310.69 214.23 302.73 200.27 306.44
        186.75L323.11 125.93Z
        """,
        """
        M426.98 108.03C430.5 94.46 444.35 86.32 457.92 89.84C471.48 93.36 479.62 107.21 476.1 120.78L460.15
        182.22C456.63 195.78 442.78 203.93 429.22 200.41C415.65 196.88 407.51 183.03 411.03 169.47L426.98
        108.03Z
        """,
    ]
    static let high: CGFloat = 15                 // as high as the menu bar's icons
    static let bar: CGFloat = 2.4, between: CGFloat = 1.6, lowest: CGFloat = 3     // a sound bar, the gap after one
    /// The mark as the menu bar shows it (its width as the mark has it).
    static let icon = image(height: high)

    /// The mark with sound bars beside it, one for each loudness (0 to 1, the latest last), the first ones low when
    /// there are fewer than Loudness.kept.
    static func hearing(_ loudness: [Double]) -> NSImage {
        image(height: high, bars: Array(repeating: 0, count: max(0, Loudness.kept - loudness.count)) + loudness)
    }

    /// The mark `height` points high, with a sound bar for each of `bars` after it.
    static func image(height: CGFloat, bars: [Double] = []) -> NSImage {
        let s = height / high
        let wide = (height * box.width / box.height).rounded()
        let size = NSSize(width: wide + (bars.isEmpty ? 0 : CGFloat(bars.count) * (bar + between) * s + between * s),
                          height: height)
        let made = NSImage(size: size, flipped: true) { rect in
            guard let g = NSGraphicsContext.current?.cgContext else {
                return false
            }
            g.setFillColor(NSColor.black.cgColor)
            for (i, level) in bars.enumerated() {
                let h = (lowest + (high - lowest) * CGFloat(min(1, max(0, level)))) * s
                let x = wide + (between * 2 + CGFloat(i) * (bar + between)) * s
                g.addPath(CGPath(roundedRect: CGRect(x: x, y: (height - h) / 2, width: bar * s, height: h),
                                 cornerWidth: bar * s / 2, cornerHeight: bar * s / 2, transform: nil))
            }
            g.fillPath()
            g.scaleBy(x: wide / box.width, y: height / box.height)
            g.setFillColor(NSColor.black.withAlphaComponent(0.45).cgColor)
            for d in shadow {
                g.addPath(path(d))
            }
            g.fillPath()
            g.setFillColor(NSColor.black.cgColor)
            g.addPath(path(body))
            g.fillPath()
            g.setBlendMode(.clear)
            for d in eyes {
                g.addPath(path(d))
            }
            g.fillPath()
            return true
        }
        made.isTemplate = true
        made.accessibilityDescription = "Kalino"
        return made
    }

    /// An outline (an SVG path's d) as a path to draw.
    static func path(_ d: String) -> CGPath {
        let p = CGMutablePath()
        for s in outline(d) {
            switch s {
            case .move(let a):
                p.move(to: a)
            case .line(let a):
                p.addLine(to: a)
            case .curve(let a, let b, let c):
                p.addCurve(to: c, control1: a, control2: b)
            case .close:
                p.closeSubpath()
            }
        }
        return p
    }

    /// The mark as the menu bar shows it, on a light bar and on a dark one: as it is, while the user is heard, and with
    /// no core (grey), drawn four times as big into a PNG (for checking its look without a screen:
    /// `kalino-agent --draw-chat FILE` writes it to FILE-mark.png).
    static func drawSample(to path: String) throws {
        let scale: CGFloat = 4, gap: CGFloat = 12
        let marks = [image(height: high * scale), image(height: high * scale, bars: [0.1, 0.6, 1, 0.35]),
                     image(height: high * scale)]
        let bars: [(NSColor, [NSColor])] = [            // a menu bar, and the colours it draws the three marks in
            (NSColor(white: 0.93, alpha: 1), [.black, .black, NSColor(white: 0.62, alpha: 1)]),
            (NSColor(white: 0.16, alpha: 1), [.white, .white, NSColor(white: 0.45, alpha: 1)]),
        ]
        let across = marks.reduce(gap) { $0 + $1.size.width + gap }, row = high * scale + 2 * gap
        let size = NSSize(width: across, height: row * CGFloat(bars.count))
        guard let rep = NSBitmapImageRep(bitmapDataPlanes: nil, pixelsWide: Int(size.width),
                                         pixelsHigh: Int(size.height), bitsPerSample: 8, samplesPerPixel: 4,
                                         hasAlpha: true, isPlanar: false, colorSpaceName: .deviceRGB, bytesPerRow: 0,
                                         bitsPerPixel: 0) else {
            throw CocoaError(.fileWriteUnknown)
        }
        NSGraphicsContext.saveGraphicsState()
        NSGraphicsContext.current = NSGraphicsContext(bitmapImageRep: rep)
        for (k, (back, colors)) in bars.enumerated() {
            let y = CGFloat(bars.count - 1 - k) * row
            back.setFill()
            NSRect(x: 0, y: y, width: size.width, height: row).fill()
            var x = gap
            for (one, color) in zip(marks, colors) {
                let tinted = NSImage(size: one.size, flipped: false) { rect in
                    one.draw(in: rect)
                    color.set()
                    rect.fill(using: .sourceAtop)
                    return true
                }
                tinted.draw(in: NSRect(x: x, y: y + gap, width: one.size.width, height: one.size.height))
                x += one.size.width + gap
            }
        }
        NSGraphicsContext.restoreGraphicsState()
        guard let png = rep.representation(using: .png, properties: [:]) else {
            throw CocoaError(.fileWriteUnknown)
        }
        try png.write(to: URL(fileURLWithPath: path))
    }
}
#endif
