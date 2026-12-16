#!/usr/bin/env swift
// Samples Nōtrino's memory while you use it, and splits the samples into three phases: fresh (no window opened yet),
// open (the panel or another of its windows is on screen) and closed (after use). Memory is the physical footprint,
// the number Activity Monitor's Memory column shows; helper processes Nōtrino starts (text recognition) are added in.
// The kernel's lifetime peak catches spikes between samples. Read-only: it never signals or touches the app.
//
//   swift scripts/memwatch.swift                    # sample every 2 s until Ctrl-C
//   swift scripts/memwatch.swift --every 5 --minutes 60 --out ~/Desktop
//   swift scripts/memwatch.swift --pid 1234         # a given process instead of the one named notrino
//
// Writes <out>/notrino-memory-<time>.csv (every sample) and .txt (the summary, also printed at the end).
import CoreGraphics
import Darwin
import Foundation

let mb = 1024.0 * 1024.0

struct Options {
    var every = 2.0
    var minutes: Double? = nil
    var out = FileManager.default.homeDirectoryForCurrentUser.appendingPathComponent("Desktop").path
    var pid: pid_t? = nil
}

func parseOptions() -> Options {
    var o = Options()
    var args = CommandLine.arguments.dropFirst().makeIterator()
    func value(_ flag: String) -> String {
        guard let v = args.next() else { fail("\(flag) needs a value") }
        return v
    }
    while let a = args.next() {
        switch a {
        case "--every":
            guard let e = Double(value(a)) else { fail("--every takes seconds") }
            o.every = e
        case "--minutes":
            guard let m = Double(value(a)) else { fail("--minutes takes a number") }
            o.minutes = m
        case "--out": o.out = (value(a) as NSString).expandingTildeInPath
        case "--pid":
            guard let p = pid_t(value(a)) else { fail("--pid takes a process id") }
            o.pid = p
        case "-h", "--help":
            print("usage: swift scripts/memwatch.swift [--every SECONDS] [--minutes N] [--out DIR] [--pid PID]")
            exit(0)
        default: fail("unknown option \(a)")
        }
    }
    if o.every < 0.5 { fail("--every must be at least 0.5") }
    return o
}

func fail(_ msg: String) -> Never {
    FileHandle.standardError.write("memwatch: \(msg)\n".data(using: .utf8)!)
    exit(2)
}

// ---- Processes ----

func allPids() -> [pid_t] {
    let n = proc_listpids(UInt32(PROC_ALL_PIDS), 0, nil, 0)
    guard n > 0 else { return [] }
    var pids = [pid_t](repeating: 0, count: Int(n) / MemoryLayout<pid_t>.size + 64)
    let got = proc_listpids(UInt32(PROC_ALL_PIDS), 0, &pids, Int32(pids.count * MemoryLayout<pid_t>.size))
    return Array(pids.prefix(Int(got) / MemoryLayout<pid_t>.size)).filter { $0 > 0 }
}

func name(_ pid: pid_t) -> String {
    var buf = [CChar](repeating: 0, count: 256)
    proc_name(pid, &buf, UInt32(buf.count))
    return String(cString: buf)
}

func parent(_ pid: pid_t) -> pid_t? {
    var info = proc_bsdinfo()
    let size = Int32(MemoryLayout<proc_bsdinfo>.size)
    return proc_pidinfo(pid, PROC_PIDTBSDINFO, 0, &info, size) == size ? pid_t(info.pbi_ppid) : nil
}

/// Nōtrino's main process: a process named notrino whose parent isn't one.
func findApp() -> pid_t? {
    let named = allPids().filter { name($0) == "notrino" }
    let mains = named.filter { p in !named.contains(parent(p) ?? 0) }
    if mains.count > 1 {
        print("memwatch: several notrino processes (\(mains.map(String.init).joined(separator: ", "))); watching \(mains[0]). Use --pid to pick.")
    }
    return mains.first
}

func helpers(of pid: pid_t) -> [pid_t] {
    allPids().filter { parent($0) == pid }
}

struct Usage {
    var footprint: UInt64
    var lifetimePeak: UInt64
}

func usage(_ pid: pid_t) -> Usage? {
    var info = rusage_info_v4()
    let r = withUnsafeMutablePointer(to: &info) { p in
        p.withMemoryRebound(to: rusage_info_t?.self, capacity: 1) { proc_pid_rusage(pid, RUSAGE_INFO_V4, $0) }
    }
    return r == 0 ? Usage(footprint: info.ri_phys_footprint, lifetimePeak: info.ri_lifetime_max_phys_footprint) : nil
}

/// True when the process has a window on screen other than its menu-bar icon: the panel, Browse, Settings, the viewer
/// or a menu. Owner and bounds need no Screen Recording permission.
func hasWindowOpen(_ pid: pid_t) -> Bool {
    guard let list = CGWindowListCopyWindowInfo([.optionOnScreenOnly, .excludeDesktopElements], kCGNullWindowID) as? [[String: Any]] else {
        return false
    }
    let statusLayer = Int(CGWindowLevelForKey(.statusWindow))
    return list.contains { w in
        guard (w[kCGWindowOwnerPID as String] as? Int).map(pid_t.init) == pid else { return false }
        let layer = w[kCGWindowLayer as String] as? Int ?? 0
        if layer == statusLayer || layer < 0 { return false }
        if let alpha = w[kCGWindowAlpha as String] as? Double, alpha <= 0 { return false }
        guard let b = w[kCGWindowBounds as String] as? [String: Any],
              let width = b["Width"] as? Double, let height = b["Height"] as? Double else { return false }
        return width >= 60 && height >= 60
    }
}

// ---- Sampling ----

enum Phase: String, CaseIterable {
    case fresh, open, closed
}

struct Sample {
    var at: Date
    var phase: Phase
    var main: UInt64
    var helpers: UInt64
    var total: UInt64 { main + helpers }
}

let opts = parseOptions()
let started = Date()
let stamp: String = {
    let f = DateFormatter()
    f.dateFormat = "yyyyMMdd-HHmmss"
    return f.string(from: started)
}()
try? FileManager.default.createDirectory(atPath: opts.out, withIntermediateDirectories: true)
let csvPath = (opts.out as NSString).appendingPathComponent("notrino-memory-\(stamp).csv")
let txtPath = (opts.out as NSString).appendingPathComponent("notrino-memory-\(stamp).txt")
guard FileManager.default.createFile(atPath: csvPath, contents: "time,elapsed_s,pid,phase,main_mb,helpers_mb,total_mb,lifetime_peak_mb\n".data(using: .utf8)),
      let csv = FileHandle(forWritingAtPath: csvPath) else { fail("can't write \(csvPath)") }
csv.seekToEndOfFile()

var samples: [Sample] = []
var pid: pid_t? = opts.pid
var everOpened = false
var peaks: [pid_t: UInt64] = [:]
var restarts = 0
let iso: ISO8601DateFormatter = {
    let f = ISO8601DateFormatter()
    f.timeZone = .current
    return f
}()
let clock: DateFormatter = {
    let f = DateFormatter()
    f.dateFormat = "HH:mm:ss"
    return f
}()

func pad(_ s: String, _ n: Int) -> String { s.padding(toLength: max(n, s.count), withPad: " ", startingAt: 0) }

func sample() {
    if let p = pid, usage(p) == nil {
        print("memwatch: process \(p) ended")
        if opts.pid != nil { finish() }
        pid = nil
        restarts += 1
    }
    if pid == nil { pid = findApp() }
    guard let p = pid, let u = usage(p) else {
        print("\(clock.string(from: Date()))  waiting for Nōtrino to start")
        return
    }
    let helperBytes = helpers(of: p).compactMap { usage($0)?.footprint }.reduce(0, +)
    let open = hasWindowOpen(p)
    if open { everOpened = true }
    let phase: Phase = open ? .open : (everOpened ? .closed : .fresh)
    let s = Sample(at: Date(), phase: phase, main: u.footprint, helpers: helperBytes)
    samples.append(s)
    peaks[p] = u.lifetimePeak
    let elapsed = s.at.timeIntervalSince(started)
    let line = String(format: "%@,%.1f,%d,%@,%.1f,%.1f,%.1f,%.1f\n", iso.string(from: s.at), elapsed, p, phase.rawValue,
                      Double(s.main) / mb, Double(s.helpers) / mb, Double(s.total) / mb, Double(u.lifetimePeak) / mb)
    csv.write(line.data(using: .utf8)!)
    let all = samples.map { Double($0.total) / mb }
    print(clock.string(from: s.at) + "  " + pad(phase.rawValue, 6) + String(format: "  %7.1f MB   avg %6.1f   max %6.1f   peak %6.1f",
                 Double(s.total) / mb, all.reduce(0, +) / Double(all.count), all.max() ?? 0, Double(u.lifetimePeak) / mb))
}

func stats(_ xs: [Double]) -> String {
    guard !xs.isEmpty else { return "no samples" }
    let s = xs.sorted()
    let pick = { (q: Double) in s[min(s.count - 1, Int((Double(s.count - 1) * q).rounded()))] }
    return String(format: "avg %6.1f   median %6.1f   p95 %6.1f   min %6.1f   max %6.1f  MB", xs.reduce(0, +) / Double(xs.count),
                  pick(0.5), pick(0.95), s.first!, s.last!)
}

func summary() -> String {
    let span = samples.last.map { $0.at.timeIntervalSince(started) } ?? 0
    var out = "Nōtrino memory, \(iso.string(from: started)), \(String(format: "%.1f", span / 60)) min, \(samples.count) samples every \(opts.every) s\n"
    out += "(physical footprint, helpers included; fresh = before any window opened, open = a window on screen, closed = after use)\n\n"
    for ph in Phase.allCases {
        let xs = samples.filter { $0.phase == ph }.map { Double($0.total) / mb }
        let share = samples.isEmpty ? 0 : 100.0 * Double(xs.count) / Double(samples.count)
        out += pad(ph.rawValue, 7) + String(format: "%4.0f%% of the time   ", share) + stats(xs) + "\n"
    }
    out += pad("all", 7) + String(format: "%4.0f%% of the time   ", 100.0) + stats(samples.map { Double($0.total) / mb }) + "\n"
    if let p = peaks.values.max() {
        out += String(format: "\nKernel lifetime peak (main process, between samples included): %.1f MB\n", Double(p) / mb)
    }
    if restarts > 0 { out += "The app restarted \(restarts) time(s) during the run.\n" }
    out += "\nSamples: \(csvPath)\n"
    return out
}

func finish() -> Never {
    let s = summary()
    print("\n" + s)
    try? s.write(toFile: txtPath, atomically: true, encoding: .utf8)
    exit(0)
}

signal(SIGINT, SIG_IGN)
let onInt = DispatchSource.makeSignalSource(signal: SIGINT, queue: .main)
onInt.setEventHandler { finish() }
onInt.resume()

let timer = DispatchSource.makeTimerSource(queue: .main)
timer.schedule(deadline: .now(), repeating: opts.every)
timer.setEventHandler {
    sample()
    if let m = opts.minutes, Date().timeIntervalSince(started) >= m * 60 { finish() }
}
timer.resume()
print("memwatch: sampling every \(opts.every) s; Ctrl-C for the summary. Samples go to \(csvPath)")
dispatchMain()
