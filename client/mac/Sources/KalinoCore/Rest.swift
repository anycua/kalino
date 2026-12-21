import Foundation

/// How long the agent watches the screen after an action; the same numbers as linux/agent.py.
public enum Timing {
    public static let poll = 0.02          // settle without redraws: how often the screen is looked at
    public static let rest = 0.15          // settle: unchanged this long after a change counts as at rest
    public static let noChange = 0.4       // settle: give up waiting for a change after this long
    public static let longest = 1.5        // settle: answer by then whatever the screen does
    public static let lookRest = 0.05      // look: unchanged this long after a change, the screen is shown before
                                           // it has come to rest
    public static let lookNoChange = 0.1   // look: no change this long, the screen is shown as it is
    public static let afterLookNoChange = 0.8  // after a look: no change this long counts as at rest
    public static let small = 32 * 32      // a change inside a smaller box is not a change
    // A box redrawn over and over on its own before an action (a video playing, a spinner) is busy: redraws and
    // changes inside it do not keep the screen from resting, nor end a wait (12-21: with a video playing, every
    // action waited the whole 1.5 s). Busy: redrawn at least busyLeast times in the busyWithin seconds before the
    // action, in a box of at most busyMost of the screen; with one, the screen is not taken to be at rest before
    // busyRest, so that a change inside it (the video paused, its time moved on) has that long to show.
    public static let busyWithin = 0.6
    public static let busyLeast = 6
    public static let busyMost = 0.5
    public static let busyRest = 0.4
    public static let pushEvery = 0.25     // /watch: a screen still being redrawn is pushed this often at most
}

/// The screen's redraws as the capture reports them, the Mac's counterpart of X's DAMAGE: how many so far and when
/// the latest came. Waiting on them costs nothing, where looking at the screen costs a grab and a comparison, so
/// settling looks only once the screen has stopped being redrawn.
public final class Redraws {
    public static let kept = 512               // redraws remembered with where they were, some seconds' worth
    private let cond = NSCondition()
    private var count = 0
    private var at = monotonic()
    private var recent: [(seq: Int, at: Double, box: Region?)] = []

    public init() {}

    /// How many redraws so far and when the latest beyond a small box came (a smaller one, the menu bar's sound
    /// bars every 0.1 s or a blinking caret, keeps no settling waiting for the screen to go quiet: 12-21, every action
    /// waited the whole 1.5 s). Read before a grab: the grab shows at least these.
    public var now: (count: Int, at: Double) {
        cond.lock()
        defer { cond.unlock() }
        return (count, at)
    }

    /// The capture saw `n` more redraws, all inside `box` (nil: it did not say where).
    public func note(_ n: Int = 1, at time: Double = monotonic(), box: Region? = nil) {
        cond.lock()
        count += n
        if box.map({ $0.area >= Timing.small }) ?? true {
            at = time
        }
        recent.append((count, time, box))
        if recent.count > Redraws.kept {
            recent.removeFirst(recent.count - Redraws.kept)
        }
        cond.broadcast()
        cond.unlock()
    }

    /// The box redrawn over and over on its own up to `t` (Timing.busyWithin): the redraws beyond a small box in the
    /// `within` seconds before it, when there are at least `least` and the capture said where each was; else nil.
    public func busy(at t: Double, within: Double = Timing.busyWithin, least: Int = Timing.busyLeast) -> Region? {
        cond.lock()
        defer { cond.unlock() }
        let window = recent.filter { $0.at > t - within && $0.at <= t }
        guard window.count >= least, window.allSatisfy({ $0.box != nil }) else {
            return nil
        }
        let boxes = window.compactMap(\.box).filter { $0.area >= Timing.small }
        guard let first = boxes.first else {
            return nil
        }
        return boxes.dropFirst().reduce(first) { $0.union($1) }
    }

    /// Since redraw `seen`: how many redraws so far, whether any came outside `busy` (any at all without one), and
    /// when the latest that counts came: beyond a small box, and outside `busy`.
    public func since(_ seen: Int, outside busy: Region?) -> (count: Int, fresh: Bool, at: Double) {
        cond.lock()
        defer { cond.unlock() }
        guard let busy else {
            return (count, count != seen, at)
        }
        let lost = recent.first.map { $0.seq > seen + 1 } ?? (count != seen)     // older than those kept
        let fresh = lost || recent.contains { $0.seq > seen && !($0.box.map(busy.contains) ?? false) }
        let counts = recent.last { r in r.box.map { $0.area >= Timing.small && !busy.contains($0) } ?? true }
        return (count, fresh, counts?.at ?? -Double.infinity)
    }

    /// Until a redraw beyond the first `count`, or `timeout` seconds.
    public func wait(after count: Int, timeout: Double) {
        let deadline = Date(timeIntervalSinceNow: max(timeout, 0))
        cond.lock()
        while self.count == count {
            if !cond.wait(until: deadline) {
                break
            }
        }
        cond.unlock()
    }
}

/// The screen after an action, watched from `before` (a frame showing `seen` redraws) until it comes to rest.
/// until() can be asked twice: first with short bounds (a look before the screen has come to rest), then with the
/// usual ones, going on from there. With redraws the screen is looked at only once it has gone `rest` without a
/// redraw (and when the time is up while it is still being redrawn); without, every Timing.poll.
public final class Rest {
    private let grab: () throws -> Frame
    private let redraws: Redraws?
    private let small: Int
    public let busy: Region?                        // busy on its own before the action (Timing.busyWithin)
    public let t0: Double
    public private(set) var last: Frame          // the last frame that changed from the one before it
    public private(set) var latest: Frame        // the last frame grabbed: what a look shows, small changes and all
    private var since: Double
    public private(set) var changed = false
    public private(set) var seen: Int
    public private(set) var grabs = 0

    /// `busy`: Redraws.busy just before the action; one beyond Timing.busyMost of the screen is not used.
    public init(before: Frame, seen: Int, redraws: Redraws?, small: Int = Timing.small, busy: Region? = nil,
                grab: @escaping () throws -> Frame) {
        self.grab = grab
        self.redraws = redraws
        self.small = small
        self.busy = busy.flatMap {
            Double($0.area) <= Timing.busyMost * Double(before.width * before.height) ? $0 : nil
        }
        self.t0 = monotonic()
        self.last = before
        self.latest = before
        self.since = t0
        self.seen = seen
    }

    private func look(count: Int, at: Double) throws {
        let now = try grab()
        seen = count
        grabs += 1
        latest = now
        if KalinoCore.changed(now, last, small: small, skip: busy) {
            last = now
            since = at
            changed = true
        }
    }

    /// Seconds waited, once the screen has changed and held still for `rest`, or not changed for `noChange`, or
    /// `longest` is up.
    public func until(rest: Double, noChange: Double, longest: Double) throws -> Double {
        guard let redraws else {
            return try polled(rest: rest, noChange: noChange, longest: longest)
        }
        let quiet = busy == nil ? noChange : max(noChange, Timing.busyRest)
        while true {
            let t = monotonic()
            let waited = t - t0
            let (count, fresh, at) = redraws.since(seen, outside: busy)
            if waited >= longest {
                if fresh {
                    try look(count: count, at: at)
                }
                return rounded(waited)
            }
            if fresh {                              // redrawn since the last look at it, outside the busy box
                if t - at >= rest {
                    try look(count: count, at: at)
                } else {
                    redraws.wait(after: count, timeout: min(at + rest, t0 + longest) - t)
                }
                continue
            }
            if (changed && t - since >= rest) || (!changed && waited >= quiet) {
                return rounded(waited)
            }
            redraws.wait(after: count, timeout: min(changed ? since + rest : t0 + quiet, t0 + longest) - t)
        }
    }

    private func polled(rest: Double, noChange: Double, longest: Double) throws -> Double {
        while true {
            Thread.sleep(forTimeInterval: Timing.poll)
            let now = try grab()
            let t = monotonic()
            grabs += 1
            latest = now
            if KalinoCore.changed(now, last, small: small) {
                last = now
                since = t
                changed = true
            }
            let waited = t - t0
            if (changed && t - since >= rest) || (!changed && waited >= noChange) || waited >= longest {
                return rounded(waited)
            }
        }
    }
}

/// Seconds to the millisecond, as the agent reports them.
public func rounded(_ seconds: Double) -> Double {
    (seconds * 1000).rounded() / 1000
}
