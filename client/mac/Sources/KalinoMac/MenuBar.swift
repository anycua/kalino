#if os(macOS)
import AppKit
import KalinoCore

/// The agent in the menu bar, at the top right, the way QVoice sits there: an icon (Kalino's mark, in the bar's own
/// colour: with sound bars beside it that move with the user's voice while the user is heard, grey with no core
/// connected) and a menu: the key to press, how things stand, start and stop listening, listen all the time, stop what is under
/// way, show or hide the conversation panel (its own shortcut too), change the key, quit. What it shows is the agent's
/// MenuState. It starts hearing the user all the time (on a small screen the icon may be hidden behind the notch, with
/// no menu to turn listening on from), until the user taps the trigger key (TriggerKey); then a tap starts hearing
/// the user and a tap stops it, the core stopping it a few seconds after a finished sentence, and tapped twice quickly
/// the user is heard all the time again. Esc stops what is under way and the listening. While the user is
/// not heard the microphone reaches the core as silence (Agent.ear).
final class MenuBar: NSObject {
    static let triggerKey = "triggerKeys"
    private let agent: Agent
    private let overlay: Overlay
    private let chat: ChatPanel
    private var item: NSStatusItem?
    private let menu = NSMenu()
    private(set) var trigger: Trigger!
    private lazy var models = ModelMenu(inbox: agent.inbox)
    private var keysWatched = true               // Input Monitoring allowed: the trigger key and Esc are seen
    private var pulse: Timer?                    // while the user is heard: the sound bars drawn anew

    init(agent: Agent, overlay: Overlay, chat: ChatPanel) {
        self.agent = agent
        self.overlay = overlay
        self.chat = chat
    }

    private var keys: [Int] {
        UserDefaults.standard.array(forKey: MenuBar.triggerKey) as? [Int] ?? [TriggerKey.rightCommand]
    }

    private var keyNames: String {
        keys.map { TriggerKey.name($0) }.joined(separator: Lang.tr(" or "))
    }

    private var hint: String {
        !keysWatched ? noKeys
            : agent.ear.always ? Lang.tr("Listening all the time; tap {keys} to stop listening", ["keys": keyNames])
            : Lang.tr("Tap {keys} to start speaking and again to stop, twice quickly to be heard all the time",
                      ["keys": keyNames])
    }

    private var noKeys: String {
        Lang.tr("The shortcut does not work: allow kalino-agent in System Settings → Privacy & Security → "
                + "Input Monitoring, then restart it. Meanwhile click Start listening in the menu")
    }

    /// The icon, the trigger and the first line of the conversation; on the main thread.
    func setUp() {
        agent.ear.always = true                          // each start, whatever was chosen the last time
        trigger = Trigger(codes: keys, fired: { [weak self] in
            guard let self else { return }
            if agent.ear.always {
                always(false)
            } else {
                listen(!agent.ear.listening)
            }
        }, twice: { [weak self] in self?.always(true) })
        chat.changed = { [weak self] in self?.draw() }
        chat.menu = menu                                 // the same menu from the panel: the item may not fit the bar
        let item = NSStatusBar.system.statusItem(withLength: NSStatusItem.variableLength)
        item.menu = menu
        self.item = item
        draw()
    }

    /// Whether the user's keys are seen (Watch, with Input Monitoring): without them the trigger and Esc do nothing,
    /// and the menu and the conversation say so.
    func watching(keys: Bool) {
        keysWatched = keys
        chat.add(["who": "note", "text": hint, "tone": keys ? "tip" : "error"])
        draw()
    }

    /// What the core says about the model providers (POST /show {"providers"}); on the main thread.
    func providers(_ status: [String: Any]) {
        models.update(status)
        draw()
    }

    /// Show the agent's state anew; from any thread.
    func refresh() {
        DispatchQueue.main.async { [self] in
            draw()
        }
    }

    /// Esc from the user (Watch): stop listening, as the core stops what is under way.
    func escaped() {
        if agent.ear.listening {
            listen(false)
        }
    }

    private func listen(_ on: Bool) {
        agent.ear.listening = on                         // the agent tells us to refresh
        let s = agent.menuState()
        let stop = keysWatched ? Lang.tr("tap {keys} again to stop", ["keys": keyNames])
            : Lang.tr("click Stop listening in the menu to stop")
        overlay.show(["caption": on ? (s.connected ? Lang.tr("Listening… ({stop})", ["stop": stop])
                                       : Lang.tr("Core not connected; nothing said is heard")) : ""])
    }

    /// The icon and the menu as things stand; on the main thread.
    private func draw() {
        let s = agent.menuState()
        if let button = item?.button {
            button.image = s.hears ? Mark.hearing(Loudness.shared.recent) : Mark.icon
            button.appearsDisabled = !s.connected
            button.toolTip = "Kalino" + Lang.tr(": ") + s.line
        }
        if s.hears && pulse == nil {
            pulse = Timer.scheduledTimer(withTimeInterval: 0.1, repeats: true) { [weak self] _ in
                self?.item?.button?.image = Mark.hearing(Loudness.shared.recent)
            }
        } else if !s.hears {
            pulse?.invalidate()
            pulse = nil
        }
        menu.removeAllItems()
        models.add(to: menu)
        menu.addItem(.separator())
        menu.addItem(MenuCard.item([
            MenuCard.Row(symbol: s.symbol, color: s.hears ? .systemRed : s.connected ? .systemBlue : .systemOrange,
                         text: s.line),
            MenuCard.Row(symbol: keysWatched ? "keyboard" : "exclamationmark.triangle.fill",
                         color: keysWatched ? .secondaryLabelColor : .systemRed, text: hint, small: true),
        ]))
        add(s.listenTitle, #selector(toggleListening))
        add(Lang.tr("Always listen (no key)"), #selector(toggleAlways)).state = s.always ? .on : .off
        add(Lang.tr("Stop what is under way"), #selector(stopWork))
        menu.addItem(.separator())
        let switching = ChatPanel.switching(hide: chat.shown)
        let talk = add(switching.title, #selector(toggleChat))
        talk.image = NSImage(systemSymbolName: switching.symbol, accessibilityDescription: nil)
        if let keys = chat.shortcut {
            talk.keyEquivalent = keys.letter
            talk.keyEquivalentModifierMask = keys.flags
        }
        menu.addItem(.separator())
        add(Lang.tr("Change the shortcut…"), #selector(changeKey))
        add(Lang.tr("Reset the shortcut to Right Command"), #selector(resetKey))
        menu.addItem(.separator())
        add(Lang.tr("Quit Kalino"), #selector(quit))
    }

    @discardableResult
    private func add(_ title: String, _ action: Selector) -> NSMenuItem {
        let i = NSMenuItem(title: title, action: action, keyEquivalent: "")
        i.target = self
        menu.addItem(i)
        return i
    }

    @objc private func toggleListening() {
        listen(!agent.ear.listening)
    }

    @objc private func toggleAlways() {
        always(!agent.ear.always)
    }

    /// Heard all the time or not, kept for the next start; a tap's listening ends either way.
    private func always(_ on: Bool) {
        agent.ear.always = on
        agent.ear.listening = false
        overlay.show(["caption": on ? Lang.tr("Always listening: on (tap {keys} to turn it off)", ["keys": keyNames])
                                    : Lang.tr("Always listening: off")])
        draw()
    }

    @objc private func stopWork() {
        listen(false)
        agent.hand.escaped(at: monotonic())             // as Esc: the core stops what is under way
    }

    @objc private func toggleChat() {
        chat.toggle()                                    // the menu is drawn again (chat.changed)
    }

    @objc private func changeKey() {
        overlay.show(["caption": Lang.tr("Press the key you want to start speaking with (Esc gives up)")])
        trigger.capture { [weak self] code in
            self?.captured(code)
        }
    }

    private func captured(_ code: Int) {
        if code == Int(Keys.named["escape"] ?? 0) {
            overlay.show(["caption": ""])
            return
        }
        if TriggerKey.typing(code) {
            overlay.show(["caption": Lang.tr("{key} is a key for typing, not a good shortcut", ["key": TriggerKey.name(code)])])
            return
        }
        setKeys([code])
    }

    @objc private func resetKey() {
        setKeys([TriggerKey.rightCommand])
    }

    private func setKeys(_ codes: [Int]) {
        UserDefaults.standard.set(codes, forKey: MenuBar.triggerKey)
        trigger.codes = codes
        overlay.show(["caption": Lang.tr("Shortcut: {keys}", ["keys": keyNames])])
        draw()
    }

    @objc private func quit() {
        NSApp.terminate(nil)
    }
}
#endif
