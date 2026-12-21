#if os(macOS)
import AppKit
import Foundation
import KalinoCore

/// The shortcuts the user set for menu items (System Settings > Keyboard > Keyboard Shortcuts > App Shortcuts), for
/// every app and for the app in front. A combo that presses one of them runs that menu item, whatever the model
/// meant by it: 12-21, the model pressed command-L for Chrome's address bar on a Mac where command-L is Lock Screen
/// in every app, and the screen locked. Such a combo is not pressed; the model is told what it would have done.
enum UserShortcuts {
    /// Menu item titles by key equivalent ("@l"), read from the user's settings now.
    static func set(app: String?) -> [(title: String, keys: String)] {
        let domains = [UserDefaults.globalDomain] + (app.map { [$0] } ?? [])
        return domains.flatMap { domain -> [(title: String, keys: String)] in
            let d = UserDefaults.standard.persistentDomain(forName: domain)?["NSUserKeyEquivalents"] as? [String: String]
            return (d ?? [:]).map { (title: $0.key, keys: $0.value) }
        }
    }

    /// The menu item a combo would run in place of its usual work, by its title (the last part of a menu path such
    /// as "\u{1B}File\u{1B}Save"); nil when the user set none for it.
    static func taken(_ combo: String) -> String? {
        let app = NSWorkspace.shared.frontmostApplication?.bundleIdentifier
        guard let hit = set(app: app).first(where: { Keys.presses(combo, $0.keys) }) else {
            return nil
        }
        return hit.title.split(separator: "\u{1B}").last.map(String.init) ?? hit.title
    }
}
#endif
