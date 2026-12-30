// Smoke driver: pid-scoped keys, Accessibility queries, and trace waits. Never posts to the HID stream.
//
// Exit codes: 0 done (others-panel: another Nōtrino window is on screen); 1 session-ok: not on the console, the screen
// locked or the display asleep (others-panel: no other Nōtrino window); 3 check-access: a permission missing; 4 press:
// no element with that label; 5 wait-trace: timed out; 6 quit: no running application for the pid, or it outlived the
// wait; 7 the pid isn't alive; 8 the identity guard refused the pid; 9 others-panel: no window list; 10 value: no
// focused element, or it has no value (never printed as ""); editor: no text area; 11 input-source: not switched on in System Settings, or
// macOS refused it; 64 usage or an unknown command or key.
import AppKit
import ApplicationServices
import Carbon
import Darwin

func fail(_ msg: String, _ code: Int32) -> Never {
    FileHandle.standardError.write(Data((msg + "\n").utf8)); exit(code)
}
func out(_ s: String) { print(s) }

let args = Array(CommandLine.arguments.dropFirst())
guard let cmd = args.first else { fail("usage: driver <command> ...", 64) }

func pidArg(_ i: Int) -> pid_t {
    guard args.count > i, let p = Int32(args[i]), p > 0 else { fail("bad pid", 64) }
    guard kill(p, 0) == 0 || errno == EPERM else { fail("pid \(p) is not alive", 7) }
    return p
}
// Identity guard: act only on processes whose executable lives under this repo's target/ directory
// (derived from the driver's own path), or under $NOTRINO_SMOKE_ALLOW_DIR.
func realDir(_ p: String) -> String {
    let r = URL(fileURLWithPath: p).resolvingSymlinksInPath().path
    return r.hasSuffix("/") ? r : r + "/"
}
func guardedPid(_ i: Int) -> pid_t {
    let p = pidArg(i)
    guard let path = pathOf(p) else { fail("refusing pid \(p): no executable path", 8) }
    var allowed: [String] = []
    if let me = pathOf(getpid()) {
        allowed.append(realDir(((me as NSString).deletingLastPathComponent as NSString).deletingLastPathComponent))
    }
    if let extra = ProcessInfo.processInfo.environment["NOTRINO_SMOKE_ALLOW_DIR"], !extra.isEmpty {
        allowed.append(realDir(extra))
    }
    let real = URL(fileURLWithPath: path).resolvingSymlinksInPath().path
    if !allowed.contains(where: { real.hasPrefix($0) }) {
        fail("refusing pid \(p): \(real) is not under an allowed directory", 8)
    }
    return p
}
func pathOf(_ pid: pid_t) -> String? {
    var buf = [CChar](repeating: 0, count: 4096)
    return proc_pidpath(pid, &buf, UInt32(buf.count)) > 0 ? String(cString: buf) : nil
}

// MARK: clock
func epochMs() -> Int64 { Int64((Date().timeIntervalSince1970 * 1000).rounded(.down)) }
func idleSeconds() -> Double {
    CGEventSource.secondsSinceLastEventType(.hidSystemState, eventType: CGEventType(rawValue: ~0)!)
}
// Our own posts reset the idle counters as Graham's input does (postToPid with .privateState resets both
// secondsSinceLastEventType and HIDIdleTime). So type, key and press stamp the moment just after their last posted
// event into $SMOKE_POST_STAMP (epoch ms, one line, overwritten) when it is set; the smoke script's input watch counts
// only input later than that.
func stampPost() {
    guard let f = ProcessInfo.processInfo.environment["SMOKE_POST_STAMP"], !f.isEmpty else { return }
    try? "\(epochMs())\n".write(toFile: f, atomically: true, encoding: .utf8)
}

// MARK: keys
let keyCodes: [String: CGKeyCode] = [
    "return": 36, "esc": 53, "delete": 51, "up": 126, "down": 125, "left": 123, "right": 124, "tab": 48, "space": 49,
    "a": 0, "s": 1, "d": 2, "f": 3, "h": 4, "g": 5, "z": 6, "x": 7, "c": 8, "v": 9, "b": 11,
    "q": 12, "w": 13, "e": 14, "r": 15, "y": 16, "t": 17, "o": 31, "u": 32, "i": 34, "p": 35,
    "l": 37, "j": 38, "k": 40, "n": 45, "m": 46,
]
let src = CGEventSource(stateID: .privateState)

func post(_ pid: pid_t, _ code: CGKeyCode, _ flags: CGEventFlags, unicode: [UniChar]? = nil) {
    for down in [true, false] {
        guard let e = CGEvent(keyboardEventSource: src, virtualKey: code, keyDown: down) else { continue }
        e.flags = flags
        if var u = unicode { e.keyboardSetUnicodeString(stringLength: u.count, unicodeString: &u) }
        e.postToPid(pid)
        usleep(8000)
    }
}

// A modifier's own press or release, as the keyboard sends it: a flagsChanged event for its virtual key, carrying the
// flags held after it. Slint (1.18) takes its modifier state only from modifier-key events (winit makes those from
// flagsChanged with a nonzero key code), never from the flags on a key event, so a combo needs these around its key.
func postModifier(_ pid: pid_t, _ code: CGKeyCode, _ flags: CGEventFlags, down: Bool) {
    guard let e = CGEvent(keyboardEventSource: src, virtualKey: code, keyDown: down) else { return }
    e.type = .flagsChanged
    e.flags = flags
    e.postToPid(pid)
    usleep(8000)
}

// MARK: accessibility
func attr(_ el: AXUIElement, _ name: String) -> AnyObject? {
    var v: CFTypeRef?
    return AXUIElementCopyAttributeValue(el, name as CFString, &v) == .success ? (v as AnyObject?) : nil
}
func labelCandidates(_ el: AXUIElement) -> [String] {
    [kAXDescriptionAttribute, kAXTitleAttribute].compactMap {
        (attr(el, $0 as String) as? String).flatMap { $0.isEmpty ? nil : $0 }
    }
}
func label(_ el: AXUIElement) -> String { labelCandidates(el).first ?? "" }
func valueString(_ el: AXUIElement) -> String {
    guard let v = attr(el, kAXValueAttribute as String) else { return "" }
    return (v as? String) ?? "\(v)"
}
func walk(_ el: AXUIElement, _ visit: (AXUIElement) -> Bool) -> Bool {
    if visit(el) { return true }
    for c in (attr(el, kAXChildrenAttribute as String) as? [AXUIElement]) ?? [] {
        if walk(c, visit) { return true }
    }
    return false
}
func windows(_ pid: pid_t) -> [AXUIElement] {
    (attr(AXUIElementCreateApplication(pid), kAXWindowsAttribute as String) as? [AXUIElement]) ?? []
}

// MARK: commands
switch cmd {
case "check-access":
    if !AXIsProcessTrusted() { fail("missing: Accessibility (AXIsProcessTrusted)", 3) }
    if !CGPreflightPostEventAccess() { fail("missing: post-event access (CGPreflightPostEventAccess)", 3) }

case "idle":
    out(String(Int(idleSeconds())))

case "last-input-ms":
    // The epoch ms of the last input event (ours or Graham's), both readings taken in one moment.
    let idle = idleSeconds()
    let now = epochMs()
    out(String(now - Int64(idle * 1000)))

case "now-ms":
    out(String(epochMs()))

case "session-ok":
    guard let d = CGSessionCopyCurrentDictionary() as? [String: Any] else { fail("no session", 1) }
    if (d["kCGSSessionOnConsoleKey"] as? Bool) != true { fail("not on console", 1) }
    if (d["CGSSessionScreenIsLocked"] as? Bool) == true { fail("screen locked", 1) }
    if CGDisplayIsAsleep(CGMainDisplayID()) != 0 { fail("display asleep", 1) }

case "others-panel":
    guard args.count > 1, let sandbox = Int32(args[1]) else { fail("usage: others-panel <sandbox-pid>", 64) }
    let statusLevel = Int(CGWindowLevelForKey(.statusWindow))
    guard let list = CGWindowListCopyWindowInfo([.optionOnScreenOnly], kCGNullWindowID) as? [[String: Any]] else {
        fail("window list unavailable; treating as unknown", 9)
    }
    var isNotrino: [pid_t: Bool] = [:]
    for w in list {
        guard let p = w[kCGWindowOwnerPID as String] as? Int32, p != sandbox,
              let layer = w[kCGWindowLayer as String] as? Int, layer < statusLevel else { continue }
        if isNotrino[p] == nil {
            let bid = NSRunningApplication(processIdentifier: p)?.bundleIdentifier
            let exe = pathOf(p).map { ($0 as NSString).lastPathComponent }
            isNotrino[p] = bid == "dev.notrino.app" || exe == "notrino"
        }
        if isNotrino[p] == true { exit(0) }
    }
    exit(1)

case "input-source":
    // The keyboard in use, by its id; with an id, switches to that one, which must be switched on already. It is the
    // whole session's: the caller puts the old one back.
    func id(_ s: TISInputSource) -> String {
        guard let v = TISGetInputSourceProperty(s, kTISPropertyInputSourceID) else { return "" }
        return Unmanaged<CFString>.fromOpaque(v).takeUnretainedValue() as String
    }
    guard args.count > 1 else {
        out(id(TISCopyCurrentKeyboardInputSource().takeRetainedValue()))
        break
    }
    let on = (TISCreateInputSourceList(nil, false)?.takeRetainedValue() as? [TISInputSource]) ?? []
    guard let source = on.first(where: { id($0) == args[1] }) else { fail("\(args[1]) isn't switched on", 11) }
    guard TISSelectInputSource(source) == noErr else { fail("macOS refused \(args[1])", 11) }

case "pid-path":
    let p = pidArg(1)
    out(pathOf(p) ?? "")

case "frontmost":
    out(String(NSWorkspace.shared.frontmostApplication?.processIdentifier ?? 0))

case "type":
    let p = guardedPid(1)
    guard args.count > 2 else { fail("usage: type <pid> <text>", 64) }
    for ch in args[2] {
        post(p, 0, [], unicode: Array(String(ch).utf16))
    }
    stampPost()

case "key":
    let p = guardedPid(1)
    guard args.count > 2 else { fail("usage: key <pid> <combo>", 64) }
    // The modifiers in the order given (virtual keys: left cmd 55, shift 56, opt 58, ctrl 59), then the key.
    let modifierKeys: [String: (CGKeyCode, CGEventFlags)] = [
        "cmd": (55, .maskCommand), "shift": (56, .maskShift), "opt": (58, .maskAlternate), "ctrl": (59, .maskControl),
    ]
    var mods: [(CGKeyCode, CGEventFlags)] = []
    var code: CGKeyCode?
    for part in args[2].lowercased().split(separator: "+").map(String.init) {
        if let m = modifierKeys[part] {
            if !mods.contains(where: { $0.0 == m.0 }) { mods.append(m) }
        } else if let k = keyCodes[part], code == nil {
            code = k
        } else {
            fail("unknown key in \(args[2])", 64)
        }
    }
    guard let c = code else { fail("no key in \(args[2])", 64) }
    // Each modifier down, in order, with the flags held so far; the key with all of them; each modifier up, in
    // reverse, with the flags still held (none after the last).
    var held: CGEventFlags = []
    for (mc, mf) in mods {
        held.insert(mf)
        postModifier(p, mc, held, down: true)
    }
    post(p, c, held)
    for (mc, mf) in mods.reversed() {
        held.remove(mf)
        postModifier(p, mc, held, down: false)
    }
    stampPost()

case "press":
    let p = guardedPid(1)
    guard args.count > 2 else { fail("usage: press <pid> <label>", 64) }
    var pressed = false, found = false
    for w in windows(p) {
        if walk(w, { el in
            guard labelCandidates(el).contains(args[2]) else { return false }
            found = true
            pressed = AXUIElementPerformAction(el, kAXPressAction as CFString) == .success
            return true
        }) { break }
    }
    if found { stampPost() }
    if !pressed { fail("no element labeled \(args[2])", 4) }

case "value":
    // The focused element's value. Nothing to read is exit 10, not "": a caller waiting for a blank editor must not
    // take a missing editor for one.
    let p = guardedPid(1)
    guard let f = attr(AXUIElementCreateApplication(p), kAXFocusedUIElementAttribute as String) else {
        fail("no focused element", 10)
    }
    guard let v = attr(f as! AXUIElement, kAXValueAttribute as String) else { fail("the focused element has no value", 10) }
    out((v as? String) ?? "\(v)")

case "editor":
    // The text of the panel's editor: the first text area in the window titled args[2]. The GPUI app names no focused
    // element (`value`'s question) while it isn't the active app, which it never is.
    let p = guardedPid(1)
    guard args.count > 2 else { fail("usage: editor <pid> <window title>", 64) }
    var text: String?
    for w in windows(p) where label(w) == args[2] {
        _ = walk(w) { el in
            guard (attr(el, kAXRoleAttribute as String) as? String) == (kAXTextAreaRole as String) else { return false }
            text = attr(el, kAXValueAttribute as String) as? String
            return true
        }
    }
    guard let t = text else { fail("no text area in a window titled \(args[2])", 10) }
    out(t)

case "labels":
    let p = guardedPid(1)
    for w in windows(p) {
        _ = walk(w) { el in
            let role = (attr(el, kAXRoleAttribute as String) as? String) ?? ""
            out("\(role)\t\(label(el))\t\(valueString(el))")
            return false
        }
    }

case "wait-trace":
    guard args.count > 3, let timeout = Int(args[3]) else { fail("usage: wait-trace <file> <ev> <timeout-ms> [from-line]", 64) }
    let from = args.count > 4 ? max(1, Int(args[4]) ?? 1) : 1
    let deadline = Date().addingTimeInterval(Double(timeout) / 1000)
    repeat {
        if let text = try? String(contentsOfFile: args[1], encoding: .utf8) {
            let lines = text.split(separator: "\n", omittingEmptySubsequences: false)
            if lines.count >= from {
                for l in lines[(from - 1)...] {
                    if let d = l.data(using: .utf8),
                       let o = try? JSONSerialization.jsonObject(with: d) as? [String: Any],
                       (o["ev"] as? String) == args[2] { out(String(l)); exit(0) }
                }
            }
        }
        usleep(20000)
    } while Date() < deadline
    exit(5)

case "quit":
    let p = guardedPid(1)
    guard args.count > 2, let timeout = Int(args[2]) else { fail("usage: quit <pid> <timeout-ms>", 64) }
    guard let app = NSRunningApplication(processIdentifier: p) else { fail("no running application for \(p)", 6) }
    _ = app.terminate()
    let deadline = Date().addingTimeInterval(Double(timeout) / 1000)
    while Date() < deadline {
        if app.isTerminated || (kill(p, 0) != 0 && errno == ESRCH) { exit(0) }
        usleep(50000)
    }
    exit(6)

default:
    fail("unknown command \(cmd)", 64)
}
