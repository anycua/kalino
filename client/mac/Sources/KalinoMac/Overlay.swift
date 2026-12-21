#if os(macOS)
import AppKit
import Foundation
import KalinoCore
import QuartzCore

/// What the agent shows on the screen: a status line at the top, a ring where it is about to act, and a subtitle at
/// the bottom with the words heard as the user speaks (it fades a few seconds after the last ones). A window
/// above everything that lets every click through and is left out of the agent's own picture (the capture leaves
/// this app's windows out), so the model never sees it.
final class Overlay {
    private var window: NSWindow?
    private let ring = CAShapeLayer()
    private let line = NSTextField(labelWithString: "")
    private let caption = NSTextField(labelWithString: "")
    private var hide: DispatchWorkItem?
    private var hideLine: DispatchWorkItem?
    private var hideCaption: DispatchWorkItem?
    static let lineStays = 3.0                 // seconds a status line stays, but for acting and choosing
    static let captionStays = 4.0              // seconds the subtitle stays after the last words came

    /// Make the window; on the main thread.
    func setUp() {
        guard let screen = NSScreen.screens.first else {         // the one global coordinates start at
            return
        }
        let w = NSWindow(contentRect: screen.frame, styleMask: .borderless, backing: .buffered, defer: false)
        w.isOpaque = false
        w.backgroundColor = .clear
        w.hasShadow = false
        w.ignoresMouseEvents = true
        w.level = .screenSaver
        w.collectionBehavior = [.canJoinAllSpaces, .stationary, .fullScreenAuxiliary, .ignoresCycle]
        w.sharingType = .none
        let view = NSView(frame: NSRect(origin: .zero, size: screen.frame.size))
        view.wantsLayer = true
        ring.fillColor = NSColor.clear.cgColor
        ring.strokeColor = NSColor.systemBlue.cgColor
        ring.lineWidth = 3
        ring.path = CGPath(ellipseIn: CGRect(x: -18, y: -18, width: 36, height: 36), transform: nil)
        ring.isHidden = true
        view.layer?.addSublayer(ring)
        line.font = .systemFont(ofSize: 15, weight: .medium)
        line.textColor = .white
        line.alignment = .center
        line.wantsLayer = true
        line.layer?.backgroundColor = NSColor.black.withAlphaComponent(0.7).cgColor
        line.layer?.cornerRadius = 8
        line.isHidden = true
        view.addSubview(line)
        caption.font = .systemFont(ofSize: 22, weight: .medium)
        caption.textColor = .white
        caption.alignment = .center
        caption.lineBreakMode = .byTruncatingHead           // a long sentence shows its latest words
        caption.wantsLayer = true
        caption.layer?.backgroundColor = NSColor.black.withAlphaComponent(0.7).cgColor
        caption.layer?.cornerRadius = 10
        caption.isHidden = true
        view.addSubview(caption)
        w.contentView = view
        w.orderFrontRegardless()
        window = w
    }

    /// Cover the main display again once the displays changed (another made main, one plugged in or out, a new
    /// size); on the main thread. The line, the ring and the subtitle are placed from the view's size as they come.
    func follow() {
        guard let w = window, let screen = NSScreen.screens.first, w.frame != screen.frame else {
            return
        }
        w.setFrame(screen.frame, display: true)
        w.contentView?.frame = NSRect(origin: .zero, size: screen.frame.size)
    }

    /// {"status", "label", "ring": [x, y], "box": [x, y, w, h]} in points from the top left; {} clears. {"caption"}
    /// alone sets the subtitle and leaves the rest as it is.
    func show(_ what: [String: Any]) {
        DispatchQueue.main.async { [self] in
            guard let view = window?.contentView else {
                return
            }
            if let text = what["caption"] as? String {
                subtitle(text, in: view)
                if what.count == 1 {
                    return
                }
            } else if what.isEmpty {
                subtitle("", in: view)
            }
            let height = view.bounds.height
            let status = what["status"] as? String ?? ""
            let state = what["state"] as? String ?? ""
            let label = what["label"] as? String ?? ""
            let text = CoreState.idle(state) && label.isEmpty ? ""     // the core idle: the menu bar says whether heard
                : [status, label].filter { !$0.isEmpty }.joined(separator: Lang.tr(": "))
            line.stringValue = "  \(text)  "
            line.isHidden = text.isEmpty
            hideLine?.cancel()
            if !text.isEmpty && !CoreState.acts(state) {
                let later = DispatchWorkItem { [weak self] in
                    self?.line.isHidden = true
                }
                hideLine = later
                DispatchQueue.main.asyncAfter(deadline: .now() + Overlay.lineStays, execute: later)
            }
            line.sizeToFit()
            line.frame.origin = CGPoint(x: (view.bounds.width - line.frame.width) / 2, y: height - 60)
            var at: CGPoint?
            let ring = (what["ring"] as? [Any] ?? []).compactMap { Wire.number($0) }
            let box = (what["box"] as? [Any] ?? []).compactMap { Wire.number($0) }
            if ring.count == 2 {
                at = CGPoint(x: ring[0], y: ring[1])
            } else if box.count == 4 {
                at = CGPoint(x: box[0] + box[2] / 2, y: box[1] + box[3] / 2)
            }
            CATransaction.begin()
            CATransaction.setDisableActions(true)
            if let at {
                self.ring.position = CGPoint(x: at.x, y: height - at.y)
                self.ring.isHidden = false
            } else {
                self.ring.isHidden = true
            }
            CATransaction.commit()
            hide?.cancel()
            let later = DispatchWorkItem { [weak self] in
                self?.ring.isHidden = true
            }
            hide = later
            DispatchQueue.main.asyncAfter(deadline: .now() + 1.5, execute: later)
        }
    }

    /// The subtitle: `text` at the bottom middle, at most three quarters of the screen wide; "" hides it. On the
    /// main thread.
    private func subtitle(_ text: String, in view: NSView) {
        hideCaption?.cancel()
        caption.isHidden = text.isEmpty
        guard !text.isEmpty else {
            return
        }
        caption.stringValue = "  \(text)  "
        caption.sizeToFit()
        let width = min(caption.frame.width, view.bounds.width * 0.75)
        caption.frame = NSRect(x: (view.bounds.width - width) / 2, y: 90, width: width, height: caption.frame.height + 8)
        let later = DispatchWorkItem { [weak self] in
            self?.caption.isHidden = true
        }
        hideCaption = later
        DispatchQueue.main.asyncAfter(deadline: .now() + Overlay.captionStays, execute: later)
    }
}
#endif
