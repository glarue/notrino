// Throwaway fixture: a non-activating key panel with a text field and a "Ping" button.
// Usage: fixture <pid-file> <ping-file>
// The ping file gets "pinged" for each press of Ping, and "flags:<modifier flags>" for each flagsChanged event the app
// receives (a modifier's own press or release), so the driver test can see a combo's modifiers go down and up.
import AppKit

final class KeyPanel: NSPanel {
    override var canBecomeKey: Bool { true }
    // No main menu in an accessory app: handle cmd+a here.
    override func performKeyEquivalent(with event: NSEvent) -> Bool {
        if event.modifierFlags.intersection(.deviceIndependentFlagsMask) == .command,
           event.charactersIgnoringModifiers == "a" {
            (firstResponder as? NSText)?.selectAll(nil)
            return true
        }
        return super.performKeyEquivalent(with: event)
    }
}

final class Pinger: NSObject {
    let path: String
    init(_ path: String) { self.path = path }
    func append(_ line: String) {
        if let h = FileHandle(forWritingAtPath: path) {
            h.seekToEndOfFile(); h.write(Data((line + "\n").utf8)); h.closeFile()
        } else {
            try? (line + "\n").write(toFile: path, atomically: true, encoding: .utf8)
        }
    }
    @objc func ping() { append("pinged") }
}

let args = CommandLine.arguments
guard args.count >= 3 else { FileHandle.standardError.write(Data("usage: fixture <pid-file> <ping-file>\n".utf8)); exit(64) }

let app = NSApplication.shared
app.setActivationPolicy(.accessory)
let pinger = Pinger(args[2])

let panel = KeyPanel(contentRect: NSRect(x: 200, y: 200, width: 360, height: 120),
                     styleMask: [.titled, .nonactivatingPanel], backing: .buffered, defer: false)
panel.title = "smoke fixture"
panel.level = .floating
let field = NSTextField(frame: NSRect(x: 20, y: 70, width: 320, height: 24))
let button = NSButton(frame: NSRect(x: 20, y: 20, width: 100, height: 30))
button.title = "Ping"
button.setAccessibilityLabel("Ping")
button.target = pinger
button.action = #selector(Pinger.ping)
panel.contentView?.addSubview(field)
panel.contentView?.addSubview(button)
panel.initialFirstResponder = field
// Every flagsChanged the app receives, with its device-independent flags (command alone is 1048576, none is 0).
let flagsMonitor = NSEvent.addLocalMonitorForEvents(matching: .flagsChanged) { e in
    pinger.append("flags:\(e.modifierFlags.intersection(.deviceIndependentFlagsMask).rawValue)")
    return e
}
panel.orderFrontRegardless()
panel.makeKeyAndOrderFront(nil)
panel.makeFirstResponder(field)

// Report readiness (the pid file) once the panel has been key, with the field first responder, for 0.5 s straight.
// macOS 27 activates an app launched from the terminal 0.1-0.2 s after launch despite .accessory and a nonactivating
// panel, and handing activation back left the panel never key: so the fixture may be frontmost (the driver test then
// notes that the inactive-panel premise isn't tested), and readiness doesn't depend on it.
var tries = 0
var steady = 0
Timer.scheduledTimer(withTimeInterval: 0.05, repeats: true) { t in
    tries += 1
    let ready = panel.isKeyWindow && panel.firstResponder !== panel
    steady = ready ? steady + 1 : 0
    if steady >= 10 {
        try? String(ProcessInfo.processInfo.processIdentifier).write(toFile: args[1], atomically: true, encoding: .utf8)
        t.invalidate()
    } else if tries > 100 {
        var why: [String] = []
        if !panel.isKeyWindow { why.append("the panel never became key") }
        if panel.firstResponder === panel { why.append("the field never became first responder") }
        if why.isEmpty { why.append("ready never held for 0.5 s straight") }
        why.append(NSApp.isActive ? "the app is active" : "the app is inactive")
        FileHandle.standardError.write(Data("fixture not ready after 5 s: \(why.joined(separator: "; "))\n".utf8))
        exit(3)
    }
}
app.run()
